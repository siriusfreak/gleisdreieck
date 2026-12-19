use super::*;
use crate::daemon::testkit::{conn_with, ready_client};
use gd_proto::testkit::{Script, ScriptedPeer};

#[test]
fn handshake_and_call() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    client.with(|c| {
        assert!(c.ready());
        assert_eq!(c.hello.as_ref().unwrap().limits.max_unacked, 4096);
        let mut b = IpcBudget::tick();
        let pong = c.call::<methods::Ping>(&methods::NoParams {}, &mut b).unwrap();
        assert_eq!(pong.now_ms, peer.now_ms());
        assert_eq!(c.pending_count(), 0);
    });
    assert_eq!(peer.methods(), ["hello", "ping"]);
    // The hello identifies the plugin and never asks for push.
    let hello = peer.requests()[0].params::<methods::HelloM>().unwrap();
    assert_eq!(hello.client.kind, gd_proto::ClientKind::Plugin);
    assert!(!hello.push);
    assert_eq!(hello.proto, gd_proto::PROTO);
}

#[test]
fn rpc_errors_are_returned() {
    let peer = ScriptedPeer::default();
    peer.on("status", |_| Script::error(ErrorCode::NotReady, "opening_index"));
    let client = ready_client(peer);
    let r =
        client.with(|c| c.call::<methods::Status>(&methods::RootRef { root: "/ws".into() }, &mut IpcBudget::tick()));
    assert!(matches!(r, Err(CallError::Rpc(ref e)) if e.code == ErrorCode::NotReady));
    assert!(is_transient(&r.unwrap_err()));
    assert!(!is_transient(&CallError::Disconnected));
}

#[test]
fn silent_peer_times_out_within_the_budget_and_late_replies_are_skipped() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.on("status", |_| Script::reply(&gd_proto::WorkspaceStatus::default()).after(50));
    let mut b = IpcBudget::tick();
    let r = client.with(|c| c.call::<methods::Status>(&methods::RootRef { root: "/ws".into() }, &mut b));
    assert_eq!(r, Err(CallError::Timeout));
    assert!(b.spent_us() <= 10_000);
    // The reply arrives later and is dropped by id, without decoding.
    peer.advance(100);
    client.with(|c| {
        c.collect(&mut IpcBudget::tick(), None);
        assert_eq!(c.stats.skipped, 1);
        assert_eq!(c.pending_count(), 0);
        assert!(c.completed().is_empty());
    });
}

#[test]
fn stashed_replies_wait_for_the_tick() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer);
    client.with(|c| {
        let mut b = IpcBudget::tick();
        let id = c
            .send::<methods::Status>(
                &methods::RootRef { root: "/ws".into() },
                Purpose::Other("/ws".into(), "status"),
                &mut b,
            )
            .unwrap();
        c.collect(&mut b, None);
        assert!(c.stashed_bytes() > 0);
        assert!(c.has_outstanding());
        let done = c.completed();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].id, id);
        assert_eq!(done[0].method, "status");
        assert!(decode_payload::<methods::Status>(&done[0].payload).is_ok());
        assert_eq!(c.stashed_bytes(), 0);
        assert!(!c.has_outstanding());
    });
}

#[test]
fn meta_tracks_newest_generation_and_event_hint() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.set_meta(ReplyMeta { g: 57, ag: 3, e: 0 });
    peer.queue_event(None, gd_proto::Event::Restarting { reason: "x".into() });
    client.with(|c| {
        c.call::<methods::Ping>(&methods::NoParams {}, &mut IpcBudget::tick()).unwrap();
        assert_eq!(c.meta.g, 57);
        assert_eq!(c.meta.ag, 3);
        assert_eq!(c.meta.e, 1);
    });
}

#[test]
fn slow_peer_is_not_dead() {
    // Replies 300 ms late: overdue three times in a row → a ping, which is answered → the connection stays.
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.on("package.lookup", |_| Script::reply(&vec![gd_proto::DirStateWire::Missing]).after(300));
    for i in 0..4 {
        client.with(|c| {
            let mut b = IpcBudget::editor();
            let key = super::super::cache::FillKey::Dirs(vec![format!("d{i}")]);
            c.send::<methods::PackageLookup>(
                &methods::DirsParams { dirs: vec![format!("d{i}")] },
                Purpose::Fill(key),
                &mut b,
            )
            .unwrap();
            c.collect(&mut b, None);
        });
        peer.advance(100);
        client.with(|c| assert!(c.check_health(&mut IpcBudget::tick())));
    }
    peer.advance(200);
    client.with(|c| {
        assert!(c.stats.overdue >= 3, "{:?}", c.stats);
        assert_eq!(c.stats.pings, 1);
        // The late replies and the ping's reply arrive.
        c.collect(&mut IpcBudget::tick(), None);
        assert!(c.check_health(&mut IpcBudget::tick()));
        assert!(c.dead().is_none());
    });
    peer.advance(2000);
    client.with(|c| {
        c.collect(&mut IpcBudget::tick(), None);
        assert!(c.check_health(&mut IpcBudget::tick()), "{:?}", c.dead());
        assert_eq!(c.stats.fills, 4);
    });
}

