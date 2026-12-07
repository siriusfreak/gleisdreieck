//! WP29 acceptance (docs/DESIGN-v3-daemon.md §12): the `streamed_proto` decoder is record-identical to the
//! `streamed_jsonproto` path on recorded fixtures — the same query run twice by real Bazel 7.5.0 / 8.2.0 / 9.3.3, once
//! per output format (`tests/data/proto/record.sh`, files `tests/data/proto/bazel-<v>/<ws>-<query>.{ndjson,bin}`) — and
//! decodes ≥ 300 MB/s per core (`perf_*`, release, asserted at 3×: ≥ 100 MB/s).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::path::{Path, PathBuf};
use std::time::Instant;

use gd_bazel_cli::query_out::{AttrValue, QueryTarget, TargetKindQ, parse_streamed_jsonproto_line};
use gd_bazel_cli::query_proto::{
    ProtoItem, ProtoRecord, StreamedProtoReader, decode_target_view, parse_streamed_proto,
};

const VERSIONS: &[&str] = &["7.5.0", "8.2.0", "9.3.3"];
const QUERIES: &[&str] = &["proto-all", "proto-index", "proto-quick", "minimal-all", "minimal-index", "minimal-quick"];

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/proto")
}

fn targets_of(items: Vec<ProtoItem>) -> Vec<QueryTarget> {
    items
        .into_iter()
        .map(|i| match i {
            ProtoItem::Target(t) => t,
            other => panic!("not a target: {other:?}"),
        })
        .collect()
}

fn json_targets(text: &str) -> Vec<QueryTarget> {
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| parse_streamed_jsonproto_line(l).unwrap()).collect()
}

/// Every recorded pair decodes to the same records; `--order_output=no` queries are compared as sorted sets.
#[test]
fn recorded_binary_is_record_identical_to_json() {
    let mut pairs = 0;
    let mut records = 0;
    for v in VERSIONS {
        for q in QUERIES {
            let base = dir().join(format!("bazel-{v}/{q}"));
            let json = std::fs::read_to_string(base.with_extension("ndjson")).unwrap();
            let bin = std::fs::read(base.with_extension("bin")).unwrap();
            let mut from_json = json_targets(&json);
            let mut from_bin = targets_of(parse_streamed_proto(&bin));
            assert!(!from_json.is_empty(), "{v}/{q}: empty");
            if q.ends_with("-index") {
                from_json.sort_by(|a, b| a.label.cmp(&b.label));
                from_bin.sort_by(|a, b| a.label.cmp(&b.label));
            }
            assert_eq!(from_bin.len(), from_json.len(), "{v}/{q}");
            for (b, j) in from_bin.iter().zip(&from_json) {
                assert_eq!(b, j, "{v}/{q}");
            }
            pairs += 1;
            records += from_bin.len();
        }
    }
    assert_eq!(pairs, VERSIONS.len() * QUERIES.len());
    assert!(records > 400, "{records}");
}

/// The fixtures exercise what the decoder must handle: every Target kind, every attribute type the JSON path maps,
/// select() (flattened by Bazel), macros, `$`-attributes, non-ASCII strings.
#[test]
fn recorded_fixtures_cover_kinds_and_attribute_types() {
    for v in VERSIONS {
        let bin = std::fs::read(dir().join(format!("bazel-{v}/proto-all.bin"))).unwrap();
        let ts = targets_of(parse_streamed_proto(&bin));
        let kinds: std::collections::BTreeSet<_> = ts.iter().map(|t| format!("{:?}", t.kind)).collect();
        for k in ["Rule", "SourceFile", "GeneratedFile", "PackageGroup", "Other"] {
            assert!(kinds.contains(k), "{v}: no {k} in {kinds:?}");
        }
        let every = ts.iter().find(|t| t.label == "@@//:everything").unwrap();
        assert_eq!(every.attrs["i"], AttrValue::Int(-42));
        assert_eq!(every.attrs["b"], AttrValue::Bool(true));
        // Bazel 7 keeps BUILD file text as Latin-1 internally and prints non-ASCII double-encoded — identically in
        // both formats (the decoders pass strings through unchanged); Bazel 8+ prints proper UTF-8.
        let s = if v.starts_with("7.") { "Gr\u{c3}\u{bc}\u{c3}\u{9f}e" } else { "Grüße" };
        assert_eq!(every.attrs["s"], AttrValue::Str(format!("{s}, \"quoted\" \\ back")), "{v}");
        assert_eq!(every.attrs["sl"], AttrValue::Strings(vec!["a".into(), "b".into(), "a".into()]));
        assert_eq!(every.attrs["o"], AttrValue::Str("@@//:everything.out".into()));
        assert!(matches!(&every.attrs["ol"], AttrValue::Labels(l) if l.len() == 2));
        for dict in ["sd", "sld", "ld", "il"] {
            assert_eq!(every.attrs[dict], AttrValue::Other, "{v}: {dict}");
        }
        let sel = ts.iter().find(|t| t.label == "@@//:selects").unwrap();
        assert!(matches!(&sel.attrs["ll"], AttrValue::Labels(l) if l.contains(&"@@//sub:other".to_string())), "{v}");
        let mac = ts.iter().find(|t| t.label == "@@//:mac_b").unwrap();
        assert_eq!(mac.attrs["generator_function"], AttrValue::Str("kitchen_macro".into()));
        // The raw view sees the `$`-attributes the owned form drops.
        let mut r = StreamedProtoReader::native();
        let mut dollar = 0;
        r.feed_views(&bin, &mut |rec| {
            if let ProtoRecord::Target(t) = rec {
                dollar += t.attrs().filter(|a| a.as_ref().unwrap().name.starts_with('$')).count();
            }
        });
        assert!(dollar > 0, "{v}");
    }
}

