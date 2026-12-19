//! CLI subcommands that talk to a running daemon (docs/DESIGN-v3-daemon.md §3.3 item 3): `stop`, `status`, `index`,
//! and `print-meta`. Each prints one JSON line; exit 0 on success, 3 on error. `--version` / `-V` prints one plain
//! text line (the usual convention; `print-meta` is the machine-readable form).

use super::ensure::{config_error, paths_for};
use crate::config::{self, Env, resolve_workspace};
use crate::server::client::Client;
use gd_proto::ensure::{EnsureCode, EnsureLine};
use gd_proto::methods;
use gd_proto::{ClientKind, PROTO, ShutdownReason};
use serde_json::json;
use std::path::Path;
use std::time::Duration;

/// `(json line, exit code)`.
pub type Out = (String, i32);

fn error(code: EnsureCode, msg: impl Into<String>) -> Out {
    (EnsureLine::error(code, msg).to_line(), 3)
}

fn connect(env: &Env, project: &str) -> Result<(Client, String), Out> {
    let ws = resolve_workspace(Path::new(project)).map_err(|e| (config_error(&e).to_line(), 3))?;
    let paths = paths_for(env, &ws).map_err(|e| (config_error(&e).to_line(), 3))?;
    let mut c = Client::connect(&paths.socket)
        .map_err(|_| (json!({"ok": true, "running": false, "socket": paths.socket}).to_string(), 0))?;
    c.hello(ClientKind::Cli, &format!("gleisdreieckd-cli/{}", config::VERSION), false)
        .map_err(|e| error(EnsureCode::Incompatible, e.to_string()))?;
    Ok((c, paths.socket.to_string_lossy().to_string()))
}

/// The root to name in requests for `project`: its canonical path (a relative or symlinked `--project` used to be
/// sent as typed, so `status` answered for a root no session had opened); as given when it cannot be resolved.
fn root_arg(project: &str) -> String {
    std::fs::canonicalize(project).map_or_else(|_| project.to_string(), |p| p.to_string_lossy().into_owned())
}

/// `stop --project P [--force]`: `daemon.shutdown{user}` and wait for the connection to close.
pub fn stop(env: &Env, project: &str, force: bool) -> Out {
    let (mut c, socket) = match connect(env, project) {
        Ok(x) => x,
        Err(o) => return o,
    };
    match c.call::<methods::DaemonShutdown>(&methods::ShutdownParams { reason: ShutdownReason::User, force }) {
        Ok(()) => {
            let closed = c.wait_closed(Duration::from_secs(10));
            (json!({"ok": true, "stopped": closed, "socket": socket}).to_string(), 0)
        }
        // The daemon went away before its acknowledgement arrived: stopped all the same.
        Err(crate::server::client::ClientError::Closed) => {
            (json!({"ok": true, "stopped": true, "socket": socket}).to_string(), 0)
        }
        Err(e) => error(EnsureCode::Unknown, format!("daemon.shutdown: {e}")),
    }
}

/// `status --project P`: the daemon's `status` for the root.
pub fn status(env: &Env, project: &str) -> Out {
    let (mut c, socket) = match connect(env, project) {
        Ok(x) => x,
        Err(o) => return o,
    };
    match c.call::<methods::Status>(&methods::RootRef { root: root_arg(project) }) {
        Ok(st) => (json!({"ok": true, "running": true, "socket": socket, "status": st}).to_string(), 0),
        Err(e) => error(EnsureCode::Unknown, format!("status: {e}")),
    }
}

/// `index --project P`: `sync.start{Reindex{All}}`.
pub fn index(env: &Env, project: &str) -> Out {
    let (mut c, _) = match connect(env, project) {
        Ok(x) => x,
        Err(o) => return o,
    };
    let p = methods::SyncStartParams {
        root: root_arg(project),
        mode: gd_proto::SyncMode::Reindex { scope: gd_proto::ReindexScope::All },
        interactive: true,
    };
    match c.call::<methods::SyncStart>(&p) {
        Ok(job) => (json!({"ok": true, "job": job}).to_string(), 0),
        Err(e) => error(EnsureCode::Unknown, format!("sync.start: {e}")),
    }
}

