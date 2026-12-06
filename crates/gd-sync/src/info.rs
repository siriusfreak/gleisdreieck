#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Serde mirror of IA `sdk/proto/ide_info.proto` and `common.proto` @7a2dc9bd (WP8b).
//!
//! The patched aspect (D9) writes `json.encode(struct(**info))`: snake_case field names, enums as integers, unset
//! fields absent. Every struct is `#[serde(default)]` so any field may be missing; unknown fields are ignored.

use std::collections::BTreeMap;

/// `ArtifactLocation` (common.proto).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ArtifactLocation {
    /// Path relative to `root_path`.
    pub relative_path: String,
    pub is_source: bool,
    /// `""` for main-repo sources, `external/<repo>` / `../<repo>`, `bazel-out/<cfg>/bin[/external/<repo>]`.
    pub root_path: String,
    pub is_external: bool,
}

/// `TargetKey`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TargetKey {
    pub label: String,
    /// Short configuration hash (not available in all Bazel versions).
    pub configuration: Option<String>,
    /// Ids of non-intellij aspects executed for this target.
    pub aspect_ids: Vec<String>,
}

/// `Dependency`. `dependency_type`: 0 COMPILE_TIME, 1 RUNTIME, 2 TOOLCHAIN, 3 EXPORTED_COMPILE_TIME, 4 TOOL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Dependency {
    pub target: TargetKey,
    pub dependency_type: i32,
}

/// `Dependency.DependencyType` values.
pub mod dependency_type {
    pub const COMPILE_TIME: i32 = 0;
    pub const RUNTIME: i32 = 1;
    pub const TOOLCHAIN: i32 = 2;
    pub const EXPORTED_COMPILE_TIME: i32 = 3;
    pub const TOOL: i32 = 4;
}

/// `JvmOutputs`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JvmOutputs {
    pub binary_jars: Vec<ArtifactLocation>,
    pub interface_jars: Vec<ArtifactLocation>,
    pub source_jars: Vec<ArtifactLocation>,
}

/// `JavaCommonInfo` (field `java_common`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JavaCommon {
    pub javac_opts: Vec<String>,
    pub jars: Vec<JvmOutputs>,
    pub generated_jars: Vec<JvmOutputs>,
    pub jdeps: Vec<ArtifactLocation>,
    pub jvm_target: bool,
}

/// `JavaProviderInfo` (field `java_provider`; kept as raw JSON in [`TargetIdeInfo`], typed here for consumers).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JavaProvider {
    pub full_compile_jars: Vec<ArtifactLocation>,
    pub has_api_generating_plugins: bool,
}

/// `JavaToolchainInfo` (field `java_toolchain_info`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JavaToolchain {
    pub source_version: String,
    pub target_version: String,
    pub java_home_path: String,
    pub boot_classpath_java_home_path: String,
    pub is_exec_config: bool,
}

/// `JvmTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JvmTargetInfo {
    pub jvm_flags: Vec<String>,
    pub main_class: String,
    pub args: Vec<String>,
    pub resource_strip_prefix: String,
    pub test_class: String,
    pub resources: Vec<ArtifactLocation>,
}

/// `KotlincPluginOption`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct KotlincPluginOption {
    pub plugin_id: String,
    pub option_value: String,
}

/// `KotlincPluginInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct KotlincPluginInfo {
    pub plugin_jars: Vec<ArtifactLocation>,
    pub kotlinc_plugin_options: Vec<KotlincPluginOption>,
}

/// `KotlinTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct KotlinTargetInfo {
    pub language_version: String,
    pub api_version: String,
    pub associated_targets: Vec<TargetKey>,
    pub kotlinc_opts: Vec<String>,
    /// Deprecated: class jars of `stdlib_jars`.
    pub stdlibs: Vec<ArtifactLocation>,
    pub stdlib_jars: Vec<JvmOutputs>,
    pub kotlinc_plugin_infos: Vec<KotlincPluginInfo>,
    pub module_name: String,
    pub exported_compiler_plugin_targets: Vec<TargetKey>,
}

