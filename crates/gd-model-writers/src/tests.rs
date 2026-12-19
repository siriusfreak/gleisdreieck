use super::*;
use gd_core::golden::assert_golden;
use gd_sync::model::{GoModel, JvmLibrary};
use quick_xml::events::Event;
use quick_xml::reader::Reader;

const BIN: &str = "/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin";
const MVN: &str = "/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/external/rules_jvm_external++maven+maven/v1";
const MVN_SRC: &str = "/ob/external/rules_jvm_external++maven+maven/v1";

fn sr(path: &str, test: bool, excluding: &[&str]) -> SourceRoot {
    SourceRoot {
        path: path.into(),
        test,
        excluding: excluding.iter().map(|s| s.to_string()).collect(),
        generated: false,
    }
}

fn lib(name: &str, class: &str, src: Option<&str>) -> JvmLibrary {
    JvmLibrary { name: name.into(), class_jar: class.into(), source_jar: src.map(str::to_string), ..Default::default() }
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
        modules: Vec::new(),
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

/// The recommended options: the workspace default JRE container (the level is in [`eclipse_jdt_core_prefs`]).
fn eclipse_opts() -> EclipseOpts {
    EclipseOpts { jre_container: None, output_dir: DEFAULT_OUTPUT_DIR.into() }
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
    assert_eq!(attr(con, "path"), Some("org.eclipse.jdt.launching.JRE_CONTAINER"));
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

/// Runtime (jdtls 1.63): the headless server has no `org.eclipse.ui.ide.multiFilter`, so that filter was a no-op and
/// jdtls walked `bazel-<ws>/external`. The filter must use the `org.eclipse.core.resources` regex matcher, match
/// every `bazel-*` name in full (`Matcher.matches()`) and leave the output folder alone.
#[test]
fn project_filter_uses_the_core_regex_matcher_and_spares_the_output_dir() {
    let text = eclipse_project("ws");
    let els = xml_elements(&text);
    assert!(!text.contains("org.eclipse.ui.ide"), "{text}");
    assert!(text.contains("<id>org.eclipse.core.resources.regexFilterMatcher</id>"), "{text}");
    assert!(text.contains(&format!("<arguments>{BAZEL_SYMLINK_FILTER}</arguments>")), "{text}");
    assert!(els.iter().any(|e| e.0 == "filter"));
    // `bazel-(?!<rest of DEFAULT_OUTPUT_DIR>$).*`, i.e. the lookahead names the output dir.
    let rest = DEFAULT_OUTPUT_DIR.strip_prefix("bazel-").expect("the output dir is a bazel-* name");
    assert_eq!(BAZEL_SYMLINK_FILTER, format!("bazel-(?!{rest}$).*"));
}

/// Runtime (jdtls 1.63): a model source root equal to (or below) the output dir — the Java builder's copy of a
/// `BUILD` file made `bazel-ide-out` a Bazel package — gave `<classpathentry kind="src" path="bazel-ide-out"/>`
/// next to the output entry, which JDT rejects ("cannot output to distinct source folder").
#[test]
fn classpath_skips_source_roots_inside_the_output_dir() {
    let m = JvmModel {
        source_roots: vec![
            sr("bazel-ide-out", false, &[]),
            sr("bazel-ide-out/x", true, &[]),
            sr("bazel-ide-outer", false, &[]),
            sr("java", false, &[]),
        ],
        ..Default::default()
    };
    let text = eclipse_classpath(&m, &eclipse_opts());
    let els = xml_elements(&text);
    let srcs: Vec<&str> =
        els.iter().filter(|e| attr(e, "kind") == Some("src")).map(|e| attr(e, "path").unwrap()).collect();
    assert_eq!(srcs, vec!["bazel-ide-outer", "java"], "{text}");
    // a custom output dir
    let o = EclipseOpts { jre_container: None, output_dir: "out/eclipse".into() };
    let m = JvmModel { source_roots: vec![sr("out", false, &[]), sr("out/eclipse/gen", false, &[])], ..m };
    let text = eclipse_classpath(&m, &o);
    assert!(text.contains("<classpathentry kind=\"src\" path=\"out\" excluding=\"eclipse/\"/>"), "{text}");
    assert!(!text.contains("out/eclipse/gen"), "{text}");
}

/// Runtime (jdtls 1.63): without a resource copy filter the Java builder copied `BUILD`, `.kt`, … of the source
/// roots into `bazel-ide-out/`, which became a Bazel package (`bazel build //...` failed, the next sync imported it).
/// The prefs also carry the language level, so the `.classpath` can name the default JRE container (the project JDK).
#[test]
fn jdt_core_prefs() {
    assert_eq!(JDT_CORE_PREFS, ".settings/org.eclipse.jdt.core.prefs");
    let text = eclipse_jdt_core_prefs(Some("11"));
    assert_golden("tests/data/eclipse/org.eclipse.jdt.core.prefs", &text);
    assert_eq!(eclipse_jdt_core_prefs(Some("11")), text, "byte-stable");
    assert!(text.contains(GENERATED_MARK));
    let props = |t: &str| -> Vec<(String, String)> {
        t.lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let (k, v) = l.split_once('=').expect("key=value");
                (k.to_string(), v.to_string())
            })
            .collect()
    };
    let p = props(&text);
    let get = |p: &[(String, String)], k: &str| p.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(get(&p, "org.eclipse.jdt.core.builder.resourceCopyExclusionFilter").as_deref(), Some("*"));
    for k in ["compliance", "source", "codegen.targetPlatform"] {
        assert_eq!(get(&p, &format!("org.eclipse.jdt.core.compiler.{k}")).as_deref(), Some("11"), "{k}");
    }
    for (level, want, release) in
        [("8", "1.8", "enabled"), ("1.8", "1.8", "enabled"), ("21", "21", "enabled"), ("1.7", "1.7", "disabled")]
    {
        let p = props(&eclipse_jdt_core_prefs(Some(level)));
        assert_eq!(get(&p, "org.eclipse.jdt.core.compiler.compliance").as_deref(), Some(want), "{level}");
        assert_eq!(get(&p, "org.eclipse.jdt.core.compiler.release").as_deref(), Some(release), "{level}");
    }
    // no (or an unusable) level: only the copy filter
    for level in [None, Some("x"), Some("")] {
        let p = props(&eclipse_jdt_core_prefs(level));
        assert_eq!(p.len(), 2, "{level:?}: {p:?}");
        assert_eq!(get(&p, "org.eclipse.jdt.core.builder.resourceCopyExclusionFilter").as_deref(), Some("*"));
    }
}