#[test]
fn silent_peer_is_detected_dead() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.silence();
    for i in 0..3 {
        client.with(|c| {
            let mut b = IpcBudget::editor();
            let key = super::super::cache::FillKey::Dirs(vec![format!("d{i}")]);
            c.send::<methods::PackageLookup>(
                &methods::DirsParams { dirs: vec![format!("d{i}")] },
                Purpose::Fill(key),
                &mut b,
            )
            .unwrap();
        });
    }
    peer.advance(100);
    client.with(|c| {
        assert!(c.check_health(&mut IpcBudget::tick()));
        assert_eq!(c.stats.pings, 1);
    });
    peer.advance(500);
    client.with(|c| assert!(c.check_health(&mut IpcBudget::tick())));
    peer.advance(600);
    client.with(|c| {
        assert!(!c.check_health(&mut IpcBudget::tick()));
        assert_eq!(c.dead(), Some(Dead::Unresponsive));
    });
}

#[test]
fn closed_peer_is_detected_dead_via_the_confirming_ping() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.close_now();
    client.with(|c| {
        let mut b = IpcBudget::tick();
        // Two fast empty reads with a real timeout (the host's EOF looks like a timeout without waiting).
        c.collect_with(&mut b, None, 5);
        c.collect_with(&mut b, None, 5);
        assert!(!c.check_health(&mut b), "the ping write hits the broken pipe");
        assert!(matches!(c.dead(), Some(Dead::Write(_))));
    });
}

#[test]
fn editor_sends_fail_fast_without_credit_or_connection() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.set_reading(false);
    client.with(|c| {
        let mut b = IpcBudget::tick();
        // Fill the credit with a non-editor request.
        let big = methods::LabelsParams { labels: (0..200).map(|i| format!("//pkg/sub{i}:target_{i}")).collect() };
        c.send::<methods::TargetInfo>(&big, Purpose::Discard, &mut b).unwrap();
        let key = super::super::cache::FillKey::Dirs(vec!["a".into()]);
        let r = c.send::<methods::PackageLookup>(
            &methods::DirsParams { dirs: vec!["a".into()] },
            Purpose::Fill(key),
            &mut b,
        );
        assert_eq!(r, Err(CallError::NoCredit));
        assert_eq!(c.stats.no_credit, 1);
        c.disconnect(Dead::Closed);
        assert_eq!(
            c.send::<methods::Ping>(&methods::NoParams {}, Purpose::Discard, &mut b),
            Err(CallError::Disconnected)
        );
    });
    assert_eq!(peer.stats().blocked_writes, 0);
}

#[test]
fn pending_is_bounded() {
    let peer = ScriptedPeer::default();
    peer.silence();
    let (conn, _) = conn_with(peer);
    let client = Client::new(conn);
    client.with(|c| {
        let mut b = IpcBudget::tick();
        let mut n = 0;
        while c.send::<methods::Ping>(&methods::NoParams {}, Purpose::Discard, &mut b).is_ok() {
            n += 1;
            assert!(n <= MAX_PENDING);
        }
        assert_eq!(n, MAX_PENDING);
        // At most 8 editor requests in flight.
        let p2 = ScriptedPeer::default();
        p2.silence();
        let mut c2 = Core::with_conn(conn_with(p2).0);
        let mut e = 0;
        while c2
            .send::<methods::PackageLookup>(
                &methods::DirsParams { dirs: vec![format!("{e}")] },
                Purpose::Discard,
                &mut b,
            )
            .is_ok()
        {
            e += 1;
            assert!(e <= MAX_EDITOR_INFLIGHT);
        }
        assert_eq!(e, MAX_EDITOR_INFLIGHT);
    });
}

#[test]
fn client_handle_equality_and_debug() {
    let a = Client::default();
    let b = a.clone();
    assert!(a.same(&b));
    assert!(!a.same(&Client::default()));
    assert!(format!("{a:?}").contains("Core"));
}

