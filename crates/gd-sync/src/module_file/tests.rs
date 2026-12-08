use super::*;

fn files(list: &[(&str, &str)]) -> BTreeMap<String, String> {
    list.iter().map(|(p, t)| ((*p).to_string(), (*t).to_string())).collect()
}

fn parse(fs: &BTreeMap<String, String>) -> Result<RootModule, ModuleFileError> {
    parse_root_module(&mut |p: &str| Ok(fs.get(p).cloned()))
}

fn dep(name: &str, repo: Option<&str>, version: &str, dev: bool, file: &str) -> BazelDep {
    BazelDep {
        name: name.into(),
        repo_name: repo.map(str::to_string),
        version: version.into(),
        dev_dependency: dev,
        file: file.into(),
    }
}

#[test]
fn bazel_dep_variants() {
    let fs = files(&[(
        "MODULE.bazel",
        r#"
module(name = "proj", version = "1.0")
JAVA = "8.11.0"
PY_MAJOR = "1"
bazel_dep(name = "rules_java", version = JAVA)
bazel_dep("rules_cc", version = "0.1.1")
bazel_dep(name = "rules_python", version = PY_MAJOR + ".4.1", repo_name = "py")
bazel_dep(name = "rules_go", version = "0.54.1", repo_name = "io_bazel_rules_go", max_compatibility_level = 2)
bazel_dep(name = "googletest", version = "1.17.0", dev_dependency = True)
bazel_dep(name = "platforms", repo_name = "")
bazel_dep(name = "nodep_thing", version = "1", repo_name = None)
maven = use_extension("@rules_jvm_external//:extensions.bzl", "maven")
maven.install(artifacts = ["junit:junit:4.13.2"])
use_repo(maven, "maven")
"#,
    )]);
    let m = parse(&fs).unwrap();
    assert_eq!(m.name.as_deref(), Some("proj"));
    assert_eq!(m.version.as_deref(), Some("1.0"));
    assert_eq!(m.files, vec!["MODULE.bazel"]);
    let f = "MODULE.bazel";
    assert_eq!(
        m.deps,
        vec![
            dep("rules_java", Some("rules_java"), "8.11.0", false, f),
            dep("rules_cc", Some("rules_cc"), "0.1.1", false, f),
            dep("rules_python", Some("py"), "1.4.1", false, f),
            dep("rules_go", Some("io_bazel_rules_go"), "0.54.1", false, f),
            dep("googletest", Some("googletest"), "1.17.0", true, f),
            dep("platforms", Some("platforms"), "", false, f),
            dep("nodep_thing", None, "1", false, f),
        ]
    );
    // `mod graph` order: by module name.
    let names: Vec<String> = m.direct_deps().into_iter().map(|d| d.name).collect();
    assert_eq!(names, ["googletest", "nodep_thing", "platforms", "rules_cc", "rules_go", "rules_java", "rules_python"]);
    let py = m.direct_deps().into_iter().find(|d| d.name == "rules_python").unwrap();
    assert_eq!(
        py,
        ModuleDep { name: "rules_python".into(), apparent_name: Some("py".into()), version: "1.4.1".into() }
    );
}

