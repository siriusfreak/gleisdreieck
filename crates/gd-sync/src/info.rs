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
    /// A source file (not generated).
    pub is_source: bool,
    /// `""` for main-repo sources, `external/<repo>` / `../<repo>`, `bazel-out/<cfg>/bin[/external/<repo>]`.
    pub root_path: String,
    /// In an external repository.
    pub is_external: bool,
}

/// `TargetKey`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TargetKey {
    /// The label as the aspect prints it (`//pkg:name`, `@@canonical//pkg:name`).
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
    /// The dependency.
    pub target: TargetKey,
    /// See [`dependency_type`]; 0 (compile time) is absent in the JSON.
    pub dependency_type: i32,
}

/// `Dependency.DependencyType` values.
pub mod dependency_type {
    /// Compile-time dependency (the default; absent in the JSON).
    pub const COMPILE_TIME: i32 = 0;
    /// Runtime dependency.
    pub const RUNTIME: i32 = 1;
    /// Toolchain dependency.
    pub const TOOLCHAIN: i32 = 2;
    /// Exported compile-time dependency.
    pub const EXPORTED_COMPILE_TIME: i32 = 3;
    /// Tool dependency.
    pub const TOOL: i32 = 4;
}

/// `JvmOutputs`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JvmOutputs {
    /// Class jars.
    pub binary_jars: Vec<ArtifactLocation>,
    /// Interface jars (ijar/hjar).
    pub interface_jars: Vec<ArtifactLocation>,
    /// Source jars.
    pub source_jars: Vec<ArtifactLocation>,
}

/// `JavaCommonInfo` (field `java_common`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JavaCommon {
    /// `javacopts` of the target and its toolchain.
    pub javac_opts: Vec<String>,
    /// Output jars.
    pub jars: Vec<JvmOutputs>,
    /// Annotation-processing output jars.
    pub generated_jars: Vec<JvmOutputs>,
    /// `.jdeps` files.
    pub jdeps: Vec<ArtifactLocation>,
    /// A JVM rule (not only a `JavaInfo` provider).
    pub jvm_target: bool,
}

/// `JavaProviderInfo` (field `java_provider`; kept as raw JSON in [`TargetIdeInfo`], typed here for consumers).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JavaProvider {
    /// Full compile-time jars.
    pub full_compile_jars: Vec<ArtifactLocation>,
    /// API-generating annotation processors are configured.
    pub has_api_generating_plugins: bool,
}

/// `JavaToolchainInfo` (field `java_toolchain_info`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JavaToolchain {
    /// Default `-source` level.
    pub source_version: String,
    /// Default `-target` level.
    pub target_version: String,
    /// Execroot path of the JDK (may start with `/proc/self/cwd`).
    pub java_home_path: String,
    /// Execroot path of the boot-classpath JDK.
    pub boot_classpath_java_home_path: String,
    /// Collected in an exec configuration.
    pub is_exec_config: bool,
}

/// `JvmTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct JvmTargetInfo {
    /// `jvm_flags` attribute.
    pub jvm_flags: Vec<String>,
    /// `main_class` attribute.
    pub main_class: String,
    /// `args` attribute.
    pub args: Vec<String>,
    /// `resource_strip_prefix` attribute.
    pub resource_strip_prefix: String,
    /// `test_class` attribute (or the inferred one).
    pub test_class: String,
    /// `resources` attribute.
    pub resources: Vec<ArtifactLocation>,
}

/// `KotlincPluginOption`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct KotlincPluginOption {
    /// Compiler plugin id.
    pub plugin_id: String,
    /// Option value.
    pub option_value: String,
}

/// `KotlincPluginInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct KotlincPluginInfo {
    /// Plugin jars.
    pub plugin_jars: Vec<ArtifactLocation>,
    /// Plugin options.
    pub kotlinc_plugin_options: Vec<KotlincPluginOption>,
}

