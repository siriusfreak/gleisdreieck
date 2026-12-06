use super::*;

/// fixtures/recorded/VERIFICATION.md "Aspect smoke": raw file of `//lib:upper` (Bazel 8.2.0, one line).
const UPPER: &str = r#"{"build_file_artifact_location":{"is_external":false,"is_source":true,"relative_path":"lib/BUILD","root_path":""},"deps":[{"dependency_type":4,"target":{"aspect_ids":[],"configuration":"00000f2","label":"//tools:stamp"}}],"env":{},"env_inherit":[],"extra_rule":{"is_extra":true},"features":[],"generator_name":"","key":{"aspect_ids":[],"configuration":"00000f1","label":"//lib:upper"},"kind":"genrule","srcs":[{"is_external":false,"is_source":true,"relative_path":"lib/words.txt","root_path":""}],"tags":[],"testonly":false,"workspace_name":"_main"}"#;

/// A `java_library` as the 8.2.0 ws-multilang recording has it (shortened javac options).
const JAVA_LIB: &str = r#"{
  "build_file_artifact_location": {"is_external": false, "is_source": true, "relative_path": "java/BUILD", "root_path": ""},
  "deps": [
    {"target": {"aspect_ids": [], "configuration": "00000f1", "label": "@@rules_jvm_external++maven+maven//:com_google_guava_guava"}},
    {"dependency_type": 2, "target": {"aspect_ids": [], "configuration": "00000f1", "label": "@@rules_java+//toolchains:current_java_toolchain"}},
    {"dependency_type": 3, "target": {"configuration": "00000f1", "label": "//java:exported"}},
    {"dependency_type": 1, "target": {"label": "//java:runtime"}}
  ],
  "env": {}, "env_inherit": [], "features": [], "generator_name": "",
  "java_common": {
    "generated_jars": [],
    "jars": [{"binary_jars": [{"is_external": false, "is_source": false, "relative_path": "java/liblibrary.jar", "root_path": "bazel-out/darwin_arm64-fastbuild/bin"}],
              "interface_jars": [{"is_external": false, "is_source": false, "relative_path": "java/liblibrary-hjar.jar", "root_path": "bazel-out/darwin_arm64-fastbuild/bin"}],
              "source_jars": [{"is_external": false, "is_source": false, "relative_path": "java/liblibrary-src.jar", "root_path": "bazel-out/darwin_arm64-fastbuild/bin"}]}],
    "javac_opts": ["-source", "11", "-target", "11"],
    "jdeps": [{"is_external": false, "is_source": false, "relative_path": "java/liblibrary.jdeps.intellij-generated-1", "root_path": "bazel-out/darwin_arm64-fastbuild/bin"}],
    "jvm_target": true
  },
  "java_provider": {"full_compile_jars": [], "has_api_generating_plugins": false},
  "jvm_target_info": {"args": [], "jvm_flags": [], "main_class": "", "resources": [], "test_class": ""},
  "key": {"aspect_ids": [], "configuration": "00000f1", "label": "//java:library"},
  "kind": "java_library",
  "srcs": [{"is_external": false, "is_source": true, "relative_path": "java/com/example/multilang/Lib.java", "root_path": ""}],
  "tags": [], "testonly": false, "workspace_name": "_main"
}"#;

#[test]
fn parse_json_recorded_genrule() {
    let i = parse_json(UPPER).unwrap();
    assert_eq!(i.key.label, "//lib:upper");
    assert_eq!(i.key.configuration.as_deref(), Some("00000f1"));
    assert_eq!(i.kind.as_deref(), Some("genrule"));
    assert_eq!(i.deps.len(), 1);
    assert_eq!(i.deps[0].dependency_type, dependency_type::TOOL);
    assert_eq!(i.deps[0].target.label, "//tools:stamp");
    assert_eq!(i.srcs[0].relative_path, "lib/words.txt");
    assert!(i.srcs[0].is_source);
    assert_eq!(i.build_file_artifact_location.as_ref().unwrap().relative_path, "lib/BUILD");
    assert_eq!(i.workspace_name.as_deref(), Some("_main"));
    assert_eq!(i.generator_name.as_deref(), Some(""));
    assert!(i.extra_rule.is_some());
    assert!(i.java_common.is_none() && i.python_target_info.is_none() && i.executable_info.is_none());
}

