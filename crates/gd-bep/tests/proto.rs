//! WP29 acceptance (docs/DESIGN-v3-daemon.md §12): binary BEP decodes record-identically to BEP JSON on recorded
//! fixtures — one Bazel invocation per file pair with both `--build_event_json_file` and `--build_event_binary_file`,
//! Bazel 7.5.0 / 8.2.0 / 9.3.3 on fixtures/ws-minimal (build, build error, tests incl. cached/sharded/flaky/timeout, the
//! intellij-aspect sync; recorded by `crates/gd-bazel-cli/tests/data/proto/record.sh`) — and at ≥ 300 MB/s per core
//! (`perf_*`, release, asserted at 3×).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::path::{Path, PathBuf};
use std::time::Instant;

use gd_bep::proto::{BepProtoTail, decode_all};
use gd_bep::tail::{BepTail, TailItem};
use gd_bep::{BepModel, BepReader, Payload};

const VERSIONS: &[&str] = &["7.5.0", "8.2.0", "9.3.3"];
const RUNS: &[&str] =
    &["build-all", "build-error", "test", "test-cached", "test-sharded", "test-flaky", "test-timeout", "sync"];

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/proto")
}

fn pair(v: &str, run: &str) -> (String, Vec<u8>) {
    let base = dir().join(format!("bazel-{v}/{run}"));
    (std::fs::read_to_string(base.with_extension("json")).unwrap(), std::fs::read(base.with_extension("bin")).unwrap())
}

/// Items with the byte counts removed (a skipped JSON line and its binary message differ in length).
fn shape(items: Vec<TailItem>) -> Vec<TailItem> {
    items
        .into_iter()
        .map(|i| match i {
            TailItem::Skipped { id_kind, .. } => TailItem::Skipped { id_kind, bytes: 0 },
            TailItem::TooLarge { id_kind, .. } => TailItem::TooLarge { id_kind, bytes: 0 },
            other => other,
        })
        .collect()
}

/// The items as a multiset (sorted by their debug form).
fn sorted<T: std::fmt::Debug>(items: &[T]) -> Vec<String> {
    let mut v: Vec<String> = items.iter().map(|i| format!("{i:?}")).collect();
    v.sort();
    v
}

#[test]
fn recorded_binary_bep_is_record_identical_to_json() {
    let mut events = 0;
    let mut kinds = std::collections::BTreeSet::new();
    for v in VERSIONS {
        for run in RUNS {
            let (json, bin) = pair(v, run);
            let mut r = BepReader::new();
            let from_json = r.feed_full_text(&json);
            assert_eq!(r.invalid_lines(), 0, "{v}/{run}");
            let from_bin = decode_all(&bin);
            assert!(from_json.len() > 10, "{v}/{run}");
            assert_eq!(from_bin.len(), from_json.len(), "{v}/{run}: event count");
            // Each transport serialises on its own: BEP only orders an event after its parent (announced child), so
            // the two files hold the same events in a different interleaving. Compare them as multisets, and the
            // first (`started`) and last (`lastMessage`) events in place.
            assert_eq!(sorted(&from_bin), sorted(&from_json), "{v}/{run}: events");
            assert_eq!(from_bin.first(), from_json.first(), "{v}/{run}");
            assert_eq!(from_bin.last(), from_json.last(), "{v}/{run}");
            assert!(from_bin.last().unwrap().last, "{v}/{run}: lastMessage");
            events += from_bin.len();
            kinds.extend(from_bin.iter().map(|e| match &e.payload {
                Payload::Other(k) => format!("Other({k})"),
                p => format!("{p:?}").split([' ', '{', '(']).next().unwrap().to_string(),
            }));
        }
    }
    assert!(events > 1000, "{events}");
    // The recordings reach every payload the decoders map (Aborted: the failing builds; Configuration, NamedSet, …).
    for k in [
        "Started",
        "OptionsParsed",
        "Progress",
        "NamedSet",
        "TargetConfigured",
        "TargetCompleted",
        "ActionCompleted",
        "TestResult",
        "TestSummary",
        "Aborted",
        "Finished",
        "Configuration",
    ] {
        assert!(kinds.contains(k), "no {k} event in the recordings: {kinds:?}");
    }
}

