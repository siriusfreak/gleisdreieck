//! External repositories (docs/DESIGN-v3-daemon.md §5.4.2, S-21; `indexExternalRepos = onDemand`): `@repo//...`
//! is indexed into its own base **implicitly** (a request names `@repo`) only when the repository is already fetched
//! (`<output_base>/external/<canonical>/` and `@<canonical>.marker` exist); otherwise only the explicit `index.repo`
//! (which may download) indexes it. Repository bases are invalidated per repository by lockfile diffs (§5.5.2), but
//! only when Bazel's marker file of the fetched repository (`<output_base>/external/@<canonical>.marker`, rewritten
//! whenever Bazel fetches the repository again) changed since it was indexed: a lockfile that merely appears (the first
//! `bazel` run of a workspace without one writes it) or records an unchanged repository re-indexes nothing. A repository
//! whose lockfile entry changed but which Bazel did not fetch again yet is re-checked on its next use.
//!
//! The output base comes from one `bazel info output_base` on the main lane (P2), asked the first time it is needed;
//! so does the root module's repository mapping (`mod dump_repo_mapping ""`, [`crate::query::repos::RepoNames`]): a
//! request names a repository by its apparent name (`@rules_java`), the index and Bazel's `external/` directory by its
//! canonical one (`rules_java+` on Bazel 8/9, `rules_java~` on 7, `rules_jvm_external++maven+maven` for `@maven`). The
//! mapping is asked again after the lockfile changed and persisted in `<state>/t0/repo_names.json`.
//!
//! Both commands have time limits ([`gd_bazel_cli::timeouts`], counted from the command's start; the index driver
//! checks them every tick): a command that hangs (e.g. resolving the module graph
//! against an unreachable registry) would otherwise hold the main lane for good. A timed-out mapping counts as failed
//! (names are taken as typed); a timed-out `info` is not asked again until the lockfile changes.

use super::{Driver, Msg};
use crate::lanes::{After, AttemptCx, AttemptEnd, Disposition, JobBody, JobSpec, LaneChoice, Prio};
use gd_bazel_cli::{Invocation, timeouts};
use gd_proto::{JobId, JobKind};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A running metadata job of the indexer with a time limit: its start (set by the body when the lanes start it) and
/// whether the driver stopped it for taking too long.
#[derive(Debug, Clone, Default)]
pub struct Watch {
    started: Arc<Mutex<Option<Instant>>>,
    timed_out: Arc<AtomicBool>,
}

impl Watch {
    fn start(&self) {
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    fn timed_out(&self) -> bool {
        self.timed_out.load(Ordering::SeqCst)
    }

    /// Marks the job timed out when it has run longer than `limit` (true once).
    fn expire(&self, now: Instant, limit: Duration) -> bool {
        let started = *self.started.lock().unwrap_or_else(|e| e.into_inner());
        let over = started.is_some_and(|t| now.saturating_duration_since(t) >= limit);
        over && !self.timed_out.swap(true, Ordering::SeqCst)
    }
}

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
    /// `mod dump_repo_mapping ""` was submitted in this daemon run (since the last lockfile change).
    names_asked: bool,
    /// Its answer arrived (or it failed: WORKSPACE mode, no mapping), so names can be resolved.
    names_known: bool,
    /// The running `mod dump_repo_mapping ""` and `info output_base` jobs.
    names_job: Option<(JobId, Watch)>,
    info_job: Option<(JobId, Watch)>,
    /// `info output_base` timed out: not asked again before the lockfile changes.
    info_timed_out: bool,
}

