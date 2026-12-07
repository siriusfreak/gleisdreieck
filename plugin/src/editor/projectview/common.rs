//! Helpers shared by the 13a-2 languages (`.bazelproject`, `.bazelrc`, `.bazelversion`): syntax-provider token
//! conversion, the per-call host context (project, workspace root, budgeted probes and reads) and BUILD-file lookup
//! for labels.
//!
//! Budget (§3.2): an editor call makes at most [`MAX_READS`] small file reads (each ≤ [`MAX_READ_BYTES`]) and at most
//! [`MAX_PROBES`] `stat` probes; once a budget is spent every further answer is *unknown*, and callers never turn an
//! unknown into a negative claim (no "missing file" diagnostic, no link).

use crate::buildindex::Known;
use crate::state::Gleisdreieck;
use crate::world::{Facts, HostFs, MAX_READ_BYTES, NullFs, ProjectFs};
use gd_core::{TextRange, paths};
use gd_label::{BUILD_FILES, PackageSpec, Repo, TargetSpec};
use openidea_plugin::syntax::{self, Highlight};
use openidea_plugin::{Location, Position, Range};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// File reads one editor call may make.
pub(crate) const MAX_READS: u32 = 2;
/// `stat` probes one editor call may make.
pub(crate) const MAX_PROBES: u32 = 8;

/// SDK highlight of a highlight kind name of the logic crates (`gd_projectview::highlights`,
/// `gd_bazelrc::rc::highlights`, `gd_bazelrc::version::highlights`); `None` for names the SDK does not know.
pub(crate) fn highlight(kind: &str) -> Option<Highlight> {
    Some(match kind {
        "keyword" => Highlight::Keyword,
        "string" => Highlight::String,
        "string-special" => Highlight::StringSpecial,
        "escape" => Highlight::Escape,
        "regexp" => Highlight::Regexp,
        "atom" => Highlight::Atom,
        "number" => Highlight::Number,
        "constant" => Highlight::Constant,
        "comment" => Highlight::Comment,
        "doc-comment" => Highlight::DocComment,
        "function" => Highlight::Function,
        "function-call" => Highlight::FunctionCall,
        "builtin" => Highlight::Builtin,
        "type" => Highlight::Type,
        "namespace" => Highlight::Namespace,
        "variable" => Highlight::Variable,
        "self-variable" => Highlight::SelfVariable,
        "property" => Highlight::Property,
        "attribute" => Highlight::Attribute,
        "macro" => Highlight::Macro,
        "label" => Highlight::Label,
        "tag" => Highlight::Tag,
        "operator" => Highlight::Operator,
        "punctuation" => Highlight::Punctuation,
        _ => return None,
    })
}

