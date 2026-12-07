//! Daemon-mode helpers of the UI and run modules (docs/DESIGN-v3-daemon.md §6.6; WP26): the root's daemon client,
//! the daemon's workspace root, and requests whose reply may arrive after the plugin call that sent them
//! ([`Inflight`]: collected by a later tick, §6.0 rule 4 "fire and collect").
//!
//! Index reads go through `crate::daemon::backend::with_index` (§6.3); this module is for the methods `IndexQuery`
//! has no seam for (`tree.children` pages kept across calls, `graph.edges{Rdeps}`, `target.info` details,
//! `runconfigs.list`, `run.bep_poll`, `bazel.query`).

use crate::daemon::Client;
use crate::daemon::client::{CallError, Core, Purpose};
use crate::daemon::conn::IpcBudget;
use crate::state::Gleisdreieck;
use gd_proto::methods::Method;

/// How long a kept request may stay unanswered before it is given up (its reply is then skipped by id).
pub const INFLIGHT_TTL_MS: u64 = 30_000;
/// Longest single read of [`gather`] (the loop flushes queued requests between reads).
const SLICE_MS: u32 = 5;

/// Whether `root` is served by the daemon (index reads, jobs, runs).
pub fn is_daemon(p: &Gleisdreieck, root: &str) -> bool {
    crate::daemon::is_daemon(p, root)
}

/// The daemon client of a daemon-mode root, when connected and past the handshake.
pub fn client(p: &Gleisdreieck, root: &str) -> Option<Client> {
    if !is_daemon(p, root) {
        return None;
    }
    let c = crate::daemon::route_for(root)?.client;
    c.0.try_borrow().ok().is_some_and(|core| core.ready()).then_some(c)
}

/// The Bazel workspace root of `root`: the daemon's (route) in daemon mode, else `run::workspace_root`.
pub fn ws_root(p: &Gleisdreieck, root: &str) -> String {
    if is_daemon(p, root)
        && let Some(r) = crate::daemon::route_for(root)
    {
        return crate::run::norm_root(&r.ws_root);
    }
    crate::run::workspace_root(p, root)
}

/// Workspace-relative path of an absolute path (`None` outside the workspace).
pub fn ws_rel(p: &Gleisdreieck, root: &str, abs: &str) -> Option<String> {
    let ws = ws_root(p, root);
    let abs = gd_core::paths::normalize(abs);
    if abs == ws {
        return Some(String::new());
    }
    gd_core::paths::strip_root(&ws, &abs).map(str::to_string)
}

/// Absolute path of a workspace-relative path, only when it lies inside the project root.
pub fn abs_in_root(p: &Gleisdreieck, root: &str, ws_rel: &str) -> Option<String> {
    let abs = gd_core::paths::normalize(&gd_core::paths::join(&ws_root(p, root), ws_rel));
    gd_core::paths::is_within(root, &abs).then_some(abs)
}

/// The daemon's run directory (`hello.daemon.runs_dir`): where run BEP files go in daemon mode (§6.6).
pub fn runs_dir(p: &Gleisdreieck, root: &str) -> Option<String> {
    let c = client(p, root)?;
    let dir = c.with(|c| c.hello.as_ref().map(|h| h.daemon.runs_dir.clone()))?;
    (!dir.is_empty()).then(|| crate::run::norm_root(&dir))
}

/// Sends `M` and waits for it within `budget` (the reply is skipped by id when it does not arrive in time).
pub fn call<M: Method>(c: &Client, params: &M::Params, budget: &mut IpcBudget) -> Result<M::Reply, CallError> {
    c.with(|core| core.call::<M>(params, budget))
}

/// Waits for the replies of `ids` (sent with [`Purpose::Wait`]) for at most `limit_ms` of IPC wait, flushing queued
/// requests between reads (a batch larger than the 4 KiB credit is written as acks arrive). Returns, per id, whether
/// its reply arrived (claim it with `Core::take`), and the IPC wait spent (µs).
pub fn gather(core: &mut Core, ids: &[u64], limit_ms: u32) -> (Vec<bool>, u64) {
    let mut done = vec![false; ids.len()];
    let limit_us = u64::from(limit_ms) * 1000;
    let mut spent = 0u64;
    let mut stalls = 0u32;
    loop {
        let left_ms = u32::try_from(limit_us.saturating_sub(spent) / 1000).unwrap_or(u32::MAX);
        let mut slice = IpcBudget::ms(left_ms.min(SLICE_MS));
        core.flush(&mut slice);
        let before = done.iter().filter(|d| **d).count();
        for (i, id) in ids.iter().enumerate() {
            if done.get(i).copied().unwrap_or(true) {
                continue;
            }
            let got = core.collect(&mut slice, Some(*id));
            if let Some(d) = done.get_mut(i) {
                *d = got;
            }
            if !got {
                break;
            }
        }
        spent += slice.spent_us();
        let progress = done.iter().filter(|d| **d).count() > before;
        if done.iter().all(|d| *d) || left_ms == 0 || !core.connected() {
            break;
        }
        // A read that returns at once without data (cancelled) must not spin.
        if !progress && slice.spent_us() < 100 {
            stalls += 1;
            if stalls >= 3 {
                break;
            }
        } else {
            stalls = 0;
        }
    }
    (done, spent)
}