/// Bazel's stdout arrives in arbitrary pieces: every chunk size gives the same records, nothing invalid.
#[test]
fn recorded_streams_in_chunks() {
    for v in VERSIONS {
        let bin = std::fs::read(dir().join(format!("bazel-{v}/minimal-all.bin"))).unwrap();
        let whole = parse_streamed_proto(&bin);
        for chunk in [1usize, 2, 3, 5, 64, 1000, 4096] {
            let mut r = StreamedProtoReader::native();
            let mut out = Vec::new();
            for c in bin.chunks(chunk) {
                r.feed(c, &mut out);
            }
            r.finish(&mut out);
            assert_eq!(out, whole, "{v} chunk {chunk}");
            assert_eq!((r.invalid(), r.too_large()), (0, 0));
        }
        // A tiny record limit: the big records become TooLarge with their label, the rest still decodes.
        let mut r = StreamedProtoReader::new(200);
        let mut out = Vec::new();
        r.feed(&bin, &mut out);
        r.finish(&mut out);
        assert_eq!(out.len(), whole.len());
        for (o, w) in out.iter().zip(&whole) {
            match (o, w) {
                (ProtoItem::TooLarge { label, bytes }, ProtoItem::Target(t)) => {
                    assert_eq!(label.as_deref(), Some(t.label.as_str()));
                    assert!(*bytes > 200);
                }
                (a, b) => assert_eq!(a, b),
            }
        }
        assert!(r.too_large() > 0);
    }
}

