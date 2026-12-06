#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! `.bazelproject` parsing, model, imports, checks, completion and docs (docs/DESIGN.md §2.4.6, WP5).
//!
//! Port of `HG/intellij.bazel.projectview` (hirschgarten-sync.md §4; hirschgarten-languages.md §26).

use gd_core::{CompletionCandidate, Diag, Edit, Fix, HoverContent, TextRange};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Section,
    Import { optional: bool },
    Comment,
    Blank,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub name_range: TextRange,
    pub items: Vec<(String, TextRange)>,
    pub range: TextRange,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PvFile {
    pub sections: Vec<Section>,
    /// `(try, path, range)`.
    pub imports: Vec<(bool, String, TextRange)>,
    pub errors: Vec<Diag>,
}

/// HG lexer/parser rules incl. "# not a comment after content".
pub fn parse(text: &str) -> PvFile {
    todo!()
}

/// `(range, SDK highlight kind)`.
pub fn highlights(text: &str) -> Vec<(TextRange, &'static str)> {
    todo!()
}

/// `(name, range, name_range)`.
pub fn outline(text: &str) -> Vec<(String, TextRange, TextRange)> {
    todo!()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Excludable<T> {
    pub value: T,
    pub excluded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ShardingApproach {
    ExpandAndShard,
    QueryAndShard,
    ShardOnly,
}

/// The typed project view; defaults per hirschgarten-sync.md §4.3.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProjectView {
    pub targets: Vec<Excludable<String>>,
    pub directories: Vec<Excludable<String>>,
    pub derive_targets_from_directories: bool,
    pub build_flags: Vec<String>,
    pub sync_flags: Vec<String>,
    pub debug_flags: Vec<String>,
    pub bazel_binary: Option<String>,
    pub allow_manual_targets_sync: bool,
    pub import_depth: i32,
    pub enabled_rules: Vec<String>,
    pub aspects_attrs: Option<Vec<String>>,
    pub drop_no_ide: bool,
    pub shard_sync: bool,
    pub target_shard_size: u32,
    pub sharding_approach: Option<ShardingApproach>,
    pub index: Vec<String>,
    pub gazelle_target: Option<String>,
    pub import_run_configurations: Vec<String>,
    pub run_config_run_with_bazel: Option<bool>,
    pub test_sources: Vec<String>,
}

impl Default for ProjectView {
    /// The hirschgarten defaults (hirschgarten-sync.md §4.3): empty lists, `import_depth = -1`,
    /// `target_shard_size = 1000`, everything else off / unset.
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            directories: Vec::new(),
            derive_targets_from_directories: false,
            build_flags: Vec::new(),
            sync_flags: Vec::new(),
            debug_flags: Vec::new(),
            bazel_binary: None,
            allow_manual_targets_sync: false,
            import_depth: -1,
            enabled_rules: Vec::new(),
            aspects_attrs: None,
            drop_no_ide: false,
            shard_sync: false,
            target_shard_size: 1000,
            sharding_approach: None,
            index: Vec::new(),
            gazelle_target: None,
            import_run_configurations: Vec::new(),
            run_config_run_with_bazel: None,
            test_sources: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedView {
    pub view: ProjectView,
    pub files: Vec<String>,
    /// `(file, diagnostic)`.
    pub problems: Vec<(String, Diag)>,
}

/// Imports in place, cycles skipped, outside-root ignored.
pub fn load(root_rel: &str, read: &mut dyn FnMut(&str) -> Option<String>) -> LoadedView {
    todo!()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Located {
    Existing(String),
    CreateDefault { path: String, contents: String },
}

pub fn locate(
    override_path: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
    read: &mut dyn FnMut(&str) -> Option<String>,
) -> Located {
    todo!()
}

pub const DEFAULT_PATH: &str = ".bazelbsp/.bazelproject";

/// Header comment + `derive_targets_from_directories: true` + `directories: .`.
pub fn default_template() -> String {
    todo!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SectionDef {
    pub name: &'static str,
    pub list: bool,
    pub ty: ValueType,
    pub doc_markdown: &'static str,
    pub deprecated: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueType {
    Bool,
    Int,
    Path,
    ExcludablePath,
    Label,
    ExcludableLabel,
    /// Commands the flags apply to.
    Flag(&'static [&'static str]),
    Str,
    Glob,
    Enum(&'static [&'static str]),
}

pub fn sections() -> &'static [SectionDef] {
    todo!()
}

/// Host questions for diagnostics and completion.
#[derive(Clone, Copy)]
pub struct PvContext<'a> {
    pub exists: &'a dyn Fn(&str) -> bool,
    pub is_dir: &'a dyn Fn(&str) -> bool,
    pub target_labels: &'a dyn Fn(&str) -> Vec<String>,
}

/// Ids: unsupported_section, invalid_value, missing_path, unknown_flag, flag_not_allowed, unresolved_import,
/// deprecation; honours `# suppress: id`.
pub fn diagnostics(text: &str, ctx: &PvContext) -> Vec<Diag> {
    todo!()
}

pub fn completions(text: &str, offset: u32, ctx: &PvContext) -> Vec<CompletionCandidate> {
    todo!()
}

/// Section docs, flag docs (via gd-bazelrc).
pub fn hover(text: &str, offset: u32) -> Option<HoverContent> {
    todo!()
}

/// Merge duplicate sections, replace deprecated `index_*` by `index`.
pub fn code_actions(text: &str, range: TextRange) -> Vec<Fix> {
    todo!()
}

/// `(range, project-rel path)`.
pub fn document_links(text: &str) -> Vec<(TextRange, String)> {
    todo!()
}

/// The **only** implementation of project-view → sync patterns (hirschgarten-sync.md §4.3). Project-view paths are
/// project-root-relative; `package_prefix` ("" or "sub/") maps them into the workspace (`.` → `//sub/...`).
/// `has_build_file` takes project-relative dirs. Includes first, excludes after; Err when there are only excludes.
pub fn derived_patterns(
    view: &ProjectView,
    package_prefix: &str,
    has_build_file: &dyn Fn(&str) -> Option<bool>,
) -> Result<Vec<gd_label::patterns::TargetPattern>, String> {
    todo!()
}

/// Add/Exclude actions (HG semantics).
pub fn edit_directories(text: &str, project_rel_dir: &str, include: bool) -> Vec<Edit> {
    todo!()
}

/// For sync-time pattern diagnostics.
pub fn line_of_entry(text: &str, section: &str, value: &str) -> Option<TextRange> {
    todo!()
}