/// fnv1a64 of Bazel's marker file of the fetched repository `canonical`, or, for a repository served from the repo
/// contents cache (Bazel 9 default: `external/<name>` is a symlink into `<cache>/repos/v1/contents/<hash>/<uuid>` and
/// there is no marker file), of the symlink's target, which changes when Bazel fetches other contents (`None`: not
/// fetched or unreadable).
pub fn marker_hash(output_base: &Path, canonical: &str) -> Option<u64> {
    let ext = output_base.join("external");
    if let Ok(bytes) = std::fs::read(ext.join(format!("@{canonical}.marker"))) {
        return Some(gd_core::fnv1a64(&bytes));
    }
    let target = std::fs::read_link(ext.join(canonical)).ok()?;
    ext.join(canonical).is_dir().then(|| gd_core::fnv1a64(target.as_os_str().as_encoded_bytes()))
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

    /// Repositories with a base in the store (a restarted daemon does not index them again on their next use).
    pub fn restore(&mut self, indexed: impl IntoIterator<Item = String>) {
        self.indexed.extend(indexed);
    }

    /// The repository mapping may have changed (lockfile changed): asked again on the next use of a repository.
    pub fn mapping_changed(&mut self) {
        self.names_asked = false;
        self.names_known = false;
        self.unfetched.clear();
        if std::mem::take(&mut self.info_timed_out) {
            self.asked = false;
        }
    }
}

/// `<state>/t0/repo_names.json`: the apparent → canonical names last known.
pub fn names_path(state_dir: &Path) -> PathBuf {
    state_dir.join("t0").join("repo_names.json")
}

/// End of the `mod dump_repo_mapping ""` job (`map` `None`: failed, e.g. WORKSPACE mode, or timed out; `cancelled`:
/// asked again on the next use of a repository).
pub struct NamesEnd {
    pub map: Option<std::collections::BTreeMap<String, String>>,
    pub cancelled: bool,
    pub timed_out: bool,
}

struct NamesBody {
    tx: Sender<Msg>,
    out: Vec<u8>,
    watch: Watch,
}

impl JobBody for NamesBody {
    fn command(&mut self, _cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        self.out.clear();
        self.watch.start();
        Ok(gd_bazel_cli::mod_dump_repo_mapping(&[""]))
    }

    fn stdout(&mut self, chunk: &[u8]) {
        if self.out.len() < (16 << 20) {
            self.out.extend_from_slice(chunk);
        }
    }

    fn finished(&mut self, end: &AttemptEnd) -> After {
        if end.disposition != Disposition::Final && !end.cancelled {
            return After::Done;
        }
        let map = (end.code == Some(0))
            .then(|| gd_bazel_cli::mod_out::parse_dump_repo_mapping(&String::from_utf8_lossy(&self.out), 1).ok())
            .flatten()
            .and_then(|v| v.into_iter().next());
        // A cancel by the index driver's time limit is a failure, not a cancel.
        let timed_out = self.watch.timed_out();
        let end = NamesEnd { map, cancelled: end.cancelled && !timed_out, timed_out };
        let _ = self.tx.send(Msg::Names(end));
        After::Done
    }
}

/// End of the `bazel info output_base` job.
pub struct InfoEnd {
    pub output_base: Option<String>,
    pub timed_out: bool,
}

struct InfoBody {
    tx: Sender<Msg>,
    out: Vec<u8>,
    watch: Watch,
}

