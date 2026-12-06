//! Timing budgets (`scripts/perf.sh gd-runtest`; ignored in plain `cargo test`). Each asserts 3× its budget and
//! prints the measured value: `test_results.parse` runs under the host's 50 ms soft budget per chunk (≤ 16 000
//! characters, verify-run-test-ui §6); `gutter_actions` scans are editor calls (native budget 10 ms, §3.2).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::time::Instant;

use gd_index::Lang;
use gd_runtest::testtree::{TargetLookup, TestStreamParser};

struct L;
impl TargetLookup for L {
    fn lang_of(&self, label: &str) -> Option<Lang> {
        Some(if label.contains("go") { Lang::Go } else { Lang::Cc })
    }
    fn test_xml(&mut self, _: &str, _: u32, _: u32) -> Option<String> {
        None
    }
}

#[test]
#[ignore]
fn perf_parse_chunks() {
    let mut text = String::new();
    for t in 0..200 {
        text.push_str(&format!("==================== Test output for //cc:t{t}:\n"));
        for i in 0..100 {
            text.push_str(&format!(
                "[ RUN      ] Suite{t}.Case{i}\nsome output line\n[       OK ] Suite{t}.Case{i} (0 ms)\n"
            ));
        }
        text.push_str(&"=".repeat(80));
        text.push('\n');
        text.push_str(&format!("==================== Test output for //go:t{t}:\n"));
        for i in 0..100 {
            text.push_str(&format!("=== RUN   TestX{t}/sub_{i}\n--- PASS: TestX{t}/sub_{i} (0.00s)\n"));
        }
        text.push_str(&"=".repeat(80));
        text.push('\n');
    }
    let mut p = TestStreamParser::new();
    let mut worst = 0u128;
    let mut events = 0usize;
    let bytes: Vec<char> = text.chars().collect();
    for chunk in bytes.chunks(16_000) {
        let s: String = chunk.iter().collect();
        let t0 = Instant::now();
        events += p.feed(&s, &mut L).len();
        worst = worst.max(t0.elapsed().as_micros());
    }
    println!("perf_parse_chunks: {} bytes, {events} events, worst chunk {worst} µs (budget 50 ms)", text.len());
    assert!(events > 40_000);
    assert!(worst < 150_000, "worst chunk {worst} µs");
}

#[test]
#[ignore]
fn perf_scan_large_files() {
    let mut java = String::from("package com.example;\n\npublic class BigTest {\n");
    for i in 0..2_500 {
        java.push_str(&format!(
            "  @Test\n  public void test{i}() {{\n    assertEquals({i}, compute(\"{{}}\"));\n  }}\n"
        ));
    }
    java.push_str("}\n");
    let mut py = String::from("import unittest\n\nclass BigTest(unittest.TestCase):\n");
    for i in 0..2_500 {
        py.push_str(&format!("    def test_{i}(self):\n        self.assertEqual({i}, {i})\n\n"));
    }
    for (lang, text, want) in [(Lang::Java, &java, 2_501), (Lang::Python, &py, 2_501)] {
        let t0 = Instant::now();
        let n = gd_runtest::detect::scan(lang, text).len();
        let us = t0.elapsed().as_micros();
        println!("perf_scan_large_files: {lang:?} {} lines, {n} entries, {us} µs (budget 10 ms)", text.lines().count());
        assert_eq!(n, want);
        assert!(us < 30_000, "{lang:?}: {us} µs");
    }
}
