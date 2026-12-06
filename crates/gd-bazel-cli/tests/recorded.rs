//! Parsers and builders against outputs recorded from real Bazel 7.5.0 / 8.2.0 / 9.3.3 (`tests/data/recorded`, copies of
//! `fixtures/recorded`, WP12a) and real/hand samples (`tests/data/hand`). When the fixture tree is present, every
//! recording in it is swept as well.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bazel_cli::mod_out::{self, ModuleDep, ShowRepo};
use gd_bazel_cli::query_out::{self, AttrValue, TargetKindQ};
use gd_bazel_cli::*;
use gd_core::BazelVersion;
use std::path::{Path, PathBuf};

fn data(rel: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|x| (*x).to_string()).collect()
}

fn local(c: &str, p: &str) -> ShowRepo {
    ShowRepo::Local { canonical: c.into(), path: p.into() }
}

fn http(c: &str, urls: &[&str], strip: Option<&str>) -> ShowRepo {
    ShowRepo::Http { canonical: c.into(), urls: s(urls), strip_prefix: strip.map(str::to_string) }
}

fn other(c: &str, rule: &str) -> ShowRepo {
    ShowRepo::Other { canonical: c.into(), rule: rule.into() }
}

// ------------------------------------------------------------------------------------------------ query output

#[test]
fn quick_sync_ndjson_all_versions() {
    for dir in ["bazel-8.2.0/ws-minimal", "bazel-8.2.0/ws-multilang", "bazel-7.5.0/ws-multilang"] {
        let text = data(&format!("recorded/{dir}/query.ndjson"));
        let targets: Vec<_> = text.lines().map(|l| query_out::parse_streamed_jsonproto_line(l).unwrap()).collect();
        assert_eq!(targets.len(), text.lines().count(), "{dir}");
        for t in &targets {
            assert_eq!(t.kind, TargetKindQ::Rule, "{dir}");
            assert!(t.label.starts_with("@@"), "{dir}: {}", t.label);
            assert!(t.rule_class.as_deref().is_some_and(|c| !c.is_empty()));
            assert!(t.location.as_deref().is_some_and(|l| l.starts_with("$WORKSPACE/")), "absolute location kept");
            assert!(!t.attrs.keys().any(|k| k.starts_with('$')), "$rule_implementation_hash dropped");
            assert!(matches!(t.attrs.get("name"), Some(AttrValue::Str(_))));
        }
    }
}

#[test]
fn quick_sync_ndjson_exact_target() {
    let text = data("recorded/bazel-8.2.0/ws-multilang/query.ndjson");
    let t = query_out::parse_streamed_jsonproto_line(text.lines().next().unwrap()).unwrap();
    assert_eq!(t.label, "@@//cpp:binary");
    assert_eq!(t.rule_class.as_deref(), Some("cc_binary"));
    assert_eq!(t.location.as_deref(), Some("$WORKSPACE/cpp/BUILD:6:10"));
    assert_eq!(t.attrs.len(), 4);
    assert_eq!(t.attrs["deps"], AttrValue::Labels(s(&["@@//cpp:library", "@@rules_cc+//:link_extra_lib"])));
    assert_eq!(t.attrs["srcs"], AttrValue::Labels(s(&["@@//cpp:main.cpp"])));
    assert_eq!(t.attrs["name"], AttrValue::Str("binary".into()));
    assert_eq!(t.attrs["generator_name"], AttrValue::Str("binary".into()));
    // Bazel 7.5 spells canonical repos with `~`.
    let t7 = data("recorded/bazel-7.5.0/ws-multilang/query.ndjson");
    assert!(t7.lines().filter_map(|l| query_out::parse_streamed_jsonproto_line(l).ok()).any(|t| {
        t.attrs.values().any(|v| matches!(v, AttrValue::Labels(ls) if ls.iter().any(|l| l.contains('~'))))
    }));
    // serde round trip of the public type.
    let json = serde_json::to_string(&t).unwrap();
    assert_eq!(serde_json::from_str::<query_out::QueryTarget>(&json).unwrap(), t);
}

