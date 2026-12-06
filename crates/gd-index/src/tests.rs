use super::*;
use std::collections::BTreeMap;

// ------------------------------------------------------------------------------------------------ NDJSON helper

/// Test-only reader for `bazel query --output=streamed_jsonproto` lines (the format recorded from Bazel 8.2.0 on
/// `fixtures/ws-minimal`). The real parser is `gd_bazel_cli::query_out::parse_streamed_jsonproto_line` (WP6); this one
/// maps attribute types the same way: STRING/LABEL → `Str`, *_LIST → `Labels`/`Strings`, BOOLEAN → `Bool`, INTEGER →
/// `Int`.
fn parse_line(line: &str) -> QueryTarget {
    let v: serde_json::Value = serde_json::from_str(line).unwrap();
    let kind = match v["type"].as_str().unwrap() {
        "RULE" => TargetKindQ::Rule,
        "SOURCE_FILE" => TargetKindQ::SourceFile,
        "GENERATED_FILE" => TargetKindQ::GeneratedFile,
        "PACKAGE_GROUP" => TargetKindQ::PackageGroup,
        _ => TargetKindQ::Other,
    };
    let body = match kind {
        TargetKindQ::Rule => &v["rule"],
        TargetKindQ::SourceFile => &v["sourceFile"],
        _ => &v["generatedFile"],
    };
    let mut attrs = BTreeMap::new();
    for a in body["attribute"].as_array().cloned().unwrap_or_default() {
        let name = a["name"].as_str().unwrap().to_string();
        let strings =
            || a["stringListValue"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
        let value = match a["type"].as_str().unwrap() {
            "STRING" | "LABEL" | "OUTPUT" => AttrValue::Str(a["stringValue"].as_str().unwrap_or("").to_string()),
            "LABEL_LIST" | "OUTPUT_LIST" => AttrValue::Labels(strings()),
            "STRING_LIST" => AttrValue::Strings(strings()),
            "BOOLEAN" => AttrValue::Bool(a["booleanValue"].as_bool().unwrap_or(false)),
            "INTEGER" => AttrValue::Int(a["intValue"].as_i64().unwrap_or(0)),
            _ => AttrValue::Other,
        };
        attrs.insert(name, value);
    }
    QueryTarget {
        label: body["name"].as_str().unwrap().to_string(),
        kind,
        rule_class: body["ruleClass"].as_str().map(str::to_string),
        attrs,
        location: body["location"].as_str().map(str::to_string),
    }
}

fn rule(name: &str, class: &str, location: &str, attrs: &[(&str, &str, serde_json::Value)]) -> String {
    let attrs: Vec<serde_json::Value> = attrs
        .iter()
        .map(|(n, ty, v)| {
            let key = match *ty {
                "LABEL_LIST" | "STRING_LIST" => "stringListValue",
                "BOOLEAN" => "booleanValue",
                _ => "stringValue",
            };
            serde_json::json!({"name": n, "type": ty, key: v, "explicitlySpecified": true, "nodep": false})
        })
        .collect();
    serde_json::json!({"type": "RULE", "rule": {"name": name, "ruleClass": class, "location": location, "attribute": attrs}})
        .to_string()
}

/// Hand-written NDJSON in the exact shape Bazel 8.2.0 prints (first line verbatim from ws-minimal, with the
/// macOS `/private/tmp` realpath in `location` while the workspace root is `/tmp/ws`).
fn ndjson() -> String {
    use serde_json::json;
    let mut lines = vec![
        r#"{"type":"RULE","rule":{"name":"@@//:all_docs","ruleClass":"filegroup","location":"/private/tmp/ws/BUILD.bazel:20:10","attribute":[{"name":"name","type":"STRING","stringValue":"all_docs","explicitlySpecified":true,"nodep":false},{"name":"srcs","type":"LABEL_LIST","stringListValue":["@@//:README.md","@@//:root_greeting"],"explicitlySpecified":true,"nodep":false}]}}"#.to_string(),
        r#"{"type":"RULE","rule":{"name":"@@//:root_greeting","ruleClass":"greeting","location":"/private/tmp/ws/BUILD.bazel:12:9","attribute":[{"name":"name","type":"STRING","stringValue":"root_greeting","explicitlySpecified":true,"nodep":false},{"name":"$rule_implementation_hash","type":"STRING","stringValue":"b41e"}]}}"#.to_string(),
        r#"{"type":"SOURCE_FILE","sourceFile":{"name":"@@//:README.md","location":"/private/tmp/ws/README.md:1:1"}}"#.to_string(),
    ];
    lines.push(rule(
        "@@//java/com/x:app",
        "java_binary",
        "/tmp/ws/java/com/x/BUILD:3:12",
        &[
            ("srcs", "LABEL_LIST", json!(["@@//java/com/x:App.java"])),
            ("deps", "LABEL_LIST", json!(["@@//java/com/x:lib"])),
            ("main_class", "STRING", json!("com.x.App")),
        ],
    ));
    lines.push(rule(
        "@@//java/com/x:lib",
        "java_library",
        "/tmp/ws/java/com/x/BUILD:10:13",
        &[
            ("srcs", "LABEL_LIST", json!(["@@//java/com/x:Lib.java", "@@//java/com/x:util/Util.java"])),
            ("exports", "LABEL_LIST", json!(["@@rules_java+//java:runtime"])),
        ],
    ));
    lines.push(rule(
        "@@//java/com/x:lib_test",
        "java_test",
        "/tmp/ws/java/com/x/BUILD:20:10",
        &[
            ("srcs", "LABEL_LIST", json!(["@@//java/com/x:LibTest.java"])),
            ("deps", "LABEL_LIST", json!(["@@//java/com/x:lib"])),
            ("runtime_deps", "LABEL_LIST", json!(["@@//java/com/x:lib"])),
            ("test_class", "STRING", json!("com.x.LibTest")),
            ("tags", "STRING_LIST", json!(["no-sandbox", "exclusive"])),
            ("testonly", "BOOLEAN", json!(true)),
        ],
    ));
    lines.push(rule(
        "@@//py:tool",
        "py_binary",
        "/tmp/ws/py/BUILD.bazel:1:10",
        &[
            ("srcs", "LABEL_LIST", json!(["@@//py:tool.py", "@@//py:helper.py"])),
            ("main", "LABEL", json!("@@//py:tool.py")),
        ],
    ));
    lines.push(rule(
        "@@//py:tool_test",
        "py_test",
        "/tmp/ws/py/BUILD.bazel:8:8",
        &[("srcs", "LABEL_LIST", json!(["@@//py:tool_test.py"]))],
    ));
    lines.push(rule(
        "@@//py:lib",
        "py_library",
        "/tmp/ws/py/BUILD.bazel:14:11",
        &[("srcs", "LABEL_LIST", json!(["@@//py:lib.py"]))],
    ));
    lines.push(rule(
        "@@//go/srv:srv",
        "go_binary",
        "/tmp/ws/go/srv/BUILD.bazel:5:10",
        &[("embed", "LABEL_LIST", json!(["@@//go/srv:srv_lib"]))],
    ));
    lines.push(rule(
        "@@//go/srv:srv_lib",
        "go_library",
        "/tmp/ws/go/srv/BUILD.bazel:12:11",
        &[("srcs", "LABEL_LIST", json!(["@@//go/srv:main.go"]))],
    ));
    lines.push(rule(
        "@@//sh:check",
        "script_test",
        "/tmp/ws/sh/BUILD:2:12",
        &[("srcs", "LABEL_LIST", json!(["@@//sh:check.sh"]))],
    ));
    lines.push(rule(
        "@@rules_java+//java:runner",
        "java_binary",
        "/ob/external/rules_java+/java/BUILD:1:1",
        &[("srcs", "LABEL_LIST", json!(["@@rules_java+//java:Runner.java"]))],
    ));
    lines.push(rule("@@//:upper", "alias", "/private/tmp/ws/BUILD.bazel:25:6", &[]));
    lines.join("\n")
}

fn query_index() -> TargetIndex {
    let targets: Vec<QueryTarget> = ndjson().lines().map(parse_line).collect();
    TargetIndex::from_query(&targets, "/tmp/ws")
}

// ------------------------------------------------------------------------------------------------ from_query

#[test]
fn from_query_ndjson() {
    let idx = query_index();
    let labels: Vec<&str> = idx.targets.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "//:all_docs",
            "//:root_greeting",
            "//:upper",
            "//go/srv:srv",
            "//go/srv:srv_lib",
            "//java/com/x:app",
            "//java/com/x:lib",
            "//java/com/x:lib_test",
            "//py:lib",
            "//py:tool",
            "//py:tool_test",
            "//sh:check",
            "@@rules_java+//java:runner",
        ],
        "rules only, `@@//` normalised, sorted"
    );

    let docs = idx.get("@@//:all_docs").unwrap();
    assert_eq!(docs.kind, "filegroup");
    assert_eq!(docs.build_file.as_deref(), Some("BUILD.bazel"), "/private/tmp realpath vs /tmp root");
    assert_eq!(docs.build_line, Some(20));
    assert_eq!(docs.srcs, ["README.md"], "rule labels in srcs are not source files");
    assert_eq!(idx.deps_of("//:all_docs"), ["//:root_greeting"]);
    assert_eq!(docs.source, IndexSource::Query);
    assert!(!docs.external && !docs.is_runnable());

    let app = idx.get("//java/com/x:app").unwrap();
    assert!(app.is_executable && !app.is_test);
    assert_eq!(app.langs, [Lang::Java]);
    assert_eq!(app.main_class.as_deref(), Some("com.x.App"));
    assert_eq!(app.build_file.as_deref(), Some("java/com/x/BUILD"));
    assert_eq!(app.build_line, Some(3));
    assert_eq!(app.srcs, ["java/com/x/App.java"]);

    let lib = idx.get("//java/com/x:lib").unwrap();
    assert_eq!(lib.srcs, ["java/com/x/Lib.java", "java/com/x/util/Util.java"]);
    assert_eq!(idx.deps_of("//java/com/x:lib"), ["@@rules_java+//java:runtime"]);

    let test = idx.get("//java/com/x:lib_test").unwrap();
    assert!(test.is_test && !test.is_executable);
    assert_eq!(test.test_class.as_deref(), Some("com.x.LibTest"));
    assert_eq!(test.tags, ["no-sandbox", "exclusive"]);
    assert_eq!(idx.deps_of("//java/com/x:lib_test"), ["//java/com/x:lib"], "deps de-duplicated");

    let tool = idx.get("//py:tool").unwrap();
    assert_eq!(tool.main_file.as_deref(), Some("py/tool.py"), "`main` attr");
    assert_eq!(tool.langs, [Lang::Python]);
    assert_eq!(idx.get("//py:tool_test").unwrap().main_file.as_deref(), Some("py/tool_test.py"), "<name>.py");
    assert_eq!(idx.get("//py:lib").unwrap().main_file, None, "libraries have no main file");

    let srv = idx.get("//go/srv").unwrap();
    assert_eq!(srv.label, "//go/srv:srv");
    assert_eq!(srv.langs, [Lang::Go]);
    assert_eq!(idx.deps_of("//go/srv:srv"), ["//go/srv:srv_lib"], "`embed` is an edge");

    let check = idx.get("//sh:check").unwrap();
    assert!(check.is_test, "custom *_test rule");
    assert_eq!(check.langs, [Lang::Shell], "language from the sources of an unknown rule");
    assert_eq!(check.build_file.as_deref(), Some("sh/BUILD"), "real BUILD file name");

    let ext = idx.get("@@rules_java+//java:runner").unwrap();
    assert!(ext.external);
    assert_eq!(ext.build_file, None, "outside the workspace");
    assert_eq!(ext.build_line, None);
    assert!(ext.srcs.is_empty(), "external sources are not workspace files");

    let upper = idx.get("//:upper").unwrap();
    assert_eq!(upper.kind, "alias");
    assert!(upper.langs.is_empty() && upper.srcs.is_empty());
}

