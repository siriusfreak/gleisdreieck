use super::*;
use crate::info::parse_json;
use crate::paths::{PathResolver, Place};

fn r() -> PathResolver {
    PathResolver {
        workspace_root: "/ws".into(),
        exec_root: "/ob/execroot/_main".into(),
        output_base: "/ob".into(),
        local_repos: Default::default(),
    }
}

fn red(json: &str) -> InfoSummary {
    reduce(&parse_json(json).unwrap(), &r())
}

const BIN: &str = r#""root_path":"bazel-out/darwin_arm64-fastbuild/bin""#;

#[test]
fn java_library() {
    let s = red(&format!(
        r#"{{"key":{{"label":"//java:library","configuration":"00000f1"}},"kind":"java_library",
            "build_file_artifact_location":{{"relative_path":"java/BUILD","is_source":true,"root_path":""}},
            "deps":[{{"target":{{"label":"@@rules_jvm_external++maven+maven//:guava"}}}},
                    {{"target":{{"label":"@@rules_jvm_external++maven+maven//:guava","configuration":"00000f2"}}}},
                    {{"dependency_type":2,"target":{{"label":"@@rules_java+//toolchains:current_java_toolchain"}}}},
                    {{"dependency_type":3,"target":{{"label":"//java:exported"}}}},
                    {{"dependency_type":1,"target":{{"label":"@@//java:runtime"}}}},
                    {{"dependency_type":4,"target":{{"label":"//tools:gen"}}}},
                    {{"dependency_type":9,"target":{{"label":"//x:future"}}}},
                    {{"target":{{"label":""}}}}],
            "srcs":[{{"relative_path":"java/Lib.java","is_source":true}},{{"relative_path":"java/Lib.java","is_source":true}},
                    {{"relative_path":"java/Gen.java",{BIN}}}],
            "tags":["manual"],"testonly":true,"generator_name":"  ",
            "java_common":{{"javac_opts":["-source","11"],"jvm_target":true,
               "jars":[{{"binary_jars":[{{"relative_path":"java/liblibrary.jar",{BIN}}}],
                        "interface_jars":[{{"relative_path":"java/liblibrary-hjar.jar",{BIN}}}],
                        "source_jars":[{{"relative_path":"java/liblibrary-src.jar",{BIN}}},{{"relative_path":"java/extra-src.jar",{BIN}}}]}}],
               "generated_jars":[{{"binary_jars":[{{"relative_path":"java/gen.jar",{BIN}}}]}}]}},
            "jvm_target_info":{{"main_class":"","test_class":"  "}}}}"#
    ));
    assert_eq!(s.label, "//java:library");
    assert_eq!(s.kind, "java_library");
    assert_eq!(s.build_file.as_deref(), Some("java/BUILD"));
    assert_eq!(s.tags, vec!["manual"]);
    assert!(s.testonly && !s.external && !s.executable);
    assert_eq!(s.generator_name, None);
    let deps: Vec<(&str, DepKind)> = s.deps.iter().map(|d| (d.label.as_str(), d.kind)).collect();
    assert_eq!(
        deps,
        vec![
            ("@@rules_jvm_external++maven+maven//:guava", DepKind::Compile),
            ("@@rules_java+//toolchains:current_java_toolchain", DepKind::Other),
            ("//java:exported", DepKind::ExportedCompile),
            ("//java:runtime", DepKind::Runtime),
            ("//tools:gen", DepKind::Other),
            ("//x:future", DepKind::Other),
        ]
    );
    assert_eq!(
        s.srcs,
        vec![
            Place::Workspace("java/Lib.java".into()),
            Place::Output("/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/java/Gen.java".into())
        ]
    );
    let j = s.jvm.unwrap();
    assert_eq!(j.main_class, None);
    assert_eq!(j.test_class, None);
    assert_eq!(j.javac_opts, vec!["-source", "11"]);
    let out = "/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/java";
    assert_eq!(
        j.jars,
        vec![
            JarSummary {
                class_jar: Some(format!("{out}/liblibrary.jar")),
                interface_jar: Some(format!("{out}/liblibrary-hjar.jar")),
                source_jar: Some(format!("{out}/liblibrary-src.jar")),
            },
            JarSummary { class_jar: None, interface_jar: None, source_jar: Some(format!("{out}/extra-src.jar")) },
        ]
    );
    assert_eq!(j.generated_jars, vec![JarSummary { class_jar: Some(format!("{out}/gen.jar")), ..Default::default() }]);
    assert!(!j.kotlin && j.jdk_home.is_none());
    assert!(s.python.is_none() && s.go.is_none());
}

