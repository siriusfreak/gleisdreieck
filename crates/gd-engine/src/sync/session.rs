//! Per-root data shared by the sync jobs of one session (not persisted).

use gd_bazel_cli::EffectiveOptions;
use gd_label::RepoMapping;
use gd_sync::aspect::AspectConfig;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

/// A completed quick-sync query (§4.2.2 S4 is skipped when one finished less than 60 s ago).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LastQuery {
    /// `now_ms` when it finished.
    pub at_ms: u64,
    /// `fnv1a64` of the labels it returned, when the result was complete (exit 0, or exit 3 with only the expected
    /// `.bazelbsp` skip): a full sync drops index entries that neither this query nor the aspect produced (deleted
    /// targets). Hashes keep this small (8 bytes per target).
    pub labels: Option<BTreeSet<u64>>,
}

/// Session state of one root's syncs.
#[derive(Debug, Default)]
pub(crate) struct SyncSession {
    /// S2b result keyed by a hash of `.bazelrc` and the project-view flags (re-probed when they change).
    pub probe: Option<(u64, EffectiveOptions)>,
    /// The last successful quick-sync query.
    pub last_query: Option<LastQuery>,
    /// The aspect configuration last materialised (S6) and the repository mapping it was computed with; a partial
    /// sync reuses both instead of re-running S5.
    pub aspect: Option<(AspectConfig, RepoMapping)>,
    /// `now_ms` of the last `bazel info` a sync job ran: a full sync re-runs it unless it is fresher than the S4
    /// window (HG resolves `bazel info` at every sync; a quick sync followed by the full sync of the first open runs it
    /// once).
    pub info_at_ms: Option<u64>,
    /// A full sync is between S3 and S9: WP11c ignores BUILD changes then (§4.2.5; gazelle rewrites them and the
    /// running sync covers them).
    pub in_build_window: bool,
}

/// Shared handle (the engine and every sync job of the root hold one; single-threaded, borrows are never held across
/// calls).
pub(crate) type SessionRef = Rc<RefCell<SyncSession>>;