#[test]
fn location_parsing() {
    assert_eq!(parse_location("/ws/a/BUILD:3:8", "/ws"), (Some("a/BUILD".into()), Some(3)));
    assert_eq!(parse_location("/ws/a/BUILD:3", "/ws/"), (Some("a/BUILD".into()), Some(3)));
    assert_eq!(parse_location("/ws/a/BUILD", "/ws"), (Some("a/BUILD".into()), None));
    assert_eq!(parse_location("/private/tmp/w/BUILD.bazel:1:1", "/tmp/w"), (Some("BUILD.bazel".into()), Some(1)));
    assert_eq!(parse_location("/tmp/w/BUILD.bazel:1:1", "/private/tmp/w"), (Some("BUILD.bazel".into()), Some(1)));
    assert_eq!(parse_location("/other/BUILD:1:1", "/ws"), (None, None));
    assert_eq!(parse_location("/ws/a/BUILD:3:8", ""), (None, None));
    assert_eq!(parse_location("/ws:3:8", "/ws"), (None, None));
}

#[test]
fn labels_and_kinds() {
    for (input, expected) in [
        ("@@//a:b", "//a:b"),
        ("@//a:b", "//a:b"),
        ("//a:b", "//a:b"),
        ("//a/b", "//a/b:b"),
        ("@@//a/b", "//a/b:b"),
        ("@@r+//a", "@@r+//a:a"),
        ("@@r+//a:b", "@@r+//a:b"),
        (" //a:b ", "//a:b"),
        ("//...", "//..."),
        ("not a label", "not a label"),
    ] {
        assert_eq!(display_label(input), expected, "{input}");
    }
    for (kind, expected) in [
        ("java_test", (true, false)),
        ("test_suite", (true, false)),
        ("my_test_suites", (true, false)),
        ("_transition_java_test", (true, false)),
        ("web_test", (true, false)),
        ("java_binary", (false, true)),
        ("gazelle_binary", (false, true)),
        ("intellij_plugin_debug_target", (false, true)),
        ("java_library", (false, false)),
        ("filegroup", (false, false)),
        ("", (false, false)),
    ] {
        assert_eq!(guess_kind(kind), expected, "{kind}");
    }
    assert_eq!(langs_for_kind("kt_jvm_test"), [Lang::Kotlin, Lang::Java]);
    assert_eq!(langs_for_kind("scala_binary"), [Lang::Scala, Lang::Java]);
    assert_eq!(langs_for_kind("go_proto_library"), [Lang::Go]);
    assert_eq!(langs_for_kind("java_proto_library"), [Lang::Java]);
    assert_eq!(langs_for_kind("proto_library"), [Lang::Proto]);
    assert_eq!(langs_for_kind("cc_test"), [Lang::Cc]);
    assert_eq!(langs_for_kind("_transition_py_binary"), [Lang::Python]);
    assert!(langs_for_kind("genrule").is_empty());
    assert_eq!(lang_of_file("a/b.hpp"), Some(Lang::Cc));
    assert_eq!(lang_of_file("Makefile"), None);
}