/// `print-meta`: version, build id, protocol, index format.
pub fn print_meta() -> Out {
    (
        json!({
            "ok": true,
            "version": config::VERSION,
            "build_id": config::BUILD_ID,
            "proto": PROTO,
            "index_format": config::INDEX_FORMAT,
        })
        .to_string(),
        0,
    )
}

/// `install-gopackagesdriver`: one JSON line `{"ok":…,"state":…,"path":…}`.
pub fn install_go_shim(env: &Env, bin_dir: Option<&str>) -> Out {
    use crate::go_shim::{self, ShimState};
    let st = match bin_dir {
        Some(d) => match go_shim::install_into(std::path::Path::new(d)) {
            Ok(p) => ShimState::Installed(p),
            Err(e) => ShimState::Failed(e),
        },
        None => {
            go_shim::ensure(&go_shim::search_dirs(&env.path, &env.home), go_shim::default_dir(&env.home).as_deref())
        }
    };
    let (ok, path) = match &st {
        ShimState::Current(p) | ShimState::Installed(p) | ShimState::Updated(p) => (true, p.display().to_string()),
        ShimState::Foreign(p) => (false, p.display().to_string()),
        ShimState::Failed(_) => (false, String::new()),
    };
    let line = serde_json::json!({"ok": ok, "state": st.line(), "path": path}).to_string();
    (line, if ok { 0 } else { 3 })
}

/// `--version` / `-V`: `gleisdreieckd <version> (build <id>, proto <major>.<minor>, index format <n>)`.
pub fn version_line() -> String {
    format!(
        "gleisdreieckd {} (build {}, proto {}.{}, index format {})",
        config::VERSION,
        config::BUILD_ID,
        PROTO.major,
        PROTO.minor,
        config::INDEX_FORMAT
    )
}

/// A parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// `ensure`.
    Ensure(super::ensure::EnsureArgs),
    /// `serve`.
    Serve(super::serve::ServeArgs),
    /// `stop --project P [--force]`.
    Stop {
        /// Project root.
        project: String,
        /// Also with running jobs.
        force: bool,
    },
    /// `status --project P`.
    Status {
        /// Project root.
        project: String,
    },
    /// `index --project P`.
    Index {
        /// Project root.
        project: String,
    },
    /// `print-meta`.
    PrintMeta,
    /// `install-gopackagesdriver [--bin-dir D]`: installs or refreshes the global gopls shim
    /// ([`crate::go_shim`]); without `--bin-dir` where the language servers find it (`~/.local/bin` when none).
    InstallGoShim {
        /// Install directory.
        bin_dir: Option<String>,
    },
    /// `self-update --to V [--check] [--allow-downgrade]` (0.2.2, stable CLI; [`super::selfupdate`]).
    SelfUpdate(super::selfupdate::Args),
    /// `--version` / `-V` (exit 0).
    Version,
    /// Usage error (exit 2).
    Usage(String),
}

/// Usage text.
pub const USAGE: &str =
    "usage: gleisdreieckd <ensure|serve|stop|status|print-meta|index|install-gopackagesdriver|self-update> [options]
       gleisdreieckd --version
  ensure --project <root> [--proto <major>] [--client <c>] [--deadline-ms <ms>] [--json] [--force]
  serve  --workspace <dir> [--alias <root>]... [--idle-exit <min>] [--trust] [--foreground]
  stop   --project <root> [--force]
  status --project <root>
  index  --project <root>
  install-gopackagesdriver [--bin-dir <dir>]
  self-update --to <version> [--check] [--allow-downgrade]";

