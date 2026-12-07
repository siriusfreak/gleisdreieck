//! Envelopes and typed helpers (§4.2): request/response encoding on both sides, limits, flags, `()`/`Option` replies.

use crate::frame::{FLAG_EDITOR, FrameDecoder, FrameKind, MAX_PAYLOAD};
use crate::methods::{self as m, Method};
use crate::*;

fn one_frame(bytes: &[u8]) -> frame::Frame {
    let mut d = FrameDecoder::default();
    d.push(bytes);
    let f = d.next_frame().unwrap().unwrap();
    assert_eq!(d.buffered(), 0);
    f
}

#[test]
fn budgets_match_the_class_table() {
    assert_eq!(CallClass::Editor.budget().client_wait_ms, 8);
    assert_eq!(CallClass::Editor.budget().server_deadline_ms, 5);
    assert_eq!(CallClass::Editor.budget().max_reply, 16 * 1024);
    assert_eq!(CallClass::Search.budget().client_wait_ms, 300);
    assert_eq!(CallClass::Job.budget().max_reply, 4096);
    assert_eq!(CallClass::Poll.budget().server_deadline_ms, 0);
    // Every method's MAX_REPLY fits its class default or is explicitly larger (output.read 512 KiB), never a frame.
    for mi in m::ALL {
        assert!(mi.max_reply as usize <= MAX_PAYLOAD, "{}", mi.name);
    }
}

