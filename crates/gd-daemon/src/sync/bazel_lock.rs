//! `bazel.lock` / `bazel.interrupt` (0.2.1): who holds the Bazel server lock of a root's output base, and interrupting
//! that command from the IDE. The user saw "queued behind another Bazel command (pid 3561)" with no way to stop it.
//!
//! Bazel's client writes `<output_base>/lock` while it holds the server lock (`pid=<client pid>`, `owner=client`, …).
//! A holder counts only while that pid is alive, belongs to this user and runs a Bazel client (`ps`); a stale file is
//! nobody. Interrupting sends SIGINT to the client, which is what Ctrl-C in a terminal does: Bazel stops the command
//! and keeps its server. The server is never killed.

use super::Ctx;
use gd_proto::methods::BazelLockHolder;
use gd_proto::{ErrorCode, RpcError};
use std::path::Path;

/// The output base of `root` as the last sync's preparation found it.
fn output_base(ctx: &Ctx, root: &str) -> Option<String> {
    ctx.with_root(root, |e| e.prepared.as_ref().map(|p| p.info.output_base.clone())).filter(|o| !o.is_empty())
}

/// `pid=` of a lock file's text.
pub fn lock_pid(text: &str) -> Option<u32> {
    text.lines().find_map(|l| l.trim().strip_prefix("pid=")).and_then(|v| v.trim().parse().ok()).filter(|p| *p > 1)
}

fn ps(pid: u32, field: &str) -> Option<String> {
    let out =
        std::process::Command::new("ps").args(["-o", &format!("{field}="), "-p", &pid.to_string()]).output().ok()?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !t.is_empty()).then_some(t)
}

/// Whether `command` (a `ps` command line) is a Bazel client.
pub fn is_bazel_client(command: &str) -> bool {
    let exe = command.split_whitespace().next().unwrap_or("");
    let name = exe.rsplit('/').next().unwrap_or(exe);
    name == "bazel" || name == "bazelisk" || name.starts_with("bazel-") || name.starts_with("bazel_")
}

/// Parent levels [`descends_from`] climbs: the daemon → `bazelisk` → the real Bazel client (bazelisk runs Bazel as
/// a child and forwards signals), plus room for a wrapper script.
const MAX_ANCESTRY: usize = 4;

/// Whether `pid` is `ancestor` or one of its descendants within [`MAX_ANCESTRY`] levels (`ppid_of` = `ps -o ppid=`).
/// Review of 0.2.1: with `bazelisk` the client holding the lock is bazelisk's child, so a parent check alone took the
/// daemon's own command for "a Bazel command the IDE did not start".
pub fn descends_from(pid: u32, ancestor: i32, ppid_of: &dyn Fn(u32) -> Option<i32>) -> bool {
    let mut cur = pid as i32;
    for _ in 0..=MAX_ANCESTRY {
        if cur == ancestor {
            return true;
        }
        match ppid_of(cur as u32) {
            Some(p) if p > 1 && p != cur => cur = p,
            _ => return false,
        }
    }
    false
}

/// The current holder of `<output_base>/lock`, if any.
pub fn holder_in(output_base: &str) -> Option<BazelLockHolder> {
    let lock = Path::new(output_base).join("lock");
    let text = std::fs::read_to_string(&lock).ok()?;
    let pid = lock_pid(&text)?;
    if !crate::sys::pid_alive(pid as i32) {
        return None;
    }
    let uid: u32 = ps(pid, "uid")?.parse().ok()?;
    if uid != crate::sys::getuid() {
        return None;
    }
    let command = ps(pid, "command")?;
    if !is_bazel_client(&command) {
        return None;
    }
    let ours = descends_from(pid, crate::sys::getpid(), &|p| ps(p, "ppid").and_then(|v| v.trim().parse().ok()));
    let held_ms = std::fs::metadata(&lock)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .map(|d| d.as_millis() as u64);
    let mut c = command.clone();
    if c.len() > 300 {
        let mut cut = 300;
        while !c.is_char_boundary(cut) {
            cut -= 1;
        }
        c.truncate(cut);
        c.push('…');
    }
    Some(BazelLockHolder {
        pid,
        ours,
        job_title: String::new(),
        helper: command.contains("--tool_tag=gleisdreieck"),
        command: c,
        held_ms,
    })
}

