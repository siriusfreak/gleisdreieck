//! The T2 scope and its closure estimate (docs/DESIGN-v3-daemon.md §5.4.3, S-2, S-16) and `scope.suggest` (§4.9 #45).
//!
//! The scope is the project view's `derived_patterns` evaluated **against the T1 index** (`Snapshot::scope_iter`, no
//! expansion query), with Bazel's wildcard rules applied: `manual` targets only when named explicitly (or tests with
//! `allow_manual_targets_sync`), `no-ide` targets never (the sync build filters them). Patterns of external
//! repositories the index does not hold are passed to Bazel verbatim. The **closure** — what the aspect really
//! analyses — is estimated by BFS over the dependency CSR (`closure_size`, cap 2 × `largeRepoTargets`); a closure
//! above `largeRepoTargets`, or a missing / whole-repository view in a repository larger than that, stops an
//! automatic sync (the guard).

use gd_index::TargetFlags;
use gd_label::patterns::TargetPattern;
use gd_store::{CancelToken, Snapshot, TargetId};
use std::collections::BTreeSet;

/// The scope of a sync.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    /// Target ids (in package order).
    pub ids: Vec<TargetId>,
    /// Their Bazel labels (`//p:n`, `@@repo//p:n`).
    pub labels: Vec<String>,
    /// Include patterns of external repositories without indexed targets (passed verbatim).
    pub external: Vec<String>,
    /// Fingerprint of the scope (labels, external patterns, excludes).
    pub key: u64,
}

/// Scope labels are kept by [`compute`] up to this many targets; a larger scope (a missing or `//...` view in a
/// 1 M–5 M-target repository, which the closure guard stops anyway) keeps only its ids (4 B each instead of ≈ 75 B)
/// until [`Scope::ensure_labels`] is called for a sync that really starts (S-16).
pub const EAGER_LABELS: usize = 250_000;

impl Scope {
    /// Targets + verbatim patterns.
    pub fn len(&self) -> usize {
        self.ids.len() + self.external.len()
    }

    /// Nothing to analyse.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.external.is_empty()
    }

    /// Materialises `labels` (aligned with `ids`) when [`compute`] did not keep them.
    pub fn ensure_labels(&mut self, snap: &Snapshot) {
        if self.labels.len() == self.ids.len() {
            return;
        }
        let mut ids = Vec::with_capacity(self.ids.len());
        let mut labels = Vec::with_capacity(self.ids.len());
        for &id in &self.ids {
            if let Ok(b) = snap.brief(id) {
                ids.push(id);
                labels.push(bazel_label(&b.label));
            }
        }
        self.ids = ids;
        self.labels = labels;
    }
}

/// fnv1a64 fed piecewise (the scope key without joining millions of labels into one string).
struct Fnv(u64);

impl Fnv {
    fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn feed_joined<'a>(&mut self, items: impl Iterator<Item = &'a str>) {
        for (i, s) in items.enumerate() {
            if i > 0 {
                self.feed(b"\n");
            }
            self.feed(s.as_bytes());
        }
    }
}

/// A Bazel label of an index label (`@@//p:n` → `//p:n`).
pub fn bazel_label(label: &str) -> String {
    match label.strip_prefix("@@//").or_else(|| label.strip_prefix("@//")) {
        Some(rest) => format!("//{rest}"),
        None => label.to_string(),
    }
}

/// `patterns` with apparent repository names (`@rules_java//java/...`) replaced by the canonical ones the index keys
/// external repositories by (`@@rules_java+//java/...`; `//…` for the root module's own name), so that they select the
/// indexed targets of the repository instead of passing through unmatched. Unknown names and WORKSPACE mode (no
/// mapping) leave a pattern as written.
pub fn canonical_patterns(patterns: &[TargetPattern], m: &gd_label::RepoMapping) -> Vec<TargetPattern> {
    patterns
        .iter()
        .map(|p| {
            let text = p.text.trim();
            let canonical = crate::query::repos::rewrite(text, |name| m.canonical_of(name).map(str::to_string));
            TargetPattern { exclude: p.exclude, text: canonical.map_or_else(|| p.text.clone(), |r| r.label) }
        })
        .collect()
}

/// A pattern names one target (no wildcard).
fn is_single(p: &TargetPattern) -> bool {
    let t = p.text.trim();
    !(t.ends_with("...") || t.ends_with(":all") || t.ends_with(":*") || t.ends_with(":all-targets"))
}

fn external_repo(p: &TargetPattern) -> Option<&str> {
    let t = p.text.trim();
    let rest = t.strip_prefix("@@").or_else(|| t.strip_prefix('@'))?;
    let (repo, _) = rest.split_once("//")?;
    (!repo.is_empty()).then_some(repo)
}