#[test]
fn includes() {
    let fs = files(&[
        (
            "MODULE.bazel",
            r#"module(name = "proj")
include("//bazel:java.MODULE.bazel")
include("@//:py.MODULE.bazel")
include("@proj//tools/go:go.MODULE.bazel")
bazel_dep(name = "rules_cc", version = "0.1.1")
"#,
        ),
        (
            "bazel/java.MODULE.bazel",
            "V = \"8.0\"\nbazel_dep(name = \"rules_java\", version = V)\ninclude(\":kt.MODULE.bazel\")\n",
        ),
        ("bazel/kt.MODULE.bazel", "bazel_dep(name = \"rules_kotlin\", version = V if True else \"x\")\n"),
        ("py.MODULE.bazel", "bazel_dep(name = \"rules_python\", version = \"1.4.1\", dev_dependency = True)\n"),
        ("tools/go/go.MODULE.bazel", "bazel_dep(name = \"rules_go\", version = \"0.54.1\")\n"),
    ]);
    let m = parse(&fs).unwrap();
    let got: Vec<(&str, &str, &str, bool)> =
        m.deps.iter().map(|d| (d.name.as_str(), d.version.as_str(), d.file.as_str(), d.dev_dependency)).collect();
    assert_eq!(
        got,
        vec![
            ("rules_java", "8.0", "bazel/java.MODULE.bazel", false),
            // Variables are per file: `V` is unknown in the included segment, the version stays empty.
            ("rules_kotlin", "", "bazel/kt.MODULE.bazel", false),
            ("rules_python", "1.4.1", "py.MODULE.bazel", true),
            ("rules_go", "0.54.1", "tools/go/go.MODULE.bazel", false),
            ("rules_cc", "0.1.1", "MODULE.bazel", false),
        ]
    );
    assert_eq!(m.files.len(), 5);
}

#[test]
fn include_errors() {
    let root = |inc: &str| files(&[("MODULE.bazel", &format!("module(name = \"proj\")\ninclude(\"{inc}\")\n"))]);
    let missing = parse(&root("//:gone.MODULE.bazel")).unwrap_err();
    assert!(
        matches!(&missing, ModuleFileError::Unsupported(f, 2, m) if f == "MODULE.bazel" && m.contains("gone.MODULE.bazel does not exist")),
        "{missing:?}"
    );
    for bad in ["@other//:x.MODULE.bazel", "//:deps.bzl", "//../up:x.MODULE.bazel"] {
        let e = parse(&root(bad)).unwrap_err();
        assert!(matches!(e, ModuleFileError::Unsupported(_, 2, _)), "{bad}: {e:?}");
    }
    let cycle = files(&[
        ("MODULE.bazel", "include(\"//:a.MODULE.bazel\")\n"),
        ("a.MODULE.bazel", "include(\"//:b.MODULE.bazel\")\n"),
        ("b.MODULE.bazel", "include(\"//:a.MODULE.bazel\")\n"),
    ]);
    let e = parse(&cycle).unwrap_err();
    assert!(e.to_string().contains("include cycle"), "{e}");
    let dynamic = files(&[("MODULE.bazel", "F = native_thing()\ninclude(F)\n")]);
    assert!(matches!(parse(&dynamic), Err(ModuleFileError::Unsupported(_, 2, _))));
}

#[test]
fn overrides() {
    let fs = files(&[(
        "MODULE.bazel",
        r#"bazel_dep(name = "protobuf", version = "21.7", repo_name = "com_google_protobuf")
bazel_dep(name = "rules_java", version = "7.0")
bazel_dep(name = "mylib", version = "1.0")
single_version_override(module_name = "protobuf", version = "29.3", patches = ["//:p.patch"])
single_version_override(module_name = "rules_java", patches = ["//:j.patch"])
local_path_override(module_name = "mylib", path = "../mylib")
multiple_version_override(module_name = "other", versions = ["1", "2"])
"#,
    )]);
    let m = parse(&fs).unwrap();
    let v: Vec<(&str, &str)> = m.deps.iter().map(|d| (d.name.as_str(), d.version.as_str())).collect();
    assert_eq!(v, vec![("protobuf", "29.3"), ("rules_java", "7.0"), ("mylib", "1.0")]);
    assert_eq!(m.deps.first().and_then(|d| d.repo_name.as_deref()), Some("com_google_protobuf"));
}

