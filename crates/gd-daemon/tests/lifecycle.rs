//! Lifecycle acceptance of WP22 with real processes in temporary homes (docs/DESIGN-v3-daemon.md §3, §12.1 WP22):
//! `ensure` cold/running, host-kill emulation through the real launcher, 20 concurrent `ensure`s + a `serve` with
//! another `XDG_CACHE_HOME`, idle exit, stale socket, other-host lock, 54-character `HOME`, engine upgrade re-exec,
//! unsafe directories, version mismatch, crash loop, CLI subcommands.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

mod common;

use common::*;
use gd_daemon::sys;
use gd_proto::ensure::EnsureCode;
use gd_proto::methods;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

fn stop(h: &TempHome) {
    let out = h.cmd(Path::new(ENGINE)).args(["stop", "--project", &h.ws_str(), "--force"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
}

#[test]
fn ensure_cold_then_running_then_stop() {
    let h = TempHome::new("c");
    let (l, code, cold) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l:?}\n{}", h.log());
    assert!(l.ok);
    assert_eq!(l.started, Some(true));
    assert_eq!(l.socket.as_deref(), Some(h.socket().to_str().unwrap()));
    assert_eq!(l.workspace.as_deref(), Some(h.canonical_ws().to_str().unwrap()));
    assert_eq!(l.proto, Some(gd_proto::PROTO));
    // CI kind: asserted at 3× the 500 ms / 300 ms budgets (§1.4); the numbers are printed for the report.
    assert!(cold < Duration::from_millis(1500), "cold ensure took {cold:?}");
    let (l2, code2, warm) = h.ensure(&h.ws_str());
    assert_eq!(code2, 0);
    assert_eq!(l2.started, Some(false));
    assert_eq!(l2.pid, l.pid);
    assert!(warm < Duration::from_millis(900), "ensure against a running daemon took {warm:?}");
    eprintln!("ensure cold {cold:?}, running {warm:?}");
    // Hardening (§8.2): dirs 0700, socket 0600, lock 0600.
    assert_eq!(mode(&h.run_dir()), 0o700);
    assert_eq!(mode(&h.home.join(".cache/gleisdreieck")), 0o700);
    assert_eq!(mode(&h.socket()), 0o600);
    assert_eq!(mode(&h.lock()), 0o600);
    assert_eq!(mode(&h.state_dir()), 0o700);
    // A project root below the workspace gets an alias (raw string hash, U-38).
    let sub = format!("{}/sub/", h.ws_str());
    let (l3, code3, _) = h.ensure(&sub);
    assert_eq!(code3, 0);
    let alias = l3.alias.unwrap();
    assert!(alias.ends_with(&format!("{}.sock", gd_proto::paths::hash12(&sub))), "{alias}");
    assert_eq!(std::fs::read_link(&alias).unwrap(), Path::new(&format!("{}.sock", h.w12())));
    let mut c = gd_daemon::server::client::Client::connect(Path::new(&alias)).unwrap();
    assert!(c.hello(gd_proto::ClientKind::Test, "t", false).is_ok());
    // Lock content and daemon.json.
    let lock: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(h.lock()).unwrap()).unwrap();
    assert_eq!(lock["pid"].as_u64(), l.pid.map(u64::from));
    assert_eq!(lock["host_id"], "test-host-a");
    let dj = h.daemon_json().unwrap();
    assert!(dj["exited"].is_null());
    // status / print-meta CLI.
    let st = h.cmd(Path::new(ENGINE)).args(["status", "--project", &h.ws_str()]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(v["running"], true);
    assert_eq!(v["status"]["daemon"]["version"], gd_daemon::config::VERSION);
    let meta = h.cmd(Path::new(ENGINE)).arg("print-meta").output().unwrap();
    assert!(String::from_utf8_lossy(&meta.stdout).contains("\"index_format\""));
    drop(c);
    stop(&h);
    let pid = l.pid.unwrap() as i32;
    assert!(wait_until(Duration::from_secs(5), || !sys::pid_alive(pid)), "daemon still alive after stop");
    assert!(!h.socket().exists(), "socket removed on graceful exit");
    assert!(Path::new(&alias).symlink_metadata().is_ok(), "aliases stay (F-m4)");
    assert_eq!(h.daemon_json().unwrap()["exited"], "clean");
    let st = h.cmd(Path::new(ENGINE)).args(["status", "--project", &h.ws_str()]).output().unwrap();
    assert!(String::from_utf8_lossy(&st.stdout).contains("\"running\":false"));
}

/// The host's spawn: `process_group(0)` + piped stdio; the leader exits; `kill(-pgid, SIGKILL)` (verify-daemon-host
/// §2.2–§2.3). The daemon must survive in its own session, and the host's readers must see EOF.
#[test]
fn host_kill_emulation_through_the_real_launcher() {
    let h = TempHome::new("k");
    let bin = h.home.join("bin");
    install(&launcher(), &bin.join("gleisdreieck-daemon"));
    install(Path::new(ENGINE), &bin.join("gleisdreieckd"));
    let mut cmd = h.ensure_cmd(&bin.join("gleisdreieck-daemon"), &h.ws_str());
    cmd.process_group(0).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let launcher_pid = child.id() as i32;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    // Readers in threads: they must reach EOF (no inherited pipe fds in the daemon).
    let (tx, rx) = std::sync::mpsc::channel();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        let _ = tx.send(("stdout", s));
    });
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        let _ = tx2.send(("stderr", s));
    });
    let status = child.wait().unwrap();
    // Like try_wait_process: the leader exited → kill the original group.
    let _ = sys::kill_group(launcher_pid, sys::SIGKILL);
    let mut got = std::collections::HashMap::new();
    for _ in 0..2 {
        let (k, v) = rx.recv_timeout(Duration::from_secs(5)).expect("a host-side reader did not see EOF");
        got.insert(k, v);
    }
    assert!(status.success(), "{status}: {got:?}");
    let line = gd_proto::ensure::EnsureLine::parse(&got["stdout"]).unwrap();
    assert!(line.ok && line.started == Some(true), "{line:?}");
    let pid = line.pid.unwrap() as i32;
    assert_ne!(pid, launcher_pid);
    std::thread::sleep(Duration::from_millis(100));
    assert!(sys::pid_alive(pid), "daemon died with the launcher's group");
    assert_eq!(sys::getsid(pid).unwrap(), pid, "the daemon leads its own session");
    assert_ne!(sys::getpgid(pid).unwrap(), launcher_pid);
    // The daemon answers.
    let mut c = h.client();
    assert!(c.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    // It runs the engine found next to the launcher, and knows the launcher (upgrade re-exec path).
    let dj = h.daemon_json().unwrap();
    assert!(dj["engine"].as_str().unwrap().ends_with("bin/gleisdreieckd"), "{dj}");
    stop(&h);
}