/// The scope of `patterns` in `snap` (see the module docs).
pub fn compute(snap: &Snapshot, patterns: &[TargetPattern], allow_manual: bool) -> Scope {
    let explicit: BTreeSet<String> = patterns
        .iter()
        .filter(|p| !p.exclude && is_single(p))
        .map(|p| bazel_label(&gd_index::display_label(p.text.trim())))
        .collect();
    let mut scope = Scope::default();
    let mut seen_repos: BTreeSet<String> = BTreeSet::new();
    let mut key = Fnv::new();
    for id in snap.scope_iter(patterns) {
        let Ok(b) = snap.brief(id) else { continue };
        let label = bazel_label(&b.label);
        let f = b.flags;
        if f.has(TargetFlags::NO_IDE) {
            continue;
        }
        if f.has(TargetFlags::MANUAL) && !explicit.contains(&label) && !(allow_manual && f.has(TargetFlags::TEST)) {
            continue;
        }
        if let Some(rest) = label.strip_prefix("@@").or_else(|| label.strip_prefix('@'))
            && let Some((repo, _)) = rest.split_once("//")
        {
            seen_repos.insert(repo.to_string());
        }
        if !scope.ids.is_empty() {
            key.feed(b"\n");
        }
        key.feed(label.as_bytes());
        scope.ids.push(id);
        if scope.ids.len() <= EAGER_LABELS {
            scope.labels.push(label);
        } else if !scope.labels.is_empty() {
            scope.labels = Vec::new();
        }
    }
    for p in patterns.iter().filter(|p| !p.exclude) {
        if let Some(repo) = external_repo(p)
            && !seen_repos.contains(repo.trim_end_matches('+'))
            && !seen_repos.contains(repo)
        {
            scope.external.push(p.text.trim().to_string());
        }
    }
    let excludes: Vec<String> = patterns.iter().filter(|p| p.exclude).map(|p| format!("-{}", p.text.trim())).collect();
    // = fnv1a64(labels.join("\n") + "\0" + external.join("\n") + "\0" + excludes.join("\n")).
    key.feed(b"\0");
    key.feed_joined(scope.external.iter().map(String::as_str));
    key.feed(b"\0");
    key.feed_joined(excludes.iter().map(String::as_str));
    scope.key = key.0;
    scope
}

/// The closure estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Estimate {
    /// Targets in scope.
    pub scope: u64,
    /// Targets in the analysis closure (≥ scope; external nodes count).
    pub closure: u64,
    /// The BFS stopped at the cap.
    pub capped: bool,
}

/// `closure_size(scope, depth = import_depth, cap = 2 × large)`.
pub fn estimate(snap: &Snapshot, ids: &[TargetId], import_depth: i32, large: u64, t: &CancelToken) -> Estimate {
    let depth = u32::try_from(import_depth).ok();
    let cap = large.saturating_mul(2).max(1);
    let (closure, capped) = snap.closure_size(ids, depth, cap, t).unwrap_or((ids.len() as u64, false));
    Estimate { scope: ids.len() as u64, closure: closure.max(ids.len() as u64), capped }
}

/// The patterns select the whole main repository (`//...` without excludes narrowing it).
pub fn whole_repo(patterns: &[TargetPattern]) -> bool {
    patterns.iter().any(|p| !p.exclude && matches!(p.text.trim(), "//..." | "@//..." | "@@//..." | "//:all" | "..."))
}

/// Why the guard stops a sync (`None` = it may start). `view_missing`: no project view existed (the default was
/// used); `index_targets`: targets in the whole index.
pub fn guard(est: &Estimate, large: u64, view_missing: bool, whole: bool, index_targets: u64) -> Option<String> {
    if est.closure > large {
        let approx = if est.capped { "more than " } else { "≈ " };
        return Some(format!(
            "This scope analyses {approx}{} targets ({} in scope). Choose a smaller project scope for analysis.",
            super::group_thousands(est.closure),
            super::group_thousands(est.scope)
        ));
    }
    if (view_missing || whole) && index_targets > large {
        let why = if view_missing { "There is no project view" } else { "The project view selects //..." };
        return Some(format!(
            "{why} in a repository of {} targets. Choose a smaller project scope for analysis.",
            super::group_thousands(index_targets)
        ));
    }
    None
}

/// The actions of the guard notification (§5.4.3).
pub fn guard_actions() -> Vec<gd_proto::UiAction> {
    vec![
        super::action("Suggest scope", "suggest-scope"),
        super::action("Reduce import depth", "open-project-view"),
        super::action("Open project view", "open-project-view"),
        super::action("Sync anyway", "sync"),
    ]
}

/// Package directories of workspace-relative files (their owning package from the index, else the nearest indexed
/// ancestor package, else the file's directory).
pub fn packages_of_files(snap: &Snapshot, files: &[String]) -> BTreeSet<String> {
    let t = CancelToken::new();
    let mut out = BTreeSet::new();
    for f in files {
        let f = gd_core::paths::normalize(f.trim_start_matches('/'));
        let mut pkg = None;
        if let Ok(owners) = snap.owners(&f, &t) {
            pkg = owners.iter().find_map(|id| snap.brief(*id).ok()).map(|b| {
                let l = bazel_label(&b.label);
                l.trim_start_matches("//").split_once(':').map_or(String::new(), |(p, _)| p.to_string())
            });
        }
        let pkg = pkg.unwrap_or_else(|| {
            let mut dir = gd_core::paths::parent(&f).unwrap_or_default().to_string();
            loop {
                if snap.package("", &dir).is_some() || dir.is_empty() {
                    break dir;
                }
                dir = gd_core::paths::parent(&dir).unwrap_or_default().to_string();
            }
        });
        out.insert(pkg);
    }
    out
}