#[test]
fn parse_json_absent_fields_and_enum_zero() {
    // Every optional field absent (None fields are absent, not null; enum value 0 is absent).
    let i = parse_json(r#"{"key":{"label":"//a:b"}}"#).unwrap();
    assert_eq!(i.key.label, "//a:b");
    assert_eq!(i.key.configuration, None);
    assert!(i.key.aspect_ids.is_empty());
    assert_eq!(i.kind, None);
    assert!(i.deps.is_empty() && i.srcs.is_empty() && i.tags.is_empty() && i.env.is_empty());
    assert!(!i.testonly);

    let i = parse_json(r#"{"key":{"label":"//a:b"},"deps":[{"target":{"label":"//c:d"}}]}"#).unwrap();
    assert_eq!(i.deps[0].dependency_type, dependency_type::COMPILE_TIME);
    assert_eq!(i.deps[0].target.configuration, None);

    // Absent members inside nested messages: an executable_info without runfiles_manifest (filegroup).
    let i = parse_json(
        r#"{"key":{"label":"//lib:words"},"executable_info":{"executable_file":{"relative_path":"lib/words.txt","is_source":true}},
            "python_target_info":{"imports":["x"]},"go_target_info":{}}"#,
    )
    .unwrap();
    let e: ExecutableInfo = serde_json::from_value(i.executable_info.unwrap()).unwrap();
    assert_eq!(e.executable_file.unwrap().relative_path, "lib/words.txt");
    assert!(e.runfiles_manifest.is_none());
    let py = i.python_target_info.unwrap();
    assert_eq!(py.imports, vec!["x"]);
    assert!(py.interpreter.is_none() && py.main.is_none() && py.version.is_empty());
    let go = i.go_target_info.unwrap();
    assert!(go.import_path.is_empty() && go.sdk_home_path.is_none());
}

#[test]
fn parse_json_typed_java_sections() {
    let i = parse_json(JAVA_LIB).unwrap();
    let jc = i.java_common.as_ref().unwrap();
    assert!(jc.jvm_target);
    assert_eq!(jc.javac_opts, vec!["-source", "11", "-target", "11"]);
    assert_eq!(jc.jars.len(), 1);
    assert_eq!(jc.jars[0].binary_jars[0].relative_path, "java/liblibrary.jar");
    assert_eq!(jc.jars[0].interface_jars[0].relative_path, "java/liblibrary-hjar.jar");
    assert_eq!(jc.jars[0].source_jars[0].root_path, "bazel-out/darwin_arm64-fastbuild/bin");
    assert_eq!(jc.jdeps.len(), 1);
    let types: Vec<i32> = i.deps.iter().map(|d| d.dependency_type).collect();
    assert_eq!(types, vec![0, 2, 3, 1]);
    let jp: JavaProvider = serde_json::from_value(i.java_provider.clone().unwrap()).unwrap();
    assert!(!jp.has_api_generating_plugins);
    assert_eq!(i.jvm_target_info.as_ref().unwrap().main_class, "");
}

#[test]
fn parse_json_label_in_two_configurations() {
    // fixtures/recorded/bazel-8.2.0/ws-minimal: //tools:stamp as a target (00000f1) and as an exec tool (00000f2).
    let target =
        r#"{"key":{"aspect_ids":[],"configuration":"00000f1","label":"//tools:stamp"},"kind":"genrule","srcs":[]}"#;
    let exec = r#"{"key":{"aspect_ids":[],"configuration":"00000f2","label":"//tools:stamp"},"kind":"genrule"}"#;
    let a = parse_json(target).unwrap();
    let b = parse_json(exec).unwrap();
    assert_eq!(a.key.label, b.key.label);
    assert_ne!(a.key, b.key);
    assert_eq!(b.key.configuration.as_deref(), Some("00000f2"));
    // Bazel 9 writes real short ids instead of the fallback values.
    let c = parse_json(r#"{"key":{"configuration":"77e8473","label":"//tools:stamp"}}"#).unwrap();
    assert_eq!(c.key.configuration.as_deref(), Some("77e8473"));
}

#[test]
fn parse_json_tolerates_nulls_and_unknown_fields() {
    let i = parse_json(
        r#"{"key":{"label":"//a:b","configuration":null,"aspect_ids":null},"tags":null,"kind":null,
            "deps":[null,{"target":{"label":"//c:d"},"dependency_type":null}],"future_field":{"x":1},"testonly":null}"#,
    )
    .unwrap();
    assert_eq!(i.key.label, "//a:b");
    assert!(i.tags.is_empty());
    assert_eq!(i.deps.len(), 1);
    assert_eq!(i.deps[0].dependency_type, 0);
    // BOM and surrounding whitespace.
    assert!(parse_json("\u{feff}  {\"key\":{\"label\":\"//a:b\"}}\n").is_ok());
}

#[test]
fn parse_json_errors() {
    assert!(parse_json("").is_err());
    assert!(parse_json("{").is_err());
    assert!(parse_json("[]").is_err());
    assert!(parse_json("null").is_err());
    assert!(parse_json("{}").unwrap_err().contains("key.label"));
    assert!(parse_json(r#"{"key":{"label":"  "}}"#).is_err());
    assert!(parse_json(r#"{"key":{"label":"//a:b"},"tags":"x"}"#).is_err());
    assert!(parse_json(r#"{"key":{"label":"//a:b"},"deps":[{"dependency_type":"RUNTIME"}]}"#).is_err());
    // proto text format is not JSON
    assert!(parse_json("key { label: \"//a:b\" }").is_err());
}

/// hirschgarten-sync.md §6.5 example (textproto of a java_library), completed.
const TEXTPROTO: &str = r#"
# comment
build_file_artifact_location { is_source: true relative_path: "app/BUILD" root_path: "" }
deps { target { label: "//lib:util" configuration: "a1b2c3d" } }
deps { dependency_type: 3 target { label: "@@rules_jvm_external++maven+maven//:com_google_guava_guava" configuration: "a1b2c3d" } }
deps { dependency_type: TOOLCHAIN target { label: "@@rules_java++toolchains+local_jdk//:jdk" configuration: "e4f5a6b" } }
java_common { jvm_target: true javac_opts: "-source" javac_opts: "11"
  jars { binary_jars { relative_path: "app/libapp.jar" root_path: "bazel-out/darwin_arm64-fastbuild/bin" }
         interface_jars { relative_path: "app/libapp-hjar.jar" root_path: "bazel-out/darwin_arm64-fastbuild/bin" }
         source_jars { relative_path: "app/libapp-src.jar" root_path: "bazel-out/darwin_arm64-fastbuild/bin" } }
  jdeps { relative_path: "app/libapp.jdeps.intellij-generated-123" root_path: "bazel-out/x/bin" } }
java_provider { full_compile_jars { relative_path: "app/libapp-hjar.jar" } }
jvm_target_info { main_class: "" resources { relative_path: "app/res.txt" is_source: true } }
key { configuration: "a1b2c3d" label: "//app:app" aspect_ids: "//x:y.bzl%z" }
kind: "java_library"
srcs { is_source: true relative_path: "app/src/com/x/Main.java" root_path: "" }
tags: "manual"  testonly: false  workspace_name: "_main"
env { key: "A" value: "1" }
env < key: "B", value: 'two' >
py_ide_info: { python_version: PY3 srcs_version: 3 imports: ["a", "b"] }
"#;

#[test]
fn parse_textproto_research_example() {
    let i = parse_textproto(TEXTPROTO).unwrap();
    assert_eq!(i.key.label, "//app:app");
    assert_eq!(i.key.aspect_ids, vec!["//x:y.bzl%z"]);
    assert_eq!(i.kind.as_deref(), Some("java_library"));
    assert_eq!(i.deps.len(), 3);
    assert_eq!(i.deps.iter().map(|d| d.dependency_type).collect::<Vec<_>>(), vec![0, 3, 2]);
    let jc = i.java_common.as_ref().unwrap();
    assert!(jc.jvm_target);
    assert_eq!(jc.javac_opts, vec!["-source", "11"]);
    assert_eq!(jc.jars[0].binary_jars[0].relative_path, "app/libapp.jar");
    assert_eq!(jc.jdeps.len(), 1);
    assert_eq!(i.jvm_target_info.as_ref().unwrap().resources.len(), 1);
    assert_eq!(i.tags, vec!["manual"]);
    assert_eq!(i.srcs.len(), 1);
    assert_eq!(i.env.get("A").map(String::as_str), Some("1"));
    assert_eq!(i.env.get("B").map(String::as_str), Some("two"));
    let py = i.py_ide_info.as_ref().unwrap();
    assert_eq!((py.python_version, py.srcs_version), (2, 3));
    assert_eq!(py.imports, vec!["a", "b"]);
}

#[test]
fn textproto_matches_json() {
    let tp = r#"key { label: "//lib:upper" configuration: "00000f1" } kind: "genrule"
        build_file_artifact_location { is_source: true relative_path: "lib/BUILD" }
        deps { dependency_type: 4 target { label: "//tools:stamp" configuration: "00000f2" } }
        srcs { is_source: true relative_path: "lib/words.txt" } extra_rule { is_extra: true }
        generator_name: "" workspace_name: "_main""#;
    let a = parse_textproto(tp).unwrap();
    let b = parse_json(UPPER).unwrap();
    assert_eq!(a, b);
}

#[test]
fn textproto_scalars_and_escapes() {
    let i = parse_textproto(
        r#"key { label: "//a:" "b" } tags: "q\"uote" tags: 'tab\t' tags: "\101\x42é" tags: "n\n"
           testonly: True; generator_name: "g",
           go_target_info { import_path: "example.com/x" embed { label: "//a:lib" } embed: [{ label: "//a:lib2" }] }"#,
    )
    .unwrap();
    assert_eq!(i.key.label, "//a:b");
    assert_eq!(i.tags, vec!["q\"uote", "tab\t", "ABé", "n\n"]);
    assert!(i.testonly);
    assert_eq!(i.generator_name.as_deref(), Some("g"));
    let go = i.go_target_info.unwrap();
    assert_eq!(go.import_path, "example.com/x");
    assert_eq!(go.embed.iter().map(|k| k.label.as_str()).collect::<Vec<_>>(), vec!["//a:lib", "//a:lib2"]);
    // Singular scalar: last occurrence wins; empty list syntax.
    let i = parse_textproto(r#"key { label: "//a:x" label: "//a:y" } tags: []"#).unwrap();
    assert_eq!(i.key.label, "//a:y");
    assert!(i.tags.is_empty());
}

#[test]
fn textproto_errors() {
    assert!(parse_textproto("").is_err()); // no label
    assert!(parse_textproto("key { label: \"//a:b\"").is_err());
    assert!(parse_textproto("key { label: \"//a:b }").is_err());
    assert!(parse_textproto("key label").is_err());
    assert!(parse_textproto("}").is_err());
    assert!(parse_textproto("key { label: \"//a:b\" } $").is_err());
    assert!(parse_textproto("key { label: \"//a:b\" } tags: [\"a\" \"b\"").is_err());
    let deep = format!("{}{}", "a { ".repeat(200), "}".repeat(200));
    assert!(parse_textproto(&deep).unwrap_err().contains("deeply"));
}

#[test]
fn mutation_parse_json_never_panics() {
    for (seed, text) in [(1u64, UPPER), (2, JAVA_LIB)] {
        for m in gd_core::testutil::mutate(text, seed, 1500) {
            if let Ok(i) = parse_json(&m) {
                assert!(!i.key.label.trim().is_empty());
            }
        }
    }
}

#[test]
fn mutation_parse_textproto_never_panics() {
    for m in gd_core::testutil::mutate(TEXTPROTO, 7, 3000) {
        if let Ok(i) = parse_textproto(&m) {
            assert!(!i.key.label.trim().is_empty());
        }
    }
}