/// Runtime (jdtls 1.63): `JavaSE-11` let jdtls bind the container to any installed JDK 11+ instead of the project JDK
/// the IDE registers as the default runtime; the recommended `.classpath` names the plain container.
#[test]
fn classpath_with_the_default_jre_container() {
    let text = eclipse_classpath(&multilang_jvm(), &eclipse_opts());
    assert!(text.contains("<classpathentry kind=\"con\" path=\"org.eclipse.jdt.launching.JRE_CONTAINER\"/>"), "{text}");
    assert!(!text.contains("JavaSE-"), "{text}");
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
    // an explicit execution environment is still honoured
    let o = EclipseOpts { jre_container: jre_container_name("11"), output_dir: String::new() };
    let text = eclipse_classpath(&multilang_jvm(), &o);
    assert!(text.contains(
        "path=\"org.eclipse.jdt.launching.JRE_CONTAINER/org.eclipse.jdt.internal.debug.ui.launcher.StandardVMType/JavaSE-11\""
    ));
}

// ---------------------------------------------------------------------------------------------------------------------
// Ownership, pyright
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn ownership_by_hash() {
    let text = "abc";
    let h = gd_core::fnv1a64(text.as_bytes());
    assert_eq!(ownership("pyrightconfig.json", None, &[Some(h)]), Ownership::Absent);
    assert_eq!(ownership("pyrightconfig.json", None, &[None]), Ownership::Absent);
    assert_eq!(ownership("pyrightconfig.json", Some(text), &[Some(h)]), Ownership::Ours);
    // Any ledger that matches (the engine's own may be stale after a switch; the shared one is current).
    assert_eq!(ownership("pyrightconfig.json", Some(text), &[Some(1), Some(h)]), Ownership::Ours);
    assert_eq!(ownership("pyrightconfig.json", Some("abd"), &[Some(h), None]), Ownership::Edited);
    assert_eq!(ownership("pyrightconfig.json", Some(text), &[None, None]), Ownership::User);
    assert!(Ownership::Edited.may_write(true) && !Ownership::Edited.may_write(false));
    assert!(!Ownership::User.may_write(true));
    assert!(Ownership::Adopted.may_write(false));
}

