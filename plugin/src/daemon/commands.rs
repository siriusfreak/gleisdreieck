//! Daemon commands (docs/DESIGN-v3-daemon.md §9.4): `daemon-status`, `daemon-connect`, `daemon-restart`,
//! `daemon-stop`, `daemon-log`, `enable-analysis`, `index-rebuild`, `suggest-scope`, plus the §7.4 action commands
//! `daemon-install-help` and `daemon-keep-in-ide`. User commands may wait ≤ 1 s for IPC (§6.0 rule 1).

use super::bootstrap::{self, link, mode};
use super::client::Purpose;
use super::conn::{Dead, IpcBudget, meter};
use super::messages::{self, cmd};
use super::{is_daemon, pump, want_tick};
use crate::state::{Gleisdreieck, Mode};
use gd_proto::methods as m;
use openidea_plugin::{Error, Invocation, host};

/// The Bazel output channel.
const CHANNEL: &str = "Bazel";
/// Bytes of `daemon.log` per `daemon-log` (paging continues with the next invocation, §4.5).
pub const LOG_PAGE: u32 = 64 * 1024;

/// Whether `id` is a daemon command (routed here by `commands::core`), including `sync-cancel` of a daemon root.
pub fn handles(p: &Gleisdreieck, root: Option<&str>, id: &str) -> bool {
    matches!(
        id,
        cmd::STATUS
            | cmd::CONNECT
            | cmd::RESTART
            | cmd::STOP
            | cmd::LOG
            | cmd::ENABLE_ANALYSIS
            | cmd::INDEX_REBUILD
            | cmd::SUGGEST_SCOPE
            | cmd::BUILD_GENERATED
            | cmd::INSTALL_HELP
            | cmd::KEEP_IN_IDE
            | super::update::CMD_UPDATE
            | super::update::CMD_UPDATE_ALWAYS
            | super::update::CMD_COPY
            | super::update::CMD_LATER
    ) || (id == "sync-cancel" && root.is_some_and(|r| is_daemon(p, r)))
}

fn root_of(ctx: &Invocation) -> Result<String, Error> {
    crate::effects::window_root(ctx).ok_or_else(|| Error::Invalid("no Bazel project in this window".into()))
}

fn out(text: &str) {
    let _ = host::output_append(CHANNEL, text);
    let _ = host::output_reveal(CHANNEL);
}

/// Workspace-relative paths of the command's files (argument, selection or active editor).
fn ws_paths(p: &mut Gleisdreieck, root: &str, ctx: &Invocation, arg: Option<&str>) -> Vec<String> {
    let prefix =
        link(p, root).state.as_ref().map(|s| s.workspace_rel.trim_matches('/').to_string()).unwrap_or_default();
    crate::commands::arg_paths(ctx, arg)
        .iter()
        .filter_map(|abs| gd_core::paths::strip_root(root, abs).map(str::to_string))
        .map(|r| {
            if prefix.is_empty() {
                r
            } else if r.is_empty() {
                prefix.clone()
            } else {
                format!("{prefix}/{r}")
            }
        })
        .collect()
}

