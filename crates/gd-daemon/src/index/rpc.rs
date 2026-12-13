//! The indexer's RPC surface and server wiring (docs/DESIGN-v3-daemon.md §4.9): `files.changed` (#28), `index.repo`
//! (#46), `sync.start` for the T1 modes (`Quick`, `Reindex`; the analysis modes belong to WP24b's sync, which takes
//! over the registration and forwards these two to [`Indexer::sync_start`]), and the [`IndexExtension`] (busy for
//! idle exit, `root.open` → reconciliation and `RootState.src_exts`, `status.index` / `index.stats`, shutdown).
//!
//! Wiring (one line each in `main.rs`, by the integrator; after the lanes' `Wiring::start`):
//! ```ignore
//! let ix = gd_daemon::index::rpc::Wiring::start(cx, lanes.clone(), query_ctx.clone(), sink.clone())?;
//! ix.register(&mut table); extensions.push(ix.extension());
//! // in `started`: ix.started(&running);
//! ```

use super::{IndexConfig, Indexer, Reindex};
use crate::lanes::{EventSink, Lanes};
use crate::query::handlers::QueryContext;
use crate::server::table::bad_params;
use crate::server::{Extension, HandlerTable, RequestCx};
use gd_proto::methods::{FilesChanged, IndexRepo, SyncStart};
use gd_proto::{
    ErrorCode, FilesChangedReply, JobId, ReindexScope, RootOpen, RootState, RpcError, SyncMode, WorkspaceStatus,
};
use std::sync::Arc;
use std::time::Duration;

/// `files.changed` waits at most this long for the indexer's count (the indexer may be committing a base).
const REPLY_WAIT: Duration = Duration::from_millis(200);

impl Indexer {
    /// `sync.start` for the T1 modes; `None` for the analysis modes (not the indexer's).
    pub fn sync_start(&self, mode: &SyncMode) -> Option<Result<JobId, RpcError>> {
        let what = match mode {
            SyncMode::Quick => Reindex::Quick,
            SyncMode::Reindex { scope } => match scope {
                ReindexScope::All => Reindex::All,
                ReindexScope::Packages { packages } => {
                    if packages.len() > 10_000 {
                        return Some(Err(bad_params("at most 10 000 packages")));
                    }
                    for p in packages {
                        if let Err(e) = crate::security::validate::ws_rel(p.trim_start_matches("//")) {
                            return Some(Err(bad_params(e.to_string())));
                        }
                    }
                    Reindex::Packages(packages.clone())
                }
                ReindexScope::ExternalRepo { repo } => Reindex::Repo(repo.clone()),
                ReindexScope::Unknown => return Some(Err(bad_params("unknown re-index scope"))),
            },
            _ => return None,
        };
        Some(self.reindex(what, Duration::from_secs(2)).map_err(bad_params))
    }
}

fn check_root(cx: &RequestCx, root: &str) -> Result<(), RpcError> {
    match cx.root(root) {
        Some(_) => Ok(()),
        None => Err(RpcError::new(ErrorCode::BadParams, format!("root not open in this session: {root:?}"))),
    }
}

/// Registers `files.changed`, `index.repo` and `sync.start` (T1 modes).
pub fn register(table: &mut HandlerTable, ix: Arc<Indexer>) {
    let i = ix.clone();
    table.register::<FilesChanged, _>(move |cx, p| {
        check_root(cx, &p.root)?;
        if p.changes.iter().map(|c| c.path.len() + 32).sum::<usize>() > 64 * 1024 {
            return Err(bad_params("files.changed: more than 64 KiB of changes per request (send batches of 4 KiB)"));
        }
        if !p.reconcile && p.changes.is_empty() {
            return Ok(FilesChangedReply::default());
        }
        let wait = if p.reconcile { Duration::from_secs(5) } else { REPLY_WAIT };
        let config = p.reconcile || p.changes.iter().any(|c| super::is_config_file(&c.path));
        let reply = i.files_changed(p.changes, p.reconcile, wait);
        if config {
            i.config_changed(&p.root);
        }
        Ok(reply)
    });
    let i = ix.clone();
    table.register::<IndexRepo, _>(move |cx, p| {
        check_root(cx, &p.root)?;
        if !cx.root(&p.root).is_some_and(|c| c.may_run_bazel()) {
            return Err(RpcError::new(ErrorCode::BadParams, "this root may not run Bazel (untrusted or no grant)"));
        }
        i.reindex(Reindex::Repo(p.repo), Duration::from_secs(2)).map_err(bad_params)
    });
    let i = ix;
    table.register::<SyncStart, _>(move |cx, p| {
        check_root(cx, &p.root)?;
        match i.sync_start(&p.mode) {
            Some(r) => r,
            None => Err(RpcError::new(
                ErrorCode::UnknownMethod,
                "analysis sync is not available in this daemon build (T1 modes only)",
            )),
        }
    });
}

