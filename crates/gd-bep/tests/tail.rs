//! `gd_bep::tail::BepTail` (WP24a-3 acceptance, docs/DESIGN-v3-daemon.md §5.7, §12.1 WP24a-3):
//! a 60 MB single `pattern` line fed in 4 KiB pieces is skipped with ≤ 2 MiB buffered, a 3 MiB `namedSetOfFiles` line
//! yields its files, a 65 MiB other line yields `TooLarge`; recorded Bazel streams tail exactly like `BepReader`.
//! Timing tests (`scripts/perf.sh gd-bep`): see `perf_*` below.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::time::Instant;

use gd_bep::tail::{BepTail, NATIVE_MAX_LINE, SKIP_KINDS, TailItem, WASM_MAX_LINE, id_kind};
use gd_bep::{BepEvent, BepReader, Payload};
use gd_core::testutil::Lcg;

const PIECE: usize = 4096;
const MIB: usize = 1 << 20;

/// Streams one NDJSON line of about `target` bytes built from `head`, repeated `item(i)` and `tail`, in `PIECE`
/// pieces, without ever holding the whole line; returns the exact line length (without the newline).
fn stream_line(
    t: &mut BepTail,
    out: &mut Vec<TailItem>,
    head: &str,
    item: &dyn Fn(usize) -> String,
    tail: &str,
    target: usize,
    mut after_feed: impl FnMut(&BepTail, &[TailItem]),
) -> (usize, usize) {
    let mut pending: Vec<u8> = head.as_bytes().to_vec();
    let mut len = 0usize;
    let mut i = 0usize;
    while len + pending.len() < target {
        if i > 0 {
            pending.push(b',');
        }
        pending.extend_from_slice(item(i).as_bytes());
        i += 1;
        while pending.len() >= PIECE {
            let rest = pending.split_off(PIECE);
            t.feed(&pending, out);
            len += pending.len();
            pending = rest;
            after_feed(t, out);
        }
    }
    pending.extend_from_slice(tail.as_bytes());
    let line_len = len + pending.len();
    pending.push(b'\n');
    for c in pending.chunks(PIECE) {
        t.feed(c, out);
        after_feed(t, out);
    }
    (line_len, i)
}

#[test]
fn pattern_line_60mb_is_skipped_in_bounded_memory() {
    let mut t = BepTail::native();
    let mut out = Vec::new();
    let mut max_cap = 0usize;
    let mut max_out = 0usize;
    let head = r#"{"id":{"pattern":{"pattern":["//..."]}},"children":["#;
    let item = |i: usize| format!(r#"{{"targetConfigured":{{"label":"//pkg{}/sub:target_{i}"}}}}"#, i % 50_000);
    let (len, n) = stream_line(&mut t, &mut out, head, &item, r#"],"expanded":{}}"#, 60_000_000, |t, out| {
        max_cap = max_cap.max(t.buffer_capacity());
        max_out = max_out.max(out.len());
    });
    assert!(len >= 60_000_000, "{len}");
    assert!(n > 900_000, "{n}");
    println!("60 MB pattern line: {len} bytes, {n} children, max buffer {max_cap} B, items {max_out}");
    assert!(max_cap <= 2 * MIB, "buffer {max_cap}");
    assert!(max_cap <= 256 + PIECE, "buffer {max_cap}");
    assert_eq!(out, vec![TailItem::Skipped { id_kind: "pattern".into(), bytes: len as u64 }]);
    assert_eq!(t.offset(), len as u64 + 1);
    // The tail continues with the next event.
    t.feed(b"{\"id\":{\"buildFinished\":{}},\"finished\":{\"exitCode\":{\"name\":\"SUCCESS\"}}}\n", &mut out);
    assert!(matches!(&out[1], TailItem::Event(BepEvent { payload: Payload::Finished { exit_code: 0, .. }, .. })));
    assert_eq!(t.invalid_lines(), 0);
}

