//! Every BEP stream recorded by WP0.5 under `fixtures/recorded/bazel-*/**/bep-*.json` (Bazel 7.5, 8.2, 9.3) decodes
//! completely — also when fed in random chunks — and the model's answers are consistent with the events.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::path::{Path, PathBuf};

use gd_bep::{BepModel, BepReader, Payload};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(&p, out);
        } else if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("bep") && n.ends_with(".json")) {
            out.push(p);
        }
    }
}

#[test]
fn wp05_recorded_streams_decode_completely() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/recorded");
    let mut files = Vec::new();
    collect(&root, &mut files);
    files.sort();
    if files.is_empty() {
        eprintln!("no recorded BEP fixtures under {}", root.display());
        return;
    }
    for path in files {
        let name = path.display().to_string();
        let text = std::fs::read_to_string(&path).unwrap();
        let mut reader = BepReader::new();
        let events = reader.feed_full_text(&text);
        assert_eq!(reader.invalid_lines(), 0, "{name}");
        assert_eq!(reader.consumed(), text.len(), "{name}");
        assert_eq!(events.len(), text.lines().filter(|l| !l.trim().is_empty()).count(), "{name}");
        assert!(events.last().is_some_and(|e| e.last), "{name}: lastMessage");
        assert!(events.iter().all(|e| !matches!(&e.payload, Payload::Other(k) if k.is_empty())), "{name}: id kind");

        // Random chunking gives the same events.
        let mut rng = gd_core::testutil::Lcg::new(text.len() as u64);
        let mut r = BepReader::new();
        let mut got = Vec::new();
        let mut end = 0;
        while end < text.len() {
            end = (end + 1 + rng.below(2048)).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            got.extend(r.feed_full_text(text.get(..end).unwrap()));
        }
        assert_eq!(got, events, "{name}: chunked");

        let mut model = BepModel::new();
        for e in &events {
            model.apply(e);
        }
        assert!(model.exit().is_some(), "{name}: finished");
        assert!(model.started().is_some(), "{name}: started");
        assert!(model.cmd_line().is_some_and(|c| !c.is_empty()), "{name}: options");
        let exec_root = "/OB/execroot/_main";
        // Every TestResult with a test.xml output yields a location.
        let with_xml = model
            .test_results()
            .iter()
            .filter(
                |p| matches!(p, Payload::TestResult { outputs, .. } if outputs.iter().any(|f| f.name == "test.xml")),
            )
            .count();
        assert_eq!(model.test_xml_locations(exec_root).len(), with_xml, "{name}");
        // (The 9.3.3 multilang sync failed analysis and has no output groups.)
        if name.ends_with("bep-sync.json") && model.exit().is_some_and(|(code, _)| code == 0) {
            let infos = model.output_group_files("intellij-info");
            assert!(!infos.is_empty(), "{name}: intellij-info");
            assert!(
                infos
                    .iter()
                    .all(|f| gd_bep::file_path(f, exec_root).is_some_and(|p| p.ends_with(".intellij-info.txt"))),
                "{name}"
            );
        }
        for (label, msg) in model.failure_notes() {
            assert!(!msg.is_empty(), "{name}: {label:?}");
        }
    }
}
