//! What the document indexer may give OpenIDEA (0.1.61, `crates/ide-host/src/plugins/navigation.rs`):
//!
//! - per document: at most 4 096 definitions + references ([`HOST_MAX_ANCHORS`]) and 4 096 markers, keys of 1 to
//!   1 024 bytes, every range inside the text (line = `\n`-separated line, column = UTF-16 units ≤ the line's length,
//!   start ≤ end), and at most 2 MiB of output (`key.len() + 32` per anchor). One bad anchor rejects the whole
//!   document with "invalid navigation anchors" ([`sanitize`] drops bad anchors instead);
//! - per plugin, project and window: at most 20 000 documents with anchors ([`HOST_MAX_FILES`], further ones are
//!   skipped silently) and 200 000 associations ([`HOST_MAX_ASSOCIATIONS`], every further document is skipped with a
//!   warning in the IDE log — 54 000 of them in one large repository).
//!
//! [`NavBudget`] keeps the plugin well inside the per-project bounds: it counts what it gave the host per document
//! and degrades (definitions only, then nothing) once a budget is used up. Files in the synced scope (the project
//! view's directories), `.bzl` files and workspace files get the whole budget; other files at most half of it, so
//! the synced scope keeps room in a monorepo whatever order the host indexes files in.

use gd_core::paths;
use openidea_plugin::Range;
use openidea_plugin::indexing::{Anchor, Edges};
use std::collections::{BTreeMap, HashMap};

/// Definitions + references per document (`navigation::MAX_EDGES`).
pub const HOST_MAX_ANCHORS: usize = 4096;
/// Markers per document.
pub const HOST_MAX_MARKERS: usize = 4096;
/// Key length in bytes.
pub const HOST_MAX_KEY: usize = 1024;
/// Output bytes per document (`ide_lsp::MAX_INJECTED_DOCUMENT_BYTES`), counted as `key.len() + 32` per anchor.
pub const HOST_MAX_DOCUMENT_BYTES: usize = 2 << 20;
/// Documents with anchors per plugin, project and window (`navigation::MAX_FILES`).
pub const HOST_MAX_FILES: usize = 20_000;
/// Associations per plugin, project and window (`navigation::MAX_GRAPH_EDGES`).
pub const HOST_MAX_ASSOCIATIONS: usize = 200_000;

/// Documents the plugin gives anchors to, per project (10 % below the host's bound).
pub const FILE_BUDGET: usize = 18_000;
/// Associations the plugin gives, per project (20 % below the host's bound).
pub const ANCHOR_BUDGET: usize = 160_000;

/// Whether every position of `range` lies inside `lines` (UTF-16 lengths of the `\n`-separated lines) and start ≤ end.
fn valid_range(lines: &[usize], r: &Range) -> bool {
    let pos = |line: u32, col: u32| lines.get(line as usize).is_some_and(|&len| col as usize <= len);
    pos(r.start.line, r.start.character)
        && pos(r.end.line, r.end.character)
        && (r.start.line, r.start.character) <= (r.end.line, r.end.character)
}

fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= HOST_MAX_KEY
}

/// Drops every anchor the host would reject and cuts the lists to the host's per-document bounds (definitions
/// first), so that one odd construct never costs the whole file. Aliases are not used by this plugin and dropped.
pub fn sanitize(text: &str, e: Edges) -> Edges {
    let lines: Vec<usize> = text.split('\n').map(|l| l.encode_utf16().count()).collect();
    let ok = |a: &Anchor| valid_key(&a.key) && valid_range(&lines, &a.range);
    let mut bytes = 0usize;
    let mut fits = |a: &Anchor| {
        bytes += a.key.len() + 32;
        bytes <= HOST_MAX_DOCUMENT_BYTES
    };
    let mut definitions: Vec<Anchor> = e.definitions.into_iter().filter(ok).take(HOST_MAX_ANCHORS).collect();
    definitions.retain(&mut fits);
    let room = HOST_MAX_ANCHORS - definitions.len();
    let mut references: Vec<Anchor> = e.references.into_iter().filter(ok).take(room).collect();
    references.retain(&mut fits);
    let mut markers: Vec<Anchor> = e.markers.into_iter().filter(ok).take(HOST_MAX_MARKERS).collect();
    markers.retain(&mut fits);
    Edges { definitions, references, aliases: Vec::new(), markers }
}