#[test]
fn query_attribute_types_and_file_targets() {
    let text = data("hand/query-types.ndjson");
    let ts: Vec<_> = text.lines().map(|l| query_out::parse_streamed_jsonproto_line(l).unwrap()).collect();
    let by = |label: &str| ts.iter().find(|t| t.label == label).unwrap_or_else(|| panic!("{label}"));
    let src = by("//extra:BUILD.bazel");
    assert_eq!(src.kind, TargetKindQ::SourceFile);
    assert_eq!((src.rule_class.as_deref(), src.attrs.len()), (None, 0));
    assert_eq!(src.location.as_deref(), Some("$WORKSPACE/extra/BUILD.bazel:1:1"));
    let gen_file = by("//extra:g.txt");
    assert_eq!(gen_file.kind, TargetKindQ::GeneratedFile);
    let g = by("//extra:g");
    assert_eq!(g.attrs["testonly"], AttrValue::Bool(true));
    assert_eq!(g.attrs["local"], AttrValue::Bool(false));
    assert_eq!(g.attrs["tags"], AttrValue::Strings(s(&["a", "b"])));
    assert_eq!(g.attrs["outs"], AttrValue::Labels(s(&["//extra:g.txt"])));
    assert_eq!(g.attrs["cmd"], AttrValue::Str("echo hi > $@".into()));
    let c = by("//extra:c");
    assert_eq!(c.attrs["values"], AttrValue::Other, "STRING_DICT");
    // select() is flattened by `query`.
    assert_eq!(by("//extra:s").attrs["srcs"], AttrValue::Labels(s(&["//extra:g", "//extra:BUILD.bazel"])));
    let sharded = by("//tests:sharded_test");
    assert_eq!(sharded.attrs["shard_count"], AttrValue::Int(2));
    assert_eq!(sharded.attrs["cases"], AttrValue::Strings(s(&["a", "b", "c", "d"])));
    assert_eq!(by("//tests:flaky_test").attrs["flaky"], AttrValue::Bool(true));
    assert_eq!(by("@@//extra:g").attrs["testonly"], AttrValue::Bool(true), "--consistent_labels variant");
}

#[test]
fn query_line_shapes_and_errors() {
    let bool_from_int = r#"{"type":"RULE","rule":{"name":"//a:b","ruleClass":"x","attribute":[
        {"name":"flag","type":"BOOLEAN","intValue":1},{"name":"t","type":"TRISTATE","intValue":-1},
        {"name":"l","type":"LABEL"},{"name":"ll","type":"LABEL_LIST"},{"name":"","type":"STRING","stringValue":"x"},
        {"type":"STRING","stringValue":"nameless"},{"name":"n","type":"NODEP_LABEL","stringValue":"//n:n"}]}}"#
        .replace('\n', "");
    let t = query_out::parse_streamed_jsonproto_line(&bool_from_int).unwrap();
    assert_eq!(t.attrs["flag"], AttrValue::Bool(true));
    assert_eq!(t.attrs["t"], AttrValue::Int(-1));
    assert_eq!(t.attrs["l"], AttrValue::Str(String::new()));
    assert_eq!(t.attrs["ll"], AttrValue::Labels(vec![]));
    assert_eq!(t.attrs["n"], AttrValue::Str("//n:n".into()));
    assert_eq!(t.attrs.len(), 5, "nameless attributes skipped");
    assert_eq!(t.location, None);
    let pg = r#"{"type":"PACKAGE_GROUP","packageGroup":{"name":"//p:g","containedPackage":["//p"]}}"#;
    assert_eq!(query_out::parse_streamed_jsonproto_line(pg).unwrap().kind, TargetKindQ::PackageGroup);
    let env = r#"{"type":"ENVIRONMENT_GROUP","environmentGroup":{"name":"//e:g"}}"#;
    assert_eq!(query_out::parse_streamed_jsonproto_line(env).unwrap().kind, TargetKindQ::Other);
    for bad in [
        "",
        "   ",
        "{",
        "[]",
        "null",
        r#"{"rule":{"name":"//a:b"}}"#,
        r#"{"type":"RULE"}"#,
        r#"{"type":"RULE","sourceFile":{"name":"//a:b"}}"#,
        r#"{"type":"RULE","rule":{"ruleClass":"x"}}"#,
        r#"{"type":"RULE","rule":{"name":""}}"#,
        r#"{"type":"RULE","rule":{"name":"//a:b","attribute":[{"name":"x","type":"INTEGER","intValue":"7"}]}}"#,
    ] {
        assert!(matches!(query_out::parse_streamed_jsonproto_line(bad), Err(CliError::Parse(_))), "{bad:?}");
    }
}

