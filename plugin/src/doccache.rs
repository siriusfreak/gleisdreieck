//! Parsed open documents (docs/DESIGN.md §3.1, §3.3; 13a-1): `(path, version)` → `Rc<DocEntry>` (text, parse,
//! analysis, line index), LRU 64, one entry per path (the newest version). The syntax provider gets only
//! `(language, text)`, so a second small cache keyed by the text itself serves highlights, outline and folding.
//!
//! Every editor call of a document version parses it at most once; providers then answer from the entry.
//!
//! Memory (D12, 256 MiB for the whole instance): a parse costs far more than its text (measured natively: ~10 B per
//! byte for real BUILD files, up to ~330 B per byte for error- or statement-dense text). So
//! - a text over [`MAX_PARSE_BYTES`] or [`MAX_PARSE_TOKENS`] is not parsed at all: its entry is the empty document
//!   (no outline, folding, diagnostics or other answers) and is not cached;
//! - both caches are bounded by an estimated size ([`DOCS_BUDGET`], [`SYNTAX_BUDGET`], see [`parse_weight`]) besides
//!   their entry counts; the entry just added is always kept;
//! - a new version of a document drops the syntax entries of the version it replaces, so typing in a large file
//!   does not keep a parse per keystroke.

use gd_core::LineIndex;
use gd_starlark_sema::Analysis;
use gd_starlark_syntax::{FileKind, Parse};
use std::rc::Rc;

/// Documents kept (§3.3).
pub const CAPACITY: usize = 64;
/// Texts kept for the syntax provider.
pub const SYNTAX_CAPACITY: usize = 8;
/// Largest text parsed (the same limit as for files read from disk, [`crate::world::MAX_READ_BYTES`]).
pub const MAX_PARSE_BYTES: usize = crate::world::MAX_READ_BYTES;
/// Most lexer tokens of a parsed text: bounds the parse of a dense text (1 MiB of `a\n` lines is 1 Mi tokens and
/// ~156 MB natively). A 1 MiB generated `go_repository` file has ~215 000 tokens.
pub const MAX_PARSE_TOKENS: usize = 256 * 1024;
/// Estimated bytes ([`parse_weight`]) of the cached documents.
pub const DOCS_BUDGET: usize = 48 << 20;
/// Estimated bytes ([`parse_weight`]) of the cached syntax-provider texts.
pub const SYNTAX_BUDGET: usize = 16 << 20;

/// Whether `text` is parsed ([`MAX_PARSE_BYTES`], [`MAX_PARSE_TOKENS`]). Texts of at most [`MAX_PARSE_TOKENS`] bytes
/// are accepted without lexing (a physical token covers at least one byte, so they have about that many at most).
pub fn parsable(text: &str) -> bool {
    text.len() <= MAX_PARSE_BYTES
        && (text.len() <= MAX_PARSE_TOKENS || gd_starlark_syntax::lexer::lex(text).len() <= MAX_PARSE_TOKENS)
}

/// Estimated heap bytes of a text with its parse and analysis (calibrated natively with a counting allocator:
/// tokens, AST and scopes ~48 B per token, plus ~200 B per top-level statement and ~150 B per syntax error).
pub fn parse_weight(src: &(String, Parse)) -> usize {
    let p = &src.1;
    src.0.len()
        + p.tokens.len().saturating_mul(48)
        + p.file.stmts.len().saturating_mul(200)
        + p.errors.len().saturating_mul(150)
}

/// One parsed document version.
pub struct DocEntry {
    /// Absolute path.
    pub path: String,
    /// Host document version.
    pub version: u64,
    /// Text and parse (shared with `World::read_parsed` answers for other documents).
    pub src: Rc<(String, Parse)>,
    /// Scopes and bindings.
    pub analysis: Analysis,
    /// Line index of the text.
    pub li: LineIndex,
    /// File kind (from the path).
    pub kind: FileKind,
    /// The text was not [`parsable`]: the entry is that of an empty text (never cached).
    pub oversized: bool,
}

