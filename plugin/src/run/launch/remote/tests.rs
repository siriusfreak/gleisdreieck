use super::testkit::{RUNS_DIR, daemon_plugin, peer};
use super::*;
use crate::daemon::client::Purpose;
use crate::run::testutil::ROOT;
use gd_proto::methods as m;
use gd_proto::testkit::Script;

#[test]
fn daemon_roots_use_the_daemon_workspace_and_run_directory() {
    let d = daemon_plugin(peer(), 10);
    assert!(is_daemon(&d.p, ROOT));
    assert!(client(&d.p, ROOT).is_some());
    assert_eq!(ws_root(&d.p, ROOT), ROOT);
    assert_eq!(ws_rel(&d.p, ROOT, "/project/a/b.java").as_deref(), Some("a/b.java"));
    assert_eq!(ws_rel(&d.p, ROOT, "/elsewhere/x"), None);
    assert_eq!(abs_in_root(&d.p, ROOT, "a/BUILD").as_deref(), Some("/project/a/BUILD"));
    assert_eq!(runs_dir(&d.p, ROOT).as_deref(), Some(RUNS_DIR));
    // A fallback root has no client.
    let q = crate::run::testutil::plugin(crate::run::testutil::ALL_CAPS);
    assert!(client(&q, ROOT).is_none() && runs_dir(&q, ROOT).is_none());
}

#[test]
fn gather_waits_for_every_id_within_its_limit() {
    let peer = peer();
    peer.on(m::Status::NAME, |_| Script::reply(&gd_proto::WorkspaceStatus::default()).after(30));
    let d = daemon_plugin(peer, 0);
    let ids: Vec<u64> = (0..12)
        .map(|_| {
            d.client.with(|c| {
                c.send::<m::Status>(
                    &m::RootRef { root: ROOT.into() },
                    crate::daemon::client::Purpose::Wait,
                    &mut IpcBudget::none(),
                )
                .unwrap()
            })
        })
        .collect();
    let (done, spent) = d.client.with(|c| gather(c, &ids, 1000));
    assert!(done.iter().all(|x| *x), "{done:?}");
    assert!(spent < 1_000_000);
    for id in ids {
        assert!(d.client.with(|c| c.take::<m::Status>(id)).unwrap().is_ok());
    }
    // A silent daemon: the limit holds.
    let d = daemon_plugin(peer_silent(), 0);
    let id = d.client.with(|c| {
        c.send::<m::Status>(
            &m::RootRef { root: ROOT.into() },
            crate::daemon::client::Purpose::Wait,
            &mut IpcBudget::none(),
        )
        .unwrap()
    });
    let (done, spent) = d.client.with(|c| gather(c, &[id], 40));
    assert_eq!(done, [false]);
    assert!(spent <= 41_000, "{spent}");
}

fn peer_silent() -> gd_proto::testkit::ScriptedPeer {
    let p = peer();
    p.fallback(|r| if r.method == m::HelloM::NAME { Script::Default } else { Script::Silence });
    p
}

#[test]
fn inflight_requests_are_claimed_later_and_die_with_their_connection() {
    let peer = peer();
    peer.on(m::Status::NAME, |_| Script::reply(&gd_proto::WorkspaceStatus::default()).after(100));
    let d = daemon_plugin(peer, 0);
    let params = m::RootRef { root: ROOT.into() };
    let inf = d.client.with(|c| Inflight::send::<m::Status>(c, &params, &mut IpcBudget::none())).unwrap();
    assert!(matches!(d.client.with(|c| inf.poll::<m::Status>(c)), Polled::Waiting));
    d.advance(150);
    d.client.with(collect_now);
    assert!(matches!(d.client.with(|c| inf.poll::<m::Status>(c)), Polled::Done(Ok(_))));
    // After a reconnect the old id means nothing.
    let inf = d.client.with(|c| Inflight::send::<m::Status>(c, &params, &mut IpcBudget::none())).unwrap();
    let (conn, _) = crate::daemon::testkit::conn_with(super::testkit::peer());
    d.client.with(|c| c.attach(conn));
    assert!(!d.client.with(|c| inf.alive(c)));
    assert!(matches!(d.client.with(|c| inf.poll::<m::Status>(c)), Polled::Gone));
}

