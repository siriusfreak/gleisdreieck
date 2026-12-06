#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Bazel builtin rule/function data and the completion/hover/signature engine (docs/DESIGN.md §2.4.4, WP3).
//!
//! Data: `data/builtins.json` (merged by `xtask gen-builtins` from hirschgarten `bazelSignatures/**`), embedded with
//! `include_str!`. Never loaded inside `activate` or an editor call (warm-up only, §3.6).

use std::collections::BTreeMap;

/// Starlark evaluation environment of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Env {
    Bzl,
    Build,
    Module,
    Repo,
    Vendor,
}

/// Bit set of [`Env`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct EnvSet(u8);

impl EnvSet {
    pub fn contains(self, env: Env) -> bool {
        todo!()
    }
}

/// HG `Environment.from`: BUILD*→Build, MODULE.bazel/*.MODULE.bazel/WORKSPACE*→Module, REPO.bazel→Repo,
/// VENDOR.bazel→Vendor, else Bzl (no syntax-crate dependency; WP4 owns a consistency test against
/// `gd_starlark_syntax::file_kind` over all HG file names).
pub fn env_for_file_name(file_name: &str) -> Env {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Origin {
    Bazel,
    RulesGo,
    RulesKotlin,
    Synthetic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ParamKind {
    Normal,
    VarArgs,
    KwArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Param {
    pub name: String,
    pub doc_html: Option<String>,
    pub default: Option<String>,
    pub named: bool,
    pub positional: bool,
    pub required: bool,
    pub aliases: Vec<String>,
    pub kind: ParamKind,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Function {
    pub name: String,
    pub doc_html: Option<String>,
    pub env: EnvSet,
    pub params: Vec<Param>,
    pub return_type: Option<String>,
    pub origin: Origin,
}

impl Function {
    /// No return type / `NoneType`.
    pub fn is_statement_like(&self) -> bool {
        todo!()
    }

    /// `"cc_library(name, srcs=[], ...)"`.
    pub fn signature_line(&self) -> String {
        todo!()
    }
}

/// The builtins of one Bazel version (name → definitions).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Builtins {
    by_name: BTreeMap<String, Vec<Function>>,
}

/// The 17 shipped versions, ascending.
pub const AVAILABLE_VERSIONS: &[&str] = &[
    "7.5.0", "7.6.0", "7.7.0", "8.0.0", "8.1.0", "8.2.0", "8.3.0", "8.4.0", "8.4.1", "8.5.0", "8.6.0", "9.0.0",
    "9.0.1", "9.1.0", "9.2.0", "9.3.0", "10.0.0",
];

/// Greatest version ≤ project; earliest if older; latest if `None`.
pub fn select_version(project: Option<&gd_core::BazelVersion>) -> &'static str {
    todo!()
}

/// Lazily built, cached per version (`OnceLock` map).
pub fn builtins(version: &str) -> &'static Builtins {
    todo!()
}

impl Builtins {
    pub fn get(&self, name: &str, env: Env) -> Option<&Function> {
        todo!()
    }

    /// Ignoring env (for "not available in X" checks).
    pub fn get_any(&self, name: &str) -> Option<&Function> {
        todo!()
    }

    pub fn all(&self, env: Env) -> impl Iterator<Item = &Function> {
        std::iter::from_fn(|| -> Option<&Function> { todo!() })
    }

    /// Including Starlark core names (`True`, `len`, …).
    pub fn is_known_global(&self, name: &str) -> bool {
        todo!()
    }
}

pub mod docs {
    use super::{Function, Param};

    /// Links `"/x"` → `"https://bazel.build/x"`.
    pub fn html_to_markdown(html: &str) -> String {
        todo!()
    }

    /// ```` "```starlark\n<signature>\n```\n\n<doc>" ````
    pub fn function_hover(f: &Function) -> String {
        todo!()
    }

    pub fn param_hover(f: &Function, p: &Param) -> String {
        todo!()
    }
}

pub mod complete {
    use super::{Builtins, Env, Function};
    use gd_core::CompletionCandidate;

    /// Insert `name($0)` snippet; `glob`/`exports_files`/`licenses` → `name(["$0"])` (HG).
    pub fn function_candidates(b: &Builtins, env: Env, statement_position: bool) -> Vec<CompletionCandidate> {
        todo!()
    }

    /// `"name = $0,"`; default `''` / `""` / `[]` / `{}` → caret inside (HG StarlarkArgumentCompletionContributor).
    pub fn argument_candidates(f: &Function, already: &[&str]) -> Vec<CompletionCandidate> {
        todo!()
    }

    pub fn signature(f: &Function, active_arg: ActiveArg) -> gd_core::SignatureInfo {
        todo!()
    }

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub enum ActiveArg {
        Positional(u32),
        Named(String),
        None,
    }
}