impl DocEntry {
    /// Parses and analyses `text` as the file `path`; a text that is not [`parsable`] gives the entry of an empty
    /// text, marked [`DocEntry::oversized`].
    pub fn new(path: &str, version: u64, text: &str) -> Self {
        let oversized = !parsable(text);
        let text = if oversized { "" } else { text };
        let kind = gd_starlark_syntax::file_kind(path);
        let parse = gd_starlark_syntax::parse(text);
        let analysis = gd_starlark_sema::analyze(&parse, kind);
        Self {
            path: path.to_string(),
            version,
            src: Rc::new((text.to_string(), parse)),
            analysis,
            li: LineIndex::new(text),
            kind,
            oversized,
        }
    }

    /// An entry for an already parsed text (shared with the syntax-provider cache).
    pub fn with_parse(path: &str, version: u64, src: Rc<(String, Parse)>, li: LineIndex) -> Self {
        let kind = gd_starlark_syntax::file_kind(path);
        let analysis = gd_starlark_sema::analyze(&src.1, kind);
        Self { path: path.to_string(), version, src, analysis, li, kind, oversized: false }
    }

    /// The document text.
    pub fn text(&self) -> &str {
        &self.src.0
    }

    /// The parse.
    pub fn parse(&self) -> &Parse {
        &self.src.1
    }
}

/// A text seen by the syntax provider: parse, line index and the guessed file kind.
pub struct SyntaxEntry {
    hash: u64,
    /// Text and parse (of the empty text for a text that is not [`parsable`]).
    pub src: Rc<(String, Parse)>,
    /// Line index.
    pub li: LineIndex,
    /// File kind: the path's when an open document has this text, else guessed from the content.
    pub kind: FileKind,
}

/// Parsed open documents and recent syntax-provider texts.
#[derive(Default)]
pub struct DocCache {
    /// `(last use, entry)`, at most [`CAPACITY`] and [`DOCS_BUDGET`], one per path.
    docs: Vec<(u64, Rc<DocEntry>)>,
    /// `(last use, entry)`, at most [`SYNTAX_CAPACITY`] and [`SYNTAX_BUDGET`].
    syntax: Vec<(u64, Rc<SyntaxEntry>)>,
    clock: u64,
}

fn hash(text: &str) -> u64 {
    gd_core::fnv1a64(text.as_bytes())
}

/// Adds `entry` to an LRU list, first evicting the least recently used entries while the list is full or the
/// estimated size would exceed `budget` (the new entry is always added).
fn insert_lru<T>(
    list: &mut Vec<(u64, Rc<T>)>,
    now: u64,
    entry: Rc<T>,
    cap: usize,
    budget: usize,
    weight: fn(&T) -> usize,
) {
    let w = weight(&entry);
    let mut total: usize = list.iter().map(|(_, e)| weight(e)).sum();
    while !list.is_empty() && (list.len() >= cap || total.saturating_add(w) > budget) {
        let Some(oldest) = list.iter().enumerate().min_by_key(|(_, (u, _))| *u).map(|(i, _)| i) else { break };
        let (_, gone) = list.swap_remove(oldest);
        total = total.saturating_sub(weight(&gone));
    }
    list.push((now, entry));
}

fn doc_weight(e: &DocEntry) -> usize {
    parse_weight(&e.src)
}

fn syntax_weight(e: &SyntaxEntry) -> usize {
    parse_weight(&e.src)
}