#[test]
fn request_roundtrip_client_to_server() {
    let p = m::SearchParams {
        query: "serv\"er\n".into(),
        filter: SearchFilterWire { kind: KindFilterWire::Test, repo: None, in_scope_only: true },
        page: PageReq { cursor: Some("c".into()), limit: 50 },
    };
    let mut out = vec![0xAA];
    encode_request::<m::TargetSearch>(77, &p, 250, 65_536, &mut out).unwrap();
    assert_eq!(out[0], 0xAA);
    let f = one_frame(&out[1..]);
    assert_eq!(f.header.kind, FrameKind::Request);
    assert_eq!(f.header.id, 77);
    assert_eq!(f.header.flags, 0);
    // The hand-written payload equals serde's encoding of WireRequest.
    let raw = serde_json::value::to_raw_value(&p).unwrap();
    let expect = serde_json::to_vec(&WireRequest { m: "target.search", d: 250, x: 65_536, p: &raw }).unwrap();
    assert_eq!(f.payload, expect);
    let req = decode_request(&f.payload).unwrap();
    assert_eq!((req.m, req.d, req.x), ("target.search", 250, 65_536));
    assert_eq!(decode_params::<m::TargetSearch>(&req).unwrap(), p);
    // Unknown fields in the envelope and the params are ignored; missing ones default.
    let req = decode_request(br#"{"m":"target.search","p":{"query":"x","new":1},"future":true}"#).unwrap();
    assert_eq!((req.d, req.x), (0, 0));
    assert_eq!(decode_params::<m::TargetSearch>(&req).unwrap().query, "x");
    // Not JSON / no method → error (the receiver closes the connection).
    assert!(decode_request(b"{").is_err());
    assert!(decode_request(br#"{"p":{}}"#).is_err());
}

#[test]
fn oversize_request_fails_and_leaves_out_unchanged() {
    let p = m::BuildStageParams { stage_id: 1, patterns: vec!["x".repeat(1 << 20)] };
    let mut out = vec![1, 2, 3];
    let e = encode_request::<m::BuildStage>(1, &p, 0, 0, &mut out).unwrap_err();
    assert!(matches!(e, ProtoError::Frame(frame::FrameError::TooLarge(_))), "{e:?}");
    assert_eq!(out, [1, 2, 3]);
}

#[test]
fn replies_server_to_client() {
    let meta = ReplyMeta { g: 42, ag: 7, e: 118 };
    // Editor-class replies carry FLAG_EDITOR.
    let mut out = Vec::new();
    let reply = vec![Some(TargetBriefWire { label: "//a:b".into(), ..Default::default() }), None];
    let n = encode_reply::<m::TargetBrief>(5, meta, 0, &reply, &mut out).unwrap();
    let f = one_frame(&out);
    assert_eq!((f.header.kind, f.header.id, f.header.flags), (FrameKind::Response, 5, FLAG_EDITOR));
    assert_eq!(f.payload.len(), n);
    let resp = decode_response(&f.payload).unwrap();
    assert_eq!(ReplyMeta::of(&resp), meta);
    assert_eq!(decode_reply::<m::TargetBrief>(&resp).unwrap(), reply);
    let (meta2, r) = decode_reply_payload::<m::TargetBrief>(&f.payload).unwrap();
    assert_eq!((meta2, r.unwrap()), (meta, reply.clone()));
    // Command-class: no flag.
    let mut out = Vec::new();
    encode_reply::<m::IndexStatsM>(6, meta, 0, &IndexStats::default(), &mut out).unwrap();
    assert_eq!(one_frame(&out).header.flags, 0);
    // The payload must fit min(MAX_REPLY, x): x smaller than the reply → TooLarge, out unchanged.
    let mut out = vec![7];
    let e = encode_reply::<m::TargetBrief>(5, meta, 20, &reply, &mut out).unwrap_err();
    assert!(matches!(e, ProtoError::TooLarge { limit: 20, .. }), "{e:?}");
    assert_eq!(out, [7]);
    // x larger than MAX_REPLY is clamped.
    let huge = vec![Some(TargetBriefWire { label: "x".repeat(20_000), ..Default::default() })];
    let e = encode_reply::<m::TargetBrief>(5, meta, 1 << 20, &huge, &mut Vec::new()).unwrap_err();
    assert!(matches!(e, ProtoError::TooLarge { limit: 16_384, .. }), "{e:?}");
    assert_eq!(reply_limit(16_384, 0), 16_384);
    assert_eq!(reply_limit(16_384, 100), 100);
    assert_eq!(reply_limit(16_384, 100_000), 16_384);
    assert_eq!(server_deadline_ms(CallClass::Editor, 0), 5);
    assert_eq!(server_deadline_ms(CallClass::Editor, 3), 3);
    // The envelope bound used by pagers.
    let mut out = Vec::new();
    let big = ReplyMeta { g: u64::MAX, ag: u64::MAX, e: u64::MAX };
    let n = encode_reply::<m::Cancel>(1, big, 0, &(), &mut out).unwrap();
    assert!(n - "null".len() <= REPLY_ENVELOPE_MAX as usize, "{n}");
}

/// Verifier (WP20): the reply limit is exact (a reply of exactly `limit` bytes fits, one byte more does not), the
/// serialisation stops at the limit (bounded memory for oversize non-pageable replies), and a raw limit above the
/// frame payload is capped by the frame (`Frame(TooLarge)`, `out` unchanged).
#[test]
fn reply_limit_is_exact_and_bounded() {
    let meta = ReplyMeta::default();
    let s = "y".repeat(100);
    let exact = serde_json::to_vec(&s).unwrap().len() as u32; // 102
    let mut out = Vec::new();
    encode_reply_raw(1, 0, meta, exact, &s, &mut out).unwrap();
    let f = one_frame(&out);
    let resp = decode_response(&f.payload).unwrap();
    assert_eq!(resp.r.unwrap().get().len(), exact as usize);
    let mut out = vec![1, 2, 3];
    let e = encode_reply_raw(1, 0, meta, exact - 1, &s, &mut out).unwrap_err();
    assert_eq!(e, ProtoError::TooLarge { len: exact as usize, limit: exact - 1 });
    assert_eq!(out, [1, 2, 3]);
    // Above the frame payload: stops at MAX_PAYLOAD instead of serialising the whole 3 MiB value.
    let big = vec!["z".repeat(1024); 3 * 1024];
    let mut out = vec![9];
    let e = encode_reply_raw(1, 0, meta, u32::MAX, &big, &mut out).unwrap_err();
    assert!(matches!(e, ProtoError::Frame(frame::FrameError::TooLarge(_))), "{e:?}");
    assert_eq!(out, [9]);
    assert!(out.capacity() < 2 * frame::MAX_FRAME, "{}", out.capacity());
}

#[test]
fn null_replies_and_errors() {
    // `()` replies: `"r":null` (Option<&RawValue> reads it as None) and an absent `r` both decode.
    let mut out = Vec::new();
    encode_reply::<m::Cancel>(1, ReplyMeta::default(), 0, &(), &mut out).unwrap();
    let f = one_frame(&out);
    assert_eq!(f.payload, br#"{"g":0,"ag":0,"e":0,"r":null}"#);
    let resp = decode_response(&f.payload).unwrap();
    decode_reply::<m::Cancel>(&resp).unwrap();
    decode_reply::<m::Cancel>(&decode_response(br#"{"e":1}"#).unwrap()).unwrap();
    // Option<String> replies: null → None.
    let resp = decode_response(br#"{"r":null}"#).unwrap();
    assert_eq!(decode_reply::<m::ModelIdeSettingsPreview>(&resp).unwrap(), None);
    let resp = decode_response(br#"{"r":"diff"}"#).unwrap();
    assert_eq!(decode_reply::<m::ModelIdeSettingsPreview>(&resp).unwrap(), Some("diff".into()));
    // A struct reply without `r` → Empty.
    let resp = decode_response(br#"{"g":1}"#).unwrap();
    assert_eq!(decode_reply::<m::Ping>(&resp), Err(ProtoError::Empty));
    // A malformed reply → Json.
    let resp = decode_response(br#"{"r":{"now_ms":"soon"}}"#).unwrap();
    assert!(matches!(decode_reply::<m::Ping>(&resp), Err(ProtoError::Json(_))));
    // Errors, incl. a code newer than this client.
    let err = RpcError::new(ErrorCode::NotReady, "Walking").retry(250);
    let mut out = Vec::new();
    encode_error(9, reply_flags(CallClass::Editor), ReplyMeta { g: 1, ag: 2, e: 3 }, &err, &mut out).unwrap();
    let f = one_frame(&out);
    assert_eq!(f.header.flags, FLAG_EDITOR);
    let resp = decode_response(&f.payload).unwrap();
    assert_eq!(decode_reply::<m::FileOwners>(&resp), Err(ProtoError::Rpc(err)));
    let resp = decode_response(br#"{"err":{"code":"quota_exceeded","msg":"x","extra":1}}"#).unwrap();
    match decode_reply::<m::Ping>(&resp) {
        Err(ProtoError::Rpc(e)) => assert_eq!(e.code, ErrorCode::Unknown),
        other => panic!("{other:?}"),
    }
    assert!(decode_response(b"not json").is_err());
    assert!(!format!("{}", ProtoError::Empty).is_empty());
}

#[test]
fn pushed_events_and_event_pages() {
    let ev = EventFrame { seq: 9, root: Some("/r".into()), ev: Event::Overflow { dropped: 3 } };
    let mut out = Vec::new();
    encode_event(&ev, &mut out).unwrap();
    let f = one_frame(&out);
    assert_eq!((f.header.kind, f.header.id), (FrameKind::Event, 9));
    assert_eq!(serde_json::from_slice::<EventFrame>(&f.payload).unwrap(), ev);

    // A page mixing known, unknown and malformed items: decoded item by item, nothing fatal.
    let page = EventsPage {
        events: vec![
            ev.to_raw().unwrap(),
            serde_json::value::RawValue::from_string(r#"{"seq":10,"ev":{"t":"Teleported","to":"mars"}}"#.into())
                .unwrap(),
            serde_json::value::RawValue::from_string(r#"{"seq":11,"ev":{"t":"Overflow","dropped":"many"}}"#.into())
                .unwrap(),
            serde_json::value::RawValue::from_string(r#"[1,2]"#.into()).unwrap(),
            EventFrame { seq: 12, root: None, ev: Event::Restarting { reason: "upgrade".into() } }.to_raw().unwrap(),
        ],
        next: 12,
        more: false,
        reset: false,
    };
    let d = decode_events(&page);
    assert_eq!(d.frames.iter().map(|f| f.seq).collect::<Vec<_>>(), [9, 12]);
    assert_eq!((d.unknown, d.malformed, d.max_seq), (1, 2, 12));
    // Through the wire: EventsPage JSON → decode → same result.
    let json = serde_json::to_string(&page).unwrap();
    let back: EventsPage = serde_json::from_str(&json).unwrap();
    assert_eq!(decode_events(&back), d);
    assert_eq!(crate::compat::check_events_page(json.as_bytes()).unwrap(), (2, 1, 2));
    assert_eq!(Event::Unknown.tag(), "Unknown");
}

#[test]
fn methods_are_consistent_with_their_classes() {
    // Editor-class methods have ≤ 16 KiB replies; the plugin never long-polls (`events.poll` is Poll class).
    assert_eq!(<m::EventsPollM as Method>::CLASS, CallClass::Poll);
    assert_eq!(<m::HelloM as Method>::CLASS, CallClass::Session);
    for mi in m::ALL {
        if mi.class == CallClass::Editor {
            assert!(mi.max_reply <= 16 * 1024);
        }
    }
    // The same request encoded by name equals the typed form.
    let mut a = Vec::new();
    let mut b = Vec::new();
    encode_request::<m::Ping>(3, &m::NoParams {}, 0, 0, &mut a).unwrap();
    encode_request_named("ping", 3, &m::NoParams {}, 0, 0, &mut b).unwrap();
    assert_eq!(a, b);
}

#[test]
fn build_id_rule_proto_0x() {
    use crate::{BUILD_ID, ProtoVersion, build_id_compatible};
    let p0 = ProtoVersion { major: 0, minor: 1 };
    assert!(!BUILD_ID.is_empty());
    assert!(build_id_compatible(p0, BUILD_ID, BUILD_ID));
    assert!(build_id_compatible(p0, "", BUILD_ID));
    assert!(!build_id_compatible(p0, "gleisdreieck-plugin-0.1.0", "0.1.0"));
    assert!(build_id_compatible(ProtoVersion { major: 1, minor: 0 }, "a", "b"));
}