/// Runs daemon command `id` for the invoking window's root.
pub fn run(p: &mut Gleisdreieck, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let _m = meter::enter("command");
    match id {
        cmd::INSTALL_HELP => return host::open_url(messages::INSTALL_URL).map(|()| None),
        cmd::KEEP_IN_IDE => {
            let root = root_of(ctx)?;
            let mut io = crate::hostio::SdkHostIo::new(&p.caps);
            let mut meta =
                gd_engine::persist::Meta::load(&mut io, &root).unwrap_or_else(|| gd_engine::persist::Meta::new(&root));
            meta.onboarding.insert("daemon.keep_in_ide".into(), true);
            let _ = meta.save(&mut io);
            return Ok(None);
        }
        _ => {}
    }
    let root = root_of(ctx)?;
    if matches!(
        id,
        super::update::CMD_UPDATE
            | super::update::CMD_UPDATE_ALWAYS
            | super::update::CMD_COPY
            | super::update::CMD_LATER
    ) {
        let r = super::update::command(p, id, &root);
        // The update is polled by the root's tick (Fallback ticks while it runs).
        super::want_tick(p, &root, ctx, super::TICK_SLOW_MS);
        return r;
    }
    // 0.2.1: a command decides a pending engine choice first (it may start `ensure`), and one that only the daemon can
    // run says why there is none instead of failing with "not connected to gleisdreieck-daemon".
    if id != cmd::CONNECT && id != cmd::RESTART {
        super::advance_pending(p, ctx, &root);
    }
    if let Some(what) = daemon_only(id)
        && !connected(p, &root)
    {
        let starting = super::decision_pending(p, &root);
        let reason = match mode(p, &root) {
            Mode::Fallback(r) => Some(r),
            _ => None,
        };
        let n = messages::needs_daemon_notice(what, reason.as_ref(), starting);
        crate::effects::notify(Some(&root), true, n.level, &n.title, &n.body, &n.actions);
        return Ok(None);
    }
    let mut budget = IpcBudget::command();
    match id {
        cmd::CONNECT => connect(p, &root, ctx, &mut budget),
        cmd::RESTART => restart(p, &root, ctx, &mut budget),
        cmd::STOP => stop(p, &root, ctx, &mut budget),
        cmd::STATUS => status(p, &root, &mut budget),
        cmd::LOG => log(p, &root, &mut budget),
        cmd::ENABLE_ANALYSIS => {
            let files = ws_paths(p, &root, ctx, arg);
            if files.is_empty() {
                return Err(Error::Invalid("no file to analyse".into()));
            }
            job::<m::AnalysisEnable>(
                p,
                &root,
                ctx,
                &m::AnalysisEnableParams {
                    root: root.clone(),
                    files: files.into_iter().take(256).collect(),
                    labels: Vec::new(),
                    deps: gd_proto::DepsMode::External,
                },
                &mut budget,
            )
        }
        cmd::INDEX_REBUILD => job::<m::SyncStart>(
            p,
            &root,
            ctx,
            &m::SyncStartParams {
                root: root.clone(),
                mode: gd_proto::SyncMode::Reindex { scope: gd_proto::ReindexScope::All },
                interactive: true,
            },
            &mut budget,
        ),
        cmd::SUGGEST_SCOPE => suggest_scope(p, &root, ctx, arg, &mut budget),
        cmd::BUILD_GENERATED => {
            let labels: Vec<String> = arg
                .unwrap_or_default()
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|l| !l.is_empty())
                .take(64)
                .map(str::to_string)
                .collect();
            if labels.is_empty() {
                return Err(Error::Invalid("no target to build generated sources for".into()));
            }
            job::<m::BuildGenerated>(p, &root, ctx, &m::LabelsRootParams { root: root.clone(), labels }, &mut budget)
        }
        "sync-cancel" => cancel(p, &root, &mut budget),
        _ => Err(Error::NotFound(format!("command {id}"))),
    }
}

/// 0.2.1: a busy daemon ("too many requests in flight", a timeout of the command's 1 s while a long Bazel command
/// holds it) is not a failure: one notification says to try again, the command returns quietly.
fn busy_notice(root: &str, e: &super::client::CallError) -> bool {
    if !super::client::is_transient(e) {
        return false;
    }
    crate::effects::notify(
        Some(root),
        true,
        gd_engine::Level::Info,
        "gleisdreieck-daemon is busy",
        "It is working on a long request (a sync or a queued Bazel command) and did not answer within a second. \
         Try again in a moment; the status bar shows when it is done.",
        &[gd_engine::UiAction::new("Daemon status", cmd::STATUS)],
    );
    true
}

fn busy_or_err(root: &str, e: super::client::CallError) -> Result<Option<String>, Error> {
    if busy_notice(root, &e) { Ok(None) } else { Err(Error::Failed(e.to_string())) }
}

/// The user-facing name of a command only the daemon can run (`None`: the command works without one).
fn daemon_only(id: &str) -> Option<&'static str> {
    Some(match id {
        cmd::LOG => "Show Daemon Log",
        cmd::ENABLE_ANALYSIS => "Enable Analysis",
        cmd::INDEX_REBUILD => "Rebuild Index",
        cmd::SUGGEST_SCOPE => "Suggest Scope",
        cmd::BUILD_GENERATED => "Build generated sources",
        _ => return None,
    })
}

fn connected(p: &mut Gleisdreieck, root: &str) -> bool {
    link(p, root).client.as_ref().is_some_and(|c| c.with(|c| c.ready()))
}

fn client_of(p: &mut Gleisdreieck, root: &str) -> Result<super::Client, Error> {
    link(p, root)
        .client
        .clone()
        .filter(|c| c.with(|c| c.ready()))
        .ok_or_else(|| Error::Failed(super::client::CallError::Disconnected.to_string()))
}

