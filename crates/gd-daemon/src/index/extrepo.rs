//! External repositories (docs/DESIGN-v3-daemon.md §5.4.2, S-21; `indexExternalRepos = onDemand`): `@repo//...`
//! is indexed into its own base **implicitly** (a request names `@repo`) only when the repository is already fetched
//! (`<output_base>/external/<canonical>/` and `@<canonical>.marker` exist); otherwise only the explicit `index.repo`
//! (which may download) indexes it. Repository bases are invalidated per repository by lockfile diffs (§5.5.2), but
//! only when Bazel's marker file of the fetched repository (`<output_base>/external/@<canonical>.marker`, rewritten
//! whenever Bazel fetches the repository again) changed since it was indexed: a lockfile that merely appears (the first
//! `bazel` run of a workspace without one writes it) or records an unchanged repository re-indexes nothing. A repository
//! whose lockfile entry changed but which Bazel did not fetch again yet is re-checked on its next use.
//!
//! The output base comes from one `bazel info output_base` on the main lane (P2), asked the first time it is needed.

use super::{Driver, Msg};
use crate::lanes::{After, AttemptCx, AttemptEnd, Disposition, JobBody, JobSpec, LaneChoice, Prio};
use gd_bazel_cli::Invocation;
use gd_proto::JobKind;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

/// External-repository bookkeeping of the indexer.
#[derive(Debug, Default)]
pub struct ExtState {
    output_base: Option<PathBuf>,
    asked: bool,
    waiting: BTreeSet<String>,
    indexed: BTreeSet<String>,
    unfetched: BTreeSet<String>,
    /// Marker hash of each indexed repository when it was indexed (absent: unknown).
    markers: std::collections::BTreeMap<String, u64>,
    /// Indexed repositories named by a lockfile diff while their fetched contents were unchanged: re-checked on use.
    suspect: BTreeSet<String>,
}

/// fnv1a64 of Bazel's marker file of the fetched repository `canonical` (`None`: not fetched or unreadable).
pub fn marker_hash(output_base: &Path, canonical: &str) -> Option<u64> {
    let bytes = std::fs::read(output_base.join("external").join(format!("@{canonical}.marker"))).ok()?;
    Some(gd_core::fnv1a64(&bytes))
}

impl ExtState {
    /// A repository base was committed (its marker is remembered when the output base is known).
    pub fn indexed(&mut self, canonical: &str) {
        self.indexed.insert(canonical.to_string());
        self.suspect.remove(canonical);
        match self.output_base.as_deref().and_then(|ob| marker_hash(ob, canonical)) {
            Some(h) => self.markers.insert(canonical.to_string(), h),
            None => self.markers.remove(canonical),
        };
    }

    /// Indexed repositories among the names of a lockfile diff that must be indexed again: those Bazel fetched again
    /// since they were indexed (marker changed or gone) or whose marker is unknown. The others are unchanged on disk;
    /// they are re-checked on their next use ([`ExtState::refetched`]), since Bazel fetches a repository whose lockfile
    /// entry changed only when it next needs it.
    pub fn stale_among(&mut self, names: &BTreeSet<String>) -> Vec<String> {
        let hit: Vec<String> = self.indexed.iter().filter(|r| names.contains(*r)).cloned().collect();
        let mut out = Vec::new();
        for r in hit {
            let now = self.output_base.as_deref().and_then(|ob| marker_hash(ob, &r));
            if now.is_some() && now == self.markers.get(&r).copied() {
                crate::lifecycle::log::line(&format!(
                    "index: lockfile changed; @@{r} unchanged since it was indexed (checked again on its next use)"
                ));
                self.suspect.insert(r);
            } else {
                out.push(r);
            }
        }
        out
    }

    /// Whether the indexed repository `canonical`, named by a lockfile diff while unchanged on disk, was fetched again
    /// since (its marker changed): it must be indexed again. Cheap for every other repository (no file access).
    pub fn refetched(&mut self, canonical: &str) -> bool {
        if !self.suspect.contains(canonical) {
            return false;
        }
        let Some(now) = self.output_base.as_deref().and_then(|ob| marker_hash(ob, canonical)) else { return false };
        if self.markers.get(canonical) == Some(&now) {
            return false;
        }
        self.suspect.remove(canonical);
        true
    }

