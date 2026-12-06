//! Cross-file helpers over [`World`]: `load()` targets, symbols of other files, label → definition targets.

use crate::scope::{Analysis, BindKind};
use crate::util;
use crate::{DefTarget, World};
use gd_core::{TextRange, paths};
use gd_label::Resolved;
use gd_starlark_syntax::{Parse, file_kind, query};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Cached analyses of other files, keyed by the identity of the world's parsed-file `Rc` (a `Weak` keeps the
/// allocation, so a live entry can never alias a newer parse).
type AnalysisCache = Vec<(Weak<(String, Parse)>, Rc<Analysis>)>;

thread_local! {
    static CACHE: RefCell<AnalysisCache> = const { RefCell::new(Vec::new()) };
}

/// Entries kept in the analysis cache.
const CACHE_SIZE: usize = 64;

/// The analysis of another file (built on demand, O(file); cached while the world keeps the same parse).
pub(crate) fn analysis_of(path: &str, parsed: &Rc<(String, Parse)>) -> Rc<Analysis> {
    let hit = CACHE.with(|c| {
        c.borrow().iter().find(|(w, _)| w.upgrade().is_some_and(|p| Rc::ptr_eq(&p, parsed))).map(|(_, a)| a.clone())
    });
    if let Some(a) = hit {
        return a;
    }
    let a = Rc::new(crate::scope::build(&parsed.1.file, file_kind(util::file_name(path))));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(w, _)| w.strong_count() > 0);
        if c.len() >= CACHE_SIZE {
            c.remove(0);
        }
        c.push((Rc::downgrade(parsed), a.clone()));
    });
    a
}

/// Outcome of resolving a `load()` module.
pub(crate) enum LoadTarget {
    /// The loaded file, parsed.
    Parsed(String, Rc<(String, Parse)>),
    /// A file that exists but could not be read/parsed (unknown).
    Unreadable,
    /// Unknown (a `World` answer was unknown).
    Unknown,
    /// Definitely unresolved.
    Unresolved,
}

/// Resolves the module label of a `load()` written in the analysed document (`from = None`) or in another file.
pub(crate) fn load_target(w: &dyn World, module: &str, from: Option<&str>) -> LoadTarget {
    let path = match from {
        None => match w.resolve_label(module, true) {
            Resolved::File(p) => p,
            Resolved::Unknown => return LoadTarget::Unknown,
            Resolved::Target { .. } | Resolved::Package { .. } | Resolved::Unresolved(_) => {
                return LoadTarget::Unresolved;
            }
        },
        Some(other) => match relative_to_other(w, module, other) {
            Some(p) => p,
            None => return LoadTarget::Unknown,
        },
    };
    match w.read_parsed(&path) {
        Some(parsed) => LoadTarget::Parsed(path, parsed),
        None => LoadTarget::Unreadable,
    }
}

/// The loaded file of a module label, when it resolves and parses.
pub(crate) fn loaded_file(w: &dyn World, module: &str, from: Option<&str>) -> Option<(String, Rc<(String, Parse)>)> {
    match load_target(w, module, from) {
        LoadTarget::Parsed(p, parsed) => Some((p, parsed)),
        _ => None,
    }
}

/// A label written in another file: absolute labels resolve through the world (the repository of the analysed
/// document is assumed), `:name` / `name` relative to the other file's directory (best effort).
fn relative_to_other(w: &dyn World, label: &str, other: &str) -> Option<String> {
    if label.starts_with("//") || label.starts_with('@') {
        return match w.resolve_label(label, true) {
            Resolved::File(p) => Some(p),
            _ => None,
        };
    }
    let name = label.strip_prefix(':').unwrap_or(label);
    Some(paths::join(util::dir_of(other), name))
}

/// A top-level symbol of a loaded file: `(path, range of its name)`, following re-exporting loads a few hops.
pub(crate) fn loaded_symbol(
    w: &dyn World,
    module: &str,
    name: &str,
    from: Option<&str>,
) -> Option<(String, TextRange)> {
    let mut module = module.to_string();
    let mut name = name.to_string();
    let mut from: Option<String> = from.map(str::to_string);
    for _ in 0..4 {
        let (path, parsed) = loaded_file(w, &module, from.as_deref())?;
        let a = analysis_of(&path, &parsed);
        let id = a.top_level(&name)?;
        let b = a.binding(id)?;
        if let BindKind::Load { load_ix, sym_ix } = b.kind
            && let Some(l) = a.loads.get(load_ix as usize)
            && let Some(sym) = l.symbols.get(sym_ix as usize)
            && let Some((m, _, _)) = &l.module
            && loaded_file(w, m, Some(&path)).is_some()
        {
            module = m.clone();
            name = sym.name.clone();
            from = Some(path);
            continue;
        }
        return Some((path, b.range));
    }
    None
}

/// The content range of the `name = "…"` literal of target `name` in a BUILD file.
pub(crate) fn target_in_build(w: &dyn World, build_file: &str, name: &str) -> Option<TextRange> {
    let parsed = w.read_parsed(build_file)?;
    let (text, p) = &*parsed;
    query::build_targets(p, text).into_iter().find(|t| t.name == name).map(|t| t.name_range)
}

/// Navigation targets of a label string (HG `BazelLabelReference.resolve` + `resolveLabel`): a rule target's `name`
/// literal (outside `load`, rule targets win over a file of the same name), a file, or the BUILD file itself
/// (macro-generated targets, wildcards).
pub(crate) fn label_targets(w: &dyn World, label: &str, only_files: bool) -> Vec<DefTarget> {
    match w.resolve_label(label, only_files) {
        Resolved::Target { build_file, name } => {
            let range = target_in_build(w, &build_file, &name);
            vec![DefTarget { path: build_file, range }]
        }
        Resolved::File(path) => {
            if !only_files && let Some(t) = rule_named_like_file(w, label, &path) {
                return vec![t];
            }
            vec![DefTarget { path, range: None }]
        }
        Resolved::Package { build_file } => vec![DefTarget { path: build_file, range: None }],
        Resolved::Unresolved(_) | Resolved::Unknown => Vec::new(),
    }
}

/// HG prefers the rule target over a source file of the same name when not inside `load` (ExternalRepoResolveTest
/// ":junit_test.bzl").
fn rule_named_like_file(w: &dyn World, label: &str, path: &str) -> Option<DefTarget> {
    let name = match label.rsplit_once(':') {
        Some((_, n)) => n,
        None if !label.starts_with("//") && !label.starts_with('@') => label,
        None => return None,
    };
    if name.is_empty() {
        return None;
    }
    let dir = path.strip_suffix(name)?.strip_suffix('/')?;
    for build in gd_label::BUILD_FILES {
        let bf = paths::join(dir, build);
        if let Some(r) = target_in_build(w, &bf, name) {
            return Some(DefTarget { path: bf, range: Some(r) });
        }
        if w.read_parsed(&bf).is_some() {
            return None;
        }
    }
    None
}