/// Submits a job-class request and waits ≤ 1 s for its id.
fn job<M: gd_proto::Method<Reply = gd_proto::JobId>>(
    p: &mut Gleisdreieck,
    root: &str,
    ctx: &Invocation,
    params: &M::Params,
    budget: &mut IpcBudget,
) -> Result<Option<String>, Error> {
    let client = client_of(p, root)?;
    let r = client.with(|c| c.call::<M>(params, budget));
    want_tick(p, root, ctx, super::TICK_FAST_MS);
    match r {
        Ok(job) => Ok(Some(job.to_string())),
        Err(e) => busy_or_err(root, e),
    }
}

/// `go-configure` of a daemon-mode root (docs/DESIGN.md A22): `model.configure_go`. The daemon writes
/// `.bazelbsp/gopackagesdriver.sh` with mode 0755 and the settings, and notifies the result.
pub fn configure_go(p: &mut Gleisdreieck, ctx: &Invocation, root: &str) -> Result<Option<String>, Error> {
    use gd_engine::{Level, UiAction};
    use gd_proto::ErrorCode;
    let mut budget = IpcBudget::command();
    let client = client_of(p, root)?;
    let r = client.with(|c| c.call::<m::ModelConfigureGo>(&m::RootRef { root: root.to_string() }, &mut budget));
    want_tick(p, root, ctx, super::TICK_FAST_MS);
    let title = "Go packages driver not configured";
    match r {
        Ok(rep) => Ok(Some(rep.written.join(", "))),
        Err(super::client::CallError::Rpc(e)) => {
            let (level, body, actions) = match e.code {
                ErrorCode::UnknownMethod => (
                    Level::Warning,
                    "This gleisdreieck-daemon is older than the plugin and cannot configure Go. Update \
                     gleisdreieck-daemon to the plugin's version."
                        .to_string(),
                    vec![UiAction::new("How to install", cmd::INSTALL_HELP)],
                ),
                ErrorCode::NotReady => (Level::Info, e.msg.clone(), vec![UiAction::new("Sync", "sync")]),
                ErrorCode::Denied | ErrorCode::Untrusted => {
                    (Level::Warning, format!("{}.", e.msg), vec![UiAction::new("Grant access", cmd::OPEN_PERMISSIONS)])
                }
                _ => (Level::Info, e.msg.clone(), Vec::new()),
            };
            crate::effects::notify(Some(root), true, level, title, &body, &actions);
            Ok(None)
        }
        Err(e) => busy_or_err(root, e),
    }
}

/// `selfcheck.start` of a daemon-mode root ("Bazel: Run Self-Check"); an older daemon gets an update hint.
pub fn self_check(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    params: &m::SelfCheckParams,
) -> Result<Option<String>, Error> {
    use gd_engine::{Level, UiAction};
    let mut budget = IpcBudget::command();
    let client = client_of(p, root)?;
    let r = client.with(|c| c.call::<m::SelfCheckStart>(params, &mut budget));
    want_tick(p, root, ctx, super::TICK_FAST_MS);
    match r {
        Ok(job) => Ok(Some(job.to_string())),
        Err(super::client::CallError::Rpc(e)) => {
            let (body, actions) = match e.code {
                gd_proto::ErrorCode::UnknownMethod => (
                    "This gleisdreieck-daemon is older than the plugin and has no self-check. Update \
                     gleisdreieck-daemon to the plugin's version."
                        .to_string(),
                    vec![UiAction::new("How to install", cmd::INSTALL_HELP)],
                ),
                gd_proto::ErrorCode::Denied | gd_proto::ErrorCode::Untrusted => {
                    (format!("{}.", e.msg), vec![UiAction::new("Grant access", cmd::OPEN_PERMISSIONS)])
                }
                _ => (e.msg.clone(), Vec::new()),
            };
            crate::effects::notify(Some(root), true, Level::Warning, "Self-check not started", &body, &actions);
            Ok(None)
        }
        Err(e) => busy_or_err(root, e),
    }
}

/// `gensrc.check` of a daemon-mode root (editor budget): the labels whose generated code is not built among the
/// owners of a root-relative file and their direct dependencies; empty when the daemon cannot answer in time.
pub fn gensrc_missing(p: &mut Gleisdreieck, root: &str, rel: &str) -> Vec<String> {
    let Ok(client) = client_of(p, root) else { return Vec::new() };
    let mut budget = IpcBudget::editor();
    let params = m::RootPathParams { root: root.to_string(), path: rel.to_string() };
    client.with(|c| c.call::<m::GensrcCheck>(&params, &mut budget)).unwrap_or_default()
}