/// The daemon's tails agree: `BepProtoTail` over the binary file yields what `BepTail` yields over the JSON file
/// (same skips, same events, `Finished`), whatever the read chunking.
#[test]
fn binary_tail_matches_json_tail() {
    for v in VERSIONS {
        for run in RUNS {
            let (json, bin) = pair(v, run);
            let mut jt = BepTail::native();
            let mut jitems = Vec::new();
            jt.feed(json.as_bytes(), &mut jitems);
            jt.end_of_stream(&mut jitems);
            let jitems = shape(jitems);
            assert!(jitems.iter().any(|i| matches!(i, TailItem::Skipped { .. })), "{v}/{run}");
            for chunk in [1usize, 7, 300, 4096, bin.len()] {
                let mut bt = BepProtoTail::native();
                let mut bitems = Vec::new();
                for c in bin.chunks(chunk) {
                    bt.feed(c, &mut bitems);
                }
                bt.end_of_stream(&mut bitems);
                let bitems = shape(bitems);
                assert_eq!(sorted(&bitems), sorted(&jitems), "{v}/{run} chunk {chunk}");
                assert_eq!(bitems.last(), Some(&TailItem::Finished));
                assert!(bt.is_finished());
                assert_eq!(bt.invalid_events(), 0);
                assert_eq!(bt.offset(), bin.len() as u64);
            }
        }
    }
}

