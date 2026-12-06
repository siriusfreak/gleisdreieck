//! All sections (hirschgarten `DefaultProjectViewSectionProvider`, `ProjectViewSectionProvider.kt`) with their value
//! types, documentation (`docs.rs`) and deprecations.

use crate::docs;
use crate::{SectionDef, ValueType};

const BUILD: &[&str] = &["build"];
const RUN_TEST: &[&str] = &["run", "test"];
/// `ShardingApproach` entries, lower case.
pub(crate) const SHARDING_VARIANTS: &[&str] = &["expand_and_shard", "query_and_shard", "shard_only"];
pub(crate) const BOOL_VARIANTS: &[&str] = &["true", "false"];

const fn def(name: &'static str, list: bool, ty: ValueType, doc_markdown: &'static str) -> SectionDef {
    SectionDef { name, list, ty, doc_markdown, deprecated: None }
}

const fn deprecated(
    name: &'static str,
    list: bool,
    ty: ValueType,
    doc_markdown: &'static str,
    message: &'static str,
) -> SectionDef {
    SectionDef { name, list, ty, doc_markdown, deprecated: Some(message) }
}

/// In hirschgarten's registration order.
pub(crate) static SECTIONS: [SectionDef; 24] = [
    def("allow_manual_targets_sync", false, ValueType::Bool, docs::ALLOW_MANUAL_TARGETS_SYNC),
    def("bazel_binary", false, ValueType::Path, docs::BAZEL_BINARY),
    def("build_flags", true, ValueType::Flag(BUILD), docs::BUILD_FLAGS),
    def("debug_flags", true, ValueType::Flag(RUN_TEST), docs::DEBUG_FLAGS),
    def("derive_targets_from_directories", false, ValueType::Bool, docs::DERIVE_TARGETS_FROM_DIRECTORIES),
    def("directories", true, ValueType::ExcludablePath, docs::DIRECTORIES),
    def("dot_idea_directory_location", false, ValueType::Path, docs::DOT_IDEA_DIRECTORY_LOCATION),
    def("enabled_rules", true, ValueType::Str, docs::ENABLED_RULES),
    def("aspects_attrs", true, ValueType::Str, docs::ASPECTS_ATTRS),
    def("drop_no_ide", false, ValueType::Bool, docs::DROP_NO_IDE),
    def("gazelle_target", false, ValueType::Label, docs::GAZELLE_TARGET),
    def("import_depth", false, ValueType::Int, docs::IMPORT_DEPTH),
    def("import_run_configurations", true, ValueType::Path, docs::IMPORT_RUN_CONFIGURATIONS),
    def("index", true, ValueType::Glob, docs::INDEX),
    def("run_config_run_with_bazel", false, ValueType::Bool, docs::RUN_CONFIG_RUN_WITH_BAZEL),
    def("shard_sync", false, ValueType::Bool, docs::SHARD_SYNC),
    def("sharding_approach", false, ValueType::Enum(SHARDING_VARIANTS), docs::SHARDING_APPROACH),
    def("sync_flags", true, ValueType::Flag(BUILD), docs::SYNC_FLAGS),
    def("target_shard_size", false, ValueType::Int, docs::TARGET_SHARD_SIZE),
    def("targets", true, ValueType::ExcludableLabel, docs::TARGETS),
    // deprecated sections
    deprecated(
        "index_additional_files_in_directories",
        true,
        ValueType::Glob,
        docs::INDEX_ADDITIONAL_FILES_IN_DIRECTORIES,
        "Section 'index_additional_files_in_directories' is deprecated. Use section 'index' instead.",
    ),
    deprecated(
        "index_all_files_in_directories",
        false,
        ValueType::Bool,
        docs::INDEX_ALL_FILES_IN_DIRECTORIES,
        "Section 'index_all_files_in_directories' is deprecated. Use section 'index' instead.",
    ),
    deprecated(
        "python_debug_flags",
        true,
        ValueType::Flag(RUN_TEST),
        docs::PYTHON_DEBUG_FLAGS,
        "Section 'python_debug_flags' is deprecated. Use section 'debug_flags' instead.",
    ),
    deprecated(
        "test_sources",
        true,
        ValueType::Glob,
        docs::TEST_SOURCES,
        "Section 'test_sources' is deprecated. If it is used incorrectly or left outdated, it can cause \
         false-positive unresolved references. Mark each Bazel target that contains test code with the 'testonly' \
         Bazel attribute instead.",
    ),
];

pub(crate) fn find(name: &str) -> Option<&'static SectionDef> {
    SECTIONS.iter().find(|s| s.name == name)
}

/// Path checks of hirschgarten `ProjectViewSectionType.path(existing, insideProjectRoot)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PathRules {
    pub existing: bool,
    pub inside_root: bool,
    /// `file(extension)` — completion filter only.
    pub extension: Option<&'static str>,
}

pub(crate) fn path_rules(name: &str) -> PathRules {
    match name {
        "bazel_binary" => PathRules { existing: true, ..PathRules::default() },
        "dot_idea_directory_location" => PathRules { inside_root: true, ..PathRules::default() },
        "import_run_configurations" => PathRules { existing: true, extension: Some(".xml"), ..PathRules::default() },
        _ => PathRules::default(),
    }
}

/// The replacement of a deprecated section and its quick fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeprecationFix {
    MergeInto(&'static str),
    ReplaceWithIndex,
}

pub(crate) fn deprecation_fix(name: &str) -> Option<DeprecationFix> {
    match name {
        "python_debug_flags" => Some(DeprecationFix::MergeInto("debug_flags")),
        "index_additional_files_in_directories" | "index_all_files_in_directories" => {
            Some(DeprecationFix::ReplaceWithIndex)
        }
        _ => None,
    }
}

/// Apparent names of the rule sets hirschgarten knows (`BazelRuleSetProvider`), for `enabled_rules` completion.
pub(crate) const KNOWN_RULE_SETS: &[&str] = &[
    "rules_java",
    "rules_kotlin",
    "io_bazel_rules_kotlin",
    "rules_scala",
    "io_bazel_rules_scala",
    "rules_python",
    "rules_go",
    "io_bazel_rules_go",
    "protobuf",
    "rules_proto",
    "rules_cc",
    "rules_foreign_cc",
];
