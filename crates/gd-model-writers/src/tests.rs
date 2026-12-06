use super::*;
use gd_core::golden::assert_golden;
use gd_sync::model::{GoModel, JvmLibrary};
use quick_xml::events::Event;
use quick_xml::reader::Reader;

const BIN: &str = "/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin";
const MVN: &str = "/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/external/rules_jvm_external++maven+maven/v1";
const MVN_SRC: &str = "/ob/external/rules_jvm_external++maven+maven/v1";

fn sr(path: &str, test: bool, excluding: &[&str]) -> SourceRoot {
    SourceRoot { path: path.into(), test, excluding: excluding.iter().map(|s| s.to_string()).collect() }
}

fn lib(name: &str, class: &str, src: Option<&str>) -> JvmLibrary {
    JvmLibrary { name: name.into(), class_jar: class.into(), source_jar: src.map(str::to_string) }
}

/// The JVM model `gd_sync::model::build` gives for the hand-written ws-multilang set (gd-sync `model/tests.rs`).
fn multilang_jvm() -> JvmModel {
    JvmModel {
        source_roots: vec![
            sr("app", false, &["src/main/java/"]),
            sr("app/src/main/java", false, &[]),
            sr("java", false, &[]),
            sr("javatests", true, &[]),
            sr("kotlin", false, &[]),
        ],
        libraries: vec![
            lib(
                "//kotlin:library",
                &format!("{BIN}/kotlin/library.abi.jar"),
                Some(&format!("{BIN}/kotlin/library-sources.jar")),
            ),
            lib(
                "@@rules_jvm_external++maven+maven//:com_google_guava_guava",
                &format!("{MVN}/guava/header_guava-32.0.1-jre.jar"),
                Some(&format!("{MVN_SRC}/guava/guava-32.0.1-jre-sources.jar")),
            ),
            lib(
                "@@rules_jvm_external++maven+maven//:org_hamcrest_hamcrest_core",
                &format!("{MVN}/hamcrest/header_hamcrest-core-1.3.jar"),
                None,
            ),
        ],
        java_level: Some("11".into()),
        jdk_home: Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64".into()),
        kotlin_present: true,
    }
}

fn multilang_py() -> PyModel {
    PyModel {
        extra_paths: vec![
            "python/libs".into(),
            "bazel-bin".into(),
            "bazel-bin/python/generated".into(),
            "/ob/external/rules_python++pip+pip_312_packaging/site-packages".into(),
        ],
        interpreter: Some("/ob/external/rules_python++python+python_3_12/bin/python3".into()),
        exclude: gd_sync::model::PYRIGHT_DEFAULT_EXCLUDE.iter().map(|s| s.to_string()).collect(),
    }
}

fn eclipse_opts() -> EclipseOpts {
    EclipseOpts { jre_container: jre_container_name("11"), output_dir: DEFAULT_OUTPUT_DIR.into() }
}