// ------------------------------------------------------------------------------------------------ merge

fn summary(label: &str, kind: &str, source: IndexSource) -> TargetSummary {
    TargetSummary::new(label, kind, source)
}

fn index(targets: Vec<TargetSummary>, deps: &[(&str, &[&str])]) -> TargetIndex {
    let mut i = TargetIndex {
        targets,
        deps: deps.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect(),
        ..TargetIndex::default()
    };
    i.finish();
    i
}

#[test]
fn merge_precedence() {
    // Aspect index from a full sync.
    let mut a = summary("//j:app", "java_binary", IndexSource::Aspect);
    a.srcs = vec!["j/App.java".into(), "j/Gen.java".into()];
    a.langs = vec![Lang::Kotlin, Lang::Java];
    a.main_class = Some("j.App".into());
    a.tags = vec!["old".into()];
    let mut lib = summary("//j:lib", "my_lib_macro", IndexSource::Aspect);
    lib.is_executable = true; // executable_info from the aspect
    lib.build_file = Some("j/BUILD".into());
    let mut base = index(vec![a, lib], &[("//j:app", &["//j:lib"])]);

    // Newer quick-sync query: lacks langs/main_class, changed tags and srcs, adds a target.
    let mut q = summary("@@//j:app", "java_binary", IndexSource::Query);
    q.srcs = vec!["j/App.java".into()];
    q.tags = vec![];
    q.build_file = Some("j/BUILD.bazel".into());
    q.build_line = Some(4);
    let mut qlib = summary("//j:lib", "my_lib_macro", IndexSource::Query);
    qlib.build_line = Some(9);
    let fresh = summary("//j:new_test", "java_test", IndexSource::Query);
    base.merge(index(vec![q, qlib, fresh], &[("//j:new_test", &["//j:app"])]));

    let app = base.get("//j:app").unwrap();
    assert_eq!(app.source, IndexSource::Aspect, "still carries aspect data");
    assert_eq!(app.langs, [Lang::Kotlin, Lang::Java], "aspect languages kept");
    assert_eq!(app.main_class.as_deref(), Some("j.App"), "query lacks main_class");
    assert_eq!(app.srcs, ["j/App.java"], "query srcs win when present");
    assert!(app.tags.is_empty(), "query tags win (tag removed)");
    assert_eq!((app.build_file.as_deref(), app.build_line), (Some("j/BUILD.bazel"), Some(4)));
    let lib = base.get("//j:lib").unwrap();
    assert!(lib.is_executable, "executable_info from the aspect is kept");
    assert_eq!((lib.build_file.as_deref(), lib.build_line), (Some("j/BUILD"), Some(9)));
    assert!(base.get("//j:new_test").is_some(), "new labels are added");
    assert_eq!(base.deps_of("//j:app"), ["//j:lib"], "deps not in the newer index are kept");
    assert_eq!(base.deps_of("//j:new_test"), ["//j:app"]);
    assert_eq!(base.targets.len(), 3);

    // Aspect over query: aspect values win, gaps filled from the query.
    let mut qi = summary("//p:t", "py_test", IndexSource::Query);
    qi.build_file = Some("p/BUILD".into());
    qi.build_line = Some(2);
    qi.main_file = Some("p/t.py".into());
    qi.srcs = vec!["p/t.py".into(), "p/gen.py".into()];
    let mut base = index(vec![qi], &[("//p:t", &["//p:a"])]);
    let mut ai = summary("//p:t", "py_test", IndexSource::Aspect);
    ai.srcs = vec!["p/t.py".into()];
    base.merge(index(vec![ai], &[("//p:t", &["//p:b"])]));
    let t = base.get("//p:t").unwrap();
    assert_eq!(t.srcs, ["p/t.py"]);
    assert_eq!(
        (t.build_file.as_deref(), t.build_line, t.main_file.as_deref()),
        (Some("p/BUILD"), Some(2), Some("p/t.py"))
    );
    assert_eq!(t.source, IndexSource::Aspect);
    assert_eq!(base.deps_of("//p:t"), ["//p:b"], "newer deps replace");

    // Same source: newer replaces wholesale.
    let mut q1 = summary("//x:y", "java_binary", IndexSource::Query);
    q1.main_class = Some("A".into());
    let mut base = index(vec![q1], &[]);
    base.merge(index(vec![summary("//x:y", "java_binary", IndexSource::Query)], &[]));
    assert_eq!(base.get("//x:y").unwrap().main_class, None);
}

