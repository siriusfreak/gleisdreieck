//! MockHost tests of the `.bazelproject` providers (docs/DESIGN.md §4.9, §5.3 acceptance 3, 13a): every provider on
//! the sample documents of `fixtures/editor/projectview` and the `fixtures/ws-multilang` project view, before and
//! after the warm-up, with and without the engine's target index, the probe budget, mutation robustness and `perf_`
//! timings.

use super::*;
use crate::buildindex;
use gd_core::testutil;
use openidea_plugin::Severity;
use openidea_plugin::mock::MockHost;
use std::path::Path;

pub(crate) const ROOT: &str = "/project";

pub(crate) fn fixture(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures").join(rel)).unwrap()
}

/// A MockHost with the `ws-multilang` BUILD layout plus `files` (project-relative).
pub(crate) fn host(files: &[(&str, &str)]) -> MockHost {
    let mock = MockHost::install();
    let builds = [
        "BUILD.bazel",
        "broken/BUILD",
        "cpp/BUILD",
        "go/BUILD",
        "java/BUILD",
        "kotlin/BUILD",
        "python/BUILD",
        "python/libs/my_lib/BUILD",
        "python/main/BUILD",
    ];
    for b in builds.iter().copied().chain(["MODULE.bazel"]) {
        add(&mock, b, "");
    }
    for (rel, text) in files {
        add(&mock, rel, text);
    }
    mock
}

pub(crate) fn add(mock: &MockHost, rel: &str, text: &str) {
    let mut d = gd_core::paths::parent(rel);
    while let Some(x) = d.filter(|x| !x.is_empty()) {
        mock.add_dir(x);
        d = gd_core::paths::parent(x);
    }
    mock.add_file(rel, text);
}

pub(crate) fn warm(p: &mut Gleisdreieck) {
    let mut n = 0;
    while !buildindex::warm(p, ROOT) {
        n += 1;
        assert!(n < 10, "warm-up does not finish");
    }
}

/// Loads `index` into the plugin's engine for `root` the way a session start does.
pub(crate) fn preload_index(p: &mut Gleisdreieck, root: &str, labels: &[(&str, &str, &str, Option<u32>)]) {
    use gd_engine::persist::{Meta, SnapshotCommit, root_hash};
    let mut index = gd_index::TargetIndex::default();
    for (label, kind, build_file, line) in labels {
        let mut t = gd_index::TargetSummary::new(label, kind, gd_index::IndexSource::Query);
        t.build_file = Some((*build_file).to_string());
        t.build_line = *line;
        index.targets.push(t);
    }
    index.finish();
    let mut io = gd_engine::fake::FakeIo::new();
    let mut c = SnapshotCommit::new(&root_hash(root));
    c.write_shard(&mut io, "{}").unwrap();
    c.write_index(&mut io, &index).unwrap();
    c.write_runconfigs(&mut io, "[]").unwrap();
    let mut meta = Meta::new(root);
    c.commit(&mut io, &mut meta, 1, gd_sync::snapshot::Outcome::Complete).unwrap();
    assert!(p.engine.preload(&mut io, root, u32::MAX));
}

const INDEX: &[(&str, &str, &str, Option<u32>)] = &[
    ("//java:library", "java_library", "java/BUILD", Some(3)),
    ("//java:test", "java_test", "java/BUILD", Some(9)),
    ("//python:library", "py_library", "python/BUILD", None),
    ("//python/libs/my_lib:my_lib", "py_library", "python/libs/my_lib/BUILD", Some(1)),
];

fn doc_at(rel: &str, text: &str) -> Document {
    Document { path: format!("{ROOT}/{rel}"), language: "bazelproject".into(), version: 1, text: text.into() }
}

fn doc(text: &str) -> Document {
    doc_at(".bazelproject", text)
}

/// Position of the byte `delta` after the first occurrence of `needle`.
pub(crate) fn pos(text: &str, needle: &str, delta: usize) -> Position {
    let off = text.find(needle).unwrap_or_else(|| panic!("{needle} not in text")) + delta;
    let li = LineIndex::new(text);
    Text::new(text, &li).position(off as u32)
}

pub(crate) fn range_text(text: &str, r: Range) -> &str {
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    &text[t.text_range(r).as_usize()]
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|i| i.label.as_str()).collect()
}

