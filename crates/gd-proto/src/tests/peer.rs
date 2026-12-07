//! `testkit::ScriptedPeer` / `ScriptedNet`: host IPC semantics and the scripted daemon behaviours WP25 relies on.

use crate::frame::{FrameDecoder, FrameKind};
use crate::methods::{self as m, Method};
use crate::testkit::*;
use crate::*;
use serde_json::json;

/// A minimal client over a peer: writes typed requests, reads with a timeout, collects frames.
struct Client {
    peer: ScriptedPeer,
    dec: FrameDecoder,
    next: u64,
}

impl Client {
    fn new(peer: &ScriptedPeer) -> Self {
        Client { peer: peer.clone(), dec: FrameDecoder::default(), next: 1 }
    }

    fn send<M: Method>(&mut self, p: &M::Params) -> u64 {
        let id = self.next;
        self.next += 1;
        let mut b = Vec::new();
        encode_request::<M>(id, p, 0, 0, &mut b).unwrap();
        self.peer.write(&b).unwrap();
        id
    }

    /// Reads until the response `id` is complete or a read returns empty.
    fn wait<M: Method>(&mut self, id: u64, timeout_ms: u32) -> Option<Result<M::Reply, ProtoError>> {
        loop {
            if let Some(f) = self.dec.take_id(id).unwrap() {
                return Some(decode_reply_payload::<M>(&f.payload).unwrap().1);
            }
            let need = self.dec.need() as u32;
            let got = self.peer.read(need.max(64 * 1024), timeout_ms).unwrap();
            if got.is_empty() {
                return None;
            }
            self.dec.push(&got);
        }
    }

    fn hello(&mut self) -> HelloReply {
        let id = self.send::<m::HelloM>(&Hello { proto: PROTO, ..Default::default() });
        self.wait::<m::HelloM>(id, 10).unwrap().unwrap()
    }
}

#[test]
fn pipelined_handshake_and_builtins() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    // hello + root.open in one write (§6.0 rule 7).
    let mut b = Vec::new();
    encode_request::<m::HelloM>(1, &Hello { proto: PROTO, ..Default::default() }, 0, 0, &mut b).unwrap();
    encode_request::<m::RootOpenM>(2, &RootOpen { root: "/w/app".into(), ..Default::default() }, 0, 0, &mut b).unwrap();
    peer.write(&b).unwrap();
    c.next = 3;
    let st = c.wait::<m::RootOpenM>(2, 0).unwrap().unwrap();
    assert_eq!(st.root, "/w/app");
    let h = c.wait::<m::HelloM>(1, 0).unwrap().unwrap();
    assert_eq!(h.proto, PROTO);
    assert_eq!(h.limits.max_unacked, 4096);
    // Two acks (one per frame) arrived; the decoder recorded the newest.
    assert_eq!(c.dec.last_ack(), Some(b.len() as u64));
    assert_eq!(peer.methods(), ["hello", "root.open"]);
    let id = c.send::<m::Ping>(&m::NoParams {});
    assert!(c.wait::<m::Ping>(id, 0).unwrap().is_ok());
    // Catalogue methods without a handler answer the reply type's default.
    let id = c.send::<m::IndexStatsM>(&m::NoParams {});
    assert_eq!(c.wait::<m::IndexStatsM>(id, 0).unwrap().unwrap(), IndexStats::default());
    let id = c.send::<m::SyncStart>(&Default::default());
    assert_eq!(c.wait::<m::SyncStart>(id, 0).unwrap().unwrap(), 0);
    // Unknown methods: unknown_method error, connection stays.
    let mut b = Vec::new();
    encode_request_named("future.method", 99, &json!({}), 0, 0, &mut b).unwrap();
    peer.write(&b).unwrap();
    match c.wait::<m::Ping>(99, 0).unwrap() {
        Err(ProtoError::Rpc(e)) => assert_eq!(e.code, ErrorCode::UnknownMethod),
        other => panic!("{other:?}"),
    }
    assert!(!peer.is_closed());
    // Editor-class replies carry the flag.
    let id = c.send::<m::FileOwners>(&Default::default());
    peer.read(0, 0).unwrap();
    let mut got = Vec::new();
    while let Ok(b) = peer.read(1 << 20, 0) {
        if b.is_empty() {
            break;
        }
        got.extend(b);
    }
    c.dec.push(&got);
    assert_eq!(c.dec.take_id(id).unwrap().unwrap().header.flags, frame::FLAG_EDITOR);
    assert_eq!(peer.stats().protocol_errors, 0);
}