/// Runtime finding m2-sync: every sync after the first merges an aspect index (no `build_line`, see
/// `gd_sync::index_from_graph`) over aspect-sourced entries; the query's rule line must survive that.
#[test]
fn merge_aspect_over_aspect_keeps_build_line() {
    let mut first = summary("//java:test", "java_test", IndexSource::Aspect);
    first.build_file = Some("java/BUILD.bazel".into());
    first.build_line = Some(20);
    first.srcs = vec!["java/Old.java".into()];
    let mut moved = summary("//go:test", "go_test", IndexSource::Aspect);
    moved.build_file = Some("go/BUILD".into());
    moved.build_line = Some(7);
    let mut external = summary("@@r//x:y", "java_library", IndexSource::Aspect);
    external.build_line = Some(3);
    let mut base = index(vec![first, moved, external], &[]);

    let mut again = summary("//java:test", "java_test", IndexSource::Aspect);
    again.build_file = Some("java/BUILD.bazel".into());
    again.srcs = vec!["java/New.java".into()];
    // BUILD renamed to BUILD.bazel: the old line belongs to another file.
    let mut renamed = summary("//go:test", "go_test", IndexSource::Aspect);
    renamed.build_file = Some("go/BUILD.bazel".into());
    // External: the aspect index knows no BUILD file at all.
    let ext_again = summary("@@r//x:y", "java_library", IndexSource::Aspect);
    base.merge(index(vec![again, renamed, ext_again], &[]));

    let t = base.get("//java:test").unwrap();
    assert_eq!((t.build_file.as_deref(), t.build_line), (Some("java/BUILD.bazel"), Some(20)));
    assert_eq!(t.srcs, ["java/New.java"], "the newer aspect summary wins otherwise");
    assert_eq!(t.source, IndexSource::Aspect);
    let g = base.get("//go:test").unwrap();
    assert_eq!((g.build_file.as_deref(), g.build_line), (Some("go/BUILD.bazel"), None), "no stale line");
    assert_eq!(base.get("@@r//x:y").unwrap().build_line, Some(3));

    // A later quick sync still refreshes the line, and the next aspect merge keeps the refreshed one.
    let mut q = summary("//java:test", "java_test", IndexSource::Query);
    q.build_file = Some("java/BUILD.bazel".into());
    q.build_line = Some(24);
    base.merge(index(vec![q], &[]));
    let mut a = summary("//java:test", "java_test", IndexSource::Aspect);
    a.build_file = Some("java/BUILD.bazel".into());
    base.merge(index(vec![a], &[]));
    assert_eq!(base.get("//java:test").unwrap().build_line, Some(24));
}

