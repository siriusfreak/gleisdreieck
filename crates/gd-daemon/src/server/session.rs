//! Sessions (docs/DESIGN-v3-daemon.md §3.7, §3.8, §4.3, §8.5): one per `hello`, detached for 10 min on connection
//! loss (outbox kept), re-attached with `hello{resume: {session, token, after}}` (128-bit random token, E-36).
//! [`RootRegistry`] is the consent mirror other modules read: per session and root, the latest `RootOpen`.

use super::outbox::Outbox;
use crate::config::DaemonSettings;
use gd_proto::{ClientInfo, Grants, ProtoVersion, RootOpen};
use gd_store::CancelToken;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// How long a detached session (and its outbox) is kept.
pub const DETACHED_TTL: Duration = Duration::from_secs(600);

/// The daemon serves this client protocol version (§4.11): 0.x exact match; from 1.0 majors N and N−1.
pub fn daemon_serves(client: ProtoVersion, daemon: ProtoVersion) -> bool {
    if client.major == 0 || daemon.major == 0 {
        return client == daemon;
    }
    client.major == daemon.major || client.major + 1 == daemon.major
}

/// `ensure`'s check of a running daemon against the plugin's major (§3.6): 0.x exact major; from 1.0 the plugin
/// and the daemon may differ by one major (the newer side speaks the older one).
pub fn ensure_compatible(plugin_major: u16, daemon: ProtoVersion) -> bool {
    if plugin_major == 0 || daemon.major == 0 {
        return plugin_major == daemon.major;
    }
    plugin_major.abs_diff(daemon.major) <= 1
}

/// The part of a session shared with pool threads.
pub struct SessionShared {
    /// Session id.
    pub id: u64,
    last_seq: AtomicU64,
    inflight: Mutex<HashMap<u64, Arc<CancelToken>>>,
}

impl SessionShared {
    pub(crate) fn new(id: u64) -> SessionShared {
        SessionShared { id, last_seq: AtomicU64::new(0), inflight: Mutex::new(HashMap::new()) }
    }

    /// Newest event seq queued for the session (reply header `e`).
    pub fn last_seq(&self) -> u64 {
        self.last_seq.load(Ordering::Relaxed)
    }