#[test]
fn hello_must_come_first() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    let id = c.send::<m::Ping>(&m::NoParams {});
    match c.wait::<m::Ping>(id, 5).unwrap() {
        Err(ProtoError::Rpc(e)) => assert_eq!(e.code, ErrorCode::Version),
        other => panic!("{other:?}"),
    }
    // Then EOF: empty reads without waiting, writes fail.
    let before = peer.stats().waited_ms;
    assert_eq!(peer.read(100, 50).unwrap(), Vec::<u8>::new());
    assert_eq!(peer.stats().waited_ms, before);
    assert_eq!(peer.stats().eof_reads, 1);
    assert!(matches!(peer.write(b"GD"), Err(IpcError::Failed(_))));
}

#[test]
fn silent_peer_times_out_with_virtual_time() {
    let peer = ScriptedPeer::default();
    peer.silence();
    let mut c = Client::new(&peer);
    let id = c.send::<m::HelloM>(&Hello::default());
    // The 8 ms editor read: empty after exactly 8 ms of (virtual) waiting.
    assert!(c.wait::<m::HelloM>(id, 8).is_none());
    let s = peer.stats();
    assert_eq!((s.timeouts, s.waited_ms, s.max_wait_ms), (1, 8, 8));
    assert_eq!(peer.now_ms(), 8);
    // Acks still flow (the daemon reads, it just does not answer).
    assert!(s.acks_sent >= 1);
}

#[test]
fn delayed_and_split_replies() {
    let peer = ScriptedPeer::default();
    peer.on(m::Ping::NAME, |_| Script::reply(&m::Pong { now_ms: 1 }).after(30));
    peer.on(m::IndexStatsM::NAME, |_| Script::reply(&IndexStats { targets: 5, ..Default::default() }).split(20, 15));
    let mut c = Client::new(&peer);
    c.hello();
    let id = c.send::<m::Ping>(&m::NoParams {});
    assert!(c.wait::<m::Ping>(id, 10).is_none());
    assert_eq!(peer.now_ms(), 10);
    // The reply arrives 20 ms into a 50 ms read (the read returns when data arrives, not at the timeout).
    assert_eq!(c.wait::<m::Ping>(id, 50).unwrap().unwrap().now_ms, 1);
    assert_eq!(peer.now_ms(), 30);
    // Split: a partial frame now, the rest 15 ms later.
    let id = c.send::<m::IndexStatsM>(&m::NoParams {});
    assert!(c.wait::<m::IndexStatsM>(id, 5).is_none());
    assert!(c.dec.need() > 0 && c.dec.buffered() > 0);
    assert_eq!(c.wait::<m::IndexStatsM>(id, 20).unwrap().unwrap().targets, 5);
}

#[test]
fn reads_deliver_at_most_one_chunk() {
    let peer = ScriptedPeer::default();
    let big = "x".repeat(100_000);
    peer.on(m::DaemonLog::NAME, move |_| Script::reply(&TextPage { text: big.clone(), next: 1, eof: true }));
    let mut c = Client::new(&peer);
    c.hello();
    let id = c.send::<m::DaemonLog>(&Default::default());
    let reads_before = peer.stats().reads;
    let page = c.wait::<m::DaemonLog>(id, 0).unwrap().unwrap();
    assert_eq!(page.text.len(), 100_000);
    assert!(peer.stats().reads - reads_before >= 100_000 / 8192, "{:?}", peer.stats());
    // max_bytes caps a read; 0 returns empty at once.
    peer.inject(&[1, 2, 3, 4, 5]);
    assert_eq!(peer.read(2, 0).unwrap(), [1, 2]);
    assert_eq!(peer.read(0, 100).unwrap(), Vec::<u8>::new());
    assert_eq!(peer.read(100, 0).unwrap(), [3, 4, 5]);
}