/// What the plugin and the daemon compute from the events is the same (output groups, roots, tests, exit).
#[test]
fn models_agree() {
    for v in VERSIONS {
        for run in RUNS {
            let (json, bin) = pair(v, run);
            let mut mj = BepModel::new();
            for e in BepReader::new().feed_full_text(&json) {
                mj.apply(&e);
            }
            let mut mb = BepModel::new();
            for e in decode_all(&bin) {
                mb.apply(&e);
            }
            // Event order differs between the files (see above), so compare what the model answers, order-free.
            for group in ["default", "intellij-info"] {
                assert_eq!(sorted(&mb.output_group_files(group)), sorted(&mj.output_group_files(group)), "{v}/{run}");
            }
            if *run == "sync" {
                assert!(!mb.output_group_files("intellij-info").is_empty(), "{v}: sync without info files");
            }
            assert_eq!(sorted(&mb.root_labels()), sorted(&mj.root_labels()), "{v}/{run}");
            assert_eq!(sorted(&mb.test_results()), sorted(&mj.test_results()), "{v}/{run}");
            assert_eq!(sorted(&mb.test_summaries()), sorted(&mj.test_summaries()), "{v}/{run}");
            assert_eq!(sorted(&mb.failed_actions()), sorted(&mj.failed_actions()), "{v}/{run}");
            assert_eq!(sorted(&mb.failure_notes()), sorted(&mj.failure_notes()), "{v}/{run}");
            assert_eq!(mb.cmd_line(), mj.cmd_line(), "{v}/{run}");
            assert_eq!(mb.started(), mj.started(), "{v}/{run}");
            assert_eq!(mb.exit(), mj.exit());
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// perf (scripts/perf.sh gd-bep; release; asserted at 3× the §12 WP29 budget of 300 MB/s per core)
// ---------------------------------------------------------------------------------------------------------------

/// ≥ 64 MiB of recorded Bazel 8.2.0 binary BEP (the sync and test streams repeated; `started`/last events kept once).
fn big_stream() -> Vec<u8> {
    let mut sample = Vec::new();
    for run in ["sync", "build-all", "test", "test-sharded"] {
        sample.extend(std::fs::read(dir().join(format!("bazel-8.2.0/{run}.bin"))).unwrap());
    }
    let mut out = Vec::with_capacity(64 << 20);
    while out.len() < 64 << 20 {
        out.extend_from_slice(&sample);
    }
    out
}

#[test]
#[ignore]
fn perf_bep_proto_decode_64mib() {
    let s = big_stream();
    let mut best = f64::MAX;
    let mut events = 0;
    for _ in 0..3 {
        let t = Instant::now();
        let mut tail = BepProtoTail::new(&[], usize::MAX);
        let mut out = Vec::new();
        events = 0;
        for c in s.chunks(1 << 20) {
            tail.feed(c, &mut out);
            events += out.len();
            out.clear();
        }
        best = best.min(t.elapsed().as_secs_f64());
    }
    let mbps = s.len() as f64 / 1e6 / best;
    // The JSON tail over the same events, for comparison.
    let json: String = ["sync", "build-all", "test", "test-sharded"]
        .iter()
        .map(|r| std::fs::read_to_string(dir().join(format!("bazel-8.2.0/{r}.json"))).unwrap())
        .collect();
    let mut jbig = String::new();
    while jbig.len() < 128 << 20 {
        jbig.push_str(&json);
    }
    let t = Instant::now();
    let mut jt = BepTail::new(&[], usize::MAX);
    let mut out = Vec::new();
    let mut jevents = 0;
    for c in jbig.as_bytes().chunks(1 << 20) {
        jt.feed(c, &mut out);
        jevents += out.len();
        out.clear();
    }
    let js = t.elapsed().as_secs_f64();
    println!(
        "perf_bep_proto_decode_64mib: binary {} B, {events} events: {:.0} ms = {mbps:.0} MB/s ({:.2} µs/event); JSON {} B, \
         {jevents} events: {:.0} ms = {:.0} MB/s ({:.2} µs/event)",
        s.len(),
        best * 1e3,
        best * 1e6 / events as f64,
        jbig.len(),
        js * 1e3,
        jbig.len() as f64 / 1e6 / js,
        js * 1e6 / jevents as f64
    );
    assert!(mbps >= 300.0 / 3.0, "{mbps:.0} MB/s");
}

/// Ref: the research's binary BEP of the aspect build over the synthetic 1 M workspace (`/tmp/gd-scale/bep1m.bin`,
/// 1.0 GB, scale-millions §1.3) through the daemon's tail (native skip list); skipped when absent (`GD_SCALE_DIR`).
#[test]
#[ignore]
fn perf_bep_proto_r1m_aspect_build() {
    let d = PathBuf::from(std::env::var("GD_SCALE_DIR").unwrap_or_else(|_| "/tmp/gd-scale".into()));
    for name in ["bep100k.bin", "bep1m.bin"] {
        let p = d.join(name);
        let Ok(bytes) = std::fs::read(&p) else {
            println!("perf_bep_proto_r1m_aspect_build: skipped ({} not found)", p.display());
            continue;
        };
        let t = Instant::now();
        let mut tail = BepProtoTail::native();
        let mut out = Vec::new();
        let (mut events, mut skipped, mut skipped_bytes, mut named, mut files) = (0u64, 0u64, 0u64, 0u64, 0u64);
        for c in bytes.chunks(1 << 20) {
            tail.feed(c, &mut out);
            for i in out.drain(..) {
                match i {
                    TailItem::Event(e) => {
                        events += 1;
                        if let Payload::NamedSet { files: f, .. } = &e.payload {
                            named += 1;
                            files += f.len() as u64;
                        }
                    }
                    TailItem::Skipped { bytes, .. } => {
                        skipped += 1;
                        skipped_bytes += bytes;
                    }
                    TailItem::TooLarge { .. } => panic!("too large"),
                    TailItem::Finished => {}
                }
            }
        }
        let s = t.elapsed().as_secs_f64();
        let decoded = bytes.len() as u64 - skipped_bytes;
        println!(
            "perf_bep_proto_r1m_aspect_build: {name}: {} B in {:.0} ms = {:.0} MB/s overall, {:.0} MB/s of decoded \
             events ({events} events, {named} named sets, {files} files; {skipped} skipped events, {skipped_bytes} B); \
             peak buffer {} B; finished {}",
            bytes.len(),
            s * 1e3,
            bytes.len() as f64 / 1e6 / s,
            decoded as f64 / 1e6 / s,
            tail.buffer_capacity(),
            tail.is_finished()
        );
        assert!(decoded as f64 / 1e6 / s >= 100.0);
    }
}
