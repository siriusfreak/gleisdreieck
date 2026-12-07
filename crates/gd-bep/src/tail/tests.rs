//! Unit tests of the line-head helpers and the state machine on small inputs (acceptance-size inputs and recorded
//! streams are in `tests/tail.rs`).

use super::*;
use crate::Payload;

fn feed_all(t: &mut BepTail, text: &str, piece: usize) -> Vec<TailItem> {
    let mut out = Vec::new();
    for c in text.as_bytes().chunks(piece.max(1)) {
        t.feed(c, &mut out);
    }
    out
}

#[test]
fn id_kind_from_head() {
    assert_eq!(id_kind(br#"{"id":{"pattern":{"pattern":["//..."]}},"children":[]}"#).as_deref(), Some("pattern"));
    assert_eq!(id_kind(br#"  { "id" : { "progress" : {"opaqueCount":1}}}"#).as_deref(), Some("progress"));
    assert_eq!(id_kind(br#"{"id":{"started":{}},"children":[{"pattern":{}}]}"#).as_deref(), Some("started"));
    // `id` not first: the first `"id":{"` in the head.
    assert_eq!(id_kind(br#"{"children":[],"id":{"namedSet":{"id":"3"}}}"#).as_deref(), Some("namedSet"));
    // A truncated head, no id, an escaped key, not an object.
    assert_eq!(id_kind(br#"{"id":{"patt"#), None);
    assert_eq!(id_kind(br#"{"children":[]}"#), None);
    assert_eq!(id_kind(br#"{"id":{"a\"b":{}}}"#), None);
    assert_eq!(id_kind(br#"{"id":{"":{}}}"#), None);
    assert_eq!(id_kind(b"[1,2]"), None);
    assert_eq!(id_kind(b""), None);
}

#[test]
fn last_message_in_head() {
    assert!(has_last_message(br#"{"id":{"buildToolLogs":{}},"lastMessage":true,"buildToolLogs":{}}"#));
    assert!(has_last_message(br#"{"id":{"x":{}}, "lastMessage" : true}"#));
    assert!(!has_last_message(br#"{"id":{"x":{}},"lastMessage":false}"#));
    assert!(!has_last_message(br#"{"id":{"x":{}}}"#));
}

macro_rules! progress_line {
    () => {
        r#"{"id":{"progress":{"opaqueCount":1}},"progress":{"stderr":"x"}}"#
    };
}
const PROGRESS: &str = progress_line!();

#[test]
fn small_lines_every_piece_size() {
    let text = concat!(
        r#"{"id":{"started":{}},"started":{"uuid":"u","command":"build","buildToolVersion":"8.2.0"}}"#,
        "\n",
        progress_line!(),
        "\n\n  \n",
        "not json\n",
        r#"{"id":{"namedSet":{"id":"0"}},"namedSetOfFiles":{"files":[{"name":"a/0.intellij-info.txt"}]}}"#,
        "\r\n",
        r#"{"id":{"buildToolLogs":{}},"lastMessage":true,"buildToolLogs":{"log":[]}}"#,
        "\n"
    );
    for piece in [1, 2, 3, 7, 64, 255, 256, 257, 4096] {
        let mut t = BepTail::new(SKIP_KINDS, 1 << 20);
        let out = feed_all(&mut t, text, piece);
        assert_eq!(t.offset(), text.len() as u64, "piece {piece}");
        assert_eq!(t.invalid_lines(), 1, "piece {piece}");
        assert!(t.is_finished());
        assert_eq!(out.len(), 5, "piece {piece}: {out:?}");
        assert!(matches!(&out[0], TailItem::Event(e) if matches!(e.payload, Payload::Started { .. })));
        assert_eq!(out[1], TailItem::Skipped { id_kind: "progress".into(), bytes: PROGRESS.len() as u64 });
        match &out[2] {
            TailItem::Event(e) => match &e.payload {
                Payload::NamedSet { id, files, .. } => {
                    assert_eq!(id, "0");
                    assert_eq!(files[0].name, "a/0.intellij-info.txt");
                }
                p => panic!("{p:?}"),
            },
            i => panic!("{i:?}"),
        }
        assert!(matches!(&out[3], TailItem::Event(e) if e.last));
        assert_eq!(out[4], TailItem::Finished);
    }
}

#[test]
fn partial_line_waits_and_end_of_stream_flushes() {
    let line = r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"SUCCESS"}}}"#;
    let mut t = BepTail::new(SKIP_KINDS, 1 << 20);
    let mut out = Vec::new();
    t.feed(line.as_bytes(), &mut out);
    assert!(out.is_empty(), "an unterminated line waits for its newline");
    t.end_of_stream(&mut out);
    assert!(matches!(&out[..], [TailItem::Event(e)] if matches!(e.payload, Payload::Finished { exit_code: 0, .. })));
    // Nothing pending: end_of_stream is a no-op, repeatedly.
    t.end_of_stream(&mut out);
    assert_eq!(out.len(), 1);
}

#[test]
fn too_large_small_limit_and_skip_list() {
    // max_line below HEAD_BYTES; a custom skip list without `progress`.
    let big = format!(
        r#"{{"id":{{"namedSet":{{"id":"1"}}}},"namedSetOfFiles":{{"files":[{{"name":"{}"}}]}}}}"#,
        "x".repeat(400)
    );
    let small = r#"{"id":{"progress":{}},"progress":{"stderr":"e"}}"#;
    let text = format!("{big}\n{small}\n{big}");
    for piece in [1, 10, 100, 1000] {
        let mut t = BepTail::new(&["pattern"], 100);
        let mut out = feed_all(&mut t, &text, piece);
        t.end_of_stream(&mut out);
        assert_eq!(out.len(), 3, "{out:?}");
        assert_eq!(out[0], TailItem::TooLarge { id_kind: "namedSet".into(), bytes: big.len() as u64 });
        assert!(
            matches!(&out[1], TailItem::Event(e) if matches!(&e.payload, Payload::Progress { stderr, .. } if stderr == "e"))
        );
        assert_eq!(out[2], TailItem::TooLarge { id_kind: "namedSet".into(), bytes: big.len() as u64 });
        assert!(t.buffer_capacity() <= HEAD_BYTES + 1000);
    }
}

#[test]
fn skipped_last_message_finishes() {
    let line =
        format!(r#"{{"id":{{"progress":{{}}}},"lastMessage":true,"progress":{{"stderr":"{}"}}}}"#, "y".repeat(600));
    let mut t = BepTail::native();
    let out = feed_all(&mut t, &format!("{line}\n"), 50);
    assert_eq!(
        out,
        vec![TailItem::Skipped { id_kind: "progress".into(), bytes: line.len() as u64 }, TailItem::Finished]
    );
    assert!(t.is_finished());
}

#[test]
fn unknown_kind_is_materialised() {
    // No recognisable id kind: decoded normally (here: not an event object → invalid, never skipped).
    let mut t = BepTail::native();
    let mut out = Vec::new();
    t.feed(b"{\"x\":1}\n[1]\n", &mut out);
    assert_eq!(t.invalid_lines(), 1);
    assert!(
        matches!(&out[..], [TailItem::Event(e)] if matches!(&e.payload, Payload::Other(k) if k.is_empty())),
        "{out:?}"
    );
}
