//! Tests of `StdHostIo` (moved from `tools/gd-cli/src/hostio.rs`) plus the v3 additions: `StdLimits` presets, native
//! caps lifted, lossless backpressure, wake-ups, SIGINT, `Send`.

use crate::fs::walk_matches;
use crate::pipe::take_text;
use crate::*;
use gd_engine::{Exit, HostIo, IoError, ProcId, Spawn};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gd-hostio-std-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn sh_spawn(script: &str, lossless: Option<u32>) -> Spawn {
    Spawn { program: "sh".into(), args: vec!["-c".into(), script.into()], env: Vec::new(), lossless }
}

fn sh(io: &mut StdHostIo, root: &Path, script: &str, lossless: Option<u32>) -> Result<ProcId, IoError> {
    io.grant("process:sh");
    io.set_program("sh", "/bin/sh");
    io.spawn(&root.to_string_lossy(), &sh_spawn(script, lossless))
}

fn drain(io: &mut StdHostIo, id: ProcId) -> (String, String, Exit) {
    let (mut o, mut e) = (String::new(), String::new());
    for _ in 0..4000 {
        match io.poll(id) {
            Ok(c) => {
                o.push_str(&c.stdout);
                e.push_str(&c.stderr);
                if let Some(x) = c.exit {
                    return (o, e, x);
                }
            }
            Err(err) => panic!("poll: {err}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("no exit");
}

/// Waits until `f` holds (≤ 10 s).
fn wait_until(mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(10), "condition not reached");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn take_text_cuts_on_utf8_boundaries() {
    let mut d = VecDeque::from("aé".as_bytes().to_vec());
    d.pop_back(); // incomplete é
    assert_eq!(take_text(&mut d, 10, false), "a");
    assert_eq!(d.len(), 1);
    d.push_back(0xA9);
    assert_eq!(take_text(&mut d, 10, false), "é");
    let mut d = VecDeque::from("ééé".as_bytes().to_vec());
    assert_eq!(take_text(&mut d, 3, false), "é", "max inside a char → shorter cut");
    let mut d = VecDeque::from(vec![b'x', 0xff, b'y']);
    assert_eq!(take_text(&mut d, 10, false), "x\u{fffd}y");
    let mut d = VecDeque::from(vec![0xff, b'a', 0xe2, 0x82]);
    assert_eq!(take_text(&mut d, 10, false), "\u{fffd}a", "invalid byte before an incomplete sequence");
    d.push_back(0xac);
    assert_eq!(take_text(&mut d, 10, false), "€");
    let mut d = VecDeque::from(vec![0xc3]);
    assert_eq!(take_text(&mut d, 10, false), "", "lone lead byte waits");
    assert_eq!(take_text(&mut d, 10, true), "\u{fffd}", "…until EOF");
    assert!(d.is_empty());
    let mut d = VecDeque::from("x€".as_bytes().to_vec());
    assert_eq!(take_text(&mut d, usize::MAX, false), "x€", "native: unbounded poll");
}

#[test]
fn take_text_from_a_wrapped_ring_buffer() {
    let mut d: VecDeque<u8> = VecDeque::with_capacity(8);
    let cap = d.capacity();
    d.extend(std::iter::repeat_n(b'-', cap - 2));
    for _ in 0..cap - 2 {
        d.pop_front();
    }
    d.extend("aé€b".as_bytes()); // wraps around the end of the allocation
    assert_eq!(d.capacity(), cap);
    assert!(!d.as_slices().1.is_empty(), "set-up: the buffer wraps");
    assert_eq!(take_text(&mut d, 3, false), "aé");
    assert_eq!(take_text(&mut d, 10, false), "€b");
    assert!(d.is_empty());
}

#[test]
fn tail_push_keeps_the_last_bytes_and_never_grows_past_the_bound() {
    let pipe = crate::pipe::Pipe {
        buf: std::sync::Mutex::default(),
        drained: std::sync::Condvar::new(),
        tail: Some(8),
        pause_at: usize::MAX,
        started: Instant::now(),
        events: None,
        is_err: false,
        wake: None,
    };
    let state = |p: &crate::pipe::Pipe| {
        let b = crate::pipe::lock(&p.buf);
        (b.data.iter().copied().collect::<Vec<u8>>(), b.total, b.dropped, b.data.capacity())
    };
    pipe.push(b"abcde");
    assert_eq!(state(&pipe).0, b"abcde");
    pipe.push(b"fghij");
    let (data, total, dropped, _) = state(&pipe);
    assert_eq!((data.as_slice(), total, dropped), (&b"cdefghij"[..], 10, 2));
    pipe.push(b"0123456789AB"); // one read longer than the bound: only its last 8 bytes stay
    let (data, total, dropped, cap) = state(&pipe);
    assert_eq!((data.as_slice(), total, dropped), (&b"456789AB"[..], 22, 14));
    assert!(cap < 32, "capacity stays near the bound: {cap}");
    let mut d = crate::pipe::lock(&pipe.buf);
    assert_eq!(take_text(&mut d.data, 3, false), "456");
    drop(d);
    pipe.push(b"xyz");
    assert_eq!(state(&pipe).0, b"789ABxyz");
}

#[test]
fn tiny_lossless_bound_still_delivers_multibyte_text() {
    // A 1-byte bound is raised to 4: a paused buffer never holds only an incomplete UTF-8 sequence (which a poll
    // could not take, so the reader would never be woken again).
    let root = tmp("tiny-bound");
    let lim = StdLimits { lossless_buffer_bytes: 1, ..StdLimits::native() };
    let mut io = StdHostIo::with_limits(&root.join("state"), lim).unwrap();
    let id = sh(&mut io, &root, "printf '\\342\\202\\254\\342\\202\\254'; printf x", Some(u32::MAX)).unwrap();
    let (o, _, x) = drain(&mut io, id);
    assert_eq!((o.as_str(), x), ("€€x", Exit::Code(0)));
    io.release(id);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn glob_subset() {
    assert!(glob_match("**/BUILD", "BUILD"));
    assert!(glob_match("**/BUILD", "a/b/BUILD"));
    assert!(!glob_match("**/BUILD", "a/BUILD.bazel"));
    assert!(glob_match("a/**/BUILD*", "a/x/BUILD.bazel"));
    assert!(!glob_match("a/**/BUILD", "b/BUILD"));
    assert!(glob_match("*.{java,kt}", "X.kt"));
    assert!(!glob_match("*.java", "a/X.java"), "`*` stays within a segment");
    assert!(glob_match("?.txt", "a.txt"));
}

#[test]
fn host_preset_is_the_pre_v3_shim() {
    let h = StdLimits::host();
    // The constants of the removed tools/gd-cli/src/hostio.rs.
    assert_eq!((h.poll_bytes, h.tail_bytes, h.max_handles), (1 << 20, 1 << 20, 8));
    assert_eq!((h.max_read_bytes, h.max_args, h.max_arg_bytes), (16 << 20, 256, 4096));
    assert_eq!((h.find_cap, h.max_walk), (10_000, 200_000));
    assert_eq!(h.find_cap, gd_engine::FIND_CAP);
    assert_eq!(h.lossless_buffer_bytes, usize::MAX, "the shim never paused a reader");
    assert_eq!((POLL_BYTES, TAIL_BYTES, MAX_HANDLES, MAX_READ_BYTES), (1 << 20, 1 << 20, 8, 16 << 20));
    assert_eq!(StdLimits::default(), h);
    // The engine's caps (64 MiB data, 128 MiB query, 1 MiB in tests) pass unchanged; the host clamps outside.
    assert_eq!(h.lossless_cap(64 << 20), 64 << 20);
    assert_eq!(h.lossless_cap(128 << 20), 128 << 20);
    assert_eq!(h.lossless_cap(1 << 20), 1 << 20);
    assert_eq!(h.lossless_cap(1000), 1 << 20);
    assert_eq!(h.lossless_cap(u32::MAX), 128 << 20);
    let root = tmp("preset");
    assert_eq!(*StdHostIo::new(&root.join("state")).unwrap().limits(), h);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn native_preset_lifts_the_caps() {
    let n = StdLimits::native();
    let h = StdLimits::host();
    assert!(n.poll_bytes > h.poll_bytes && n.max_handles > h.max_handles && n.max_read_bytes > h.max_read_bytes);
    assert!(n.max_args > h.max_args && n.max_arg_bytes > h.max_arg_bytes);
    assert!(n.find_cap > h.find_cap && n.max_walk > h.max_walk && n.tail_bytes > h.tail_bytes);
    assert_eq!(n.lossless_cap(u32::MAX), u64::from(u32::MAX), "the engine's cap is honoured as asked");
    assert_eq!(n.lossless_cap(1000), 1000);
    assert_eq!((n.tail_bytes, n.lossless_buffer_bytes), (16 << 20, 4 << 20), "memory bounds (§5.8)");
}

#[test]
fn process_output_exit_and_release() {
    let root = tmp("proc");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    let id = sh(&mut io, &root, "printf 'out\\n'; printf 'err\\n' >&2; exit 3", None).unwrap();
    let (o, e, x) = drain(&mut io, id);
    assert_eq!((o.as_str(), e.as_str(), x), ("out\n", "err\n", Exit::Code(3)));
    // The exit is delivered again to later polls; release frees the slot.
    assert_eq!(io.poll(id).unwrap().exit, Some(Exit::Code(3)));
    io.release(id);
    assert!(matches!(io.poll(id), Err(IoError::NotFound(_))));
    assert_eq!(io.live_handles(), 0);
    assert_eq!(io.buffered_bytes(id), None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn spawn_checks_capability_trust_and_handle_limit() {
    let root = tmp("caps");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    let s = Spawn { program: "bazelisk".into(), args: vec![], env: vec![], lossless: None };
    assert_eq!(io.spawn(&root.to_string_lossy(), &s), Err(IoError::Denied("process:bazelisk".into())));
    io.set_trusted(false);
    assert!(matches!(sh(&mut io, &root, "true", None), Err(IoError::Invalid(_))));
    io.set_trusted(true);
    let ids: Vec<ProcId> = (0..MAX_HANDLES).map(|_| sh(&mut io, &root, "sleep 5", None).unwrap()).collect();
    assert_eq!(sh(&mut io, &root, "true", None), Err(IoError::Failed("too many processes (limit 8)".into())));
    for id in ids {
        io.kill(id).unwrap();
        let (_, _, x) = drain(&mut io, id);
        assert_eq!(x, Exit::Killed);
        io.release(id);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn host_argv_limits() {
    let root = tmp("argv");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    io.grant("process:sh");
    io.set_program("sh", "/bin/sh");
    let wsr = root.to_string_lossy().into_owned();
    let mut many = sh_spawn("true", None);
    many.args.extend((0..300).map(|i| i.to_string()));
    assert_eq!(io.spawn(&wsr, &many), Err(IoError::Invalid("too many arguments (302 > 256)".into())));
    let mut long = sh_spawn("true", None);
    long.args.push("x".repeat(5000));
    assert_eq!(io.spawn(&wsr, &long), Err(IoError::Invalid("argument longer than 4096 bytes (5000)".into())));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn native_lifts_handles_argv_and_poll_size() {
    let root = tmp("native-proc");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    // 12 live handles (host: 8).
    let ids: Vec<ProcId> = (0..12).map(|_| sh(&mut io, &root, "sleep 5", None).unwrap()).collect();
    assert_eq!(io.live_handles(), 12);
    for id in ids {
        io.kill(id).unwrap();
        io.release(id);
    }
    // 300 arguments, one of 5 000 bytes (host: 256 × 4 096).
    let mut s = sh_spawn("printf '%s' \"$#\"", None);
    s.args.push("sh".into());
    s.args.extend((0..300).map(|i| i.to_string()));
    s.args.push("y".repeat(5000));
    let id = io.spawn(&root.to_string_lossy(), &s).unwrap();
    let (o, _, x) = drain(&mut io, id);
    assert_eq!((o.as_str(), x), ("301", Exit::Code(0)));
    io.release(id);
    // 3 MiB arrive in one poll once written (host: ≤ 1 MiB per poll).
    let marker = root.join("done");
    let script = format!("head -c 3145728 /dev/zero | tr '\\0' x; touch '{}'; sleep 1", marker.display());
    let id = sh(&mut io, &root, &script, Some(64 << 20)).unwrap();
    wait_until(|| marker.exists());
    wait_until(|| io.buffered_bytes(id).unwrap() == (3 << 20).min(NATIVE_LOSSLESS_BUFFER_BYTES));
    let c = io.poll(id).unwrap();
    assert_eq!(c.stdout.len(), 3 << 20);
    io.kill(id).unwrap();
    io.release(id);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn kill_reaches_the_process_group() {
    let root = tmp("pgkill");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    let marker = root.join("child-alive");
    let script = format!("(sleep 1; touch '{}') & sleep 5", marker.display());
    let id = sh(&mut io, &root, &script, None).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    io.kill(id).unwrap();
    let (_, _, x) = drain(&mut io, id);
    assert_eq!(x, Exit::Killed);
    io.release(id);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!marker.exists(), "the background child was in the group and got killed");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn interrupt_sends_sigint_to_the_group_and_the_exit_code_is_kept() {
    let root = tmp("sigint");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    let ready = root.join("ready");
    // Like Bazel's client: it traps SIGINT, cleans up and exits with its own code (8 = interrupted).
    let script =
        format!("trap 'echo cancelled; exit 8' INT; touch '{}'; while :; do sleep 0.05; done", ready.display());
    let id = sh(&mut io, &root, &script, None).unwrap();
    wait_until(|| ready.exists());
    io.interrupt_group(id).unwrap();
    let (o, _, x) = drain(&mut io, id);
    assert_eq!((o.as_str(), x), ("cancelled\n", Exit::Code(8)), "not Killed: the child ended on its own");
    io.interrupt_group(id).unwrap(); // already exited: no-op
    io.release(id);
    assert!(matches!(io.interrupt_group(id), Err(IoError::NotFound(_))));
    let _ = std::fs::remove_dir_all(&root);
}

/// Whether a pid still exists (`kill -0`).
fn alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[test]
fn released_interrupted_child_finishes_on_its_own_within_the_grace() {
    let root = tmp("sigint-release");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    io.set_interrupt_grace(Duration::from_secs(10));
    let (ready, done) = (root.join("ready"), root.join("done"));
    // Cleans up for 300 ms after SIGINT while writing 1 MiB (more than a pipe holds: the drained pipe must not block
    // it), then exits by itself.
    let script = format!(
        "trap 'head -c 1048576 /dev/zero; sleep 0.3; touch \"{}\"; exit 8' INT; touch '{}'; while :; do sleep 0.05; done",
        done.display(),
        ready.display()
    );
    let id = sh(&mut io, &root, &script, None).unwrap();
    wait_until(|| ready.exists());
    let pid = io.pid(id).unwrap();
    io.interrupt_group(id).unwrap();
    let t = Instant::now();
    io.release(id); // what the engine does right after `interrupt`
    assert!(t.elapsed() < Duration::from_millis(200), "release does not wait for the child");
    assert_eq!(io.live_handles(), 0);
    assert_eq!(io.reaping(), 1);
    wait_until(|| io.reaping() == 0);
    assert!(done.exists(), "the child finished its cleanup instead of being killed");
    assert!(t.elapsed() < Duration::from_secs(5));
    assert!(!alive(pid), "reaped");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn released_interrupted_child_that_ignores_sigint_is_killed_after_the_grace() {
    let root = tmp("sigint-grace");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    io.set_interrupt_grace(Duration::from_millis(400));
    let ready = root.join("ready");
    let script = format!("trap '' INT; touch '{}'; while :; do sleep 0.05; done", ready.display());
    let id = sh(&mut io, &root, &script, None).unwrap();
    wait_until(|| ready.exists());
    let pid = io.pid(id).unwrap();
    let t = Instant::now();
    io.interrupt_group(id).unwrap();
    io.release(id);
    std::thread::sleep(Duration::from_millis(200));
    assert!(alive(pid), "still within the grace period");
    wait_until(|| io.reaping() == 0);
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(400) && took < Duration::from_secs(3), "{took:?}");
    assert!(!alive(pid), "SIGKILL after the grace, reaped");
    // Shutdown ends the grace at once.
    io.set_interrupt_grace(Duration::from_secs(60));
    let ready2 = root.join("ready2");
    let script = format!("trap '' INT; touch '{}'; while :; do sleep 0.05; done", ready2.display());
    let id = sh(&mut io, &root, &script, None).unwrap();
    wait_until(|| ready2.exists());
    let pid = io.pid(id).unwrap();
    io.interrupt_group(id).unwrap();
    io.release(id);
    assert_eq!(io.reaping(), 1);
    let t = Instant::now();
    io.shutdown();
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(io.reaping(), 0);
    assert!(!alive(pid));
    // A killed child is not given a grace period even if it was interrupted before.
    let id = sh(&mut io, &root, "trap '' INT; sleep 30", None).unwrap();
    let pid = io.pid(id).unwrap();
    io.interrupt_group(id).unwrap();
    io.kill(id).unwrap();
    io.release(id);
    assert_eq!(io.reaping(), 0);
    assert!(!alive(pid));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn polls_return_at_most_one_mib_per_stream_and_tail_mode_drops() {
    let root = tmp("big");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    // 3 MiB on stdout, lossless: every byte arrives, in ≤ 1 MiB pieces.
    let id = sh(&mut io, &root, "head -c 3145728 /dev/zero | tr '\\0' x", Some(128 << 20)).unwrap();
    let mut total = 0usize;
    loop {
        let c = io.poll(id).unwrap();
        assert!(c.stdout.len() <= POLL_BYTES);
        total += c.stdout.len();
        if c.exit.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(total, 3 << 20);
    io.release(id);
    // Tail mode: the writer finishes before the first poll (marker file) → only the last 1 MiB is kept (plus what
    // the reader thread had not consumed from the pipe yet).
    let marker = root.join("written");
    let script = format!("head -c 3145728 /dev/zero | tr '\\0' y; touch '{}'; sleep 1", marker.display());
    let id = sh(&mut io, &root, &script, None).unwrap();
    wait_until(|| marker.exists());
    std::thread::sleep(Duration::from_millis(200));
    let (o, _, x) = drain(&mut io, id);
    assert_eq!(x, Exit::Code(0));
    assert!(o.len() >= TAIL_BYTES && o.len() <= TAIL_BYTES + (64 << 10), "{}", o.len());
    io.release(id);
    assert_eq!(io.dropped_bytes() + o.len() as u64, 3 << 20);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn configured_tail_bound_drops_older_bytes() {
    let root = tmp("tail");
    let lim = StdLimits { tail_bytes: 100 << 10, ..StdLimits::native() };
    let mut io = StdHostIo::with_limits(&root.join("state"), lim).unwrap();
    let marker = root.join("written");
    let script = format!("head -c 1048576 /dev/zero | tr '\\0' t; touch '{}'; sleep 1", marker.display());
    let id = sh(&mut io, &root, &script, None).unwrap();
    wait_until(|| marker.exists());
    std::thread::sleep(Duration::from_millis(200));
    assert!(io.buffered_bytes(id).unwrap() <= 100 << 10);
    let (o, _, _) = drain(&mut io, id);
    io.release(id);
    assert_eq!(o.len(), 100 << 10, "the writer finished before the first poll");
    assert_eq!(io.dropped_bytes(), (1 << 20) - (100 << 10));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn lossless_cap_kills_and_fails() {
    let root = tmp("cap");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    let id = sh(&mut io, &root, "head -c 2000000 /dev/zero | tr '\\0' z; sleep 5", Some(1 << 20)).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let mut failed = false;
    for _ in 0..200 {
        match io.poll(id) {
            Err(IoError::Failed(m)) => {
                assert_eq!(m, "process stdout exceeded 1 MiB limit");
                failed = true;
                break;
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("{e}"),
        }
    }
    assert!(failed);
    assert!(matches!(io.poll(id), Err(IoError::Failed(_))), "later polls fail too");
    io.release(id);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn lossless_backpressure_bounds_memory_and_loses_nothing() {
    let root = tmp("backpressure");
    let lim = StdLimits { lossless_buffer_bytes: 64 << 10, ..StdLimits::native() };
    let mut io = StdHostIo::with_limits(&root.join("state"), lim).unwrap();
    let marker = root.join("finished");
    // 4 MiB of output, then a marker: the marker only appears once every byte left the child's pipe.
    let script = format!("head -c 4194304 /dev/zero | tr '\\0' b; touch '{}'", marker.display());
    let id = sh(&mut io, &root, &script, Some(u32::MAX)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let held = io.buffered_bytes(id).unwrap();
    assert!(((64 << 10)..(64 << 10) + crate::pipe::READ_CHUNK).contains(&held), "reader paused at the bound: {held}");
    assert!(!marker.exists(), "the child is blocked on its pipe");
    let mut total = 0usize;
    let mut peak = 0usize;
    loop {
        peak = peak.max(io.buffered_bytes(id).unwrap());
        let c = io.poll(id).unwrap();
        total += c.stdout.len();
        assert!(c.stdout.bytes().all(|b| b == b'b'));
        if c.exit.is_some() {
            assert_eq!(c.exit, Some(Exit::Code(0)));
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(total, 4 << 20, "nothing dropped");
    assert!(peak < (64 << 10) + crate::pipe::READ_CHUNK, "peak {peak}");
    assert_eq!(io.dropped_bytes(), 0);
    io.release(id);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn release_of_a_paused_stream_kills_and_does_not_hang() {
    let root = tmp("paused-release");
    let lim = StdLimits { lossless_buffer_bytes: 4 << 10, ..StdLimits::native() };
    let mut io = StdHostIo::with_limits(&root.join("state"), lim).unwrap();
    let id = sh(&mut io, &root, "while :; do head -c 65536 /dev/zero; done", Some(u32::MAX)).unwrap();
    wait_until(|| io.buffered_bytes(id).unwrap() >= 4 << 10);
    let pid = io.pid(id).unwrap();
    let t = Instant::now();
    io.release(id);
    assert!(t.elapsed() < Duration::from_secs(5));
    assert_eq!(io.live_handles(), 0);
    // The group leader is gone (reaped by release).
    assert!(!alive(pid));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wake_is_called_for_output_and_eof() {
    let root = tmp("wake");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    let (tx, rx) = mpsc::channel::<ProcId>();
    let tx = std::sync::Mutex::new(tx);
    io.set_wake(Some(Arc::new(move |id| {
        let _ = tx.lock().unwrap().send(id);
    })));
    let go = root.join("go");
    let script = format!("while [ ! -e '{}' ]; do sleep 0.02; done; echo hello", go.display());
    let id = sh(&mut io, &root, &script, None).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "no output, no wake-up");
    std::fs::write(&go, "").unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(id), "woken by the output");
    let (o, _, x) = drain(&mut io, id);
    assert_eq!((o.as_str(), x), ("hello\n", Exit::Code(0)));
    let n = rx.try_iter().filter(|w| *w == id).count();
    assert!(n >= 1, "EOF of both pipes wakes too");
    io.release(id);
    // Cleared: later spawns do not call it.
    io.set_wake(None);
    let id = sh(&mut io, &root, "echo again", None).unwrap();
    drain(&mut io, id);
    io.release(id);
    assert!(rx.try_recv().is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn std_host_io_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<StdHostIo>();
    // And usable from another thread (the daemon's engine thread).
    let root = tmp("send");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    let r = root.clone();
    let out = std::thread::spawn(move || {
        let id = sh(&mut io, &r, "echo thread", None).unwrap();
        drain(&mut io, id).0
    })
    .join()
    .unwrap();
    assert_eq!(out, "thread\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn walk_bound_still_respects_the_limit() {
    let root = tmp("walk");
    for i in 0..6 {
        std::fs::write(root.join(format!("f{i}.txt")), "x").unwrap();
    }
    // The walk stops early (5 entries visited) and must still cap the result at `limit`.
    assert_eq!(walk_matches(&root, "*.txt", 2, 5), vec!["f1.txt", "f2.txt"]);
    assert_eq!(walk_matches(&root, "*.txt", 10, 100).len(), 6);
    // Through the host with a configured walk bound.
    let lim = StdLimits { max_walk: 3, ..StdLimits::native() };
    let state = tmp("walk-state");
    let mut io = StdHostIo::with_limits(&state, lim).unwrap();
    assert_eq!(
        io.find_project_files(&root.to_string_lossy(), "*.txt", 100).unwrap(),
        vec!["f3.txt", "f4.txt", "f5.txt"]
    );
    let _ = std::fs::remove_dir_all(&state);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn walk_keeps_only_the_smallest_matches_in_order() {
    let root = tmp("walk-heap");
    for d in ["b", "a/x", "c"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    for f in ["z.txt", "b/2.txt", "b/1.txt", "a/x/9.txt", "a/0.txt", "c/5.txt", "c/skip.md", "m.txt"] {
        std::fs::write(root.join(f), "").unwrap();
    }
    let all = walk_matches(&root, "**/*.txt", 100, usize::MAX);
    assert_eq!(all, vec!["a/0.txt", "a/x/9.txt", "b/1.txt", "b/2.txt", "c/5.txt", "m.txt", "z.txt"]);
    for k in 0..=all.len() {
        assert_eq!(walk_matches(&root, "**/*.txt", k, usize::MAX), all.get(..k).unwrap(), "limit {k}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn find_cap_host_versus_native() {
    let root = tmp("findcap");
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    for i in 0..10_050 {
        std::fs::write(ws.join(format!("{i:05}.txt")), "").unwrap();
    }
    let wss = ws.to_string_lossy().into_owned();
    let mut host = StdHostIo::new(&root.join("s1")).unwrap();
    assert_eq!(host.find_project_files(&wss, "*.txt", u32::MAX).unwrap().len(), 10_000, "host FIND_CAP");
    let mut native = StdHostIo::with_limits(&root.join("s2"), StdLimits::native()).unwrap();
    assert_eq!(native.find_project_files(&wss, "*.txt", u32::MAX).unwrap().len(), 10_050);
    assert_eq!(native.find_project_files(&wss, "*.txt", 7).unwrap().len(), 7, "the caller's limit still applies");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn read_limit_host_versus_native() {
    let root = tmp("readcap");
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let big = "a".repeat((16 << 20) + 1);
    std::fs::write(ws.join("big.txt"), &big).unwrap();
    let wss = ws.to_string_lossy().into_owned();
    let abs = ws.join("big.txt").to_string_lossy().into_owned();
    let mut host = StdHostIo::new(&root.join("s1")).unwrap();
    let too_large = Err(IoError::Invalid(format!("{wss}/big.txt: larger than 16 MiB")));
    assert_eq!(host.read_project_file(&wss, "big.txt"), too_large);
    assert!(matches!(host.read_external(&abs), Err(IoError::Invalid(_))));
    host.write_data("big", &big).unwrap();
    assert!(matches!(host.read_data("big"), Err(IoError::Invalid(_))));
    let mut native = StdHostIo::with_limits(&root.join("s2"), StdLimits::native()).unwrap();
    assert_eq!(native.read_project_file(&wss, "big.txt").unwrap().len(), big.len());
    assert_eq!(native.read_external(&abs).unwrap().len(), big.len());
    native.write_data("big", &big).unwrap();
    assert_eq!(native.read_data("big").unwrap().map(|t| t.len()), Some(big.len()));
    // A configured byte bound that is not a whole MiB.
    let lim = StdLimits { max_read_bytes: 10, ..StdLimits::native() };
    let mut small = StdHostIo::with_limits(&root.join("s3"), lim).unwrap();
    std::fs::write(ws.join("eleven"), "01234567890").unwrap();
    assert_eq!(
        small.read_project_file(&wss, "eleven"),
        Err(IoError::Invalid(format!("{wss}/eleven: larger than 10 bytes")))
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn files_storage_and_grants() {
    let root = tmp("files");
    let state = root.join("state");
    let ws = root.join("ws");
    std::fs::create_dir_all(ws.join("a/b")).unwrap();
    std::fs::write(ws.join("a/b/BUILD"), "x").unwrap();
    std::fs::write(ws.join("BUILD.bazel"), "y").unwrap();
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::write(ws.join(".git/BUILD"), "no").unwrap();
    let wss = ws.to_string_lossy().into_owned();
    let mut io = StdHostIo::new(&state).unwrap();
    assert_eq!(io.read_project_file(&wss, "BUILD.bazel").unwrap(), "y");
    assert!(matches!(io.read_project_file(&wss, "nope"), Err(IoError::NotFound(_))));
    assert!(matches!(io.read_project_file(&wss, "../x"), Err(IoError::Invalid(_))));
    assert!(matches!(io.read_project_file(&wss, "a"), Err(IoError::Invalid(_))), "directory");
    assert!(io.project_exists(&wss, "a/b").unwrap());
    assert!(io.project_exists(&wss, "").unwrap());
    assert!(!io.project_exists(&wss, "a/c").unwrap());
    assert_eq!(io.find_project_files(&wss, "**/BUILD", 10).unwrap(), vec!["a/b/BUILD"]);
    assert_eq!(io.find_project_files(&wss, "**/BUILD*", 1).unwrap().len(), 1);
    assert!(matches!(io.find_project_files(&wss, "", 1), Err(IoError::Invalid(_))));
    io.write_project_file(&wss, ".bazelbsp/config/x.bzl", "z").unwrap();
    assert_eq!(std::fs::read_to_string(ws.join(".bazelbsp/config/x.bzl")).unwrap(), "z");
    assert_eq!(io.project_writes(), [".bazelbsp/config/x.bzl"]);
    io.revoke("project.write");
    assert_eq!(io.write_project_file(&wss, "y", ""), Err(IoError::Denied("project.write".into())));
    // Data dir: flat names, always readable externally.
    io.write_data("bep-1.json", "{}").unwrap();
    assert_eq!(io.read_data("bep-1.json").unwrap().as_deref(), Some("{}"));
    assert_eq!(io.read_data("missing").unwrap(), None);
    assert!(matches!(io.write_data("a/b", ""), Err(IoError::Invalid(_))));
    assert!(matches!(io.read_data(".."), Err(IoError::Invalid(_))));
    let data = io.data_dir().unwrap();
    assert_eq!(Path::new(&data), io.data_path());
    io.revoke("fs.read");
    assert!(!io.capabilities().iter().any(|c| c.starts_with("fs.read:")));
    assert_eq!(io.read_external(&format!("{data}/bep-1.json")).unwrap(), "{}");
    let ext = ws.join("BUILD.bazel").to_string_lossy().into_owned();
    assert!(matches!(io.read_external(&ext), Err(IoError::Denied(_))));
    assert!(matches!(io.stat_external(&ext), Err(IoError::Denied(_))));
    io.grant(&format!("fs.read:{wss}"));
    assert_eq!(io.read_external(&ext).unwrap(), "y");
    assert_eq!(io.stat_external(&ext).unwrap(), Some(1));
    assert_eq!(io.stat_external(&format!("{wss}/none")).unwrap(), None);
    // Storage persists in the state dir.
    io.storage_set("k", "v").unwrap();
    drop(io);
    let mut io = StdHostIo::new(&state).unwrap();
    assert_eq!(io.storage_get("k").as_deref(), Some("v"));
    assert_eq!(io.storage_get("absent"), None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn env_modes_and_startup_options() {
    let root = tmp("env");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    io.grant("process:sh");
    io.set_program("sh", "/bin/sh");
    io.set_env(EnvMode::Clean(vec![("ONLY".into(), "1".into())]));
    let mut s = sh_spawn("printf '%s|%s|%s' \"$ONLY\" \"$EXTRA\" \"${HOME:-unset}\"", None);
    s.env.push(("EXTRA".into(), "2".into()));
    let id = io.spawn(&root.to_string_lossy(), &s).unwrap();
    assert_eq!(drain(&mut io, id).0, "1|2|unset");
    io.release(id);
    // Startup options come before the engine's argv and are not recorded in `spawned`.
    io.set_env(EnvMode::Inherit);
    io.set_startup(vec!["-c".into(), "printf startup".into()]);
    let s = Spawn { program: "sh".into(), args: vec!["ignored".into()], env: vec![], lossless: None };
    let id = io.spawn(&root.to_string_lossy(), &s).unwrap();
    assert_eq!(drain(&mut io, id).0, "startup");
    io.release(id);
    assert_eq!(io.spawned().last().unwrap(), &vec!["ignored".to_string()]);
    // A missing program.
    io.grant("process:nope");
    io.set_program("nope", "/nonexistent/program");
    let s = Spawn { program: "nope".into(), ..Spawn::default() };
    assert!(matches!(io.spawn(&root.to_string_lossy(), &s), Err(IoError::NotFound(_))));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn flag_values() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(flag_value(&a(&["build", "--script_path=/x"]), "--script_path").as_deref(), Some("/x"));
    assert_eq!(flag_value(&a(&["--script_path", "/y"]), "--script_path").as_deref(), Some("/y"));
    assert_eq!(flag_value(&a(&["--script_path"]), "--script_path"), None);
    assert_eq!(flag_value(&a(&["--script_pathx=/z"]), "--script_path"), None);
}

#[test]
fn recording_keeps_runs_outputs_and_reads() {
    let root = tmp("rec");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    io.set_recording(true);
    let bep = root.join("bep.json");
    let script = format!("echo hi; echo '{{}}' > '{}' # --build_event_json_file={}", bep.display(), bep.display());
    // The flag must be a real argument: pass it through `sh -c script argv0 flag`.
    io.grant("process:sh");
    io.set_program("sh", "/bin/sh");
    let s = Spawn {
        program: "sh".into(),
        args: vec!["-c".into(), script, "sh".into(), format!("--build_event_json_file={}", bep.display())],
        env: vec![],
        lossless: None,
    };
    let id = io.spawn(&root.to_string_lossy(), &s).unwrap();
    let (o, _, x) = drain(&mut io, id);
    assert_eq!((o.as_str(), x), ("hi\n", Exit::Code(0)));
    io.release(id);
    let run = &io.runs()[0];
    assert_eq!(run.exit, Exit::Code(0));
    assert_eq!(run.events.iter().map(|e| e.2.clone()).collect::<Vec<_>>().concat(), b"hi\n");
    assert_eq!(run.outputs.len(), 1);
    assert_eq!(run.outputs[0].0, "--build_event_json_file");
    assert_eq!(run.outputs[0].2, "{}\n");
    assert!(run.ended_ms >= run.started_ms);
    let ext = bep.to_string_lossy().into_owned();
    io.read_external(&ext).unwrap();
    assert_eq!(io.reads().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn recording_keeps_stat_only_files_and_fills_them_when_read() {
    let root = tmp("rec-stat");
    let mut io = StdHostIo::new(&root.join("state")).unwrap();
    io.set_recording(true);
    let jar = root.join("lib.jar");
    let xml = root.join("test.xml");
    std::fs::write(&jar, "PK").unwrap();
    std::fs::write(&xml, "<testsuites/>").unwrap();
    let (jar, xml) = (jar.to_string_lossy().into_owned(), xml.to_string_lossy().into_owned());
    let missing = root.join("missing.jar").to_string_lossy().into_owned();
    assert_eq!(io.stat_external(&jar).unwrap(), Some(2));
    assert_eq!(io.stat_external(&missing).unwrap(), None);
    assert!(io.stat_external(&root.to_string_lossy()).unwrap().is_some());
    assert_eq!(io.stat_external(&xml).unwrap(), Some(13));
    assert_eq!(io.read_external(&xml).unwrap(), "<testsuites/>");
    // The stat'ed jar is kept (empty: replay only needs it to exist); the stat'ed and read xml once, with content.
    let reads: Vec<(&str, &str)> = io.reads().iter().map(|r| (r.abs.as_str(), r.text.as_str())).collect();
    assert_eq!(reads, vec![(jar.as_str(), ""), (xml.as_str(), "<testsuites/>")]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn incomplete_tail_lengths() {
    assert_eq!(incomplete_tail(b""), 0);
    assert_eq!(incomplete_tail(b"abc"), 0);
    assert_eq!(incomplete_tail("é".as_bytes()), 0);
    assert_eq!(incomplete_tail(&"€".as_bytes()[..2]), 2);
    assert_eq!(incomplete_tail(&"😀".as_bytes()[..3]), 3);
    assert_eq!(incomplete_tail(&[0xc3]), 1);
}

/// Native lossless streaming throughput and memory (release; `scripts/perf.sh gd-hostio-std`). Budget: ≥ 300 MiB/s
/// through one lossless stream with backpressure (Bazel's streamed query output is far below that), asserted at 3×
/// (≥ 100 MiB/s); held memory never above the backpressure bound + one pipe read.
#[test]
#[ignore]
fn perf_native_lossless_throughput() {
    let root = tmp("perf-throughput");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    let bytes: usize = 512 << 20;
    let t = Instant::now();
    let id = sh(&mut io, &root, &format!("head -c {bytes} /dev/zero"), Some(u32::MAX)).unwrap();
    let (mut total, mut peak, mut polls) = (0usize, 0usize, 0u64);
    loop {
        peak = peak.max(io.buffered_bytes(id).unwrap());
        let c = io.poll(id).unwrap();
        polls += 1;
        total += c.stdout.len();
        if c.exit.is_some() {
            break;
        }
        if c.stdout.is_empty() {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    let secs = t.elapsed().as_secs_f64();
    io.release(id);
    let mib_s = (bytes >> 20) as f64 / secs;
    println!("perf_native_lossless_throughput: {mib_s:.0} MiB/s ({secs:.2} s, {polls} polls, peak held {peak} B)");
    assert_eq!(total, bytes);
    assert!(peak < NATIVE_LOSSLESS_BUFFER_BYTES + crate::pipe::READ_CHUNK, "peak {peak}");
    assert!(mib_s >= 100.0, "{mib_s:.0} MiB/s < 100 (3× the 300 MiB/s budget)");
    let _ = std::fs::remove_dir_all(&root);
}

/// Native tail mode while the engine does not poll (it is busy): the reader thread keeps draining the child's pipe
/// at pipe speed (the ring buffer drops old bytes without moving the kept 16 MiB; a `Vec` moved them on every read,
/// measured 177 MiB/s vs 2 213 MiB/s for the host's 1 MiB tail). Budget ≥ 600 MiB/s, asserted at ≥ 200 MiB/s.
#[test]
#[ignore]
fn perf_native_tail_unpolled() {
    let root = tmp("perf-tail");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    let marker = root.join("written");
    let bytes: usize = 1 << 30;
    let t = Instant::now();
    let id = sh(&mut io, &root, &format!("head -c {bytes} /dev/zero; touch '{}'", marker.display()), None).unwrap();
    while !marker.exists() {
        assert!(t.elapsed() < Duration::from_secs(60), "the child did not finish writing");
        std::thread::sleep(Duration::from_millis(2));
    }
    let secs = t.elapsed().as_secs_f64();
    let mib_s = (bytes >> 20) as f64 / secs;
    let held = io.buffered_bytes(id).unwrap();
    io.kill(id).unwrap();
    io.release(id);
    println!("perf_native_tail_unpolled: {mib_s:.0} MiB/s ({secs:.2} s, held {held} B)");
    assert!(held <= NATIVE_TAIL_BYTES, "held {held}");
    assert!(mib_s >= 200.0, "{mib_s:.0} MiB/s < 200 (3× under the 600 MiB/s budget)");
    let _ = std::fs::remove_dir_all(&root);
}

/// Cost of a `poll` with nothing new (the engine thread polls every live handle per tick). Budget 5 µs, asserted at 3×.
#[test]
#[ignore]
fn perf_idle_poll() {
    let root = tmp("perf-poll");
    let mut io = StdHostIo::with_limits(&root.join("state"), StdLimits::native()).unwrap();
    let id = sh(&mut io, &root, "sleep 5", None).unwrap();
    let n = 100_000u32;
    let t = Instant::now();
    for _ in 0..n {
        let c = io.poll(id).unwrap();
        assert!(c.exit.is_none());
    }
    let us = t.elapsed().as_secs_f64() * 1e6 / f64::from(n);
    io.kill(id).unwrap();
    io.release(id);
    println!("perf_idle_poll: {us:.2} µs per poll");
    assert!(us <= 15.0, "{us:.2} µs > 15 (3× the 5 µs budget)");
    let _ = std::fs::remove_dir_all(&root);
}
