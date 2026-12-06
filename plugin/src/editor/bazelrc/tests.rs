//! MockHost tests of the `.bazelrc` providers (docs/DESIGN.md §4.9, §5.3 acceptance 3, 13a): the sample documents
//! of `fixtures/editor/bazelrc` and `fixtures/ws-multilang`, imports (`%workspace%`, relative), configs across files,
//! the read budget, mutation robustness and `perf_` timings.

use super::*;
use crate::editor::projectview::tests::{ROOT, add, fixture, host, pos, range_text};
use gd_core::testutil;
use openidea_plugin::Severity;

fn doc_at(rel: &str, text: &str) -> Document {
    Document { path: format!("{ROOT}/{rel}"), language: "bazelrc".into(), version: 1, text: text.into() }
}

fn doc(text: &str) -> Document {
    doc_at(".bazelrc", text)
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|i| i.label.as_str()).collect()
}

#[test]
fn highlights_use_sdk_kinds() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = fixture("editor/bazelrc/sample.bazelrc");
    let hl = highlights(&mut p, &text);
    assert_eq!(hl.len(), rc::highlights(&text).len());
    assert!(hl.windows(2).all(|w| w[0].range.end <= w[1].range.start));
    let kind_of = |s: &str| hl.iter().find(|t| &text[t.range.clone()] == s).map(|t| t.kind);
    assert_eq!(kind_of("build"), Some(syntax::Highlight::Keyword));
    assert_eq!(kind_of("try-import"), Some(syntax::Highlight::Keyword));
    assert_eq!(kind_of("ci"), Some(syntax::Highlight::Label));
    assert_eq!(kind_of(":"), Some(syntax::Highlight::Punctuation));
    assert_eq!(kind_of("--keep_going"), Some(syntax::Highlight::Attribute));
    assert_eq!(kind_of("="), Some(syntax::Highlight::Operator));
    assert!(hl.iter().any(|t| t.kind == syntax::Highlight::Comment));
}

#[test]
fn diagnostics_are_the_flag_checks() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = fixture("editor/bazelrc/sample.bazelrc");
    let ds = diagnostics(&mut p, &doc(&text));
    let expected = rc::diagnostics(&rc::parse(&text));
    assert_eq!(ds.len(), expected.len());
    let codes: Vec<&str> = ds.iter().filter_map(|d| d.code.as_deref()).collect();
    for c in [rc::codes::UNKNOWN_FLAG, rc::codes::NOOP_FLAG, rc::codes::DEPRECATED_FLAG] {
        assert!(codes.contains(&c), "{c} in {codes:?}");
    }
    let unknown = ds.iter().find(|d| d.code.as_deref() == Some(rc::codes::UNKNOWN_FLAG)).unwrap();
    assert_eq!(unknown.severity, Severity::Warning);
    assert_eq!(range_text(&text, unknown.range), "--nosuch_flag_xyz");
    let noop = ds.iter().find(|d| d.code.as_deref() == Some(rc::codes::NOOP_FLAG)).unwrap();
    assert!(noop.unnecessary);
    // UTF-16 columns after non-ASCII text.
    let text = "build:é😀 --nosuch_flag\n";
    let ds = diagnostics(&mut p, &doc(text));
    assert_eq!(ds.len(), 1);
    assert_eq!(ds[0].range.start, Position::new(0, 10));
    assert_eq!(range_text(text, ds[0].range), "--nosuch_flag");
    assert!(diagnostics(&mut p, &doc(&fixture("ws-multilang/.bazelrc"))).is_empty());
}

#[test]
fn code_actions_delete_noop_flags_and_rename_old_names() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "build --announce --remote_http_cache=x\n";
    let at = pos(text, "--announce", 3);
    let actions = code_actions(&mut p, &doc(text), Range::new(at, at));
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].title, "Delete NO_OP flag use");
    assert_eq!(actions[0].edits[0].0, "/project/.bazelrc");
    let at = pos(text, "--remote_http", 3);
    let actions = code_actions(&mut p, &doc(text), Range::new(at, at));
    assert_eq!(actions.len(), 1);
    assert!(actions[0].title.contains("remote_cache"), "{}", actions[0].title);
    assert_eq!(actions[0].edits[0].1[0].text, "--remote_cache");
    assert!(actions[0].preferred);
}

