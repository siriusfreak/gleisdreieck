#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Starlark semantics (docs/DESIGN.md §2.4.5, WP4): scopes, resolution, completion, hover, signature help,
//! definition, highlights, links, inspections, code actions, semantic tokens, rename, index edges, injections.
//!
//! Port of hirschgarten `C/languages/starlark/{references,completion,documentation,annotation,inspection,quickFixes,
//! rename}`. `World` answers that are unknown (`Resolved::Unknown`, `glob` → `None`) never produce diagnostics.

use gd_core::{CompletionCandidate, Diag, Edit, Fix, HoverContent, SignatureInfo, TextRange};
use gd_starlark_syntax::{FileKind, Parse};

/// Per-document analysis: scopes, bindings, reference → binding map, load table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Analysis {
    kind: Option<FileKind>,
}

/// Pure, per document.
pub fn analyze(p: &Parse, kind: FileKind) -> Analysis {
    todo!()
}

/// Everything sema needs from the outside world. Implemented by the plugin (cached, budget-safe) and by tests.
pub trait World {
    /// Absolute path of the analysed document.
    fn file_path(&self) -> &str;
    fn builtins(&self) -> &gd_builtins::Builtins;
    fn bazel_version(&self) -> Option<&gd_core::BazelVersion>;
    /// Relative to `file_path`.
    fn resolve_label(&self, label: &str, only_files: bool) -> gd_label::Resolved;
    /// Cached other Starlark file.
    fn read_parsed(&self, abs_path: &str) -> Option<std::rc::Rc<(String, Parse)>>;
    /// Synced/queried targets.
    fn target_labels(&self, prefix: &str, limit: usize) -> Vec<TargetHint>;
    /// Rel paths, stops at sub-packages.
    fn package_files(&self, package_dir: &str, limit: usize) -> Vec<String>;
    /// `load()` path completion.
    fn bzl_labels(&self, prefix: &str, limit: usize) -> Vec<String>;
    /// `None` = unknown (don't report).
    fn glob(&self, package_dir: &str, spec: &gd_label::glob::GlobSpec) -> Option<Vec<String>>;
    /// Apparent short form.
    fn label_display(&self, canonical: &str) -> String;
    /// Unused-declaration check for top-level `.bzl` names.
    fn is_loaded_elsewhere(&self, symbol: &str) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TargetHint {
    pub label: String,
    pub kind: String,
    pub is_test: bool,
    pub is_executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DefTarget {
    pub path: String,
    /// `None` = start of file.
    pub range: Option<TextRange>,
}

pub fn completions(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<CompletionCandidate> {
    todo!()
}

pub fn hover(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<HoverContent> {
    todo!()
}

pub fn signature_help(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Option<SignatureInfo> {
    todo!()
}

pub fn definition(p: &Parse, a: &Analysis, w: &dyn World, offset: u32) -> Vec<DefTarget> {
    todo!()
}

/// `(range, write)`.
pub fn document_highlights(p: &Parse, a: &Analysis, offset: u32) -> Vec<(TextRange, bool)> {
    todo!()
}

/// Label strings resolving to files: `(range, abs path)`.
pub fn document_links(p: &Parse, w: &dyn World) -> Vec<(TextRange, String)> {
    todo!()
}

/// Syntax errors + inspections (§4.7.4), code = inspection id.
pub fn diagnostics(p: &Parse, a: &Analysis, w: &dyn World) -> Vec<Diag> {
    todo!()
}

pub fn code_actions(p: &Parse, a: &Analysis, w: &dyn World, range: TextRange) -> Vec<Fix> {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SemKind {
    NamedArgument,
    FunctionDeclaration,
    BuildCallee,
    TypeParameter,
    TypeKeyword,
    Parameter,
    LoadedSymbol,
}

pub fn semantic_tokens(p: &Parse, a: &Analysis, kind: FileKind) -> Vec<(TextRange, SemKind)> {
    todo!()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePlan {
    pub in_file: Vec<Edit>,
    pub target_rename: Option<TargetRename>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TargetRename {
    pub canonical_label: String,
    pub old_name: String,
    pub new_name: String,
}

pub fn prepare_rename(p: &Parse, a: &Analysis, offset: u32) -> Option<(TextRange, String)> {
    todo!()
}

pub fn rename(p: &Parse, a: &Analysis, w: &dyn World, offset: u32, new_name: &str) -> Result<RenamePlan, String> {
    todo!()
}

/// Used per other file.
pub fn label_reference_edits(text: &str, p: &Parse, w: &dyn World, rename: &TargetRename) -> Vec<Edit> {
    todo!()
}

/// Keys of §4.7.6.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexEdges {
    pub definitions: Vec<(String, TextRange)>,
    pub references: Vec<(String, TextRange)>,
}

pub fn index_edges(p: &Parse, a: &Analysis, w: &dyn World) -> IndexEdges {
    todo!()
}

/// genrule `cmd`/`cmd_bash` string contents → `"shellscript"`.
pub fn injections(p: &Parse) -> Vec<TextRange> {
    todo!()
}

/// HG §14.1 algorithm.
pub fn validate_call(sig: &CallSignature, call: &gd_starlark_syntax::ast::CallExpr) -> Vec<Diag> {
    todo!()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSignature {
    pub name: String,
    pub params: Vec<SigParam>,
    pub doc_markdown: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigParam {
    pub name: String,
    pub kind: gd_builtins::ParamKind,
    pub required: bool,
    pub positional: bool,
    pub named: bool,
    pub aliases: Vec<String>,
}

impl CallSignature {
    pub fn from_builtin(f: &gd_builtins::Function) -> Self {
        todo!()
    }

    pub fn from_def(d: &gd_starlark_syntax::ast::DefStmt) -> Self {
        todo!()
    }
}