#[test]
fn credit_stall_and_blocked_writes() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    c.hello();
    peer.set_reading(false);
    // ≤ 8 KiB are buffered by the socket; beyond that the real host would block until the call deadline (trap).
    assert_eq!(peer.write(&[0u8; 8000]), Ok(()));
    assert_eq!(peer.unread_in(), 8000);
    assert!(matches!(peer.write(&[0u8; 500]), Err(IpcError::Failed(m)) if m.contains("timed out")));
    assert_eq!(peer.stats().blocked_writes, 1);
    assert_eq!(peer.unread_in(), 8192);
    // Without acks the client's credit stays exhausted.
    assert!(peer.stats().max_unacked >= 8192);
}

#[test]
fn unacked_bytes_are_tracked_against_delivered_acks() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    c.hello();
    let base = peer.stats().max_unacked;
    // 10 requests of ≈ 100 B, reading in between: the client never has more than one request unacknowledged.
    for _ in 0..10 {
        let id = c.send::<m::Ping>(&m::NoParams {});
        c.wait::<m::Ping>(id, 0).unwrap().unwrap();
    }
    assert!(peer.stats().max_unacked <= base.max(200), "{:?}", peer.stats());
    // Not reading acks: unacked grows with every write.
    for _ in 0..10 {
        c.send::<m::Ping>(&m::NoParams {});
    }
    assert!(peer.stats().max_unacked >= 10 * 40, "{:?}", peer.stats());
    // Auto-ack off: no acks are produced at all.
    let quiet = ScriptedPeer::default();
    quiet.set_auto_ack(false);
    let mut q = Client::new(&quiet);
    q.hello();
    assert_eq!(quiet.stats().acks_sent, 0);
    assert_eq!(q.dec.last_ack(), None);
}

#[test]
fn partial_frames_get_acked_every_2_kib() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    c.hello();
    let mut b = Vec::new();
    encode_request::<m::BuildStage>(
        5,
        &m::BuildStageParams { stage_id: 1, patterns: vec!["p".repeat(5000)] },
        0,
        0,
        &mut b,
    )
    .unwrap();
    let acks_before = peer.stats().acks_sent;
    peer.write(&b[..2500]).unwrap();
    assert_eq!(peer.stats().acks_sent, acks_before + 1);
    peer.write(&b[2500..]).unwrap();
    assert_eq!(peer.stats().acks_sent, acks_before + 2);
    assert_eq!(peer.consumed(), (c.peer.stats().bytes_written));
}

#[test]
fn cancelled_writes_and_reads() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    c.hello();
    let mut b = Vec::new();
    encode_request::<m::Ping>(9, &m::NoParams {}, 0, 0, &mut b).unwrap();
    peer.cancel_next_write(10);
    assert_eq!(peer.write(&b), Err(IpcError::Cancelled));
    // The partial frame is on the wire: the peer saw 10 bytes of a frame it can never complete.
    assert_eq!(peer.stats().cancelled_writes, 1);
    assert_eq!(peer.requests().len(), 1);
    peer.cancel_next_read();
    assert_eq!(peer.read(100, 10), Err(IpcError::Cancelled));
    assert_eq!(peer.stats().cancelled_reads, 1);
    // After close: not-found.
    peer.close().unwrap();
    assert!(peer.closed_by_client());
    assert!(matches!(peer.read(1, 0), Err(IpcError::NotFound(_))));
    assert!(matches!(peer.write(b"x"), Err(IpcError::NotFound(_))));
    // More than 1 MiB per write: invalid.
    let p2 = ScriptedPeer::default();
    assert!(matches!(p2.write(&vec![0; (1 << 20) + 1]), Err(IpcError::Invalid(_))));
}

#[test]
fn close_eof_and_garbage() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    c.hello();
    // Close after 20 ms: a 10 ms read times out, the next returns EOF at 20 ms (not at its 100 ms timeout).
    peer.close_after(20);
    assert_eq!(peer.read(100, 10).unwrap(), Vec::<u8>::new());
    assert_eq!(peer.read(100, 100).unwrap(), Vec::<u8>::new());
    assert_eq!(peer.now_ms(), 20);
    let s = peer.stats();
    assert_eq!((s.timeouts, s.eof_reads), (1, 1));
    // Two empty reads in < 1 ms with timeouts ≥ 5 ms: the plugin's dead-connection rule (§6.0 rule 5).
    let t0 = peer.now_ms();
    assert!(peer.read(100, 5).unwrap().is_empty() && peer.read(100, 5).unwrap().is_empty());
    assert_eq!(peer.now_ms(), t0);

    // Garbage from the client: the peer closes (and counts a protocol error).
    let peer = ScriptedPeer::default();
    peer.write(b"HTTP/1.1 GET /\r\n\r\n").unwrap();
    assert!(peer.is_closed());
    assert_eq!(peer.stats().protocol_errors, 1);
    // Garbage towards the client: the client's decoder rejects it.
    let peer = ScriptedPeer::default();
    peer.inject(b"XXXXXXXXXXXXXXXXXXXX");
    let mut d = FrameDecoder::default();
    d.push(&peer.read(100, 0).unwrap());
    assert!(d.next_frame().is_err());
}