/// The T1 index shape keeps only the requested attributes, with relative locations.
#[test]
fn index_shape_is_what_t1_reads() {
    let bin = std::fs::read(dir().join("bazel-8.2.0/proto-index.bin")).unwrap();
    for t in targets_of(parse_streamed_proto(&bin)) {
        assert_eq!(t.kind, TargetKindQ::Rule);
        assert!(t.location.as_deref().is_some_and(|l| !l.starts_with('/')), "{t:?}");
        for k in t.attrs.keys() {
            assert!(
                gd_bazel_cli::QUICK_SYNC_ATTRS
                    .split(',')
                    .chain(["generator_function", "data", "outs", "out"])
                    .any(|a| a == k),
                "{k}"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// perf (scripts/perf.sh gd-bazel-cli; release; asserted at 3× the §12 WP29 budget of 300 MB/s per core)
// ---------------------------------------------------------------------------------------------------------------

/// ≥ 64 MiB of real Bazel 8.2.0 records (the recorded T1-shape and full-attribute outputs, repeated).
fn big_stream() -> Vec<u8> {
    let mut sample = Vec::new();
    for q in ["proto-index", "minimal-index", "proto-all", "minimal-all"] {
        sample.extend(std::fs::read(dir().join(format!("bazel-8.2.0/{q}.bin"))).unwrap());
    }
    let mut out = Vec::with_capacity(64 << 20);
    while out.len() < 64 << 20 {
        out.extend_from_slice(&sample);
    }
    out
}

fn throughput(bytes: usize, secs: f64) -> f64 {
    bytes as f64 / 1e6 / secs
}

#[test]
#[ignore]
fn perf_query_proto_decode_64mib() {
    let s = big_stream();
    // Borrowed views, every attribute and list item visited (the T1 indexer's path).
    let mut best_view = f64::MAX;
    let mut best_owned = f64::MAX;
    let (mut n, mut items) = (0u64, 0u64);
    for _ in 0..3 {
        let t = Instant::now();
        let mut r = StreamedProtoReader::native();
        items = 0;
        for c in s.chunks(1 << 20) {
            r.feed_views(c, &mut |rec| {
                if let ProtoRecord::Target(v) = rec {
                    for a in v.attrs() {
                        let a = a.unwrap();
                        items += a.strings().count() as u64 + 1;
                    }
                }
            });
        }
        best_view = best_view.min(t.elapsed().as_secs_f64());
        n = r.targets();
        let t = Instant::now();
        let mut r = StreamedProtoReader::native();
        let mut out = Vec::new();
        for c in s.chunks(1 << 20) {
            r.feed(c, &mut out);
            out.clear();
        }
        best_owned = best_owned.min(t.elapsed().as_secs_f64());
    }
    let (v, o) = (throughput(s.len(), best_view), throughput(s.len(), best_owned));
    println!(
        "perf_query_proto_decode_64mib: {} bytes, {n} targets, {items} attributes + list items: views {v:.0} MB/s ({:.0} ms), owned QueryTarget {o:.0} MB/s ({:.0} ms)",
        s.len(),
        best_view * 1e3,
        best_owned * 1e3
    );
    assert!(v >= 300.0 / 3.0, "views {v:.0} MB/s");
    assert!(o >= 300.0 / 3.0, "owned {o:.0} MB/s");
}

/// `(label, record hash)` with `@@//` spelled `//`: the research's binary dump was taken without `--consistent_labels`
/// (its JSON twin with it); nothing else differs between the two runs.
fn canonical(t: &QueryTarget) -> (String, u64) {
    let text = serde_json::to_string(t).unwrap().replace("\"@@//", "\"//");
    (t.label.strip_prefix("@@").unwrap_or(&t.label).to_string(), gd_core::fnv1a64(text.as_bytes()))
}

/// Ref (§12 WP29): the research dumps of the synthetic 1 M workspace (`/tmp/gd-scale/out-1m-{sp,sjp}-attrs`, the same
/// query in both formats, docs/research/scale-millions.md §1.2) — record identity over 1 M records and throughput.
/// Skipped (with a message) when the files are absent; `GD_SCALE_DIR` overrides the directory.
#[test]
#[ignore]
fn perf_query_proto_r1m_dump() {
    let d = PathBuf::from(std::env::var("GD_SCALE_DIR").unwrap_or_else(|_| "/tmp/gd-scale".into()));
    let (bin_p, json_p) = (d.join("out-1m-sp-attrs"), d.join("out-1m-sjp-attrs"));
    if !bin_p.exists() || !json_p.exists() {
        println!("perf_query_proto_r1m_dump: skipped ({} not found)", bin_p.display());
        return;
    }
    let bin = std::fs::read(&bin_p).unwrap();
    let json = std::fs::read_to_string(&json_p).unwrap();
    let t = Instant::now();
    let mut r = StreamedProtoReader::native();
    let mut by_label = std::collections::HashMap::with_capacity(1_000_000);
    let mut decode = 0.0;
    let mut order = Vec::with_capacity(1_000_000);
    for c in bin.chunks(1 << 20) {
        let t0 = Instant::now();
        let mut out = Vec::new();
        r.feed(c, &mut out);
        decode += t0.elapsed().as_secs_f64();
        for i in out {
            let ProtoItem::Target(t) = i else { panic!("{i:?}") };
            let (label, h) = canonical(&t);
            order.push(gd_core::fnv1a64(label.as_bytes()));
            assert!(by_label.insert(label, h).is_none(), "duplicate label");
        }
    }
    let bin_total = t.elapsed().as_secs_f64();
    let mut jdecode = 0.0;
    let (mut n, mut same_order, mut differ) = (0usize, true, Vec::new());
    for (k, line) in json.lines().enumerate() {
        let t1 = Instant::now();
        let t = parse_streamed_jsonproto_line(line).unwrap();
        jdecode += t1.elapsed().as_secs_f64();
        n += 1;
        let (label, h) = canonical(&t);
        same_order &= order.get(k) == Some(&gd_core::fnv1a64(label.as_bytes()));
        if by_label.get(&label) != Some(&h) {
            differ.push(t);
        }
    }
    assert_eq!(n, by_label.len(), "record counts");
    if let Some(first) = differ.first() {
        let bin_form =
            targets_of(parse_streamed_proto(&bin)).into_iter().find(|t| canonical(t).0 == canonical(first).0);
        panic!("{} of {n} records differ; first: json {first:?}\nbinary {bin_form:?}", differ.len());
    }
    let v = {
        let t = Instant::now();
        let mut r = StreamedProtoReader::native();
        for c in bin.chunks(1 << 20) {
            r.feed_views(c, &mut |rec| {
                if let ProtoRecord::Target(v) = rec {
                    for a in v.attrs() {
                        let _ = a.unwrap().strings().count();
                    }
                }
            });
        }
        t.elapsed().as_secs_f64()
    };
    println!(
        "perf_query_proto_r1m_dump: {n} records identical (same order: {same_order}); streamed_proto {} B: views {:.0} ms \
         ({:.0} MB/s), owned {:.0} ms ({:.0} MB/s); streamed_jsonproto {} B: owned {:.0} ms ({:.0} MB/s); \
         (total incl. hashing {:.1} s)",
        bin.len(),
        v * 1e3,
        throughput(bin.len(), v),
        decode * 1e3,
        throughput(bin.len(), decode),
        json.len(),
        jdecode * 1e3,
        throughput(json.len(), jdecode),
        bin_total
    );
    assert!(throughput(bin.len(), v) >= 100.0);
    let _ = decode_target_view; // (the per-record API is exercised by the reader)
}
