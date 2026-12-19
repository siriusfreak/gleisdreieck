//! Starlark semantics (docs/DESIGN.md §2.4.5, WP4): scopes, resolution, completion, hover, signature help,
//! definition, highlights, links, inspections, code actions, semantic tokens, rename, index edges, injections.
//!
//! Port of hirschgarten `C/languages/starlark/{references,completion,documentation,annotation,inspection,quickFixes,
//! rename}` (`C/` = `intellij.bazel.core/src/org/jetbrains/bazel/`). `World` answers that are unknown
//! (`Resolved::Unknown`, `glob` → `None`, `read_parsed` → `None`, an empty [`gd_builtins::Builtins`] before the
//! warm-up) never produce diagnostics.
//!
//! All functions are pure and total: they never panic, whatever the input, and their cost is O(file) plus the
//! [`World`] calls they make (bounded per call). Offsets are UTF-8 byte offsets.

use gd_core::{CompletionCandidate, Diag, Edit, Fix, HoverContent, SignatureInfo, TextRange};
use gd_starlark_syntax::{FileKind, Parse};

mod calls;
mod complete;
mod diag;
mod fixes;
mod hover;
mod index;
mod inject;
mod messages;
mod nav;
mod rename;
mod scope;
mod tokens;
mod util;
mod xfile;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::string_slice)]
mod tests;

pub use messages::codes;
pub use scope::Analysis;

/// Builds the per-document analysis (scopes, bindings, reference → binding map, load table). Pure, O(file).
pub fn analyze(p: &Parse, kind: FileKind) -> Analysis {
    scope::build(&p.file, kind)
}

/// Everything sema needs from the outside world. Implemented by the plugin (cached, budget-safe) and by tests.
pub trait World {
    /// Absolute path of the analysed document.
    fn file_path(&self) -> &str;
    /// Builtins of the project's Bazel version. An empty set (before the plugin's warm-up) means "unknown": no
    /// builtin-dependent diagnostics are produced.
    fn builtins(&self) -> &gd_builtins::Builtins;
    /// The project's Bazel version (`None` = unknown).
    fn bazel_version(&self) -> Option<&gd_core::BazelVersion>;
    /// `incompatible_disallow_empty_glob` of the project's `bazel info starlark-semantics` (`None` = not reported /
    /// unknown: the Bazel version's default applies). An explicit value wins over the version default
    /// (docs/DESIGN.md §2.4.3, `gd_label::glob::default_allow_empty`). Added by the review fixes
    /// (docs/IFACE-CHANGES.md).
    fn disallow_empty_glob(&self) -> Option<bool> {
        None
    }
    /// Resolves `label` relative to [`World::file_path`] (`only_files` inside `load()`).
    fn resolve_label(&self, label: &str, only_files: bool) -> gd_label::Resolved;
    /// Cached other Starlark file: its text and parse (`None` = absent or unknown).
    fn read_parsed(&self, abs_path: &str) -> Option<std::rc::Rc<(String, Parse)>>;
    /// Synced/queried targets whose label starts with `prefix` (at most `limit`).
    fn target_labels(&self, prefix: &str, limit: usize) -> Vec<TargetHint>;
    /// Package-relative paths of the files of `package_dir`, stopping at sub-packages (at most `limit`).
    fn package_files(&self, package_dir: &str, limit: usize) -> Vec<String>;
    /// `.bzl` labels of known repositories (short form) for `load()` path completion.
    fn bzl_labels(&self, prefix: &str, limit: usize) -> Vec<String>;
    /// Package-relative matches of a glob; `None` = unknown (don't report).
    fn glob(&self, package_dir: &str, spec: &gd_label::glob::GlobSpec) -> Option<Vec<String>>;
    /// Apparent short form of a canonical label (`@@//a:b` → `//a:b`).
    fn label_display(&self, canonical: &str) -> String;
    /// Unused-declaration check for top-level `.bzl` names: some other file loads `symbol` from this file.
    fn is_loaded_elsewhere(&self, _symbol: &str) -> bool {
        false
    }
    /// The text of the analysed document, when the implementation has it (used for messages and hovers that quote
    /// source text, e.g. the quote character of an unterminated string). Added by WP4 (docs/IFACE-CHANGES.md).
    fn document_text(&self) -> Option<&str> {
        None
    }
    /// The canonical label `@@<repo>//<pkg>:<rel/path>` of a file (main repository `@@//pkg:file`), derived only from
    /// the file's path and the known BUILD files (docs/DESIGN.md §4.7.6; HG `bindToElement`). `None` = unknown: index
    /// edges and cross-file target renames are then not produced. Added by WP4 (docs/IFACE-CHANGES.md).
    fn file_label(&self, _abs_path: &str) -> Option<String> {
        None
    }
}