/// The host's check of one document (a replica of `navigation::validate_edges` for the parts this plugin emits).
pub fn host_accepts(text: &str, e: &Edges) -> bool {
    let lines: Vec<usize> = text.split('\n').map(|l| l.encode_utf16().count()).collect();
    let bytes: usize = e.definitions.iter().chain(&e.references).chain(&e.markers).map(|a| a.key.len() + 32).sum();
    bytes <= HOST_MAX_DOCUMENT_BYTES
        && e.aliases.is_empty()
        && e.definitions.len() + e.references.len() <= HOST_MAX_ANCHORS
        && e.markers.len() <= HOST_MAX_MARKERS
        && e.definitions
            .iter()
            .chain(&e.references)
            .chain(&e.markers)
            .all(|a| valid_key(&a.key) && valid_range(&lines, &a.range))
}

fn count(e: &Edges) -> usize {
    e.definitions.len() + e.references.len() + e.markers.len()
}

/// One document the host holds anchors of.
#[derive(Debug, Clone, Copy)]
struct Entry {
    anchors: usize,
    in_scope: bool,
}

/// The budget of one project root.
#[derive(Debug, Default)]
struct RootBudget {
    files: HashMap<String, Entry>,
    anchors: usize,
    /// Of which outside the synced scope.
    out_files: usize,
    out_anchors: usize,
    /// Documents given fewer anchors than they have (definitions only or none), since the plugin started.
    degraded: usize,
    /// Whether the budget note was logged.
    logged: bool,
}

impl RootBudget {
    fn remove(&mut self, path: &str) {
        if let Some(e) = self.files.remove(path) {
            self.anchors -= e.anchors;
            if !e.in_scope {
                self.out_files -= 1;
                self.out_anchors -= e.anchors;
            }
        }
    }

    fn fits(&self, n: usize, in_scope: bool) -> bool {
        let total = self.files.len() < FILE_BUDGET && self.anchors + n <= ANCHOR_BUDGET;
        total && (in_scope || (self.out_files < FILE_BUDGET / 2 && self.out_anchors + n <= ANCHOR_BUDGET / 2))
    }

    fn insert(&mut self, path: &str, anchors: usize, in_scope: bool) {
        self.files.insert(path.to_string(), Entry { anchors, in_scope });
        self.anchors += anchors;
        if !in_scope {
            self.out_files += 1;
            self.out_anchors += anchors;
        }
    }
}

/// What a document got from [`NavBudget::admit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admitted {
    /// Everything.
    All,
    /// Its definitions only (the budget had no room for its references).
    Definitions,
    /// Nothing.
    None,
}

/// Per-project budgets of the document index (module docs).
#[derive(Debug, Default)]
pub struct NavBudget {
    roots: BTreeMap<String, RootBudget>,
}

impl NavBudget {
    /// Admits a document's (sanitized) edges within the budget of `root`, replacing what the document had.
    pub fn admit(&mut self, root: &str, path: &str, in_scope: bool, e: Edges) -> (Edges, Admitted) {
        let r = self.roots.entry(root.to_string()).or_default();
        r.remove(path);
        let n = count(&e);
        if n == 0 {
            return (e, Admitted::All);
        }
        if r.fits(n, in_scope) {
            r.insert(path, n, in_scope);
            return (e, Admitted::All);
        }
        r.degraded += 1;
        let defs = e.definitions.len();
        if defs > 0 && r.fits(defs, in_scope) {
            r.insert(path, defs, in_scope);
            let e =
                Edges { definitions: e.definitions, references: Vec::new(), aliases: Vec::new(), markers: Vec::new() };
            return (e, Admitted::Definitions);
        }
        (Edges::default(), Admitted::None)
    }

