//! kotlin-lsp's project model: `<project root>/workspace.json` (docs/DESIGN.md A23; docs/research/kotlin-lsp-import.md,
//! docs/research/jvm-spike.md §4).
//!
//! kotlin-lsp (JetBrains, v271) has no Bazel importer, but its JSON importer reads `workspace.json` from the LSP
//! workspace folder, which OpenIDEA sets to the project root in a Bazel tree (no Gradle or Maven marker). The
//! decoder is strict (kotlinx.serialization defaults): one unknown key or a missing required key fails the whole
//! import. So this writer emits exactly the keys the spike verified against kotlin-server 271.3588.0:
//!
//! - `modules`: `name`, `dependencies` (`moduleSource`, `sdk` / `inheritedSdk`, `module` and `library` with `name`
//!   and `scope`), `contentRoots` (`path`, `sourceRoots` with `path` and `type`);
//! - `libraries`: `name`, `type` (`null`), `roots` (`path`, `type: "SOURCES"` for source jars);
//! - `sdks`: `name`, `type`, `version`, `homePath`, `additionalData`;
//! - `kotlinSettings`: every required key of `KotlinSettingsData` (version 5), only for modules with Kotlin targets;
//! - `javaSettings`: `module`, `inheritedCompilerOutput`, `excludeOutput`, `languageLevelId` (`JDK_21`) and
//!   `manifestAttributes`, one per module with a Java level (docs/DESIGN-v4-lsp.md §2.2 item 3);
//! - `sourceRoots[].generated` for materialised generated sources (`.bazelbsp/gensrc/…`, §2.1).
//!
//! kotlin-lsp does not follow module dependencies transitively, so each module lists its whole closure
//! ([`gd_sync::model::JvmModule`]). Paths inside the project use the server's `<WORKSPACE>/` macro; jars and the
//! JDK are absolute. The file carries machine-specific paths and is not meant to be committed (`.gitignore` entry
//! [`GITIGNORE_ENTRY`]); kotlin-lsp watches it itself, so ignoring it does not stop reloads.

use crate::json::{Json, Object};
use gd_sync::model::{JvmLibrary, JvmModel, KOTLIN_STDLIB_LIBRARY_NAME, KotlinOpts, LibOrigin};
use std::collections::{BTreeMap, HashSet};

/// The file, project-relative.
pub const WORKSPACE_JSON: &str = "workspace.json";
/// Its `.gitignore` entry (absolute output-base paths: per machine).
pub const GITIGNORE_ENTRY: &str = "/workspace.json";
/// Name of the JDK entry (the Bazel Java toolchain's `java_home`).
pub const SDK_NAME: &str = "bazel-jdk";
/// The server's macro for the directory that holds `workspace.json`.
pub const WORKSPACE_MACRO: &str = "<WORKSPACE>";
/// `KotlinSettingsData.version` of kotlin-lsp 271.
const KOTLIN_SETTINGS_VERSION: &str = "5";

/// `<WORKSPACE>/<rel>` for a project-relative directory (`<WORKSPACE>/` for the project root).
fn ws_path(rel: &str) -> String {
    let rel = rel.trim_matches('/');
    format!("{WORKSPACE_MACRO}/{rel}")
}

fn s(v: &str) -> Json {
    Json::String(v.to_string())
}

fn obj(pairs: Vec<(&str, Json)>) -> Json {
    let mut o = Object::default();
    for (k, v) in pairs {
        o.set(k, v);
    }
    Json::Object(o)
}

fn opt(v: Option<&str>) -> Json {
    v.map_or(Json::Null, s)
}