/// A request whose reply a later call (tick, render) collects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inflight {
    /// Request id.
    pub id: u64,
    /// The connection's written-bytes offset after the request: a reconnected client starts again at 0, so a
    /// smaller offset means the request died with the old connection (ids restart too).
    pub stream_end: u64,
    /// When it was sent (ms since the epoch, `crate::daemon::sys::now_ms`).
    pub at_ms: u64,
    /// The connection it was sent on ([`conn_tag`]): request ids restart at 1 on every connection, so an id alone
    /// would claim (or abandon) a request of the next connection.
    pub conn: u64,
}

/// A tag of `core`'s current connection: a hash of its handshake reply (daemon pid and start time, session, token,
/// generation and event seq at the handshake); 0 before the handshake. A reconnect to a restarted daemon, or a resume
/// after anything happened, changes it; with the stream offset check of [`Inflight`] this tells connections apart.
pub fn conn_tag(core: &Core) -> u64 {
    let Some(h) = core.hello.as_ref() else { return 0 };
    let d = &h.daemon;
    let s = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        d.pid, d.started_ms, d.build_id, h.session, h.resume_token, h.generation, h.ev, h.resumed
    );
    gd_core::fnv1a64(s.as_bytes()).max(1)
}

/// State of an [`Inflight`] request.
#[derive(Debug, PartialEq)]
pub enum Polled<R> {
    /// The reply (or its error).
    Done(Result<R, CallError>),
    /// Not there yet.
    Waiting,
    /// Gone: the connection was replaced or the request expired.
    Gone,
}

impl Inflight {
    /// Sends `M` for later collection (`Purpose::Wait`: the tick's generic dispatch leaves it alone).
    pub fn send<M: Method>(core: &mut Core, params: &M::Params, budget: &mut IpcBudget) -> Result<Self, CallError> {
        let id = core.send::<M>(params, Purpose::Wait, budget)?;
        let stream_end = core.conn.as_ref().map_or(0, crate::daemon::conn::DaemonConn::stream_end);
        Ok(Inflight { id, stream_end, at_ms: crate::daemon::sys::now_ms(), conn: conn_tag(core) })
    }

    /// Whether `core`'s current connection is the one the request was sent on (a new connection restarts ids and
    /// stream offsets, so its id must neither be claimed nor abandoned).
    fn same_conn(&self, core: &Core) -> bool {
        core.connected()
            && self.conn != 0
            && conn_tag(core) == self.conn
            && core.conn.as_ref().is_some_and(|c| c.stream_end() >= self.stream_end)
    }

    /// Whether the request can still be answered on `core`'s current connection.
    pub fn alive(&self, core: &Core) -> bool {
        self.same_conn(core) && crate::daemon::sys::now_ms().saturating_sub(self.at_ms) < INFLIGHT_TTL_MS
    }

    /// Claims the reply if it arrived (reads nothing; the caller collects first).
    pub fn poll<M: Method>(&self, core: &mut Core) -> Polled<M::Reply> {
        if !self.alive(core) {
            // Expired on its own connection: skip its reply by id. On another connection the id is someone else's.
            if self.same_conn(core) {
                core.abandon(self.id);
            }
            return Polled::Gone;
        }
        match core.take::<M>(self.id) {
            Some(r) => Polled::Done(r),
            None => Polled::Waiting,
        }
    }

    /// Gives the request up (its reply is skipped by id).
    pub fn abandon(&self, core: &mut Core) {
        if self.alive(core) {
            core.abandon(self.id);
        }
    }
}

/// Reads whatever arrived without waiting (ticks: §6.0 "reads of 0–2 ms"; the daemon pump already waited).
pub fn collect_now(core: &mut Core) {
    let mut b = IpcBudget::none();
    core.flush(&mut b);
    core.collect(&mut b, None);
}

/// A summary from a daemon brief (kind, flags, BUILD location; languages from the rule class).
pub fn summary_of_brief(b: &gd_index::TargetBrief) -> gd_index::TargetSummary {
    use gd_index::TargetFlags;
    let mut t = gd_index::TargetSummary::new(&b.label, &b.kind, gd_index::IndexSource::Query);
    t.is_test = b.flags.has(TargetFlags::TEST);
    t.is_executable = b.flags.has(TargetFlags::EXECUTABLE);
    t.external = b.flags.has(TargetFlags::EXTERNAL);
    t.build_file.clone_from(&b.build_file);
    t.build_line = b.line;
    t
}

#[cfg(test)]
pub(crate) mod testkit;

#[cfg(test)]
mod tests;