    pub(crate) fn set_last_seq(&self, s: u64) {
        self.last_seq.store(s, Ordering::Relaxed);
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<CancelToken>>> {
        self.inflight.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers an in-flight request; `false` when `max` are already in flight (→ `Busy`).
    pub(crate) fn begin(&self, id: u64, token: Arc<CancelToken>, max: usize) -> bool {
        let mut m = self.map();
        if m.len() >= max {
            return false;
        }
        m.insert(id, token);
        true
    }

    pub(crate) fn finish(&self, id: u64) {
        self.map().remove(&id);
    }

    /// Cancels in-flight requests (no-op for finished ones).
    pub(crate) fn cancel(&self, ids: &[u64]) -> usize {
        let m = self.map();
        ids.iter().filter_map(|id| m.get(id)).map(|t| t.cancel()).count()
    }

    pub(crate) fn cancel_all(&self) {
        for t in self.map().values() {
            t.cancel();
        }
    }

    /// Requests in flight.
    pub fn inflight(&self) -> usize {
        self.map().len()
    }
}

/// A parked long poll (CLI/test sessions, `wait_ms` ≤ 2000).
pub(crate) struct Waiter {
    pub conn: u64,
    pub id: u64,
    pub after: u64,
    pub max_bytes: usize,
    pub deadline: Instant,
}

/// One session (owned by the dispatcher thread).
pub(crate) struct Session {
    pub shared: Arc<SessionShared>,
    pub token: String,
    pub client: ClientInfo,
    pub push: bool,
    pub idle_exit_min: u32,
    pub conn: Option<u64>,
    pub detached_at: Option<Instant>,
    pub roots: BTreeMap<String, RootOpen>,
    pub outbox: Outbox,
    pub waiter: Option<Waiter>,
    /// The client acknowledged events up to here (an `after` above the outbox's newest seq means a stale client).
    pub acked: u64,
}

impl Session {
    pub(crate) fn new(id: u64, token: String, client: ClientInfo, push: bool, idle_exit_min: u32, conn: u64) -> Self {
        Session {
            shared: Arc::new(SessionShared::new(id)),
            token,
            client,
            push,
            idle_exit_min,
            conn: Some(conn),
            detached_at: None,
            roots: BTreeMap::new(),
            outbox: Outbox::new(),
            waiter: None,
            acked: 0,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.shared.id
    }
}

/// What the daemon knows about one session's root (§8.5): the latest `RootOpen` of that session.
#[derive(Debug, Clone, PartialEq)]
pub struct RootConsent {
    /// Root as sent.
    pub root: String,
    /// `""` or `"sub/dir/"`.
    pub workspace_rel: String,
    /// Reported trusted.
    pub trusted: bool,
    /// Reported grants.
    pub grants: Grants,
    /// Settings of the root.
    pub settings: Arc<DaemonSettings>,
    /// v2.1 `meta.written` of the root.
    pub written: Arc<BTreeMap<String, u64>>,
    /// Project-view override.
    pub pv_override: Option<String>,
}

impl RootConsent {
    /// Bazel work for this root is allowed: trusted and a Bazel program granted (§8.5).
    pub fn may_run_bazel(&self) -> bool {
        self.trusted && (self.grants.bazel || self.grants.bazelisk)
    }

    /// Model files may be written (§8.6).
    pub fn may_write_project(&self) -> bool {
        self.grants.project_write
    }
}

#[derive(Default)]
struct Registry {
    roots: HashMap<(u64, String), RootConsent>,
    /// session → `None` attached, `Some(t)` detached since `t`.
    sessions: HashMap<u64, Option<Instant>>,
}

/// The consent mirror (§8.5), readable from any thread.
#[derive(Default)]
pub struct RootRegistry {
    inner: RwLock<Registry>,
}

impl RootRegistry {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Registry> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Registry> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    /// The consent of `root` as reported by `session`.
    pub fn consent(&self, session: u64, root: &str) -> Option<RootConsent> {
        self.read().roots.get(&(session, root.to_string())).cloned()
    }

    /// Every (session, consent) of `root`.
    pub fn of_root(&self, root: &str) -> Vec<(u64, RootConsent)> {
        self.read().roots.iter().filter(|((_, r), _)| r == root).map(|((s, _), c)| (*s, c.clone())).collect()
    }

    /// Open roots (distinct, sorted).
    pub fn roots(&self) -> Vec<String> {
        let mut v: Vec<String> = self.read().roots.keys().map(|(_, r)| r.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The spelling of `root` the daemon keys its per-root state by (`status{root}` from the CLI or another tool may
    /// spell a root differently from the plugin's `root.open`, e.g. `/tmp/ws` for `/private/tmp/ws`): the exact
    /// string when a session opened it, else the open root with the same canonical path, else the canonical path
    /// (the host hands plugins real paths), else `root` unchanged.
    pub fn known_root(&self, root: &str) -> String {
        let open = self.roots();
        if open.iter().any(|r| r == root) {
            return root.to_string();
        }
        let Ok(canon) = std::fs::canonicalize(root) else { return root.to_string() };
        open.into_iter()
            .find(|r| std::fs::canonicalize(r).is_ok_and(|c| c == canon))
            .unwrap_or_else(|| canon.to_string_lossy().into_owned())
    }

    /// Background T1/T2 may run (§8.5): an attached or recently (≤ 10 min) detached session has a trusted root with a
    /// Bazel grant, or the CLI trusts everything (`serve --trust`, `trust_all_from_cli`).
    pub fn background_allowed(&self, trust_all: bool) -> bool {
        if trust_all {
            return true;
        }
        let g = self.read();
        g.roots.iter().any(|((s, _), c)| {
            c.may_run_bazel() && g.sessions.get(s).is_some_and(|d| d.is_none_or(|t| t.elapsed() <= DETACHED_TTL))
        })
    }

    pub(crate) fn set(&self, session: u64, consent: RootConsent) {
        self.write().roots.insert((session, consent.root.clone()), consent);
    }

    pub(crate) fn remove(&self, session: u64, root: &str) {
        self.write().roots.remove(&(session, root.to_string()));
    }

    pub(crate) fn set_session(&self, session: u64, detached: Option<Instant>) {
        self.write().sessions.insert(session, detached);
    }

    pub(crate) fn drop_session(&self, session: u64) {
        let mut g = self.write();
        g.sessions.remove(&session);
        g.roots.retain(|(s, _), _| *s != session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(major: u16, minor: u16) -> ProtoVersion {
        ProtoVersion { major, minor }
    }

    /// The §4.11 version matrix.
    #[test]
    fn version_matrix() {
        // 0.x: exact major.minor.
        assert!(daemon_serves(v(0, 1), v(0, 1)));
        assert!(!daemon_serves(v(0, 2), v(0, 1)));
        assert!(!daemon_serves(v(0, 1), v(0, 2)));
        assert!(!daemon_serves(v(1, 0), v(0, 1)));
        assert!(!daemon_serves(v(0, 1), v(1, 0)));
        // ≥ 1.0: the daemon serves N and N−1, any minor.
        assert!(daemon_serves(v(1, 0), v(1, 3)));
        assert!(daemon_serves(v(1, 9), v(1, 3)));
        assert!(daemon_serves(v(1, 2), v(2, 0)));
        assert!(!daemon_serves(v(2, 0), v(1, 0)), "a newer client major is not served");
        assert!(!daemon_serves(v(1, 0), v(3, 0)));
        // ensure: within one major (the newer side speaks the older one).
        assert!(ensure_compatible(0, v(0, 1)));
        assert!(!ensure_compatible(1, v(0, 1)));
        assert!(!ensure_compatible(0, v(1, 0)));
        assert!(ensure_compatible(2, v(1, 0)));
        assert!(ensure_compatible(1, v(2, 5)));
        assert!(!ensure_compatible(1, v(3, 0)));
        assert!(!ensure_compatible(3, v(1, 0)));
    }

    #[test]
    fn inflight_and_cancel() {
        let s = SessionShared::new(1);
        let t = Arc::new(CancelToken::new());
        assert!(s.begin(1, t.clone(), 2));
        assert!(s.begin(2, Arc::new(CancelToken::new()), 2));
        assert!(!s.begin(3, Arc::new(CancelToken::new()), 2));
        assert_eq!(s.cancel(&[1, 9]), 1);
        assert!(t.check().is_err());
        s.finish(1);
        assert_eq!(s.inflight(), 1);
    }

    #[test]
    fn consent_mirror() {
        let r = RootRegistry::default();
        let c = |trusted, bazel| RootConsent {
            root: "/w".into(),
            workspace_rel: String::new(),
            trusted,
            grants: Grants { bazel, ..Default::default() },
            settings: Arc::new(DaemonSettings::default()),
            written: Arc::default(),
            pv_override: None,
        };
        r.set_session(1, None);
        r.set(1, c(true, false));
        assert!(!r.background_allowed(false));
        assert!(r.background_allowed(true));
        r.set(1, c(true, true));
        assert!(r.background_allowed(false));
        assert!(r.consent(1, "/w").unwrap().may_run_bazel());
        assert!(r.consent(2, "/w").is_none());
        r.set_session(1, Some(Instant::now()));
        assert!(r.background_allowed(false), "recently detached still counts");
        assert_eq!(r.roots(), vec!["/w".to_string()]);
        assert_eq!(r.of_root("/w").len(), 1);
        r.drop_session(1);
        assert!(!r.background_allowed(false));
        assert!(r.roots().is_empty());
    }

    /// `status --project` with a symlinked spelling of an open root reports that root (it reported `NeverSynced`).
    #[test]
    fn known_root_resolves_symlinked_spellings() {
        let d = std::env::temp_dir().join(format!("gdd-known-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("real")).unwrap();
        let d = std::fs::canonicalize(&d).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("link")).unwrap();
        let (real, link) = (d.join("real").display().to_string(), d.join("link").display().to_string());
        let r = RootRegistry::default();
        let open = |root: &str| RootConsent {
            root: root.into(),
            workspace_rel: String::new(),
            trusted: true,
            grants: Grants::default(),
            settings: Arc::new(DaemonSettings::default()),
            written: Arc::default(),
            pv_override: None,
        };
        // Nothing open: the canonical path; a path that does not exist stays as given.
        assert_eq!(r.known_root(&link), real);
        assert_eq!(r.known_root("/no/such/root"), "/no/such/root");
        // Opened under its real path: the link resolves to it.
        r.set_session(1, None);
        r.set(1, open(&real));
        assert_eq!(r.known_root(&link), real);
        assert_eq!(r.known_root(&real), real);
        // Opened under the link: both spellings resolve to the link (the key of that root's state).
        r.drop_session(1);
        r.set_session(2, None);
        r.set(2, open(&link));
        assert_eq!(r.known_root(&real), link);
        assert_eq!(r.known_root(&link), link);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