impl JobBody for InfoBody {
    fn command(&mut self, _cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        self.out.clear();
        self.watch.start();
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
        let _ = self.tx.send(Msg::Info(InfoEnd { output_base: ob, timed_out: self.watch.timed_out() }));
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

/// The fetched repository among `name`, `name+`, `name~` (canonical spellings of Bazel 8 / 7 for a module): a directory
/// with a marker file, or a symlink into the repo contents cache (Bazel 9.3: no marker, [`marker_hash`]).
pub fn fetched_repo(output_base: &Path, name: &str) -> Option<String> {
    let ext = output_base.join("external");
    let base = name.trim_start_matches('@');
    let mut cands = vec![base.to_string()];
    if !base.ends_with(['+', '~']) {
        cands.push(format!("{base}+"));
        cands.push(format!("{base}~"));
    }
    cands.into_iter().find(|c| ext.join(c).is_dir() && marker_hash(output_base, c).is_some())
}

impl Driver {
    /// A request named `@repo` (implicit indexing when fetched). `repo` is canonical (`@@rules_java+//…` keys of the
    /// read handlers) or apparent (`@rules_java`, typed labels): apparent names resolve through the repository mapping,
    /// so the output base and the mapping are asked for first.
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
        let Some(ob) = self.ext.output_base.clone().filter(|_| self.ext.names_known) else {
            self.ext.waiting.insert(name);
            self.ask_output_base();
            self.ask_names();
            return;
        };
        // The mapping's canonical name (`""`: the root module's own name, the main repository), else the name itself
        // and the `name+`/`name~` spellings of a module (WORKSPACE mode, names learned nowhere).
        let mapped = self.query.repos().canonical(&name);
        if mapped.as_deref() == Some("") {
            return;
        }
        match fetched_repo(&ob, mapped.as_deref().unwrap_or(&name)) {
            Some(canonical) if !self.ext.indexed.contains(&canonical) => {
                self.queue_full(canonical, "fetched external repository".into());
                self.pump();
            }
            Some(canonical) => self.reindex_if_refetched(&canonical),
            None => {
                self.ext.unfetched.insert(name);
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
        let watch = Watch::default();
        let job =
            self.lanes.submit(spec, Box::new(InfoBody { tx: self.tx.clone(), out: Vec::new(), watch: watch.clone() }));
        self.ext.info_job = Some((job, watch));
    }

    pub(crate) fn on_info(&mut self, e: InfoEnd) {
        self.ext.info_job = None;
        self.ext.output_base = e.output_base.map(PathBuf::from);
        if self.ext.output_base.is_none() {
            if e.timed_out {
                // Not asked again before the lockfile changes (`mapping_changed`): it would hold the lane again.
                self.ext.info_timed_out = true;
            } else {
                self.ext.asked = false;
            }
            return;
        }
        self.retry_waiting();
    }

    /// Stops the indexer's `info` / `mod dump_repo_mapping` job once it ran longer than its time limit (every tick).
    pub(crate) fn check_ext_timeouts(&mut self, now: Instant) {
        let limits = [
            (self.ext.info_job.clone(), timeouts::INFO_S, "bazel info output_base"),
            (self.ext.names_job.clone(), timeouts::MOD_DUMP_REPO_MAPPING_S, "mod dump_repo_mapping"),
        ];
        for (job, secs, what) in limits {
            if let Some((id, watch)) = job
                && watch.expire(now, Duration::from_secs(secs))
            {
                crate::lifecycle::log::line(&format!("index: {what} timed out after {secs} s: stopped"));
                self.lanes.cancel(id);
            }
        }
    }

    /// Asks for the root module's repository mapping (once per daemon run and lockfile state).
    pub(crate) fn ask_names(&mut self) {
        if self.ext.names_asked || !self.shared.may_run() {
            return;
        }
        self.ext.names_asked = true;
        let mut spec = JobSpec::new(JobKind::Index, "Index: repository names", Prio::P2);
        spec.lane = LaneChoice::Main;
        let watch = Watch::default();
        let body = NamesBody { tx: self.tx.clone(), out: Vec::new(), watch: watch.clone() };
        let job = self.lanes.submit(spec, Box::new(body));
        self.ext.names_job = Some((job, watch));
    }

    pub(crate) fn on_names(&mut self, e: NamesEnd) {
        self.ext.names_job = None;
        if e.cancelled {
            // Not an answer (job.cancel, shutdown): the waiting touches keep waiting; the next use asks again.
            self.ext.names_asked = false;
            return;
        }
        self.ext.names_known = true;
        match e.map {
            Some(map) => {
                crate::lifecycle::log::line(&format!("index: repository mapping: {} names", map.len()));
                self.query.repos().replace(map);
                self.save_names();
            }
            None if e.timed_out => {
                crate::lifecycle::log::line(&format!(
                    "index: mod dump_repo_mapping timed out after {} s: repository names are taken as typed",
                    timeouts::MOD_DUMP_REPO_MAPPING_S
                ));
            }
            None => {
                crate::lifecycle::log::line(
                    "index: mod dump_repo_mapping failed (WORKSPACE mode?): repository names are taken as typed",
                );
            }
        }
        self.retry_waiting();
    }

    /// Records an apparent name learned from a package list.
    pub(crate) fn learn_name(&mut self, apparent: &str, canonical: &str) {
        if self.query.repos().learn(apparent, canonical) {
            self.save_names();
        }
    }

    fn save_names(&self) {
        let path = names_path(&self.cfg.state_dir);
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(bytes) = serde_json::to_vec(&self.query.repos().all())
            && let Err(e) = crate::lifecycle::write_atomic(&path, &bytes)
        {
            crate::lifecycle::log::line(&format!("index: cannot write {}: {e}", path.display()));
        }
    }

    /// Touches that waited for the output base and the mapping.
    fn retry_waiting(&mut self) {
        if self.ext.output_base.is_none() || !self.ext.names_known {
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
        self.ask_names();
        let mapped = self.query.repos().canonical(&r);
        if mapped.as_deref() == Some("") {
            return Err(format!("@{r} is the main repository"));
        }
        let key = if let Some(c) = mapped {
            c
        } else if self.ext.output_base.as_deref().and_then(|ob| fetched_repo(ob, &r)).is_some()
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

    /// Bazel 9.3.3 on ws-multilang: `external/rules_java+` is a symlink into the repo contents cache and there is no
    /// `@rules_java+.marker`; the repository was taken as not fetched, so `@rules_java//` never indexed it.
    #[cfg(unix)]
    #[test]
    fn repositories_of_the_contents_cache_are_fetched() {
        let ob = tmp("cache");
        let cache = ob.join("cache");
        for d in ["a", "b"] {
            std::fs::create_dir_all(cache.join(d)).unwrap();
        }
        let link = ob.join("external").join("rules_cc+");
        std::os::unix::fs::symlink(cache.join("a"), &link).unwrap();
        assert_eq!(fetched_repo(&ob, "rules_cc").as_deref(), Some("rules_cc+"));
        assert_eq!(fetched_repo(&ob, "@rules_cc+").as_deref(), Some("rules_cc+"));
        // A plain directory without a marker is not (a fetch in progress); a dangling link neither.
        assert_eq!(fetched_repo(&ob, "rules_java"), None);
        std::os::unix::fs::symlink(cache.join("gone"), ob.join("external").join("x+")).unwrap();
        assert_eq!(fetched_repo(&ob, "x"), None);
        // Fetched again into other contents: the link's target changes, and so does the hash.
        let mut st = ExtState { output_base: Some(ob.clone()), ..Default::default() };
        st.indexed("rules_cc+");
        let names: BTreeSet<String> = ["rules_cc+".to_string()].into();
        assert!(st.stale_among(&names).is_empty(), "unchanged");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(cache.join("b"), &link).unwrap();
        assert!(st.refetched("rules_cc+"));
        let _ = std::fs::remove_dir_all(&ob);
    }

    /// The indexer's `info` / `mod dump_repo_mapping` jobs: the clock starts when the lanes start the command, the
    /// time limit fires once, and a timed-out mapping is a failure (names as typed), not a cancel.
    #[test]
    fn watched_jobs_expire_once_after_their_start() {
        let w = Watch::default();
        let now = Instant::now();
        assert!(!w.expire(now + Duration::from_secs(3600), Duration::from_secs(1)), "queued: not started");
        w.start();
        let start = Instant::now();
        assert!(!w.expire(start, Duration::from_secs(120)));
        assert!(w.expire(start + Duration::from_secs(121), Duration::from_secs(120)));
        assert!(!w.expire(start + Duration::from_secs(500), Duration::from_secs(120)), "once");
        assert!(w.timed_out());
        let (tx, rx) = std::sync::mpsc::channel();
        let mut body = NamesBody { tx, out: Vec::new(), watch: w };
        let end = AttemptEnd {
            job: 1,
            attempt: 1,
            lane: crate::lanes::LaneKind::Main,
            code: None,
            status: gd_bazel_cli::BazelStatus::Killed,
            disposition: Disposition::Final,
            cancelled: true,
            preempted: false,
            wall: Duration::from_secs(121),
            error: None,
            stderr_tail: String::new(),
        };
        body.finished(&end);
        match rx.try_recv() {
            Ok(Msg::Names(n)) => assert!(n.map.is_none() && !n.cancelled && n.timed_out),
            _ => panic!("no names end"),
        }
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