// ------------------------------------------------------------------------------------------------- syntax provider

#[test]
fn highlights_use_sdk_kinds_and_utf8_offsets() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = fixture("editor/projectview/sample.bazelproject");
    let hl = highlights(&mut p, &text);
    assert_eq!(hl.len(), gd_projectview::highlights(&text).len(), "nothing dropped on the sample");
    assert!(hl.windows(2).all(|w| w[0].range.end <= w[1].range.start), "sorted, non-overlapping");
    let kind_of = |s: &str| hl.iter().find(|t| &text[t.range.clone()] == s).map(|t| t.kind);
    assert_eq!(kind_of("targets"), Some(syntax::Highlight::Keyword));
    assert_eq!(kind_of("import"), Some(syntax::Highlight::Keyword));
    assert_eq!(kind_of("--keep_going"), Some(syntax::Highlight::Attribute));
    assert_eq!(kind_of("true"), Some(syntax::Highlight::Constant));
    assert_eq!(kind_of("1000"), Some(syntax::Highlight::Number));
    assert_eq!(kind_of("-"), Some(syntax::Highlight::Operator));
    assert!(hl.iter().any(|t| t.kind == syntax::Highlight::Comment));
    // Multi-byte text: offsets stay on char boundaries.
    let text = "# é😀\ndirectories:\n  dïr\n";
    for t in highlights(&mut p, text) {
        assert!(text.is_char_boundary(t.range.start) && text.is_char_boundary(t.range.end));
    }
    assert!(highlights(&mut p, "").is_empty());
}

#[test]
fn the_outline_lists_sections_with_scalar_values() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = fixture("editor/projectview/sample.bazelproject");
    let ol = outline(&mut p, &text);
    let names: Vec<&str> = ol.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(&names[..4], ["directories", "derive_targets_from_directories", "targets", "build_flags"]);
    assert!(ol.iter().all(|s| s.kind == syntax::SymbolKind::Key && s.parent.is_none()));
    let derive = &ol[1];
    assert_eq!(derive.detail.as_deref(), Some("true"));
    assert_eq!(&text[derive.name_range.clone()], "derive_targets_from_directories");
    assert!(derive.range.start <= derive.name_range.start && derive.name_range.end <= derive.range.end);
    assert_eq!(ol[0].detail, None, "list sections have no detail");
}

// ------------------------------------------------------------------------------------------------- diagnostics

#[test]
fn diagnostics_match_the_crate_and_check_imports_on_the_host() {
    let text = fixture("editor/projectview/sample.bazelproject");
    let mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let ds = diagnostics(&mut p, &doc(&text));
    // The crate's own result with every path existing, plus the missing required import.
    let all = |_: &str| true;
    let none = |_: &str| Vec::new();
    let ctx = PvContext { exists: &all, is_dir: &all, target_labels: &none };
    let expected = gd_projectview::diagnostics(&text, &ctx);
    assert_eq!(ds.len(), expected.len() + 1, "{ds:#?}");
    let unresolved: Vec<&Diagnostic> =
        ds.iter().filter(|d| d.code.as_deref() == Some(gd_projectview::codes::UNRESOLVED_IMPORT)).collect();
    assert_eq!(unresolved.len(), 1, "try_import of a missing file is fine");
    assert_eq!(unresolved[0].severity, Severity::Error);
    assert_eq!(range_text(&text, unresolved[0].range), "tools/shared.bazelproject");
    let deprecation = ds.iter().find(|d| d.code.as_deref() == Some("deprecation")).unwrap();
    assert!(deprecation.deprecated || deprecation.severity == Severity::Info);
    // With the imported file present, the problem is gone.
    add(&mock, "tools/shared.bazelproject", "targets:\n  //...\n");
    let ds = diagnostics(&mut p, &doc(&text));
    assert_eq!(ds.len(), expected.len());
    // The ws-multilang project view is clean.
    let ds = diagnostics(&mut p, &doc(&fixture("ws-multilang/.bazelproject")));
    assert!(ds.iter().all(|d| d.severity != Severity::Error), "{ds:#?}");
}