/// A target offered by completion (label in display form).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TargetHint {
    /// Label as shown and inserted (apparent form, e.g. `//pkg:name`).
    pub label: String,
    /// Rule kind (`java_library`).
    pub kind: String,
    /// A test rule.
    pub is_test: bool,
    /// An executable rule.
    pub is_executable: bool,
}

/// A navigation target.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DefTarget {
    /// Absolute path of the target file.
    pub path: String,
    /// Range in that file; `None` = start of file.
    pub range: Option<TextRange>,
}

/// Completion candidates at `offset` (docs/DESIGN.md §4.7.2), in contributor order.
pub fn completions(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<CompletionCandidate> {
    complete::completions(p, a, w, offset)
}

/// Hover at `offset`: builtin function/parameter docs, rule-call summaries of label strings, user `def` signatures.
pub fn hover(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<HoverContent> {
    hover::hover(p, a, w, offset)
}

/// Signature help for the call around `offset` (builtins and user `def`s / lambdas, also through `load`).
pub fn signature_help(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<SignatureInfo> {
    hover::signature_help(p, a, w, offset)
}

/// Go to definition at `offset` (docs/DESIGN.md §4.7.3).
pub fn definition(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<DefTarget> {
    nav::definition(p, a, w, offset)
}

/// Occurrences of the symbol at `offset` in this file: `(range, write)`.
pub fn document_highlights(p: &Parse, a: &Analysis, offset: u32) -> Vec<(TextRange, bool)> {
    nav::document_highlights(p, a, offset)
}

/// Label strings resolving to files: `(string content range, abs path)`.
pub fn document_links(p: &Parse, w: &dyn World) -> Vec<(TextRange, String)> {
    nav::document_links(p, w)
}

/// Syntax errors + inspections (docs/DESIGN.md §4.7.4); `code` = inspection id ([`codes`]). Sorted by range.
pub fn diagnostics(p: &Parse, a: &Analysis, w: &dyn World) -> Vec<Diag> {
    diag::diagnostics(p, a, w)
}

/// Quick fixes for the diagnostics overlapping `range` (docs/DESIGN.md §4.7.5).
pub fn code_actions(p: &Parse, a: &Analysis, w: &dyn World, range: TextRange) -> Vec<Fix> {
    fixes::code_actions(p, a, w, range)
}

/// Semantic token kinds (docs/DESIGN.md §4.7.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SemKind {
    /// Name (and `=`) of a named argument.
    NamedArgument,
    /// Name of a `def`.
    FunctionDeclaration,
    /// Callee of a top-level call in BUILD and MODULE files (HG `isBazelFileTopLevelCall`; not WORKSPACE).
    BuildCallee,
    /// Type parameter declaration or use in a type.
    TypeParameter,
    /// The soft keyword `type`.
    TypeKeyword,
    /// A parameter name in a `def` / `lambda`.
    Parameter,
    /// A name bound by `load`.
    LoadedSymbol,
}

/// Semantic tokens (HG `StarlarkSemanticHighlighting`), sorted, non-overlapping.
pub fn semantic_tokens(p: &Parse, a: &Analysis, kind: FileKind) -> Vec<(TextRange, SemKind)> {
    tokens::semantic_tokens(p, a, kind)
}

/// The edits of a rename: this document, plus a target rename to apply to other files with
/// [`label_reference_edits`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePlan {
    /// Edits of the analysed document.
    pub in_file: Vec<Edit>,
    /// Set when a BUILD target is renamed.
    pub target_rename: Option<TargetRename>,
}

/// A renamed BUILD target.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TargetRename {
    /// `@@repo//pkg:old_name`.
    pub canonical_label: String,
    /// Old target name.
    pub old_name: String,
    /// New target name.
    pub new_name: String,
}

/// The renameable range and current name at `offset` (locals, parameters, top-level symbols, load aliases, BUILD
/// target names); `None` elsewhere.
pub fn prepare_rename(p: &Parse, a: &Analysis, offset: u32) -> Option<(TextRange, String)> {
    rename::prepare_rename(p, a, offset)
}

/// Plans a rename at `offset` (docs/DESIGN.md §4.7.7). `Err` carries a user-facing message.
pub fn rename(p: &Parse, a: &Analysis, w: &dyn World, offset: u32, new_name: &str) -> Result<RenamePlan, String> {
    rename::rename(p, a, w, offset, new_name)
}

/// Edits of another file (`text`/`p`, `w` answering relative to that file) updating label strings that refer to the
/// renamed target.
pub fn label_reference_edits(text: &str, p: &Parse, w: &dyn World, rename: &TargetRename) -> Vec<Edit> {
    rename::label_reference_edits(text, p, w, rename)
}

/// Keys of docs/DESIGN.md §4.7.6.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexEdges {
    /// `(key, range)` of definitions.
    pub definitions: Vec<(String, TextRange)>,
    /// `(key, range)` of references.
    pub references: Vec<(String, TextRange)>,
}