// ------------------------------------------------------------------------------------------------ executables

fn lib_with(label: &str, src: &str) -> TargetSummary {
    let mut t = summary(label, "java_library", IndexSource::Aspect);
    t.srcs = vec![src.to_string()];
    t
}

#[test]
fn executables_same_package_preference() {
    let mut bin = summary("//a:bin", "java_binary", IndexSource::Aspect);
    bin.srcs = vec!["a/Main.java".into()];
    let idx = index(
        vec![
            lib_with("//a:lib", "a/Lib.java"),
            bin,
            summary("//a:test", "java_test", IndexSource::Aspect),
            summary("//z:far_bin", "java_binary", IndexSource::Aspect),
        ],
        &[("//a:bin", &["//a:lib"]), ("//a:test", &["//a:lib"]), ("//z:far_bin", &["//a:lib"])],
    );
    let labels = |v: Vec<&TargetSummary>| v.iter().map(|t| t.label.clone()).collect::<Vec<_>>();
    assert_eq!(labels(idx.executables_for_file("a/Lib.java")), ["//a:bin", "//a:test"], "same package wins");
    assert_eq!(labels(idx.executables_for_file("./a/Lib.java")), ["//a:bin", "//a:test"]);
    assert_eq!(labels(idx.executables_for_file("a/Main.java")), ["//a:bin"], "direct executable owner");
    assert!(idx.executables_for_file("a/Nope.java").is_empty());
    assert_eq!(labels(idx.executables_for_target("//a:lib")), ["//a:bin", "//a:test"]);
    assert_eq!(labels(idx.executables_for_target("//a:bin")), ["//a:bin"]);
    assert_eq!(labels(idx.targets_for_file("a/Lib.java")), ["//a:lib"]);
}