#[test]
fn label_kind_and_labels() {
    let lk = query_out::parse_label_kind(&data("hand/label_kind.txt"));
    assert_eq!(lk.len(), 14);
    assert_eq!(lk[0], ("source file".to_string(), "@@//extra:BUILD.bazel".to_string()));
    assert!(lk.contains(&("genrule rule".to_string(), "@@//extra:g".to_string())));
    assert!(lk.contains(&("generated file".to_string(), "@@//extra:g.txt".to_string())));
    assert!(lk.contains(&("alias rule".to_string(), "@@bazel_tools//tools/sh:toolchain_type".to_string())));
    let mixed = "Loading: 0 packages\ngenrule rule //a:b\nsource file //a:has space.txt\n\nrule\n  java_library rule @r//x:y  \n";
    assert_eq!(
        query_out::parse_label_kind(mixed),
        vec![
            ("genrule rule".to_string(), "//a:b".to_string()),
            ("source file".to_string(), "//a:has space.txt".to_string()),
            ("java_library rule".to_string(), "@r//x:y".to_string()),
        ]
    );
    let labels = query_out::parse_labels(&data("hand/labels.txt"));
    assert_eq!(labels.len(), 8);
    assert_eq!(labels[0], "//extra:BUILD.bazel");
    assert_eq!(labels[7], "@bazel_tools//tools/sh:toolchain_type");
    assert_eq!(query_out::parse_labels("INFO: x\r\n//a:b\r\n\n  @@r//:c \nnot a label"), s(&["//a:b", "@@r//:c"]));
}

#[test]
fn workspace_ruleset_names_real_sample() {
    // HG filter: git_repository, or http_archive not created by a non-http_archive macro (`maybe`,
    // `protobuf_deps`, `my_macro` are other macros).
    assert_eq!(
        query_out::workspace_ruleset_names(&data("hand/workspace_external.ndjson")),
        s(&["rules_bar", "rules_foo"])
    );
    let wrapper = r#"{"type":"RULE","rule":{"name":"//external:w","ruleClass":"http_archive","attribute":[{"name":"generator_function","type":"STRING","stringValue":"my_http_archive"},{"name":"name","type":"STRING","stringValue":"w"}]}}"#;
    let no_gen = r#"{"type":"RULE","rule":{"name":"//external:n","ruleClass":"new_git_repository","attribute":[{"name":"name","type":"STRING","stringValue":"n"}]}}"#;
    assert_eq!(query_out::workspace_ruleset_names(&format!("{wrapper}\ngarbage\n\n{no_gen}\n")), s(&["w", "n"]));
}

// ------------------------------------------------------------------------------------------------ bazel mod