#[test]
fn java_toolchain_and_binary() {
    let s = red(r#"{"key":{"label":"@@rules_java+//toolchains:current_java_toolchain"},"kind":"java_toolchain_alias",
            "build_file_artifact_location":{"relative_path":"toolchains/BUILD","is_source":true,"root_path":"external/rules_java+","is_external":true},
            "java_toolchain_info":{"java_home_path":"external/rules_java++toolchains+remotejdk21_macos_aarch64","source_version":"11"}}"#);
    assert!(s.external);
    assert_eq!(s.build_file.as_deref(), Some("/ob/external/rules_java+/toolchains/BUILD"));
    assert_eq!(
        s.jvm.unwrap().jdk_home.as_deref(),
        Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64")
    );

    let s = red(r#"{"key":{"label":"//java:binary"},"kind":"java_binary","executable_info":{},
            "java_common":{"jvm_target":true},"jvm_target_info":{"main_class":"com.example.Bin"}}"#);
    assert!(s.executable && s.is_runnable() && !s.is_test());
    assert_eq!(s.jvm.unwrap().main_class.as_deref(), Some("com.example.Bin"));

    let s = red(
        r#"{"key":{"label":"//kotlin:test"},"kind":"kt_jvm_test","kotlin_target_info":{},"jvm_target_info":{"test_class":"a.B"}}"#,
    );
    let j = s.jvm.unwrap();
    assert!(j.kotlin);
    assert_eq!(j.test_class.as_deref(), Some("a.B"));
}

#[test]
fn python() {
    // explicit main, interpreter artifact, imports
    let s = red(r#"{"key":{"label":"//python:binary"},"kind":"py_binary",
            "srcs":[{"relative_path":"python/bin.py","is_source":true}],
            "python_target_info":{"imports":["../"],"main":{"relative_path":"python/bin.py","is_source":true},
              "interpreter":{"is_external":true,"is_source":true,"relative_path":"bin/python3","root_path":"external/py+"}}}"#);
    let py = s.python.unwrap();
    assert_eq!(py.main_file.as_deref(), Some("python/bin.py"));
    assert_eq!(py.imports, vec!["../"]);
    assert_eq!(py.interpreter.as_deref(), Some("/ob/external/py+/bin/python3"));

    // default main `<name>.py` among the sources (runnable only); interpreter_path wins over the artifact
    let s = red(r#"{"key":{"label":"//python:test"},"kind":"py_test",
            "srcs":[{"relative_path":"python/helper.py","is_source":true},{"relative_path":"python/test.py","is_source":true}],
            "python_target_info":{"interpreter_path":"/usr/bin/python3","interpreter":{"relative_path":"x","root_path":"external/y"}}}"#);
    let py = s.python.unwrap();
    assert_eq!(py.main_file.as_deref(), Some("python/test.py"));
    assert_eq!(py.interpreter.as_deref(), Some("/usr/bin/python3"));
    let s = red(r#"{"key":{"label":"//python/sub:main"},"kind":"py_binary",
            "srcs":[{"relative_path":"python/sub/x/main.py","is_source":true}],"python_target_info":{}}"#);
    assert_eq!(s.python.unwrap().main_file.as_deref(), Some("python/sub/x/main.py"));
    let s = red(r#"{"key":{"label":"//python:library"},"kind":"py_library",
            "srcs":[{"relative_path":"python/library.py","is_source":true}],"python_target_info":{}}"#);
    assert_eq!(s.python.unwrap().main_file, None);

    // legacy py_ide_info only; generated sources
    let s = red(r#"{"key":{"label":"//p:l"},"kind":"py_library","py_ide_info":{"imports":["site-packages"]}}"#);
    assert_eq!(s.python.unwrap().imports, vec!["site-packages"]);
    let s = red(&format!(
        r#"{{"key":{{"label":"//python/generated:files"}},"kind":"test_codegen_files_py",
             "python_target_info":{{"imports":["infrastructure"],"generated_sources":[{{"relative_path":"python/generated/a.py",{BIN}}}]}}}}"#
    ));
    let py = s.python.unwrap();
    assert_eq!(
        py.generated_sources,
        vec!["/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/python/generated/a.py"]
    );
    assert_eq!(py.main_file, None);
}