    /// The output base, once known.
    pub fn output_base(&self) -> Option<&Path> {
        self.output_base.as_deref()
    }
}

/// End of the `bazel info output_base` job.
pub struct InfoEnd {
    pub output_base: Option<String>,
}

struct InfoBody {
    tx: Sender<Msg>,
    out: Vec<u8>,
}

impl JobBody for InfoBody {
    fn command(&mut self, _cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        self.out.clear();
        Ok(Invocation { startup: Vec::new(), args: vec!["info".into(), "output_base".into()], pattern_file: None })
    }

    fn stdout(&mut self, chunk: &[u8]) {
        if self.out.len() < 64 * 1024 {
            self.out.extend_from_slice(chunk);
        }
    }

    fn finished(&mut self, end: &AttemptEnd) -> After {
        if end.disposition != Disposition::Final && !end.cancelled {
            return After::Done;
        }
        let text = String::from_utf8_lossy(&self.out);
        let ob = (end.code == Some(0))
            .then(|| text.lines().map(str::trim).find(|l| l.starts_with('/')).map(str::to_string))
            .flatten();
        let _ = self.tx.send(Msg::Info(InfoEnd { output_base: ob }));
        After::Done
    }
}

/// A repository name as Bazel accepts it (apparent or canonical: letters, digits, `_ . - + ~`, at most 256 bytes, not
/// `.`/`..`). Names come from labels in client requests; they become a path below `<output_base>/external` and a
/// query pattern, so anything else is ignored.
pub fn is_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name != "."
        && name != ".."
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-+~".contains(&b))
}

/// The fetched repository among `name`, `name+`, `name~` (canonical spellings of Bazel 8 / 7 for a module).
pub fn fetched_repo(output_base: &Path, name: &str) -> Option<String> {
    let ext = output_base.join("external");
    let base = name.trim_start_matches('@');
    let mut cands = vec![base.to_string()];
    if !base.ends_with(['+', '~']) {
        cands.push(format!("{base}+"));
        cands.push(format!("{base}~"));
    }
    cands.into_iter().find(|c| ext.join(c).is_dir() && ext.join(format!("@{c}.marker")).is_file())
}

impl Driver {
    /// A request named `@repo` (implicit indexing when fetched).
    pub(crate) fn touch_repo(&mut self, name: &str) {
        let name = name.split("//").next().unwrap_or(name).trim_start_matches('@').to_string();
        if !is_repo_name(&name)
            || !self.shared.external_repos.load(std::sync::atomic::Ordering::SeqCst)
            || self.ext.unfetched.contains(&name)
        {
            return;
        }
        if self.ext.indexed.contains(&name) {
            self.reindex_if_refetched(&name);
            return;
        }
        match self.ext.output_base.clone() {
            Some(ob) => match fetched_repo(&ob, &name) {
                Some(canonical) if !self.ext.indexed.contains(&canonical) => {
                    self.queue_full(canonical, "fetched external repository".into());
                    self.pump();
                }
                Some(canonical) => self.reindex_if_refetched(&canonical),
                None => {
                    self.ext.unfetched.insert(name);
                }
            },
            None => {
                self.ext.waiting.insert(name);
                self.ask_output_base();
            }
        }
    }

    /// An indexed repository that a lockfile diff named is indexed again once Bazel fetched it again.
    fn reindex_if_refetched(&mut self, canonical: &str) {
        if self.ext.refetched(canonical) {
            self.queue_full(canonical.to_string(), "external repository fetched again after a lockfile change".into());
            self.pump();
        }
    }

    fn ask_output_base(&mut self) {
        if self.ext.asked || !self.shared.may_run() {
            return;
        }
        self.ext.asked = true;
        let mut spec = JobSpec::new(JobKind::Index, "Index: output base", Prio::P2);
        spec.lane = LaneChoice::Main;
        self.lanes.submit(spec, Box::new(InfoBody { tx: self.tx.clone(), out: Vec::new() }));
    }

