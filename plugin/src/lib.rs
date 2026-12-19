//! gleisdreieck — Bazel for OpenIDEA (docs/DESIGN.md §3). Glue only: every SDK export is a one-line delegation
//! (`exports.rs`) to free functions in `editor/` (13a), `run/` and `ui/` (13b) and the host/engine glue (13c).
//!
//! Ownership (§3.1): 13c owns this file, `exports.rs`, `state.rs`, `commands.rs`, `events.rs` after WP0 wrote them;
//! the frozen parts (`exports.rs`, the `Gleisdreieck` struct, the routers) change only through the integrator.

pub mod buildindex;
pub mod commands;
pub mod convert;
pub mod daemon;
pub mod doccache;
pub mod editor;
pub mod effects;
pub mod events;
mod exports;
pub mod go;
pub mod hostio;
pub mod jvm;
#[cfg(test)]
mod manifest_lint;
pub mod navindex;
pub mod prof;
pub mod run;
pub mod selfcheck;
pub mod state;
pub mod structure;
pub mod ui;
pub mod world;

pub use state::Gleisdreieck;

/// Provider kinds backed by an exported trait (§3.12); the manifest lint test (§6.3) checks that every
/// `[[contributes.providers]] kinds` entry is in this list.
pub static EXPORTED_KINDS: &[&str] = &[
    // Providers
    "completion",
    "definition",
    "code-actions",
    // 1:1 traits
    "hover",
    "diagnostics",
    "semantic-tokens",
    "rename",
    "injections",
    // LanguageFeatures
    "formatting",
    "signature-help",
    "document-links",
    "document-highlights",
    "selection-ranges",
    "gutter-actions",
];

/// Language ids served by the plugin (`plugin/languages/*.toml`).
pub mod lang {
    pub const STARLARK: &str = "starlark";
    pub const BAZELPROJECT: &str = "bazelproject";
    pub const BAZELRC: &str = "bazelrc";
    pub const BAZELVERSION: &str = "bazelversion";
}

#[cfg(test)]
mod tests {
    /// WP0 smoke test: the manifest and the settings schema parse, and provider kinds are exported (the full lint is
    /// 13c's manifest test, §6.3).
    #[test]
    fn manifest_and_schema_parse() {
        let dir = env!("CARGO_MANIFEST_DIR");
        let manifest: toml::Value =
            toml::from_str(&std::fs::read_to_string(format!("{dir}/plugin.toml")).unwrap()).unwrap();
        assert_eq!(manifest["id"].as_str(), Some("gleisdreieck.bazel"));
        let providers = manifest["contributes"]["providers"].as_array().unwrap();
        for p in providers {
            for k in p["kinds"].as_array().unwrap() {
                assert!(super::EXPORTED_KINDS.contains(&k.as_str().unwrap()), "kind {k} not exported");
            }
        }
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(format!("{dir}/settings.schema.json")).unwrap()).unwrap();
        let keys: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
        // 13 v2.1 keys + 8 v3 daemon keys (docs/DESIGN-v3-daemon.md §9.3; WP25 settings delta) + `generatedSources` (v4)
        // + `libraryJars`, `daemonUpdate` (0.2.2).
        assert_eq!(keys.len(), 24);
        let s = gd_engine::Settings::default();
        assert_eq!(schema["properties"]["javaDebugPort"]["default"], s.java_debug_port);
        assert_eq!(schema["properties"]["maxRunConfigurations"]["default"], s.max_run_configs as u64);
    }
}