/// `model.ide_settings_preview` of a daemon-mode root (the daemon's model, which the in-IDE engine does not have).
pub fn ide_settings_preview(p: &mut Gleisdreieck, root: &str) -> Result<Option<String>, String> {
    let mut budget = IpcBudget::command();
    let client = client_of(p, root).map_err(|e| e.to_string())?;
    client
        .with(|c| c.call::<m::ModelIdeSettingsPreview>(&m::RootRef { root: root.to_string() }, &mut budget))
        .map_err(|e| e.to_string())
}

fn connect(
    p: &mut Gleisdreieck,
    root: &str,
    ctx: &Invocation,
    budget: &mut IpcBudget,
) -> Result<Option<String>, Error> {
    let not_on_path_shown = bootstrap::notice_shown(p, root, &crate::state::FallbackReason::NotOnPath);
    {
        let l = link(p, root);
        l.stopped = false;
        l.noticed = None;
        l.attempt = 0;
        l.deaths.clear();
    }
    if mode(p, root) == Mode::Daemon && link(p, root).client.as_ref().is_some_and(|c| c.with(|c| c.ready())) {
        return Ok(Some("connected".into()));
    }
    bootstrap::drop_connection(p, root);
    p.roots.entry(root.to_string()).or_default().mode = Mode::Probing;
    bootstrap::select(p, root, ctx, budget);
    if link(p, root).client.is_none() && matches!(mode(p, root), Mode::Ensuring { .. }) {
        // A command starts `ensure` at once: a start error (not installed, unpinned, changed) decides now.
        super::tick_ensuring(p, root, ctx, budget, super::sys::now_ms());
    }
    // A command may wait for the handshake (≤ 1 s): the user sees the result at once.
    let mut rounds = 0;
    while rounds < 20 && !budget.exhausted() && !matches!(mode(p, root), Mode::Daemon | Mode::Fallback(_)) {
        if link(p, root).client.is_none() {
            break;
        }
        pump(p, root, ctx, budget, 50);
        rounds += 1;
    }
    want_tick(p, root, ctx, super::TICK_FAST_MS);
    let large = p.engine.project(root).is_some_and(gd_engine::ProjectState::is_large);
    let reason = crate::state::FallbackReason::NotInstalled;
    if mode(p, root) == Mode::Fallback(reason.clone()) && messages::fallback_notice(&reason, large).is_none() {
        // The silent small-repository fallback does not answer an explicit "Connect to daemon".
        let n = messages::not_installed_notice();
        crate::effects::notify(Some(root), true, n.level, &n.title, &n.body, &n.actions);
    }
    let reason = crate::state::FallbackReason::NotOnPath;
    if mode(p, root) == Mode::Fallback(reason.clone())
        && not_on_path_shown
        && let Some(n) = messages::fallback_notice(&reason, large)
    {
        // Shown once per root by the fallback; an explicit "Connect to daemon" answers again.
        crate::effects::notify(Some(root), true, n.level, &n.title, &n.body, &n.actions);
    }
    if !matches!(mode(p, root), Mode::Fallback(_) | Mode::Daemon) {
        crate::effects::notify(
            Some(root),
            true,
            gd_engine::Level::Info,
            "Connecting to gleisdreieck-daemon",
            "The daemon is starting for this workspace; the status bar shows when it is connected.",
            &[],
        );
    }
    Ok(Some(format!("{:?}", mode(p, root))))
}

fn restart(
    p: &mut Gleisdreieck,
    root: &str,
    ctx: &Invocation,
    budget: &mut IpcBudget,
) -> Result<Option<String>, Error> {
    if let Some(client) = link(p, root).client.clone() {
        client.with(|c| {
            let _ = c.send::<m::DaemonShutdown>(
                &m::ShutdownParams { reason: gd_proto::ShutdownReason::User, force: false },
                Purpose::Discard,
                budget,
            );
            c.flush(budget);
        });
    }
    bootstrap::drop_connection(p, root);
    if !p.caps.has(bootstrap::PROCESS_GRANT) {
        return connect(p, root, ctx, budget);
    }
    let now = super::sys::now_ms();
    {
        let l = link(p, root);
        l.stopped = false;
        l.force_ensure = true;
        l.attempt = 0;
        l.deaths.clear();
        l.next_ms = now;
    }
    p.roots.entry(root.to_string()).or_default().mode = Mode::Ensuring { since_ms: now };
    if let Err(reason) = bootstrap::start_ensure(p, root) {
        bootstrap::to_fallback(p, root, reason, ctx);
    }
    crate::effects::show_status(p, root, messages::CONNECTING, "Restarting gleisdreieck-daemon");
    want_tick(p, root, ctx, super::TICK_FAST_MS);
    Ok(None)
}

