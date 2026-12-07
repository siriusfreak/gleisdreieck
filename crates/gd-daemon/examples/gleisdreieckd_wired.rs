//! `gleisdreieckd_wired` — WP31's stand-in for the production wiring of `src/main.rs` (docs/DESIGN-v3-daemon.md §12.1
//! WP31; owner WP31, new file). The production `main.rs` (WP22, integrator lines) registers only the query handlers
//! today: lanes (WP22b), indexer (WP23) and sync/builds/runs (WP24b) are not wired, so the shipped `gleisdreieckd`
//! never indexes. This example contains exactly the wiring lines the three packages asked the integrator for
//! (`docs/IFACE-CHANGES.md`, WP22b/WP23/WP24b entries) so that `scripts/e2e-daemon.sh` and the runtime checklist
//! (§13.3) can exercise the integrated daemon. The integrator copies [`Wiring`] into `main.rs` (it replaces the
//! one-handler `Wiring` there) and deletes this file.
//!
//! One gap needs WP23: `impl gd_daemon::sync::IndexAccess for Indexer` (`put_aspect` must run on the indexer
//! thread, which owns the store). Until it exists [`IndexerAccess`] serves snapshots from the query context and
//! refuses aspect commits, so a T2 sync still produces the model, model files, run configurations and diagnostics,
//! but the index keeps its T1 (query) records.
//!
//! Build: `cargo build --profile daemon -p gd-daemon --example gleisdreieckd_wired`; install it as `gleisdreieckd`
//! next to the launcher `gleisdreieck-daemon` (`scripts/e2e-daemon.sh` does both).

#[cfg(target_family = "wasm")]
compile_error!("native only");

use gd_daemon::config::Env;
use gd_daemon::lifecycle::cli::{self, Cmd};
use gd_daemon::lifecycle::serve::{Running, ServeHooks, WireCx, Wired};
use gd_daemon::lifecycle::{ensure, log, serve};
use gd_daemon::query::handlers::{self, QueryContext};
use gd_daemon::server::{Extension, HandlerTable};
use gd_daemon::sync::IndexAccess;
use gd_daemon::{index, lanes, sync};
use gd_proto::ensure::{EnsureCode, EnsureLine};
use gd_store::Snapshot;
use gd_sync::reduce::InfoSummary;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

/// The sync's view of the indexer's store (see the module docs: aspect commits need WP23).
struct IndexerAccess {
    query: Arc<QueryContext>,
}

impl IndexAccess for IndexerAccess {
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.query.snapshot().ok()
    }

    fn put_aspect(&self, _batch: Vec<InfoSummary>) -> Result<u64, String> {
        Err("aspect records are not stored: the indexer does not implement IndexAccess yet (WP23)".into())
    }
}

/// What `started` needs of the wired packages.
struct Started {
    lanes: lanes::Wiring,
    index: index::rpc::Wiring,
    sync: sync::Wiring,
}

/// Production wiring of every daemon package (the lines the integrator adds to `main.rs`).
#[derive(Default)]
struct Wiring {
    started: Mutex<Option<Started>>,
}

impl Wiring {
    fn wire_packages(
        &self,
        cx: &WireCx<'_>,
        query: &Arc<QueryContext>,
        table: &mut HandlerTable,
    ) -> std::io::Result<Vec<Arc<dyn Extension>>> {
        let mut extensions = Vec::new();
        // WP22b: the two Bazel lanes.
        let l = lanes::Wiring::start(cx)?;
        extensions.push(l.extension());
        // WP23: the indexer (T0/T1), its methods and extension.
        let ix = index::rpc::Wiring::start(cx, l.lanes.clone(), query.clone(), l.sink.clone())?;
        ix.register(table);
        extensions.push(ix.extension());
        // WP24b: sync T2/T3, builds, runs; registered after WP23 (its `sync.start` forwards the T1 modes).
        let access: Arc<dyn IndexAccess> = Arc::new(IndexerAccess { query: query.clone() });
        let s = sync::Wiring::for_daemon(cx, l.lanes.clone(), access)?;
        s.forward_t1_to(ix.indexer.clone());
        s.register(table);
        extensions.push(s.extension());
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = Some(Started { lanes: l, index: ix, sync: s });
        Ok(extensions)
    }
}

impl ServeHooks for Wiring {
    fn wire(&self, cx: &WireCx<'_>) -> Wired {
        let mut table = HandlerTable::new();
        let query = Arc::new(QueryContext::new(cx.state.clone()));
        handlers::register(&mut table, query.clone());
        let extensions = match self.wire_packages(cx, &query, &mut table) {
            Ok(x) => x,
            Err(e) => {
                log::line(&format!("wiring: cannot start the daemon packages: {e}"));
                Vec::new()
            }
        };
        Wired { table, extensions }
    }

    fn started(&self, running: &Running) {
        if let Some(s) = self.started.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            s.lanes.sink.set_hub(running.hub.clone());
            s.index.started(running);
            s.sync.started(running);
        }
    }
}

fn print(line: &str, code: i32) -> ExitCode {
    println!("{line}");
    ExitCode::from(code.clamp(0, 255) as u8)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = Env::from_process();
    match cli::parse(&args) {
        Cmd::Ensure(a) => {
            let line = ensure::ensure(&env, &a);
            print(&line.to_line(), if line.ok { 0 } else { 3 })
        }
        Cmd::Serve(a) => match serve::serve(&env, &a, &Wiring::default()) {
            Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
            Err(line) => print(&line.to_line(), 3),
        },
        Cmd::Stop { project, force } => {
            let (l, c) = cli::stop(&env, &project, force);
            print(&l, c)
        }
        Cmd::Status { project } => {
            let (l, c) = cli::status(&env, &project);
            print(&l, c)
        }
        Cmd::Index { project } => {
            let (l, c) = cli::index(&env, &project);
            print(&l, c)
        }
        Cmd::PrintMeta => {
            let (l, c) = cli::print_meta();
            print(&l, c)
        }
        Cmd::Usage(msg) => {
            eprintln!("{msg}");
            print(&EnsureLine::error(EnsureCode::BadArgs, msg.lines().next().unwrap_or("usage")).to_line(), 2)
        }
    }
}
