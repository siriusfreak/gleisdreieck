//! `SdkWorld` over an in-memory [`HostFs`]: knowledge vs. probes, budgets, caches, label resolution, completion
//! sources, globs and file labels.

use super::*;
use crate::buildindex::BuildIndex;
use gd_core::TextRange;
use gd_index::{IndexSource, TargetSummary};
use std::collections::{BTreeMap, BTreeSet};

/// An in-memory [`HostFs`] that counts its calls.
pub(crate) struct MemFs {
    root: String,
    files: BTreeMap<String, String>,
    dirs: BTreeSet<String>,
    pub reads: Cell<u32>,
    pub stats: Cell<u32>,
    pub finds: Cell<u32>,
    pub generation: Cell<u64>,
    /// Root-relative directories whose files `find` skips (git-ignored; `read`/`stat` still see them).
    pub ignored: Vec<String>,
    /// Files `find` walks (in path order) before it silently stops, like the host's disk walk without a project index
    /// (`MAX_WALK`); `None` = no limit.
    pub walk_cap: Option<usize>,
}

/// Host glob semantics used by the mock (`**/` = any directories, `*`/`?` within a segment).
pub(crate) fn glob_match(glob: &str, path: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p {
            [] => s.is_empty(),
            [b'*', b'*', b'/', rest @ ..] => go(rest, s) || (!s.is_empty() && go(p, &s[1..])),
            [b'*', b'*', rest @ ..] => (0..=s.len()).any(|i| go(rest, &s[i..])),
            [b'*', rest @ ..] => (0..=s.len()).take_while(|&i| i == 0 || s[i - 1] != b'/').any(|i| go(rest, &s[i..])),
            [b'?', rest @ ..] => !s.is_empty() && s[0] != b'/' && go(rest, &s[1..]),
            // A one-character class (`[*]`, `[]]`: escaped metacharacters).
            [b'[', c, b']', rest @ ..] => s.first() == Some(c) && go(rest, &s[1..]),
            [c, rest @ ..] => s.first() == Some(c) && go(rest, &s[1..]),
        }
    }
    go(glob.as_bytes(), path.as_bytes())
}

impl MemFs {
    /// Files given relative to `root`, empty text.
    pub fn new(root: &str, rel_files: &[&str]) -> Self {
        let files: Vec<(&str, &str)> = rel_files.iter().map(|f| (*f, "")).collect();
        Self::with_text(root, &files)
    }

    /// Files given relative to `root` (or absolute) with their text.
    pub fn with_text(root: &str, files: &[(&str, &str)]) -> Self {
        let mut fs = MemFs {
            root: root.to_string(),
            files: BTreeMap::new(),
            dirs: BTreeSet::new(),
            reads: Cell::new(0),
            stats: Cell::new(0),
            finds: Cell::new(0),
            generation: Cell::new(1),
            ignored: Vec::new(),
            walk_cap: None,
        };
        fs.dirs.insert(root.to_string());
        for (f, t) in files {
            fs.add(f, t);
        }
        fs
    }

    pub fn add(&mut self, f: &str, text: &str) {
        let abs = if f.starts_with('/') { paths::normalize(f) } else { paths::join(&self.root, f) };
        let mut d = paths::parent(&abs).map(str::to_string);
        while let Some(x) = d {
            self.dirs.insert(x.clone());
            d = paths::parent(&x).map(str::to_string);
        }
        self.files.insert(abs, text.to_string());
    }

    pub fn calls(&self) -> u32 {
        self.reads.get() + self.stats.get() + self.finds.get()
    }
}

impl HostFs for MemFs {
    fn root(&self) -> Option<&str> {
        Some(&self.root)
    }
    fn read(&self, abs: &str) -> Result<Option<String>, NoAnswer> {
        self.reads.set(self.reads.get() + 1);
        Ok(self.files.get(abs).cloned())
    }
    fn stat(&self, abs: &str) -> Result<Option<bool>, NoAnswer> {
        self.stats.set(self.stats.get() + 1);
        if self.files.contains_key(abs) {
            Ok(Some(false))
        } else if self.dirs.contains(abs) {
            Ok(Some(true))
        } else {
            Ok(None)
        }
    }
    fn find(&self, glob: &str, limit: u32) -> Result<Vec<String>, NoAnswer> {
        self.finds.set(self.finds.get() + 1);
        Ok(self
            .files
            .keys()
            .take(self.walk_cap.unwrap_or(usize::MAX))
            .filter(|f| {
                paths::strip_root(&self.root, f)
                    .is_some_and(|rel| glob_match(glob, rel) && !self.ignored.iter().any(|i| paths::is_within(i, rel)))
            })
            .take(limit as usize)
            .cloned()
            .collect())
    }
    fn generation(&self) -> Option<u64> {
        Some(self.generation.get())
    }
    fn search_files(&self, word: &str, include: &[&str], _limit: u32) -> Result<Vec<String>, NoAnswer> {
        let whole = |t: &str| {
            t.match_indices(word).any(|(i, _)| {
                let before = t[..i].chars().next_back();
                let after = t[i + word.len()..].chars().next();
                let w = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
                !w(before) && !w(after)
            })
        };
        Ok(self
            .files
            .iter()
            .filter(|(f, t)| {
                paths::strip_root(&self.root, f).is_some_and(|rel| include.iter().any(|g| glob_match(g, rel)))
                    && whole(t)
            })
            .map(|(f, _)| f.clone())
            .collect())
    }
}

/// Everything a world borrows.
pub(crate) struct Env {
    pub fs: MemFs,
    pub docs: DocCache,
    pub bi: BuildIndex,
    pub cache: WorldCache,
    pub index: Option<TargetIndex>,
    pub ws: Option<String>,
    pub release: Option<BazelVersion>,
}

impl Env {
    pub fn new(fs: MemFs) -> Self {
        Env {
            fs,
            docs: DocCache::default(),
            bi: BuildIndex::default(),
            cache: WorldCache::default(),
            index: None,
            ws: None,
            release: None,
        }
    }

    /// Runs the BUILD-index warm-up to completion.
    pub fn warm(mut self) -> Self {
        let root = self.fs.root.clone();
        while !self.bi.warm_step(&root, &self.fs, None) {}
        self.fs.finds.set(0);
        self
    }