/// Every element (start or empty) with its unescaped attributes; panics on malformed XML (quick-xml checks end
/// names).
fn xml_elements(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut r = Reader::from_str(text);
    let mut out = Vec::new();
    loop {
        match r.read_event().unwrap_or_else(|e| panic!("malformed XML: {e}\n{text}")) {
            Event::Start(e) | Event::Empty(e) => {
                let name = String::from_utf8(e.name().as_ref().to_vec()).unwrap();
                let attrs = e
                    .attributes()
                    .map(|a| {
                        let a = a.unwrap();
                        (
                            String::from_utf8(a.key.as_ref().to_vec()).unwrap(),
                            a.normalized_value(quick_xml::XmlVersion::Explicit1_0).unwrap().into_owned(),
                        )
                    })
                    .collect();
                out.push((name, attrs));
            }
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

fn attr<'a>(e: &'a (String, Vec<(String, String)>), k: &str) -> Option<&'a str> {
    e.1.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

// ---------------------------------------------------------------------------------------------------------------------
// Eclipse
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn eclipse_project_golden_and_well_formed() {
    let text = eclipse_project("ws-multilang");
    assert_golden("tests/data/eclipse/project.xml", &text);
    let els = xml_elements(&text);
    assert_eq!(els.first().map(|e| e.0.as_str()), Some("projectDescription"));
    assert!(text.contains("<nature>org.eclipse.jdt.core.javanature</nature>"));
    assert!(text.contains(GENERATED_MARK));
    // escaping
    let odd = eclipse_project("a&b <c> \"d\" 'e'\u{1}");
    xml_elements(&odd);
    assert!(odd.contains("<name>a&amp;b &lt;c&gt; &quot;d&quot; &apos;e&apos;\u{fffd}</name>"));
}

#[test]
fn eclipse_classpath_golden_and_well_formed() {
    let m = multilang_jvm();
    let text = eclipse_classpath(&m, &eclipse_opts());
    assert_golden("tests/data/eclipse/classpath.xml", &text);
    assert_eq!(eclipse_classpath(&m, &eclipse_opts()), text, "byte-stable");
    let els = xml_elements(&text);
    let entries: Vec<_> = els.iter().filter(|e| e.0 == "classpathentry").collect();
    let srcs: Vec<(&str, Option<&str>)> = entries
        .iter()
        .filter(|e| attr(e, "kind") == Some("src"))
        .map(|e| (attr(e, "path").unwrap(), attr(e, "excluding")))
        .collect();
    assert_eq!(
        srcs,
        vec![
            ("app", Some("src/main/java/")),
            ("app/src/main/java", None),
            ("java", None),
            ("javatests", None),
            ("kotlin", None)
        ]
    );
    let test_entry = entries.iter().find(|e| attr(e, "path") == Some("javatests")).unwrap();
    assert_eq!(attr(test_entry, "output"), None, "no output nested in the default output (invalid for JDT)");
    assert!(entries.iter().all(|e| attr(e, "output").is_none()));
    let test_attrs: Vec<_> = els.iter().filter(|e| e.0 == "attribute").collect();
    assert_eq!(test_attrs.len(), 1);
    assert_eq!((attr(test_attrs[0], "name"), attr(test_attrs[0], "value")), (Some("test"), Some("true")));
    let libs: Vec<(&str, Option<&str>)> = entries
        .iter()
        .filter(|e| attr(e, "kind") == Some("lib"))
        .map(|e| (attr(e, "path").unwrap(), attr(e, "sourcepath")))
        .collect();
    assert_eq!(libs.len(), 3);
    assert_eq!(libs[1].1, Some(&*format!("{MVN_SRC}/guava/guava-32.0.1-jre-sources.jar")));
    assert_eq!(libs[2].1, None);
    let con = entries.iter().find(|e| attr(e, "kind") == Some("con")).unwrap();
    assert_eq!(
        attr(con, "path"),
        Some(
            "org.eclipse.jdt.launching.JRE_CONTAINER/org.eclipse.jdt.internal.debug.ui.launcher.StandardVMType/JavaSE-11"
        )
    );
    let out = entries.iter().find(|e| attr(e, "kind") == Some("output")).unwrap();
    assert_eq!(attr(out, "path"), Some("bazel-ide-out"));
    // the order of entries: src, lib, con, output
    let kinds: Vec<&str> = entries.iter().map(|e| attr(e, "kind").unwrap()).collect();
    assert_eq!(kinds, vec!["src", "src", "src", "src", "src", "lib", "lib", "lib", "con", "output"]);
}

#[test]
fn classpath_root_source_folder_excludes_the_output_dir() {
    let m = JvmModel {
        source_roots: vec![sr("java", false, &[]), sr("", false, &["java/"])],
        libraries: vec![lib("a", "/a.jar", None), lib("a2", "/a.jar", Some("/x")), lib("e", "", None)],
        ..Default::default()
    };
    let text = eclipse_classpath(&m, &EclipseOpts { jre_container: None, output_dir: "/out/".into() });
    xml_elements(&text);
    assert!(text.contains("<classpathentry kind=\"src\" path=\"\" excluding=\"java/|out/\"/>"), "{text}");
    assert!(text.contains("<classpathentry kind=\"con\" path=\"org.eclipse.jdt.launching.JRE_CONTAINER\"/>"));
    assert!(text.contains("<classpathentry kind=\"output\" path=\"out\"/>"));
    assert_eq!(text.matches("kind=\"lib\"").count(), 1, "duplicate and empty jars are skipped");
    // the default output dir when none is given; a root containing it excludes it
    let m = JvmModel { source_roots: vec![sr("", true, &[])], ..Default::default() };
    let text = eclipse_classpath(&m, &EclipseOpts::default());
    assert!(text.contains("path=\"\" excluding=\"bazel-ide-out/\">"), "{text}");
    xml_elements(&text);
}

#[test]
fn classpath_escapes_paths() {
    let m = JvmModel {
        source_roots: vec![sr("a&b", false, &["c<d/"])],
        libraries: vec![lib("x", "/p/\"q\".jar", Some("/p/'s'.jar"))],
        ..Default::default()
    };
    let text = eclipse_classpath(&m, &EclipseOpts::default());
    let els = xml_elements(&text);
    let src = els.iter().find(|e| attr(e, "kind") == Some("src")).unwrap();
    assert_eq!(attr(src, "path"), Some("a&b"));
    assert_eq!(attr(src, "excluding"), Some("c<d/"));
    let l = els.iter().find(|e| attr(e, "kind") == Some("lib")).unwrap();
    assert_eq!(attr(l, "path"), Some("/p/\"q\".jar"));
    assert_eq!(attr(l, "sourcepath"), Some("/p/'s'.jar"));
}

#[test]
fn jre_containers() {
    assert_eq!(jre_container_name("8").as_deref(), Some("JavaSE-1.8"));
    assert_eq!(jre_container_name("1.8").as_deref(), Some("JavaSE-1.8"));
    assert_eq!(jre_container_name("11").as_deref(), Some("JavaSE-11"));
    assert_eq!(jre_container_name("21").as_deref(), Some("JavaSE-21"));
    assert_eq!(jre_container_name("1.5").as_deref(), Some("J2SE-1.5"));
    assert_eq!(jre_container_name("x"), None);
}

// ---------------------------------------------------------------------------------------------------------------------
// Ownership, pyright
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn ownership_by_hash() {
    let text = "abc";
    let h = gd_core::fnv1a64(text.as_bytes());
    assert_eq!(ownership(None, Some(h)), Ownership::Absent);
    assert_eq!(ownership(None, None), Ownership::Absent);
    assert_eq!(ownership(Some(text), Some(h)), Ownership::Ours);
    assert_eq!(ownership(Some("abd"), Some(h)), Ownership::User);
    assert_eq!(ownership(Some(text), None), Ownership::User);
}

#[test]
fn pyright_full_file() {
    let m = multilang_py();
    let text = pyright_config(&m, None, Ownership::Absent).unwrap().unwrap();
    assert_golden("tests/data/pyright/pyrightconfig.json", &text);
    assert_eq!(pyright_config(&m, Some(&text), Ownership::Ours).unwrap().as_deref(), Some(text.as_str()));
    assert_eq!(pyright_config(&m, Some("{}"), Ownership::User).unwrap(), None);
    let v: serde_json::Value = serde_json::from_str(&text).expect("strict JSON (the host reads it with serde_json)");
    assert_eq!(v["include"], serde_json::json!(["."]));
    assert_eq!(v["extraPaths"][3], "/ob/external/rules_python++pip+pip_312_packaging/site-packages");
    // an empty exclude list falls back to the defaults
    let text = pyright_config(&PyModel::default(), None, Ownership::Absent).unwrap().unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["exclude"].as_array().unwrap().len(), gd_sync::model::PYRIGHT_DEFAULT_EXCLUDE.len());
    assert_eq!(v["extraPaths"], serde_json::json!([]));
}

#[test]
fn pyright_merge_keeps_user_keys() {
    let user = r#"// my config
{
  "typeCheckingMode": "strict",
  "venvPath": ".",
  "venv": ".venv",
  /* paths */
  "extraPaths": ["src", "bazel-bin",],
  "executionEnvironments": [{"root": "tools", "pythonVersion": "3.11", "extraPaths": []}],
  "reportMissingImports": false,
  "pythonPlatform": null,
  "x": 1.5e3,
}
"#;
    let merged = merge_pyright(user, &multilang_py()).unwrap();
    assert_golden("tests/data/pyright/merged.json", &merged);
    let v: serde_json::Value = serde_json::from_str(&merged).unwrap();
    assert_eq!(v["typeCheckingMode"], "strict");
    assert_eq!(v["venv"], ".venv");
    assert_eq!(v["reportMissingImports"], false);
    assert_eq!(v["executionEnvironments"][0]["pythonVersion"], "3.11");
    assert_eq!(
        v["extraPaths"],
        serde_json::json!([
            "src",
            "bazel-bin",
            "python/libs",
            "bazel-bin/python/generated",
            "/ob/external/rules_python++pip+pip_312_packaging/site-packages"
        ])
    );
    // user key order is kept, new keys go last
    let keys: Vec<&str> =
        merged.lines().filter_map(|l| l.strip_prefix("  \"")).filter_map(|l| l.split('"').next()).collect();
    assert_eq!(
        keys,
        vec![
            "typeCheckingMode",
            "venvPath",
            "venv",
            "extraPaths",
            "executionEnvironments",
            "reportMissingImports",
            "pythonPlatform",
            "x",
            "include",
            "exclude"
        ]
    );
    // merging again changes nothing
    assert_eq!(merge_pyright(&merged, &multilang_py()).unwrap(), merged);
}

#[test]
fn pyright_merge_errors() {
    let m = multilang_py();
    assert!(merge_pyright("[1]", &m).unwrap_err().contains("not a JSON object"));
    assert!(merge_pyright("{", &m).unwrap_err().contains("not valid JSON"));
    assert!(merge_pyright(r#"{"extraPaths": "src"}"#, &m).unwrap_err().contains("`extraPaths` is not an array"));
    assert!(merge_pyright(r#"{"exclude": [1]}"#, &m).unwrap_err().contains("array of strings"));
    assert!(merge_pyright("{} x", &m).is_err());
    assert!(merge_pyright(r#"{"a": "\u00e9\n", "b": [true, false, null, -1, 0.5]}"#, &m).is_ok());
}

#[test]
fn json_reader_is_robust() {
    let deep = "[".repeat(10_000);
    assert!(json::parse_jsonc(&deep).unwrap_err().contains("too deep"));
    for bad in ["", "{\"a\" 1}", "{\"a\":}", "[1 2]", "\"\\x\"", "/* x", "/x", "tru", "-", "{\"a\":1,,}", "\"a\nb\""] {
        assert!(json::parse_jsonc(bad).is_err(), "{bad:?}");
    }
    let seed = r#"{ "a": [1, 2, {"b": "c\u0041"}], // c
      "d": /* e */ true, "f": null, }"#;
    for text in gd_core::testutil::mutate(seed, 11, 2_000) {
        if let Ok(v) = json::parse_jsonc(&text) {
            // whatever parses prints as strict JSON
            serde_json::from_str::<serde_json::Value>(&v.pretty()).unwrap();
        }
        let _ = merge_pyright(&text, &multilang_py());
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// settings.toml
// ---------------------------------------------------------------------------------------------------------------------

fn recommended() -> RecommendedSettings {
    RecommendedSettings {
        excluded: vec![
            "bazel-bin".into(),
            "bazel-out".into(),
            "bazel-testlogs".into(),
            "bazel-ws".into(),
            ".bazelbsp".into(),
        ],
        java_jdk: Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64".into()),
        python_interpreter: Some("/ob/external/rules_python++python+python_3_12/bin/python3".into()),
        go_packages_driver: None,
        gopls_directory_filters: vec![
            "-bazel-bin".into(),
            "-bazel-out".into(),
            "-bazel-testlogs".into(),
            "-bazel-ws".into(),
        ],
        plugin_formatter: Some(("starlark".into(), "gleisdreieck.bazel".into())),
    }
}

/// The patched text, which must parse, carry every recommended key with the right type, and be a fixed point.
fn patch_ok(existing: Option<&str>) -> String {
    let r = recommended();
    let out = settings_toml_patch(existing, &r).unwrap();
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    let excluded = doc["projectStructure"]["excluded"].as_array().unwrap();
    for e in &r.excluded {
        assert!(
            excluded.iter().any(|v| v.as_str().map(|s| s.trim_end_matches('/')) == Some(e.as_str())),
            "{e} missing in\n{out}"
        );
    }
    assert_eq!(doc["languages"]["java"]["jdk"].as_str(), r.java_jdk.as_deref());
    assert_eq!(doc["languages"]["python"]["interpreter"].as_str(), r.python_interpreter.as_deref());
    assert_eq!(doc["languages"]["pluginFormatters"]["starlark"].as_str(), Some("gleisdreieck.bazel"));
    assert_eq!(doc["languageServers"]["gopls"]["settings"]["directoryFilters"].as_array().map(|a| a.len()), Some(4));
    assert_eq!(settings_toml_patch(Some(&out), &r).unwrap(), out, "patching twice changes nothing");
    out
}

#[test]
fn settings_absent() {
    let out = patch_ok(None);
    assert_golden("tests/data/settings/absent.toml", &out);
    assert_eq!(patch_ok(Some("")), out, "empty = absent");
}

#[test]
fn settings_empty() {
    assert_golden("tests/data/settings/empty.toml", &patch_ok(Some("\n\n")));
}

#[test]
fn settings_with_comments() {
    let existing = "\
# Project settings (team defaults)
keymap = \"vim\" # do not change

[editor]
# bigger
fontSize = 14

[files]
# keep generated stuff out of search
exclude = [\"**/.git\", \"**/node_modules\", \"**/target\", \"/dist\"]
";
    let out = patch_ok(Some(existing));
    assert_golden("tests/data/settings/with_comments.toml", &out);
    assert!(out.starts_with(existing.trim_end_matches('\n')), "the user's part is unchanged:\n{out}");
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    assert_eq!(doc["files"]["exclude"].as_array().unwrap().len(), 4, "files.exclude is never touched");
}

#[test]
fn settings_with_existing_excluded() {
    let existing = "\
[projectStructure]
# mine
excluded = [
    \"out\",
    \"bazel-bin/\",  # already there
]
sourceRoots = [\"java\"]
";
    let out = patch_ok(Some(existing));
    assert_golden("tests/data/settings/with_excluded.toml", &out);
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    let ex: Vec<&str> =
        doc["projectStructure"]["excluded"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(ex, vec!["out", "bazel-bin/", "bazel-out", "bazel-testlogs", "bazel-ws", ".bazelbsp"]);
}

#[test]
fn settings_conflicting_types_are_refused() {
    let r = recommended();
    for (existing, key) in [
        ("[projectStructure]\nexcluded = \"bazel-bin\"\n", "projectStructure.excluded"),
        ("[projectStructure]\nexcluded = [\"a\", 1]\n", "projectStructure.excluded"),
        ("projectStructure = 3\n", "projectStructure"),
        ("[languages]\njava = \"21\"\n", "languages.java"),
        ("[languages.java]\njdk = 21\n", "languages.java.jdk"),
        ("[languages.python]\ninterpreter = [\"/py\"]\n", "languages.python.interpreter"),
        ("[languages.pluginFormatters]\nstarlark = true\n", "languages.pluginFormatters.starlark"),
        ("[languageServers.gopls]\nsettings = \"x\"\n", "languageServers.gopls.settings"),
        ("[[languages]]\nx = 1\n", "languages"),
    ] {
        let err = settings_toml_patch(Some(existing), &r).unwrap_err();
        assert!(err.contains(&format!("`{key}`")) && err.contains("not changed"), "{existing:?}: {err}");
    }
}

#[test]
fn settings_invalid_toml_is_refused() {
    let err = settings_toml_patch(Some("[projectStructure\nexcluded = ["), &recommended()).unwrap_err();
    assert!(err.contains("not valid TOML"), "{err}");
    assert!(settings_toml_patch(Some("a = 1\na = 2\n"), &recommended()).is_err(), "duplicate keys");
}

#[test]
fn settings_with_languages_java() {
    let existing = "\
[languages.java]
jdk = \"/Library/Java/JavaVirtualMachines/temurin-17.jdk/Contents/Home\" # picked by hand
languageLevel = \"17\"

[languages.java.maven]
offline = true
";
    let out = patch_ok(Some(existing));
    assert_golden("tests/data/settings/with_languages_java.toml", &out);
    assert!(out.contains("jdk = \"/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64\" # picked by hand"));
    assert!(out.contains("languageLevel = \"17\""));
    assert!(out.contains("[languages.java.maven]\noffline = true"));
}

#[test]
fn settings_inline_tables_are_patched_in_place() {
    let out = patch_ok(Some("languages = { java = { languageLevel = \"21\" } }\n"));
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    assert_eq!(doc["languages"]["java"]["languageLevel"].as_str(), Some("21"));
}

#[test]
fn settings_partial_recommendations() {
    let r =
        RecommendedSettings { go_packages_driver: Some("/ws/tools/gopackagesdriver.sh".into()), ..Default::default() };
    let out = settings_toml_patch(None, &r).unwrap();
    assert_eq!(out, "[languages.go.modules.env]\nGOPACKAGESDRIVER = \"/ws/tools/gopackagesdriver.sh\"\n");
    assert_eq!(settings_toml_patch(Some("a = 1\n"), &RecommendedSettings::default()).unwrap(), "a = 1\n");
}

#[test]
fn settings_mutations_never_panic_and_never_write_invalid_toml() {
    let seed = "# c\n[projectStructure]\nexcluded = [\"a\", 'b']\n[languages.java]\njdk = \"\"\"x\"\"\"\n";
    for text in gd_core::testutil::mutate(seed, 5, 1_500) {
        if let Ok(out) = settings_toml_patch(Some(&text), &recommended()) {
            out.parse::<toml_edit::DocumentMut>().unwrap();
        }
    }
}

#[test]
fn recommended_settings_from_model() {
    let m = ProjectModel {
        java: Some(multilang_jvm()),
        python: Some(multilang_py()),
        go: Some(GoModel::default()),
        excluded_dirs: vec!["legacy".into(), "app/old".into()],
        warnings: Vec::new(),
    };
    let r = recommended_settings(&m, "ws-multilang", "");
    assert_eq!(
        r.excluded,
        vec!["bazel-bin", "bazel-out", "bazel-testlogs", "bazel-ws-multilang", ".bazelbsp", "legacy", "app/old"]
    );
    assert_eq!(r.java_jdk.as_deref(), Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64"));
    assert_eq!(r.python_interpreter, multilang_py().interpreter);
    assert_eq!(
        r.gopls_directory_filters,
        vec!["-bazel-bin", "-bazel-out", "-bazel-testlogs", "-bazel-ws-multilang", "-legacy", "-app/old"]
    );
    assert_eq!(r.plugin_formatter, Some(("starlark".into(), "gleisdreieck.bazel".into())));
    assert_eq!(r.go_packages_driver, None);
    // project below the workspace root: no convenience symlinks there, excluded dirs rebased
    let r = recommended_settings(&ProjectModel { go: None, ..m }, "ws", "app/");
    assert_eq!(r.excluded, vec![".bazelbsp", "old"]);
    assert!(r.gopls_directory_filters.is_empty());
}

// ---------------------------------------------------------------------------------------------------------------------
// .gitignore, compile_commands, rebase
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn gitignore_cases() {
    let all = GITIGNORE_ENTRIES;
    assert_eq!(
        gitignore_patch(None, &all).unwrap(),
        "# gleisdreieck (Bazel)\n/.bazelbsp/\n/.project\n/.classpath\n/bazel-ide-out/\n/pyrightconfig.json\n"
    );
    assert_eq!(
        gitignore_patch(Some("/bazel-*\n.bazelbsp\n.project/\n# /.classpath\n!/pyrightconfig.json"), &all).unwrap(),
        "/bazel-*\n.bazelbsp\n.project/\n# /.classpath\n!/pyrightconfig.json\n\n# gleisdreieck (Bazel)\n/.classpath\n/bazel-ide-out/\n/pyrightconfig.json\n"
    );
    let full = gitignore_patch(None, &all).unwrap();
    assert_eq!(gitignore_patch(Some(&full), &all), None);
    // a later run adds the new entry inside the existing block
    let partial = "node_modules/\n\n# gleisdreieck (Bazel)\n/.bazelbsp/\n/.project\n\n# other\n*.log\n";
    assert_eq!(
        gitignore_patch(Some(partial), &["/.bazelbsp/", "/.project", "/.classpath"]).unwrap(),
        "node_modules/\n\n# gleisdreieck (Bazel)\n/.bazelbsp/\n/.project\n/.classpath\n\n# other\n*.log\n"
    );
    assert_eq!(gitignore_patch(Some(""), &[]), None);
    assert_eq!(gitignore_patch(Some("x"), &["/a", "a/", " "]).unwrap(), "x\n\n# gleisdreieck (Bazel)\n/a\n");
}

#[test]
fn compile_commands_database() {
    let text = compile_commands(
        &[
            CppCompile {
                file: "cpp/lib.cpp".into(),
                args: vec!["clang".into(), "-Iexternal/x".into(), "-c".into(), "cpp/lib.cpp".into()],
            },
            CppCompile { file: "cpp/\"q\".cpp".into(), args: Vec::new() },
        ],
        "/ob/execroot/_main",
    );
    assert_golden("tests/data/compile_commands.json", &text);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v[0]["directory"], "/ob/execroot/_main");
    assert_eq!(v[1]["file"], "cpp/\"q\".cpp");
    assert_eq!(compile_commands(&[], "/x"), "[]\n");
}

#[test]
fn rebase_for_a_project_below_the_workspace_root() {
    assert_eq!(project_rel("sub/a", "sub/"), "a");
    assert_eq!(project_rel("sub", "sub/"), "");
    assert_eq!(project_rel("other/a", "sub/x/"), "../../other/a");
    assert_eq!(project_rel("/abs", "sub/"), "/abs");
    assert_eq!(project_rel("a", ""), "a");
    let m = ProjectModel {
        java: Some(JvmModel {
            source_roots: vec![
                sr("app", false, &["src/main/java/"]),
                sr("app/src/main/java", true, &[]),
                sr("java", false, &[]),
            ],
            ..Default::default()
        }),
        python: Some(PyModel {
            extra_paths: vec!["app/py".into(), "python/libs".into(), "bazel-bin".into(), "/abs/site-packages".into()],
            interpreter: None,
            exclude: vec![
                "**/node_modules".into(),
                "bazel-*".into(),
                ".bazelbsp".into(),
                "app/legacy".into(),
                "other".into(),
            ],
        }),
        go: Some(GoModel { packages: vec![("x".into(), vec!["app/x.go".into(), "go/y.go".into()])], goroot: None }),
        excluded_dirs: vec!["app/legacy".into(), "other".into()],
        warnings: vec!["w".into()],
    };
    let r = rebase_model(&m, "app/");
    let roots: Vec<(&str, bool)> =
        r.java.as_ref().unwrap().source_roots.iter().map(|s| (s.path.as_str(), s.test)).collect();
    assert_eq!(roots, vec![("", false), ("src/main/java", true)]);
    let py = r.python.as_ref().unwrap();
    assert_eq!(py.extra_paths, vec!["py", "../python/libs", "../bazel-bin", "/abs/site-packages"]);
    assert_eq!(py.exclude, vec!["**/node_modules", "bazel-*", ".bazelbsp", "legacy"]);
    assert_eq!(r.go.as_ref().unwrap().packages[0].1, vec!["x.go", "../go/y.go"]);
    assert_eq!(r.excluded_dirs, vec!["legacy"]);
    assert_eq!(rebase_model(&m, ""), m);
    // the rebased classpath: the project root as a source folder excludes the nested root and the output dir
    let text = eclipse_classpath(r.java.as_ref().unwrap(), &EclipseOpts::default());
    assert!(text.contains("path=\"\" excluding=\"bazel-ide-out/|src/main/java/\""), "{text}");
}