#[test]
fn completion_of_commands_flags_and_values() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let items = completion(&mut p, &doc("bu"), Position::new(0, 2), None);
    assert!(labels(&items).contains(&"build") && labels(&items).contains(&"try-import"));
    let text = "build --kee";
    let items = completion(&mut p, &doc(text), Position::new(0, 11), None);
    assert!(labels(&items).contains(&"--keep_going"));
    assert_eq!(range_text(text, items[0].replace.unwrap()), "--kee");
    let text = "build --keep_going=";
    let items = completion(&mut p, &doc(text), Position::new(0, 19), None);
    assert_eq!(labels(&items), ["true", "false"]);
    // Nothing inside comments.
    assert!(completion(&mut p, &doc("# build --kee"), Position::new(0, 13), None).is_empty());
}

#[test]
fn configs_come_from_this_file_and_its_imports() {
    let mock = host(&[
        ("tools/common.bazelrc", "build:remote --remote_cache=x\nimport %workspace%/tools/deeper.bazelrc\n"),
        ("tools/deeper.bazelrc", "test:deep --test_output=all\n"),
    ]);
    let mut p = Gleisdreieck::default();
    let text = "import %workspace%/tools/common.bazelrc\nbuild:ci --keep_going\nbuild:";
    let items = completion(&mut p, &doc(text), Position::new(2, 6), None);
    assert_eq!(labels(&items), ["ci", "deep", "remote"]);
    let text = "import %workspace%/tools/common.bazelrc\nbuild:ci --keep_going\nbuild --config=r";
    let items = completion(&mut p, &doc(text), Position::new(2, 16), None);
    assert_eq!(labels(&items), ["ci", "deep", "remote"]);
    assert_eq!(range_text(text, items[0].replace.unwrap()), "r");
    // `--config <name>` (separate value, verifier gap): the same names, replacing only the typed value.
    let text = "import %workspace%/tools/common.bazelrc\nbuild:ci --keep_going\nbuild --config r";
    let items = completion(&mut p, &doc(text), Position::new(2, 16), None);
    assert_eq!(labels(&items), ["ci", "deep", "remote"]);
    assert_eq!(range_text(text, items[0].replace.unwrap()), "r");
    let text = "build:ci --keep_going\nbuild --config\t";
    let items = completion(&mut p, &doc(text), Position::new(1, 15), None);
    assert_eq!(labels(&items), ["ci"]);
    // Not after another flag, not for a flag typed after `--config`, not across lines.
    assert!(spaced_config_value("build --jobs r", 13, "r").is_none());
    assert!(spaced_config_value("build --config --k", 15, "--k").is_none());
    assert!(spaced_config_value("build --config\nr", 15, "r").is_none());
    assert!(spaced_config_value("--config r", 9, "r").is_some());
    // Only the config positions read imports.
    assert!(at_config_position(text, text.find("build:ci").unwrap() + 6));
    assert!(!at_config_position(text, text.find("--keep").unwrap() + 3));
    drop(mock);
}

#[test]
fn imports_are_read_within_the_budget() {
    let _mock = host(&[
        ("a.bazelrc", "build:a --x\nimport %workspace%/b.bazelrc\n"),
        ("b.bazelrc", "build:b --x\nimport %workspace%/c.bazelrc\n"),
        ("c.bazelrc", "build:c --x\n"),
    ]);
    let p = Gleisdreieck::default();
    let ctx = HostCtx::of(&p, "/project/.bazelrc");
    let rcf = rc::parse("import %workspace%/a.bazelrc\nimport %workspace%/.bazelrc\n");
    let files = imported_files(&ctx, &rcf, "/project/.bazelrc");
    let names: Vec<&str> = files.iter().map(|(a, _, _)| a.as_str()).collect();
    assert_eq!(names, ["/project/a.bazelrc", "/project/b.bazelrc"], "the document itself is skipped; 2 reads");
    // Cycles terminate.
    let _mock = host(&[("x.bazelrc", "import x.bazelrc\nbuild:x --y\n")]);
    let ctx = HostCtx::of(&p, "/project/.bazelrc");
    let files = imported_files(&ctx, &rc::parse("import x.bazelrc\nimport x.bazelrc\n"), "/project/.bazelrc");
    assert_eq!(files.len(), 1);
}

