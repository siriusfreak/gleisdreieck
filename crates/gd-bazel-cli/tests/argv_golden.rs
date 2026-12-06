//! Golden argv of every builder (`tests/golden/argv.txt`; `UPDATE_GOLDEN=1` rewrites it). Each case is one line
//! `<case>: bazel <shell-quoted argv>`, plus `  pattern_file …` when the invocation carries a file to write first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bazel_cli::*;
use gd_core::BazelVersion;
use gd_core::golden::assert_golden;

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|x| (*x).to_string()).collect()
}

fn quote(a: &str) -> String {
    let plain = !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain { a.to_string() } else { format!("'{}'", a.replace('\'', r"'\''")) }
}

struct Out(String);

impl Out {
    fn case(&mut self, name: &str, inv: &Invocation) {
        validate(inv).unwrap_or_else(|e| panic!("{name}: {e}"));
        let argv: Vec<String> = inv.argv().iter().map(|a| quote(a)).collect();
        self.0.push_str(&format!("{name}: bazel {}\n", argv.join(" ")));
        if let Some((path, contents)) = &inv.pattern_file {
            let lines = contents.lines().count();
            let first = contents.lines().next().unwrap_or("");
            self.0.push_str(&format!("  pattern_file {path}: {lines} lines, first {first}\n"));
        }
    }
}

const ASPECT: &str = "//.bazelbsp/config:aspect.bzl%intellij_aspect";
const DATA: &str = "/data";

#[test]
fn golden_argv() {
    let plain = Common { tool_tag: "gleisdreieck:0.1.0".into(), ..Common::default() };
    let pv = Common {
        tool_tag: "gleisdreieck:0.1.0".into(),
        color: false,
        build_flags: s(&["--config=ci", "--build_tag_filters=-slow", "--remote_download_minimal"]),
        sync_flags: s(&["--define=ide=1"]),
        debug_flags: s(&["--compilation_mode=dbg"]),
        user_flags: s(&["--verbose_failures"]),
    };
    let run_window = Common { color: true, ..pv.clone() };
    let v8 = BazelVersion::new(8, 2, 0);
    let v6 = BazelVersion::new(6, 5, 0);
    let none = EffectiveOptions::default();
    let probe = EffectiveOptions {
        build_tag_filters: Some("-flaky,-manual_only".into()),
        remote_download_outputs: Some("minimal".into()),
    };
    let pf = || Targets::PatternFile(format!("{DATA}/targets-h.txt"));
    let mut o = Out(String::new());

    o.case("info", &info());
    o.case("options_probe/plain", &options_probe(&plain, &format!("{DATA}/bep-probe-h.json")));
    o.case("options_probe/project_view", &options_probe(&pv, &format!("{DATA}/bep-probe-h.json")));
    let bep = format!("{DATA}/bep-h-0.json");
    o.case("sync_build/plain", &sync_build(&plain, &none, &v8, ASPECT, &["intellij-info"], false, pf(), &bep).unwrap());
    o.case(
        "sync_build/probe_values",
        &sync_build(&plain, &probe, &v8, ASPECT, &["intellij-info"], false, pf(), &bep).unwrap(),
    );
    o.case(
        "sync_build/build_flags_win_over_probe",
        &sync_build(&pv, &probe, &v8, ASPECT, &["intellij-info", "intellij-build"], false, pf(), &bep).unwrap(),
    );
    o.case(
        "sync_build/manual_inline_subdir",
        &sync_build(
            &plain,
            &none,
            &v8,
            "//sub/.bazelbsp/config:aspect.bzl%intellij_aspect",
            &["intellij-info"],
            true,
            Targets::Inline(s(&["//sub/...", "-//sub/broken/..."])),
            &bep,
        )
        .unwrap(),
    );
    o.case(
        "sync_build/bazel6_minimal",
        &sync_build(&plain, &probe, &v6, ASPECT, &["intellij-info"], false, pf(), &bep).unwrap(),
    );
    let many: Vec<String> = (0..250).map(|i| format!("//pkg{i}:all")).collect();
    let (t, file) = Targets::spill(many, &format!("{DATA}/targets-h.txt"));
    o.case(
        "sync_build/spilled_250_targets",
        &sync_build(&plain, &none, &v8, ASPECT, &["intellij-info"], false, t, &bep).unwrap().with_pattern_file(file),
    );
    o.case("build/plugin", &build(&pv, pf(), &format!("{DATA}/bep-h-1.json"), false).unwrap());
    o.case("build/debug", &build(&pv, pf(), &format!("{DATA}/bep-h-1.json"), true).unwrap());
    o.case("build/inline_color", &build(&run_window, Targets::Inline(s(&["//a:b", "-//a:c"])), "", false).unwrap());
    let (t, file) = Targets::spill((0..201).map(|i| format!("//p:t{i}")).collect(), &format!("{DATA}/targets-h.txt"));
    o.case("build/spilled_201_targets", &build(&plain, t, &bep, false).unwrap().with_pattern_file(file));
    o.case("build/no_targets", &build(&plain, Targets::None, &bep, false).unwrap());
    o.case(
        "query/label_kind_noblock",
        &query(&format!("{DATA}/query-h.txt"), QueryOutput::LabelKind, false, true, &[]),
    );
    o.case("query/label_keep_going", &query(&format!("{DATA}/query-h.txt"), QueryOutput::Label, true, false, &[]));
    o.case("quick_sync_query", &quick_sync_query(&format!("{DATA}/query-h.txt")));
    o.case("cquery_files", &cquery_files(&pv, &format!("{DATA}/query-h.txt")));
    o.case("aquery_cpp_compile", &aquery_cpp_compile(&pv, &format!("{DATA}/query-h.txt")));
    o.case("mod_dump_repo_mapping/root", &mod_dump_repo_mapping(&[""]));
    o.case("mod_dump_repo_mapping/multi", &mod_dump_repo_mapping(&["", "rules_kotlin+"]));
    let repos = s(&["@@rules_python+", "@@rules_java+", "@mylib"]);
    o.case("mod_show_repo/text", &mod_show_repo(&repos, false));
    o.case("mod_show_repo/json", &mod_show_repo(&repos, true));
    o.case("mod_graph_json", &mod_graph_json());
    o.case("workspace_external_query", &workspace_external_query());
    o.case("run_label/gazelle", &run_label(&pv, "//:gazelle", &[]));
    o.case("run_label/args", &run_label(&run_window, "@@//tools:gen", &s(&["--out", "a b"])));
    o.0.push_str(&format!(
        "quick_sync_expression: {}\nquick_sync_expression/manual_subdir: {}\n",
        quick_sync_expression("\"//...\" - \"//broken/...\"", "", false),
        quick_sync_expression("\"//sub/...\"", "sub/", true)
    ));
    assert_golden("tests/golden/argv.txt", &o.0);
}