#[test]
fn scripted_close_and_raw_and_stale_replies() {
    let peer = ScriptedPeer::default();
    peer.on(m::Ping::NAME, |_| Script::Close);
    peer.on(m::IndexStatsM::NAME, |req| {
        // A stale reply to an older id first, then the real one.
        let mut b = Vec::new();
        encode_reply::<m::IndexStatsM>(req.id - 1, ReplyMeta::default(), 0, &IndexStats::default(), &mut b).unwrap();
        Script::Raw(b)
    });
    let mut c = Client::new(&peer);
    c.hello();
    let id = c.send::<m::IndexStatsM>(&m::NoParams {});
    assert!(c.wait::<m::IndexStatsM>(id, 5).is_none());
    // The stale reply is stashed by take_id, untouched.
    assert!(c.dec.stashed() > 0);
    let id = c.send::<m::Ping>(&m::NoParams {});
    assert!(c.wait::<m::Ping>(id, 50).is_none());
    assert!(peer.is_closed());
}

#[test]
fn events_poll_and_meta_hint() {
    let peer = ScriptedPeer::default();
    let mut c = Client::new(&peer);
    c.hello();
    let s1 = peer.queue_event(None, Event::Restarting { reason: "x".into() });
    let s2 = peer.queue_event(Some("/r"), Event::Overflow { dropped: 2 });
    peer.set_meta(ReplyMeta { g: 4, ag: 1, e: 0 });
    // Any reply carries `e` = newest seq (poll hint).
    let id = c.send::<m::Ping>(&m::NoParams {});
    let f = loop {
        if let Some(f) = c.dec.take_id(id).unwrap() {
            break f;
        }
        c.dec.push(&peer.read(1 << 16, 0).unwrap());
    };
    let resp = decode_response(&f.payload).unwrap();
    assert_eq!((resp.g, resp.e), (4, s2));
    let id = c.send::<m::EventsPollM>(&EventsPoll { after: 0, wait_ms: 0, max_bytes: 0 });
    let page = c.wait::<m::EventsPollM>(id, 0).unwrap().unwrap();
    let d = decode_events(&page);
    assert_eq!(d.frames.iter().map(|f| f.seq).collect::<Vec<_>>(), [s1, s2]);
    assert_eq!(page.next, s2);
    // Acknowledged events are dropped.
    let id = c.send::<m::EventsPollM>(&EventsPoll { after: s2, wait_ms: 0, max_bytes: 0 });
    assert!(c.wait::<m::EventsPollM>(id, 0).unwrap().unwrap().events.is_empty());
    // Pages respect max_bytes (at least one item per page).
    for i in 0..10 {
        peer.queue_event(
            None,
            Event::Output { channel: Channel::Bazel, job: None, text: "y".repeat(100 + i), truncated: false },
        );
    }
    let id = c.send::<m::EventsPollM>(&EventsPoll { after: s2, wait_ms: 0, max_bytes: 400 });
    let page = c.wait::<m::EventsPollM>(id, 0).unwrap().unwrap();
    assert!(page.more && !page.events.is_empty() && page.events.len() < 10);
}

#[test]
fn typed_handlers_and_shutdown() {
    let peer = ScriptedPeer::default();
    peer.on_typed::<m::TargetSearch>(|p| {
        if p.query.is_empty() {
            return Err(RpcError::new(ErrorCode::BadParams, "empty"));
        }
        Ok(Page { items: vec![SearchHitWire { score: 1, ..Default::default() }], ..Default::default() })
    });
    let mut c = Client::new(&peer);
    c.hello();
    let id = c.send::<m::TargetSearch>(&m::SearchParams { query: "a".into(), ..Default::default() });
    assert_eq!(c.wait::<m::TargetSearch>(id, 0).unwrap().unwrap().items.len(), 1);
    let id = c.send::<m::TargetSearch>(&Default::default());
    assert!(
        matches!(c.wait::<m::TargetSearch>(id, 0).unwrap(), Err(ProtoError::Rpc(e)) if e.code == ErrorCode::BadParams)
    );
    assert_eq!(peer.requests().last().unwrap().params::<m::TargetSearch>().unwrap().query, "");
    // daemon.shutdown: reply, then EOF.
    let id = c.send::<m::DaemonShutdown>(&Default::default());
    c.wait::<m::DaemonShutdown>(id, 0).unwrap().unwrap();
    assert!(peer.is_closed());
}