/// Syntax-provider tokens (UTF-8 offsets) of `(range, kind)` pairs: sorted, clamped to the text, empty and overlapping
/// ranges dropped (the host would drop them too, §2.2 of verify-starlark-plumbing).
pub(crate) fn tokens(text: &str, mut hl: Vec<(TextRange, &'static str)>) -> Vec<syntax::Token> {
    hl.sort_by_key(|(r, _)| (r.start, r.end));
    let len = text.len();
    let mut out: Vec<syntax::Token> = Vec::with_capacity(hl.len());
    let mut last_end = 0usize;
    for (r, kind) in hl {
        let (s, e) = (r.start as usize, (r.end as usize).min(len));
        if s >= e || s < last_end || !text.is_char_boundary(s) || !text.is_char_boundary(e) {
            continue;
        }
        let Some(kind) = highlight(kind) else { continue };
        out.push(syntax::Token { range: s..e, kind });
        last_end = e;
    }
    out
}

/// A location at the start of a file.
pub(crate) fn file_location(abs: &str) -> Location {
    Location { path: abs.to_string(), range: Range::default() }
}

/// A location at the start of a 0-based line.
pub(crate) fn line_location(abs: &str, line: u32) -> Location {
    let at = Position::new(line, 0);
    Location { path: abs.to_string(), range: Range::new(at, at) }
}

/// The host side of one editor call on one document: its project (if any), the workspace root and the call's probe
/// and read budget.
pub(crate) struct HostCtx {
    fs: Box<dyn HostFs>,
    /// Normalised project root.
    pub root: Option<String>,
    /// `bazel info workspace` of the last sync, else the project root.
    pub ws_root: Option<String>,
    probes: Cell<u32>,
    reads: Cell<u32>,
    cache: RefCell<HashMap<String, Option<bool>>>,
}

impl HostCtx {
    /// The context of the document at the absolute path `doc_path`.
    pub fn of(p: &Gleisdreieck, doc_path: &str) -> Self {
        let fs: Box<dyn HostFs> = match ProjectFs::of_path(doc_path) {
            Some(fs) => Box::new(fs),
            None => Box::new(NullFs),
        };
        Self::with_fs(p, fs)
    }

    /// The context over an explicit file system (tests, documents outside a project).
    pub fn with_fs(p: &Gleisdreieck, fs: Box<dyn HostFs>) -> Self {
        let root = fs.root().map(paths::normalize);
        let facts = Facts::of(&p.engine, root.as_deref());
        // Daemon mode: the daemon's workspace root (the local engine's project is closed).
        let ws_root = facts
            .remote
            .as_ref()
            .map(|r| paths::normalize(&r.ws_root))
            .or_else(|| facts.workspace_root.map(paths::normalize))
            .or_else(|| root.clone());
        HostCtx {
            fs,
            root,
            ws_root,
            probes: Cell::new(MAX_PROBES),
            reads: Cell::new(MAX_READS),
            cache: RefCell::new(HashMap::new()),
        }
    }

    /// The absolute path of a project-relative (or absolute) path; `None` without a project for a relative path.
    pub fn abs(&self, path: &str) -> Option<String> {
        if path.starts_with('/') {
            return Some(paths::normalize(path));
        }
        self.root.as_deref().map(|r| paths::join(r, path))
    }

    /// `Some(is_dir)` / `None` (absent) / `Err` unknown (budget spent, denied, outside the grants). Answers are cached
    /// for the call.
    pub fn stat(&self, abs: &str) -> Result<Option<bool>, ()> {
        if let Some(known) = self.cache.borrow().get(abs) {
            return Ok(*known);
        }
        let left = self.probes.get();
        if left == 0 {
            return Err(());
        }
        self.probes.set(left - 1);
        let answer = self.fs.stat(abs).map_err(|_| ())?;
        self.cache.borrow_mut().insert(abs.to_string(), answer);
        Ok(answer)
    }

    /// Whether a project-relative or absolute path exists; `true` when unknown (never a false "missing").
    pub fn exists_or_unknown(&self, path: &str) -> bool {
        match self.abs(path) {
            Some(abs) => self.stat(&abs).map_or(true, |a| a.is_some()),
            None => true,
        }
    }

    /// Whether a project-relative path is a directory; `false` when unknown.
    pub fn is_dir(&self, path: &str) -> bool {
        self.abs(path).is_some_and(|abs| self.stat(&abs) == Ok(Some(true)))
    }

    /// Text of a small file (≤ [`MAX_READ_BYTES`]) within the read budget; `None` = absent, too large or unknown.
    pub fn read_small(&self, abs: &str) -> Option<String> {
        let left = self.reads.get();
        if left == 0 {
            return None;
        }
        self.reads.set(left - 1);
        self.fs.read(abs).ok().flatten().filter(|t| t.len() <= MAX_READ_BYTES)
    }

    /// The files whose root-relative path matches `glob` (one host call, not budgeted: callers make at most one).
    pub fn find(&self, glob: &str, limit: u32) -> Vec<String> {
        self.fs.find(glob, limit).unwrap_or_default()
    }
}

/// The BUILD file of the absolute directory `dir`: the BUILD index when it knows, else (with `probe`) up to two
/// budgeted probes (`BUILD.bazel` wins over `BUILD`).
pub(crate) fn build_file_in(p: &Gleisdreieck, ctx: &HostCtx, dir: &str, probe: bool) -> Option<String> {
    if let Some(ri) = p.build_index.root_for(dir) {
        match ri.build_file_in(dir) {
            (Known::Yes, Some(name)) => return Some(paths::join(dir, name)),
            (Known::No, _) => return None,
            _ => {}
        }
    }
    if !probe {
        return None;
    }
    BUILD_FILES.iter().map(|n| paths::join(dir, n)).find(|f| ctx.stat(f) == Ok(Some(false)))
}

/// Where a main-repository label or pattern of a project view is defined: the target's line in its BUILD file (from
/// the target index through the `IndexQuery` seam; daemon mode: the editor's briefs cache) or the BUILD file of its package (`//a/...`, `//a:all`, a target the index does not
/// know). A leading `-` (exclusion) is ignored; external and relative labels have no location.
/// `q` is the call's one view of the index (daemon mode: one editor budget and one blocking RPC for the whole
/// provider call, however many labels it locates).
pub(crate) fn label_location(
    p: &Gleisdreieck,
    ctx: &HostCtx,
    q: &mut dyn gd_index::IndexQuery,
    text: &str,
    probe: bool,
) -> Option<Location> {
    let t = text.trim();
    let t = t.strip_prefix('-').unwrap_or(t).trim();
    let label = gd_label::parse(t).ok()?;
    if label.repo != Some(Repo::Main) {
        return None;
    }
    let ws = ctx.ws_root.as_deref()?;
    let pkg = label.package_path();
    if let (PackageSpec::Exact(_), TargetSpec::Single(_) | TargetSpec::Implicit) = (&label.package, &label.target)
        && let Some(name) = label.target_name()
        && let Some(target) = q.get(&format!("//{pkg}:{name}")).ready().flatten()
        && !target.external
        && let Some(bf) = &target.build_file
    {
        let abs = paths::join(ws, bf);
        return Some(match target.build_line {
            Some(line) if line > 0 => line_location(&abs, line - 1),
            _ => file_location(&abs),
        });
    }
    let dir = if pkg.is_empty() { ws.to_string() } else { paths::join(ws, &pkg) };
    build_file_in(p, ctx, &dir, probe).map(|f| file_location(&f))
}