fn stop(p: &mut Gleisdreieck, root: &str, ctx: &Invocation, budget: &mut IpcBudget) -> Result<Option<String>, Error> {
    let client = link(p, root).client.clone();
    link(p, root).stopped = true;
    if let Some(client) = client {
        client.with(|c| {
            let _ = c.send::<m::DaemonShutdown>(
                &m::ShutdownParams { reason: gd_proto::ShutdownReason::User, force: false },
                Purpose::Discard,
                budget,
            );
            c.flush(budget);
            c.disconnect(Dead::Closed);
        });
    }
    bootstrap::to_fallback(p, root, crate::state::FallbackReason::Other("gleisdreieck-daemon was stopped".into()), ctx);
    Ok(None)
}

/// Status details: versions, pid, index, Bazel heap (§9.4).
pub fn format_status(st: &gd_proto::WorkspaceStatus, hello: Option<&gd_proto::HelloReply>) -> String {
    let mut s = String::from("[gleisdreieck] daemon status\n");
    if let Some(h) = hello {
        s.push_str(&format!(
            "  daemon {} (build {}, pid {}, proto {}.{}), workspace {}\n  state {}\n",
            h.daemon.version,
            h.daemon.build_id,
            h.daemon.pid,
            h.proto.major,
            h.proto.minor,
            h.daemon.workspace,
            h.daemon.state_dir
        ));
    }
    s.push_str(&format!("  {} — {}\n", st.text, st.tooltip.replace('\n', " · ")));
    let i = &st.index;
    s.push_str(&format!(
        "  index gen {} (aspect gen {}): {} targets, {} packages, {} files; {} stale, {} failed packages; T1 complete: {}\n",
        i.generation,
        i.aspect_gen,
        messages::thousands(i.targets),
        messages::thousands(i.packages),
        messages::thousands(i.files),
        i.stale_packages,
        i.failed_packages,
        i.t1_complete
    ));
    let b = &st.bazel;
    s.push_str(&format!(
        "  Bazel {}: server pid {}, heap {}/{} MB{}\n",
        b.release.as_deref().unwrap_or("?"),
        b.server_pid.map_or("-".into(), |p| p.to_string()),
        b.heap_used_mb.map_or("?".into(), |v| v.to_string()),
        b.heap_max_mb.map_or("?".into(), |v| v.to_string()),
        b.qob.as_ref().map_or(String::new(), |q| format!(
            "; query server pid {}, heap {}/{} MB",
            q.server_pid.map_or("-".into(), |p| p.to_string()),
            q.heap_used_mb.map_or("?".into(), |v| v.to_string()),
            q.heap_max_mb.map_or("?".into(), |v| v.to_string())
        ))
    ));
    if let Some(j) = &st.running {
        s.push_str(&format!("  running: {} (job {})\n", j.title, j.job));
    }
    for j in &st.queued {
        s.push_str(&format!("  queued: {} (job {})\n", j.title, j.job));
    }
    s.push_str(&format!(
        "  daemon: {} MB RSS, up {} s, {} sessions\n",
        st.daemon.rss_mb, st.daemon.uptime_s, st.daemon.sessions
    ));
    s
}

fn status(p: &mut Gleisdreieck, root: &str, budget: &mut IpcBudget) -> Result<Option<String>, Error> {
    let text = match link(p, root).client.clone().filter(|c| c.with(|c| c.ready())) {
        Some(client) => {
            let r = client.with(|c| c.call::<m::Status>(&m::RootRef { root: root.to_string() }, budget));
            match r {
                Ok(st) => client.with(|c| format_status(&st, c.hello.as_ref())),
                Err(e) => format!("[gleisdreieck] daemon status: {e}\n"),
            }
        }
        None => format!("[gleisdreieck] {}\n", super::engine_tooltip(p, root)),
    };
    out(&text);
    Ok(Some(text))
}

