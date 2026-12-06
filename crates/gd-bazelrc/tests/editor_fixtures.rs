//! Goldens for the `.bazelrc` / `.bazelversion` editor samples in `fixtures/editor/{bazelrc,bazelversion}/`
//! (`UPDATE_GOLDEN=1` rewrites them).
#![allow(clippy::string_slice, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use gd_bazelrc::{rc, version};
use gd_core::golden::assert_golden;
use gd_core::{Diag, LineIndex, TextRange};

fn pos(text: &str, idx: &LineIndex, r: TextRange) -> String {
    let a = idx.to_pos16(text, r.start);
    let b = idx.to_pos16(text, r.end);
    format!("{}:{}-{}:{}", a.line + 1, a.character, b.line + 1, b.character)
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(format!("{}/../../fixtures/editor/{rel}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn render_highlights(text: &str, h: Vec<(TextRange, &'static str)>) -> String {
    let idx = LineIndex::new(text);
    h.into_iter()
        .map(|(r, k)| {
            format!("{} {k} `{}`\n", pos(text, &idx, r), text[r.start as usize..r.end as usize].replace('\n', "\\n"))
        })
        .collect()
}

fn render_diags(text: &str, ds: Vec<Diag>) -> String {
    let idx = LineIndex::new(text);
    let mut s = String::new();
    for d in ds {
        s.push_str(&format!("{} {:?} {}: {}", pos(text, &idx, d.range), d.severity, d.code, d.message));
        for f in &d.fixes {
            s.push_str(&format!(" [fix: {}]", f.title));
        }
        s.push('\n');
    }
    s
}

#[test]
fn bazelrc_sample() {
    let dir = "../../fixtures/editor/bazelrc";
    let text = read("bazelrc/sample.bazelrc");
    assert_golden(&format!("{dir}/sample.bazelrc.tree.txt"), &(rc::debug_tree(&text) + "\n"));
    assert_golden(&format!("{dir}/sample.bazelrc.highlights.txt"), &render_highlights(&text, rc::highlights(&text)));
    let parsed = rc::parse(&text);
    assert_golden(&format!("{dir}/sample.bazelrc.diagnostics.txt"), &render_diags(&text, rc::diagnostics(&parsed)));
    let mut s = format!("configs: {:?}\n", rc::declared_configs(&parsed));
    for (r, p) in rc::import_targets(&parsed, "/ws/sub", "/ws") {
        s.push_str(&format!("import {r:?} -> {p}\n"));
    }
    for l in &parsed.lines {
        s.push_str(&format!("{} {:?}:", l.command, l.config));
        for f in &l.flags {
            s.push_str(&format!(" [{} = {:?}]", f.name, f.value));
        }
        s.push('\n');
    }
    assert_golden(&format!("{dir}/sample.bazelrc.model.txt"), &s);
}

#[test]
fn bazelversion_samples() {
    for name in ["fork", "latest", "invalid", "empty"] {
        let dir = "../../fixtures/editor/bazelversion";
        let text = read(&format!("bazelversion/{name}.bazelversion"));
        let mut s = format!("{:?}\n", version::parse(&text));
        s.push_str(&render_highlights(&text, version::highlights(&text)));
        s.push_str(&render_diags(&text, version::diagnostics(&text)));
        assert_golden(&format!("{dir}/{name}.bazelversion.golden.txt"), &s);
    }
}

/// Editor-call budget (docs/DESIGN.md §3.2: ≤ 10 ms native per call); asserts 3× and prints the measured values.
#[test]
#[ignore]
fn perf_bazelrc_editor_calls() {
    let t0 = std::time::Instant::now();
    let n = gd_bazelrc::flags::all().len();
    let db = t0.elapsed();
    println!("perf: flag database ({n} flags) loaded in {db:?}");
    assert!(db.as_millis() < 3 * 50, "flag database load {db:?}");
    let line =
        "build:ci --keep_going --define=a=b --nosuch_flag -c opt --experimental_allow_tags_propagation \\\n  //x/...\n";
    let text = line.repeat(250);
    let mut worst = std::time::Duration::ZERO;
    for _ in 0..5 {
        let t = std::time::Instant::now();
        let parsed = rc::parse(&text);
        let _ = rc::diagnostics(&parsed);
        let _ = rc::highlights(&text);
        let _ = rc::completions(&text, text.len() as u32, &[]);
        let _ = rc::completions(&text, 9, &[]);
        let _ = rc::hover(&text, 12);
        let _ = rc::code_actions(&text, TextRange::new(0, 50));
        worst = worst.max(t.elapsed() / 7);
    }
    println!("perf: 500-line .bazelrc, mean editor call (worst of 5 rounds) {worst:?}");
    assert!(worst.as_millis() < 3 * 10, "{worst:?}");
}