#[test]
fn dump_repo_mapping_recorded() {
    let one =
        mod_out::parse_dump_repo_mapping(&data("recorded/bazel-8.2.0/ws-minimal/dump_repo_mapping.txt"), 1).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].get("").map(String::as_str), Some(""));
    assert_eq!(one[0].get("ws_minimal").map(String::as_str), Some(""));
    assert_eq!(one[0].get("bazel_tools").map(String::as_str), Some("bazel_tools"));
    // `mod dump_repo_mapping "" bazel_tools local_config_platform` → zip with the request.
    let multi =
        mod_out::parse_dump_repo_mapping(&data("recorded/bazel-8.2.0/ws-minimal/dump_repo_mapping-multi.txt"), 3)
            .unwrap();
    assert_eq!(multi[0], one[0]);
    assert_eq!(multi[1].get("rules_java").map(String::as_str), Some("rules_java+"));
    assert_eq!(multi[1].get("com_google_protobuf").map(String::as_str), Some("protobuf+"));
    assert_eq!(multi[2].len(), 3);
    let ml =
        mod_out::parse_dump_repo_mapping(&data("recorded/bazel-8.2.0/ws-multilang/dump_repo_mapping.txt"), 1).unwrap();
    assert_eq!(ml[0].get("rules_kotlin").map(String::as_str), Some("rules_kotlin+"));
    let ml7 =
        mod_out::parse_dump_repo_mapping(&data("recorded/bazel-7.5.0/ws-multilang/dump_repo_mapping-multi.txt"), 4)
            .unwrap();
    assert!(ml7[0].values().any(|c| c.ends_with('~')), "7.5 canonical names end with ~");
}

#[test]
fn dump_repo_mapping_errors() {
    assert_eq!(mod_out::parse_dump_repo_mapping("", 0).unwrap(), vec![]);
    assert_eq!(mod_out::parse_dump_repo_mapping("\n{\"a\":\"b\"}\r\n\n", 1).unwrap().len(), 1);
    assert!(mod_out::parse_dump_repo_mapping("{\"a\":\"b\"}\n", 2).is_err(), "too few lines");
    assert!(mod_out::parse_dump_repo_mapping("{}\n{}\n", 1).is_err(), "too many lines");
    assert!(mod_out::parse_dump_repo_mapping("{\"a\":1}\n", 1).is_err(), "non-string value");
    assert!(mod_out::parse_dump_repo_mapping("[\"a\"]\n", 1).is_err());
    assert!(mod_out::parse_dump_repo_mapping("ERROR: x\n", 1).is_err());
}

#[test]
fn show_repo_text_recorded() {
    let minimal = mod_out::parse_show_repo_text(&data("recorded/bazel-8.2.0/ws-minimal/show_repo-all.txt"));
    assert_eq!(
        minimal,
        vec![
            local("bazel_tools", "$OUTPUT_USER_ROOT/install/55c7f07a5faee0ad203bf30ee6ff4fe1/embedded_tools"),
            other("local_config_platform", "local_config_platform"),
        ]
    );
    let ml = mod_out::parse_show_repo_text(&data("recorded/bazel-8.2.0/ws-multilang/show_repo.txt"));
    assert_eq!(ml.len(), 5);
    assert_eq!(
        ml[0],
        http(
            "rules_java+",
            &["https://github.com/bazelbuild/rules_java/releases/download/8.11.0/rules_java-8.11.0.tar.gz"],
            None
        )
    );
    assert_eq!(
        ml[2],
        http(
            "rules_python+",
            &["https://github.com/bazel-contrib/rules_python/releases/download/1.4.1/rules_python-1.4.1.tar.gz"],
            Some("rules_python-1.4.1")
        )
    );
    assert_eq!(
        ml.iter().map(ShowRepo::canonical).collect::<Vec<_>>(),
        s(&["rules_java+", "rules_kotlin+", "rules_python+", "rules_go+", "rules_cc+"])
    );
    let ml7 = mod_out::parse_show_repo_text(&data("recorded/bazel-7.5.0/ws-multilang/show_repo.txt"));
    assert_eq!(ml7.len(), 5);
    assert!(ml7.iter().all(|r| matches!(r, ShowRepo::Http { canonical, .. } if canonical.ends_with('~'))));
    // Bazel 9 text: builtin stanza, extension repos.
    let b9 = mod_out::parse_show_repo_text(&data("recorded/bazel-9.3.3/ws-minimal/show_repo-all.txt"));
    assert_eq!(
        b9,
        vec![local("bazel_tools", "$OUTPUT_USER_ROOT/install/25b359c75a0031ec25335ab093dbd48b/embedded_tools")]
    );
    let ml9 = mod_out::parse_show_repo_text(&data("recorded/bazel-9.3.3/ws-multilang/show_repo-all.txt"));
    assert_eq!(ml9.len(), 11);
    assert!(ml9.contains(&other("rules_jvm_external++maven+maven", "coursier_fetch")));
    assert!(ml9.contains(&other("rules_python++pip+pip", "hub_repository")));
    assert!(matches!(&ml9[0], ShowRepo::Local { canonical, .. } if canonical == "bazel_tools"));
}

