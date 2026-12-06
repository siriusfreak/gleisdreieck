//! Goldens for the `.bazelproject` editor samples in `fixtures/editor/projectview/` (`UPDATE_GOLDEN=1` rewrites them).
#![allow(clippy::string_slice, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use gd_core::golden::assert_golden;
use gd_core::{LineIndex, TextRange};
use gd_projectview::*;

const DIR: &str = "../../fixtures/editor/projectview";

fn pos(text: &str, idx: &LineIndex, r: TextRange) -> String {
    let a = idx.to_pos16(text, r.start);
    let b = idx.to_pos16(text, r.end);
    format!("{}:{}-{}:{}", a.line + 1, a.character, b.line + 1, b.character)
}

fn render(name: &str, text: &str) {
    let idx = LineIndex::new(text);
    let snippet = |r: TextRange| text[r.start as usize..r.end as usize].replace('\n', "\\n");
    assert_golden(&format!("{DIR}/{name}.tree.txt"), &(debug_tree(text) + "\n"));

    let mut s = String::new();
    for (r, k) in highlights(text) {
        s.push_str(&format!("{} {k} `{}`\n", pos(text, &idx, r), snippet(r)));
    }
    assert_golden(&format!("{DIR}/{name}.highlights.txt"), &s);

    let mut s = String::new();
    for (n, r, nr) in outline(text) {
        s.push_str(&format!("{n} {} name {}\n", pos(text, &idx, r), pos(text, &idx, nr)));
    }
    assert_golden(&format!("{DIR}/{name}.outline.txt"), &s);

    let exists = |p: &str| p == "tools/shared.bazelproject";
    let labels = |_: &str| Vec::new();
    let ctx = PvContext { exists: &exists, is_dir: &|_| false, target_labels: &labels };
    let mut s = String::new();
    for d in diagnostics(text, &ctx) {
        s.push_str(&format!("{} {:?} {}: {}", pos(text, &idx, d.range), d.severity, d.code, d.message));
        for f in &d.fixes {
            s.push_str(&format!(" [fix: {}]", f.title));
        }
        s.push('\n');
    }
    assert_golden(&format!("{DIR}/{name}.diagnostics.txt"), &s);

    let mut s = String::new();
    for (r, target) in document_links(text) {
        s.push_str(&format!("{} -> {target}\n", pos(text, &idx, r)));
    }
    let loaded = load("main.bazelproject", &mut |p| (p == "main.bazelproject").then(|| text.to_string()));
    s.push_str(&serde_json::to_string_pretty(&loaded.view).unwrap());
    s.push('\n');
    match derived_patterns(&loaded.view, "", &|_| None) {
        Ok(p) => s.push_str(&gd_label::patterns::to_pattern_file(&p)),
        Err(e) => s.push_str(&format!("error: {e}\n")),
    }
    assert_golden(&format!("{DIR}/{name}.model.txt"), &s);
}

#[test]
fn sample() {
    let text = std::fs::read_to_string(format!("{}/{DIR}/sample.bazelproject", env!("CARGO_MANIFEST_DIR"))).unwrap();
    render("sample.bazelproject", &text);
}

#[test]
fn edge_cases() {
    let text =
        std::fs::read_to_string(format!("{}/{DIR}/edge_cases.bazelproject", env!("CARGO_MANIFEST_DIR"))).unwrap();
    render("edge_cases.bazelproject", &text);
}

/// Editor-call budget (docs/DESIGN.md §3.2: ≤ 10 ms native per call); asserts 3× and prints the measured values.
#[test]
#[ignore]
fn perf_projectview_editor_calls() {
    let mut text = String::from("directories:\n");
    for i in 0..200 {
        text.push_str(&format!("  dir{i}\n  -dir{i}/gen\n"));
    }
    text.push_str("targets:\n");
    for i in 0..200 {
        text.push_str(&format!("  //pkg{i}/...\n"));
    }
    text.push_str("build_flags:\n");
    for _ in 0..100 {
        text.push_str("  --keep_going\n  --nosuch\n  # suppress: unknown_flag\n  --nosuch2\n");
    }
    let labels: Vec<String> = (0..5000).map(|i| format!("//pkg{}/sub:t{i}", i % 300)).collect();
    let tl = |p: &str| labels.iter().filter(|l| l.starts_with(p)).cloned().collect();
    let ctx = PvContext { exists: &|_| true, is_dir: &|_| true, target_labels: &tl };
    let _ = gd_bazelrc::flags::all();
    let end = text.len() as u32;
    let mut worst = std::time::Duration::ZERO;
    for _ in 0..5 {
        let t = std::time::Instant::now();
        let _ = parse(&text);
        let _ = highlights(&text);
        let _ = diagnostics(&text, &ctx);
        let _ = completions(&text, end, &ctx);
        let _ = completions(&text, 20, &ctx);
        let _ = hover(&text, 3);
        let _ = code_actions(&text, TextRange::new(end - 5, end));
        let _ = edit_directories(&text, "newdir", true);
        worst = worst.max(t.elapsed() / 8);
    }
    println!("perf: ~1000-line .bazelproject, mean editor call (worst of 5 rounds) {worst:?}");
    assert!(worst.as_millis() < 3 * 10, "{worst:?}");
}
