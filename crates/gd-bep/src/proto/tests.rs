#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use super::*;
use crate::decode::decode_line;
use gd_core::testutil::Lcg;

/// Raw protobuf builder (field by field).
#[derive(Default, Clone)]
struct M(Vec<u8>);

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

impl M {
    fn new() -> Self {
        M(Vec::new())
    }
    fn key(mut self, f: u32, wt: u8) -> Self {
        put_varint(&mut self.0, (u64::from(f) << 3) | u64::from(wt));
        self
    }
    fn uint(self, f: u32, v: u64) -> Self {
        let mut s = self.key(f, WT_VARINT);
        put_varint(&mut s.0, v);
        s
    }
    fn int(self, f: u32, v: i64) -> Self {
        self.uint(f, v as u64)
    }
    fn bytes(self, f: u32, b: &[u8]) -> Self {
        let mut s = self.key(f, WT_LEN);
        put_varint(&mut s.0, b.len() as u64);
        s.0.extend_from_slice(b);
        s
    }
    fn str(self, f: u32, s: &str) -> Self {
        self.bytes(f, s.as_bytes())
    }
    fn msg(self, f: u32, m: M) -> Self {
        self.bytes(f, &m.0)
    }
    fn fixed64(self, f: u32) -> Self {
        let mut s = self.key(f, WT_I64);
        s.0.extend_from_slice(&[1; 8]);
        s
    }
    fn fixed32(self, f: u32) -> Self {
        let mut s = self.key(f, WT_I32);
        s.0.extend_from_slice(&[2; 4]);
        s
    }
    fn framed(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.0.len() as u64);
        out.extend_from_slice(&self.0);
        out
    }
}

/// `BuildEvent{id: {<variant>: v}}`.
fn ev(variant: u32, v: M) -> M {
    M::new().msg(1, M::new().msg(variant, v))
}

fn cfg(id: &str) -> M {
    M::new().str(1, id)
}

fn file(name: &str, uri: &str) -> M {
    M::new().str(1, name).str(2, uri).str(4, "bazel-out").str(4, "k8-fastbuild")
}

fn same(json: &str, bin: &M) {
    let j = decode_line(json).unwrap_or_else(|| panic!("json: {json}"));
    let b = decode_event(&bin.0).unwrap_or_else(|| panic!("bin for {json}"));
    assert_eq!(b, j, "{json}");
}