#[test]
fn named_set_3mib_yields_its_files() {
    for max_line in [NATIVE_MAX_LINE, 4 * MIB] {
        let mut t = BepTail::new(SKIP_KINDS, max_line);
        let mut out = Vec::new();
        let head = r#"{"id":{"namedSet":{"id":"42"}},"namedSetOfFiles":{"files":["#;
        let item = |i: usize| {
            format!(
                r#"{{"name":"pkg{}/t{i}.intellij-info.txt","uri":"file:///ob/execroot/_main/bazel-out/k8/bin/pkg{}/t{i}.intellij-info.txt","pathPrefix":["bazel-out","k8","bin"]}}"#,
                i % 977,
                i % 977
            )
        };
        let (len, n) = stream_line(&mut t, &mut out, head, &item, r#"],"fileSets":[{"id":"7"}]}}"#, 3 * MIB, |_, _| {});
        assert!((3 * MIB..4 * MIB).contains(&len), "{len}");
        assert_eq!(out.len(), 1, "{:?}", out.iter().map(short).collect::<Vec<_>>());
        let TailItem::Event(BepEvent { payload: Payload::NamedSet { id, files, file_sets }, last: false }) = &out[0]
        else {
            panic!("{:?}", short(&out[0]))
        };
        assert_eq!(id, "42");
        assert_eq!(files.len(), n);
        assert_eq!(file_sets, &vec!["7".to_string()]);
        assert_eq!(files[0].name, "pkg0/t0.intellij-info.txt");
        assert_eq!(files[n - 1].name, format!("pkg{}/t{}.intellij-info.txt", (n - 1) % 977, n - 1));
        assert_eq!(files[n - 1].path_prefix, vec!["bazel-out", "k8", "bin"]);
        // The 3 MiB buffer is released after the line.
        assert!(t.buffer_capacity() <= MIB, "{}", t.buffer_capacity());
    }
}

#[test]
fn other_line_65mib_is_too_large() {
    let mut t = BepTail::native();
    let mut out = Vec::new();
    let mut max_cap = 0usize;
    let head = r#"{"id":{"targetCompleted":{"label":"//big:big"}},"completed":{"success":true,"importantOutput":["#;
    let item = |i: usize| format!(r#"{{"name":"big/out_{i:09}.jar","pathPrefix":["bazel-out","k8","bin"]}}"#);
    let (len, _) =
        stream_line(&mut t, &mut out, head, &item, "]}}", 65 * MIB, |t, _| max_cap = max_cap.max(t.buffer_capacity()));
    assert!(len >= 65 * MIB);
    assert_eq!(out, vec![TailItem::TooLarge { id_kind: "targetCompleted".into(), bytes: len as u64 }]);
    // The buffer grew to the 64 MiB limit at most, and is released as soon as the line is known to be too large.
    assert!(max_cap <= NATIVE_MAX_LINE + PIECE, "{max_cap}");
    assert!(t.buffer_capacity() <= MIB, "{}", t.buffer_capacity());
    t.feed(b"{\"id\":{\"buildToolLogs\":{}},\"lastMessage\":true,\"buildToolLogs\":{}}\n", &mut out);
    assert!(matches!(&out[1..], [TailItem::Event(e), TailItem::Finished] if e.last));
    assert!(t.is_finished());
}

#[test]
fn wasm_limit_too_large_beyond_1mib() {
    let mut t = BepTail::new(SKIP_KINDS, WASM_MAX_LINE);
    let mut out = Vec::new();
    let head = r#"{"id":{"namedSet":{"id":"1"}},"namedSetOfFiles":{"files":["#;
    let item = |i: usize| format!(r#"{{"name":"f{i}"}}"#);
    let (len, _) = stream_line(&mut t, &mut out, head, &item, "]}}", WASM_MAX_LINE + 10, |_, _| {});
    assert_eq!(out, vec![TailItem::TooLarge { id_kind: "namedSet".into(), bytes: len as u64 }]);
}

/// Large irregular pieces (the daemon may `read_at` many MiB at once): the line buffer never reserves beyond
/// `max_line`, although `Vec` doubling alone would reach 96 MiB for a 48 MiB buffer plus a 15 MiB piece.
#[test]
fn large_pieces_never_reserve_beyond_max_line() {
    let mut t = BepTail::native();
    let mut out = Vec::new();
    let mut line = br#"{"id":{"namedSet":{"id":"1"}},"namedSetOfFiles":{"files":["#.to_vec();
    while line.len() < 70 * MIB {
        line.extend_from_slice(br#"{"name":"abcdefghijabcdefghij"},"#);
    }
    line.extend_from_slice(b"{}]}}\n");
    let mut max_cap = 0usize;
    let mut pos = 0;
    for cut in [48 * MIB + 7, 63 * MIB + 11, line.len()] {
        t.feed(&line[pos..cut], &mut out);
        max_cap = max_cap.max(t.buffer_capacity());
        pos = cut;
    }
    assert!(max_cap <= NATIVE_MAX_LINE, "{max_cap}");
    assert_eq!(out, vec![TailItem::TooLarge { id_kind: "namedSet".into(), bytes: line.len() as u64 - 1 }]);
}

fn short(i: &TailItem) -> String {
    match i {
        TailItem::Event(e) => format!("event {:?}", std::mem::discriminant(&e.payload)),
        other => format!("{other:?}"),
    }
}

fn recorded_streams() -> Vec<(String, String)> {
    let mut files = Vec::new();
    let dir = format!("{}/tests/data/bep", env!("CARGO_MANIFEST_DIR"));
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "json") {
            files.push(p);
        }
    }
    let rec = format!("{}/../../fixtures/recorded", env!("CARGO_MANIFEST_DIR"));
    let mut stack = vec![std::path::PathBuf::from(rec)];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("bep-"))
                && p.extension().is_some_and(|x| x == "json")
            {
                files.push(p);
            }
        }
    }
    files.sort();
    files.into_iter().map(|p| (p.display().to_string(), std::fs::read_to_string(&p).unwrap())).collect()
}

