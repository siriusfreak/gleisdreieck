//! WP8b re-run against the WP12a recordings (`fixtures/recorded/bazel-<ver>/<ws>/`): every recorded info parses, and
//! the S8/S8b pipeline (BEP roots → `parse_json` → `reduce` → `TargetGraph` → `imported` → `index_from_graph` merged
//! over the quick-sync query index) gives the expected project. Skipped (with a note) when the recording is absent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_sync::graph::{Roots, TargetGraph};
use gd_sync::info::parse_json;
use gd_sync::paths::PathResolver;
use gd_sync::reduce::reduce;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn recorded() -> Option<PathBuf> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/recorded");
    if p.is_dir() {
        Some(p)
    } else {
        eprintln!("note: {} absent, recorded-fixture tests skipped", p.display());
        None
    }
}

fn info_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> =
        rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    v.sort();
    v
}

/// The recordings use placeholders (`$WORKSPACE`, `$EXEC_ROOT`, `$OUTPUT_BASE`); infos only hold relative paths.
fn resolver() -> PathResolver {
    PathResolver {
        workspace_root: "/ws".into(),
        exec_root: "/ob/execroot/_main".into(),
        output_base: "/ob".into(),
        local_repos: Default::default(),
    }
}

#[test]
fn every_recorded_info_parses() {
    let Some(root) = recorded() else { return };
    let mut total = 0usize;
    for ver in ["bazel-7.5.0", "bazel-8.2.0", "bazel-9.3.3"] {
        for ws in ["ws-minimal", "ws-multilang"] {
            for f in info_files(&root.join(ver).join(ws).join("infos")) {
                let text = std::fs::read_to_string(&f).unwrap();
                let info = parse_json(&text).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
                let s = reduce(&info, &resolver());
                assert_eq!(s.label.starts_with("//"), !s.external, "{}", f.display());
                total += 1;
            }
        }
    }
    assert!(total >= 140, "only {total} recorded infos");
}

struct Synced {
    graph: TargetGraph,
    bep_roots: Vec<String>,
    bep_info_files: usize,
    index: gd_index::TargetIndex,
}

fn sync(dir: &Path, depth: i32) -> Option<Synced> {
    let infos = info_files(&dir.join("infos"));
    if infos.is_empty() {
        return None;
    }
    let bep = std::fs::read_to_string(dir.join("bep-sync.json")).unwrap();
    let mut model = gd_bep::BepModel::new();
    for e in gd_bep::BepReader::new().feed_full_text(&bep) {
        model.apply(&e);
    }
    let bep_roots = model.root_labels();
    let bep_info_files = model.output_group_files("intellij-info").len();
    let summaries =
        infos.iter().map(|f| reduce(&parse_json(&std::fs::read_to_string(f).unwrap()).unwrap(), &resolver())).collect();
    let graph = TargetGraph::new(summaries, Roots::Bep(bep_roots.clone()));
    let imported = graph.imported(depth);
    let ws = dir.to_path_buf();
    let aspect_index = gd_sync::index_from_graph(&graph, &imported, &|pkg: &str| {
        // gd-cli style: the real file name from the fixture workspace
        let base = ws.join("../../../").join(dir.file_name()?).join(pkg);
        ["BUILD.bazel", "BUILD"]
            .into_iter()
            .find(|n| base.join(n).is_file())
            .map(|n| if pkg.is_empty() { n.to_string() } else { format!("{pkg}/{n}") })
    });
    let query: Vec<gd_bazel_cli::query_out::QueryTarget> = std::fs::read_to_string(dir.join("query.ndjson"))
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| gd_bazel_cli::query_out::parse_streamed_jsonproto_line(l).unwrap())
        .collect();
    let mut index = gd_index::TargetIndex::from_query(&query, "$WORKSPACE");
    let query_labels: BTreeSet<String> = index.targets.iter().map(|t| t.label.clone()).collect();
    index.merge(aspect_index);
    for l in &query_labels {
        assert!(index.get(l).is_some(), "{l} lost in the merge");
    }
    Some(Synced { graph, bep_roots, bep_info_files, index })
}