#[test]
fn show_repo_text_local_override_and_hand_cases() {
    assert_eq!(
        mod_out::parse_show_repo_text(&data("hand/show_repo-local-8.2.0.txt")),
        vec![
            local("mylib+", "third_party/mylib"),
            local("bazel_tools", "$OUTPUT_USER_ROOT/install/55c7f07a5faee0ad203bf30ee6ff4fe1/embedded_tools"),
        ]
    );
    assert_eq!(
        mod_out::parse_show_repo_text(&data("hand/show_repo-hand.txt")),
        vec![
            other("my_git_repo", "git_repository"),
            http(
                "proto_dep+",
                &[
                    "https://github.com/protocolbuffers/protobuf/releases/download/v27.1/protobuf-27.1.zip",
                    "https://mirror.example.com/protobuf-27.1.zip",
                    "https://example.com/mirror/v27.1.zip",
                ],
                Some("protobuf-27.1")
            ),
            local("vendored", "/opt/vendored \"libs\""),
        ]
    );
    // A local_repository without `path` is not a local repo.
    let no_path = "## @@x:\nlocal_repository(\n  name = \"x\",\n)\n";
    assert_eq!(mod_out::parse_show_repo_text(no_path), vec![other("x", "local_repository")]);
    // No name attribute: the header gives the canonical name.
    let no_name = "## @@y:\nsome_rule(\n  path = \"p\",\n)\n";
    assert_eq!(mod_out::parse_show_repo_text(no_name), vec![other("y", "some_rule")]);
    assert_eq!(mod_out::parse_show_repo_text(""), vec![]);
    assert_eq!(mod_out::parse_show_repo_text("garbage\nlocal_repository(\n  name = \"z\",\n)\n"), vec![]);
}

#[test]
fn show_repo_json_recorded_and_hand() {
    let rs = mod_out::parse_show_repo_json(&data("recorded/bazel-9.3.3/ws-multilang/show_repo.ndjson"));
    assert_eq!(rs.len(), 5);
    assert_eq!(
        rs[0],
        http(
            "rules_java+",
            &["https://github.com/bazelbuild/rules_java/releases/download/9.1.0/rules_java-9.1.0.tar.gz"],
            None
        )
    );
    assert!(rs.iter().any(|r| matches!(r, ShowRepo::Http { canonical, strip_prefix: Some(p), .. }
        if canonical == "rules_python+" && p.starts_with("rules_python-"))));
    assert_eq!(
        mod_out::parse_show_repo_json(&data("hand/show_repo-hand.ndjson")),
        vec![
            local("sub+", "modules/sub"),
            other("nopath+", "local_repository"),
            http("mirror+", &["https://example.com/single.zip"], Some("single-1.0")),
        ]
    );
    // HG: blank lines with both NDJSON line endings are accepted.
    let crlf = "{\"canonicalName\":\"b+\",\"repoRuleName\":\"local_repository\",\"attribute\":[{\"name\":\"path\",\"stringValue\":\"a\"},{\"name\":\"path\",\"stringValue\":\"sub\"}]}\n\r\n\n";
    assert_eq!(mod_out::parse_show_repo_json(crlf), vec![local("b+", "sub")], "last `path` wins (HG)");
    assert_eq!(mod_out::parse_show_repo_json(""), vec![]);
}

