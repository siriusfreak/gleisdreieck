//! `gleisdreieckd` entry point: `ensure | serve | stop | status | print-meta | index | install-gopackagesdriver`
//! and `--version`
//! (docs/DESIGN-v3-daemon.md §3.1, §3.3; WP22). Every subcommand prints one JSON line (`ensure`: the frozen bootstrap
//! line), `--version` one plain text line; exit codes: 0 ok, 2 usage, 3 error.
//!
//! [`Wiring`] connects the daemon's packages to the server: the query handlers (WP22), the two Bazel lanes (WP22b),
//! the indexer (WP23: T0/T1, `files.changed`, `index.repo`) and sync/builds/runs (WP24b: T2/T3, whose aspect commits
//! run on the indexer thread through `IndexAccess for Indexer`).

#![deny(unsafe_code)] // the daemon's `unsafe` lives in the library's `sys` module only (§5.1, §10.1)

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
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

/// What `started` needs of the wired packages.
struct Started {
    lanes: lanes::Wiring,
    index: index::rpc::Wiring,
    sync: sync::Wiring,
}

/// Package wiring of the production daemon.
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
        // WP24b: sync T2/T3, builds, runs; registered after WP23 (its `sync.start` forwards the T1 modes). Aspect
        // commits go through the indexer thread, the store's only writer.
        let access: Arc<dyn IndexAccess> = ix.indexer.clone();
        let s = sync::Wiring::for_daemon(cx, l.lanes.clone(), access)?;
        s.forward_t1_to(ix.indexer.clone());
        s.watch_config_of(&ix.indexer);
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
        Cmd::InstallGoShim { bin_dir } => {
            let (l, c) = cli::install_go_shim(&env, bin_dir.as_deref());
            print(&l, c)
        }
        Cmd::SelfUpdate(a) => {
            let o = gd_daemon::lifecycle::selfupdate::run(&env, &a);
            print(&o.line(), if o.ok { 0 } else { 3 })
        }
        Cmd::Version => print(&cli::version_line(), 0),
        Cmd::Usage(msg) => {
            eprintln!("{msg}");
            print(&EnsureLine::error(EnsureCode::BadArgs, msg.lines().next().unwrap_or("usage")).to_line(), 2)
        }
    }
}