#[test]
fn unusable_files() {
    // Missing or unreadable root.
    assert_eq!(parse(&files(&[])), Err(ModuleFileError::Missing("MODULE.bazel".into())));
    let e = parse_root_module(&mut |_: &str| Err("denied".to_string())).unwrap_err();
    assert_eq!(e, ModuleFileError::Unreadable("MODULE.bazel".into(), "denied".into()));
    // Syntax error (line number of the first error).
    let e = parse(&files(&[("MODULE.bazel", "bazel_dep(name = \"a\")\nbazel_dep(name = \"b\",\n")])).unwrap_err();
    assert!(matches!(e, ModuleFileError::Syntax(ref f, _, _) if f == "MODULE.bazel"), "{e:?}");
    // Dependencies Bazel would compute.
    for text in [
        "bazel_dep(name = NAME)\n",
        "bazel_dep(name = \"\")\n",
        "bazel_dep(**{\"name\": \"x\"})\n",
        "bazel_dep(name = \"x\", repo_name = REPO)\n",
        "[bazel_dep(name = n) for n in [\"a\", \"b\"]]\n",
        "X = bazel_dep(name = \"a\")\n",
        "print(bazel_dep(name = \"a\"))\n",
        "if True:\n    bazel_dep(name = \"a\")\n",
        "def f():\n    bazel_dep(name = \"a\")\n",
    ] {
        let r = parse(&files(&[("MODULE.bazel", text)]));
        assert!(matches!(r, Err(ModuleFileError::Unsupported(..) | ModuleFileError::Syntax(..))), "{text:?}: {r:?}");
    }
    // Harmless constructs elsewhere are fine.
    let ok = "A, B = 1, 2\nX = [x for x in [\"a\"]]\nX += [\"b\"]\nV = \"1\"\nV += \".0\"\nbazel_dep(name = \"a\", version = V)\n";
    let m = parse(&files(&[("MODULE.bazel", ok)])).unwrap();
    assert_eq!(m.deps.first().map(|d| d.version.as_str()), Some("1.0"));
}

/// The ws-multilang fixture's MODULE.bazel gives exactly the direct dependencies of its recorded `mod graph` (module
/// and apparent names) on every recorded Bazel version.
#[test]
fn ws_multilang_matches_recorded_mod_graph() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");
    let module = std::fs::read_to_string(format!("{root}/ws-multilang/MODULE.bazel")).unwrap();
    let fs = files(&[("MODULE.bazel", &module)]);
    let parsed = parse(&fs).unwrap().direct_deps();
    for v in ["7.5.0", "8.2.0", "9.3.3"] {
        let t: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(format!("{root}/recorded/bazel-{v}/ws-multilang/transcripts/05-mod.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(t["argv"][1], "graph", "{v}");
        let stdout: String = t["chunks"].as_array().unwrap().iter().filter_map(|c| c["stdout"].as_str()).collect();
        let (_, graph) = gd_bazel_cli::mod_out::parse_mod_graph_direct_deps(&stdout).unwrap();
        let key = |d: &ModuleDep| (d.name.clone(), d.apparent_name.clone());
        assert_eq!(parsed.iter().map(key).collect::<Vec<_>>(), graph.iter().map(key).collect::<Vec<_>>(), "{v}");
        // Same rule-set inputs: `mod show_repo` arguments.
        assert_eq!(crate::rulesets::repos_to_show(&parsed), crate::rulesets::repos_to_show(&graph), "{v}");
    }
}

#[test]
fn repo_mapping_fallback() {
    let root: BTreeMap<String, String> = [
        ("", ""),
        ("ws", ""),
        ("rules_java", "rules_java+"),
        ("py", "rules_python~"),
        ("rules_go", "rules_go~0.50.1"),
        ("maven", "rules_jvm_external++maven+maven"),
        ("local_jdk", "rules_java~~toolchains~local_jdk"),
        ("bazel_tools", "bazel_tools"),
        ("platforms", "platforms"),
    ]
    .iter()
    .map(|(a, c)| ((*a).to_string(), (*c).to_string()))
    .collect();
    let deps = deps_from_repo_mapping(&root);
    let got: Vec<(&str, Option<&str>)> = deps.iter().map(|d| (d.name.as_str(), d.apparent_name.as_deref())).collect();
    assert_eq!(
        got,
        vec![("rules_go", Some("rules_go")), ("rules_java", Some("rules_java")), ("rules_python", Some("py"))]
    );
    assert!(deps.iter().all(|d| d.version.is_empty()));
}