#[test]
fn hover_shows_flag_help() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = "build --keep_going\n";
    let h = hover(&mut p, &doc(text), pos(text, "keep", 0)).unwrap();
    assert!(h.markdown.contains("keep_going"));
    assert_eq!(range_text(text, h.range.unwrap()), "--keep_going");
    let h = hover(&mut p, &doc(text), Position::new(0, 1)).unwrap();
    assert!(h.markdown.contains("Builds the specified targets"));
    assert!(hover(&mut p, &doc(text), Position::new(1, 0)).is_none());
}

#[test]
fn definition_of_imports_and_configs() {
    let _mock = host(&[("tools/common.bazelrc", "# shared\nbuild:ci --remote_cache=x\n")]);
    let mut p = Gleisdreieck::default();
    let text = "import %workspace%/tools/common.bazelrc\nbuild:ci --keep_going\ntest:ci --test_output=all\n\
                build --config=ci\nbuild --config \"ci\"\n";
    let d = doc(text);
    let locs = definition(&mut p, &d, pos(text, "common.bazelrc", 2));
    assert_eq!(locs, [common::file_location("/project/tools/common.bazelrc")]);
    let locs = definition(&mut p, &d, pos(text, "--config=ci", 10));
    let got: Vec<(&str, u32)> = locs.iter().map(|l| (l.path.as_str(), l.range.start.line)).collect();
    assert_eq!(got, [("/project/.bazelrc", 1), ("/project/.bazelrc", 2), ("/project/tools/common.bazelrc", 1)]);
    assert_eq!(locs[2].range, Range::new(Position::new(1, 6), Position::new(1, 8)));
    let locs = definition(&mut p, &d, pos(text, "--config \"ci", 11));
    assert_eq!(locs.len(), 3, "space-separated quoted value");
    // On a declaration: the other declarations.
    let locs = definition(&mut p, &d, pos(text, "build:ci", 7));
    let got: Vec<(&str, u32)> = locs.iter().map(|l| (l.path.as_str(), l.range.start.line)).collect();
    assert_eq!(got, [("/project/.bazelrc", 2), ("/project/tools/common.bazelrc", 1)]);
    assert!(definition(&mut p, &d, pos(text, "--keep_going", 3)).is_empty());
}

#[test]
fn document_links_resolve_workspace_and_relative_imports() {
    let _mock = host(&[]);
    let mut p = Gleisdreieck::default();
    let text = fixture("editor/bazelrc/sample.bazelrc");
    let links = document_links(&mut p, &doc(&text));
    let got: Vec<(&str, &str)> = links.iter().map(|l| (range_text(&text, l.range), l.target.as_str())).collect();
    assert_eq!(
        got,
        [
            ("%workspace%/tools/common.bazelrc", "/project/tools/common.bazelrc"),
            ("%workspace%/user.bazelrc", "/project/user.bazelrc")
        ]
    );
    let text = "import ci.bazelrc\ntry-import ../up.bazelrc\nimport \"quoted path.bazelrc\"\n";
    let links = document_links(&mut p, &doc_at("tools/rc/main.bazelrc", text));
    let targets: Vec<&str> = links.iter().map(|l| l.target.as_str()).collect();
    assert_eq!(
        targets,
        ["/project/tools/rc/ci.bazelrc", "/project/tools/up.bazelrc", "/project/tools/rc/quoted path.bazelrc"]
    );
    // Outside every project `%workspace%` falls back to the file's directory.
    let mut d = doc("import %workspace%/x.bazelrc\n");
    d.path = "/home/u/.bazelrc".into();
    assert_eq!(document_links(&mut p, &d)[0].target, "/home/u/x.bazelrc");
}