/// The JDK major version of a toolchain home (`…/remotejdk21_macos_aarch64` → `21`, `…/jdk-17.0.2` → `17`).
fn jdk_version(home: &str) -> Option<String> {
    let name = gd_core::paths::file_name(home.trim_end_matches('/'));
    let i = name.find("jdk")?;
    let digits: String =
        name.get(i + 3..)?.trim_start_matches(['-', '_']).chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

/// IntelliJ's `LanguageLevel` id of a Java level: `"8"`/`"1.8"` → `JDK_1_8`, `"21"` → `JDK_21`; `None` for
/// non-numeric levels.
pub fn language_level_id(level: &str) -> Option<String> {
    let l = level.trim();
    let l = l.strip_prefix("1.").unwrap_or(l);
    let n: u32 = l.parse().ok()?;
    Some(if n <= 8 { format!("JDK_1_{n}") } else { format!("JDK_{n}") })
}

/// kotlinc arguments as kotlin-lsp reads them: `"J"` + JSON of `K2JVMCompilerArguments` fields.
fn compiler_arguments(k: &KotlinOpts) -> String {
    let mut m = serde_json::Map::new();
    if let Some(v) = &k.jvm_target {
        m.insert("jvmTarget".into(), v.clone().into());
    }
    if let Some(v) = &k.language_version {
        m.insert("languageVersion".into(), v.clone().into());
    }
    if let Some(v) = &k.api_version {
        m.insert("apiVersion".into(), v.clone().into());
    }
    if !k.opt_in.is_empty() {
        m.insert("optIn".into(), k.opt_in.clone().into());
    }
    if !k.plugin_classpaths.is_empty() {
        m.insert("pluginClasspaths".into(), k.plugin_classpaths.clone().into());
    }
    if !k.plugin_options.is_empty() {
        m.insert("pluginOptions".into(), k.plugin_options.clone().into());
    }
    // serde_json's map is sorted: byte-stable.
    format!("J{}", serde_json::Value::Object(m))
}

fn kotlin_settings(module: &str, test: bool, friends: &[String], k: &KotlinOpts) -> Json {
    let empty = || Json::Array(Vec::new());
    let additional = if k.additional.is_empty() { Json::Null } else { s(&k.additional.join(" ")) };
    obj(vec![
        ("name", s("Kotlin")),
        ("module", s(module)),
        ("isTestModule", Json::Bool(test)),
        ("additionalVisibleModuleNames", Json::strings(friends)),
        ("sourceRoots", empty()),
        ("configFileItems", empty()),
        ("useProjectSettings", Json::Bool(false)),
        ("implementedModuleNames", empty()),
        ("dependsOnModuleNames", empty()),
        ("productionOutputPath", Json::Null),
        ("testOutputPath", Json::Null),
        ("sourceSetNames", empty()),
        ("externalProjectId", s("")),
        ("isHmppEnabled", Json::Bool(false)),
        ("pureKotlinSourceFolders", empty()),
        ("kind", s("default")),
        ("compilerArguments", s(&compiler_arguments(k))),
        ("additionalArguments", additional),
        ("scriptTemplates", Json::Null),
        ("scriptTemplatesClasspath", Json::Null),
        ("outputDirectoryForJsLibraryFiles", Json::Null),
        ("targetPlatform", Json::Null),
        ("externalSystemRunTasks", empty()),
        ("version", Json::Number(KOTLIN_SETTINGS_VERSION.into())),
        ("flushNeeded", Json::Bool(false)),
    ])
}

/// The libraries of the model by name (module output jars excluded: those modules are source modules here), each
/// with its class jars and source jars in model order.
fn library_roots(libs: &[JvmLibrary]) -> BTreeMap<&str, (Vec<&str>, Vec<&str>)> {
    let mut out: BTreeMap<&str, (Vec<&str>, Vec<&str>)> = BTreeMap::new();
    for l in libs.iter().filter(|l| l.origin != LibOrigin::Module && !l.class_jar.is_empty()) {
        let e = out.entry(l.name.as_str()).or_default();
        if !e.0.contains(&l.class_jar.as_str()) {
            e.0.push(l.class_jar.as_str());
        }
        if let Some(src) = l.source_jar.as_deref().filter(|s| !s.is_empty())
            && !e.1.contains(&src)
        {
            e.1.push(src);
        }
    }
    out
}

/// `workspace.json` for kotlin-lsp from a JVM model with **project-relative** paths (rebase it first with
/// [`crate::rebase_model`]). Byte-stable. Without [`JvmModel::modules`] (no Kotlin), the file has no modules.
pub fn workspace_json(m: &JvmModel) -> String {
    let libraries = library_roots(&m.libraries);
    let module_names: HashSet<&str> = m.modules.iter().map(|x| x.name.as_str()).collect();
    let sdk_dep = match &m.jdk_home {
        Some(_) => obj(vec![("type", s("sdk")), ("name", s(SDK_NAME)), ("kind", s("JavaSDK"))]),
        None => obj(vec![("type", s("inheritedSdk"))]),
    };
    let test_root: HashSet<&str> = m.source_roots.iter().filter(|r| r.test).map(|r| r.path.as_str()).collect();
    let generated_root: HashSet<&str> =
        m.source_roots.iter().filter(|r| r.generated).map(|r| r.path.as_str()).collect();
    let mut modules = Vec::new();
    let mut kotlin = Vec::new();
    let mut java = Vec::new();
    for x in &m.modules {
        let mut deps = vec![obj(vec![("type", s("moduleSource"))]), sdk_dep.clone()];
        for d in x.module_deps.iter().filter(|d| module_names.contains(d.as_str()) && **d != x.name) {
            deps.push(obj(vec![("type", s("module")), ("name", s(d)), ("scope", s("compile"))]));
        }
        for l in x.libraries.iter().filter(|l| libraries.contains_key(l.as_str())) {
            deps.push(obj(vec![("type", s("library")), ("name", s(l)), ("scope", s("compile"))]));
        }
        let roots: Vec<Json> = x
            .roots
            .iter()
            .map(|r| {
                let kind = if test_root.contains(r.as_str()) { "java-test" } else { "java-source" };
                let mut root = vec![("path", s(&ws_path(r))), ("type", s(kind))];
                if generated_root.contains(r.as_str()) {
                    root.push(("generated", Json::Bool(true)));
                }
                obj(vec![("path", s(&ws_path(r))), ("sourceRoots", Json::Array(vec![obj(root)]))])
            })
            .collect();
        modules.push(obj(vec![
            ("name", s(&x.name)),
            ("dependencies", Json::Array(deps)),
            ("contentRoots", Json::Array(roots)),
        ]));
        if let Some(k) = &x.kotlin {
            let friends: Vec<String> =
                x.friends.iter().filter(|f| module_names.contains(f.as_str())).cloned().collect();
            kotlin.push(kotlin_settings(&x.name, x.test, &friends, k));
        }
        if let Some(id) = x.java_level.as_deref().and_then(language_level_id) {
            java.push(obj(vec![
                ("module", s(&x.name)),
                ("inheritedCompilerOutput", Json::Bool(false)),
                ("excludeOutput", Json::Bool(true)),
                ("languageLevelId", s(&id)),
                ("manifestAttributes", Json::Object(Object::default())),
            ]));
        }
    }
    let libs: Vec<Json> = libraries
        .iter()
        .map(|(name, (classes, sources))| {
            let mut roots: Vec<Json> = classes.iter().map(|c| obj(vec![("path", s(c))])).collect();
            roots.extend(sources.iter().map(|src| obj(vec![("path", s(src)), ("type", s("SOURCES"))])));
            obj(vec![("name", s(name)), ("type", Json::Null), ("roots", Json::Array(roots))])
        })
        .collect();
    let mut top = vec![("modules", Json::Array(modules)), ("libraries", Json::Array(libs))];
    if let Some(home) = &m.jdk_home {
        let version = jdk_version(home).or_else(|| m.java_level.clone());
        top.push((
            "sdks",
            Json::Array(vec![obj(vec![
                ("name", s(SDK_NAME)),
                ("type", s("JavaSDK")),
                ("version", opt(version.as_deref())),
                ("homePath", s(home)),
                ("additionalData", s("")),
            ])]),
        ));
    }
    if !kotlin.is_empty() {
        top.push(("kotlinSettings", Json::Array(kotlin)));
    }
    if !java.is_empty() {
        top.push(("javaSettings", Json::Array(java)));
    }
    obj(top).pretty()
}

/// Whether a `workspace.json` the plugin has no hash for was generated by it (the explicit "Regenerate" may then
/// replace it): JSON has no comments, so the check is the shape of our file — a kotlin-lsp model whose top-level
/// keys are ours and that names our JDK entry or rules_kotlin's standard library. An Nx `workspace.json`
/// (`version`, `projects`) or a hand-written model without those names is the user's.
pub fn looks_generated(text: &str) -> bool {
    let Ok(Json::Object(o)) = crate::json::parse_jsonc(text) else { return false };
    let ours = ["modules", "libraries", "sdks", "kotlinSettings", "javaSettings"];
    if o.get("modules").is_none() || o.keys().any(|k| !ours.contains(&k)) {
        return false;
    }
    text.contains(&format!("\"{SDK_NAME}\"")) || text.contains(&format!("\"{KOTLIN_STDLIB_LIBRARY_NAME}\""))
}

/// OpenIDEA's root markers of kotlin-lsp (`languages/kotlin.toml` of OpenIDEA 0.1.61, the minimum host of 0.2.0): the
/// server of a file is rooted at the **outermost** directory between the project root and the file that holds one
/// (`ide-lsp/src/launch.rs` `find_root`), else at the project root. `workspace.json` is a marker since 0.1.61
/// (l0ng-ai/openidea#10052, our N8), so the root `workspace.json` wins over a nested Gradle/Maven build file; before
/// it, such a file rooted kotlin-lsp at its directory, where it never saw the root `workspace.json`.
pub const KOTLIN_LSP_ROOT_MARKERS: [&str; 6] =
    ["workspace.json", "settings.gradle.kts", "settings.gradle", "build.gradle.kts", "build.gradle", "pom.xml"];

/// The directory kotlin-lsp is rooted at for the root-relative `file` (`""` = the project root) and the marker that
/// put it there; `exists(dir/marker)` tells whether a root-relative file exists.
pub fn kotlin_lsp_root(file: &str, exists: &dyn Fn(&str) -> bool) -> (String, Option<&'static str>) {
    let mut dirs: Vec<&str> = Vec::new();
    let mut d = file;
    while let Some(i) = d.rfind('/') {
        d = d.get(..i).unwrap_or_default();
        dirs.push(d);
    }
    dirs.push("");
    // Outermost first.
    for dir in dirs.iter().rev() {
        for m in KOTLIN_LSP_ROOT_MARKERS {
            let rel = if dir.is_empty() { m.to_string() } else { format!("{dir}/{m}") };
            if exists(&rel) {
                return (dir.to_string(), Some(m));
            }
        }
    }
    (String::new(), None)
}