#[test]
fn executables_cap_and_transitivity() {
    // b:lib2 is used by seven binaries in another package → first five (label order).
    let mut targets = vec![lib_with("//b:lib2", "b/L2.java")];
    let mut deps: Vec<(String, Vec<String>)> = Vec::new();
    for i in 1..=7 {
        targets.push(summary(&format!("//c:bin{i}"), "java_binary", IndexSource::Aspect));
        deps.push((format!("//c:bin{i}"), vec!["//b:lib2".into()]));
    }
    // d:core ← e:mid ← {e:mid_test (same package as mid), f:app}: HG stops at mid's same-package test.
    targets.push(lib_with("//d:core", "d/Core.java"));
    targets.push(summary("//e:mid", "java_library", IndexSource::Aspect));
    targets.push(summary("//e:mid_test", "java_test", IndexSource::Aspect));
    targets.push(summary("//f:app", "java_binary", IndexSource::Aspect));
    deps.push(("//e:mid".into(), vec!["//d:core".into()]));
    deps.push(("//e:mid_test".into(), vec!["//e:mid".into()]));
    deps.push(("//f:app".into(), vec!["//e:mid".into()]));
    // g:x ↔ g:y cycle without executables, and h:only owned by nobody runnable.
    targets.push(lib_with("//g:x", "g/X.java"));
    targets.push(summary("//g:y", "java_library", IndexSource::Aspect));
    deps.push(("//g:x".into(), vec!["//g:y".into()]));
    deps.push(("//g:y".into(), vec!["//g:x".into()]));
    // A file owned by two libraries whose dependents overlap: distinct, capped at five overall.
    let mut shared1 = lib_with("//k:s1", "k/Shared.java");
    shared1.srcs.push("k/Other.java".into());
    targets.push(shared1);
    targets.push(lib_with("//k:s2", "k/Shared.java"));
    for i in 1..=4 {
        targets.push(summary(&format!("//m:b{i}"), "java_binary", IndexSource::Aspect));
        deps.push((format!("//m:b{i}"), vec!["//k:s1".into(), "//k:s2".into()]));
    }
    targets.push(summary("//m:z", "java_binary", IndexSource::Aspect));
    targets.push(summary("//m:zz", "java_binary", IndexSource::Aspect));
    deps.push(("//m:z".into(), vec!["//k:s2".into()]));
    deps.push(("//m:zz".into(), vec!["//k:s2".into()]));

    let mut idx = TargetIndex { targets, deps: deps.into_iter().collect(), ..TargetIndex::default() };
    idx.finish();
    let labels = |v: Vec<&TargetSummary>| v.iter().map(|t| t.label.clone()).collect::<Vec<_>>();
    assert_eq!(
        labels(idx.executables_for_file("b/L2.java")),
        ["//c:bin1", "//c:bin2", "//c:bin3", "//c:bin4", "//c:bin5"]
    );
    assert_eq!(labels(idx.executables_for_file("d/Core.java")), ["//e:mid_test"]);
    assert!(idx.executables_for_file("g/X.java").is_empty(), "cycles terminate");
    let shared = labels(idx.executables_for_file("k/Shared.java"));
    assert_eq!(shared, ["//m:b1", "//m:b2", "//m:b3", "//m:b4", "//m:z"]);
}