impl DocCache {
    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// The entry of `(path, version)` with this text: cached, or parsed now (replacing older versions of the path and
    /// evicting the least recently used document when full).
    pub fn get(&mut self, path: &str, version: u64, text: &str) -> Rc<DocEntry> {
        // Keyed by the normalised path: `World::read_parsed` and `files-changed` look documents up that way.
        let normalized = gd_core::paths::normalize(path);
        let path = normalized.as_str();
        let now = self.tick();
        if let Some((used, e)) = self.docs.iter_mut().find(|(_, e)| e.path == path)
            && e.version == version
            && e.text() == text
        {
            *used = now;
            return e.clone();
        }
        // The syntax provider usually saw this text first: reuse its parse.
        let h = hash(text);
        let entry = match self.syntax.iter().find(|(_, e)| e.hash == h && e.src.0 == text) {
            Some((_, s)) => Rc::new(DocEntry::with_parse(path, version, s.src.clone(), s.li.clone())),
            None => Rc::new(DocEntry::new(path, version, text)),
        };
        // The replaced version is stale, and so are the syntax entries of its text.
        if let Some(i) = self.docs.iter().position(|(_, e)| e.path == path) {
            let (_, old) = self.docs.swap_remove(i);
            if !Rc::ptr_eq(&old.src, &entry.src) {
                self.syntax.retain(|(_, s)| !Rc::ptr_eq(&s.src, &old.src));
            }
        }
        if !entry.oversized {
            insert_lru(&mut self.docs, now, entry.clone(), CAPACITY, DOCS_BUDGET, doc_weight);
        }
        entry
    }

    /// The newest cached version of an open document (used to answer `read_parsed` for it: unsaved text wins). An
    /// open document too large to parse has none (its text is unknown, like that of a too large file on disk).
    pub fn latest(&self, path: &str) -> Option<Rc<DocEntry>> {
        let path = gd_core::paths::normalize(path);
        self.docs.iter().find(|(_, e)| e.path == path).map(|(_, e)| e.clone())
    }

    /// Forgets a document (closed, deleted or renamed on disk).
    pub fn forget(&mut self, path: &str) {
        let path = gd_core::paths::normalize(path);
        self.docs.retain(|(_, e)| e.path != path);
    }

    /// Number of cached documents.
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    /// No document is cached.
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// The syntax-provider entry of `text`. The file kind is taken from an open document with exactly this text
    /// when there is one (the syntax provider is not told the path), else guessed with [`guess_kind`]. A text that is
    /// not [`parsable`] gets the (uncached) entry of the empty text.
    pub fn syntax(&mut self, text: &str) -> Rc<SyntaxEntry> {
        if !parsable(text) {
            let parse = gd_starlark_syntax::parse("");
            let src = Rc::new((String::new(), parse));
            return Rc::new(SyntaxEntry { hash: hash(""), src, li: LineIndex::new(""), kind: FileKind::Extension });
        }
        let now = self.tick();
        let h = hash(text);
        if let Some((used, e)) = self.syntax.iter_mut().find(|(_, e)| e.hash == h && e.src.0 == text) {
            *used = now;
            return e.clone();
        }
        let doc = self.docs.iter().map(|(_, e)| e).find(|e| e.text() == text).cloned();
        let entry = match doc {
            Some(d) => SyntaxEntry { hash: h, src: d.src.clone(), li: d.li.clone(), kind: d.kind },
            None => {
                let parse = gd_starlark_syntax::parse(text);
                let kind = guess_kind(&parse);
                SyntaxEntry { hash: h, src: Rc::new((text.to_string(), parse)), li: LineIndex::new(text), kind }
            }
        };
        let entry = Rc::new(entry);
        insert_lru(&mut self.syntax, now, entry.clone(), SYNTAX_CAPACITY, SYNTAX_BUDGET, syntax_weight);
        entry
    }

    /// Estimated bytes held by the caches ([`parse_weight`]; a parse shared by both caches counts once).
    pub fn weight(&self) -> usize {
        let docs: usize = self.docs.iter().map(|(_, e)| doc_weight(e)).sum();
        let syntax: usize = self
            .syntax
            .iter()
            .filter(|(_, s)| !self.docs.iter().any(|(_, d)| Rc::ptr_eq(&d.src, &s.src)))
            .map(|(_, s)| syntax_weight(s))
            .sum();
        docs + syntax
    }

    /// Number of cached syntax-provider texts.
    pub fn syntax_len(&self) -> usize {
        self.syntax.len()
    }
}

