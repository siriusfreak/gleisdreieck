//! `gleisdreieckd` entry point: `ensure | serve | stop | status | print-meta | index` (docs/DESIGN-v3-daemon.md
//! §3.1, §3.3; WP22). Every subcommand prints one JSON line (`ensure`: the frozen bootstrap line); exit codes: 0 ok,
//! 2 usage, 3 error.
//!
//! [`Wiring`] connects the daemon's packages to the server: each package adds its handlers and its
//! `server::Extension` here (WP22b lanes, WP23 index, WP24b engine thread/sync/runs; one line each, via the
//! integrator).

#[cfg(target_family = "wasm")]
compile_error!("native only");

use gd_daemon::config::Env;
use gd_daemon::lifecycle::cli::{self, Cmd};
use gd_daemon::lifecycle::serve::{ServeHooks, WireCx, Wired};
use gd_daemon::lifecycle::{ensure, serve};
use gd_daemon::query::handlers::{self, QueryContext};
use gd_daemon::server::HandlerTable;
use gd_proto::ensure::{EnsureCode, EnsureLine};
use std::process::ExitCode;
use std::sync::Arc;

/// Package wiring of the production daemon.
struct Wiring;

impl ServeHooks for Wiring {
    fn wire(&self, cx: &WireCx<'_>) -> Wired {
        let mut table = HandlerTable::new();
        handlers::register(&mut table, Arc::new(QueryContext::new(cx.state.clone())));
        Wired { table, extensions: Vec::new() }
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
        Cmd::Serve(a) => match serve::serve(&env, &a, &Wiring) {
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