#[test]
fn executables_deep_chain_without_recursion() {
    let n = 20_000;
    let mut targets = vec![lib_with("//l0:lib", "l0/A.java")];
    let mut deps = BTreeMap::new();
    for i in 1..n {
        targets.push(summary(&format!("//l{i}:lib"), "java_library", IndexSource::Aspect));
        deps.insert(format!("//l{i}:lib"), vec![format!("//l{}:lib", i - 1)]);
    }
    targets.push(summary("//top:app", "java_binary", IndexSource::Aspect));
    deps.insert("//top:app".to_string(), vec![format!("//l{}:lib", n - 1)]);
    let mut idx = TargetIndex { targets, deps, ..TargetIndex::default() };
    idx.finish();
    let found: Vec<&str> = idx.executables_for_file("l0/A.java").iter().map(|t| t.label.as_str()).collect();
    assert_eq!(found, ["//top:app"]);
}

// ------------------------------------------------------------------------------------------------ lookups & search

#[test]
fn packages_and_package_lookup() {
    let idx = query_index();
    assert_eq!(idx.packages(), ["", "go/srv", "java/com/x", "py", "sh"], "main repository only, sorted");
    let names = |v: Vec<&TargetSummary>| v.iter().map(|t| t.name().to_string()).collect::<Vec<_>>();
    assert_eq!(names(idx.package("py")), ["lib", "tool", "tool_test"]);
    assert_eq!(names(idx.package("//py")), ["lib", "tool", "tool_test"]);
    assert_eq!(names(idx.package("@@//py/")), ["lib", "tool", "tool_test"]);
    assert_eq!(names(idx.package("")), ["all_docs", "root_greeting", "upper"]);
    assert_eq!(names(idx.package("//")), ["all_docs", "root_greeting", "upper"]);
    assert_eq!(names(idx.package("@@rules_java+//java")), ["runner"]);
    assert!(idx.package("nope").is_empty());
    assert_eq!(idx.get("//java/com/x:lib").unwrap().package(), "java/com/x");
}

#[test]
fn search_ranking() {
    let mut targets: Vec<TargetSummary> = [
        "//app:server",
        "//app:server_test",
        "//lib/server:server",
        "//lib/server:util",
        "//tools:observer",
        "//serverless:fn",
        "@@ext+//server:server",
        "//a:Server2",
    ]
    .iter()
    .map(|l| summary(l, "java_library", IndexSource::Query))
    .collect();
    targets.reverse();
    let idx = index(targets, &[]);
    let search = |q: &str, limit: usize| idx.search(q, limit).iter().map(|t| t.label.clone()).collect::<Vec<_>>();
    assert_eq!(
        search("server", 100),
        [
            "//app:server",          // 0: exact name, main repo, shorter label
            "//lib/server:server",   // 0
            "@@ext+//server:server", // 0, external last
            "//a:Server2",           // 1: name prefix (case-insensitive), shortest
            "//app:server_test",     // 1
            "//tools:observer",      // 2: name substring
            "//serverless:fn",       // 4: label substring (label prefix needs `//`), shorter
            "//lib/server:util",     // 4
        ]
    );
    assert_eq!(search("server", 2), ["//app:server", "//lib/server:server"]);
    assert_eq!(search("//lib", 10), ["//lib/server:util", "//lib/server:server"], "label prefix, shorter first");
    assert_eq!(search("@@//app:server", 10)[0], "//app:server");
    assert_eq!(search("  ", 3), ["//a:Server2", "//app:server", "//app:server_test"], "empty query: label order");
    assert!(search("nomatch", 10).is_empty());
    assert!(search("server", 0).is_empty());
}

