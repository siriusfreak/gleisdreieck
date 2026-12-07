use super::*;
use crate::daemon::testkit::conn_with;
use gd_proto::frame::{FrameKind, encode};
use gd_proto::testkit::{PeerConfig, ScriptedPeer};

/// A connection to a peer that does not insist on `hello` first (raw frame tests).
fn conn_pair() -> (DaemonConn, ScriptedPeer) {
    conn_with(ScriptedPeer::new(PeerConfig { require_hello: false, ..Default::default() }))
}

fn request_frame(id: u64, payload_len: usize) -> Vec<u8> {
    let mut f = Vec::new();
    let pad = "x".repeat(payload_len);
    gd_proto::encode_request_named("ping", id, &serde_json::json!({ "pad": pad }), 800, 64, &mut f).unwrap();
    f
}

#[test]
fn budget_arithmetic() {
    let mut b = IpcBudget::editor();
    assert_eq!(b.left_ms(), 8);
    b.charge(2_500);
    assert_eq!(b.left_ms(), 5);
    assert!(!b.exhausted());
    b.charge(5_000);
    assert!(b.exhausted());
    assert_eq!(IpcBudget::tick().limit_us(), 10_000);
    assert_eq!(IpcBudget::of_class(gd_proto::CallClass::Search).limit_us(), 300_000);
    assert_eq!(IpcBudget::none().left_ms(), 0);
}

#[test]
fn a_peer_that_stops_reading_never_blocks_a_write() {
    let (mut c, peer) = conn_pair();
    peer.set_reading(false);
    let mut b = IpcBudget::tick();
    // 40 KiB of requests, far beyond the peer's 8 KiB socket buffer.
    for id in 1..=20 {
        assert!(c.enqueue(request_frame(id, 2000)));
        c.flush(&mut b);
    }
    assert!(c.dead().is_none());
    assert!(c.unacked() <= DEFAULT_MAX_UNACKED);
    let st = peer.stats();
    assert_eq!(st.blocked_writes, 0, "a write beyond the free socket buffer would trap the instance");
    assert!(st.bytes_written <= DEFAULT_MAX_UNACKED);
    assert!(c.queued() > 30_000);
    // An editor request does not fit the credit: refused, nothing written.
    assert!(!c.send_now(request_frame(99, 10), &mut b));
    // The daemon reads again: acks arrive, the queue drains over later calls.
    peer.set_reading(true);
    for _ in 0..200 {
        let mut b = IpcBudget::tick();
        c.read_bounded(&mut b, 0);
        while c.next_frame().is_some() {}
        if c.flush(&mut b) && c.queued() == 0 {
            break;
        }
    }
    assert_eq!(c.queued(), 0);
    assert!(peer.stats().max_unacked <= DEFAULT_MAX_UNACKED);
    assert_eq!(peer.requests().len(), 20);
    assert_eq!(peer.stats().blocked_writes, 0);
}

#[test]
fn credit_from_hello_limits_and_partial_frames() {
    let (mut c, peer) = conn_pair();
    c.set_max_unacked(1024); // raised to the 2 KiB ack interval
    assert_eq!(c.credit(), MIN_MAX_UNACKED);
    c.set_max_unacked(0); // ignored
    let mut b = IpcBudget::tick();
    assert!(c.enqueue(request_frame(1, 6000)));
    c.flush(&mut b);
    // Only 2 KiB of the 6 KiB frame went out; the peer acks partial frames every 2 KiB, so the rest follows over
    // several calls.
    assert_eq!(peer.stats().bytes_written, 2048);
    for _ in 0..20 {
        let mut b = IpcBudget::tick();
        c.read_bounded(&mut b, 0);
        while c.next_frame().is_some() {}
        c.flush(&mut b);
    }
    assert_eq!(c.queued(), 0);
    assert_eq!(peer.requests().len(), 1);
}

/// A daemon offering more than 4 KiB of credit (or the `WireLimits` default 0) never lifts the §6.0 bound.
#[test]
fn credit_from_hello_never_exceeds_4_kib() {
    let (mut c, peer) = conn_pair();
    c.set_max_unacked(0);
    assert_eq!(c.credit(), DEFAULT_MAX_UNACKED, "0 = the default");
    c.set_max_unacked(1 << 20);
    assert_eq!(c.credit(), DEFAULT_MAX_UNACKED, "clamped to 4 KiB");
    let mut b = IpcBudget::tick();
    assert!(c.enqueue(request_frame(1, 64 * 1024)));
    c.flush(&mut b);
    assert_eq!(peer.stats().bytes_written, DEFAULT_MAX_UNACKED);
    assert!(peer.stats().max_unacked <= DEFAULT_MAX_UNACKED);
}

#[test]
fn editor_requests_only_within_credit_and_size() {
    let (mut c, peer) = conn_pair();
    let mut b = IpcBudget::editor();
    assert!(!c.send_now(request_frame(1, 3000), &mut b), "editor requests are ≤ 2 KiB");
    assert!(c.send_now(request_frame(2, 100), &mut b));
    assert_eq!(peer.requests().len(), 1);
    // Behind a queued frame an editor request is not sent (it would wait behind the queue).
    peer.set_reading(false);
    assert!(c.enqueue(request_frame(3, 3900)));
    c.flush(&mut b);
    assert!(!c.send_now(request_frame(4, 10), &mut b));
}