    pub fn with_index(mut self, targets: &[(&str, &str, &[&str])]) -> Self {
        let mut idx = TargetIndex::default();
        for (label, kind, srcs) in targets {
            let mut t = TargetSummary::new(label, kind, IndexSource::Query);
            t.srcs = srcs.iter().map(|s| (*s).to_string()).collect();
            idx.targets.push(t);
        }
        idx.finish();
        self.index = Some(idx);
        self
    }

    pub fn world<'a>(&'a mut self, path: &str, text: &'a str, budget: Budget) -> SdkWorld<'a> {
        let facts = Facts {
            workspace_root: self.ws.as_deref(),
            index: self.index.as_ref(),
            mapping: None,
            output_base: None,
            release: self.release.as_ref(),
            disallow_empty_glob: None,
            remote: None,
        };
        let shared =
            Shared { docs: &self.docs, build_index: &self.bi, cache: &mut self.cache, builtins: empty_builtins() };
        SdkWorld::new(path, text, facts, shared, &self.fs, budget)
    }
}

fn ws_files() -> MemFs {
    MemFs::with_text(
        "/ws",
        &[
            ("MODULE.bazel", "module(name = \"m\")\n"),
            (".bazelversion", "8.2.0\n"),
            ("BUILD.bazel", "exports_files([\"README\"])\n"),
            ("README", ""),
            ("lib/BUILD", "cc_library(name = \"lib\", srcs = [\"a.cc\"])\nfilegroup(name = \"g\")\n"),
            ("lib/a.cc", ""),
            ("lib/b.cc", ""),
            ("lib/data/x.txt", ""),
            ("lib/defs.bzl", "def macro(name):\n    pass\n_private = 1\n"),
            ("lib/sub/BUILD.bazel", ""),
            ("lib/sub/c.cc", ""),
            ("tools/rules/gen.bzl", "GEN = 1\n"),
            ("nested/MODULE.bazel", ""),
            ("nested/BUILD", ""),
            ("nested/n.bzl", ""),
        ],
    )
}

const DOC: &str = "/ws/lib/BUILD";

#[test]
fn knowledge_answers_without_host_calls() {
    let mut env = Env::new(ws_files()).warm();
    let text = env.fs.files[DOC].clone();
    let w = env.world(DOC, &text, Budget::NONE);
    assert_eq!(w.is_file("/ws/lib/BUILD"), Some(true));
    assert_eq!(w.is_file("/ws/lib/BUILD.bazel"), Some(false));
    assert_eq!(w.is_file("/ws/MODULE.bazel"), Some(true));
    assert_eq!(w.is_file("/ws/lib/WORKSPACE"), Some(false));
    assert_eq!(w.is_file("/ws/lib/defs.bzl"), Some(true));
    assert_eq!(w.is_file("/ws/lib/nope.bzl"), Some(false));
    assert_eq!(w.is_dir("/ws/lib/sub"), Some(true));
    assert_eq!(w.is_dir("/ws"), Some(true));
    assert_eq!(w.is_file("/ws/lib"), Some(false));
    // Not tracked by the index and no budget: unknown.
    assert_eq!(w.is_file("/ws/lib/a.cc"), None);
    assert_eq!(w.is_dir("/ws/lib/data"), None);
    drop(w);
    assert_eq!(env.fs.calls(), 0);
}

#[test]
fn probes_are_budgeted_and_cached() {
    let mut env = Env::new(ws_files()).warm();
    let text = String::new();
    {
        let w = env.world(DOC, &text, Budget::PROVIDER);
        assert_eq!(w.is_file("/ws/lib/a.cc"), Some(true));
        assert_eq!(w.is_dir("/ws/lib/data"), Some(true));
        assert_eq!(w.is_file("/ws/lib/zzz.cc"), None, "third probe is over budget");
        assert_eq!(w.budget_left().probes, 0);
    }
    assert_eq!(env.fs.stats.get(), 2);
    {
        let w = env.world(DOC, &text, Budget::NONE);
        assert_eq!(w.is_file("/ws/lib/a.cc"), Some(true), "cached probe");
        assert_eq!(w.is_file("/ws/lib/data"), Some(false), "cached directory probe");
    }
    // A new generation drops the probes.
    env.fs.generation.set(2);
    let w = env.world(DOC, &text, Budget::NONE);
    assert_eq!(w.is_file("/ws/lib/a.cc"), None);
}

#[test]
fn target_index_sources_count_as_files() {
    let mut env = Env::new(ws_files()).warm().with_index(&[("//lib:lib", "cc_library", &["lib/a.cc"])]);
    let text = String::new();
    let w = env.world(DOC, &text, Budget::NONE);
    assert_eq!(w.is_file("/ws/lib/a.cc"), Some(true));
    assert_eq!(w.is_dir("/ws/lib/a.cc"), Some(false));
}

#[test]
fn read_parsed_prefers_open_documents_and_caches_reads() {
    let mut env = Env::new(ws_files()).warm();
    env.docs.get("/ws/tools/rules/gen.bzl", 3, "GEN = 2  # unsaved\n");
    let text = String::new();
    {
        let w = env.world(DOC, &text, Budget::PROVIDER);
        assert_eq!(w.read_parsed("/ws/tools/rules/gen.bzl").unwrap().0, "GEN = 2  # unsaved\n");
        assert!(w.read_parsed("/ws/lib/defs.bzl").unwrap().0.contains("def macro"));
        // Known absent from the index: no read.
        assert!(w.read_parsed("/ws/lib/missing.bzl").is_none());
        assert!(w.read_parsed("/ws/README").is_some());
        assert!(w.read_parsed("/ws/lib/b.cc").is_none(), "over the read budget");
    }
    assert_eq!(env.fs.reads.get(), 2);
    let w = env.world(DOC, &text, Budget::NONE);
    assert!(w.read_parsed("/ws/lib/defs.bzl").is_some(), "cached");
    drop(w);
    env.cache.invalidate("/ws/lib/defs.bzl");
    let w = env.world(DOC, &text, Budget::NONE);
    assert!(w.read_parsed("/ws/lib/defs.bzl").is_none(), "invalidated, no budget");
}

