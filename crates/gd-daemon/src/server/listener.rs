//! The accept loop (docs/DESIGN-v3-daemon.md §5.2, §8.2): every accepted connection is checked with the peer-uid
//! provider (must equal the daemon's uid; otherwise closed and logged), bounded in number, given `SO_SNDBUF` ≥ 1 MiB
//! (F-m10) and handed to [`super::conn::Conn::spawn`].

use super::Shared;
use super::conn::Conn;
use super::dispatch::Msg;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

/// The running accept loop.
pub(crate) struct ListenerHandle {
    stop: Arc<AtomicBool>,
    path: Option<PathBuf>,
    thread: Option<JoinHandle<()>>,
}

impl ListenerHandle {
    pub(crate) fn start(listener: UnixListener, shared: Arc<Shared>, dispatch: Sender<Msg>) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let path = listener.local_addr().ok().and_then(|a| a.as_pathname().map(|p| p.to_path_buf()));
        let s = stop.clone();
        let thread = std::thread::Builder::new()
            .name("gd-listener".into())
            .spawn(move || accept_loop(&listener, &shared, &dispatch, &s))?;
        Ok(ListenerHandle { stop, path, thread: Some(thread) })
    }

    /// Stops accepting (wakes the blocking `accept` with a connection to the socket's inode, which is gone once the
    /// path was removed, so the wake-up connects to the listener fd directly when possible).
    pub(crate) fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(p) = &self.path {
            let _ = UnixStream::connect(p);
        }
        if let Some(t) = self.thread.take() {
            // Do not hang forever if the socket path was replaced (the thread then ends with the process).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !t.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

fn accept_loop(listener: &UnixListener, shared: &Arc<Shared>, dispatch: &Sender<Msg>, stop: &AtomicBool) {
    for stream in listener.incoming() {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                crate::lifecycle::log::line(&format!("accept: {e}"));
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
        };
        match shared.peer.peer_uid(&stream) {
            Ok(uid) if uid == shared.uid => {}
            Ok(uid) => {
                crate::lifecycle::log::line(&format!(
                    "refused a connection from uid {uid} (daemon uid {})",
                    shared.uid
                ));
                continue;
            }
            Err(e) => {
                crate::lifecycle::log::line(&format!("refused a connection: peer credentials: {e}"));
                continue;
            }
        }
        if shared.budgets.connections() >= shared.limits.max_conns {
            crate::lifecycle::log::line("refused a connection: too many connections");
            continue;
        }
        let _ = crate::sys::set_sndbuf(&stream, shared.limits.sndbuf);
        let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
        // `spawn` announces the connection to the dispatcher before its reader runs.
        if let Err(e) = Conn::spawn(id, stream, shared.clone(), dispatch.clone()) {
            crate::lifecycle::log::line(&format!("connection setup: {e}"));
        }
    }
}