/// The indexer's server extension.
pub struct IndexExtension {
    ix: Arc<Indexer>,
}

impl Extension for IndexExtension {
    fn busy(&self) -> bool {
        self.ix.busy()
    }

    fn on_root_open(&self, _session: u64, open: &RootOpen, previous: Option<&RootOpen>, state: &mut RootState) {
        self.ix.set_external_repos(open.settings.index_external_repos);
        let s = self.ix.shared().status();
        state.src_exts = s.src_exts.clone();
        if previous.is_none() {
            self.ix.root_opened(true);
        }
    }

    fn fill_status(&self, _root: Option<&str>, status: &mut WorkspaceStatus) {
        let s = self.ix.shared().status();
        if let Ok(snap) = self.ix.query_snapshot() {
            let budget = status.index.disk_budget_bytes;
            status.index = super::index_stats(&snap, &s);
            if budget > 0 {
                status.index.disk_budget_bytes = budget;
            }
        }
        if !s.tooltip.is_empty() && !status.tooltip.contains("Index:") {
            if !status.tooltip.is_empty() {
                status.tooltip.push('\n');
            }
            status.tooltip.push_str(&s.tooltip);
        }
    }

    fn shutdown(&self) {
        self.ix.shutdown();
    }
}

impl Indexer {
    fn query_snapshot(&self) -> Result<Arc<gd_store::Snapshot>, RpcError> {
        self.query.as_ref().map_or_else(|| Err(RpcError::new(ErrorCode::NotReady, "index")), |q| q.snapshot())
    }
}

/// Production wiring of the indexer.
pub struct Wiring {
    /// The indexer.
    pub indexer: Arc<Indexer>,
    trust_all: bool,
}

impl Wiring {
    /// Starts the indexer for the daemon (`<state>/index`, block cache from `daemon.toml`).
    pub fn start(
        cx: &crate::lifecycle::serve::WireCx<'_>,
        lanes: Arc<Lanes>,
        query: Arc<QueryContext>,
        sink: Arc<dyn EventSink>,
    ) -> std::io::Result<Wiring> {
        let mut cfg = IndexConfig::new(&cx.paths.workspace, &cx.paths.state_dir);
        if let Some(mib) = cx.toml.block_cache_mib {
            cfg.store.block_cache_bytes = (mib as usize) << 20;
        }
        let ix = Indexer::start(cfg, lanes, query, Some(cx.state.clone()), sink)?;
        Ok(Wiring { indexer: ix, trust_all: cx.state.trust_all })
    }

    /// Registers the indexer's methods.
    pub fn register(&self, table: &mut HandlerTable) {
        register(table, self.indexer.clone());
    }

    /// The server extension.
    pub fn extension(&self) -> Arc<dyn Extension> {
        Arc::new(IndexExtension { ix: self.indexer.clone() })
    }

    /// The server runs: background Bazel work follows the consent mirror (§8.5).
    pub fn started(&self, running: &crate::lifecycle::serve::Running) {
        let roots = running.roots.clone();
        let trust_all = self.trust_all;
        self.indexer.set_gate(move || roots.background_allowed(trust_all));
    }
}

/// The extension for an indexer (tests and custom wiring).
pub fn extension(ix: Arc<Indexer>) -> Arc<dyn Extension> {
    Arc::new(IndexExtension { ix })
}
