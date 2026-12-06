#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Aspect materialisation (WP8a): the vendored intellij-aspect with load lines rewritten for the project.

use std::collections::BTreeMap;

/// One file of `third_party/intellij-aspect` (`include_str!`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AspectSource {
    pub rel_path: &'static str,
    pub contents: &'static str,
}

/// The embedded aspect sources.
pub fn sources() -> &'static [AspectSource] {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum RuleSet {
    Java,
    Kotlin,
    Scala,
    Python,
    Go,
    Proto,
    LegacyRulesProto,
    Cc,
    ForeignCc,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Binding {
    /// `"@@rules_java+"`.
    Canonical(String),
    /// `"@io_bazel_rules_kotlin"`.
    Apparent(String),
    Builtin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspectConfig {
    /// Project-relative, e.g. `".bazelbsp"` or `"sub/.bazelbsp"`.
    pub dir: String,
    /// `""` or `"sub/"` when the project root is below the workspace root.
    pub package_prefix: String,
    pub bazel_version: gd_core::BazelVersion,
    pub os: String,
    pub bindings: BTreeMap<RuleSet, Binding>,
    pub attr_aspects: Option<Vec<String>>,
    pub drop_no_ide: bool,
}

/// Every IA file with loads rewritten (IA sdk/lib transformers: relative, external repos, builtin removal + constant
/// injection, scala toolchain, platforms), empty BUILD per dir, `config/{BUILD,config.bzl,aspect.bzl}`; header
/// comment. Returns `(project-rel path, contents)`.
pub fn materialize(cfg: &AspectConfig) -> Vec<(String, String)> {
    todo!()
}

/// `"//<prefix>.bazelbsp/config:aspect.bzl%intellij_aspect"`.
pub fn aspect_label(cfg: &AspectConfig) -> String {
    todo!()
}

/// `None` = delete the line.
pub fn rewrite_load_line(line: &str, cfg: &AspectConfig) -> Option<String> {
    todo!()
}