#[test]
fn silent_peer_read_waits_at_most_the_budget() {
    let peer = ScriptedPeer::default();
    peer.silence();
    let (mut c, peer) = conn_with(peer);
    let mut b = IpcBudget::editor();
    assert_eq!(c.read_bounded(&mut b, 1000), ReadOutcome::Empty);
    assert!(b.spent_us() <= 8_000, "{}", b.spent_us());
    assert!(b.exhausted());
    // No time left: a further read does not wait at all.
    assert_eq!(c.read_bounded(&mut b, 1000), ReadOutcome::Empty);
    assert_eq!(peer.stats().waited_ms, 8);
    assert!(!c.suspect_eof(), "timeouts are not EOF");
    assert!(c.dead().is_none());
}

#[test]
fn closed_peer_is_presumed_eof_after_two_fast_empty_reads() {
    let (mut c, peer) = conn_pair();
    peer.close_now();
    let mut b = IpcBudget::tick();
    assert_eq!(c.read_bounded(&mut b, 5), ReadOutcome::Empty);
    assert!(!c.suspect_eof());
    assert_eq!(c.read_bounded(&mut b, 5), ReadOutcome::Empty);
    assert!(c.suspect_eof());
    // Short reads (timeout < 5 ms) never count.
    let (mut c2, peer2) = conn_pair();
    peer2.close_now();
    c2.read_bounded(&mut b, 0);
    c2.read_bounded(&mut b, 2);
    assert!(!c2.suspect_eof());
    // The confirming write fails: dead.
    assert!(c.enqueue(request_frame(1, 10)));
    c.flush(&mut b);
    assert!(matches!(c.dead(), Some(Dead::Write(_))));
}

#[test]
fn cancelled_write_kills_cancelled_read_keeps() {
    let (mut c, peer) = conn_pair();
    let mut b = IpcBudget::tick();
    peer.cancel_next_read();
    assert_eq!(c.read_bounded(&mut b, 5), ReadOutcome::Cancelled);
    assert!(c.dead().is_none());
    peer.cancel_next_write(7);
    assert!(c.enqueue(request_frame(1, 10)));
    c.flush(&mut b);
    assert!(matches!(c.dead(), Some(Dead::Write(m)) if m.contains("cancelled")));
    // Dead connections neither read nor accept frames.
    assert_eq!(c.read_bounded(&mut b, 5), ReadOutcome::Dead);
    assert!(!c.enqueue(request_frame(2, 10)));
}

#[test]
fn garbage_is_a_framing_error() {
    let (mut c, peer) = conn_pair();
    peer.inject(b"HTTP/1.1 200 OK\r\n\r\n");
    let mut b = IpcBudget::tick();
    assert!(matches!(c.read_bounded(&mut b, 0), ReadOutcome::Data(_)));
    assert!(c.next_frame().is_none());
    assert!(matches!(c.dead(), Some(Dead::Framing(_))));
}

#[test]
fn acks_are_consumed_and_responses_returned() {
    let (mut c, peer) = conn_pair();
    let mut b = IpcBudget::tick();
    let mut f = Vec::new();
    encode(FrameKind::Response, 0, 7, br#"{"g":1,"e":0,"r":null}"#, &mut f).unwrap();
    peer.inject(&f);
    let mut ack = Vec::new();
    gd_proto::frame::encode_ack(5, &mut ack);
    peer.inject(&ack);
    c.read_bounded(&mut b, 0);
    let r = c.next_frame().unwrap();
    assert_eq!(r.header.id, 7);
    assert!(c.next_frame().is_none());
    // An ack beyond what was written is clamped.
    assert_eq!(c.unacked(), 0);
    assert_eq!(c.credit(), DEFAULT_MAX_UNACKED);
}

#[test]
fn split_frames_reassemble_across_reads() {
    let peer = ScriptedPeer::new(PeerConfig { max_read_chunk: 7, ..Default::default() });
    let (mut c, peer) = conn_with(peer);
    let mut f = Vec::new();
    encode(FrameKind::Response, 0, 3, br#"{"g":1,"e":0,"r":{"now_ms":1}}"#, &mut f).unwrap();
    peer.inject(&f);
    let mut got = None;
    for _ in 0..20 {
        let mut b = IpcBudget::tick();
        c.read_bounded(&mut b, 0);
        if let Some(fr) = c.next_frame() {
            got = Some(fr);
            break;
        }
    }
    assert_eq!(got.unwrap().header.id, 3);
}

#[test]
fn meter_records_the_outermost_entry() {
    meter::reset();
    {
        let _e = meter::enter("outer");
        meter::charge(300);
        {
            let _i = meter::enter("inner");
            meter::charge(200);
        }
    }
    {
        let _e = meter::enter("outer");
        meter::charge(100);
    }
    let r = meter::report();
    assert_eq!(r.get("outer"), Some(&(500, 2)));
    assert!(!r.contains_key("inner"));
    meter::reset();
}