#[test]
fn labels_resolve_through_the_index_and_probes() {
    let mut env = Env::new(ws_files()).warm();
    let text = env.fs.files[DOC].clone();
    let w = env.world(DOC, &text, Budget::PROVIDER);
    assert_eq!(w.resolve_label(":lib", false), Resolved::Target { build_file: DOC.into(), name: "lib".into() });
    assert_eq!(w.resolve_label("//lib:defs.bzl", true), Resolved::File("/ws/lib/defs.bzl".into()));
    assert_eq!(
        w.resolve_label("//lib/sub:x", false),
        Resolved::Target { build_file: "/ws/lib/sub/BUILD.bazel".into(), name: "x".into() }
    );
    assert!(matches!(w.resolve_label("//nope:x", false), Resolved::Unresolved(_) | Resolved::Unknown));
    // Both probes are spent (`x` in lib/sub and the `nope` directory): the source file is unknown now…
    assert_eq!(w.resolve_label("a.cc", false), Resolved::Unknown);
    drop(w);
    // …and found with the next call's budget.
    let w = env.world(DOC, &text, Budget::PROVIDER);
    assert_eq!(w.resolve_label("a.cc", false), Resolved::File("/ws/lib/a.cc".into()));
}

#[test]
fn labels_are_unknown_before_the_warm_up() {
    let mut env = Env::new(ws_files());
    let text = String::new();
    let w = env.world(DOC, &text, Budget::NONE);
    assert_eq!(w.resolve_label("//lib:defs.bzl", true), Resolved::Unknown);
    assert_eq!(w.glob("/ws/lib", &spec(&["*.cc"])), None);
}

fn spec(include: &[&str]) -> GlobSpec {
    GlobSpec {
        include: include.iter().map(|s| (*s).to_string()).collect(),
        exclude: Vec::new(),
        exclude_directories: true,
        allow_empty: None,
    }
}

#[test]
fn globs_and_package_files_stop_at_sub_packages() {
    let mut env = Env::new(ws_files()).warm();
    let text = String::new();
    let w = env.world(DOC, &text, Budget::PROVIDER);
    assert_eq!(w.glob("/ws/lib", &spec(&["**/*.cc"])), Some(vec!["a.cc".to_string(), "b.cc".to_string()]));
    assert_eq!(w.glob("/ws/lib", &spec(&["*.java"])), Some(vec![]));
    assert_eq!(w.package_files("/ws/lib", 100), ["a.cc", "b.cc", "data/x.txt", "defs.bzl"]);
    assert_eq!(w.package_files("/ws/lib", 2), ["a.cc", "b.cc"]);
    // One listing, reused.
    drop(w);
    assert_eq!(env.fs.finds.get(), 1);
}

#[test]
fn empty_globs_over_unlisted_existing_directories_are_unknown() {
    let mut fs = ws_files();
    fs.add("lib/gen/x.h", "");
    fs.add("lib/empty/.keep", "");
    fs.ignored = vec!["lib/gen".into(), "lib/empty".into()];
    let mut env = Env::new(fs).warm();
    let text = String::new();
    let w = env.world(DOC, &text, Budget::PROVIDER);
    // `gen` exists but the listing skips it (git-ignored): unknown, not a false `glob-empty`.
    assert_eq!(w.glob("/ws/lib", &spec(&["gen/*.h"])), None);
    // `missing` does not exist: really empty.
    assert_eq!(w.glob("/ws/lib", &spec(&["missing/*.h"])), Some(vec![]));
    // A listed directory without matches and a pattern without a literal directory are trusted.
    assert_eq!(w.glob("/ws/lib", &spec(&["data/*.h", "*.h"])), Some(vec![]));
    // The probe budget is spent: unknown.
    assert_eq!(w.glob("/ws/lib", &spec(&["empty/*.h"])), None);
    drop(w);
    assert_eq!(env.fs.stats.get(), 2);
}

#[test]
fn listings_escape_glob_metacharacters_of_package_paths() {
    assert_eq!(escape_glob("a/b[1]/{x}*?"), "a/b[[]1[]]/[{]x[}][*][?]");
    let mut fs = ws_files();
    fs.add("w[1]/BUILD", "");
    fs.add("w[1]/a.txt", "");
    fs.add("w1/b.txt", "");
    let mut env = Env::new(fs).warm();
    let text = String::new();
    let w = env.world("/ws/w[1]/BUILD", &text, Budget::PROVIDER);
    assert_eq!(w.package_files("/ws/w[1]", 10), ["a.txt"]);
}

#[test]
fn large_files_and_the_byte_budget_make_reads_unknown() {
    let big = "x = 1\n".repeat(MAX_READ_BYTES / 6 + 1);
    let half = "y = 2\n".repeat(MAX_READ_BYTES / 12);
    let mut fs = ws_files();
    fs.add("big.bzl", &big);
    fs.add("h1.bzl", &half);
    fs.add("h2.bzl", &half);
    fs.add("h3.bzl", &half);
    fs.add("h4.bzl", &half);
    fs.add("h5.bzl", &half);
    let mut env = Env::new(fs).warm();
    let text = String::new();
    let w = env.world(DOC, &text, Budget::LONG);
    assert!(w.parsed("/ws/big.bzl").is_none(), "over MAX_READ_BYTES");
    drop(w);
    let budget = Budget { bytes: 2 * half.len(), ..Budget::LONG };
    let w = env.world(DOC, &text, budget);
    assert!(w.parsed("/ws/h1.bzl").is_some());
    assert!(w.parsed("/ws/h2.bzl").is_some());
    assert!(w.parsed("/ws/h3.bzl").is_none(), "byte budget spent");
    drop(w);
    assert_eq!(env.cache.bytes(), 2 * half.len());
}

#[test]
fn the_parsed_file_cache_is_capped_in_bytes() {
    let chunk = "z = 3\n".repeat(MAX_READ_BYTES / 6);
    let n = CACHE_BYTES / chunk.len() + 3;
    let mut fs = ws_files();
    for i in 0..n {
        fs.add(&format!("c{i}.bzl"), &chunk);
    }
    let mut env = Env::new(fs).warm();
    let text = String::new();
    let w = env.world(DOC, &text, Budget { bytes: usize::MAX, ..Budget::LONG });
    for i in 0..n {
        assert!(w.parsed(&format!("/ws/c{i}.bzl")).is_some());
    }
    drop(w);
    assert!(env.cache.bytes() <= CACHE_BYTES);
    assert!(env.cache.len() < n, "the oldest entries were evicted");
    let before = env.cache.bytes();
    env.cache.invalidate(&format!("/ws/c{}.bzl", n - 1));
    assert_eq!(env.cache.bytes(), before - chunk.len());
}