#[test]
fn path_checks_are_budgeted_and_unknown_is_never_missing() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let mut text = String::new();
    for i in 0..20 {
        text.push_str(&format!("import missing/v{i}.bazelproject\n"));
    }
    let ds = diagnostics(&mut p, &doc(&text));
    let n = ds.iter().filter(|d| d.code.as_deref() == Some(gd_projectview::codes::UNRESOLVED_IMPORT)).count();
    assert_eq!(n, common::MAX_PROBES as usize, "probes after the budget are unknown");
    // A document outside every project knows nothing: no missing-path problems at all.
    let mut d = doc(&text);
    d.path = "/elsewhere/.bazelproject".into();
    assert!(diagnostics(&mut p, &d).is_empty());
    // bazel_binary: an absolute path outside the project without an fs.read grant is unknown.
    let ds = diagnostics(&mut p, &doc("bazel_binary: /opt/bazel/bin/bazel\n"));
    assert!(ds.iter().all(|d| d.code.as_deref() != Some(gd_projectview::codes::MISSING_PATH)), "{ds:?}");
    let ds = diagnostics(&mut p, &doc("bazel_binary: tools/bazel\n"));
    assert!(ds.iter().any(|d| d.code.as_deref() == Some(gd_projectview::codes::MISSING_PATH)), "{ds:?}");
}

// ------------------------------------------------------------------------------------------------- completion

#[test]
fn completion_offers_sections_and_typed_values() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "der";
    let items = completion(&mut p, &doc(text), Position::new(0, 3), None);
    let derive = items.iter().find(|i| i.label == "derive_targets_from_directories").unwrap();
    assert!(derive.snippet);
    assert_eq!(derive.insert_text, "derive_targets_from_directories: $0");
    assert!(derive.documentation.is_some());
    assert!(labels(&items).contains(&"import") && labels(&items).contains(&"directories"));
    let text = "derive_targets_from_directories: ";
    let items = completion(&mut p, &doc(text), Position::new(0, 33), None);
    assert_eq!(labels(&items), ["true", "false"]);
    let text = "build_flags:\n  --keep_going\n  --keep";
    let items = completion(&mut p, &doc(text), Position::new(2, 8), None);
    assert!(labels(&items).contains(&"--jobs"), "flags valid for build");
    assert!(!labels(&items).contains(&"--keep_going"), "already present");
}

#[test]
fn targets_come_from_the_engine_index() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "targets:\n  //ja";
    assert!(completion(&mut p, &doc(text), Position::new(1, 6), None).is_empty(), "nothing synced yet");
    preload_index(&mut p, ROOT, INDEX);
    let items = completion(&mut p, &doc(text), Position::new(1, 6), None);
    assert_eq!(labels(&items), ["//java:library", "//java:test"]);
    let r = items[0].replace.unwrap();
    assert_eq!(range_text(text, r), "//ja");
    // Excluded variant and unanchored text.
    let text = "targets:\n  -//py";
    let items = completion(&mut p, &doc(text), Position::new(1, 7), None);
    assert_eq!(labels(&items), ["-//python/libs/my_lib:my_lib", "-//python:library"]);
    let text = "targets:\n  my_lib";
    let items = completion(&mut p, &doc(text), Position::new(1, 8), None);
    assert_eq!(labels(&items), ["//python/libs/my_lib:my_lib"]);
}

#[test]
fn directories_come_from_the_build_index_and_the_target_index() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "directories:\n  ";
    let items = completion(&mut p, &doc(text), Position::new(1, 2), None);
    assert_eq!(labels(&items), ["."], "before the warm-up only the root");
    warm(&mut p);
    let items = completion(&mut p, &doc(text), Position::new(1, 2), None);
    let got = labels(&items);
    for d in [".", "java", "python", "python/libs", "python/libs/my_lib", "cpp"] {
        assert!(got.contains(&d), "{d} in {got:?}");
    }
    assert!(items.iter().all(|i| i.kind == Some(CompletionKind::Folder)));
    let text = "directories:\n  -py";
    let items = completion(&mut p, &doc(text), Position::new(1, 5), None);
    let got = labels(&items);
    assert!(got.contains(&"-python/main") && !got.contains(&"-java"), "{got:?}");
    // Packages only the target index knows.
    let mut p = Gleisdreieck::default();
    preload_index(&mut p, ROOT, &[("//gen/out:x", "genrule", "gen/out/BUILD", None)]);
    let text = "directories:\n  ";
    let items = completion(&mut p, &doc(text), Position::new(1, 2), None);
    assert_eq!(labels(&items), [".", "gen", "gen/out"]);
}