#[test]
fn mod_graph_direct_deps() {
    let (root, deps) =
        mod_out::parse_mod_graph_direct_deps(&data("recorded/bazel-8.2.0/ws-minimal/mod_graph.json")).unwrap();
    assert_eq!((root.as_str(), deps.len()), ("ws_minimal", 0));
    let (root, deps) =
        mod_out::parse_mod_graph_direct_deps(&data("recorded/bazel-8.2.0/ws-multilang/mod_graph.json")).unwrap();
    assert_eq!(root, "ws_multilang");
    let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
    for expected in ["googletest", "rules_java", "rules_kotlin", "rules_python", "rules_go", "rules_cc"] {
        assert!(names.contains(&expected), "{expected} in {names:?}");
    }
    assert!(!names.contains(&"abseil-cpp"), "transitive deps are not direct deps");
    assert!(deps.iter().all(|d| d.apparent_name.is_some()));
    let g = deps.iter().find(|d| d.name == "googletest").unwrap();
    assert_eq!(
        g,
        &ModuleDep { name: "googletest".into(), apparent_name: Some("googletest".into()), version: "1.17.0".into() }
    );
    let (_, deps7) =
        mod_out::parse_mod_graph_direct_deps(&data("recorded/bazel-7.5.0/ws-multilang/mod_graph.json")).unwrap();
    assert_eq!(deps7.len(), deps.len(), "same direct deps on 7.5.0 (apparentName present since 7.5)");
    let (root, local) =
        mod_out::parse_mod_graph_direct_deps(&data("hand/mod_graph-local-override-8.2.0.json")).unwrap();
    assert_eq!(root, "ws2");
    assert_eq!(
        local,
        vec![ModuleDep { name: "mylib".into(), apparent_name: Some("mylib".into()), version: "1.0".into() }]
    );
}

#[test]
fn mod_graph_without_apparent_name() {
    let (root, deps) = mod_out::parse_mod_graph_direct_deps(&data("hand/mod_graph-7.4.1-hand.json")).unwrap();
    assert_eq!(root, "proj");
    assert_eq!(
        deps,
        vec![
            ModuleDep { name: "rules_kotlin".into(), apparent_name: None, version: "1.9.6".into() },
            ModuleDep { name: "local_thing".into(), apparent_name: None, version: "_".into() },
        ]
    );
    assert_eq!(mod_out::parse_mod_graph_direct_deps("{}").unwrap(), (String::new(), vec![]));
    assert!(mod_out::parse_mod_graph_direct_deps("").is_err());
    assert!(mod_out::parse_mod_graph_direct_deps("{\"name\": \"x\", \"dependencies\": [").is_err());
    assert!(mod_out::parse_mod_graph_direct_deps("{\"dependencies\": {}}").is_err());
}

#[test]
fn bad_repo_from_stderr() {
    // Recorded: bazel-7.5.0/ws-minimal/transcripts/09-mod.json.
    let real = "Computing main repo mapping:\nERROR: In repo argument @@android_gmaven_r8: no such repo. Type 'bazel help mod' for syntax and help.\n";
    assert_eq!(mod_out::bad_repo_from_stderr(real).as_deref(), Some("@@android_gmaven_r8"));
    let missing = "ERROR: In repo argument maven: Module maven does not exist in the dependency graph.(Note that unused \
                   modules cannot be used here). Type 'bazel help mod' for syntax and help.";
    assert_eq!(mod_out::bad_repo_from_stderr(missing).as_deref(), Some("maven"));
    let invisible = "ERROR: In repo argument @foo: No repo visible as '@foo' from @@ repository (main repository).";
    assert_eq!(mod_out::bad_repo_from_stderr(invisible).as_deref(), Some("@foo"));
    assert_eq!(mod_out::bad_repo_from_stderr("ERROR: some unrelated bazel error"), None);
    assert_eq!(
        mod_out::bad_repo_from_stderr(
            "ERROR: In repo argument @rules_python+: invalid argument '@rules_python+': invalid user-provided repo name"
        ),
        None
    );
}

// ------------------------------------------------------------------------------------------------ info