#[test]
fn a_truncated_listing_is_unknown() {
    let mut fs = ws_files();
    for i in 0..LISTING_CAP {
        fs.add(&format!("big/f{i}.txt"), "");
    }
    fs.add("big/BUILD", "");
    let mut env = Env::new(fs).warm();
    let text = String::new();
    let w = env.world("/ws/big/BUILD", &text, Budget::PROVIDER);
    assert_eq!(w.glob("/ws/big", &spec(&["*.txt"])), None);
    assert!(w.package_files("/ws/big", 10).is_empty());
}

#[test]
fn target_labels_offer_same_package_targets_relative_first() {
    let mut env = Env::new(ws_files()).warm().with_index(&[
        ("//lib:lib", "cc_library", &[]),
        ("//lib:lib_test", "cc_test", &[]),
        ("//other:x", "java_library", &[]),
        ("@@rules_x+//y:z", "alias", &[]),
    ]);
    let text = String::new();
    let w = env.world(DOC, &text, Budget::NONE);
    let labels = |p: &str, n: usize| w.target_labels(p, n).into_iter().map(|t| t.label).collect::<Vec<_>>();
    assert_eq!(labels(":", 10), [":lib", ":lib_test"]);
    assert_eq!(labels(":lib_", 10), [":lib_test"]);
    assert_eq!(labels("", 10), [":lib", ":lib_test", "//lib:lib", "//lib:lib_test", "//other:x", "@@rules_x+//y:z"]);
    assert_eq!(labels("//o", 10), ["//other:x"]);
    assert_eq!(labels("@@//o", 10), ["//other:x"]);
    assert_eq!(labels("", 3).len(), 3);
    let t = w.target_labels("//lib:lib_t", 1);
    assert!(t[0].is_test && t[0].kind == "cc_test");
}

#[test]
fn bzl_labels_use_the_package_of_each_file() {
    let mut env = Env::new(ws_files()).warm();
    let text = String::new();
    let w = env.world(DOC, &text, Budget::NONE);
    // tools/rules has no BUILD file: its .bzl belongs to the root package; nested/ is another repository.
    assert_eq!(w.bzl_labels("", 10), ["//:tools/rules/gen.bzl", "//lib:defs.bzl"]);
    assert_eq!(w.bzl_labels("//l", 10), ["//lib:defs.bzl"]);
    assert_eq!(w.bzl_labels(":", 10), [":defs.bzl"]);
}

#[test]
fn file_labels_come_from_the_build_index_only() {
    let env = Env::new(ws_files()).warm();
    assert_eq!(file_label("/ws", &env.bi, "/ws/lib/data/x.txt").as_deref(), Some("@@//lib:data/x.txt"));
    assert_eq!(file_label("/ws", &env.bi, "/ws/lib/BUILD").as_deref(), Some("@@//lib:BUILD"));
    assert_eq!(file_label("/ws", &env.bi, "/ws/README").as_deref(), Some("@@//:README"));
    assert_eq!(file_label("/ws", &env.bi, "/ws/nested/n.bzl"), None, "nested repository");
    assert_eq!(file_label("/ws", &env.bi, "/elsewhere/x.bzl"), None);
    // Without the index: the file's directory.
    let empty = BuildIndex::default();
    assert_eq!(file_label("/ws", &empty, "/ws/lib/data/x.txt").as_deref(), Some("@@//lib/data:x.txt"));
}

#[test]
fn the_bazel_version_comes_from_info_else_bazelversion() {
    let mut env = Env::new(ws_files()).warm();
    let text = String::new();
    {
        let w = env.world(DOC, &text, Budget::PROVIDER);
        assert_eq!(w.bazel_version(), Some(&BazelVersion::new(8, 2, 0)));
    }
    let w = env.world(DOC, &text, Budget::NONE);
    assert_eq!(w.bazel_version(), Some(&BazelVersion::new(8, 2, 0)), "cached");
    drop(w);
    env.release = Some(BazelVersion::new(9, 0, 0));
    let w = env.world(DOC, &text, Budget::NONE);
    assert_eq!(w.bazel_version(), Some(&BazelVersion::new(9, 0, 0)));
    assert_eq!(parse_bazelversion("bazelbuild/7.5.0\n"), Some(BazelVersion::new(7, 5, 0)));
    assert_eq!(parse_bazelversion("latest"), None);
    assert_eq!(parse_bazelversion("\u{feff}8.2.0"), Some(BazelVersion::new(8, 2, 0)));
}

#[test]
fn a_project_below_the_workspace_root_finds_the_workspace_markers() {
    // Project root /ws/proj inside workspace /ws (bazel info workspace).
    let fs = MemFs::with_text("/ws/proj", &[("BUILD", "x(name = \"t\")\n"), ("a/BUILD", "")]);
    let mut env = Env::new(fs).warm();
    env.ws = Some("/ws".into());
    let text = String::new();
    let w = env.world("/ws/proj/a/BUILD", &text, Budget::NONE);
    assert_eq!(w.is_file("/ws/MODULE.bazel"), Some(true));
    assert_eq!(w.is_file("/ws/proj/MODULE.bazel"), Some(false));
    assert_eq!(
        w.resolve_label("//proj:t", false),
        Resolved::Target { build_file: "/ws/proj/BUILD".into(), name: "t".into() }
    );
    assert_eq!(w.file_label("/ws/proj/a/x.txt").as_deref(), Some("@@//proj/a:x.txt"));
}