/// The 0.2.1 rule for every marked format: no record + the full mark → adopted; a record that differs → edited (kept),
/// even when the mark is still there; no record and no (or a partial) mark → the user's.
#[test]
fn ownership_uses_the_full_mark_only_without_a_record() {
    let jvm = multilang_jvm();
    let files: Vec<(&str, String)> = vec![
        (".project", eclipse_project("p")),
        (".classpath", eclipse_classpath(&jvm, &eclipse_opts())),
        (".settings/org.eclipse.jdt.core.prefs", eclipse_jdt_core_prefs(Some("17"))),
        (
            "java-analyzer.toml",
            format!(
                "{}
",
                java_analyzer::HEADER
            ),
        ),
    ];
    for (rel, text) in files {
        assert_eq!(ownership(rel, Some(&text), &[None]), Ownership::Adopted, "{rel}");
        let edited = format!("{text}\n<!-- mine -->\n");
        let h = gd_core::fnv1a64(text.as_bytes());
        assert_eq!(ownership(rel, Some(&edited), &[Some(h)]), Ownership::Edited, "{rel}: a record wins over the mark");
        let unmarked = text.replace(GENERATED_MARK, "mine");
        assert_eq!(ownership(rel, Some(&unmarked), &[None]), Ownership::User, "{rel}");
        let partial = text.replace(GENERATED_MARK, "generated by gleisdreieck");
        assert_eq!(ownership(rel, Some(&partial), &[None]), Ownership::User, "{rel}: only the full mark counts");
    }
    assert_eq!(ownership("pyrightconfig.json", Some("{}"), &[None]), Ownership::User, "pyright has no mark");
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
        go_root: None,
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
        go_driver: None,
    };
    let r = recommended_settings(&m, "ws-multilang", "", "/ws-multilang");
    assert_eq!(
        r.excluded,
        vec!["bazel-bin", "bazel-out", "bazel-testlogs", "bazel-ws-multilang", ".bazelbsp", "legacy", "app/old"]
    );
    assert_eq!(r.java_jdk.as_deref(), Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64"));
    assert_eq!(r.python_interpreter, multilang_py().interpreter);
    assert_eq!(
        r.gopls_directory_filters,
        vec!["-bazel-bin", "-bazel-out", "-bazel-testlogs", "-bazel-ws-multilang", "-.bazelbsp", "-legacy", "-app/old"]
    );
    assert_eq!(r.plugin_formatter, Some(("starlark".into(), "gleisdreieck.bazel".into())));
    assert_eq!(r.go_packages_driver, None, "no rules_go driver detected by the sync");
    // rules_go detected (A22): the absolute script path, gopls filters even without aspect Go packages
    let driver = gd_sync::model::GoDriver { rules_go: "rules_go".into(), bazel: None, dirs: Vec::new() };
    let with_driver = ProjectModel { go: None, go_driver: Some(driver), ..m.clone() };
    let r = recommended_settings(&with_driver, "ws-multilang", "", "/ws-multilang/");
    assert_eq!(r.go_packages_driver.as_deref(), Some("/ws-multilang/.bazelbsp/gopackagesdriver.sh"));
    assert_eq!(r.gopls_directory_filters.first().map(String::as_str), Some("-bazel-bin"));
    assert!(r.gopls_directory_filters.contains(&"-.bazelbsp".to_string()));
    let go = r.go_only();
    assert_eq!((go.go_packages_driver, go.gopls_directory_filters.len()), (r.go_packages_driver.clone(), 7));
    assert!(go.excluded.is_empty() && go.java_jdk.is_none() && go.plugin_formatter.is_none());
    // project below the workspace root: no convenience symlinks there, excluded dirs rebased
    let r = recommended_settings(&ProjectModel { go: None, ..m }, "ws", "app/", "/ws/app");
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
        "# gleisdreieck (Bazel)\n/.bazelbsp/\n/.project\n/.classpath\n/bazel-ide-out/\n/pyrightconfig.json\n/workspace.json\n/java-analyzer.toml\n"
    );
    assert_eq!(
        gitignore_patch(Some("/bazel-*\n.bazelbsp\n.project/\n# /.classpath\n!/pyrightconfig.json"), &all).unwrap(),
        "/bazel-*\n.bazelbsp\n.project/\n# /.classpath\n!/pyrightconfig.json\n\n# gleisdreieck (Bazel)\n/.classpath\n/bazel-ide-out/\n/pyrightconfig.json\n/workspace.json\n/java-analyzer.toml\n"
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
        go_driver: None,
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

// ---------------------------------------------------------------------------------------------------------------------
// rules_go packages driver (A22)

fn driver(repo: &str, bazel: Option<&str>) -> gd_sync::model::GoDriver {
    gd_sync::model::GoDriver { rules_go: repo.into(), bazel: bazel.map(str::to_string), dirs: Vec::new() }
}

#[test]
fn go_driver_script_for_both_repo_names() {
    assert_eq!(go::DRIVER_REL, format!("{}/gopackagesdriver.sh", gd_sync::aspect::DIR_NAME));
    for repo in ["rules_go", "io_bazel_rules_go"] {
        let s = go::driver_script(&driver(repo, None));
        assert!(s.starts_with("#!/usr/bin/env bash\n"), "{s}");
        assert!(
            s.contains(&format!(
                "\n  \"$bazel\" run \"${{flags[@]}}\" --tool_tag=gleisdreieck:gopackagesdriver -- @{repo}//go/tools/gopackagesdriver \"${{args[@]}}\" > \"$out\" 2> \"$err\"\n"
            )),
            "{s}"
        );
        for var in [
            "GOPACKAGESDRIVER_BAZEL ",
            "GOPACKAGESDRIVER_BAZEL_FLAGS",
            "GOPACKAGESDRIVER_BAZEL_QUERY_FLAGS",
            "GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS",
        ] {
            assert!(s.contains(var), "{var} documented");
        }
        assert!(s.contains("\nunset GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE\n"), "a query scope breaks ./... and builtin");
        assert!(s.contains("bazel=\"$(command -v bazel || command -v bazelisk)\""), "{s}");
        assert!(s.contains("$bsp/flags"), "reads the sync's flags when it runs");
        assert!(!s.contains("\nexec "), "never execs: the answer is checked and the run logged");
        assert_eq!(go::driver_script(&driver(&format!("@{repo}"), None)), s, "a leading @ is dropped");
    }
}

/// The shim in packaging/ is the text the daemon installs, and is recognised as ours.
#[test]
fn go_shim_text_is_ours() {
    assert!(go::SHIM_TEXT.starts_with("#!/bin/sh\n"));
    assert!(go::is_our_shim(go::SHIM_TEXT));
    assert!(!go::is_our_shim("#!/bin/sh\nexec bazel run @rules_go//go/tools/gopackagesdriver\n"));
    assert!(go::SHIM_TEXT.contains("{\"NotHandled\":true}"));
}

#[test]
fn go_packages_list_from_synced_labels() {
    let labels = ["//a/b:lib", "@@//a/b:test", "@//c:c", "@@rules_go+//stdlib:fmt", "//:root", "@@gazelle++x//p:p"];
    assert_eq!(go::go_packages_text(labels, ""), "a/b\nc\n");
    assert_eq!(go::go_packages_text(labels, "a/"), "b\n");
    assert_eq!(go::go_packages_text([], ""), "");
}

#[test]
fn go_driver_state_parses() {
    let s = go::DriverState::parse("pid=7\nstart=100\nend=112\nexit=1\nargs=./... builtin\nerror=boom: x=y\n").unwrap();
    assert_eq!((s.pid, s.start, s.end, s.exit), (7, 100, Some(112), Some(1)));
    assert_eq!(s.error, "boom: x=y");
    assert!(s.failed());
    assert_eq!(s.duration(), Some(12));
    let r = go::DriverState::parse("pid=7\nstart=100\nargs=file=x.go\nrunning=1\n").unwrap();
    assert!(r.end.is_none() && !r.failed());
    assert!(go::DriverState::parse("").is_none());
}

/// docs/DESIGN-v4-lsp.md §2.4 and the "unexpected end of JSON input" report: the script passes `.bazelbsp/flags` to
/// `bazel run`, the driver's build and (starlark flags only) its query, derives GOTAGS, never sets a query scope,
/// translates gopls' `./...` into the synced packages, logs every run, records the state, and turns an empty answer
/// into exit 1 with the driver's error on stderr. Run with a fake `bazel` under /bin/bash (3.2 on macOS).
#[test]
fn go_driver_script_runs_logs_and_reports_errors() {
    if !std::path::Path::new("/bin/bash").exists() {
        return;
    }
    let d = std::env::temp_dir().join(format!("gd-go-driver-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".bazelbsp")).unwrap();
    std::fs::create_dir_all(d.join("bin")).unwrap();
    let d = d.canonicalize().unwrap();
    let mut drv = driver("rules_go", None);
    drv.dirs = vec!["go".into(), "svc".into()];
    let script = go::driver_script(&drv);
    let s = d.join(go::DRIVER_REL);
    std::fs::write(&s, &script).unwrap();
    std::fs::write(
        d.join("bin/bazel"),
        "#!/bin/sh\necho 'Loading: 0 packages' >&2\n\
         if [ -n \"$FAKE_FLAKY\" ] && [ ! -e \"$FAKE_FLAKY\" ]; then touch \"$FAKE_FLAKY\"; echo 'gopackagesdriver: bazel build failed: exit status 255' >&2; exit 0; fi\n\
         if [ -n \"$FAKE_EMPTY\" ]; then printf 'error: unable to lookup package: found no labels' >&2; exit 0; fi\n\
         printf '%s|' \"$@\"\necho\necho \"B=$GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS\"\necho \"Q=$GOPACKAGESDRIVER_BAZEL_QUERY_FLAGS\"\n\
         echo \"S=$GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE\"\necho \"T=$GOTAGS\"\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(d.join("bin/bazel"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        d.join(gd_sync::config::FLAGS_REL),
        gd_sync::config::flags_file(
            &[],
            &["--@rules_go//go/config:tags=fixture,x".into(), "--define=a=b".into(), "--copt=-DX Y".into()],
        ),
    )
    .unwrap();
    let run = |arg: &str, env: &[(&str, &str)]| {
        let mut c = std::process::Command::new("/bin/bash");
        c.arg(&s)
            .arg(arg)
            .current_dir(&d)
            .env("PWD", &d)
            .env("PATH", format!("{}:/usr/bin:/bin", d.join("bin").display()))
            .env("GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE", "//...");
        for (k, v) in env {
            c.env(k, v);
        }
        let o = c.output().unwrap();
        (o.status.code(), String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap())
    };
    let (code, out, _) = run("file=a.go", &[]);
    assert_eq!(code, Some(0));
    assert!(
        out.starts_with(
            "run|--@rules_go//go/config:tags=fixture,x|--define=a=b|--copt=-DX Y|--tool_tag=gleisdreieck:gopackagesdriver|--|\
             @rules_go//go/tools/gopackagesdriver|file=a.go|"
        ),
        "{out}"
    );
    assert!(out.contains("\nB=--@rules_go//go/config:tags=fixture,x --define=a=b\n"), "a flag with a space: {out}");
    assert!(out.contains("\nQ=--@rules_go//go/config:tags=fixture,x\n"), "query: starlark flags only: {out}");
    assert!(out.contains("\nS=\n"), "no query scope, even the user's: {out}");
    assert!(out.contains("\nT=fixture,x\n"), "{out}");
    let state = go::DriverState::parse(&std::fs::read_to_string(d.join(go::STATE_REL)).unwrap()).unwrap();
    assert_eq!((state.exit, state.args.as_str()), (Some(0), "file=a.go"));
    let log = std::fs::read_to_string(d.join(go::LOG_REL)).unwrap();
    assert!(log.contains("Loading: 0 packages") && log.contains("flag with a space"), "{log}");
    let (_, out, _) = run("file=a.go", &[("GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS", "--mine"), ("GOTAGS", "t")]);
    assert!(out.contains("\nB=--mine\n") && out.contains("\nT=t\n"), "the user's values win: {out}");
    // ./... in the root: the project view's directories without a package list, the synced packages with one.
    let root = d.display().to_string();
    let (_, out, _) = run("./...", &[]);
    assert!(out.contains(&format!("|{root}/go/...|{root}/svc/...|")), "{out}");
    std::fs::write(d.join(go::PACKAGES_REL), "go/a\nsvc/b\n").unwrap();
    let (_, out, _) = run("./...", &[]);
    assert!(out.contains(&format!("|{root}/go/a|{root}/svc/b|")), "{out}");
    // The driver's empty answer (rules_go exits 0): exit 1, the real error on stderr and in the state.
    let (code, out, err) = run("./...", &[("FAKE_EMPTY", "1")]);
    assert_eq!((code, out.as_str()), (Some(1), ""));
    assert!(err.contains("error: unable to lookup package: found no labels") && err.contains("gopackagesdriver.log"));
    let state = go::DriverState::parse(&std::fs::read_to_string(d.join(go::STATE_REL)).unwrap()).unwrap();
    assert!(state.failed() && state.error.contains("found no labels"), "{state:?}");
    // 0.2.1: Bazel interrupted (the user's "bazel build failed: exit status 255" while a sync ran): one retry, logged.
    let flaky = d.join("flaky");
    let (code, out, _) =
        run("file=a.go", &[("FAKE_FLAKY", flaky.to_str().unwrap()), ("GLEISDREIECK_DRIVER_RETRY_S", "0")]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.starts_with("run|"), "{out}");
    let log = std::fs::read_to_string(d.join(go::LOG_REL)).unwrap();
    assert!(
        log.contains("Bazel was interrupted (gopackagesdriver: bazel build failed: exit status 255); retrying once"),
        "{log}"
    );
    // No Bazel on PATH: a clear error.
    let mut c = std::process::Command::new("/bin/bash");
    let o = c.arg(&s).arg("file=a.go").current_dir(&d).env("PATH", "/usr/bin:/bin").output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("not on the PATH of the language server"));
    // No flags file: plain `bazel run`.
    std::fs::remove_file(d.join(gd_sync::config::FLAGS_REL)).unwrap();
    let (_, out, _) = run("file=a.go", &[]);
    assert!(out.starts_with("run|--tool_tag=gleisdreieck:gopackagesdriver|--|"), "{out}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn go_driver_script_respects_bazel_binary() {
    let s = go::driver_script(&driver("rules_go", Some("/opt/my bazel/bazel")));
    assert!(s.contains("\nbazel='/opt/my bazel/bazel'\n"), "{s}");
    assert!(s.contains("\nexport GOPACKAGESDRIVER_BAZEL=\"${GOPACKAGESDRIVER_BAZEL:-$bazel}\"\n"), "{s}");
    let s = go::driver_script(&driver("rules_go", Some("~/bin/bazel")));
    assert!(s.contains("\nbazel=\"$HOME\"/bin/bazel\n"), "{s}");
    let s = go::driver_script(&driver("rules_go", Some("/x/it's")));
    assert!(s.contains(r"bazel='/x/it'\''s'"), "{s}");
    assert_eq!(go::chmod_hint("/p/my ws"), "chmod 755 '/p/my ws/.bazelbsp/gopackagesdriver.sh'");
    assert_eq!(go::chmod_hint("/p/ws/"), "chmod 755 /p/ws/.bazelbsp/gopackagesdriver.sh");
    assert_eq!(go::chmod_args(), ["755", ".bazelbsp/gopackagesdriver.sh"]);
}

#[test]
fn go_settings_patch_merges_with_user_settings() {
    let r = RecommendedSettings {
        go_packages_driver: Some("/ws/.bazelbsp/gopackagesdriver.sh".into()),
        gopls_directory_filters: ["-bazel-bin", "-bazel-out", "-bazel-testlogs", "-bazel-ws", "-.bazelbsp"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        ..Default::default()
    };
    let existing = "\
# team settings
[languages.go]
buildTags = \"integration\"

[languages.go.modules.env]
GOFLAGS = \"-mod=mod\" # keep

[languageServers.gopls.settings]
staticcheck = true
directoryFilters = [\"-node_modules\", \"-bazel-bin\"]
";
    let out = settings_toml_patch(Some(existing), &r).unwrap();
    let doc: toml_edit::DocumentMut = out.parse().unwrap();
    assert_eq!(doc["languages"]["go"]["buildTags"].as_str(), Some("integration"));
    assert_eq!(doc["languages"]["go"]["modules"]["env"]["GOFLAGS"].as_str(), Some("-mod=mod"));
    assert!(out.contains("GOFLAGS = \"-mod=mod\" # keep"), "comments kept:\n{out}");
    assert_eq!(
        doc["languages"]["go"]["modules"]["env"]["GOPACKAGESDRIVER"].as_str(),
        Some("/ws/.bazelbsp/gopackagesdriver.sh")
    );
    assert_eq!(doc["languageServers"]["gopls"]["settings"]["staticcheck"].as_bool(), Some(true));
    let filters: Vec<&str> = doc["languageServers"]["gopls"]["settings"]["directoryFilters"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(filters, ["-node_modules", "-bazel-bin", "-bazel-out", "-bazel-testlogs", "-bazel-ws", "-.bazelbsp"]);
    assert_eq!(settings_toml_patch(Some(&out), &r).unwrap(), out, "a fixed point");
    assert_eq!(go::configured_driver(Some(&out)).as_deref(), Some("/ws/.bazelbsp/gopackagesdriver.sh"));
    assert!(go::settings_need_gitignore(Some(&out)));

    // Our script of an earlier project location is updated.
    let moved = "[languages.go.modules.env]\nGOPACKAGESDRIVER = \"/old/ws/.bazelbsp/gopackagesdriver.sh\"\n";
    let out = settings_toml_patch(Some(moved), &r.go_only()).unwrap();
    assert!(out.contains("GOPACKAGESDRIVER = \"/ws/.bazelbsp/gopackagesdriver.sh\""), "{out}");

    // The user's own driver (in either place) is kept; the filters are still merged.
    for own in [
        "[languages.go.modules.env]\nGOPACKAGESDRIVER = \"/ws/tools/gopackagesdriver.sh\"\n",
        "[languageServers.gopls]\nenv = { GOPACKAGESDRIVER = \"/ws/tools/gopackagesdriver.sh\" }\n",
    ] {
        let out = settings_toml_patch(Some(own), &r).unwrap();
        assert!(!out.contains(".bazelbsp/gopackagesdriver.sh"), "{out}");
        assert!(out.contains("\"-.bazelbsp\""), "{out}");
        assert_eq!(go::configured_driver(Some(&out)).as_deref(), Some("/ws/tools/gopackagesdriver.sh"));
        assert!(!go::settings_need_gitignore(Some(&out)));
    }
    // A blank value does not configure anything (the host drops it) and is replaced.
    let blank = "[languages.go.modules.env]\nGOPACKAGESDRIVER = \"  \"\n";
    assert_eq!(go::configured_driver(Some(blank)), None);
    assert!(settings_toml_patch(Some(blank), &r).unwrap().contains("/ws/.bazelbsp/gopackagesdriver.sh"));
    assert_eq!(go::configured_driver(None), None);
    assert_eq!(go::configured_driver(Some("not [toml")), None);

    // GOROOT goes with our driver; a GOROOT of the user's own is never replaced, a Bazel SDK of an earlier sync is.
    let mut with_root = r.go_only();
    with_root.go_root = Some("/ob/external/rules_go++go_sdk+go_sdk".into());
    let out = settings_toml_patch(None, &with_root).unwrap();
    assert!(out.contains("GOROOT = \"/ob/external/rules_go++go_sdk+go_sdk\""), "{out}");
    for own in [
        "[languages.go.modules.env]\nGOROOT = \"/usr/local/go\"\n",
        "[languageServers.gopls]\nenv = { GOROOT = \"/usr/local/go\" }\n",
    ] {
        let out = settings_toml_patch(Some(own), &with_root).unwrap();
        assert!(!out.contains("go_sdk") && out.contains("/usr/local/go"), "{out}");
        assert!(out.contains("/ws/.bazelbsp/gopackagesdriver.sh"), "{out}");
    }
    let ours = "[languages.go.modules.env]\nGOROOT = \"/old/external/go_sdk\"\n";
    let out = settings_toml_patch(Some(ours), &with_root).unwrap();
    assert!(out.contains("GOROOT = \"/ob/external/rules_go++go_sdk+go_sdk\""), "{out}");
}

#[test]
fn go_notification_state_machine() {
    use go::GoSetup::*;
    // (uses Go, GOPACKAGESDRIVER, shown before) → what the sync does
    assert_eq!(go::go_setup(false, None, false), NoGo);
    assert_eq!(go::go_setup(false, Some("/x"), true), NoGo);
    assert_eq!(go::go_setup(true, None, false), Prompt, "first sync with Go: one notification");
    assert_eq!(go::go_setup(true, None, true), Dismissed, "shown before (closed or ignored): never again");
    assert_eq!(go::go_setup(true, Some("/ws/.bazelbsp/gopackagesdriver.sh"), false), Configured);
    assert_eq!(go::go_setup(true, Some("/ws/tools/driver.sh"), true), Configured, "the user's own driver");
    assert_eq!(go::go_setup(true, Some(" "), false), Prompt, "a blank value configures nothing");
}

#[test]
fn go_script_is_regenerated_when_the_repo_name_changes() {
    let ours = "/ws/.bazelbsp/gopackagesdriver.sh";
    let old = go::driver_script(&driver("io_bazel_rules_go", None));
    let new_driver = driver("rules_go", None);
    let new = go::driver_script(&new_driver);
    assert_eq!(go::script_update(Some(&new_driver), Some(ours), Some(&old)), Some(new.clone()), "repo renamed");
    assert_eq!(go::script_update(Some(&new_driver), Some(ours), Some(&new)), None, "unchanged");
    assert_eq!(go::script_update(Some(&new_driver), Some(ours), None), Some(new.clone()), "deleted: recreated");
    assert_eq!(go::script_update(Some(&new_driver), None, None), None, "never configured: not created");
    assert_eq!(go::script_update(Some(&new_driver), Some("/ws/tools/d.sh"), None), None, "the user's driver");
    assert_eq!(go::script_update(None, Some(ours), Some(&old)), None, "no Go any more: left alone");
}