fn log(p: &mut Gleisdreieck, root: &str, budget: &mut IpcBudget) -> Result<Option<String>, Error> {
    let client = client_of(p, root)?;
    let after = link(p, root).log_offset;
    let page = match client
        .with(|c| c.call::<m::DaemonLog>(&m::LogParams { after_offset: after, max_bytes: LOG_PAGE }, budget))
    {
        Ok(v) => v,
        Err(e) => return busy_or_err(root, e),
    };
    link(p, root).log_offset = page.next;
    out(&page.text);
    if !page.eof {
        out("[gleisdreieck] more of the daemon log: run \"Bazel: Show Daemon Log\" again\n");
    }
    Ok(None)
}

fn suggest_scope(
    p: &mut Gleisdreieck,
    root: &str,
    ctx: &Invocation,
    arg: Option<&str>,
    budget: &mut IpcBudget,
) -> Result<Option<String>, Error> {
    let client = client_of(p, root)?;
    let files = ws_paths(p, root, ctx, arg);
    let from =
        if files.is_empty() { gd_proto::ScopeFrom::WorkingSet } else { gd_proto::ScopeFrom::OpenFiles { files } };
    let s = match client
        .with(|c| c.call::<m::ScopeSuggest>(&m::ScopeSuggestParams { root: root.to_string(), from }, budget))
    {
        Ok(v) => v,
        Err(e) => return busy_or_err(root, e),
    };
    out(&format!(
        "[gleisdreieck] suggested project view (≈ {} targets, analysis closure ≈ {}):\n{}\n",
        messages::thousands(s.targets_estimate),
        messages::thousands(s.closure_estimate),
        s.view_text
    ));
    Ok(Some(s.view_text))
}

fn cancel(p: &mut Gleisdreieck, root: &str, budget: &mut IpcBudget) -> Result<Option<String>, Error> {
    let client = client_of(p, root)?;
    // 0.2.1: the command that holds the Bazel lock may not be ours (the user saw "queued behind another Bazel
    // command (pid 3561)"): name it and offer to interrupt it (SIGINT, as Ctrl-C in a terminal).
    let holder = client
        .with(|c| c.call::<m::BazelLock>(&m::RootRef { root: root.to_string() }, budget))
        .ok()
        .flatten()
        .filter(|h| !h.ours);
    if let Some(h) = holder {
        let held = h.held_ms.map(|ms| format!(", running for {}", age_text(ms))).unwrap_or_default();
        let who = if h.helper {
            "a gleisdreieck helper (the Go packages driver that gopls runs)"
        } else {
            "a Bazel command gleisdreieck-daemon did not start (a terminal, a script or another tool)"
        };
        let ok = host::confirm(
            "Interrupt the Bazel command holding the lock?",
            &format!(
                "pid {}{held}:\n{}\n\nIt is {who}. Interrupting sends it Ctrl-C (SIGINT): Bazel stops that command and \
                 keeps its server; the IDE's queued work runs next.",
                h.pid, h.command
            ),
        )?;
        if !ok {
            return Ok(None);
        }
        let mut b = IpcBudget::command();
        let params = m::BazelInterruptParams { root: root.to_string(), pid: h.pid };
        return match client.with(|c| c.call::<m::BazelInterrupt>(&params, &mut b)) {
            Ok(()) => {
                crate::effects::notify(
                    Some(root),
                    true,
                    gd_engine::Level::Info,
                    "Bazel command interrupted",
                    &format!("Sent Ctrl-C to the Bazel client pid {}; Bazel stops it within a few seconds.", h.pid),
                    &[],
                );
                Ok(Some(h.pid.to_string()))
            }
            Err(e) => busy_or_err(root, e),
        };
    }
    let jobs = match client.with(|c| c.call::<m::JobList>(&m::JobListParams { root: Some(root.to_string()) }, budget)) {
        Ok(v) => v,
        Err(e) => return busy_or_err(root, e),
    };
    let Some(job) = jobs.iter().find(|j| j.started_ms.is_some()).or(jobs.first()).map(|j| j.job) else {
        crate::effects::notify(
            Some(root),
            true,
            gd_engine::Level::Info,
            "No Bazel command is running",
            "Nothing of this project runs or waits in gleisdreieck-daemon, and no other Bazel command holds the lock.",
            &[],
        );
        return Ok(None);
    };
    client.with(|c| {
        let _ = c.send::<m::JobCancel>(&m::JobRef { job }, Purpose::Other(root.to_string(), "job"), budget);
    });
    Ok(Some(job.to_string()))
}

/// `65 000` → `1 min 5 s`.
fn age_text(ms: u64) -> String {
    let s = ms / 1000;
    if s < 120 {
        format!("{s} s")
    } else if s < 7200 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h", s / 3600)
    }
}

#[cfg(test)]
mod tests;