#[test]
fn info_recorded_semantics_files_match_info() {
    for dir in ["bazel-8.2.0/ws-minimal", "bazel-7.5.0/ws-minimal", "bazel-9.3.3/ws-minimal"] {
        let info = parse_info(&data(&format!("recorded/{dir}/info.txt"))).unwrap();
        let sem = StarlarkSemantics::parse(&data(&format!("recorded/{dir}/semantics.txt")));
        assert_eq!(info.semantics, sem, "{dir}");
        let ver = dir.strip_prefix("bazel-").and_then(|d| d.split('/').next()).unwrap();
        assert_eq!(info.release, BazelVersion::parse(ver), "{dir}");
        assert_eq!(unsupported_version_message(info.release.as_ref().unwrap()), None);
    }
    let ml = parse_info(&data("recorded/bazel-8.2.0/ws-multilang/info.txt")).unwrap();
    assert_eq!(ml.workspace, "$WORKSPACE");
}

// ------------------------------------------------------------------------------------------------ argv = recorded argv

/// Rebuilds every recorded plugin command (the full-sync sequence of §4.2.2 and the plugin builds) with our builders.
/// Test/run commands belong to gd-runtest and are skipped. `mod show_repo` names are sorted by our builder.
fn check_argv_file(dir: &str, text: &str) -> usize {
    let ver = BazelVersion::parse(dir.trim_start_matches("bazel-").split('/').next().unwrap()).unwrap();
    let c = Common { tool_tag: "gleisdreieck:0.1.0".into(), ..Common::default() };
    let transcripts: Vec<serde_json::Value> = serde_json::from_str(text).unwrap();
    let mut checked = 0;
    for t in &transcripts {
        let argv: Vec<String> = serde_json::from_value(t["argv"].clone()).unwrap();
        let arg = |i: usize| argv.get(i).map(String::as_str).unwrap_or("");
        let value_of = |flag: &str| argv.iter().find_map(|a| a.strip_prefix(flag)).unwrap_or("").to_string();
        let ours: Vec<String> = match (arg(0), arg(1)) {
            ("info", _) => info().argv(),
            ("query", q) if q.starts_with("--query_file=") => quick_sync_query(&value_of("--query_file=")).argv(),
            ("mod", "dump_repo_mapping") => {
                let repos: Vec<&str> = argv.iter().skip(2).map(String::as_str).collect();
                mod_dump_repo_mapping(&repos).argv()
            }
            ("mod", "graph") => mod_graph_json().argv(),
            ("mod", "show_repo") => {
                let json = arg(2) == "--output=streamed_jsonproto";
                let names: Vec<String> = argv.iter().skip(if json { 3 } else { 2 }).cloned().collect();
                let mut expected = argv.clone();
                expected.truncate(if json { 3 } else { 2 });
                let mut sorted = names.clone();
                sorted.sort();
                expected.extend(sorted);
                assert_eq!(mod_show_repo(&names, json).argv(), expected, "{dir} {}", t["file"]);
                checked += 1;
                continue;
            }
            ("build", _) if argv.iter().any(|a| a == "--nobuild") => {
                options_probe(&c, &value_of("--build_event_json_file=")).argv()
            }
            ("build", _) if argv.iter().any(|a| a.starts_with("--aspects=")) => {
                let groups_value = value_of("--output_groups=");
                let groups: Vec<&str> = groups_value.split(',').collect();
                sync_build(
                    &c,
                    &EffectiveOptions::default(),
                    &ver,
                    &value_of("--aspects="),
                    &groups,
                    argv.iter().any(|a| a == "--build_manual_tests"),
                    Targets::PatternFile(value_of("--target_pattern_file=")),
                    &value_of("--build_event_json_file="),
                )
                .unwrap()
                .argv()
            }
            ("build", _) => {
                let bep_pos =
                    argv.iter().position(|a| a == "--build_event_json_file_upload_mode=wait_for_upload_complete");
                let targets: Vec<String> =
                    argv.iter().skip(bep_pos.unwrap() + 1).filter(|a| *a != "--").cloned().collect();
                let mut built =
                    build(&c, Targets::Inline(targets.clone()), &value_of("--build_event_json_file="), false)
                        .unwrap()
                        .argv();
                // The recorder writes `--` only when an exclude follows; we always separate inline targets.
                if !argv.iter().any(|a| a == "--") {
                    built.retain(|a| a != "--");
                }
                built
            }
            _ => continue,
        };
        assert_eq!(ours, argv, "{dir} {}", t["file"]);
        checked += 1;
    }
    checked
}