/// `KotlinTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct KotlinTargetInfo {
    /// `-language-version`.
    pub language_version: String,
    /// `-api-version`.
    pub api_version: String,
    /// `associates` (friend modules).
    pub associated_targets: Vec<TargetKey>,
    /// kotlinc options.
    pub kotlinc_opts: Vec<String>,
    /// Deprecated: class jars of `stdlib_jars`.
    pub stdlibs: Vec<ArtifactLocation>,
    /// Kotlin standard library jars.
    pub stdlib_jars: Vec<JvmOutputs>,
    /// Compiler plugins.
    pub kotlinc_plugin_infos: Vec<KotlincPluginInfo>,
    /// Kotlin module name.
    pub module_name: String,
    /// Exported compiler plugin targets.
    pub exported_compiler_plugin_targets: Vec<TargetKey>,
}

/// `ScalaTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ScalaTargetInfo {
    /// scalac options.
    pub scalac_opts: Vec<String>,
    /// Scala compiler classpath.
    pub compiler_classpath: Vec<ArtifactLocation>,
    /// Scalatest classpath target labels.
    pub scalatest_classpath_targets: Vec<String>,
}

/// `PyIdeInfo` (legacy). `python_version`: 0 UNKNOWN, 1 PY2, 2 PY3; `srcs_version`: 0..5 (`PythonSrcsVersion`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PyIdeInfo {
    /// Launcher label.
    pub launcher: String,
    /// Python major version enum.
    pub python_version: i32,
    /// `srcs_version` enum.
    pub srcs_version: i32,
    /// `args` attribute.
    pub args: Vec<String>,
    /// `imports` attribute.
    pub imports: Vec<String>,
    /// A code generator target.
    pub is_code_generator: bool,
}

/// `PythonTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PythonTargetInfo {
    /// In-build interpreter artifact.
    pub interpreter: Option<ArtifactLocation>,
    /// Interpreter path (system or execroot).
    pub interpreter_path: String,
    /// Python version (`PY3`).
    pub version: String,
    /// `imports` attribute, relative to the package.
    pub imports: Vec<String>,
    /// Generated Python sources.
    pub generated_sources: Vec<ArtifactLocation>,
    /// `main` attribute.
    pub main: Option<ArtifactLocation>,
    /// `main_module` attribute.
    pub main_module: String,
}

/// `GoTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GoTargetInfo {
    /// `importpath` attribute.
    pub import_path: String,
    /// The `go` binary.
    pub sdk_home_path: Option<ArtifactLocation>,
    /// Go sources (incl. generated).
    pub sources: Vec<ArtifactLocation>,
    /// `embed` attribute.
    pub embed: Vec<TargetKey>,
}

/// `TestInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TestInfo {
    /// Test size (`small`, `medium`, …).
    pub size: String,
}

/// `ExecutableInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExecutableInfo {
    /// The executable.
    pub executable_file: Option<ArtifactLocation>,
    /// Its runfiles manifest.
    pub runfiles_manifest: Option<ArtifactLocation>,
}

/// `ProtobufSourceMapping`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ProtobufSourceMapping {
    /// Proto import path.
    pub import_path: String,
    /// The `.proto` file.
    pub proto_file: Option<ArtifactLocation>,
}

/// `ProtobufTargetInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ProtobufTargetInfo {
    /// Import path → file mappings.
    pub source_mappings: Vec<ProtobufSourceMapping>,
}