#[test]
fn import_paths_complete_to_other_project_views() {
    let _mock = host(&[
        ("tools/shared.bazelproject", ""),
        ("tools/ci.bazelproject", ""),
        (".bazelproject", "import "),
        ("README.md", ""),
    ]);
    let mut p = Gleisdreieck::default();
    let text = "import tools/";
    let items = completion(&mut p, &doc(text), Position::new(0, 13), None);
    assert_eq!(labels(&items), ["tools/ci.bazelproject", "tools/shared.bazelproject"]);
    assert_eq!(range_text(text, items[0].replace.unwrap()), "tools/");
    let text = "try_import ";
    let items = completion(&mut p, &doc(text), Position::new(0, 11), None);
    assert_eq!(items.len(), 2, "the document itself is not offered");
    // `import` without a blank is still the keyword.
    let items = completion(&mut p, &doc("import"), Position::new(0, 6), None);
    assert!(labels(&items).contains(&"import"));
}

// ------------------------------------------------------------------------------------------------- hover, actions

#[test]
fn hover_shows_section_and_flag_docs() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "directories:\n  .\nbuild_flags:\n  --keep_going\n";
    let h = hover(&mut p, &doc(text), pos(text, "directories", 3)).unwrap();
    assert!(h.markdown.starts_with("**directories**"), "{}", h.markdown);
    assert_eq!(range_text(text, h.range.unwrap()), "directories");
    let h = hover(&mut p, &doc(text), pos(text, "--keep_going", 4)).unwrap();
    assert!(h.markdown.contains("keep_going"));
    assert_eq!(range_text(text, h.range.unwrap()), "--keep_going");
    assert!(hover(&mut p, &doc(text), pos(text, "  .", 2)).is_none());
}

#[test]
fn code_actions_carry_edits_for_the_document() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "debug_flags:\n  --a\npython_debug_flags:\n  --run_under=valgrind\n";
    let at = pos(text, "python_debug_flags", 2);
    let actions = code_actions(&mut p, &doc(text), Range::new(at, at));
    let fix = actions.iter().find(|a| a.title.contains("debug_flags")).expect("deprecation fix");
    assert_eq!(fix.kind.as_deref(), Some("quickfix"));
    assert_eq!(fix.edits.len(), 1);
    assert_eq!(fix.edits[0].0, "/project/.bazelproject");
    assert!(!fix.edits[0].1.is_empty());
    // Duplicate list sections can be merged.
    let text = "targets:\n  //a\ntargets:\n  //b\n";
    let at = pos(text, "targets:\n  //b", 1);
    let actions = code_actions(&mut p, &doc(text), Range::new(at, at));
    assert!(actions.iter().any(|a| a.title.starts_with("Merge")), "{actions:?}");
    assert!(code_actions(&mut p, &doc("directories:\n  .\n"), Range::default()).is_empty());
}

// ------------------------------------------------------------------------------------------------- navigation

#[test]
fn definition_of_imports_and_targets() {
    let _mock = host(&[("tools/shared.bazelproject", "")]);
    let mut p = Gleisdreieck::default();
    let text = "import tools/shared.bazelproject\ntargets:\n  //java:test\n  -//python/...\n  //nope:x\n  @ext//:y\n";
    let locs = definition(&mut p, &doc(text), pos(text, "shared", 0));
    assert_eq!(locs, [common::file_location("/project/tools/shared.bazelproject")]);
    // Before a sync and before the warm-up: the BUILD file via probes.
    let locs = definition(&mut p, &doc(text), pos(text, "//java:test", 3));
    assert_eq!(locs, [common::file_location("/project/java/BUILD")]);
    // With the engine's index: the target's line (1-based in the index).
    preload_index(&mut p, ROOT, INDEX);
    let locs = definition(&mut p, &doc(text), pos(text, "//java:test", 3));
    assert_eq!(locs, [common::line_location("/project/java/BUILD", 8)]);
    let locs = definition(&mut p, &doc(text), pos(text, "-//python", 4));
    assert_eq!(locs, [common::file_location("/project/python/BUILD")]);
    assert!(definition(&mut p, &doc(text), pos(text, "//nope", 2)).is_empty());
    assert!(definition(&mut p, &doc(text), pos(text, "@ext", 2)).is_empty(), "external labels");
    assert!(definition(&mut p, &doc(text), pos(text, "targets", 2)).is_empty());
}