    pub(crate) fn on_info(&mut self, e: InfoEnd) {
        self.ext.output_base = e.output_base.map(PathBuf::from);
        if self.ext.output_base.is_none() {
            self.ext.asked = false;
            return;
        }
        for n in std::mem::take(&mut self.ext.waiting) {
            self.touch_repo(&n);
        }
    }

    /// `index.repo` (explicit; may download): the package list of `@repo//...` resolves the apparent name, the
    /// canonical name comes from the printed packages.
    pub(crate) fn index_repo(&mut self, repo: &str) -> Result<u64, String> {
        let r = repo.trim_start_matches('@').split("//").next().unwrap_or("").to_string();
        if !is_repo_name(&r) {
            return Err(format!("not a repository name: {repo:?}"));
        }
        self.ext.unfetched.remove(&r);
        let key = if self.ext.output_base.as_deref().and_then(|ob| fetched_repo(ob, &r)).is_some()
            || r.ends_with(['+', '~'])
        {
            self.ext.output_base.as_deref().and_then(|ob| fetched_repo(ob, &r)).unwrap_or(r)
        } else {
            // Apparent name: resolved by the package list (`@name//...`).
            format!("@{r}")
        };
        self.queue_full(key, "index.repo".into());
        self.pump();
        Ok(self.full.as_ref().and_then(|f| f.job).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gd-extrepo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("external").join("rules_java+")).unwrap_or_default();
        d
    }

    fn mark(ob: &Path, repo: &str, text: &str) {
        std::fs::write(ob.join("external").join(format!("@{repo}.marker")), text).unwrap_or_default();
    }

    /// Post-release (§13.3 item 3 on ws-multilang): the first sync of a workspace without `MODULE.bazel.lock` writes
    /// one; the reconciliation after reopening saw every repository in it as changed and indexed `@@rules_java+` again
    /// although Bazel had not fetched it again. Only a changed marker re-indexes.
    #[test]
    fn a_lockfile_diff_reindexes_only_repositories_fetched_again() {
        let ob = tmp("stale");
        mark(&ob, "rules_java+", "abc 1\n");
        let mut st = ExtState { output_base: Some(ob.clone()), ..Default::default() };
        st.indexed("rules_java+");
        st.indexed("unknown+"); // no marker: unknown
        let names: BTreeSet<String> =
            ["rules_java", "rules_java+", "rules_java~", "unknown+", "other+"].iter().map(|s| s.to_string()).collect();
        // Unchanged on disk: kept; unknown: indexed again (as before).
        assert_eq!(st.stale_among(&names), ["unknown+"]);
        assert!(!st.refetched("rules_java+"), "still the indexed contents");
        assert!(!st.refetched("other+"), "not named by a lockfile diff");
        // Bazel fetches it again (new marker): the next use indexes it again, once.
        mark(&ob, "rules_java+", "def 2\n");
        assert!(st.refetched("rules_java+"));
        assert!(!st.refetched("rules_java+"));
        st.indexed("rules_java+");
        // Fetched again before the lockfile diff is seen: indexed again at once.
        mark(&ob, "rules_java+", "ghi 3\n");
        assert_eq!(st.stale_among(&names), ["rules_java+", "unknown+"]);
        // Without a known output base nothing can be compared: indexed again.
        let mut blind = ExtState::default();
        blind.indexed("rules_java+");
        assert_eq!(blind.stale_among(&names), ["rules_java+"]);
        let _ = std::fs::remove_dir_all(&ob);
    }

    #[test]
    fn repo_names() {
        for ok in ["rules_go", "rules_go+", "rules_jvm_external~6.0", "abseil-cpp", "com_google+ext+maven"] {
            assert!(is_repo_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "../x", "a/b", "a b", "a:b", "x\0", "a\"b", "a)", &"x".repeat(300)] {
            assert!(!is_repo_name(bad), "{bad}");
        }
    }
}