/// Parses the arguments after the program name. Unknown `--flags` are ignored (the `ensure` argv is part of the
/// frozen bootstrap subset and newer plugins may add flags, §4.11); `--flag=value` and `--flag value` both work.
pub fn parse(args: &[String]) -> Cmd {
    let Some(sub) = args.first() else { return Cmd::Usage(USAGE.into()) };
    if sub == "--version" || sub == "-V" {
        return Cmd::Version;
    }
    let mut vals: Vec<(String, Option<String>)> = Vec::new();
    const VALUED: &[&str] =
        &["project", "proto", "client", "deadline-ms", "workspace", "alias", "lock-fd", "idle-exit", "bin-dir", "to"];
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let Some(body) = a.strip_prefix("--") else { continue };
        match body.split_once('=') {
            Some((k, v)) => vals.push((k.to_string(), Some(v.to_string()))),
            None if VALUED.contains(&body) => vals.push((body.to_string(), it.next().cloned())),
            None => vals.push((body.to_string(), None)),
        }
    }
    let get = |k: &str| vals.iter().rev().find(|(n, _)| n == k).and_then(|(_, v)| v.clone());
    let has = |k: &str| vals.iter().any(|(n, _)| n == k);
    let all = |k: &str| vals.iter().filter(|(n, _)| n == k).filter_map(|(_, v)| v.clone()).collect::<Vec<_>>();
    let project = || get("project").filter(|p| !p.is_empty());
    match sub.as_str() {
        "ensure" => Cmd::Ensure(super::ensure::EnsureArgs {
            project: get("project").unwrap_or_default(),
            proto: get("proto").and_then(|v| v.parse().ok()),
            client: get("client").unwrap_or_default(),
            deadline_ms: get("deadline-ms").and_then(|v| v.parse().ok()).unwrap_or(0),
            force: has("force"),
        }),
        "serve" => {
            let Some(workspace) = get("workspace").or_else(|| get("project")) else {
                return Cmd::Usage(format!("serve needs --workspace\n{USAGE}"));
            };
            let lock_fd = match get("lock-fd").map(|v| v.parse::<i32>()) {
                Some(Ok(fd)) => Some(fd),
                Some(Err(_)) => return Cmd::Usage("--lock-fd needs a number".into()),
                None => None,
            };
            let idle_exit_min = match get("idle-exit").map(|v| v.parse::<u32>()) {
                Some(Ok(m)) => Some(m),
                Some(Err(_)) => return Cmd::Usage("--idle-exit needs minutes".into()),
                None => None,
            };
            Cmd::Serve(super::serve::ServeArgs {
                workspace,
                aliases: all("alias"),
                from_ensure: has("from-ensure"),
                lock_fd,
                from_upgrade: has("from-upgrade"),
                foreground: has("foreground"),
                idle_exit_min,
                trust: has("trust"),
            })
        }
        "stop" | "status" | "index" => {
            let Some(project) = project().or_else(|| get("workspace")) else {
                return Cmd::Usage(format!("{sub} needs --project\n{USAGE}"));
            };
            match sub.as_str() {
                "stop" => Cmd::Stop { project, force: has("force") },
                "status" => Cmd::Status { project },
                _ => Cmd::Index { project },
            }
        }
        "print-meta" => Cmd::PrintMeta,
        "install-gopackagesdriver" => Cmd::InstallGoShim { bin_dir: get("bin-dir").filter(|d| !d.is_empty()) },
        "self-update" => match get("to").filter(|t| !t.is_empty()) {
            Some(to) => Cmd::SelfUpdate(super::selfupdate::Args {
                to,
                check: has("check"),
                allow_downgrade: has("allow-downgrade"),
            }),
            None => Cmd::Usage(format!("self-update needs --to <version>\n{USAGE}")),
        },
        other => Cmd::Usage(format!("unknown subcommand {other:?}\n{USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// Post-release: `gleisdreieckd --version` printed the usage and a `bad_args` line (exit 2).
    #[test]
    fn version_flag_parses() {
        for flag in ["--version", "-V"] {
            assert_eq!(parse(&s(&[flag])), Cmd::Version, "{flag}");
            assert_eq!(parse(&s(&[flag, "--project", "/p"])), Cmd::Version, "{flag} with more arguments");
        }
        // Only as the first argument: a subcommand's unknown flags stay ignored (frozen `ensure` argv, §4.11).
        assert!(matches!(parse(&s(&["ensure", "--project", "/p", "--version"])), Cmd::Ensure(_)));
        let line = version_line();
        assert!(line.starts_with(&format!("gleisdreieckd {} (build ", config::VERSION)), "{line}");
        assert!(line.contains(&format!("proto {}.{}", PROTO.major, PROTO.minor)), "{line}");
        assert!(USAGE.contains("--version"));
    }

    #[test]
    fn self_update_parses() {
        assert_eq!(
            parse(&s(&["self-update", "--to", "0.2.2", "--check"])),
            Cmd::SelfUpdate(crate::lifecycle::selfupdate::Args {
                to: "0.2.2".into(),
                check: true,
                allow_downgrade: false
            })
        );
        assert!(matches!(parse(&s(&["self-update"])), Cmd::Usage(_)));
        assert!(matches!(
            parse(&s(&["self-update", "--to=0.1.0", "--allow-downgrade"])),
            Cmd::SelfUpdate(a) if a.allow_downgrade && a.to == "0.1.0"
        ));
    }

    #[test]
    fn frozen_ensure_argv_parses() {
        let argv = gd_proto::ensure::argv("/src/mono x", 0, "openidea/0.1.0", 3000);
        match parse(&argv) {
            Cmd::Ensure(a) => {
                assert_eq!(a.project, "/src/mono x");
                assert_eq!(a.proto, Some(0));
                assert_eq!(a.client, "openidea/0.1.0");
                assert_eq!(a.deadline_ms, 3000);
                assert!(!a.force);
            }
            other => panic!("{other:?}"),
        }
        // Unknown flags (with or without values) are ignored.
        match parse(&s(&["ensure", "--future=1", "--project=/p", "--newflag", "--force"])) {
            Cmd::Ensure(a) => {
                assert_eq!(a.project, "/p");
                assert!(a.force);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn root_arg_is_canonical() {
        let d = std::env::temp_dir().join(format!("gdd-cli-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("real")).unwrap();
        let d = std::fs::canonicalize(&d).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("link")).unwrap();
        let real = d.join("real").display().to_string();
        assert_eq!(root_arg(&d.join("link").display().to_string()), real);
        assert_eq!(root_arg(&format!("{}/../real", d.join("link").display())), real);
        assert_eq!(root_arg("/no/such/dir"), "/no/such/dir");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn serve_and_others() {
        let c = parse(&s(&[
            "serve",
            "--workspace",
            "/w",
            "--alias",
            "/a",
            "--alias=/b",
            "--from-ensure",
            "--lock-fd",
            "3",
            "--idle-exit",
            "0",
            "--trust",
        ]));
        assert_eq!(
            c,
            Cmd::Serve(crate::lifecycle::serve::ServeArgs {
                workspace: "/w".into(),
                aliases: s(&["/a", "/b"]),
                from_ensure: true,
                lock_fd: Some(3),
                from_upgrade: false,
                foreground: false,
                idle_exit_min: Some(0),
                trust: true,
            })
        );
        assert!(matches!(parse(&s(&["serve"])), Cmd::Usage(_)));
        assert!(matches!(parse(&s(&["serve", "--workspace", "/w", "--lock-fd", "x"])), Cmd::Usage(_)));
        assert_eq!(parse(&s(&["stop", "--project", "/p", "--force"])), Cmd::Stop { project: "/p".into(), force: true });
        assert_eq!(parse(&s(&["status", "--project", "/p"])), Cmd::Status { project: "/p".into() });
        assert_eq!(parse(&s(&["index", "--workspace", "/p"])), Cmd::Index { project: "/p".into() });
        assert_eq!(parse(&s(&["print-meta"])), Cmd::PrintMeta);
        assert!(matches!(parse(&s(&["stop"])), Cmd::Usage(_)));
        assert!(matches!(parse(&s(&["bogus"])), Cmd::Usage(_)));
        assert!(matches!(parse(&[]), Cmd::Usage(_)));
    }
}