/// A restarted daemon (new pid and start time) behind a fresh connection: its ids restart at 1.
fn restarted_peer() -> gd_proto::testkit::ScriptedPeer {
    let mut hello = gd_proto::testkit::default_hello_reply();
    hello.daemon.workspace = ROOT.into();
    hello.daemon.runs_dir = RUNS_DIR.into();
    hello.daemon.version = "3.0.0".into();
    hello.daemon.pid = 777;
    hello.daemon.started_ms = 1_234;
    hello.session = 9;
    let p = gd_proto::testkit::ScriptedPeer::new(gd_proto::testkit::PeerConfig { hello, ..Default::default() });
    p.on(m::Status::NAME, |_| Script::reply(&gd_proto::WorkspaceStatus::default()).after(10));
    p
}

#[test]
fn an_old_request_never_claims_or_abandons_a_new_connection_s_request_with_the_same_id() {
    let peer = peer();
    peer.on(m::Status::NAME, |_| Script::reply(&gd_proto::WorkspaceStatus::default()).after(100));
    let d = daemon_plugin(peer, 0);
    let params = m::RootRef { root: ROOT.into() };
    let old = d.client.with(|c| Inflight::send::<m::Status>(c, &params, &mut IpcBudget::none())).unwrap();
    // Reconnect to a restarted daemon and redo the handshake: ids restart, so the new connection's requests reuse
    // the old ids and its stream soon passes the old request's offset.
    let fresh = crate::daemon::testkit::ready_client(restarted_peer());
    let conn = fresh.with(|c| c.conn.take()).unwrap();
    let hello = fresh.with(|c| c.hello.clone());
    d.client.with(|c| {
        c.attach(conn);
        c.hello = hello;
    });
    // While the new stream is still shorter than the old one, polling the old request must not abandon the new
    // connection's request that got the same id.
    let new = d.client.with(|c| c.send::<m::Status>(&params, Purpose::Wait, &mut IpcBudget::none())).unwrap();
    assert_eq!(new, old.id, "the test needs the id collision");
    assert!(matches!(d.client.with(|c| old.poll::<m::Status>(c)), Polled::Gone));
    let mut b = IpcBudget::ms(100);
    assert!(d.client.with(|c| c.collect(&mut b, Some(new))), "the new request's reply is still awaited");
    assert!(d.client.with(|c| c.take::<m::Status>(new)).is_some_and(|r| r.is_ok()));
    // Same id and the new stream past the old offset: the old request is still gone and claims nothing.
    let new2 = d.client.with(|c| c.send::<m::Status>(&params, Purpose::Wait, &mut IpcBudget::none())).unwrap();
    let old2 = Inflight { id: new2, ..old.clone() };
    assert!(d.client.with(|c| c.conn.as_ref().unwrap().stream_end()) >= old2.stream_end);
    let mut b = IpcBudget::ms(100);
    assert!(d.client.with(|c| c.collect(&mut b, Some(new2))));
    assert!(!d.client.with(|c| old2.alive(c)));
    assert!(matches!(d.client.with(|c| old2.poll::<m::Status>(c)), Polled::Gone));
    assert!(d.client.with(|c| c.take::<m::Status>(new2)).is_some_and(|r| r.is_ok()));
}

#[test]
fn briefs_become_summaries() {
    let b = gd_index::TargetBrief {
        label: "//a:t".into(),
        kind: "java_test".into(),
        flags: gd_index::TargetFlags(gd_index::TargetFlags::TEST),
        build_file: Some("a/BUILD".into()),
        line: Some(3),
    };
    let t = summary_of_brief(&b);
    assert!(t.is_test && !t.is_executable && !t.external);
    assert_eq!((t.build_file.as_deref(), t.build_line), (Some("a/BUILD"), Some(3)));
    assert_eq!(t.langs.first(), Some(&gd_index::Lang::Java));
}
