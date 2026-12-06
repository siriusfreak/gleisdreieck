//! Parsed open documents (docs/DESIGN.md §3.1, §3.3; 13a-1): `(path, version)` → `Rc<DocEntry>` (text, parse,
//! analysis, line index), LRU 64, one entry per path (the newest version). The syntax provider gets only
//! `(language, text)`, so a second small cache keyed by the text itself serves highlights, outline and folding.
//!
//! Every editor call of a document version parses it at most once; providers then answer from the entry.

use gd_core::LineIndex;
use gd_starlark_sema::Analysis;
use gd_starlark_syntax::{FileKind, Parse};
use std::rc::Rc;

/// Documents kept (§3.3).
pub const CAPACITY: usize = 64;
/// Texts kept for the syntax provider.
pub const SYNTAX_CAPACITY: usize = 8;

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
}

impl DocEntry {
    /// Parses and analyses `text` as the file `path`.
    pub fn new(path: &str, version: u64, text: &str) -> Self {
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
        }
    }

    /// An entry for an already parsed text (shared with the syntax-provider cache).
    pub fn with_parse(path: &str, version: u64, src: Rc<(String, Parse)>, li: LineIndex) -> Self {
        let kind = gd_starlark_syntax::file_kind(path);
        let analysis = gd_starlark_sema::analyze(&src.1, kind);
        Self { path: path.to_string(), version, src, analysis, li, kind }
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
    /// Text and parse.
    pub src: Rc<(String, Parse)>,
    /// Line index.
    pub li: LineIndex,
    /// File kind: the path's when an open document has this text, else guessed from the content.
    pub kind: FileKind,
}

/// Parsed open documents and recent syntax-provider texts.
#[derive(Default)]
pub struct DocCache {
    /// `(last use, entry)`, at most [`CAPACITY`], one per path.
    docs: Vec<(u64, Rc<DocEntry>)>,
    /// `(last use, entry)`, at most [`SYNTAX_CAPACITY`].
    syntax: Vec<(u64, Rc<SyntaxEntry>)>,
    clock: u64,
}

fn hash(text: &str) -> u64 {
    gd_core::fnv1a64(text.as_bytes())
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
        self.docs.retain(|(_, e)| e.path != path);
        if self.docs.len() >= CAPACITY
            && let Some(oldest) = self.docs.iter().enumerate().min_by_key(|(_, (u, _))| *u).map(|(i, _)| i)
        {
            self.docs.swap_remove(oldest);
        }
        self.docs.push((now, entry.clone()));
        entry
    }

    /// The newest cached version of an open document (used to answer `read_parsed` for it: unsaved text wins).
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
    /// when there is one (the syntax provider is not told the path), else guessed with [`guess_kind`].
    pub fn syntax(&mut self, text: &str) -> Rc<SyntaxEntry> {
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
        if self.syntax.len() >= SYNTAX_CAPACITY
            && let Some(oldest) = self.syntax.iter().enumerate().min_by_key(|(_, (u, _))| *u).map(|(i, _)| i)
        {
            self.syntax.swap_remove(oldest);
        }
        self.syntax.push((now, entry.clone()));
        entry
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
    fn kinds_are_guessed_from_content() {
        let k = |t: &str| guess_kind(&gd_starlark_syntax::parse(t));
        assert_eq!(k("module(name = \"m\")\nbazel_dep(name = \"x\", version = \"1\")\n"), FileKind::Module);
        assert_eq!(k("cc_library(name = \"x\")\n"), FileKind::Build);
        assert_eq!(k("def f():\n    pass\nf(name = \"x\")\n"), FileKind::Extension);
        assert_eq!(k("X = 1\n"), FileKind::Extension);
    }
}