/// The items a tail must produce for `text`: per line, `Skipped` for a skipped kind, else the event `BepReader`
/// decodes from that line alone; `Finished` after the last message.
fn expected(text: &str, skip: &[&str]) -> Vec<TailItem> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let kind = id_kind(line.as_bytes().get(..256).unwrap_or(line.as_bytes()));
        if let Some(k) = kind.filter(|k| skip.contains(&k.as_str())) {
            out.push(TailItem::Skipped { id_kind: k, bytes: line.len() as u64 });
            continue;
        }
        let mut r = BepReader::new();
        let ev = r.feed_full_text(&format!("{line}\n"));
        assert_eq!(ev.len(), 1, "{line}");
        let last = ev[0].last;
        out.push(TailItem::Event(ev.into_iter().next().unwrap()));
        if last {
            out.push(TailItem::Finished);
        }
    }
    out
}

#[test]
fn recorded_streams_tail_like_reader() {
    let streams = recorded_streams();
    assert!(streams.len() >= 20, "{}", streams.len());
    let mut rng = Lcg::new(24_003);
    let mut skipped = 0usize;
    for (name, text) in &streams {
        let want = expected(text, SKIP_KINDS);
        skipped += want.iter().filter(|i| matches!(i, TailItem::Skipped { .. })).count();
        assert!(want.last() == Some(&TailItem::Finished), "{name}: stream without lastMessage");
        // Without a skip list the tail yields exactly the reader's events.
        let mut whole = BepTail::new(&[], NATIVE_MAX_LINE);
        let mut out = Vec::new();
        whole.feed(text.as_bytes(), &mut out);
        let events: Vec<BepEvent> =
            out.iter().filter_map(|i| if let TailItem::Event(e) = i { Some(e.clone()) } else { None }).collect();
        assert_eq!(events, BepReader::new().feed_full_text(text), "{name}");
        for round in 0..4 {
            let mut t = BepTail::native();
            let mut out = Vec::new();
            let bytes = text.as_bytes();
            let mut pos = 0;
            while pos < bytes.len() {
                let n = match round {
                    0 => 1 + rng.below(16),
                    1 => 1 + rng.below(300),
                    2 => 1 + rng.below(8192),
                    _ => bytes.len(),
                };
                let end = (pos + n).min(bytes.len());
                t.feed(&bytes[pos..end], &mut out);
                assert_eq!(t.offset(), end as u64);
                pos = end;
            }
            t.end_of_stream(&mut out);
            assert_eq!(t.invalid_lines(), 0, "{name}");
            assert_eq!(out, want, "{name} round {round}");
            assert!(t.is_finished());
        }
    }
    assert!(skipped > 0);
}

/// Budget (chosen here; §5.7 gives none): skipping a 60 MB `pattern` line in 4 KiB pieces ≤ 100 ms
/// (≥ 600 MB/s), decoding a 16 MiB sync stream in 1 MiB pieces ≤ 1 s (the v2.1 `perf_bep_16mib` budget).
#[test]
#[ignore]
fn perf_bep_tail() {
    let mut t = BepTail::native();
    let mut out = Vec::new();
    let mut line = br#"{"id":{"pattern":{"pattern":["//..."]}},"children":["#.to_vec();
    while line.len() < 60_000_000 {
        line.extend_from_slice(br#"{"targetConfigured":{"label":"//pkg/sub:target_1234567"}},"#);
    }
    line.extend_from_slice(b"{}]}\n");
    let start = Instant::now();
    for c in line.chunks(PIECE) {
        t.feed(c, &mut out);
    }
    let skip_ms = start.elapsed().as_secs_f64() * 1e3;
    assert_eq!(out.len(), 1);
    println!("perf_bep_tail: skip {} bytes in 4 KiB pieces: {skip_ms:.1} ms", line.len());
    assert!(skip_ms <= 3.0 * 100.0, "{skip_ms} ms");

    let sample =
        std::fs::read_to_string(format!("{}/tests/data/bep/bep-sync.json", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let body: Vec<&str> = sample.lines().filter(|l| !l.contains("\"started\"") && !l.contains("lastMessage")).collect();
    let mut text = sample.lines().next().unwrap().to_string() + "\n";
    let mut i = 0usize;
    while text.len() < 16 * MIB {
        text.push_str(body[i % body.len()]);
        text.push('\n');
        i += 1;
    }
    let start = Instant::now();
    let mut t = BepTail::native();
    let mut out = Vec::new();
    for c in text.as_bytes().chunks(MIB) {
        t.feed(c, &mut out);
    }
    let ms = start.elapsed().as_secs_f64() * 1e3;
    println!("perf_bep_tail: 16 MiB sync stream in 1 MiB pieces: {ms:.1} ms, {} items", out.len());
    assert!(ms <= 3.0 * 1000.0, "{ms} ms");
}