#[test]
fn fallback_handler_and_custom_hello() {
    let mut cfg = PeerConfig { require_hello: false, ..Default::default() };
    cfg.hello.daemon.workspace = "/elsewhere".into();
    let peer = ScriptedPeer::new(cfg);
    peer.fallback(|req| Script::error(ErrorCode::NotReady, &req.method).after(1));
    let mut c = Client::new(&peer);
    let id = c.send::<m::Status>(&Default::default());
    assert!(
        matches!(c.wait::<m::Status>(id, 5).unwrap(), Err(ProtoError::Rpc(e)) if e.code == ErrorCode::NotReady && e.msg == "status")
    );
    // hello is handled by the fallback too once a fallback is set; built-ins only run for Script::Default.
    peer.fallback(|_| Script::Default);
    assert_eq!(c.hello().daemon.workspace, "/elsewhere");
}

#[test]
fn net_connect_listen_alias_and_limits() {
    let net = ScriptedNet::new();
    assert!(
        matches!(net.connect("~/.cache/gleisdreieck/run/aaa.sock"), Err(IpcError::Failed(m)) if m.contains("No such file"))
    );
    net.listen("/run/w.sock", ScriptedPeer::default);
    net.alias("/run/p.sock", "/run/w.sock");
    let a = net.connect("/run/p.sock").unwrap();
    let b = net.connect("/run/w.sock").unwrap();
    assert_eq!(net.connections().len(), 2);
    // Separate connections, separate state.
    a.write(b"garbage-garbage-garbage").unwrap();
    assert!(a.is_closed() && !b.is_closed());
    for _ in 0..6 {
        net.connect("/run/w.sock").unwrap();
    }
    assert!(matches!(net.connect("/run/w.sock"), Err(IpcError::Invalid(_))));
    a.close().unwrap();
    assert!(net.connect("/run/w.sock").is_ok());
    b.close().unwrap();
    net.unlisten("/run/w.sock");
    assert!(matches!(net.connect("/run/p.sock"), Err(IpcError::Failed(m)) if m.contains("refused")));
    assert!(!format!("{net:?}").is_empty());
}

#[test]
fn real_clock_waits_for_real() {
    let peer = ScriptedPeer::real_time();
    peer.silence();
    let t = std::time::Instant::now();
    assert!(peer.read(100, 15).unwrap().is_empty());
    assert!(t.elapsed().as_millis() >= 14);
    assert!(peer.stats().waited_ms >= 14);
    // A reply delayed by 10 ms on a 1 s read returns after ≈ 10 ms.
    let peer = ScriptedPeer::real_time();
    peer.on(m::HelloM::NAME, |_| Script::reply(&default_hello_reply()).after(10));
    let mut c = Client::new(&peer);
    let t = std::time::Instant::now();
    let id = c.send::<m::HelloM>(&Hello::default());
    assert!(c.wait::<m::HelloM>(id, 1000).unwrap().is_ok());
    let ms = t.elapsed().as_millis();
    assert!((9..500).contains(&ms), "{ms}");
}

#[test]
fn ack_frames_reach_the_client_in_order() {
    let peer = ScriptedPeer::default();
    let mut b = Vec::new();
    encode_request::<m::HelloM>(1, &Hello::default(), 0, 0, &mut b).unwrap();
    peer.write(&b).unwrap();
    let got = peer.read(1 << 16, 0).unwrap();
    let mut d = FrameDecoder::default();
    d.push(&got);
    let first = d.next_frame().unwrap().unwrap();
    assert_eq!((first.header.kind, first.header.id), (FrameKind::Ack, b.len() as u64));
    let second = d.next_frame().unwrap().unwrap();
    assert_eq!((second.header.kind, second.header.id), (FrameKind::Response, 1));
}