#[test]
fn other_worlds_resolve_relative_to_their_file() {
    let mut env = Env::new(ws_files()).warm();
    let text = String::new();
    let w = env.world(DOC, &text, Budget::PROVIDER);
    let other_text = "x = 1\n";
    let o = w.for_other("/ws/lib/sub/BUILD.bazel", other_text);
    assert_eq!(o.file_path(), "/ws/lib/sub/BUILD.bazel");
    assert_eq!(
        o.resolve_label(":z", false),
        Resolved::Target { build_file: "/ws/lib/sub/BUILD.bazel".into(), name: "z".into() }
    );
    assert_eq!(o.document_text(), Some(other_text));
    assert_eq!(o.file_label("/ws/lib/sub/BUILD.bazel").as_deref(), Some("@@//lib/sub:BUILD.bazel"));
}

#[test]
fn caches_evict_and_forget() {
    let mut c = WorldCache::default();
    for i in 0..CAPACITY + 10 {
        c.put_file(&format!("/ws/f{i}"), None);
    }
    assert_eq!(c.len(), CAPACITY);
    c.forget_root("/ws");
    assert!(c.is_empty());
    let _ = TextRange::default();
}

/// A package of `n` files (`.java`, every tenth a `…Test.java`) in 550 directories below `/ws/big`.
fn big_package(n: usize) -> MemFs {
    let mut fs = MemFs::new("/ws", &["MODULE.bazel", "big/BUILD"]);
    for i in 0..n {
        let name = if i % 10 == 0 { format!("F{i}Test.java") } else { format!("F{i}.java") };
        fs.add(&format!("big/d{}/s{}/{name}", i % 55, i % 10), "");
    }
    fs
}

fn big_specs(n: usize) -> Vec<GlobSpec> {
    (0..n)
        .map(|i| GlobSpec {
            include: vec!["**/*.java".into(), format!("d{i}/**/*.kt")],
            exclude: vec!["**/*Test.java".into()],
            exclude_directories: true,
            allow_empty: None,
        })
        .collect()
}

/// §3.2: one diagnostics call with 50 `**` globs over a package of ≈ 5000 files in 550 directories stays within the
/// 50 ms soft budget (3× asserted), with or without the listing cached.
#[test]
#[ignore]
fn perf_globs_over_a_large_package() {
    let n = LISTING_CAP as usize - 10;
    let mut env = Env::new(big_package(n)).warm();
    let text = String::new();
    let specs = big_specs(50);
    for round in 0..2 {
        let start = std::time::Instant::now();
        let w = env.world("/ws/big/BUILD", &text, Budget::PROVIDER);
        for s in &specs {
            assert_eq!(w.glob("/ws/big", s).map(|f| f.len()), Some(n - n / 10));
        }
        drop(w);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        println!("perf_globs_over_a_large_package: round {round}: 50 globs over {n} files: {ms:.1} ms");
        assert!(ms < 150.0, "{ms:.1} ms");
    }
}

/// The listing expands globs exactly like `gd_label::glob::try_expand` over a `MemVfs` of the same files.
#[test]
fn listing_globs_match_the_reference_expansion() {
    let files: Vec<String> = [
        "BUILD",
        "a.cc",
        "b.h",
        ".hidden.cc",
        "x/c.cc",
        "x/y/d.cc",
        "x/y/e.txt",
        "x/.d/f.cc",
        "sub/BUILD",
        "sub/f.cc",
        "z/sub2/BUILD.bazel",
        "z/g.cc",
        "z/sub2/h.cc",
        "z/sub2/deep/i.cc",
        "ü/ä.cc",
        "a.cc.d/j.cc",
        "x/y/z/w/k.cc",
    ]
    .iter()
    .map(|f| format!("/ws/p/{f}"))
    .collect();
    let listing = Listing::new("/ws/p", files.clone());
    let mut mem = gd_core::MemVfs::new();
    for f in &files {
        mem.add(f, "");
    }
    let patterns = [
        "**",
        "*",
        "**/*",
        "**/*.cc",
        "*.cc",
        "x/**",
        "x/**/*.cc",
        "**/y/**",
        "**/**/*.cc",
        "x/*/*.cc",
        "*/*",
        "*/*/*",
        "x/y",
        "x/y/*",
        "a.cc/**",
        "a.cc",
        "*.cc/**",
        "**/BUILD",
        ".*",
        "x/.d/*",
        "x/*/f.cc",
        "?.cc",
        "?/?.cc",
        "**/?.cc",
        "z/*",
        "z/**",
        "sub/*",
        "missing/*.cc",
        "x/**/**/k.cc",
        "**/z/**",
        "*c*",
        "a*c",
        "a.c?",
        "a.cc.d",
        "x/y/z/w/**",
        "**/w",
        "ü/*",
        "x//y",
        "../x",
        "",
    ];
    let mut specs: Vec<GlobSpec> = Vec::new();
    for (i, p) in patterns.iter().enumerate() {
        specs.push(spec(&[p]));
        specs.push(GlobSpec { exclude_directories: false, ..spec(&[p]) });
        let q = patterns[(i * 7 + 3) % patterns.len()];
        specs.push(GlobSpec { exclude: vec![q.to_string()], ..spec(&[p, "x/**"]) });
        specs.push(GlobSpec { exclude: vec![q.to_string()], exclude_directories: false, ..spec(&[p]) });
    }
    // Every pattern of up to three segments from a small alphabet.
    let parts = ["**", "*", "x", "y", "z", "*.cc", "?.cc", "a*", "sub", ".*", "w", "*.d", "k.cc"];
    let mut combos: Vec<String> = Vec::new();
    for a in parts {
        combos.push(a.to_string());
        for b in parts {
            combos.push(format!("{a}/{b}"));
            for c in parts {
                combos.push(format!("{a}/{b}/{c}"));
            }
        }
    }
    for c in &combos {
        specs.push(spec(&[c]));
        specs.push(GlobSpec { exclude_directories: false, ..spec(&[c]) });
    }
    for s in &specs {
        let want = gd_label::glob::try_expand(&mem, "/ws/p", s);
        assert_eq!(Some(listing.expand(s)), want, "{s:?}");
    }
}

/// Listings stay bounded in number within one generation.
#[test]
fn listings_are_capped_per_generation() {
    let mut fs = ws_files();
    for i in 0..LISTINGS_KEPT + 5 {
        fs.add(&format!("p{i}/BUILD"), "");
        fs.add(&format!("p{i}/a.txt"), "");
    }
    let mut env = Env::new(fs).warm();
    let text = String::new();
    for i in 0..LISTINGS_KEPT + 5 {
        let w = env.world(&format!("/ws/p{i}/BUILD"), &text, Budget::PROVIDER);
        assert_eq!(w.glob(&format!("/ws/p{i}"), &spec(&["*.txt"])), Some(vec!["a.txt".to_string()]));
    }
    assert!(env.cache.listings.len() <= LISTINGS_KEPT);
}

