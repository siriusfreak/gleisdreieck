//! Deterministic mutation tests (docs/DESIGN.md §6.1): every parser of this crate survives mutated real outputs
//! without panicking and with output bounded by its input (D12: a panic aborts the plugin instance and kills running
//! Bazel jobs).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bazel_cli::mod_out::{self, ShowRepo};
use gd_bazel_cli::query_out;
use gd_bazel_cli::*;
use gd_core::testutil::mutate;

fn data(rel: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{rel}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Every `Vec<String>`-ish output is bounded by the input size.
fn bounded(strings: impl IntoIterator<Item = usize>, input: &str) {
    let total: usize = strings.into_iter().sum();
    assert!(total <= input.len() + 64, "output {total} bytes for {} input bytes", input.len());
}

#[test]
fn info_and_semantics() {
    for (i, f) in [
        "recorded/bazel-8.2.0/ws-minimal/info.txt",
        "recorded/bazel-7.5.0/ws-minimal/info.txt",
        "recorded/bazel-9.3.3/ws-minimal/info.txt",
        "hand/semantics-8.2.0-flags.txt",
        "hand/semantics-9.3.3-types.txt",
        "hand/info-partial.txt",
    ]
    .iter()
    .enumerate()
    {
        let text = data(f);
        for m in mutate(&text, 100 + i as u64, 300) {
            if let Ok(info) = parse_info(&m) {
                bounded(
                    [&info.execution_root, &info.output_base, &info.workspace, &info.bazel_bin, &info.semantics.raw]
                        .map(String::len),
                    &m,
                );
                let _ = info.semantics.external_autoloads(info.release.as_ref());
            }
            let sem = StarlarkSemantics::parse(&m);
            for list in [&sem.autoload_externally, &sem.types_allowed_paths].into_iter().flatten() {
                bounded(list.iter().map(String::len), &m);
            }
            for v in [None, Some(gd_core::BazelVersion::new(8, 2, 0)), Some(gd_core::BazelVersion::new(9, 0, 0))] {
                let _ = (sem.bzlmod(v.as_ref()), sem.workspace(v.as_ref()));
                bounded(sem.external_autoloads(v.as_ref()).iter().map(String::len), &format!("{m}{}", "x".repeat(64)));
            }
            let _ = editor_version(None, Some(&m));
        }
    }
}

#[test]
fn query_lines() {
    for (i, f) in [
        "recorded/bazel-8.2.0/ws-multilang/query.ndjson",
        "recorded/bazel-7.5.0/ws-multilang/query.ndjson",
        "hand/query-types.ndjson",
        "hand/workspace_external.ndjson",
    ]
    .iter()
    .enumerate()
    {
        let text = data(f);
        for (j, line) in text.lines().enumerate() {
            for m in mutate(line, (i * 1000 + j) as u64, 25) {
                if let Ok(t) = query_out::parse_streamed_jsonproto_line(&m) {
                    assert!(t.attrs.len() <= m.len());
                    bounded([t.label.len(), t.location.as_deref().map_or(0, str::len)], &m);
                }
            }
        }
        for m in mutate(&text, 7_000 + i as u64, 40) {
            let names = query_out::workspace_ruleset_names(&m);
            assert!(names.len() <= m.lines().count());
        }
    }
}

#[test]
fn label_outputs() {
    for (i, f) in ["hand/label_kind.txt", "hand/labels.txt"].iter().enumerate() {
        let text = data(f);
        for m in mutate(&text, 200 + i as u64, 300) {
            let lk = query_out::parse_label_kind(&m);
            assert!(lk.len() <= m.lines().count());
            bounded(lk.iter().map(|(k, l)| k.len() + l.len()), &m);
            let ls = query_out::parse_labels(&m);
            assert!(ls.len() <= m.lines().count());
            bounded(ls.iter().map(String::len), &m);
        }
    }
}

#[test]
fn repo_mapping() {
    for (i, f) in [
        "recorded/bazel-8.2.0/ws-minimal/dump_repo_mapping-multi.txt",
        "recorded/bazel-8.2.0/ws-multilang/dump_repo_mapping.txt",
    ]
    .iter()
    .enumerate()
    {
        let text = data(f);
        for m in mutate(&text, 300 + i as u64, 300) {
            for requested in [0, 1, 3] {
                if let Ok(maps) = mod_out::parse_dump_repo_mapping(&m, requested) {
                    assert_eq!(maps.len(), requested);
                    bounded(maps.iter().flat_map(|mm| mm.iter().map(|(k, v)| k.len() + v.len())), &m);
                }
            }
        }
    }
}

fn repo_size(r: &ShowRepo) -> usize {
    match r {
        ShowRepo::Local { canonical, path } => canonical.len() + path.len(),
        ShowRepo::Http { canonical, urls, strip_prefix } => {
            canonical.len() + urls.iter().map(String::len).sum::<usize>() + strip_prefix.as_deref().map_or(0, str::len)
        }
        ShowRepo::Other { canonical, rule } => canonical.len() + rule.len(),
    }
}

#[test]
fn show_repo_text_and_json() {
    for (i, f) in [
        "recorded/bazel-8.2.0/ws-multilang/show_repo.txt",
        "recorded/bazel-8.2.0/ws-minimal/show_repo-all.txt",
        "recorded/bazel-9.3.3/ws-multilang/show_repo-all.txt",
        "hand/show_repo-hand.txt",
        "hand/show_repo-local-8.2.0.txt",
    ]
    .iter()
    .enumerate()
    {
        let text = data(f);
        for m in mutate(&text, 400 + i as u64, 300) {
            let rs = mod_out::parse_show_repo_text(&m);
            assert!(rs.len() <= m.lines().count());
            bounded(rs.iter().map(repo_size), &m);
        }
    }
    for (i, f) in
        ["recorded/bazel-9.3.3/ws-multilang/show_repo.ndjson", "hand/show_repo-hand.ndjson"].iter().enumerate()
    {
        let text = data(f);
        for m in mutate(&text, 500 + i as u64, 300) {
            let rs = mod_out::parse_show_repo_json(&m);
            assert!(rs.len() <= m.lines().count());
            bounded(rs.iter().map(repo_size), &m);
        }
    }
}

#[test]
fn mod_graph() {
    for (i, f) in [
        "recorded/bazel-8.2.0/ws-multilang/mod_graph.json",
        "recorded/bazel-7.5.0/ws-multilang/mod_graph.json",
        "hand/mod_graph-7.4.1-hand.json",
        "hand/mod_graph-local-override-8.2.0.json",
    ]
    .iter()
    .enumerate()
    {
        let text = data(f);
        for m in mutate(&text, 600 + i as u64, 200) {
            if let Ok((root, deps)) = mod_out::parse_mod_graph_direct_deps(&m) {
                bounded(
                    std::iter::once(root.len()).chain(
                        deps.iter()
                            .map(|d| d.name.len() + d.version.len() + d.apparent_name.as_deref().map_or(0, str::len)),
                    ),
                    &m,
                );
            }
        }
    }
}

#[test]
fn stderr_helpers_and_effective_options() {
    let stderr = "ERROR: In repo argument @@android_gmaven_r8: no such repo. Type 'bazel help mod' for syntax and help.\n\
                  ERROR: Skipping '//.bazelbsp/...': no targets found beneath '.bazelbsp'\n\
                  Another command (pid=67809) is running. Exiting immediately.\n";
    let cmd_line = "--enable_platform_specific_config --build_tag_filters=-slow --remote_download_minimal \
                    --remote_download_outputs toplevel --build_tag_filters -x --nobuild";
    for m in mutate(stderr, 700, 300) {
        if let Some(r) = mod_out::bad_repo_from_stderr(&m) {
            assert!(r.len() <= m.len());
        }
        for line in m.lines() {
            let _ = (is_expected_bazelbsp_skip(line, ""), is_busy_lock_line(line));
        }
    }
    for m in mutate(cmd_line, 701, 300) {
        let args: Vec<String> = m.split_whitespace().map(str::to_string).collect();
        let eff = parse_effective_options(&args);
        bounded([eff.build_tag_filters.map_or(0, |s| s.len()), eff.remote_download_outputs.map_or(0, |s| s.len())], &m);
    }
}

#[test]
fn builders_never_panic_on_odd_inputs() {
    let odd = ["", " ", "--", "-", "=", "--build_tag_filters", "--build_tag_filters=", "é😀", "\u{0}", "@@//:x"];
    let flags: Vec<String> = odd.iter().map(|s| (*s).to_string()).collect();
    let c = Common {
        tool_tag: "--tool_tag=".into(),
        color: true,
        build_flags: flags.clone(),
        sync_flags: flags.clone(),
        debug_flags: flags.clone(),
        user_flags: flags.clone(),
    };
    let eff = EffectiveOptions { build_tag_filters: Some(",".into()), remote_download_outputs: Some(String::new()) };
    for o in odd {
        let v = gd_core::BazelVersion::new(8, 2, 0);
        let inv = sync_build(&c, &eff, &v, o, &[o], true, Targets::Inline(flags.clone()), o).unwrap();
        assert!(validate(&inv).is_ok());
        let _ = build(&c, Targets::PatternFile(o.into()), o, true).unwrap();
        let _ = (options_probe(&c, o), cquery_files(&c, o), aquery_cpp_compile(&c, o), run_label(&c, o, &flags));
        let _ = (query(o, QueryOutput::Label, true, true, &flags), quick_sync_query(o), mod_dump_repo_mapping(&[o]));
        let _ = (quick_sync_expression(o, o, false), mod_show_repo(&flags, true), mod_show_repo_batches(&flags, false));
    }
}
