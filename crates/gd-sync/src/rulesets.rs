#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Rule-set detection (WP8a): exact port of hirschgarten `calculateRulesets`.

use crate::aspect;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Detected {
    pub bindings: BTreeMap<aspect::RuleSet, aspect::Binding>,
    pub notes: Vec<String>,
}

/// Which direct deps (from `mod graph --output=json`) need `mod show_repo` (they map to a known rule set by name).
pub fn repos_to_show(direct: &[gd_bazel_cli::mod_out::ModuleDep]) -> Vec<String> {
    todo!()
}

/// Exact port of HG `calculateRulesets` (`ProjectResolver.kt:118-145`, `BazelBspAspectsManager.kt:80-117`):
/// http_archive URL-prefix match first (top-level `strip_prefix` only), then the version gate (protobuf ≥ 27, else
/// PROTO is dropped in favour of LEGACY_RULES_PROTO/builtin), then the apparent name, then builtin;
/// "JAVA always builtin on Bazel <= 7"; kotlin/scala imply java (hirschgarten-sync.md §5.2/§5.3).
pub fn detect(
    mapping: &gd_label::RepoMapping,
    enabled_rules: &[String],
    version: Option<&gd_core::BazelVersion>,
    semantics: &gd_bazel_cli::StarlarkSemantics,
    direct: &[gd_bazel_cli::mod_out::ModuleDep],
    show_repo: &[gd_bazel_cli::mod_out::ShowRepo],
) -> Detected {
    todo!()
}