/// The host's `find_files` without a project index walks the disk from the root and silently stops after
/// `MAX_WALK` entries: a listing that misses the document or a known BUILD file below the package is unknown, not
/// a source of `glob-empty` errors.
#[test]
fn a_listing_missing_known_files_is_unknown() {
    let mut env = Env::new(ws_files()).warm();
    let text = String::new();
    // The walk stops before the package: the listing is empty.
    env.fs.walk_cap = Some(3);
    let w = env.world(DOC, &text, Budget::PROVIDER);
    assert_eq!(w.glob("/ws/lib", &spec(&["*.java"])), None);
    assert!(w.package_files("/ws/lib", 10).is_empty());
    drop(w);
    // The walk stops inside the package, before the sub-package's BUILD file.
    env.cache = WorldCache::default();
    env.fs.walk_cap = Some(9);
    let w = env.world(DOC, &text, Budget::PROVIDER);
    assert_eq!(w.glob("/ws/lib", &spec(&["**/*.java"])), None);
    drop(w);
    // A complete walk.
    env.cache = WorldCache::default();
    env.fs.walk_cap = None;
    let w = env.world(DOC, &text, Budget::PROVIDER);
    assert_eq!(w.glob("/ws/lib", &spec(&["**/*.java"])), Some(vec![]));
}

// ------------------------------------------------------------------------------------------------ daemon mode (WP25)

mod daemon_mode {
    use super::*;
    use crate::daemon::testkit::ready_client;
    use gd_proto::testkit::ScriptedPeer;

    fn daemon() -> ScriptedPeer {
        let peer = ScriptedPeer::default();
        peer.on_typed::<gd_proto::methods::PackageLookup>(|p| {
            Ok(p.dirs
                .iter()
                .map(|d| match d.as_str() {
                    "a/b" => gd_proto::DirStateWire::Package { build_file: "a/b/BUILD".into() },
                    "a" => gd_proto::DirStateWire::Dir { has_packages_below: true },
                    "gone" => gd_proto::DirStateWire::Missing,
                    _ => gd_proto::DirStateWire::Unknown,
                })
                .collect())
        });
        peer.on_typed::<gd_proto::methods::LabelComplete>(|p| {
            Ok(gd_proto::CompletionsWire {
                items: vec![
                    gd_proto::CompletionWire {
                        text: format!("{}lib", p.prefix),
                        kind: gd_proto::CompletionKindWire::Target,
                        detail: Some("java_library".into()),
                    },
                    gd_proto::CompletionWire {
                        text: format!("{}t_test", p.prefix),
                        kind: gd_proto::CompletionKindWire::Target,
                        detail: Some("java_test".into()),
                    },
                    gd_proto::CompletionWire {
                        text: "//a/b/c".into(),
                        kind: gd_proto::CompletionKindWire::Package,
                        detail: None,
                    },
                ],
                complete: true,
            })
        });
        peer.on_typed::<gd_proto::methods::LabelResolve>(|p| {
            Ok(p.labels
                .iter()
                .map(|l| {
                    if l.contains("missing") {
                        gd_proto::ResolutionWire::Missing
                    } else if l.starts_with(':') {
                        gd_proto::ResolutionWire::Target { kind: "java_library".into(), flags: 0 }
                    } else {
                        gd_proto::ResolutionWire::Unknown
                    }
                })
                .collect())
        });
        peer
    }

    /// A huge repository: the BUILD-file glob of the warm-up is truncated at the host cap, so the BUILD index cannot
    /// answer for BUILD files (markers and `.bazel` files are still known).
    fn huge() -> Env {
        let mut files: Vec<String> = (0..crate::buildindex::FIND_CAP).map(|i| format!("many/p{i}/BUILD")).collect();
        files.push("MODULE.bazel".into());
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        Env::new(MemFs::new("/ws", &refs)).warm()
    }

    fn route(peer: ScriptedPeer) -> crate::daemon::Route {
        crate::daemon::Route { client: ready_client(peer), root: "/ws".into(), ws_root: "/ws".into() }
    }

    fn world<'a>(env: &'a mut Env, path: &str, text: &'a str, route: &crate::daemon::Route) -> SdkWorld<'a> {
        world_with(env, path, text, route, Budget::NONE)
    }

