//! Deterministic mutation tests (docs/DESIGN.md §6.1): every parser survives mutated real inputs without panicking
//! and with output bounded by the input (D12: a panic aborts the plugin instance and kills running Bazel jobs).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bep::console::classify;
use gd_bep::diagnostics::{StreamParser, parse_bazel_messages, parse_compiler_output};
use gd_bep::{BepModel, BepReader, file_path, junit, lcov, progress};
use gd_core::testutil::mutate;

fn data(rel: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{rel}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn files(dir: &str, ext: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(format!("{}/tests/data/{dir}", env!("CARGO_MANIFEST_DIR")))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(ext))
        .map(|n| format!("{dir}/{n}"))
        .collect();
    v.sort();
    v
}

#[test]
fn bep_reader_and_model() {
    for (i, f) in files("bep", ".json").iter().enumerate() {
        let text = data(f);
        for m in mutate(&text, 1000 + i as u64, 40) {
            let mut r = BepReader::new();
            // Whole text, then as a growing file.
            let events = r.feed_full_text(&m);
            assert!(events.len() <= m.lines().count() + 1);
            let mut model = BepModel::new();
            for e in &events {
                model.apply(e);
            }
            let files = model.output_group_files("intellij-info");
            assert!(files.len() <= m.len());
            for f in &files {
                let _ = file_path(f, "/OB/execroot/_main");
            }
            let _ = model.root_labels();
            let _ = model.test_xml_locations("/OB/execroot/_main");
            let notes = model.failure_notes_with(&|_| Some("a.c:1:2: error: x".to_string()));
            assert!(notes.len() <= events.len());
            let _ = model.action_diagnostics(&|_| None, "/WS", "/OB/execroot/_main");
            let _ = model.exit();
            let mut r2 = BepReader::new();
            let half = (m.len() / 2..=m.len()).find(|&k| m.is_char_boundary(k)).unwrap_or(m.len());
            let a = r2.feed_full_text(m.get(..half).unwrap());
            let b = r2.feed_full_text(&m);
            assert!(a.len() + b.len() <= m.lines().count() + 2);
        }
    }
}

#[test]
fn bep_single_lines() {
    let text = data("bep/bep-build-fail.json");
    for (i, line) in text.lines().enumerate() {
        for m in mutate(line, i as u64, 30) {
            let events = BepReader::new().feed_full_text(&m);
            assert!(events.len() <= 2);
        }
    }
}

#[test]
fn junit_parser() {
    for (i, f) in files("junit", ".xml").iter().enumerate() {
        let text = data(f);
        for m in mutate(&text, 2000 + i as u64, 200) {
            if let Ok(suites) = junit::parse(&m) {
                let cases: usize = suites.iter().map(count_cases).sum();
                assert!(cases <= m.matches("<testcase").count());
            }
        }
    }
}

fn count_cases(s: &junit::TestSuite) -> usize {
    s.cases.len() + s.suites.iter().map(count_cases).sum::<usize>()
}

#[test]
fn console_classifier() {
    for (i, f) in files("console", ".txt").iter().enumerate() {
        let text = data(f);
        for m in mutate(&text, 3000 + i as u64, 30) {
            for line in m.lines() {
                let _ = classify(line);
                let _ = progress::parse_line(line);
                let _ = progress::phase(line);
            }
            let mut t = progress::Tracker::new();
            let _ = t.update(&m);
        }
    }
}

#[test]
fn compiler_and_bazel_message_parsers() {
    let mut inputs: Vec<String> = files("compiler", ".txt").iter().map(|f| data(f)).collect();
    inputs.extend(files("console", ".txt").iter().map(|f| data(f)));
    for (i, text) in inputs.iter().enumerate() {
        for m in mutate(text, 4000 + i as u64, 60) {
            let lines = m.lines().count() + 1;
            assert!(parse_compiler_output(&m, Some("//a:b"), "/WS", "/OB/execroot/_main").len() <= lines);
            assert!(parse_bazel_messages(&m, "/WS").len() <= lines);
            let mut p = StreamParser::new("/WS", "/OB/execroot/_main");
            let mut n = 0;
            for chunk in m.as_bytes().chunks(97) {
                // Chunks may split UTF-8 sequences; the host delivers whole strings, so only feed valid ones.
                if let Ok(s) = std::str::from_utf8(chunk) {
                    n += p.feed(s).len();
                }
            }
            n += p.finish().len();
            assert!(n <= lines);
        }
    }
}

#[test]
fn lcov_parser() {
    let text = "TN:\nSF:src/a.cc\nFN:3,f\nFNDA:1,f\nDA:3,1\nDA:4,0\nLH:1\nLF:2\nend_of_record\nSF:src/b.py\nDA:1,5\nend_of_record\n";
    for m in mutate(text, 5000, 500) {
        let files = lcov::parse(&m);
        assert!(files.len() <= m.matches("SF:").count());
    }
}