#[test]
fn document_links_for_imports_and_known_targets() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "import tools/a.bazelproject\ntry_import ../outside.bazelproject\ntargets:\n  -//java:library\n  \
                //cpp/...\n  //unknown:x\nimport_run_configurations:\n  run/x.xml\n";
    let links = document_links(&mut p, &doc(text));
    let got: Vec<(&str, &str)> = links.iter().map(|l| (range_text(text, l.range), l.target.as_str())).collect();
    assert_eq!(
        got,
        [("tools/a.bazelproject", "/project/tools/a.bazelproject"), ("run/x.xml", "/project/run/x.xml")],
        "no host probes for links: targets need the BUILD index or the target index"
    );
    warm(&mut p);
    preload_index(&mut p, ROOT, INDEX);
    let links = document_links(&mut p, &doc(text));
    let got: Vec<(&str, &str)> = links.iter().map(|l| (range_text(text, l.range), l.target.as_str())).collect();
    assert_eq!(
        got,
        [
            ("tools/a.bazelproject", "/project/tools/a.bazelproject"),
            ("//java:library", "/project/java/BUILD"),
            ("//cpp/...", "/project/cpp/BUILD"),
            ("run/x.xml", "/project/run/x.xml"),
        ]
    );
}

#[test]
fn a_workspace_below_the_project_root_maps_labels_and_directories() {
    // `bazel info workspace` is not known to the engine in these tests; the project root is the workspace. Labels
    // resolve against it and directories are project-relative.
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let ctx = HostCtx::of(&p, "/project/.bazelproject");
    assert_eq!(ctx.ws_root.as_deref(), Some(ROOT));
    assert_eq!(ctx.abs("a/b"), Some("/project/a/b".into()));
    assert_eq!(ctx.abs("/x/y"), Some("/x/y".into()));
    let outside = HostCtx::of(&p, "/elsewhere/.bazelproject");
    assert_eq!((outside.root.as_deref(), outside.abs("a")), (None, None));
    assert!(outside.exists_or_unknown("a") && !outside.is_dir("a"));
    assert!(document_links(&mut p, &doc_at("sub/x.bazelproject", "targets:\n  //java:x\n")).is_empty());
}

// ------------------------------------------------------------------------------------------------- robustness

fn exercise(p: &mut Gleisdreieck, text: &str, seed: u64) {
    let d = doc(text);
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let _ = highlights(p, text);
    let _ = outline(p, text);
    let _ = diagnostics(p, &d);
    let _ = document_links(p, &d);
    let mut rng = testutil::Lcg::new(seed);
    for _ in 0..4 {
        let off = if text.is_empty() { 0 } else { rng.next_u32() % (text.len() as u32 + 1) };
        let at = t.position(off);
        let _ = completion(p, &d, at, None);
        let _ = hover(p, &d, at);
        let _ = definition(p, &d, at);
        let _ = code_actions(p, &d, Range::new(at, t.position(off.saturating_add(7))));
    }
}

#[test]
fn providers_survive_mutated_documents() {
    let _mock = host(&[("tools/shared.bazelproject", "")]);
    let mut p = Gleisdreieck::default();
    warm(&mut p);
    preload_index(&mut p, ROOT, INDEX);
    for (i, rel) in
        ["editor/projectview/sample.bazelproject", "editor/projectview/edge_cases.bazelproject"].iter().enumerate()
    {
        let text = fixture(rel);
        for (j, m) in testutil::mutate(&text, 7 + i as u64, 150).iter().enumerate() {
            exercise(&mut p, m, j as u64);
        }
    }
    for odd in ["", "\u{feff}", ":", "-", "import", "import ", "targets:\n  -", "\r\n\r\n", "a:\tb\n  é"] {
        exercise(&mut p, odd, 1);
    }
}

