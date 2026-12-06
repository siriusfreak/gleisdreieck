//! Timing tests (`scripts/perf.sh gd-bep`, release mode; each asserts 3× its budget and prints the measured value).
//! Budgets: a 16 MiB BEP file (host read limit) decodes and models in ≤ 1 s; 1 MiB of build stderr (one poll chunk)
//! goes through the stream diagnostics parser in ≤ 200 ms (the tick slice, §3.4).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::time::Instant;

use gd_bep::diagnostics::StreamParser;
use gd_bep::{BepModel, BepReader};

fn data(rel: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{rel}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
#[ignore]
fn perf_bep_16mib() {
    let sample = data("bep/bep-sync.json");
    let body: Vec<&str> = sample.lines().filter(|l| !l.contains("\"started\"") && !l.contains("lastMessage")).collect();
    let mut text = sample.lines().next().unwrap().to_string() + "\n";
    let mut i = 0usize;
    while text.len() < 16 * 1024 * 1024 {
        text.push_str(body[i % body.len()]);
        text.push('\n');
        i += 1;
    }
    let start = Instant::now();
    let mut r = BepReader::new();
    let events = r.feed_full_text(&text);
    let mut m = BepModel::new();
    for e in &events {
        m.apply(e);
    }
    let files = m.output_group_files("intellij-info");
    let ms = start.elapsed().as_millis();
    println!("perf_bep_16mib: {ms} ms for {} events, {} bytes, {} files", events.len(), text.len(), files.len());
    assert!(ms <= 3 * 1000, "{ms} ms");
}

#[test]
#[ignore]
fn perf_stream_parser_1mib() {
    let sample =
        data("console/build-fail.txt") + &data("console/java-compile.txt") + &data("console/langs-compile.txt");
    let mut text = String::new();
    while text.len() < 1024 * 1024 {
        text.push_str(&sample);
    }
    let start = Instant::now();
    let mut p = StreamParser::new("/WS", "/OB/execroot/_main");
    let mut n = p.feed(&text).len();
    n += p.finish().len();
    let ms = start.elapsed().as_millis();
    println!("perf_stream_parser_1mib: {ms} ms, {} lines, {n} diagnostics", text.lines().count());
    assert!(ms <= 3 * 200, "{ms} ms");
}