#[test]
fn pipeline_on_every_recording() {
    let Some(root) = recorded() else { return };
    let mut ran = 0;
    for ver in ["bazel-7.5.0", "bazel-8.2.0", "bazel-9.3.3"] {
        for ws in ["ws-minimal", "ws-multilang"] {
            let dir = root.join(ver).join(ws);
            let Some(s) = sync(&dir, -1) else { continue };
            ran += 1;
            let g = &s.graph;
            // the BEP lists exactly the recorded info files
            assert_eq!(s.bep_info_files, info_files(&dir.join("infos")).len(), "{ver}/{ws}");
            // every root of the graph is a BEP root; the aspect's own target is not in the graph
            assert!(!g.is_empty());
            for r in g.roots() {
                assert!(s.bep_roots.contains(r), "{ver}/{ws}: {r}");
            }
            assert!(g.get("//.bazelbsp/config:module_container").is_none());
            let d0 = g.imported(0);
            let d1 = g.imported(1);
            let all = g.imported(-1);
            assert_eq!(d0, g.roots().iter().cloned().collect::<BTreeSet<_>>());
            assert!(d0.is_subset(&d1) && d1.is_subset(&all), "{ver}/{ws}");
            // Not every info is reachable through recorded deps: the aspect walks every attribute, but only `deps`
            // style attributes (and toolchains on Bazel 8+) become `deps` entries — e.g. Bazel 7.5 reaches
            // `@@bazel_tools//tools/jdk:TestRunner` through an implicit attribute. HG imports the same set.
            assert!(all.len() <= g.len(), "{ver}/{ws}");
            let aspect_targets = s.index.targets.iter().filter(|t| t.source == gd_index::IndexSource::Aspect).count();
            assert!(aspect_targets >= g.roots().len(), "{ver}/{ws}");
        }
    }
    assert!(ran >= 5, "{ran} recordings synced");
}

#[test]
fn multilang_8_2_0_project() {
    let Some(root) = recorded() else { return };
    let dir = root.join("bazel-8.2.0/ws-multilang");
    let Some(s) = sync(&dir, 1) else { return };
    let g = &s.graph;
    let imported = g.imported(1);
    for l in ["//java:library", "//java:test", "//python:binary", "//go:test", "//kotlin:library", "//cpp:test"] {
        assert!(g.roots().iter().any(|r| r == l), "root {l}");
    }
    // depth 1 reaches guava (compile dep of //java:library) but not its transitive deps
    assert!(imported.contains("@@rules_jvm_external++maven+maven//:com_google_guava_guava"));
    assert!(!imported.contains("@@rules_jvm_external++maven+maven//:com_google_guava_failureaccess"));
    // the two current_java_toolchain infos (target + exec) are one node
    let tc = g.get("@@rules_java+//toolchains:current_java_toolchain").unwrap();
    assert!(tc.jvm.as_ref().unwrap().jdk_home.is_some());
    // executables of a library file: its same-package binary and tests
    let ex = g.executables_for("//java:library", 5);
    assert!(ex.contains(&"//java:binary".to_string()) && ex.contains(&"//java:test".to_string()), "{ex:?}");
    // repos to ask `mod show_repo` about (nothing is known yet)
    let mut m = gd_label::RepoMapping::main_only("/ws");
    m.mode = gd_label::RepoMode::Bzlmod;
    let unknown = g.unknown_repos(&m);
    assert!(unknown.contains(&"rules_jvm_external++maven+maven".to_string()), "{unknown:?}");
    assert!(!unknown.iter().any(|r| r == "bazel_tools"));

    // the merged index: aspect facts plus the query's BUILD lines
    let ix = &s.index;
    let test = ix.get("//java:test").unwrap();
    assert!(test.is_test);
    assert_eq!(test.test_class.as_deref(), Some("com.example.multilang.LibTest"));
    assert_eq!(test.source, gd_index::IndexSource::Aspect);
    assert!(test.build_line.is_some());
    assert_eq!(test.build_file.as_deref(), Some("java/BUILD"));
    let py = ix.get("//python:binary").unwrap();
    assert_eq!(py.main_file.as_deref(), Some("python/bin.py"));
    let kt = ix.get("//kotlin:test").unwrap();
    assert_eq!(kt.langs.first(), Some(&gd_index::Lang::Kotlin));
    let lib_files = ix.targets_for_file("go/lib.go");
    assert!(lib_files.iter().any(|t| t.label == "//go:library"));
    let ex: Vec<&str> =
        ix.executables_for_file("java/com/example/multilang/Lib.java").iter().map(|t| t.label.as_str()).collect();
    assert!(ex.contains(&"//java:test"), "{ex:?}");
}
