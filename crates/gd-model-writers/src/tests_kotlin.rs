//! `workspace.json` (kotlin-lsp) and the 0.1.2 `.classpath` rules: goldens from the recorded aspect output of
//! fixtures/ws-multilang (Bazel 8.2.0, `/ws` + `/ob` paths) and hand-written models.

use super::*;
use gd_core::golden::assert_golden;
use gd_sync::graph::{Roots, TargetGraph};
use gd_sync::model::{JvmLibrary, JvmModule, KotlinOpts, LibOrigin};
use std::path::{Path, PathBuf};

const KOTLIN_STDLIB: &str = gd_sync::model::KOTLIN_STDLIB_LIBRARY_NAME;

fn sr(path: &str, test: bool, excluding: &[&str]) -> SourceRoot {
    SourceRoot {
        path: path.into(),
        test,
        excluding: excluding.iter().map(|s| s.to_string()).collect(),
        generated: false,
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn resolver() -> gd_sync::paths::PathResolver {
    gd_sync::paths::PathResolver {
        workspace_root: "/ws".into(),
        exec_root: "/ob/execroot/_main".into(),
        output_base: "/ob".into(),
        local_repos: Default::default(),
    }
}

/// The model of the recorded ws-multilang sync (the in-scope targets: every main-repository target outside
/// `broken/`), package declarations read from the fixture. `None` without the recording.
fn recorded_multilang() -> Option<ProjectModel> {
    let dir = repo().join("fixtures/recorded/bazel-8.2.0/ws-multilang/infos");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let r = resolver();
    let summaries: Vec<_> = files
        .iter()
        .map(|f| {
            let info = gd_sync::info::parse_json(&std::fs::read_to_string(f).unwrap()).unwrap();
            gd_sync::reduce::reduce(&info, &r)
        })
        .collect();
    let roots: Vec<String> = summaries
        .iter()
        .filter(|s| s.label.starts_with("//") && !s.label.starts_with("//broken"))
        .map(|s| s.label.clone())
        .collect();
    let graph = TargetGraph::new(summaries, Roots::Bep(roots));
    let imported = graph.imported(-1);
    let view = Default::default();
    let inputs = gd_sync::model::ModelInputs { graph: &graph, imported: &imported, resolver: &r, view: &view };
    let ws = repo().join("fixtures/ws-multilang");
    let packages = gd_sync::model::package_reads_needed(&inputs)
        .into_iter()
        .filter_map(|f| {
            let text = std::fs::read_to_string(ws.join(&f)).ok()?;
            let pkg = gd_sync::model::parse_package(&text, false).unwrap_or_default();
            Some((f, pkg))
        })
        .collect();
    Some(gd_sync::model::build(&inputs, &packages))
}

#[test]
fn recorded_ws_multilang_goldens() {
    let Some(m) = recorded_multilang() else {
        eprintln!("note: recording absent, golden skipped");
        return;
    };
    let j = m.java.as_ref().unwrap();
    let ws = kotlin_lsp::workspace_json(j);
    assert_golden("tests/data/kotlin-lsp/ws-multilang.workspace.json", &ws);
    assert!(kotlin_lsp::looks_generated(&ws));
    let cp = eclipse_classpath(j, &EclipseOpts { jre_container: None, output_dir: DEFAULT_OUTPUT_DIR.into() });
    assert_golden("tests/data/eclipse/ws-multilang.classpath.xml", &cp);
    // .classpath: Kotlin library jars stay (jdtls' only route into Kotlin), the Kotlin test's jar does not; Maven
    // jars are the downloaded ones (exist without a build).
    assert!(cp.contains("/kotlin/library.abi.jar") && !cp.contains("/kotlin/test.abi.jar"), "{cp}");
    assert!(!cp.contains("header_guava") && cp.contains("/ob/external/rules_jvm_external++maven+maven/v1/"), "{cp}");
    // workspace.json: no module output jars, the stdlib with sources.
    assert!(!ws.contains("library.abi.jar") && ws.contains("kotlin-stdlib-sources.jar"), "{ws}");
}

fn module(name: &str, roots: &[&str], deps: &[&str], libs: &[&str]) -> JvmModule {
    JvmModule {
        name: name.into(),
        roots: roots.iter().map(|s| s.to_string()).collect(),
        module_deps: deps.iter().map(|s| s.to_string()).collect(),
        libraries: libs.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn olib(name: &str, jar: &str, src: Option<&str>, origin: LibOrigin) -> JvmLibrary {
    JvmLibrary { name: name.into(), class_jar: jar.into(), source_jar: src.map(str::to_string), origin }
}

/// The spike's per-target shape (jvm-spike.md §4), reduced.
fn spike_model() -> JvmModel {
    let mut test = module(
        "plugins.server-base.test",
        &["plugins/server-base/src/test/kotlin"],
        &["plugins.server-base"],
        &["@maven//:junit_junit"],
    );
    test.test = true;
    test.friends = vec!["plugins.server-base".into(), "gone".into()];
    test.kotlin = Some(KotlinOpts {
        jvm_target: Some("21".into()),
        language_version: Some("2.1".into()),
        api_version: Some("2.1".into()),
        ..Default::default()
    });
    let mut base = module(
        "plugins.server-base",
        &["plugins/server-base/src/main/kotlin"],
        &[],
        &[KOTLIN_STDLIB, "@maven//:guava"],
    );
    base.kotlin = Some(KotlinOpts {
        opt_in: vec!["kotlin.RequiresOptIn".into()],
        plugin_classpaths: vec!["/ob/p/serialization.jar".into()],
        plugin_options: vec!["plugin:org.jetbrains.kotlinx.serialization:x=y".into()],
        additional: vec!["-Xcontext-receivers".into()],
        ..Default::default()
    });
    JvmModel {
        source_roots: vec![
            sr("plugins/server-base/src/main/kotlin", false, &[]),
            sr("plugins/server-base/src/test/kotlin", true, &[]),
        ],
        libraries: vec![
            olib("//plugins/server-base:server-base", "/ob/x/server-base.abi.jar", None, LibOrigin::Module),
            olib(
                "@maven//:guava",
                "/ob/external/m/guava-1.jar",
                Some("/ob/external/m/guava-1-sources.jar"),
                LibOrigin::External,
            ),
            olib("@maven//:junit_junit", "/ob/external/m/junit.jar", None, LibOrigin::External),
            olib(KOTLIN_STDLIB, "/ob/k/kotlin-stdlib.jar", Some("/ob/k/kotlin-stdlib-sources.jar"), LibOrigin::Stdlib),
            olib(KOTLIN_STDLIB, "/ob/k/annotations-13.0.jar", None, LibOrigin::Stdlib),
        ],
        java_level: Some("17".into()),
        jdk_home: Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64".into()),
        kotlin_present: true,
        modules: vec![base, test],
    }
}

#[test]
fn workspace_json_shape() {
    let text = kotlin_lsp::workspace_json(&spike_model());
    assert_golden("tests/data/kotlin-lsp/spike.workspace.json", &text);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    // Only the keys kotlin-lsp 271 accepts (strict decoding).
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["kotlinSettings", "libraries", "modules", "sdks"]);
    let module_keys: Vec<&str> = v["modules"][0].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(module_keys, vec!["contentRoots", "dependencies", "name"]);
    // Module output jars are not libraries; a library has its class and source jars.
    let libs: Vec<&str> = v["libraries"].as_array().unwrap().iter().map(|l| l["name"].as_str().unwrap()).collect();
    assert_eq!(libs, vec!["@maven//:guava", "@maven//:junit_junit", KOTLIN_STDLIB]);
    let stdlib = &v["libraries"][2]["roots"];
    assert_eq!(stdlib.as_array().unwrap().len(), 3);
    assert_eq!(stdlib[2]["type"], "SOURCES");
    // The test module: java-test root, friend (unknown names dropped), module dependency.
    let test = v["modules"].as_array().unwrap().iter().find(|m| m["name"] == "plugins.server-base.test").unwrap();
    assert_eq!(test["contentRoots"][0]["sourceRoots"][0]["type"], "java-test");
    assert_eq!(test["contentRoots"][0]["path"], "<WORKSPACE>/plugins/server-base/src/test/kotlin");
    assert_eq!(test["dependencies"][1], serde_json::json!({"type": "sdk", "name": "bazel-jdk", "kind": "JavaSDK"}));
    assert_eq!(
        test["dependencies"][2],
        serde_json::json!({"type": "module", "name": "plugins.server-base", "scope": "compile"})
    );
    let ks = v["kotlinSettings"].as_array().unwrap();
    let t = ks.iter().find(|k| k["module"] == "plugins.server-base.test").unwrap();
    assert_eq!(t["isTestModule"], true);
    assert_eq!(t["additionalVisibleModuleNames"], serde_json::json!(["plugins.server-base"]));
    assert_eq!(t["compilerArguments"], r#"J{"apiVersion":"2.1","jvmTarget":"21","languageVersion":"2.1"}"#);
    assert_eq!(t.as_object().unwrap().len(), 25, "every required KotlinSettingsData key, nothing else");
    let b = ks.iter().find(|k| k["module"] == "plugins.server-base").unwrap();
    assert_eq!(b["additionalArguments"], "-Xcontext-receivers");
    assert!(b["compilerArguments"].as_str().unwrap().contains(r#""pluginClasspaths":["/ob/p/serialization.jar"]"#));
    assert_eq!(v["sdks"][0]["version"], "21");
    assert_eq!(kotlin_lsp::workspace_json(&spike_model()), text, "byte-stable");
}

#[test]
fn workspace_json_without_jdk_inherits_the_sdk() {
    let m = JvmModel { jdk_home: None, ..spike_model() };
    let v: serde_json::Value = serde_json::from_str(&kotlin_lsp::workspace_json(&m)).unwrap();
    assert!(v.get("sdks").is_none());
    assert_eq!(v["modules"][0]["dependencies"][1], serde_json::json!({"type": "inheritedSdk"}));
}

#[test]
fn workspace_json_is_rebased_below_the_workspace_root() {
    let pm = ProjectModel { java: Some(spike_model()), ..Default::default() };
    let r = rebase_model(&pm, "plugins/server-base/src/test");
    let j = r.java.unwrap();
    assert_eq!(j.modules.len(), 1, "the main module lies outside the project");
    assert_eq!(j.modules[0].roots, vec!["kotlin"]);
    assert!(j.modules[0].module_deps.is_empty() && j.modules[0].friends.is_empty());
    let text = kotlin_lsp::workspace_json(&j);
    assert!(text.contains("\"<WORKSPACE>/kotlin\""), "{text}");
}

#[test]
fn generated_files_are_recognised() {
    assert!(kotlin_lsp::looks_generated(&kotlin_lsp::workspace_json(&spike_model())));
    // Nx, an empty object, a hand-written model without our names, not JSON
    assert!(!kotlin_lsp::looks_generated(r#"{"version": 2, "projects": {}}"#));
    assert!(!kotlin_lsp::looks_generated("{}"));
    assert!(!kotlin_lsp::looks_generated(r#"{"modules": [{"name": "app"}], "libraries": []}"#));
    assert!(!kotlin_lsp::looks_generated("not json"));
}

#[test]
fn jdk_versions_from_homes() {
    let version = |home: &str| {
        let m = JvmModel { jdk_home: Some(home.into()), java_level: None, ..spike_model() };
        let v: serde_json::Value = serde_json::from_str(&kotlin_lsp::workspace_json(&m)).unwrap();
        v["sdks"][0]["version"].clone()
    };
    assert_eq!(version("/ob/external/rules_java++toolchains+remotejdk17_linux"), "17");
    assert_eq!(version("/Library/Java/jdk-25.0.1.jdk"), "25");
    assert_eq!(version("/opt/java/current"), serde_json::Value::Null);
}

#[test]
fn classpath_keeps_model_order_of_conflicting_versions() {
    // gd-sync orders the versions of one artifact (most used first); the writer keeps that order: jdtls takes a
    // type from the first entry that has it.
    let m = JvmModel {
        libraries: vec![
            olib("@@r+maven_teamcity//:g", "/ob/external/tc/g-33.jar", None, LibOrigin::External),
            olib(
                "@@r+maven//:g",
                "/ob/external/m/g-32.jar",
                Some("/ob/external/m/g-32-sources.jar"),
                LibOrigin::External,
            ),
        ],
        ..Default::default()
    };
    let cp = eclipse_classpath(&m, &EclipseOpts { jre_container: None, output_dir: DEFAULT_OUTPUT_DIR.into() });
    let a = cp.find("g-33.jar").unwrap();
    let b = cp.find("g-32.jar").unwrap();
    assert!(a < b, "{cp}");
    assert!(cp.contains(r#"sourcepath="/ob/external/m/g-32-sources.jar""#));
}

#[test]
fn gitignore_detection_of_language_server_files() {
    let ign = |text: &str, path: &str| gitignore_ignoring(text, path);
    // Typical Java-monorepo lines.
    assert_eq!(ign(".project\n.classpath\n.settings/\n", ".project").as_deref(), Some(".project"));
    assert_eq!(ign(".settings/\n", JDT_CORE_PREFS).as_deref(), Some(".settings/"));
    assert_eq!(ign("/.settings\n", JDT_CORE_PREFS).as_deref(), Some("/.settings"));
    assert_eq!(ign("**/.classpath\n", ".classpath").as_deref(), Some("**/.classpath"));
    assert_eq!(ign(".*\n!.gitignore\n", ".classpath").as_deref(), Some(".*"));
    assert_eq!(ign("*.prefs\n", JDT_CORE_PREFS).as_deref(), Some("*.prefs"));
    assert_eq!(ign("/.[cp]*\n", ".project").as_deref(), Some("/.[cp]*"));
    // Not ignored.
    assert_eq!(ign("# .project\n/bazel-*\n", ".project"), None);
    assert_eq!(ign(".project/\n", ".project"), None, "directory-only pattern");
    assert_eq!(ign("sub/.project\n", ".project"), None, "anchored elsewhere");
    assert_eq!(ign(".classpath\n!/.classpath\n", ".classpath"), None, "re-included");
    assert_eq!(ign("*.json\n", "pyrightconfig.json").as_deref(), Some("*.json"));
    // A file in an ignored directory stays ignored even with its own negation.
    assert!(ign(".settings/\n!/.settings/org.eclipse.jdt.core.prefs\n", JDT_CORE_PREFS).is_some());
}

#[test]
fn gitignore_negations_make_the_files_visible() {
    let text = "# ide\n.project\n.classpath\n.settings/\n*.json\n";
    let patched = gitignore_unignore_patch(text, &WATCHED_MODEL_FILES).unwrap();
    assert!(patched.starts_with(text), "{patched}");
    assert!(patched.ends_with(&format!(
        "\n{GITIGNORE_UNIGNORE_HEADER}\n!/.project\n!/.classpath\n!/.settings/\n!/.settings/org.eclipse.jdt.core.prefs\n!/pyrightconfig.json\n"
    )), "{patched}");
    for f in WATCHED_MODEL_FILES {
        assert_eq!(gitignore_ignoring(&patched, f), None, "{f}");
    }
    // Other `.json` files stay ignored.
    assert!(gitignore_ignoring(&patched, "other.json").is_some());
    assert_eq!(gitignore_unignore_patch(&patched, &WATCHED_MODEL_FILES), None);
    assert_eq!(gitignore_unignore_patch("/bazel-*\n", &WATCHED_MODEL_FILES), None);
}

#[test]
fn kotlin_lsp_root_follows_the_outermost_build_marker() {
    use crate::kotlin_lsp::kotlin_lsp_root;
    let files = ["plugins/a/pom.xml", "plugins/a/sub/build.gradle.kts"];
    let exists = |p: &str| files.contains(&p);
    assert_eq!(kotlin_lsp_root("plugins/a/sub/src/A.kt", &exists), ("plugins/a".to_string(), Some("pom.xml")));
    assert_eq!(kotlin_lsp_root("shared/src/B.kt", &exists), (String::new(), None));
    let root_too = |p: &str| p == "pom.xml" || files.contains(&p);
    assert_eq!(kotlin_lsp_root("plugins/a/src/A.kt", &root_too), (String::new(), Some("pom.xml")));
    // OpenIDEA 0.1.61+ (l0ng-ai/openidea#10052): the root workspace.json wins over the nested build files.
    let with_model = |p: &str| p == "workspace.json" || files.contains(&p);
    assert_eq!(kotlin_lsp_root("plugins/a/sub/src/A.kt", &with_model), (String::new(), Some("workspace.json")));
}