#[test]
fn builders_reproduce_recorded_argv() {
    for dir in [
        "bazel-7.5.0/ws-minimal",
        "bazel-7.5.0/ws-multilang",
        "bazel-8.2.0/ws-minimal",
        "bazel-8.2.0/ws-multilang",
        "bazel-9.3.3/ws-minimal",
        "bazel-9.3.3/ws-multilang",
    ] {
        let n = check_argv_file(dir, &data(&format!("recorded/{dir}/argv.json")));
        assert!(n >= 8, "{dir}: only {n} commands checked");
    }
}

// ------------------------------------------------------------------------------------------------ fixture sweep

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/recorded")
}

/// Every recording in `fixtures/recorded` (if present): info, semantics, query NDJSON, repo mappings, show_repo,
/// mod graph, and the argv of every transcript.
#[test]
fn sweep_fixture_recordings_when_present() {
    let root = fixture_root();
    let Ok(versions) = std::fs::read_dir(&root) else {
        eprintln!("fixtures/recorded not present; sweep skipped");
        return;
    };
    let mut dirs = 0;
    for ver in versions.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("bazel-")) {
        for ws in std::fs::read_dir(ver.path()).unwrap().flatten() {
            let dir = ws.path();
            let name = format!("{}/{}", ver.file_name().to_string_lossy(), ws.file_name().to_string_lossy());
            let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
            if let Some(info) = read("info.txt") {
                let i = parse_info(&info).unwrap_or_else(|e| panic!("{name}: {e}"));
                assert!(i.release.is_some(), "{name}");
                if let Some(sem) = read("semantics.txt") {
                    assert_eq!(StarlarkSemantics::parse(&sem), i.semantics, "{name}");
                }
            }
            if let Some(q) = read("query.ndjson") {
                for line in q.lines() {
                    query_out::parse_streamed_jsonproto_line(line).unwrap_or_else(|e| panic!("{name}: {e}: {line}"));
                }
            }
            if let Some(m) = read("dump_repo_mapping.txt") {
                mod_out::parse_dump_repo_mapping(&m, 1).unwrap_or_else(|e| panic!("{name}: {e}"));
            }
            if let Some(m) = read("dump_repo_mapping-multi.txt") {
                let n = m.lines().filter(|l| !l.trim().is_empty()).count();
                assert!(n >= 2, "{name}");
                mod_out::parse_dump_repo_mapping(&m, n).unwrap_or_else(|e| panic!("{name}: {e}"));
            }
            for f in ["show_repo.txt", "show_repo-all.txt"] {
                if let Some(t) = read(f) {
                    let stanzas = t.lines().filter(|l| l.starts_with("## ")).count();
                    assert_eq!(mod_out::parse_show_repo_text(&t).len(), stanzas, "{name}/{f}");
                }
            }
            for f in ["show_repo.ndjson", "show_repo-all.ndjson"] {
                if let Some(t) = read(f) {
                    assert_eq!(mod_out::parse_show_repo_json(&t).len(), t.lines().count(), "{name}/{f}");
                }
            }
            if let Some(g) = read("mod_graph.json") {
                mod_out::parse_mod_graph_direct_deps(&g).unwrap_or_else(|e| panic!("{name}: {e}"));
            }
            let mut transcripts = Vec::new();
            if let Ok(entries) = std::fs::read_dir(dir.join("transcripts")) {
                let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                files.sort();
                for f in files {
                    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
                    transcripts
                        .push(serde_json::json!({"file": f.file_name().unwrap().to_string_lossy(), "argv": v["argv"]}));
                }
            }
            if !transcripts.is_empty() {
                let n = check_argv_file(&name, &serde_json::to_string(&transcripts).unwrap());
                assert!(n >= 8, "{name}: {n}");
            }
            dirs += 1;
        }
    }
    eprintln!("swept {dirs} recording directories");
}