/// Callees that only appear at the top level of `MODULE.bazel` files.
const MODULE_FUNCTIONS: &[&str] = &[
    "archive_override",
    "bazel_dep",
    "git_override",
    "include",
    "local_path_override",
    "module",
    "multiple_version_override",
    "register_execution_platforms",
    "register_toolchains",
    "single_version_override",
    "use_extension",
    "use_repo",
    "use_repo_rule",
];

/// The file kind of a text without a path (syntax provider): a file with `def`s is an extension, one calling
/// MODULE-only functions (`bazel_dep`, `module`, `use_repo`, …) is a module file, else one with a top-level rule call
/// `x(name = "…")` is a BUILD file; anything else is treated as an extension (no rule targets in the outline).
pub fn guess_kind(p: &Parse) -> FileKind {
    use gd_starlark_syntax::ast::Stmt;
    if p.file.stmts.iter().any(|s| matches!(s, Stmt::Def(_))) {
        return FileKind::Extension;
    }
    let calls = gd_starlark_syntax::query::top_level_calls(&p.file);
    if calls.iter().any(|c| MODULE_FUNCTIONS.contains(&c.callee_name)) {
        return FileKind::Module;
    }
    if calls.iter().any(|c| c.name.is_some()) {
        return FileKind::Build;
    }
    FileKind::Extension
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_reused_per_version_and_replaced_by_newer_ones() {
        let mut c = DocCache::default();
        let a = c.get("/p/BUILD", 1, "x = 1\n");
        let b = c.get("/p/BUILD", 1, "x = 1\n");
        assert!(Rc::ptr_eq(&a, &b));
        assert_eq!(a.kind, FileKind::Build);
        let n = c.get("/p/BUILD", 2, "x = 2\n");
        assert!(!Rc::ptr_eq(&a, &n));
        assert_eq!(c.len(), 1);
        assert_eq!(c.latest("/p/BUILD").unwrap().version, 2);
        // Same version, different text (a host reusing versions) parses again.
        let m = c.get("/p/BUILD", 2, "x = 3\n");
        assert_eq!(m.text(), "x = 3\n");
        c.forget("/p/BUILD");
        assert!(c.is_empty());
    }

    #[test]
    fn documents_are_keyed_by_the_normalised_path() {
        let mut c = DocCache::default();
        c.get("/p//a/./BUILD", 1, "x = 1\n");
        assert_eq!(c.latest("/p/a/BUILD").unwrap().path, "/p/a/BUILD");
        c.forget("/p/a//BUILD");
        assert!(c.is_empty());
    }

    #[test]
    fn the_least_recently_used_document_is_evicted() {
        let mut c = DocCache::default();
        for i in 0..CAPACITY {
            c.get(&format!("/p/{i}.bzl"), 1, "");
        }
        c.get("/p/0.bzl", 1, "");
        c.get("/p/new.bzl", 1, "");
        assert_eq!(c.len(), CAPACITY);
        assert!(c.latest("/p/0.bzl").is_some());
        assert!(c.latest("/p/1.bzl").is_none());
    }

    #[test]
    fn syntax_entries_take_the_kind_of_an_open_document() {
        let mut c = DocCache::default();
        let text = "foo(name = \"x\")\n";
        assert_eq!(c.syntax(text).kind, FileKind::Build);
        let mut c = DocCache::default();
        c.get("/p/defs.bzl", 1, text);
        let e = c.syntax(text);
        assert_eq!(e.kind, FileKind::Extension);
        assert!(Rc::ptr_eq(&e, &c.syntax(text)));
    }

    #[test]
    fn documents_reuse_the_parse_of_the_syntax_provider() {
        let mut c = DocCache::default();
        let text = "cc_library(name = \"x\")\n";
        let s = c.syntax(text);
        let d = c.get("/p/BUILD", 1, text);
        assert!(Rc::ptr_eq(&s.src, &d.src));
        assert_eq!(d.kind, FileKind::Build);
    }

    #[test]
    fn a_new_version_drops_the_syntax_entry_of_the_old_one() {
        let mut c = DocCache::default();
        for v in 0..20u64 {
            let text = format!("x = {v}\n");
            c.syntax(&text);
            c.get("/p/BUILD", v, &text);
            assert_eq!(c.syntax_len(), 1, "version {v}");
        }
        // Another document's syntax entry stays.
        c.syntax("y = 1\n");
        c.get("/p/other.bzl", 1, "y = 1\n");
        c.syntax("x = 20\n");
        c.get("/p/BUILD", 20, "x = 20\n");
        assert_eq!(c.syntax_len(), 2);
    }

    #[test]
    fn texts_too_large_or_too_dense_are_not_parsed_nor_cached() {
        let big = format!("x = 1\n{}", " ".repeat(MAX_PARSE_BYTES));
        let dense = ",".repeat(MAX_PARSE_TOKENS + 1);
        assert!(parsable(&",".repeat(MAX_PARSE_TOKENS)));
        assert!(!parsable(&big) && !parsable(&dense));
        for text in [&big, &dense] {
            let mut c = DocCache::default();
            c.get("/p/BUILD", 1, "x = 1\n");
            let e = c.get("/p/BUILD", 2, text);
            assert!(e.oversized);
            assert!(e.text().is_empty() && e.parse().file.stmts.is_empty() && e.parse().errors.is_empty());
            // The older version is gone too, and the world reads the file itself (`None` = unknown).
            assert!(c.latest("/p/BUILD").is_none());
            assert!(c.is_empty());
            let s = c.syntax(text);
            assert!(s.src.0.is_empty() && s.src.1.file.stmts.is_empty());
            assert_eq!(c.syntax_len(), 0);
        }
    }

    #[test]
    fn the_caches_are_bounded_by_their_estimated_size() {
        // ~100 KiB texts with many statements: each weighs a few MiB, so far fewer than the entry counts fit.
        let text = |i: usize| format!("# {i}\n{}", "a\n".repeat(50_000));
        let mut c = DocCache::default();
        let one = parse_weight(&c.syntax(&text(0)).src);
        assert!(one > SYNTAX_BUDGET / SYNTAX_CAPACITY, "weight {one}");
        for i in 1..SYNTAX_CAPACITY {
            c.syntax(&text(i));
        }
        assert!(c.syntax_len() < SYNTAX_CAPACITY);
        assert!(c.weight() <= SYNTAX_BUDGET);
        // The newest entry is kept and still served from the cache.
        let last = text(SYNTAX_CAPACITY - 1);
        assert!(Rc::ptr_eq(&c.syntax(&last), &c.syntax(&last)));

        let mut c = DocCache::default();
        for i in 0..CAPACITY {
            c.get(&format!("/p/{i}.bzl"), 1, &text(i));
        }
        assert!(c.len() < CAPACITY);
        assert!(c.weight() <= DOCS_BUDGET);
        assert!(c.latest(&format!("/p/{}.bzl", CAPACITY - 1)).is_some());
        assert!(c.latest("/p/0.bzl").is_none());
    }

    #[test]
    fn a_single_entry_over_the_budget_is_still_kept() {
        let mut list: Vec<(u64, Rc<usize>)> = Vec::new();
        insert_lru(&mut list, 1, Rc::new(10), 4, 15, |w| *w);
        insert_lru(&mut list, 2, Rc::new(20), 4, 15, |w| *w);
        assert_eq!(list.len(), 1);
        assert_eq!(*list[0].1, 20);
        insert_lru(&mut list, 3, Rc::new(1), 4, 25, |w| *w);
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn kinds_are_guessed_from_content() {
        let k = |t: &str| guess_kind(&gd_starlark_syntax::parse(t));
        assert_eq!(k("module(name = \"m\")\nbazel_dep(name = \"x\", version = \"1\")\n"), FileKind::Module);
        assert_eq!(k("cc_library(name = \"x\")\n"), FileKind::Build);
        assert_eq!(k("def f():\n    pass\nf(name = \"x\")\n"), FileKind::Extension);
        assert_eq!(k("X = 1\n"), FileKind::Extension);
    }
}