#[test]
#[ignore]
fn perf_projectview_providers() {
    // The flag database is decoded once per instance (≈ 2 ms, gd-bazelrc); time the steady state.
    let start = std::time::Instant::now();
    assert!(!gd_bazelrc::flags::all().is_empty());
    println!("flag database load: {:.3} ms", start.elapsed().as_secs_f64() * 1000.0);
    let _mock = host(&[("tools/shared.bazelproject", "")]);
    let mut p = Gleisdreieck::default();
    warm(&mut p);
    let mut big = Vec::new();
    for i in 0..5_000 {
        big.push((format!("//pkg{i}:t{i}"), format!("pkg{i}/BUILD")));
    }
    let labels: Vec<(&str, &str, &str, Option<u32>)> =
        big.iter().map(|(l, b)| (l.as_str(), "java_library", b.as_str(), Some(1))).collect();
    preload_index(&mut p, ROOT, &labels);
    let mut large = String::from("directories:\n  .\ntargets:\n");
    for i in 0..2_000 {
        large.push_str(&format!("  //pkg{i}:t{i}\n"));
    }
    large.push_str("build_flags:\n  --keep_going\n");
    let docs = [
        ("sample", fixture("editor/projectview/sample.bazelproject")),
        ("edge_cases", fixture("editor/projectview/edge_cases.bazelproject")),
        ("ws-multilang", fixture("ws-multilang/.bazelproject")),
        ("large", large),
    ];
    for (name, text) in &docs {
        let d = doc(text);
        let mid = {
            let li = LineIndex::new(text);
            Text::new(text, &li).position(text.len() as u32 / 2)
        };
        let targets_at = pos(text, "\n", 1);
        let mut worst = 0.0f64;
        let mut what = "";
        let mut time = |label: &'static str, f: &mut dyn FnMut()| {
            let start = std::time::Instant::now();
            f();
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            if ms > worst {
                worst = ms;
                what = label;
            }
        };
        time("highlights", &mut || drop(highlights(&mut p, text)));
        time("outline", &mut || drop(outline(&mut p, text)));
        time("diagnostics", &mut || drop(diagnostics(&mut p, &d)));
        time("links", &mut || drop(document_links(&mut p, &d)));
        time("completion", &mut || drop(completion(&mut p, &d, mid, None)));
        time("completion-line", &mut || drop(completion(&mut p, &d, targets_at, None)));
        time("hover", &mut || drop(hover(&mut p, &d, mid)));
        time("definition", &mut || drop(definition(&mut p, &d, mid)));
        time("code-actions", &mut || drop(code_actions(&mut p, &d, Range::new(mid, mid))));
        println!("perf_projectview_providers: {name:<12} worst {worst:>7.3} ms ({what})");
        assert!(worst < 30.0, "{what} took {worst} ms on {name} (budget 10 ms, 3x asserted)");
    }
}

// ------------------------------------------------------------------------------------------- language definitions

/// `plugin/languages/{bazelrc,bazelproject,bazelversion}.toml` are the verified snippets of verify-starlark-plumbing
/// §1.3 (§3.10): ids of `crate::lang`, the detection keys, no `ui-mode` (it would disable the syntax-provider
/// highlights), no `tree-sitter`, no `formatter`, no language servers; and every one is contributed by the manifest.
#[test]
fn language_definitions_match_the_verified_snippets() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest: toml::Value = toml::from_str(&std::fs::read_to_string(dir.join("plugin.toml")).unwrap()).unwrap();
    let contributed: Vec<&str> =
        manifest["contributes"]["languages"].as_array().unwrap().iter().map(|l| l["path"].as_str().unwrap()).collect();
    type Case = (
        &'static str,
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
        Option<&'static str>,
        Option<i64>,
    );
    let cases: [Case; 3] = [
        (crate::lang::BAZELRC, "Bazel RC", &["bazelrc"], &[".bazelrc"], Some("#"), Some(4)),
        (crate::lang::BAZELPROJECT, "Bazel Project View", &["bazelproject"], &[".bazelproject"], Some("#"), Some(2)),
        (crate::lang::BAZELVERSION, "Bazel Version", &["bazelversion"], &[".bazelversion"], None, None),
    ];
    for (id, name, exts, files, comment, indent) in cases {
        let rel = format!("languages/{id}.toml");
        assert!(contributed.contains(&rel.as_str()), "{rel} contributed by plugin.toml");
        let v: toml::Value = toml::from_str(&std::fs::read_to_string(dir.join(&rel)).unwrap()).unwrap();
        assert_eq!(v["id"].as_str(), Some(id));
        assert_eq!(v["name"].as_str(), Some(name));
        let strs = |k: &str| -> Vec<String> {
            v[k].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect()
        };
        assert_eq!(strs("extensions"), exts);
        assert_eq!(strs("filenames"), files);
        assert_eq!(v.get("line-comment").and_then(|c| c.as_str()), comment);
        assert_eq!(v.get("indent").map(|i| i["tab-size"].as_integer().unwrap()), indent);
        if indent.is_some() {
            assert_eq!(v["indent"]["insert-spaces"].as_bool(), Some(true));
        }
        for forbidden in ["ui-mode", "tree-sitter", "formatter", "language-servers", "line_comment"] {
            assert!(v.get(forbidden).is_none(), "{rel}: {forbidden}");
        }
        // Valid plugin language id (validate_definition: [A-Za-z0-9._+-], ≤ 64).
        assert!(id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c)));
    }
}