#[test]
fn every_payload_matches_the_json_decoder() {
    same(
        r#"{"id":{"started":{}},"started":{"uuid":"u-1","startTimeMillis":"1","buildToolVersion":"8.2.0","command":"build","workspaceDirectory":"/ws"}}"#,
        &ev(3, M::new()).msg(5, M::new().str(1, "u-1").uint(2, 1).str(3, "8.2.0").str(5, "build").str(7, "/ws")),
    );
    same(
        r#"{"id":{"optionsParsed":{}},"optionsParsed":{"startupOptions":["--x"],"cmdLine":["--keep_going","--a=b"],"toolTag":"t"}}"#,
        &ev(12, M::new()).msg(13, M::new().str(1, "--x").str(3, "--keep_going").str(3, "--a=b").str(6, "t")),
    );
    same(
        r#"{"id":{"progress":{"opaqueCount":3}},"progress":{"stdout":"out","stderr":"ERROR: x\n"}}"#,
        &ev(2, M::new().uint(1, 3)).msg(3, M::new().str(1, "out").str(2, "ERROR: x\n")),
    );
    same(
        r#"{"id":{"namedSet":{"id":"7"}},"namedSetOfFiles":{"files":[{"name":"a.txt","uri":"file:///x/a.txt","pathPrefix":["bazel-out","k8-fastbuild"]},{"name":"in","contents":"aGk="},{"name":"empty","contents":""}],"fileSets":[{"id":"3"},{"id":"4"}]}}"#,
        &ev(13, M::new().str(1, "7")).msg(
            15,
            M::new()
                .msg(1, file("a.txt", "file:///x/a.txt"))
                .msg(1, M::new().str(1, "in").bytes(3, b"hi"))
                .msg(1, M::new().str(1, "empty").bytes(3, b""))
                .msg(2, cfg("3"))
                .msg(2, cfg("4")),
        ),
    );
    same(
        r#"{"id":{"targetConfigured":{"label":"//a:b","aspect":"asp"}},"configured":{"targetKind":"java_library rule","testSize":"SMALL","tag":["manual","x"]}}"#,
        &ev(16, M::new().str(1, "//a:b").str(2, "asp"))
            .msg(18, M::new().str(1, "java_library rule").uint(2, 1).str(3, "manual").str(3, "x")),
    );
    same(
        r#"{"id":{"targetConfigured":{"label":"//a:c"}},"configured":{"targetKind":"source file"}}"#,
        &ev(16, M::new().str(1, "//a:c")).msg(18, M::new().str(1, "source file")),
    );
    same(
        r#"{"id":{"targetCompleted":{"label":"//a:b","configuration":{"id":"cfg1"},"aspect":"//.bazelbsp:a.bzl%x"}},"completed":{"success":true,"outputGroup":[{"name":"intellij-info","fileSets":[{"id":"0"}]},{"name":"other","fileSets":[{"id":"1"},{"id":"2"}],"incomplete":true}],"tag":["t"]}}"#,
        &ev(5, M::new().str(1, "//a:b").msg(3, cfg("cfg1")).str(2, "//.bazelbsp:a.bzl%x")).msg(
            8,
            M::new()
                .uint(1, 1)
                .msg(2, M::new().str(1, "intellij-info").msg(3, cfg("0")))
                .msg(2, M::new().str(1, "other").msg(3, cfg("1")).msg(3, cfg("2")).uint(4, 1))
                .str(3, "t"),
        ),
    );
    same(
        r#"{"id":{"targetCompleted":{"label":"//a:f","configuration":{"id":""}}},"completed":{}}"#,
        &ev(5, M::new().str(1, "//a:f").msg(3, cfg(""))).msg(8, M::new()),
    );
    same(
        r#"{"id":{"actionCompleted":{"primaryOutput":"bazel-out/x.o","label":"//a:b","configuration":{"id":"c"}}},"action":{"exitCode":1,"stderr":{"name":"stderr","contents":"ZXJyb3I6IHgK"},"type":"CppCompile","label":"//old:l"}}"#,
        &ev(6, M::new().str(1, "bazel-out/x.o").str(2, "//a:b").msg(3, cfg("c"))).msg(
            7,
            M::new()
                .uint(2, 1)
                .msg(4, M::new().str(1, "stderr").bytes(3, b"error: x\n"))
                .str(8, "CppCompile")
                .str(5, "//old:l"),
        ),
    );
    // The deprecated ActionExecuted.label is used when the id has none; a negative exit code survives.
    same(
        r#"{"id":{"actionCompleted":{"primaryOutput":"p"}},"action":{"success":true,"exitCode":-1,"label":"//old:l"}}"#,
        &ev(6, M::new().str(1, "p")).msg(7, M::new().uint(1, 1).int(2, -1).str(5, "//old:l")),
    );
    same(
        r#"{"id":{"testResult":{"label":"//t:t","run":2,"shard":1,"attempt":3,"configuration":{"id":"c"}}},"testResult":{"status":"FLAKY","cachedLocally":true,"testAttemptDurationMillis":"431","testActionOutput":[{"name":"test.log","uri":"file:///l"}],"executionInfo":{"strategy":"local","cachedRemotely":false}}}"#,
        &ev(8, M::new().str(1, "//t:t").uint(2, 2).uint(3, 1).uint(4, 3).msg(5, cfg("c"))).msg(
            10,
            M::new()
                .uint(5, 2)
                .uint(4, 1)
                .uint(3, 431)
                .msg(2, M::new().str(1, "test.log").str(2, "file:///l"))
                .msg(8, M::new().str(2, "local")),
        ),
    );
    same(
        r#"{"id":{"testResult":{"label":"//t:t"}},"testResult":{"status":"FAILED","testAttemptDuration":"1.500s","executionInfo":{"cachedRemotely":true,"hostname":"h"}}}"#,
        &ev(8, M::new().str(1, "//t:t")).msg(
            10,
            M::new()
                .uint(5, 4)
                .msg(11, M::new().uint(1, 1).uint(2, 500_000_000))
                .msg(8, M::new().uint(6, 1).str(3, "h")),
        ),
    );
    same(
        r#"{"id":{"testResult":{"label":"//t:t"}},"testResult":{"testAttemptDuration":"0.000431s"}}"#,
        &ev(8, M::new().str(1, "//t:t")).msg(10, M::new().msg(11, M::new().uint(2, 431_000))),
    );
    same(
        r#"{"id":{"testResult":{"label":"//t:t"}},"testResult":{"testAttemptDuration":"0s"}}"#,
        &ev(8, M::new().str(1, "//t:t")).msg(10, M::new().msg(11, M::new())),
    );
    same(
        r#"{"id":{"testResult":{"label":"//t:t"}},"testResult":{"testAttemptDuration":"-1.500s"}}"#,
        &ev(8, M::new().str(1, "//t:t")).msg(10, M::new().msg(11, M::new().int(1, -1).int(2, -500_000_000))),
    );
    same(
        r#"{"id":{"testSummary":{"label":"//t:t","configuration":{"id":"c"}}},"testSummary":{"overallStatus":"PASSED","totalRunCount":4,"runCount":2,"shardCount":2,"passed":[{"name":"a","uri":"file:///a"}],"failed":[{"name":"b","uri":"file:///b"}],"totalNumCached":1}}"#,
        &ev(7, M::new().str(1, "//t:t").msg(2, cfg("c"))).msg(
            9,
            M::new()
                .uint(5, 1)
                .uint(1, 4)
                .uint(10, 2)
                .uint(11, 2)
                .msg(3, M::new().str(1, "a").str(2, "file:///a"))
                .msg(4, M::new().str(1, "b").str(2, "file:///b"))
                .uint(6, 1),
        ),
    );
    for (kind, field, idmsg) in [
        ("targetConfigured", 16, M::new().str(1, "//a:x")),
        ("unconfiguredLabel", 19, M::new().str(1, "//a:x")),
        ("configuredLabel", 21, M::new().str(1, "//a:x").msg(2, cfg("c"))),
        ("testResult", 8, M::new().str(1, "//a:x").uint(2, 1)),
        ("targetCompleted", 5, M::new().str(1, "//a:x")),
    ] {
        let id_json = match kind {
            "configuredLabel" => r#"{"label":"//a:x","configuration":{"id":"c"}}"#,
            "testResult" => r#"{"label":"//a:x","run":1}"#,
            _ => r#"{"label":"//a:x"}"#,
        };
        same(
            &format!(r#"{{"id":{{"{kind}":{id_json}}},"aborted":{{"reason":"ANALYSIS_FAILURE","description":"no"}}}}"#),
            &ev(field, idmsg).msg(4, M::new().uint(1, 6).str(2, "no")),
        );
    }
    same(
        r#"{"id":{"pattern":{"pattern":["","//p/..."]}},"aborted":{"reason":"LOADING_FAILURE"}}"#,
        &ev(4, M::new().str(1, "").str(1, "//p/...")).msg(4, M::new().uint(1, 5)),
    );
    same(
        r#"{"id":{"patternSkipped":{"pattern":["//q"]}},"aborted":{}}"#,
        &ev(10, M::new().str(1, "//q")).msg(4, M::new()),
    );
    same(
        r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"BUILD_FAILURE","code":1},"finishTimeMillis":"5"}}"#,
        &ev(9, M::new()).msg(14, M::new().msg(3, M::new().str(1, "BUILD_FAILURE").uint(2, 1)).uint(2, 5)),
    );
    same(
        r#"{"id":{"buildFinished":{}},"finished":{"overallSuccess":true,"exitCode":{"name":"SUCCESS"}}}"#,
        &ev(9, M::new()).msg(14, M::new().uint(1, 1).msg(3, M::new().str(1, "SUCCESS"))),
    );
    same(r#"{"id":{"buildFinished":{}},"finished":{}}"#, &ev(9, M::new()).msg(14, M::new()));
    same(
        r#"{"id":{"configuration":{"id":"abc"}},"configuration":{"mnemonic":"darwin_arm64-fastbuild","platformName":"darwin_arm64","cpu":"darwin_arm64","makeVariable":{"K":"V"},"isTool":true}}"#,
        &ev(15, M::new().str(1, "abc")).msg(
            17,
            M::new()
                .str(1, "darwin_arm64-fastbuild")
                .str(2, "darwin_arm64")
                .str(3, "darwin_arm64")
                .msg(4, M::new().str(1, "K").str(2, "V"))
                .uint(5, 1),
        ),
    );
    // Unknown payloads are `Other(kind)`; `lastMessage` is read.
    same(
        r#"{"id":{"workspace":{}},"lastMessage":true,"workspaceInfo":{"localExecRoot":"/x"}}"#,
        &ev(23, M::new()).uint(20, 1).msg(25, M::new().str(1, "/x")),
    );
    same(r#"{"id":{"buildToolLogs":{}},"buildToolLogs":{}}"#, &ev(20, M::new()).msg(23, M::new()));
    same(r#"{}"#, &M::new());
    same(r#"{"id":{}}"#, &M::new().msg(1, M::new()));
}

#[test]
fn proto3_defaults_written_explicitly_count_as_absent() {
    // An encoder may write default values; JSON never prints them, so they must decode like absent fields.
    same(
        r#"{"id":{"actionCompleted":{"primaryOutput":"p"}},"action":{}}"#,
        &ev(6, M::new().str(1, "p")).msg(7, M::new().uint(1, 0).uint(2, 0).str(8, "").str(5, "")),
    );
    same(
        r#"{"id":{"testResult":{"label":"//t:t"}},"testResult":{"testAttemptDuration":"2s"}}"#,
        &ev(8, M::new().str(1, "//t:t").uint(2, 0))
            .msg(10, M::new().uint(3, 0).uint(5, 0).msg(11, M::new().uint(1, 2))),
    );
    same(r#"{"id":{"buildFinished":{}},"finished":{}}"#, &ev(9, M::new()).msg(14, M::new().uint(1, 0)));
    same(
        r#"{"id":{"targetCompleted":{"label":"//a:b"}},"completed":{}}"#,
        &ev(5, M::new().str(1, "//a:b").str(2, "")).msg(8, M::new().uint(1, 0)),
    );
}

#[test]
fn enum_numbers_beyond_the_known_range() {
    same(
        r#"{"id":{"testResult":{"label":"//t:t"}},"testResult":{"status":42}}"#,
        &ev(8, M::new().str(1, "//t:t")).msg(10, M::new().uint(5, 42)),
    );
    same(
        r#"{"id":{"targetConfigured":{"label":"//a:x"}},"aborted":{"reason":99}}"#,
        &ev(16, M::new().str(1, "//a:x")).msg(4, M::new().uint(1, 99)),
    );
    for n in 0..12 {
        let p = decode_event(&ev(16, M::new().str(1, "//a:x")).msg(4, M::new().uint(1, n)).0).unwrap().payload;
        let Payload::Aborted { reason, .. } = p else { panic!() };
        let j =
            decode_line(&format!(r#"{{"id":{{"targetConfigured":{{"label":"//a:x"}}}},"aborted":{{"reason":{n}}}}}"#))
                .unwrap()
                .payload;
        assert_eq!(Payload::Aborted { label: Some("//a:x".into()), reason, description: String::new() }, j);
    }
}

#[test]
fn unknown_fields_and_id_kinds() {
    let e = decode_event(
        &ev(99, M::new().str(1, "x"))
            .fixed64(77)
            .fixed32(78)
            .uint(79, 5)
            .str(80, "zzz")
            .msg(5, M::new().fixed32(40).str(5, "build").fixed64(41))
            .0,
    )
    .unwrap();
    assert_eq!(
        e.payload,
        Payload::Started { command: "build".into(), build_tool_version: String::new(), uuid: String::new() }
    );
    assert_eq!(decode_event(&ev(99, M::new()).0).unwrap().payload, Payload::Other("id99".into()));
    for (f, name) in ID_KINDS {
        assert_eq!(id_kind_name(*f), Some(*name));
        assert_eq!(id_kind(&ev(*f, M::new()).0).as_deref(), Some(*name));
    }
    assert_eq!(id_kind_name(27), None);
    assert_eq!(id_kind(&[]), None);
    assert_eq!(id_kind(&M::new().uint(20, 1).0), None);
    // id after other fields is still found when it lies in the head.
    assert_eq!(id_kind(&M::new().uint(20, 1).msg(1, M::new().msg(4, M::new())).0).as_deref(), Some("pattern"));
    // An empty id has no kind: the next top-level field (`progress` = 3 here) is not read as the id variant.
    assert_eq!(id_kind(&M::new().msg(1, M::new()).msg(3, M::new().str(1, "out")).0), None);
    // A field with an unexpected wire type is skipped.
    let e = decode_event(&ev(3, M::new()).uint(5, 1).0).unwrap();
    assert_eq!(e.payload, Payload::Other("started".into()));
}

#[test]
fn malformed_messages_are_rejected() {
    let good = ev(5, M::new().str(1, "//a:b")).msg(8, M::new().uint(1, 1).msg(2, M::new().str(1, "g"))).0;
    assert!(decode_event(&good).is_some());
    // Cut inside a field → rejected; cut on the boundary after the id → a valid event without payload.
    let id_end = ev(5, M::new().str(1, "//a:b")).0.len();
    for cut in 1..good.len() {
        match decode_event(&good[..cut]) {
            None => assert_ne!(cut, id_end),
            Some(e) => {
                assert_eq!(cut, id_end);
                assert_eq!(e.payload, Payload::Other("targetCompleted".into()));
            }
        }
    }
    for bad in [vec![0x0b], vec![0x0e, 0], vec![0x00], vec![0xff; 11], M::new().bytes(1, &[0x0a, 0x05]).0] {
        assert!(decode_event(&bad).is_none(), "{bad:?}");
    }
    // Invalid UTF-8 in a string field.
    assert!(decode_event(&ev(3, M::new()).msg(5, M::new().bytes(5, &[0xc3])).0).is_none());
    // …but `bytes` contents are decoded lossily, as the JSON path does after base64.
    let e = decode_event(&ev(13, M::new().str(1, "1")).msg(15, M::new().msg(1, M::new().bytes(3, &[0xff, b'a']))).0)
        .unwrap();
    let Payload::NamedSet { files, .. } = e.payload else { panic!() };
    assert_eq!(files[0].inline.as_deref(), Some("\u{fffd}a"));
}

fn stream(events: &[M]) -> Vec<u8> {
    events.iter().flat_map(|m| m.framed()).collect()
}

fn sample_events() -> Vec<M> {
    let huge_pattern = {
        let mut id = M::new();
        for i in 0..3000 {
            id = id.str(1, &format!("//pkg{i}/..."));
        }
        let mut e = M::new().msg(1, M::new().msg(4, M::new().str(1, "//..."))).msg(2, M::new().msg(16, id));
        let mut exp = M::new();
        for i in 0..2000 {
            exp = exp.msg(1, M::new().str(1, &format!("//suite{i}:s")).str(2, "//t:t"));
        }
        e = e.msg(6, exp);
        e
    };
    vec![
        ev(3, M::new()).msg(5, M::new().str(1, "u").str(5, "build")),
        ev(2, M::new().uint(1, 1)).msg(3, M::new().str(2, "progress text")),
        huge_pattern,
        ev(13, M::new().str(1, "0")).msg(15, M::new().msg(1, file("a.txt", "file:///a.txt"))),
        ev(5, M::new().str(1, "//a:b")).msg(8, M::new().uint(1, 1).msg(2, M::new().str(1, "g").msg(3, cfg("0")))),
        ev(9, M::new()).msg(14, M::new().msg(3, M::new().str(1, "SUCCESS"))),
        ev(20, M::new()).uint(20, 1).msg(23, M::new()),
    ]
}

#[test]
fn tail_matches_decode_and_skips_like_the_json_tail() {
    let events = sample_events();
    let bytes = stream(&events);
    let pattern_len = events[2].0.len() as u64;
    let expected = vec![
        TailItem::Event(decode_event(&events[0].0).unwrap()),
        TailItem::Skipped { id_kind: "progress".into(), bytes: events[1].0.len() as u64 },
        TailItem::Skipped { id_kind: "pattern".into(), bytes: pattern_len },
        TailItem::Event(decode_event(&events[3].0).unwrap()),
        TailItem::Event(decode_event(&events[4].0).unwrap()),
        TailItem::Event(decode_event(&events[5].0).unwrap()),
        TailItem::Event(decode_event(&events[6].0).unwrap()),
        TailItem::Finished,
    ];
    for chunk in [1usize, 2, 3, 7, 64, 255, 256, 257, 1000, 4096, bytes.len()] {
        let mut t = BepProtoTail::native();
        let mut out = Vec::new();
        for c in bytes.chunks(chunk) {
            t.feed(c, &mut out);
        }
        t.end_of_stream(&mut out);
        assert_eq!(out, expected, "chunk {chunk}");
        assert!(t.is_finished());
        assert_eq!(t.offset(), bytes.len() as u64);
        assert_eq!(t.invalid_events(), 0);
        // The skipped pattern event was never buffered.
        assert!(t.buffer_capacity() < 4096, "chunk {chunk}: {}", t.buffer_capacity());
    }
    // Every split point.
    for split in 0..=bytes.len() {
        let mut t = BepProtoTail::native();
        let mut out = Vec::new();
        t.feed(&bytes[..split], &mut out);
        t.feed(&bytes[split..], &mut out);
        assert_eq!(out, expected, "split {split}");
    }
    // decode_all keeps everything.
    let all = decode_all(&bytes);
    assert_eq!(all.len(), events.len());
    assert_eq!(all[2].payload, Payload::Other("pattern".into()));
}

#[test]
fn too_large_events_and_last_message_behind_a_big_payload() {
    let events = sample_events();
    // A big named set (not skipped) beyond max_line → TooLarge; its lastMessage comes after the payload (field 20 is
    // written after the payload fields with lower numbers), so the scanner must see it while streaming.
    let mut files = M::new();
    for i in 0..500 {
        files = files.msg(1, file(&format!("f{i}.txt"), "file:///x"));
    }
    let big = ev(13, M::new().str(1, "9")).msg(15, files).uint(20, 1);
    let bytes = stream(&[events[0].clone(), big.clone()]);
    for chunk in [1usize, 100, 300, bytes.len()] {
        let mut t = BepProtoTail::new(SKIP_KINDS, 1000);
        let mut out = Vec::new();
        for c in bytes.chunks(chunk) {
            t.feed(c, &mut out);
        }
        assert_eq!(
            out,
            vec![
                TailItem::Event(decode_event(&events[0].0).unwrap()),
                TailItem::TooLarge { id_kind: "namedSet".into(), bytes: big.0.len() as u64 },
                TailItem::Finished,
            ],
            "chunk {chunk}"
        );
        assert!(t.buffer_capacity() <= 1000, "{}", t.buffer_capacity());
    }
    // A small message over a tiny limit, and a skipped kind with lastMessage (fast path).
    let mut t = BepProtoTail::new(&["buildToolLogs"], 10);
    let mut out = Vec::new();
    t.feed(&stream(&[events[3].clone(), events[6].clone()]), &mut out);
    assert_eq!(
        out,
        vec![
            TailItem::TooLarge { id_kind: "namedSet".into(), bytes: events[3].0.len() as u64 },
            TailItem::Skipped { id_kind: "buildToolLogs".into(), bytes: events[6].0.len() as u64 },
            TailItem::Finished,
        ]
    );
}

#[test]
fn truncated_and_broken_streams() {
    let events = sample_events();
    let bytes = stream(&events[..2]);
    // Cut inside the second message → counted at end of stream.
    let mut t = BepProtoTail::native();
    let mut out = Vec::new();
    t.feed(&bytes[..bytes.len() - 2], &mut out);
    assert_eq!(out.len(), 1);
    t.end_of_stream(&mut out);
    assert_eq!(t.invalid_events(), 1);
    // A malformed message in the middle is counted and skipped.
    let mut s = events[0].framed();
    s.extend(M(vec![0x0e, 0x01]).framed());
    s.extend(events[3].framed());
    let mut t = BepProtoTail::native();
    let mut out = Vec::new();
    t.feed(&s, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(t.invalid_events(), 1);
    // A length prefix of 11 bytes: framing lost.
    for split in [0usize, 4] {
        let mut s = events[0].framed();
        let first = s.len();
        let at = first + split;
        s.extend([0xff; 11]);
        s.extend(events[3].framed());
        let mut t = BepProtoTail::native();
        let mut out = Vec::new();
        t.feed(&s[..at], &mut out);
        t.feed(&s[at..], &mut out);
        assert_eq!(out.len(), 1, "{out:?}");
        // Everything from the bad prefix on is ignored, counted once.
        assert_eq!(t.ignored_bytes(), (s.len() - first) as u64);
        assert_eq!(t.invalid_events(), 1);
    }
    // An absurd length is dropped as TooLarge once its bytes have streamed past (here: never; nothing buffered).
    let mut huge = Vec::new();
    put_varint(&mut huge, 1 << 40);
    huge.extend(ev(13, M::new()).0);
    let mut t = BepProtoTail::native();
    let mut out = Vec::new();
    t.feed(&huge, &mut out);
    assert!(out.is_empty());
    assert!(t.buffer_capacity() <= HEAD_BYTES);
    t.end_of_stream(&mut out);
    assert_eq!(t.invalid_events(), 1);
}

#[test]
fn scanner_walks_top_level_fields() {
    for chunk in [1usize, 3, 1000] {
        let m = ev(4, M::new().str(1, "//..."))
            .msg(6, M::new().str(1, "x"))
            .fixed64(30)
            .fixed32(31)
            .uint(20, 1)
            .str(32, "t");
        let mut s = Scanner::new();
        for c in m.0.chunks(chunk) {
            s.feed(c);
        }
        assert!(s.last, "chunk {chunk}");
        let mut s = Scanner::new();
        s.feed(&ev(4, M::new()).uint(20, 0).0);
        assert!(!s.last);
    }
    let mut s = Scanner::new();
    s.feed(&[0x0e, 0xa0, 0x01, 0x01]);
    assert!(!s.last);
    assert_eq!(s.st, Scan::Dead);
    let mut s = Scanner::new();
    s.feed(&[0x00]);
    assert_eq!(s.st, Scan::Dead);
    let mut s = Scanner::new();
    s.feed(&[0x80; 12]);
    assert_eq!(s.st, Scan::Dead);
}

#[test]
fn mutated_streams_never_panic() {
    let bytes = stream(&sample_events());
    let mut rng = Lcg::new(2929);
    for round in 0..2000 {
        let mut m = bytes.clone();
        for _ in 0..1 + rng.below(8) {
            let i = rng.below(m.len());
            match rng.below(4) {
                0 => m[i] = rng.next_u32() as u8,
                1 => m[i] ^= 0x80,
                2 => {
                    m.remove(i);
                }
                _ => m.insert(i, rng.next_u32() as u8),
            }
        }
        let mut t = BepProtoTail::new(SKIP_KINDS, 1 + rng.below(4000));
        let mut out = Vec::new();
        let split = rng.below(m.len() + 1);
        t.feed(&m[..split], &mut out);
        t.feed(&m[split..], &mut out);
        t.end_of_stream(&mut out);
        assert!(out.len() <= m.len() + 1, "round {round}");
        assert!(t.buffer_capacity() <= m.len().max(HEAD_BYTES), "round {round}");
        let _ = decode_all(&m);
        let _ = decode_event(&m);
        let _ = id_kind(&m);
    }
}