/// A `.bazelproject` text for these directories (`directories:` + `derive_targets_from_directories`).
pub fn view_text(dirs: &BTreeSet<String>) -> String {
    let mut s = String::from("# Suggested by gleisdreieck: the packages of the files you work on.\ndirectories:\n");
    let mut list: Vec<&String> = dirs.iter().collect();
    // Drop directories below another listed one.
    list.retain(|d| !dirs.iter().any(|o| o != *d && (o.is_empty() || d.starts_with(&format!("{o}/")))));
    for d in list {
        s.push_str("  ");
        s.push_str(if d.is_empty() { "." } else { d });
        s.push('\n');
    }
    s.push_str("\nderive_targets_from_directories: true\n");
    s
}

/// The patterns of a directory list.
pub fn dir_patterns(dirs: &BTreeSet<String>) -> Vec<TargetPattern> {
    dirs.iter()
        .map(|d| TargetPattern {
            exclude: false,
            text: if d.is_empty() { "//...".to_string() } else { format!("//{d}/...") },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pat(s: &str) -> TargetPattern {
        gd_label::patterns::parse_pattern(s).unwrap()
    }

    #[test]
    fn labels_patterns_and_guard() {
        assert_eq!(bazel_label("@@//a:b"), "//a:b");
        assert_eq!(bazel_label("@@r+//a:b"), "@@r+//a:b");
        assert!(is_single(&pat("//a:b")));
        assert!(!is_single(&pat("//a/...")));
        assert_eq!(external_repo(&pat("@maven//:x")), Some("maven"));
        assert_eq!(external_repo(&pat("//a:b")), None);
        assert!(whole_repo(&[pat("//...")]));
        assert!(!whole_repo(&[pat("//a/...")]));
        let est = Estimate { scope: 20, closure: 150_001, capped: false };
        assert!(guard(&est, 100_000, false, false, 1).unwrap().contains("150,001 targets (20 in scope)"));
        let small = Estimate { scope: 20, closure: 50, capped: false };
        assert!(guard(&small, 100_000, false, false, 1_000_000).is_none());
        assert!(guard(&small, 100_000, true, false, 1_000_000).is_some());
        assert!(guard(&small, 100_000, false, true, 10).is_none(), "//... of a small repository is fine");
    }

    #[test]
    fn apparent_patterns_become_canonical() {
        let mut m = gd_label::RepoMapping::main_only("/ws");
        m.mode = gd_label::RepoMode::Bzlmod;
        m.apparent_to_canonical.insert("rules_java".into(), "rules_java+".into());
        m.apparent_to_canonical.insert("ws".into(), String::new());
        let pats = [pat("@rules_java//java/..."), pat("-@rules_java//java/private/..."), pat("@ws//a:b"), pat("@x//y")];
        let got: Vec<(bool, String)> = canonical_patterns(&pats, &m).into_iter().map(|p| (p.exclude, p.text)).collect();
        assert_eq!(
            got,
            vec![
                (false, "@@rules_java+//java/...".to_string()),
                (true, "@@rules_java+//java/private/...".to_string()),
                (false, "//a:b".to_string()),
                (false, "@x//y".to_string()),
            ]
        );
    }

    #[test]
    fn streamed_key_equals_the_joined_hash() {
        let labels = ["//a:b", "//a:c", "@@r+//x:y"];
        let external = ["@maven//..."];
        let excludes = ["-//a/skip/..."];
        let mut k = Fnv::new();
        for (i, l) in labels.iter().enumerate() {
            if i > 0 {
                k.feed(b"\n");
            }
            k.feed(l.as_bytes());
        }
        k.feed(b"\0");
        k.feed_joined(external.iter().copied());
        k.feed(b"\0");
        k.feed_joined(excludes.iter().copied());
        let joined = format!("{}\u{0}{}\u{0}{}", labels.join("\n"), external.join("\n"), excludes.join("\n"));
        assert_eq!(k.0, gd_core::fnv1a64(joined.as_bytes()), "resume records keep their keys");
        let mut e = Fnv::new();
        e.feed_joined(std::iter::empty());
        assert_eq!(e.0, gd_core::fnv1a64(b""));
    }

    #[test]
    fn suggested_view() {
        let dirs: BTreeSet<String> = ["a/b".to_string(), "a/b/c".to_string(), "x".to_string()].into();
        let t = view_text(&dirs);
        assert!(t.contains("  a/b\n  x\n"), "{t}");
        assert!(!t.contains("a/b/c"));
        assert_eq!(dir_patterns(&dirs).len(), 3);
    }
}