/// §6.0 rule 5 / E-7: a daemon that dies while the credit is exhausted (no `Ack` for the last 4 KiB) leaves the
/// confirming `ping` in the send queue; presumed EOF must still be confirmed within the ping timeout instead of the
/// root staying "connected" to a dead socket forever.
#[test]
fn closed_peer_with_exhausted_credit_is_detected_dead() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.set_reading(false);
    client.with(|c| {
        let mut b = IpcBudget::tick();
        let big = methods::LabelsParams { labels: (0..400).map(|i| format!("//pkg/sub{i}:target_{i}")).collect() };
        c.send::<methods::TargetInfo>(&big, Purpose::Discard, &mut b).unwrap();
        assert_eq!(c.conn.as_ref().unwrap().credit(), 0);
    });
    peer.close_now();
    let mut alive = true;
    for _ in 0..12 {
        client.with(|c| {
            let mut b = IpcBudget::tick();
            c.collect_with(&mut b, None, 5);
            c.collect_with(&mut b, None, 5);
            alive = c.check_health(&mut b);
        });
        if !alive {
            break;
        }
        peer.advance(250);
    }
    assert!(!alive, "the dead connection was never detected");
    client.with(|c| assert_eq!(c.dead(), Some(Dead::Eof)));
    assert_eq!(peer.stats().blocked_writes, 0);
}

/// Gate items 2/9: the host's `read` is not free even with timeout 0 (it waits on a timer: 3–14 ms seen under load),
/// and every editor call starts with a 0 ms collect. Without a pending request or unacked bytes nothing can arrive,
/// so no `read` is made; with one, the collect still reads (and the reply is applied).
#[test]
fn idle_collects_make_no_host_read() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    // The handshake's bytes are acked by the reply's arrival or by the next read.
    client.with(|c| {
        c.collect(&mut IpcBudget::tick(), None);
    });
    let before = peer.stats().reads;
    client.with(|c| {
        assert!(!c.expects_bytes());
        for _ in 0..5 {
            assert!(!c.collect(&mut IpcBudget::editor(), None));
        }
    });
    assert_eq!(peer.stats().reads, before, "idle collects read nothing");
    // A pending request: the collect reads and applies its reply.
    peer.on("status", |_| Script::reply(&gd_proto::WorkspaceStatus::default()).after(5));
    let id = client.with(|c| {
        c.send::<methods::Status>(&methods::RootRef { root: "/ws".into() }, Purpose::Wait, &mut IpcBudget::none())
            .unwrap()
    });
    client.with(|c| assert!(c.expects_bytes()));
    peer.advance(10);
    client.with(|c| {
        c.collect(&mut IpcBudget::editor(), None);
        assert!(c.take::<methods::Status>(id).is_some(), "the reply was read");
    });
    assert!(peer.stats().reads > before);
    // A collect that waits (ticks give a just-sent `events.poll` 0–2 ms) still reads.
    let n = peer.stats().reads;
    client.with(|c| c.collect_with(&mut IpcBudget::tick(), None, 2));
    assert!(peer.stats().reads > n);
}

/// 0.2.1 (the user's "too many requests to the daemon" while a long Bazel command held the daemon): a daemon that
/// answers nothing for a long time. Editor lookups, polls and command calls keep coming; abandoned requests free their
/// slots after [`ABANDONED_SLOT_MS`], so the pending set stays bounded and requests go out again, and a command call
/// never fails with `Full` once the stale slots are gone.
#[test]
fn a_stalled_daemon_does_not_pile_up_requests() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.silence();
    let params = methods::LabelsParams { labels: vec!["//a:b".into()] };
    let mut max_pending = 0;
    let mut full_after_window = 0;
    for i in 0..3000u64 {
        client.with(|c| {
            let r = c.call::<methods::TargetBrief>(&params, &mut IpcBudget::editor());
            assert!(r.is_err());
            if matches!(r, Err(CallError::Full)) && i * 50 > ABANDONED_SLOT_MS + 1000 && i % 200 == 0 {
                full_after_window += 1;
            }
            if i % 20 == 0 {
                let _ = c.send::<methods::Ping>(&methods::NoParams {}, Purpose::Discard, &mut IpcBudget::tick());
            }
            max_pending = max_pending.max(c.pending_count());
        });
        peer.advance(50);
    }
    assert!(max_pending < MAX_PENDING, "bounded: {max_pending}");
    // Every 10 s window frees the editor slots again: a command call gets out (and times out quietly).
    peer.advance(ABANDONED_SLOT_MS + 1000);
    let r =
        client.with(|c| c.call::<methods::Status>(&methods::RootRef { root: "/ws".into() }, &mut IpcBudget::tick()));
    assert!(matches!(r, Err(CallError::Timeout)), "{r:?}");
    assert!(client.with(|c| c.stats.evicted) > 0);
    let _ = full_after_window;
}