/// 20 concurrent `ensure`s plus one terminal `serve` with another `XDG_CACHE_HOME` → exactly one daemon (§3.4).
#[test]
fn twenty_concurrent_ensures_and_a_serve_start_one_daemon() {
    let h = TempHome::new("r");
    let mut children = Vec::new();
    for _ in 0..20 {
        let mut c = h.ensure_cmd(Path::new(ENGINE), &h.ws_str());
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        children.push(c.spawn().unwrap());
    }
    let mut serve = h.cmd(Path::new(ENGINE));
    serve
        .env("XDG_CACHE_HOME", h.home.join("xdg"))
        .args(["serve", "--workspace", &h.ws_str(), "--idle-exit", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let serve = serve.spawn().unwrap();
    let serve_pid = serve.id();
    let lines: Vec<_> = children.into_iter().map(|c| parse_line(&c.wait_with_output().unwrap())).collect();
    // The serve either lost (exits with already_running) or is the daemon.
    let (serve_line, serve_running) = {
        let start = Instant::now();
        let mut serve = serve;
        loop {
            if let Some(_st) = serve.try_wait().unwrap() {
                let out = serve.wait_with_output().unwrap();
                break (Some(parse_line(&out)), None);
            }
            if start.elapsed() > Duration::from_secs(3) {
                break (None, Some(serve));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let ok_pids: std::collections::BTreeSet<u32> = lines.iter().filter(|l| l.ok).filter_map(|l| l.pid).collect();
    let started = lines.iter().filter(|l| l.started == Some(true)).count();
    match (&serve_line, serve_running) {
        (Some(sl), None) => {
            // The ensures won: one of them started the daemon, everyone reports it.
            assert_eq!(sl.code, Some(EnsureCode::AlreadyRunning), "{sl:?}");
            assert!(lines.iter().all(|l| l.ok), "{lines:?}");
            assert_eq!(ok_pids.len(), 1, "{lines:?}");
            assert_eq!(started, 1, "exactly one ensure started the server: {lines:?}");
            assert_eq!(sl.pid.map(|p| ok_pids.contains(&p)), Some(true));
            stop(&h);
        }
        (None, Some(mut s)) => {
            // The serve won: the ensures (other state dir) report already_running with its pid; none started one.
            assert_eq!(started, 0, "{lines:?}");
            for l in &lines {
                assert!(l.ok || l.code == Some(EnsureCode::AlreadyRunning), "{l:?}");
                assert_eq!(l.pid, Some(serve_pid), "{l:?}");
            }
            let _ = s.kill();
            let _ = s.wait();
        }
        _ => unreachable!(),
    }
}

#[test]
fn idle_exit_after_the_last_session_leaves() {
    let mut h = TempHome::new("i");
    h.extra_env = vec![("GLEISDREIECK_IDLE_EXIT_MS".into(), "600".into())];
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l:?}");
    let pid = l.pid.unwrap() as i32;
    let c = h.client();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(sys::pid_alive(pid), "a connected session keeps the daemon");
    let t = Instant::now();
    drop(c);
    assert!(wait_until(Duration::from_secs(5), || !sys::pid_alive(pid)), "no idle exit");
    let dt = t.elapsed();
    assert!(dt >= Duration::from_millis(500), "exited too early: {dt:?}");
    eprintln!("idle exit {dt:?} after the last disconnect (period 600 ms, 1 s tick)");
    assert!(!h.socket().exists());
    assert_eq!(h.daemon_json().unwrap()["exited"], "clean");
}

#[test]
fn stale_socket_and_stale_lock_are_recovered() {
    let h = TempHome::new("s");
    // A previous daemon of this host died hard: socket file left, lock content names a dead pid.
    std::fs::create_dir_all(h.run_dir()).unwrap();
    std::fs::set_permissions(h.home.join(".cache/gleisdreieck"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(h.run_dir(), std::fs::Permissions::from_mode(0o700)).unwrap();
    drop(std::os::unix::net::UnixListener::bind(h.socket()).unwrap());
    assert!(h.socket().exists());
    // (A child spawned concurrently by another test may briefly inherit the listener before CLOEXEC is set.)
    assert!(wait_until(Duration::from_secs(5), || std::os::unix::net::UnixStream::connect(h.socket()).is_err()));
    std::fs::write(h.lock(), r#"{"pid":999999,"host_id":"test-host-a","boot_id":"x","state_dir":"/old"}"#).unwrap();
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l:?}\n{}", h.log());
    assert_eq!(l.started, Some(true));
    let mut c = h.client();
    assert!(c.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    stop(&h);
}

#[test]
fn a_lock_of_another_host_is_never_broken() {
    let h = TempHome::new("o");
    std::fs::create_dir_all(h.run_dir()).unwrap();
    std::fs::set_permissions(h.home.join(".cache/gleisdreieck"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(h.run_dir(), std::fs::Permissions::from_mode(0o700)).unwrap();
    // The other host's socket file (unreachable from here) must stay.
    drop(std::os::unix::net::UnixListener::bind(h.socket()).unwrap());
    std::fs::write(h.lock(), r#"{"pid":4242,"host_id":"other-host-b","state_dir":"/x"}"#).unwrap();
    // (a) lock free (flock does not span hosts, U-31): still other_host.
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 3);
    assert_eq!(l.code, Some(EnsureCode::OtherHost), "{l:?}");
    assert_eq!(l.host.as_deref(), Some("other-host-b"));
    assert!(h.socket().exists(), "the other host's socket was removed");
    // (b) lock held.
    let f = gd_daemon::lifecycle::lock::open(&h.lock()).unwrap();
    assert_eq!(gd_daemon::lifecycle::lock::try_lock(&f).unwrap(), gd_daemon::lifecycle::lock::TryLock::Acquired);
    let (l, _, _) = h.ensure(&h.ws_str());
    assert_eq!(l.code, Some(EnsureCode::OtherHost), "{l:?}");
    // A terminal serve refuses too.
    let out = h.cmd(Path::new(ENGINE)).args(["serve", "--workspace", &h.ws_str()]).output().unwrap();
    assert_eq!(parse_line(&out).code, Some(EnsureCode::OtherHost));
    assert!(h.socket().exists());
    assert!(std::fs::read_to_string(h.lock()).unwrap().contains("other-host-b"));
}

#[test]
fn home_of_54_characters_binds_and_55_is_too_long() {
    let n = std::process::id();
    let base = format!("/tmp/gd22h{n}-");
    let h54 = format!("{base}{}", "x".repeat(54 - base.len()));
    assert_eq!(h54.len(), 54);
    assert_eq!(gd_proto::paths::max_home_len(), 54);
    let h = TempHome::at(h54.clone().into());
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l:?}\n{}", h.log());
    assert_eq!(l.socket.as_ref().map(String::len), Some(gd_proto::paths::MAX_SOCKET_PATH));
    let mut c = h.client();
    assert!(c.call::<methods::Ping>(&methods::NoParams {}).is_ok());
    stop(&h);
    let h55 = TempHome::at(format!("{h54}y").into());
    let (l, code, _) = h55.ensure(&h55.ws_str());
    assert_eq!(code, 3);
    assert_eq!(l.code, Some(EnsureCode::PathTooLong));
    assert_eq!(l.limit, Some(54));
    assert!(l.leads_to_fallback());
}

/// Engine replaced on disk → `upgrade_pending` → re-exec at idle through the launcher, same pid (§3.6).
/// G3-2 (§1.4 "memory steady"): `ensure` starts `serve` with the allocator settings (macOS: `MallocSpaceEfficient=1`,
/// read by libmalloc at exec), `serve` removes them from its own environment at once (so Bazel and git never inherit
/// them: the log line has no "still in the environment" suffix), and a `daemon.toml [env]` entry of the user wins.
#[test]
fn serve_gets_the_allocator_env_and_keeps_it_from_children() {
    use gd_daemon::config::{ALLOCATOR_ENV, ALLOCATOR_ENV_MARK};
    let h = TempHome::new("m");
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l:?}\n{}", h.log());
    let lines = |log: &str| log.lines().filter(|l| l.contains("allocator: ")).map(str::to_string).collect::<Vec<_>>();
    let log = h.log();
    if ALLOCATOR_ENV.is_empty() {
        assert!(lines(&log).is_empty(), "{log}");
        stop(&h);
        return;
    }
    let want: Vec<String> = ALLOCATOR_ENV.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let got = lines(&log);
    assert_eq!(got.len(), 1, "{log}");
    assert!(got[0].ends_with(&format!("allocator: {}", want.join(" "))), "{}", got[0]);
    // The exec environment of `serve` (what the allocator read) has the settings and the marker.
    let pid = l.pid.unwrap().to_string();
    let ps = std::process::Command::new("ps").args(["-E", "-ww", "-o", "command=", "-p", &pid]).output().unwrap();
    let ps = String::from_utf8_lossy(&ps.stdout);
    for w in &want {
        assert!(ps.contains(&format!(" {w}")), "{w} not in the exec environment: {ps}");
    }
    assert!(ps.contains(ALLOCATOR_ENV_MARK), "{ps}");
    stop(&h);
    let old = l.pid.unwrap() as i32;
    assert!(wait_until(Duration::from_secs(10), || !sys::pid_alive(old)), "the daemon did not exit");
    // A value the user configured for the daemon's children wins: nothing is injected (and nothing removed).
    let (k, _) = ALLOCATOR_ENV[0];
    let cfg = h.home.join(".config/gleisdreieck");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("daemon.toml"), format!("[env]\n{k} = \"0\"\n")).unwrap();
    let (l2, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l2:?}\n{}", h.log());
    assert_ne!(l2.pid, l.pid);
    assert_eq!(lines(&h.log()).len(), 1, "{}", h.log());
    let ps = std::process::Command::new("ps")
        .args(["-E", "-ww", "-o", "command=", "-p", &l2.pid.unwrap().to_string()])
        .output();
    let ps = String::from_utf8_lossy(&ps.unwrap().stdout).into_owned();
    assert!(ps.contains(&format!(" {k}=0")) && !ps.contains(ALLOCATOR_ENV_MARK), "{ps}");
    stop(&h);
}

#[test]
fn engine_replaced_on_disk_reexecs_with_the_same_pid() {
    let mut h = TempHome::new("u");
    h.extra_env.push(("GLEISDREIECK_ENGINE_CHECK_MS".into(), "100".into()));
    let bin = h.home.join("bin");
    install(&launcher(), &bin.join("gleisdreieck-daemon"));
    install(Path::new(ENGINE), &bin.join("gleisdreieckd"));
    let out = h.ensure_cmd(&bin.join("gleisdreieck-daemon"), &h.ws_str()).output().unwrap();
    let l = parse_line(&out);
    assert!(l.ok, "{l:?}\n{}", h.log());
    let pid = l.pid.unwrap() as i32;
    let started1 = h.daemon_json().unwrap()["started_ms"].as_u64().unwrap();
    let mut c = gd_daemon::server::client::Client::connect(&h.socket()).unwrap();
    c.hello(gd_proto::ClientKind::Test, "t", true).unwrap();
    // "brew upgrade": a new file (new inode) at the same path.
    install(Path::new(ENGINE), &bin.join("gleisdreieckd"));
    // The session hears Restarting, then the connection closes.
    // (Index status events of the wired indexer may come first.)
    let end = Instant::now() + Duration::from_secs(5);
    let ev = loop {
        let ev = c.next_event(end.saturating_duration_since(Instant::now())).expect("Restarting event");
        if !matches!(ev.ev, gd_proto::Event::Status { .. } | gd_proto::Event::IndexChanged { .. }) {
            break ev;
        }
    };
    assert_eq!(ev.ev, gd_proto::Event::Restarting { reason: "upgrade".into() });
    assert!(c.wait_closed(Duration::from_secs(5)));
    assert!(
        wait_until(Duration::from_secs(10), || h.daemon_json().is_some_and(|d| d["from_upgrade"] == true
            && d["exited"].is_null()
            && d["started_ms"].as_u64() > Some(started1))),
        "no re-exec: {}",
        h.log()
    );
    assert!(wait_until(Duration::from_secs(5), || gd_daemon::server::client::Client::connect(&h.socket()).is_ok()));
    let mut c2 = gd_daemon::server::client::Client::connect(&h.socket()).unwrap();
    let r = c2.hello(gd_proto::ClientKind::Test, "t", false);
    assert_eq!(r.as_ref().map(|r| r.daemon.pid as i32).ok(), Some(pid), "same pid after re-exec");
    assert_eq!(r.as_ref().map(|r| r.daemon.upgrade_pending).ok(), Some(false));
    assert_eq!(h.daemon_json().unwrap()["pid"].as_i64(), Some(i64::from(pid)));
    // The re-exec starts the new engine with the allocator settings again (G3-2).
    if !gd_daemon::config::ALLOCATOR_ENV.is_empty() {
        assert_eq!(h.log().matches("allocator: ").count(), 2, "{}", h.log());
    }
    // ensure after the upgrade: same daemon, not started anew.
    let (l2, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0);
    assert_eq!(l2.pid, Some(pid as u32));
    assert_eq!(l2.started, Some(false));
    stop(&h);
}

#[test]
fn unsafe_directories_are_refused() {
    // 0755 run dir.
    let h = TempHome::new("d");
    std::fs::create_dir_all(h.run_dir()).unwrap();
    std::fs::set_permissions(h.home.join(".cache/gleisdreieck"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(h.run_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 3);
    assert_eq!(l.code, Some(EnsureCode::UnsafeDir), "{l:?}");
    assert!(l.message.unwrap().contains("755"));
    // ~/.cache/gleisdreieck as a symlink.
    let h2 = TempHome::new("d");
    std::fs::create_dir_all(h2.home.join(".cache")).unwrap();
    std::fs::create_dir_all(h2.home.join("elsewhere")).unwrap();
    std::fs::set_permissions(h2.home.join("elsewhere"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(h2.home.join("elsewhere"), h2.home.join(".cache/gleisdreieck")).unwrap();
    let (l, _, _) = h2.ensure(&h2.ws_str());
    assert_eq!(l.code, Some(EnsureCode::UnsafeDir), "{l:?}");
    assert!(l.leads_to_fallback());
    // Foreign owner: covered with a stub uid in security::dirs (non-root tests cannot chown).
}

#[test]
fn version_mismatch_crash_loop_and_usage() {
    let h = TempHome::new("v");
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l:?}");
    // A plugin of another major against this 0.x daemon → incompatible (§4.11).
    let mut c = h.cmd(Path::new(ENGINE));
    c.args(gd_proto::ensure::argv(&h.ws_str(), 1, "test/2", 3000));
    let l2 = parse_line(&c.output().unwrap());
    assert_eq!(l2.code, Some(EnsureCode::Incompatible), "{l2:?}");
    assert!(l2.message.unwrap().contains("update"));
    // A terminal serve while it runs → already_running.
    let out = h.cmd(Path::new(ENGINE)).args(["serve", "--workspace", &h.ws_str()]).output().unwrap();
    let sl = parse_line(&out);
    assert_eq!(sl.code, Some(EnsureCode::AlreadyRunning));
    assert_eq!(sl.pid, l.pid);
    stop(&h);
    assert!(wait_until(Duration::from_secs(5), || !sys::pid_alive(l.pid.unwrap() as i32)));
    // Crash loop: three abnormal exits within 10 minutes → crash_loop until --force.
    let now = gd_daemon::config::now_ms();
    for pid in [11, 12, 13] {
        gd_daemon::lifecycle::crashloop::record(&h.state_dir(), pid, now, "test");
    }
    let (l3, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 3);
    assert_eq!(l3.code, Some(EnsureCode::CrashLoop));
    let mut f = h.ensure_cmd(Path::new(ENGINE), &h.ws_str());
    f.arg("--force");
    let l4 = parse_line(&f.output().unwrap());
    assert!(l4.ok, "{l4:?}");
    stop(&h);
    // Usage and no workspace.
    let out = h.cmd(Path::new(ENGINE)).arg("frobnicate").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(parse_line(&out).code, Some(EnsureCode::BadArgs));
    let (l5, code, _) = h.ensure(&h.home.to_string_lossy());
    assert_eq!(code, 3);
    assert_eq!(l5.code, Some(EnsureCode::NoWorkspace));
}

#[test]
fn daemon_exits_when_the_workspace_disappears() {
    let h = TempHome::new("g");
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0, "{l:?}");
    let pid = l.pid.unwrap() as i32;
    std::fs::remove_dir_all(&h.ws).unwrap();
    assert!(wait_until(Duration::from_secs(5), || !sys::pid_alive(pid)), "daemon kept running without a workspace");
}

fn quantiles(mut v: Vec<Duration>) -> (Duration, Duration, Duration) {
    v.sort();
    let q = |p: usize| v[(v.len() * p / 100).min(v.len() - 1)];
    (q(50), q(95), v[v.len() - 1])
}

/// Ref (§1.4, WP22): through the real launcher, `ensure` against a running daemon ≤ 300 ms and cold start to a
/// `ping`-ready socket ≤ 500 ms (release: `scripts/perf.sh gd-daemon`).
#[test]
#[ignore]
fn perf_ensure_running_and_cold() {
    let h = TempHome::new("p");
    let bin = h.home.join("bin");
    install(&launcher(), &bin.join("gleisdreieck-daemon"));
    install(Path::new(ENGINE), &bin.join("gleisdreieckd"));
    let run = |h: &TempHome| {
        let t = Instant::now();
        let out = h.ensure_cmd(&bin.join("gleisdreieck-daemon"), &h.ws_str()).output().unwrap();
        let dt = t.elapsed();
        (parse_line(&out), dt)
    };
    // The first exec of freshly copied binaries pays macOS's one-time code assessment; report it separately.
    let (first, first_dt) = run(&h);
    assert_eq!(first.started, Some(true), "{first:?}");
    stop(&h);
    assert!(wait_until(Duration::from_secs(5), || !sys::pid_alive(first.pid.unwrap() as i32)));
    eprintln!("perf_ensure: first start after install {first_dt:?}");
    let mut cold = Vec::new();
    for _ in 0..20 {
        let (l, dt) = run(&h);
        assert_eq!(l.started, Some(true), "{l:?}");
        let mut c = h.client();
        c.call::<methods::Ping>(&methods::NoParams {}).unwrap();
        cold.push(dt);
        drop(c);
        stop(&h);
        let pid = l.pid.unwrap() as i32;
        assert!(wait_until(Duration::from_secs(5), || !sys::pid_alive(pid)));
    }
    let (l, _) = run(&h);
    assert!(l.ok);
    let mut warm = Vec::new();
    for _ in 0..30 {
        let (l, dt) = run(&h);
        assert_eq!(l.started, Some(false));
        warm.push(dt);
    }
    let (c50, c95, cmax) = quantiles(cold);
    let (w50, w95, wmax) = quantiles(warm);
    eprintln!("perf_ensure: cold p50={c50:?} p95={c95:?} max={cmax:?}; running p50={w50:?} p95={w95:?} max={wmax:?}");
    stop(&h);
    assert!(c95 <= Duration::from_millis(500), "cold start p95 {c95:?}");
    assert!(w95 <= Duration::from_millis(300), "ensure running p95 {w95:?}");
}

/// Ref (§1.4): idle CPU ≤ 0.1 % with no clients and no jobs (20 s window).
#[test]
#[ignore]
fn perf_idle_cpu() {
    let h = TempHome::new("q");
    let (l, code, _) = h.ensure(&h.ws_str());
    assert_eq!(code, 0);
    let pid = l.pid.unwrap() as i32;
    std::thread::sleep(Duration::from_secs(2));
    let c0 = sys::process_cpu_ns(pid).unwrap();
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs(20));
    let c1 = sys::process_cpu_ns(pid).unwrap();
    let pct = (c1 - c0) as f64 / t0.elapsed().as_nanos() as f64 * 100.0;
    eprintln!("perf_idle_cpu: {:.4} % ({} µs CPU in {:?})", pct, (c1 - c0) / 1000, t0.elapsed());
    stop(&h);
    assert!(pct <= 0.1, "idle CPU {pct:.4} %");
}