#[test]
fn finish_normalises_and_dedups() {
    let mut first = summary("//a:x", "java_library", IndexSource::Query);
    first.srcs = vec!["a/Old.java".into()];
    let mut second = summary("//a:x", "java_library", IndexSource::Query);
    second.srcs = vec!["a/New.java".into()];
    let mut raw = summary("//b:y", "java_binary", IndexSource::Query);
    raw.label = "@@//b:y".into();
    raw.external = true;
    let mut idx = TargetIndex {
        targets: vec![first, raw, second],
        deps: BTreeMap::from([("@@//b:y".to_string(), vec!["@@//a:x".to_string()])]),
        ..TargetIndex::default()
    };
    idx.finish();
    assert_eq!(idx.targets.len(), 2);
    assert_eq!(idx.get("//a:x").unwrap().srcs, ["a/New.java"], "last duplicate wins");
    let y = idx.get("//b:y").unwrap();
    assert_eq!(y.label, "//b:y");
    assert!(!y.external);
    assert_eq!(idx.deps_of("//b:y"), ["//a:x"]);
    assert_eq!(idx.executables_for_file("a/New.java")[0].label, "//b:y");
}

#[test]
fn serde_round_trip_and_unfinished_lookups() {
    let idx = query_index();
    let json = serde_json::to_string(&idx).unwrap();
    assert!(json.contains("\"deps\""));
    assert!(!json.contains("by_label"), "maps are not serialised");
    let back: TargetIndex = serde_json::from_str(&json).unwrap();
    assert_eq!(back, idx);
    // Unfinished: every lookup still answers (maps built on the fly).
    assert_eq!(back.get("//py:tool").unwrap().main_file.as_deref(), Some("py/tool.py"));
    assert_eq!(back.targets_for_file("java/com/x/Lib.java")[0].label, "//java/com/x:lib");
    assert_eq!(back.executables_for_file("java/com/x/Lib.java").len(), 2);
    assert_eq!(back.packages(), idx.packages());
    assert_eq!(back.package("py").len(), 3);
    assert_eq!(back.search("tool", 5).len(), 2);
    let mut finished = back.clone();
    finished.finish();
    assert_eq!(finished, idx);
    assert_eq!(finished.get("//py:tool"), back.get("//py:tool"));

    // Older files without `deps` still load.
    let no_deps: TargetIndex = serde_json::from_str(r#"{"targets":[]}"#).unwrap();
    assert!(no_deps.targets.is_empty() && no_deps.deps.is_empty());
    let summary_json = serde_json::to_string(idx.get("//sh:check").unwrap()).unwrap();
    assert_eq!(serde_json::from_str::<TargetSummary>(&summary_json).unwrap(), *idx.get("//sh:check").unwrap());
}

/// `finish` for 50 000 targets ≤ 200 ms (DESIGN.md §2.4.10 W10); asserts 3× the budget, release only.
#[test]
#[ignore]
fn perf_finish_50k() {
    let mut targets = Vec::new();
    let mut deps = BTreeMap::new();
    for i in 0..50_000u32 {
        let pkg = format!("p{}/q{}", i % 500, i % 7);
        let mut t = summary(
            &format!("//{pkg}:t{i}"),
            if i % 10 == 0 { "java_test" } else { "java_library" },
            IndexSource::Query,
        );
        t.srcs = vec![format!("{pkg}/F{i}.java"), format!("{pkg}/G{i}.java")];
        if i > 0 {
            deps.insert(t.label.clone(), vec![format!("//p{}/q{}:t{}", (i - 1) % 500, (i - 1) % 7, i - 1)]);
        }
        targets.push(t);
    }
    let mut idx = TargetIndex { targets, deps, ..TargetIndex::default() };
    let start = std::time::Instant::now();
    idx.finish();
    let ms = start.elapsed().as_millis();
    println!("perf_finish_50k: {ms} ms");
    assert!(ms <= 600, "finish took {ms} ms");
    let start = std::time::Instant::now();
    for i in 0..1000 {
        let _ = idx.executables_for_file(&format!("p{}/q{}/F{i}.java", i % 500, i % 7));
    }
    let lookups = start.elapsed().as_millis();
    let start = std::time::Instant::now();
    for _ in 0..20 {
        let _ = idx.search("t12", 20);
    }
    let search = start.elapsed().as_millis() / 20;
    println!("perf_finish_50k: 1000 executables_for_file {lookups} ms; one search {search} ms");
    assert!(lookups <= 300 && search <= 150, "lookups {lookups} ms, search {search} ms");
}