/// `TargetIdeInfo`. Sections nobody consumes typed (C/C++, executable/test info, Java provider, protobuf, extra rule)
/// are kept as raw JSON; the typed mirrors above decode them on demand with `serde_json::from_value`.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TargetIdeInfo {
    /// Label, configuration and aspect ids.
    pub key: TargetKey,
    /// Rule class.
    pub kind: Option<String>,
    /// The BUILD file (always reported as `<pkg>/BUILD`).
    pub build_file_artifact_location: Option<ArtifactLocation>,
    /// Dependencies.
    pub deps: Vec<Dependency>,
    /// `srcs` attribute (files).
    pub srcs: Vec<ArtifactLocation>,
    /// `tags` attribute.
    pub tags: Vec<String>,
    /// `features` attribute.
    pub features: Vec<String>,
    /// `testonly` attribute.
    pub testonly: bool,
    /// Name of the workspace (main repository).
    pub workspace_name: Option<String>,
    /// Name of the macro instance that generated the target.
    pub generator_name: Option<String>,
    /// `env` attribute.
    pub env: BTreeMap<String, String>,
    /// `env_inherit` attribute.
    pub env_inherit: Vec<String>,
    /// `ExecutableInfo` (raw JSON).
    pub executable_info: Option<serde_json::Value>,
    /// `TestInfo` (raw JSON).
    pub test_info: Option<serde_json::Value>,
    /// `JavaCommonInfo`.
    pub java_common: Option<JavaCommon>,
    /// `JavaProviderInfo` (raw JSON).
    pub java_provider: Option<serde_json::Value>,
    /// `JavaToolchainInfo`.
    pub java_toolchain_info: Option<JavaToolchain>,
    /// `JvmTargetInfo`.
    pub jvm_target_info: Option<JvmTargetInfo>,
    /// `KotlinTargetInfo`.
    pub kotlin_target_info: Option<KotlinTargetInfo>,
    /// `ScalaTargetInfo`.
    pub scala_target_info: Option<ScalaTargetInfo>,
    /// `PyIdeInfo` (legacy).
    pub py_ide_info: Option<PyIdeInfo>,
    /// `PythonTargetInfo`.
    pub python_target_info: Option<PythonTargetInfo>,
    /// `GoTargetInfo`.
    pub go_target_info: Option<GoTargetInfo>,
    /// `CIdeInfo` (raw JSON).
    pub c_ide_info: Option<serde_json::Value>,
    /// `CToolchainIdeInfo` (raw JSON).
    pub c_toolchain_ide_info: Option<serde_json::Value>,
    /// `ProtobufTargetInfo` (raw JSON).
    pub protobuf_target_info: Option<serde_json::Value>,
    /// `ExtraRule` (raw JSON).
    pub extra_rule: Option<serde_json::Value>,
}

mod textproto;

/// Decodes one `*.intellij-info.txt` written by the patched aspect (D9: `json.encode(struct(**info))`).
///
/// Unset fields are absent (enum value 0 such as `dependency_type` COMPILE_TIME included) and unknown fields are
/// ignored. `null` values, which `json.encode` never writes, are tolerated (treated as absent). An info without
/// `key.label` is an error: nothing could be keyed on it.
pub fn parse_json(text: &str) -> Result<TargetIdeInfo, String> {
    let text = text.trim_start_matches('\u{feff}');
    let info: TargetIdeInfo = match serde_json::from_str(text) {
        Ok(info) => info,
        Err(first) => {
            let mut v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
            if !v.is_object() {
                return Err("invalid info: not a JSON object".to_string());
            }
            strip_nulls(&mut v);
            serde_json::from_value(v).map_err(|_| format!("invalid info: {first}"))?
        }
    };
    validated(info)
}

/// Fallback for unpatched aspects / tests: protobuf text format (`proto.encode_text`, IA `readTargetFromFile` reads it
/// with unknown fields allowed). Repeated fields are known by name (the IA `ide_info.proto`/`common.proto` schema),
/// `env` is a map, enum fields accept numbers and value names.
pub fn parse_textproto(text: &str) -> Result<TargetIdeInfo, String> {
    let v = textproto::to_json(text.trim_start_matches('\u{feff}'))?;
    let info: TargetIdeInfo = serde_json::from_value(v).map_err(|e| format!("invalid info: {e}"))?;
    validated(info)
}

fn validated(info: TargetIdeInfo) -> Result<TargetIdeInfo, String> {
    if info.key.label.trim().is_empty() {
        return Err("invalid info: no key.label".to_string());
    }
    Ok(info)
}

/// Removes `null` object members and list elements (serde_json limits nesting to 128 levels, so the recursion is
/// bounded).
fn strip_nulls(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            m.retain(|_, x| !x.is_null());
            m.values_mut().for_each(strip_nulls);
        }
        serde_json::Value::Array(a) => {
            a.retain(|x| !x.is_null());
            a.iter_mut().for_each(strip_nulls);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