    fn world_with<'a>(
        env: &'a mut Env,
        path: &str,
        text: &'a str,
        route: &crate::daemon::Route,
        budget: Budget,
    ) -> SdkWorld<'a> {
        let facts = Facts { remote: Some(route.clone()), ..Facts::default() };
        let shared =
            Shared { docs: &env.docs, build_index: &env.bi, cache: &mut env.cache, builtins: empty_builtins() };
        SdkWorld::new(path, text, facts, shared, &env.fs, budget)
    }

    #[test]
    fn directories_and_build_files_come_from_the_daemon_with_one_blocking_rpc() {
        let peer = daemon();
        let r = route(peer.clone());
        // A huge repository (truncated BUILD glob); probes have no budget.
        let mut env = huge();
        let text = String::new();
        {
            let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
            assert_eq!(w.is_dir("/ws/a/b"), Some(true), "filled by the one blocking RPC");
            assert_eq!(w.is_dir("/ws/gone"), None, "a second miss in the same call stays unknown");
            let (spent, blocking) = w.remote().unwrap().spent();
            assert_eq!(blocking, 1);
            assert!(spent <= 8_000);
        }
        {
            let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
            assert_eq!(w.is_dir("/ws/gone"), Some(false));
            assert_eq!(w.is_file("/ws/a/b/BUILD"), Some(true), "the package's BUILD file (cache hit)");
            assert_eq!(w.is_file("/ws/gone/x.txt"), Some(false), "nothing exists in a missing directory");
        }
        {
            // Label resolution goes through the daemon's directory states and resolutions: `//a/b:x` is a target of
            // a/b (the one RPC of this call asks whether `x` is a file of the package).
            let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
            match w.resolve_label("//a/b:x", false) {
                Resolved::Target { build_file, name } => {
                    assert_eq!(build_file, "/ws/a/b/BUILD");
                    assert_eq!(name, "x");
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(env.fs.calls(), 0, "no host file-system calls in daemon mode for indexed questions");
        let asked: Vec<String> = peer
            .requests()
            .into_iter()
            .filter(|q| q.method == "package.lookup")
            .map(|q| q.params["dirs"][0].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(asked, ["a/b", "gone"]);
        assert_eq!(peer.methods().iter().filter(|m| *m == "label.resolve").count(), 1);
    }

    #[test]
    fn completion_and_missing_labels() {
        let peer = daemon();
        let r = route(peer.clone());
        let mut env = huge();
        let text = String::new();
        let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
        let hints = w.target_labels("//a:", 10);
        assert_eq!(hints.len(), 2, "targets only");
        assert_eq!(hints[0].label, "//a:lib");
        assert!(!hints[0].is_test && hints[1].is_test);
        drop(w);
        // One blocking RPC per call: the first call learns that the daemon does not know `zzz` as a directory, the
        // next one asks for the label itself.
        let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
        assert_eq!(w.resolve_label("//zzz:missing", false), Resolved::Unknown);
        drop(w);
        let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
        let got = w.resolve_label("//zzz:missing", false);
        // `Missing` says "no target, no indexed file"; without a file-view answer (no probe budget) it is no error.
        assert_eq!(got, Resolved::Unknown, "{:?}", peer.requests());
        assert_eq!(w.remote().unwrap().spent().1, 1);
        drop(w);
        // With a probe, the file view confirms that nothing named so exists.
        let w = world_with(&mut env, "/ws/app/x.bzl", &text, &r, Budget::PROVIDER);
        let got = w.resolve_label("//zzz:missing", false);
        assert!(matches!(got, Resolved::Unresolved(_)), "{got:?}");
        drop(w);
        for _ in 0..3 {
            let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
            assert_eq!(
                w.resolve_label("//yyy:other", false),
                Resolved::Unknown,
                "the daemon's unknown is never an error"
            );
        }
    }

    /// The daemon's `Missing` for an extensionless name (`LICENSE` in `data`, a file created after the last query)
    /// says nothing about the disk: never "no such file" without the file view (regression, WP19 verifier).
    #[test]
    fn missing_in_the_index_is_not_a_missing_file() {
        let peer = daemon();
        let r = route(peer.clone());
        let mut env = huge();
        env.fs.add("a/b/missing", "");
        let text = String::new();
        // Without probes: unknown (before: `remote_file` said "no file", so a file-only resolution was the error
        // "/ws/a/b/missing does not exist", and `remote_resolve` turned `Missing` into an error by itself).
        for _ in 0..4 {
            let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
            assert_eq!(w.is_file("/ws/a/b/missing"), None);
            assert_eq!(w.resolve_label("//a/b:missing", true), Resolved::Unknown);
            assert_eq!(w.resolve_label(":missing", true), Resolved::Unknown);
        }
        assert!(peer.methods().iter().any(|m| m == "label.resolve"), "the daemon was asked");
        // With a probe: the file on disk wins.
        let w = world_with(&mut env, "/ws/app/x.bzl", &text, &r, Budget::PROVIDER);
        assert_eq!(w.resolve_label("//a/b:missing", false), Resolved::File("/ws/a/b/missing".into()));
        assert_eq!(w.resolve_label("//a/b:missing", true), Resolved::File("/ws/a/b/missing".into()));
    }

    #[test]
    fn a_silent_daemon_answers_unknown_within_8_ms() {
        let peer = daemon();
        let r = route(peer.clone());
        peer.silence();
        let mut env = Env::new(MemFs::new("/ws", &["MODULE.bazel"]));
        let text = String::new();
        let w = world(&mut env, "/ws/app/x.bzl", &text, &r);
        assert_eq!(w.is_dir("/ws/a/b"), None);
        assert_eq!(w.is_dir("/ws/a"), None);
        assert!(w.target_labels("//a:", 10).is_empty());
        assert_eq!(w.resolve_label("//a/b:x", false), Resolved::Unknown);
        let (spent, blocking) = w.remote().unwrap().spent();
        assert!(spent <= 8_000, "{spent}");
        assert!(blocking <= 1);
    }

    #[test]
    fn opening_a_build_file_prefetches_it() {
        let peer = daemon();
        let r = route(peer.clone());
        let mut env = Env::new(MemFs::new("/ws", &["MODULE.bazel"]));
        let text = String::new();
        drop(world(&mut env, "/ws/app/BUILD.bazel", &text, &r));
        drop(world(&mut env, "/ws/app/BUILD.bazel", &text, &r));
        drop(world(&mut env, "/ws/app/Main.java", &text, &r));
        let prefetches: Vec<_> = peer.requests().into_iter().filter(|q| q.method == "buildfile.prefetch").collect();
        assert_eq!(prefetches.len(), 1, "once while pending/cached");
        assert_eq!(prefetches[0].params["path"], "app/BUILD.bazel");
    }

    #[test]
    fn facts_of_a_daemon_root_carry_the_route() {
        let engine = gd_engine::Engine::default();
        let peer = daemon();
        let r = route(peer);
        crate::daemon::register_route("/ws-facts", &r.client);
        let f = Facts::of(&engine, Some("/ws-facts"));
        assert!(f.remote.is_some() && f.index.is_none());
        crate::daemon::unregister_route("/ws-facts");
        assert!(Facts::of(&engine, Some("/ws-facts")).remote.is_none());
    }

    /// Daemon mode without the in-WASM BUILD index (its warm-up is skipped for daemon roots, gate G2-1): `load()`
    /// completion lists the daemon's `.bzl` files (`label.complete` mode `Bzl`), `:` relative to the own package.
    #[test]
    fn bzl_labels_come_from_the_daemon_without_a_local_build_index() {
        let peer = ScriptedPeer::default();
        peer.on_typed::<gd_proto::methods::LabelComplete>(|p| {
            assert_eq!(p.mode, gd_proto::CompleteModeWire::Bzl);
            let all = ["//a/b:defs.bzl", "//a/b:more.bzl", "//tools:rules.bzl"];
            Ok(gd_proto::CompletionsWire {
                items: all
                    .iter()
                    .filter(|l| l.starts_with(&p.prefix))
                    .map(|l| gd_proto::CompletionWire {
                        text: (*l).to_string(),
                        kind: gd_proto::CompletionKindWire::BzlFile,
                        detail: None,
                    })
                    .collect(),
                complete: true,
            })
        });
        let r = route(peer.clone());
        let mut env = Env::new(MemFs::new("/ws", &["MODULE.bazel", "a/b/BUILD", "a/b/defs.bzl"]));
        let text = String::new();
        let w = world(&mut env, "/ws/a/b/BUILD", &text, &r);
        assert_eq!(w.bzl_labels("//", 10), ["//a/b:defs.bzl", "//a/b:more.bzl", "//tools:rules.bzl"]);
        drop(w);
        let w = world(&mut env, "/ws/a/b/BUILD", &text, &r);
        assert_eq!(w.bzl_labels(":d", 10), [":defs.bzl"]);
        let asked: Vec<String> = peer
            .requests()
            .into_iter()
            .filter(|q| q.method == "label.complete")
            .map(|q| q.params["prefix"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(asked, ["//", "//a/b:d"]);
        drop(w);
        // A loaded local BUILD index still answers locally (fallback roots, roots warmed before the switch).
        let mut env = Env::new(MemFs::new("/ws", &["MODULE.bazel", "a/b/BUILD", "a/b/defs.bzl"])).warm();
        let w = world(&mut env, "/ws/a/b/BUILD", &text, &r);
        assert_eq!(w.bzl_labels("//", 10), ["//a/b:defs.bzl"]);
        assert_eq!(peer.requests().iter().filter(|q| q.method == "label.complete").count(), 2);
    }
}

// ------------------------------------------------------------------ editor listings and the project walk (gate F-1)

#[test]
fn find_cost_needs_a_cheap_project_wide_measurement() {
    let root = "/ws-cost";
    // Nothing measured: editor calls do not walk the project.
    assert_eq!(FindCost::of(root), None);
    assert!(!FindCost::editor_ok(root));
    // A fast package listing is no measure of a full walk.
    FindCost::note(root, "lib/**", 1, false);
    assert!(!FindCost::editor_ok(root));
    // The warm-up's project-wide glob decides.
    FindCost::note(root, "**/BUILD", 3, false);
    assert!(FindCost::editor_ok(root));
    // A slow package listing raises the cost; a cheap one does not lower it again.
    FindCost::note(root, "lib/**", EDITOR_FIND_MAX_MS + 1, false);
    FindCost::note(root, "x/**", 0, false);
    assert!(!FindCost::editor_ok(root));
    // A later cheap project walk (e.g. the host's project index is ready) re-enables listings.
    FindCost::note(root, "**/*.bzl", 2, false);
    assert!(FindCost::editor_ok(root));
    // A truncated project-wide glob = a large project, however fast it came back (it stopped at its limit).
    FindCost::note(root, "**/*.bazel", 1, true);
    assert_eq!(FindCost::of(root), Some(u64::MAX));
    assert!(!FindCost::editor_ok(root));
    // A slow project walk (R1M: ≈ 1.5 s, past the 500 ms hard deadline of editor calls).
    FindCost::note(root, "**/BUILD", 1500, false);
    assert!(!FindCost::editor_ok(root));
    // Closing the project forgets it.
    let mut cache = WorldCache::default();
    cache.forget_root(root);
    assert_eq!(FindCost::of(root), None);
    // In-memory file systems are always cheap.
    assert!(MemFs::new("/m", &[]).editor_find_ok());
}

/// The crash loop of the v3 release gate (F-1): the first diagnostics call of a new instance (after activation,
/// after a reopen) listed its package with `find_files`, which the host answers by walking the whole project, and
/// was killed at the 500 ms hard deadline. A project's editor calls now list only after the warm-up measured its walk.
#[test]
fn editor_globs_wait_for_a_measured_cheap_project_walk() {
    let root = "/project";
    let mock = openidea_plugin::mock::MockHost::install().with_capabilities(&["project.read"]);
    mock.add_file("MODULE.bazel", "");
    mock.add_file("lib/BUILD", "");
    mock.add_file("lib/a.cc", "");
    let doc = "/project/lib/BUILD";
    let fs = ProjectFs::of_path(doc).unwrap();
    let docs = DocCache::default();
    let mut bi = BuildIndex::default();
    let glob_with = |bi: &BuildIndex, cache: &mut WorldCache| {
        let shared = Shared { docs: &docs, build_index: bi, cache, builtins: empty_builtins() };
        let w = SdkWorld::new(doc, "", Facts::default(), shared, &fs, Budget::PROVIDER);
        let r = (w.glob("/project/lib", &spec(&["*.cc"])), w.package_files("/project/lib", 10));
        (r, w.budget_left().finds)
    };
    // A fresh instance: no measurement → unknown, no `find_files` spent, nothing cached.
    let mut cache = WorldCache::default();
    let ((g, files), finds_left) = glob_with(&bi, &mut cache);
    assert_eq!((g, files), (None, Vec::<String>::new()));
    assert_eq!(finds_left, Budget::PROVIDER.finds);
    assert_eq!(FindCost::of(root), None);
    // The warm-up (a timer call, 5 s budget) measures the walk through the same `ProjectFs`.
    while !bi.warm_step(root, &fs, None) {}
    assert!(FindCost::of(root).is_some_and(|ms| ms <= EDITOR_FIND_MAX_MS));
    let ((g, files), _) = glob_with(&bi, &mut cache);
    assert_eq!(g, Some(vec!["a.cc".to_string()]));
    assert_eq!(files, ["a.cc"]);
    // A project whose walk is slow (or too large to list): editor globs stay unknown.
    FindCost::note(root, "**/BUILD", 1500, false);
    let mut cache = WorldCache::default();
    let ((g, _), finds_left) = glob_with(&bi, &mut cache);
    assert_eq!(g, None);
    assert_eq!(finds_left, Budget::PROVIDER.finds);
    FindCost::note(root, "**/BUILD", 1, true);
    assert_eq!(glob_with(&bi, &mut cache).0.0, None);
}
