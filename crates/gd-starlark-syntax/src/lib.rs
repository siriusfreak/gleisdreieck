//! Starlark syntax (docs/DESIGN.md §2.4.2, WP1): lossless lexer, logical (indent) token stream, error-tolerant
//! recursive-descent parser, owned AST, query helpers, lexical highlights, outline, folding and selection ranges.
//!
//! Port of `HG/intellij.bazel.languages/src/org/jetbrains/bazel/languages/starlark/{lexer,parser,psi}` semantics.
//! Every entry point is total: it never panics and its recursion is bounded, whatever the input (DESIGN D12).
//! All offsets are UTF-8 byte offsets.

use gd_core::TextRange;

pub mod ast;
pub mod folding;
pub mod highlight;
pub mod lexer;
pub mod outline;
mod parser;
pub mod query;
mod selection;

#[cfg(test)]
#[allow(clippy::string_slice)] // tests slice the text at ranges they assert on
mod tests;

pub use selection::selection_ranges;

/// Kind of a Starlark file, by file name (HG `BazelFileType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// `BUILD`, `BUILD.bazel`.
    Build,
    /// `MODULE.bazel`, `*.MODULE.bazel`.
    Module,
    /// `WORKSPACE`, `WORKSPACE.bazel`.
    Workspace,
    /// `REPO.bazel`.
    Repo,
    /// `VENDOR.bazel`.
    Vendor,
    /// `.bzl`, `.star`, `WORKSPACE.bzlmod`, `*.bzl.template`.
    Extension,
}

/// Exact map of HG `BazelFileType`; `*.MODULE.bazel` (Bazel ≥ 7.2 `include()` segments) → [`FileKind::Module`].
/// A path is accepted too (only its last segment counts).
pub fn file_kind(file_name: &str) -> FileKind {
    let name = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    match name {
        "BUILD.bazel" | "BUILD" => FileKind::Build,
        "MODULE.bazel" => FileKind::Module,
        "WORKSPACE.bazel" | "WORKSPACE" => FileKind::Workspace,
        "REPO.bazel" => FileKind::Repo,
        "VENDOR.bazel" => FileKind::Vendor,
        _ if name.len() > ".MODULE.bazel".len() && name.ends_with(".MODULE.bazel") => FileKind::Module,
        _ => FileKind::Extension,
    }
}

/// A syntax error; messages from HG `StarlarkBundle` `parser.*` or in the Grammar-Kit forms
/// (`<expression> expected, got 'x'`, `'x' unexpected`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// Range (empty for a missing element, placed at the end of the token before it).
    pub range: TextRange,
    /// English message.
    pub message: String,
}

/// Result of [`parse`].
#[derive(Debug, Clone, PartialEq)]
pub struct Parse {
    /// The tree.
    pub file: ast::File,
    /// The physical (lossless) tokens, including trivia.
    pub tokens: Vec<lexer::Token>,
    /// Syntax errors in source order of detection.
    pub errors: Vec<SyntaxError>,
}

/// Parses `text`; never panics, total on any input.
pub fn parse(text: &str) -> Parse {
    let tokens = lexer::lex(text);
    let stream = lexer::logical_stream(text, &tokens);
    let (file, errors) = parser::Parser::new(text, stream).finish();
    Parse { file, tokens, errors }
}