fn exercise(p: &mut Gleisdreieck, text: &str, seed: u64) {
    let d = doc(text);
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let _ = highlights(p, text);
    let _ = diagnostics(p, &d);
    let _ = document_links(p, &d);
    let mut rng = testutil::Lcg::new(seed);
    for _ in 0..4 {
        let off = if text.is_empty() { 0 } else { rng.next_u32() % (text.len() as u32 + 1) };
        let at = t.position(off);
        let _ = completion(p, &d, at, None);
        let _ = hover(p, &d, at);
        let _ = definition(p, &d, at);
        let _ = code_actions(p, &d, Range::new(at, t.position(off.saturating_add(9))));
    }
}

#[test]
fn providers_survive_mutated_documents() {
    let mock = host(&[]);
    add(&mock, "tools/common.bazelrc", "build:ci --x\nimport %workspace%/tools/common.bazelrc\n");
    let mut p = Gleisdreieck::default();
    for (i, rel) in ["editor/bazelrc/sample.bazelrc", "ws-multilang/.bazelrc"].iter().enumerate() {
        let text = fixture(rel);
        for (j, m) in testutil::mutate(&text, 11 + i as u64, 150).iter().enumerate() {
            exercise(&mut p, m, j as u64);
        }
    }
    for odd in ["", "\\", "build:", "--config=", "import", "\"", "build \\\n\\\n", "b\r\n:", "é --config=é"] {
        exercise(&mut p, odd, 3);
    }
}

#[test]
#[ignore]
fn perf_bazelrc_providers() {
    // The flag database is decoded once per instance (≈ 2 ms, gd-bazelrc); time the steady state.
    let start = std::time::Instant::now();
    assert!(!gd_bazelrc::flags::all().is_empty());
    println!("flag database load: {:.3} ms", start.elapsed().as_secs_f64() * 1000.0);
    let _mock = host(&[("tools/common.bazelrc", "build:ci --x\n"), ("user.bazelrc", "build:u --y\n")]);
    let mut p = Gleisdreieck::default();
    let mut large = String::from("import %workspace%/tools/common.bazelrc\n");
    for i in 0..2_000 {
        large.push_str(&format!("build:c{i} --keep_going --jobs={i} --define=k{i}=v --config=c{}\n", i / 2));
    }
    let docs = [
        ("sample", fixture("editor/bazelrc/sample.bazelrc")),
        ("ws-multilang", fixture("ws-multilang/.bazelrc")),
        ("large", large),
    ];
    for (name, text) in &docs {
        let d = doc(text);
        let li = LineIndex::new(text);
        let t = Text::new(text, &li);
        let mid = t.position(text.len() as u32 / 2);
        let config_at = text.find("--config=").map(|o| t.position(o as u32 + 10)).unwrap_or(mid);
        let line_end = text.find('\n').map(|o| t.position(o as u32)).unwrap_or(mid);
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
        time("diagnostics", &mut || drop(diagnostics(&mut p, &d)));
        time("links", &mut || drop(document_links(&mut p, &d)));
        time("completion", &mut || drop(completion(&mut p, &d, mid, None)));
        time("completion-config", &mut || drop(completion(&mut p, &d, config_at, None)));
        time("completion-flags", &mut || drop(completion(&mut p, &d, line_end, None)));
        time("hover", &mut || drop(hover(&mut p, &d, mid)));
        time("definition", &mut || drop(definition(&mut p, &d, config_at)));
        time("code-actions", &mut || drop(code_actions(&mut p, &d, Range::new(mid, mid))));
        println!("perf_bazelrc_providers: {name:<12} worst {worst:>7.3} ms ({what})");
        assert!(worst < 30.0, "{what} took {worst} ms on {name} (budget 10 ms, 3x asserted)");
    }
}