/// `ScalaTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ScalaTargetInfo {
    pub scalac_opts: Vec<String>,
    pub compiler_classpath: Vec<ArtifactLocation>,
    pub scalatest_classpath_targets: Vec<String>,
}

/// `PyIdeInfo` (legacy). `python_version`: 0 UNKNOWN, 1 PY2, 2 PY3; `srcs_version`: 0..5 (`PythonSrcsVersion`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PyIdeInfo {
    pub launcher: String,
    pub python_version: i32,
    pub srcs_version: i32,
    pub args: Vec<String>,
    pub imports: Vec<String>,
    pub is_code_generator: bool,
}

/// `PythonTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PythonTargetInfo {
    pub interpreter: Option<ArtifactLocation>,
    pub interpreter_path: String,
    pub version: String,
    pub imports: Vec<String>,
    pub generated_sources: Vec<ArtifactLocation>,
    pub main: Option<ArtifactLocation>,
    pub main_module: String,
}

/// `GoTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GoTargetInfo {
    pub import_path: String,
    /// The `go` binary.
    pub sdk_home_path: Option<ArtifactLocation>,
    pub sources: Vec<ArtifactLocation>,
    pub embed: Vec<TargetKey>,
}

/// `TestInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TestInfo {
    pub size: String,
}

/// `ExecutableInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExecutableInfo {
    pub executable_file: Option<ArtifactLocation>,
    pub runfiles_manifest: Option<ArtifactLocation>,
}

/// `ProtobufSourceMapping`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ProtobufSourceMapping {
    pub import_path: String,
    pub proto_file: Option<ArtifactLocation>,
}

/// `ProtobufTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ProtobufTargetInfo {
    pub source_mappings: Vec<ProtobufSourceMapping>,
}

/// `TargetIdeInfo`. Sections nobody consumes typed (C/C++, executable/test info, Java provider, protobuf, extra rule)
/// are kept as raw JSON; the typed mirrors above decode them on demand with `serde_json::from_value`.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TargetIdeInfo {
    pub key: TargetKey,
    pub kind: Option<String>,
    pub build_file_artifact_location: Option<ArtifactLocation>,
    pub deps: Vec<Dependency>,
    pub srcs: Vec<ArtifactLocation>,
    pub tags: Vec<String>,
    pub features: Vec<String>,
    pub testonly: bool,
    pub workspace_name: Option<String>,
    pub generator_name: Option<String>,
    pub env: BTreeMap<String, String>,
    pub env_inherit: Vec<String>,
    pub executable_info: Option<serde_json::Value>,
    pub test_info: Option<serde_json::Value>,
    pub java_common: Option<JavaCommon>,
    pub java_provider: Option<serde_json::Value>,
    pub java_toolchain_info: Option<JavaToolchain>,
    pub jvm_target_info: Option<JvmTargetInfo>,
    pub kotlin_target_info: Option<KotlinTargetInfo>,
    pub scala_target_info: Option<ScalaTargetInfo>,
    pub py_ide_info: Option<PyIdeInfo>,
    pub python_target_info: Option<PythonTargetInfo>,
    pub go_target_info: Option<GoTargetInfo>,
    pub c_ide_info: Option<serde_json::Value>,
    pub c_toolchain_ide_info: Option<serde_json::Value>,
    pub protobuf_target_info: Option<serde_json::Value>,
    pub extra_rule: Option<serde_json::Value>,
}

/// Decodes one `*.intellij-info.txt` written by the patched aspect (JSON).
pub fn parse_json(text: &str) -> Result<TargetIdeInfo, String> {
    todo!()
}

/// Fallback for unpatched aspects / tests (protobuf text format).
pub fn parse_textproto(text: &str) -> Result<TargetIdeInfo, String> {
    todo!()
}