    /// Forgets a removed document (or everything below a removed directory).
    pub fn forget(&mut self, path: &str) {
        for r in self.roots.values_mut() {
            let gone: Vec<String> =
                r.files.keys().filter(|p| *p == path || paths::is_within(path, p)).cloned().collect();
            for p in gone {
                r.remove(&p);
            }
        }
    }

    /// Drops a closed project.
    pub fn forget_root(&mut self, root: &str) {
        self.roots.remove(root);
    }

    /// Whether every document of `root` indexed so far got all of its anchors.
    pub fn complete(&self, root: &str) -> bool {
        self.roots.get(root).is_none_or(|r| r.degraded == 0)
    }

    /// `(documents, anchors, degraded documents)` of `root`.
    pub fn stats(&self, root: &str) -> (usize, usize, usize) {
        self.roots.get(root).map_or((0, 0, 0), |r| (r.files.len(), r.anchors, r.degraded))
    }

    /// `true` the first time `root` degrades a document (log once).
    pub fn take_note(&mut self, root: &str) -> bool {
        match self.roots.get_mut(root) {
            Some(r) if r.degraded > 0 && !r.logged => {
                r.logged = true;
                true
            }
            _ => false,
        }
    }
}

/// Whether `path` (absolute, normalized) is in the synced scope of `root`: `.bzl` and workspace files always,
/// others when inside an included and outside every excluded directory of the project view; everything while the
/// view is unknown (daemon mode, before the first sync).
pub fn in_scope(view: Option<&gd_projectview::ProjectView>, root: &str, path: &str) -> bool {
    let name = paths::file_name(path);
    if name.ends_with(".bzl") || name.starts_with("MODULE.bazel") || name.starts_with("WORKSPACE") {
        return true;
    }
    let Some(view) = view else { return true };
    let Some(rel) = path.strip_prefix(root.trim_end_matches('/')).map(|r| r.trim_start_matches('/')) else {
        return false;
    };
    let under = |dir: &str| {
        let d = dir.trim_matches('/');
        d.is_empty() || d == "." || rel == d || rel.starts_with(&format!("{d}/"))
    };
    let mut included = false;
    for d in view.directories.iter().filter(|d| under(&d.value)) {
        if d.excluded {
            return false;
        }
        included = true;
    }
    included || view.directories.is_empty()
}