pub use index::{MAX_ANCHORS, MAX_KEY_BYTES};

/// Document-indexer edges (docs/DESIGN.md §4.7.6): O(file); uses only [`World::file_path`] and
/// [`World::file_label`] (no other file is read, no repository mapping). Empty when the file label is unknown.
/// At most [`MAX_ANCHORS`] definitions + references, keys of at most [`MAX_KEY_BYTES`], no duplicates.
pub fn index_edges(p: &Parse, a: &Analysis, w: &dyn World) -> IndexEdges {
    index::index_edges(p, a, w)
}

/// `genrule(cmd = …, cmd_bash = …)` string contents → language `"shellscript"` (HG `GenruleCommandShellInjector`).
pub fn injections(p: &Parse) -> Vec<TextRange> {
    inject::injections(p)
}

/// Validates a call against a signature (HG §14.1 algorithm, `StarlarkFunctionCallValidationInspection`); codes
/// `call-validation`.
pub fn validate_call(sig: &CallSignature, call: &gd_starlark_syntax::ast::CallExpr) -> Vec<Diag> {
    calls::validate_call(sig, call)
}

/// A callable's parameters, as used by call validation and signature help.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSignature {
    /// Function name.
    pub name: String,
    /// Parameters in declaration order.
    pub params: Vec<SigParam>,
    /// Documentation (Markdown).
    pub doc_markdown: Option<String>,
}

/// One parameter of a [`CallSignature`] (HG `StarlarkFuncParam`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigParam {
    /// Name without `*` / `**`.
    pub name: String,
    /// Normal, `*args` or `**kwargs`.
    pub kind: gd_builtins::ParamKind,
    /// Must be passed.
    pub required: bool,
    /// May be passed positionally.
    pub positional: bool,
    /// May be passed by keyword.
    pub named: bool,
    /// Other keyword names binding to this parameter.
    pub aliases: Vec<String>,
}

impl CallSignature {
    /// HG `StarlarkGlobalFunctionInfoProvider`.
    pub fn from_builtin(f: &gd_builtins::Function) -> Self {
        calls::from_builtin(f)
    }

    /// HG `StarlarkCallableFunctionInfoProvider.getSignature`.
    pub fn from_def(d: &gd_starlark_syntax::ast::DefStmt) -> Self {
        calls::from_params(&d.name.name, &d.params, None)
    }
}