#[test]
fn go() {
    let s = red(r#"{"key":{"label":"//go:test"},"kind":"go_test",
            "go_target_info":{"import_path":"","embed":[{"label":"@@//go:library"},{"label":""}],
              "sdk_home_path":{"is_external":true,"is_source":true,"relative_path":"bin/go","root_path":"external/rules_go++go_sdk+main___download_0"}}}"#);
    let g = s.go.unwrap();
    assert_eq!(g.importpath, None);
    assert_eq!(g.embed, vec!["//go:library"]);
    assert_eq!(g.goroot.as_deref(), Some("/ob/external/rules_go++go_sdk+main___download_0"));
    let s =
        red(r#"{"key":{"label":"//go:library"},"kind":"go_library","go_target_info":{"import_path":"example.com/x"}}"#);
    let g = s.go.unwrap();
    assert_eq!(g.importpath.as_deref(), Some("example.com/x"));
    assert_eq!(g.goroot, None);
}

#[test]
fn tombstone_and_helpers() {
    // drop_no_ide tombstone: key + tags only
    let s = red(r#"{"key":{"label":"//tests:noide_test"},"tags":["no-ide"]}"#);
    assert_eq!(s.kind, "");
    assert_eq!(s.tags, vec!["no-ide"]);
    assert!(s.build_file.is_none() && s.deps.is_empty() && s.jvm.is_none());
    assert!(!s.is_runnable());

    let s = red(r#"{"key":{"label":"@@r+//a/b:c"},"kind":"sh_test","generator_name":"macro"}"#);
    assert!(s.external && s.is_test() && s.is_runnable());
    assert_eq!(s.name(), "c");
    assert_eq!(s.package_path(), "a/b");
    assert_eq!(s.generator_name.as_deref(), Some("macro"));
    let s = red(r#"{"key":{"label":"//:root"},"kind":"filegroup","executable_info":{}}"#);
    assert_eq!(s.package_path(), "");
    assert!(s.is_runnable() && !s.is_test());
    // implicit target names are made explicit (display form)
    assert_eq!(red(r#"{"key":{"label":"//a/b"}}"#).label, "//a/b:b");
}

#[test]
fn dep_kind_values() {
    assert_eq!(DepKind::from_type(0), DepKind::Compile);
    assert_eq!(DepKind::from_type(1), DepKind::Runtime);
    assert_eq!(DepKind::from_type(2), DepKind::Other);
    assert_eq!(DepKind::from_type(3), DepKind::ExportedCompile);
    assert_eq!(DepKind::from_type(4), DepKind::Other);
    assert_eq!(DepKind::from_type(-1), DepKind::Other);
    assert!(DepKind::Compile.is_compile() && DepKind::ExportedCompile.is_compile());
    assert!(!DepKind::Runtime.is_compile() && !DepKind::Other.is_compile());
}

#[test]
fn serde_round_trip_and_compat() {
    let s = red(
        r#"{"key":{"label":"//go:library"},"kind":"go_library","go_target_info":{"import_path":"x"},"generator_name":"g"}"#,
    );
    let j = serde_json::to_string(&s).unwrap();
    let back: InfoSummary = serde_json::from_str(&j).unwrap();
    assert_eq!(back, s);
    // Records written before the additive fields (generator_name, PySummary.{interpreter,generated_sources},
    // GoSummary.{embed,goroot}) still load.
    let old = r#"{"label":"//a:b","kind":"py_library","build_file":null,"tags":[],"testonly":false,"deps":[],"srcs":[],
                  "jvm":null,"python":{"imports":[],"main_file":null},"go":{"importpath":null},"executable":false,"external":false}"#;
    let s: InfoSummary = serde_json::from_str(old).unwrap();
    assert_eq!(s.python.unwrap().interpreter, None);
    assert!(s.go.unwrap().embed.is_empty());
}

#[test]
fn javac_language_level_only() {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        language_level_opts(&v(&[
            "-source",
            "11",
            "-target",
            "11",
            "-XDskipDuplicateBridges=true",
            "-g",
            "-parameters",
            "-Xep:ReturnValueIgnored:OFF",
            "--release",
            "17",
            "--release=21",
            "--enable-preview",
            "-Xlint:all",
            "--source=8",
            "-sourcepath",
            "x",
            "--target"
        ])),
        v(&[
            "-source",
            "11",
            "-target",
            "11",
            "--release",
            "17",
            "--release=21",
            "--enable-preview",
            "--source=8",
            "--target"
        ])
    );
    assert!(language_level_opts(&[]).is_empty());
}