/// The indexer's last step: [`sanitize`], then the project's budget. Logs once per project when the budget starts to
/// degrade documents (the IDE log, no paths).
pub fn admit(p: &mut crate::state::Gleisdreieck, path: &str, text: &str, e: Edges) -> Edges {
    let e = sanitize(text, e);
    if count(&e) == 0 && p.nav_budget.roots.is_empty() {
        return e;
    }
    let path = paths::normalize(path);
    let Some(root) = crate::editor::starlark::host_fs(&path).root().map(str::to_string) else { return e };
    let view = crate::world::project_view(p, &root);
    let scoped = in_scope(view, &root, &path);
    let (e, _) = p.nav_budget.admit(&root, &path, scoped, e);
    if p.nav_budget.take_note(&root) {
        let (files, anchors, _) = p.nav_budget.stats(&root);
        openidea_plugin::host::log(
            openidea_plugin::LogLevel::Info,
            &format!(
                "gleisdreieck: the document index of this project is full ({files} files, {anchors} anchors; OpenIDEA \
                 keeps at most {HOST_MAX_FILES} files and {HOST_MAX_ASSOCIATIONS} anchors per plugin): further \
                 BUILD/.bzl files get their definitions only or nothing. Find Usages and Rename across files cover the \
                 synced directories and .bzl files first; Rename then also edits label strings itself."
            ),
        );
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::Position;

    fn a(key: &str, l0: u32, c0: u32, l1: u32, c1: u32) -> Anchor {
        Anchor { key: key.to_string(), range: Range::new(Position::new(l0, c0), Position::new(l1, c1)) }
    }

    fn edges(definitions: Vec<Anchor>, references: Vec<Anchor>) -> Edges {
        Edges { definitions, references, aliases: Vec::new(), markers: Vec::new() }
    }

    /// The host's rules, case by case: UTF-16 columns, CRLF (the `\r` belongs to the line), the last line without a
    /// newline, tabs, empty and over-long keys, reversed ranges, lines past the end.
    #[test]
    fn sanitize_drops_exactly_what_the_host_rejects() {
        let text = "x = \"ü😀\"\r\n\tname\nlast";
        let good = vec![
            a("k1", 0, 5, 0, 8),   // ü😀 is 3 UTF-16 units
            a("k2", 0, 10, 0, 10), // the \r counts: line 0 has 10 units
            a("k3", 1, 1, 1, 5),   // after the tab
            a("k4", 2, 0, 2, 4),   // the last line
            a("k5", 0, 0, 2, 0),   // multi-line
        ];
        let bad = vec![
            a("", 0, 0, 0, 1),
            a(&"k".repeat(HOST_MAX_KEY + 1), 0, 0, 0, 1),
            a("past-eol", 1, 0, 1, 6),
            a("past-eof", 3, 0, 3, 0),
            a("reversed", 0, 4, 0, 2),
            a("bytes-not-units", 0, 0, 0, 11),
        ];
        let mut refs = good.clone();
        refs.extend(bad.clone());
        let raw = edges(bad, refs);
        assert!(!host_accepts(text, &raw));
        let e = sanitize(text, raw);
        assert!(host_accepts(text, &e));
        assert!(e.definitions.is_empty());
        let keys: Vec<&str> = e.references.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["k1", "k2", "k3", "k4", "k5"]);
    }

    #[test]
    fn sanitize_keeps_the_per_document_bounds() {
        let text = "x\n";
        let many = |n: usize, k: &str| (0..n).map(|i| a(&format!("{k}{i}"), 0, 0, 0, 1)).collect::<Vec<_>>();
        let e = sanitize(text, edges(many(3000, "d"), many(3000, "r")));
        assert_eq!(e.definitions.len(), 3000);
        assert_eq!(e.references.len(), HOST_MAX_ANCHORS - 3000);
        assert!(host_accepts(text, &e));
        // 2 MiB of keys.
        let long =
            |n: usize, k: char| (0..n).map(|i| a(&format!("{i}{}", k.to_string().repeat(1000)), 0, 0, 0, 1)).collect();
        let e = sanitize(text, edges(long(1500, 'd'), long(1500, 'r')));
        assert!(host_accepts(text, &e));
        assert!(e.definitions.len() == 1500 && e.references.len() < 1500);
    }

    /// A replica of the host's per-project graph (`index_navigation_batch`): 20 000 files (silently), 200 000
    /// associations (a warning per skipped document).
    struct HostGraph {
        files: HashMap<String, usize>,
        edges: usize,
        warnings: usize,
    }

    impl HostGraph {
        fn index(&mut self, path: &str, n: usize) {
            if let Some(old) = self.files.remove(path) {
                self.edges -= old;
            }
            if n == 0 || (self.files.len() >= HOST_MAX_FILES && !self.files.contains_key(path)) {
                return;
            }
            if self.edges + n > HOST_MAX_ASSOCIATIONS {
                self.warnings += 1;
                return;
            }
            self.files.insert(path.to_string(), n);
            self.edges += n;
        }
    }

    /// The user's monorepo: 55 000 BUILD files of ~50 anchors (2.7 million associations) flooded the IDE log with
    /// "navigation association limit reached" for 54 000 documents. With the budget the host never skips one, the
    /// synced scope keeps its room although the host indexes out-of-scope files first, and re-indexing is stable.
    #[test]
    fn a_monorepo_stays_within_the_host_graph() {
        let mut b = NavBudget::default();
        let mut host = HostGraph { files: HashMap::new(), edges: 0, warnings: 0 };
        let doc = |i: usize| {
            let defs = (0..5).map(|j| a(&format!("@@//p{i}:t{j}"), 0, 0, 0, 1)).collect();
            let refs = (0..45).map(|j| a(&format!("@@//q{j}:x"), 0, 0, 0, 1)).collect();
            edges(defs, refs)
        };
        let indexed = |b: &mut NavBudget, host: &mut HostGraph, path: String, scoped: bool, i: usize| {
            let (e, how) = b.admit("/ws", &path, scoped, doc(i));
            host.index(&path, count(&e));
            how
        };
        for i in 0..40_000 {
            indexed(&mut b, &mut host, format!("/ws/other/p{i}/BUILD"), false, i);
        }
        let mut full = 0;
        for i in 0..15_000 {
            if indexed(&mut b, &mut host, format!("/ws/synced/p{i}/BUILD"), true, i) == Admitted::All {
                full += 1;
            }
        }
        assert_eq!(host.warnings, 0);
        assert!(host.files.len() <= FILE_BUDGET && host.edges <= ANCHOR_BUDGET, "{} {}", host.files.len(), host.edges);
        assert!(full >= 1_500, "the synced scope kept half of the budget: {full}");
        assert!(!b.complete("/ws"));
        assert!(b.take_note("/ws") && !b.take_note("/ws"), "logged once");
        // Re-indexing everything again changes nothing.
        let before = (host.files.len(), host.edges);
        for i in 0..15_000 {
            indexed(&mut b, &mut host, format!("/ws/synced/p{i}/BUILD"), true, i);
        }
        assert_eq!((host.files.len(), host.edges), before);
        assert_eq!(host.warnings, 0);
        // Deleting a directory frees its budget.
        b.forget("/ws/other");
        assert_eq!(b.stats("/ws").0, host.files.keys().filter(|p| p.starts_with("/ws/synced/")).count());
    }

    #[test]
    fn a_small_repository_is_complete() {
        let mut b = NavBudget::default();
        for i in 0..1000 {
            let (_, how) = b.admit("/ws", &format!("/ws/p{i}/BUILD"), false, edges(vec![a("d", 0, 0, 0, 1)], vec![]));
            assert_eq!(how, Admitted::All);
        }
        assert!(b.complete("/ws") && !b.take_note("/ws"));
        assert_eq!(b.stats("/ws"), (1000, 1000, 0));
    }

    #[test]
    fn scope_follows_the_project_view() {
        let inc = |v: &str, excluded| gd_projectview::Excludable { value: v.to_string(), excluded };
        let view = gd_projectview::ProjectView {
            directories: vec![inc("svc", false), inc("svc/legacy", true)],
            ..Default::default()
        };
        assert!(in_scope(Some(&view), "/ws", "/ws/svc/a/BUILD"));
        assert!(!in_scope(Some(&view), "/ws", "/ws/svc/legacy/BUILD"));
        assert!(!in_scope(Some(&view), "/ws", "/ws/other/BUILD"));
        assert!(!in_scope(Some(&view), "/ws", "/ws/svcx/BUILD"));
        assert!(in_scope(Some(&view), "/ws", "/ws/other/defs.bzl"));
        assert!(in_scope(Some(&view), "/ws", "/ws/MODULE.bazel"));
        assert!(in_scope(None, "/ws", "/ws/other/BUILD"));
        let all = gd_projectview::ProjectView { directories: vec![inc(".", false)], ..Default::default() };
        assert!(in_scope(Some(&all), "/ws", "/ws/other/BUILD"));
    }
}