mod daemon {
    use super::*;
    use crate::run::launch::remote::testkit::{DaemonPlugin, daemon_plugin, mirror_peer};
    use gd_proto::methods::{self as m, Method};

    fn index() -> gd_index::TargetIndex {
        let mut index = gd_index::TargetIndex::default();
        for (label, kind, build_file, line) in INDEX {
            let mut t = gd_index::TargetSummary::new(label, kind, gd_index::IndexSource::Query);
            t.build_file = Some((*build_file).to_string());
            t.build_line = *line;
            index.targets.push(t);
        }
        index.finish();
        index
    }

    #[test]
    fn completion_and_locations_come_from_the_editor_caches() {
        let mut d = daemon_plugin(mirror_peer(index()), 4);
        d.host.add_file("java/BUILD", "");
        // Packages of `//ja` as patterns, then the targets of `//java:`.
        let text = "targets:\n  //ja";
        let items = completion(&mut d.p, &doc(text), Position::new(1, 6), None);
        assert_eq!(labels(&items), ["//java/..."]);
        let text = "targets:\n  //java:";
        let items = completion(&mut d.p, &doc(text), Position::new(1, 9), None);
        assert_eq!(labels(&items), ["//java:library", "//java:test"]);
        assert_eq!(d.sent(m::LabelComplete::NAME), 2);
        // Directories from `label.complete` in Directories mode.
        let text = "directories:\n  py";
        let items = completion(&mut d.p, &doc(text), Position::new(1, 4), None);
        let got = labels(&items);
        assert!(got.contains(&"python") && got.contains(&"python/libs/my_lib"), "{got:?}");
        assert!(DaemonPlugin::waited_us("pv_editor") <= 8_000);
        // Definition: the target's BUILD line from the briefs cache.
        let text = "targets:\n  //java:test";
        let locs = definition(&mut d.p, &doc(text), Position::new(1, 6));
        assert_eq!(locs.len(), 1);
        assert_eq!((locs[0].path.as_str(), locs[0].range.start.line), ("/project/java/BUILD", 8));
        assert_eq!(d.sent(m::TargetBrief::NAME), 1);
        // Document links: every label of the view, one blocking RPC at most per call.
        let text = "targets:\n  //java:library\n  //python/libs/my_lib\n";
        document_links(&mut d.p, &doc(text));
        assert!(d.sent(m::TargetBrief::NAME) <= 3);
        assert!(DaemonPlugin::waited_us("pv_editor") <= 8_000);
    }

    #[test]
    fn a_silent_daemon_costs_at_most_the_editor_budget() {
        let peer = crate::run::launch::remote::testkit::peer();
        peer.fallback(|r| {
            if r.method == m::HelloM::NAME {
                gd_proto::testkit::Script::Default
            } else {
                gd_proto::testkit::Script::Silence
            }
        });
        let mut d = daemon_plugin(peer, 4);
        let text = "targets:\n  //ja";
        assert!(completion(&mut d.p, &doc(text), Position::new(1, 6), None).is_empty());
        let text = "targets:\n  //java:test\n  //java:library\n";
        definition(&mut d.p, &doc(text), Position::new(1, 6));
        document_links(&mut d.p, &doc(text));
        let waited = DaemonPlugin::waited_us("pv_editor");
        assert!(waited <= 8_000, "{waited}");
    }
}