/// `bazel.lock` of `root`.
pub fn holder(ctx: &Ctx, root: &str) -> Result<Option<BazelLockHolder>, RpcError> {
    let Some(ob) = output_base(ctx, root) else {
        return Err(RpcError::new(ErrorCode::NotReady, "the output base is not known yet (sync once)"));
    };
    let mut h = holder_in(&ob);
    if let Some(h) = h.as_mut().filter(|h| h.ours) {
        h.job_title = ctx
            .jobs
            .of_root(root)
            .into_iter()
            .find_map(|(job, ..)| {
                ctx.jobs.get(job).filter(|(_, _, i, _)| i.started_ms.is_some()).map(|(_, _, i, _)| i.title)
            })
            .unwrap_or_default();
    }
    Ok(h)
}

/// `bazel.interrupt`: SIGINT to `pid` when it still holds the lock of `root`'s output base.
pub fn interrupt(ctx: &Ctx, root: &str, pid: u32) -> Result<(), RpcError> {
    let current = holder(ctx, root)?;
    match current {
        Some(h) if h.pid == pid => {
            crate::sys::kill(pid as i32, libc_sigint())
                .map_err(|e| RpcError::new(ErrorCode::Internal, format!("cannot interrupt pid {pid}: {e}")))?;
            crate::lifecycle::log::line(&format!("bazel.interrupt: SIGINT to the Bazel client pid {pid} of {root}"));
            Ok(())
        }
        Some(h) => Err(RpcError::new(
            ErrorCode::NotFound,
            format!("pid {pid} no longer holds the Bazel lock (now pid {})", h.pid),
        )),
        None => Err(RpcError::new(ErrorCode::NotFound, format!("pid {pid} no longer holds the Bazel lock"))),
    }
}

const fn libc_sigint() -> i32 {
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_files_and_bazel_clients() {
        assert_eq!(lock_pid("pid=3561\nowner=client\ncwd=/src\n"), Some(3561));
        assert_eq!(lock_pid("owner=server\n"), None);
        assert_eq!(lock_pid("pid=1\n"), None);
        assert!(is_bazel_client("/opt/homebrew/bin/bazel build //svc/..."));
        assert!(is_bazel_client(
            "/Users/u/Library/Caches/bazelisk/downloads/x/bin/bazel-8.6.0-darwin-arm64 build //..."
        ));
        assert!(!is_bazel_client("/usr/bin/vim BUILD.bazel"));
        assert!(!is_bazel_client("java -jar A-server.jar"), "the server is never a holder");
        // A stale lock file of a dead client is nobody.
        let d = std::env::temp_dir().join(format!("gd-lock-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("lock"), "pid=999999\nowner=client\n").unwrap();
        assert_eq!(holder_in(d.to_str().unwrap()), None);
        // This test process is alive but no Bazel client.
        std::fs::write(d.join("lock"), format!("pid={}\nowner=client\n", std::process::id())).unwrap();
        assert_eq!(holder_in(d.to_str().unwrap()), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// daemon 100 → bazelisk 200 → bazel client 300 holds the lock: ours. A terminal's bazel (parent: a shell whose
    /// parent is launchd) is not, and the walk stops at pid 1 and at the depth limit.
    #[test]
    fn a_bazel_client_below_bazelisk_is_the_daemons_own() {
        let tree = |p: u32| match p {
            300 => Some(200),
            200 => Some(100),
            100 => Some(1),
            500 => Some(400),
            400 => Some(1),
            n if n >= 1000 => Some(n as i32 - 1),
            _ => None,
        };
        assert!(descends_from(300, 100, &tree), "bazelisk's child");
        assert!(descends_from(200, 100, &tree), "a direct child");
        assert!(!descends_from(500, 100, &tree), "a terminal's bazel");
        assert!(!descends_from(1010, 1000, &tree), "deeper than the limit");
        assert!(descends_from(1004, 1000, &tree));
    }
}
