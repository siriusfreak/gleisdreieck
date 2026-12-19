//! Daemon mode client (docs/DESIGN-v3-daemon.md §6, §7.2–7.4). **Owner: WP25** (`plugin/src/daemon/**`).
//!
//! | Module | Content |
//! |---|---|
//! | [`sys`] | host seams: `ipc.connect`, `process.start` (`ensure`), clocks (tests replace them) |
//! | [`conn`] | `DaemonConn`: frames, credit + send queue, the only `read`/`write` call sites, `IpcBudget`, dead connections |
//! | [`client`] | `Client`: typed `send`/`call`/`collect`, pending map, reply stash, overdue/ping health |
//! | [`bootstrap`] | per-root §7.2 state machine, `ensure` via `process.start` + `wait(0)`, backoff, resume token |
//! | [`cache`] | editor caches with per-package validity and the §6.4 async-fill `lookup` |
//! | [`events`] | `events.poll` drain, `Event → gd_engine::Effect`, `ModelWritten → meta.written` |
//! | [`remote_index`] | `RemoteIndex: gd_index::IndexQuery` |
//! | [`backend`] | `with_index(root, class, f)`: the one dispatch point between `RemoteIndex` and the fallback index |
//! | [`messages`] | §7.4 texts |
//! | [`commands`] | `daemon-*`, `enable-analysis`, `index-rebuild`, `suggest-scope` |
//!
//! The hooks below are called by the routers (`events.rs`, `commands.rs`; WP19 router edits). Each opens a
//! [`conn::meter`] entry and spends at most its §6.0 IPC budget: ticks, events and adoption ≤ 10 ms; commands ≤ 1 s.

pub mod backend;
pub mod bootstrap;
pub mod cache;
pub mod client;
pub mod commands;
pub mod conn;
pub mod events;
pub mod messages;
pub mod remote_index;
pub mod sys;
#[cfg(test)]
pub(crate) mod testkit;
pub mod update;

pub use bootstrap::RootLink;
pub use client::Client;

use crate::state::{Gleisdreieck, Mode};
use bootstrap::{EngineSetting, link, mode};
use client::{Completed, Purpose, decode_payload};
use conn::{Dead, IpcBudget, meter};
use gd_engine::{JobId, Request};
use gd_proto::methods as m;
use openidea_plugin::{Error, Invocation, host};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// Most daemon clients per instance (§3.8; the host allows 8 connections).
pub const MAX_CLIENTS: usize = 4;
/// Tick while replies are pending or credit is exhausted (§6.5).
pub const TICK_FAST_MS: u32 = 250;
/// Tick while the daemon reports busy.
pub const TICK_BUSY_MS: u32 = 500;
/// Tick for 30 s after the last busy status.
pub const TICK_SLOW_MS: u32 = 2000;
/// How long after the last busy status the slow tick continues.
pub const AFTER_BUSY_MS: u64 = 30_000;
/// Wait for a just-sent `events.poll` within a tick ("reads of 0–2 ms"; none under IPC pressure).
pub const POLL_WAIT_MS: u32 = 2;
/// Under IPC pressure a tick probes for EOF (a read with a real timeout) only when a request is at least this old.
pub const EOF_PROBE_AFTER_MS: u64 = 250;
/// `files.changed` bursts above this become `reconcile` (§5.5.1).
pub const RECONCILE_PATHS: usize = 2000;
/// Bytes of one `files.changed` request (§4.6).
pub const FILES_CHUNK_BYTES: usize = 4096 - 256;

/// A root routed to a daemon client (for editor worlds, which have no access to the plugin state).
#[derive(Clone, Debug)]
pub struct Route {
    /// The client.
    pub client: Client,
    /// The project root.
    pub root: String,
    /// The workspace root (the project root minus the daemon's `workspace_rel`).
    pub ws_root: String,
}

thread_local! {
    static ROUTES: RefCell<BTreeMap<String, Route>> = const { RefCell::new(BTreeMap::new()) };
}

/// The workspace root of `root` per the daemon (`RootState.workspace_rel` is the root's path below it).
pub fn ws_root_of(root: &str, state: Option<&gd_proto::RootState>, client: &Client) -> String {
    let rel = state.map(|s| s.workspace_rel.trim_matches('/').to_string()).unwrap_or_default();
    if !rel.is_empty()
        && let Some(ws) = root.strip_suffix(&rel).map(|w| w.trim_end_matches('/'))
    {
        return if ws.is_empty() { "/".into() } else { ws.to_string() };
    }
    if rel.is_empty() {
        return root.to_string();
    }
    client.with(|c| c.hello.as_ref().map(|h| h.daemon.workspace.clone())).unwrap_or_else(|| root.to_string())
}

/// Routes `root` to `client` (index reads of editor worlds go there).
pub fn register_route(root: &str, client: &Client) {
    ROUTES.with(|r| {
        let ws = r.borrow().get(root).map(|x| x.ws_root.clone());
        let ws = ws.unwrap_or_else(|| root.to_string());
        r.borrow_mut().insert(root.to_string(), Route { client: client.clone(), root: root.to_string(), ws_root: ws });
    });
}

fn set_route_ws(root: &str, ws: String) {
    ROUTES.with(|r| {
        if let Some(x) = r.borrow_mut().get_mut(root) {
            x.ws_root = ws;
        }
    });
}

/// Removes the route of `root`.
pub fn unregister_route(root: &str) {
    ROUTES.with(|r| r.borrow_mut().remove(root));
}

/// The route of a daemon-mode root.
pub fn route_for(root: &str) -> Option<Route> {
    ROUTES.with(|r| r.borrow().get(root).cloned())
}

/// Whether `root` is served by the daemon (index reads, jobs and file changes are routed there): `Mode::Daemon`,
/// or a root whose local engine was closed for the daemon (reconnecting, `engine = daemon`).
pub fn is_daemon(p: &Gleisdreieck, root: &str) -> bool {
    p.roots.get(root).is_some_and(|u| {
        u.mode == Mode::Daemon
            || (!matches!(u.mode, Mode::Fallback(_)) && u.daemon.as_ref().is_some_and(|l| l.local_closed))
    })
}

/// Arms `root`'s tick: through the router when the call is bound to its window, else directly (§6.5).
pub fn want_tick(p: &mut Gleisdreieck, root: &str, ctx: &Invocation, ms: u32) {
    if crate::effects::window_root(ctx).as_deref() == Some(root) {
        crate::events::arm_tick(p, root, ms);
    } else {
        let _ = host::schedule(&crate::events::tick_timer(root), ms.max(crate::events::MIN_TIMER_MS));
    }
}

/// Status tooltip line of `root` (§7.4).
pub fn engine_tooltip(p: &Gleisdreieck, root: &str) -> String {
    match mode(p, root) {
        Mode::Fallback(r) => messages::engine_line_fallback(&r),
        _ => {
            let l = p.roots.get(root).and_then(|u| u.daemon.as_ref());
            let (version, pid) = l
                .and_then(|l| l.client.as_ref())
                .and_then(|c| c.with(|c| c.hello.as_ref().map(|h| (h.daemon.version.clone(), h.daemon.pid))))
                .unwrap_or_default();
            let st = l.and_then(|l| l.state.as_ref());
            let targets = st.map_or(0, |s| s.status.index.targets);
            let generation = st.map_or(0, |s| s.generation);
            let mut line = messages::engine_line_daemon(&version, pid, targets, generation);
            if let Some(b) = st.and_then(|s| s.bazel.as_ref()) {
                line.push_str(&format!("\nBazel: {}", b.path));
            }
            line
        }
    }
}

/// The status-menu entries of daemon mode (§9.4: "Engine: …" and "Restart daemon"), for `ui::status::bazel_menu`
/// to append (an integrator edit; the menu is not WP25's file).
pub fn status_menu(p: &Gleisdreieck, root: &str) -> Vec<openidea_plugin::StatusMenuEntry> {
    use openidea_plugin::StatusMenuEntry as E;
    let Some(u) = p.roots.get(root) else { return Vec::new() };
    let engine = engine_tooltip(p, root);
    let first = engine.lines().next().unwrap_or_default().to_string();
    let mut m = vec![E::Separator, E::Header(first)];
    match &u.mode {
        Mode::Daemon | Mode::Reconnecting { .. } | Mode::Ensuring { .. } => {
            m.push(E::action("Daemon status", messages::cmd::STATUS));
            m.push(E::action("Restart daemon", messages::cmd::RESTART));
            m.push(E::action("Show daemon log", messages::cmd::LOG));
        }
        Mode::Fallback(crate::state::FallbackReason::Forced) | Mode::Probing => {}
        Mode::Fallback(_) => m.push(E::action("Connect to daemon", messages::cmd::CONNECT)),
    }
    m
}

// ------------------------------------------------------------------------------------------------------ hooks

/// `activate()`: roots that were in daemon mode when the previous instance went away get their tick re-armed at
/// 250 ms, so a rebuilt instance reconnects (`hello{resume}`) without waiting for a user command (F-m1).
pub fn on_activate(p: &mut Gleisdreieck) {
    let _m = meter::enter("activate");
    let now = sys::now_ms();
    // Only roots that are still open (a project closed while no instance ran must not keep a daemon session).
    let open: Vec<String> = host::projects()
        .unwrap_or_default()
        .iter()
        .filter_map(|pr| pr.root().ok())
        .map(|r| crate::run::norm_root(&r))
        .collect();
    for root in bootstrap::persisted_roots().into_iter().filter(|r| open.contains(r)).take(MAX_CLIENTS * 2) {
        let ui = p.roots.entry(root.clone()).or_default();
        if ui.daemon.is_some() {
            continue;
        }
        ui.mode = Mode::Reconnecting { attempt: 0, next_ms: now };
        let l = ui.daemon.get_or_insert_with(RootLink::default);
        l.next_ms = now;
        let _ = host::schedule(&crate::events::tick_timer(&root), TICK_FAST_MS);
    }
}

/// First call from `root`'s window (after the local `open_project`): the §7.2 selection.
pub fn on_adopt(p: &mut Gleisdreieck, root: &str, ctx: &Invocation) {
    let _m = meter::enter("adopt");
    let mut budget = IpcBudget::tick();
    let v3 = bootstrap::read_v3_settings();
    link(p, root).v3 = v3;
    let has_client = link(p, root).client.is_some();
    if has_client {
        // Reconnected from `activate` before adoption: send the window's settings. The local engine the router just
        // opened stands aside (connected or still connecting, gate G2-1).
        if !matches!(mode(p, root), Mode::Fallback(_)) {
            bootstrap::close_local(p, root, ctx);
        }
        send_root_update(p, root, &mut budget);
    } else {
        bootstrap::select(p, root, ctx, &mut budget);
    }
    pump(p, root, ctx, &mut budget, 0);
    if !matches!(mode(p, root), Mode::Fallback(_)) {
        list_warm_roots(p);
        want_tick(p, root, ctx, TICK_FAST_MS);
    }
}

/// The warm-up's first step lists the open Bazel projects (`events::on_warm_timer`) and would queue this root again
/// when adoption ran before it (gate G2-1: 150–400 ms of BUILD-index globs right after the switch). Adoption lists them
/// in its place, without the roots whose local engine stands aside for the daemon.
fn list_warm_roots(p: &mut Gleisdreieck) {
    if p.warm.started {
        return;
    }
    p.warm.started = true;
    let roots: Vec<String> = host::projects()
        .unwrap_or_default()
        .iter()
        .filter_map(|pr| pr.root().ok())
        .map(|r| crate::run::norm_root(&r))
        .collect();
    for r in roots {
        if crate::events::is_bazel_root(p, &r) && !bootstrap::defers_local_warm(p, &r) && !p.warm.roots.contains(&r) {
            p.warm.roots.push(r);
        }
    }
}

/// Sends `root.update` with the current settings and project-view override now (a command's budget), when a daemon
/// serves `root`; `false` otherwise. The daemon handles requests of a connection in order, so a job submitted next
/// already sees the update.
pub fn push_root_update(p: &mut Gleisdreieck, root: &str) -> bool {
    if !is_daemon(p, root) || link(p, root).client.is_none() {
        return false;
    }
    let mut budget = IpcBudget::command();
    send_root_update(p, root, &mut budget);
    if let Some(c) = link(p, root).client.clone() {
        c.with(|c| c.flush(&mut budget));
    }
    true
}

fn send_root_update(p: &mut Gleisdreieck, root: &str, budget: &mut IpcBudget) {
    let Some(client) = link(p, root).client.clone() else { return };
    let params = bootstrap::root_open_params(p, root);
    let _ = client.with(|c| c.send::<m::RootUpdate>(&params, Purpose::RootOpen(root.to_string()), budget));
}

/// The fallback reason of a `Version` error: the daemon's build (= version in releases) from its text (0.2.2: the
/// status said "incompatible gleisdreieck-daemon ?").
fn incompatible_of(msg: &str) -> crate::state::FallbackReason {
    let daemon = update::daemon_build_of(msg).unwrap_or_else(|| "?".into());
    let side = if update::daemon_older(&daemon, update::PLUGIN_VERSION) == Some(false) {
        crate::state::UpdateSide::Plugin
    } else {
        crate::state::UpdateSide::Daemon
    };
    crate::state::FallbackReason::Incompatible { daemon, side }
}

/// Root tick (§6.5): poll `ensure`, (re)connect with backoff, collect replies, drain events — ≤ 10 ms IPC wait.
/// Returns the delay of the next tick the daemon client needs.
pub fn on_tick(p: &mut Gleisdreieck, root: &str, ctx: &Invocation) -> Option<u32> {
    let _m = meter::enter("tick");
    p.roots.get(root)?.daemon.as_ref()?;
    // At most one deferred host storage write per tick (5–60 ms each; see `bootstrap::flush_stores`).
    {
        let _s = crate::prof::span("d.flush_stores");
        bootstrap::flush_stores(false);
    }
    let mut budget = IpcBudget::tick();
    let now = sys::now_ms();
    match mode(p, root) {
        Mode::Fallback(reason) => {
            // 0.2.2: a running self-update; after it, Incompatible roots are re-probed every 20 s for 5 min.
            update::tick(p);
            let after_update =
                matches!(reason, crate::state::FallbackReason::Incompatible { .. }) && update::reconnect_due(p, now);
            let l = link(p, root);
            let reprobe = after_update
                || !l.stopped
                    && now.saturating_sub(l.last_reprobe_ms) >= bootstrap::REPROBE_MS
                    && !matches!(
                        reason,
                        crate::state::FallbackReason::Forced
                            | crate::state::FallbackReason::Windows
                            | crate::state::FallbackReason::NoIpcGrant
                    );
            if reprobe {
                l.last_reprobe_ms = now;
                if bootstrap::try_connect(p, root, &mut budget) {
                    pump(p, root, ctx, &mut budget, 0);
                }
            }
        }
        Mode::Ensuring { since_ms } => {
            let l = link(p, root);
            if l.local_closed
                && l.client.is_none()
                && l.v3.engine == EngineSetting::Auto
                && now.saturating_sub(since_ms) >= bootstrap::LOCAL_GRACE_MS
            {
                // `ensure` keeps failing: the local engine serves the root meanwhile (closed again on connect).
                bootstrap::open_local(p, root, ctx);
                flush_queued(p, root, ctx);
            }
            tick_ensuring(p, root, ctx, &mut budget, now);
        }
        Mode::Reconnecting { .. } => {
            if link(p, root).client.is_none() && now >= link(p, root).next_ms {
                if bootstrap::try_connect(p, root, &mut budget) {
                    let l = link(p, root);
                    l.attempt = l.attempt.max(1);
                } else {
                    connect_failed(p, root, ctx);
                }
            }
        }
        Mode::Probing => {
            if link(p, root).client.is_none() {
                bootstrap::select(p, root, ctx, &mut budget);
            }
        }
        Mode::Daemon => {
            if !link(p, root).queued.is_empty() {
                // Jobs a busy daemon could not take (submit_job): retried each tick.
                flush_queued(p, root, ctx);
            }
        }
    }
    pump(p, root, ctx, &mut budget, POLL_WAIT_MS);
    let next = next_delay(p, root);
    if let Some(c) = link(p, root).client.as_ref() {
        c.with(|c| {
            let now = c.conn.as_ref().map(conn::DaemonConn::now_us);
            c.tick_due_us = next.zip(now).map(|(ms, now)| now + u64::from(ms) * 1000);
        });
    }
    next
}

fn tick_ensuring(p: &mut Gleisdreieck, root: &str, ctx: &Invocation, budget: &mut IpcBudget, now: u64) {
    if link(p, root).client.is_some() {
        return; // connected after `ensure`; waiting for the handshake
    }
    match bootstrap::poll_ensure(p, root) {
        bootstrap::EnsurePoll::Running => {}
        bootstrap::EnsurePoll::Done(Some(line)) if line.ok => {
            if !bootstrap::try_connect(p, root, budget) {
                retry_ensure(p, root, now);
            }
        }
        bootstrap::EnsurePoll::Done(Some(line)) => match bootstrap::reason_of(&line) {
            Some(reason) => bootstrap::to_fallback(p, root, reason, ctx),
            None => retry_ensure(p, root, now),
        },
        bootstrap::EnsurePoll::Done(None) => retry_ensure(p, root, now),
        bootstrap::EnsurePoll::Idle => {
            if now >= link(p, root).next_ms {
                // A daemon started meanwhile (terminal `serve`, another window) is used directly.
                if bootstrap::try_connect(p, root, budget) {
                    return;
                }
                if let Err(reason) = bootstrap::start_ensure(p, root) {
                    bootstrap::to_fallback(p, root, reason, ctx);
                } else if link(p, root).start_failures > 0 {
                    retry_ensure(p, root, now);
                }
            }
        }
    }
}

fn retry_ensure(p: &mut Gleisdreieck, root: &str, now: u64) {
    let l = link(p, root);
    l.attempt += 1;
    l.next_ms = now + bootstrap::ensure_backoff(l.attempt);
}

/// A connection attempt (or the connection) of a root failed outside `Daemon` mode.
fn connect_failed(p: &mut Gleisdreieck, root: &str, ctx: &Invocation) {
    let now = sys::now_ms();
    bootstrap::drop_connection(p, root);
    match mode(p, root) {
        Mode::Daemon => bootstrap::on_dead(p, root, ctx),
        Mode::Reconnecting { .. } => {
            let l = link(p, root);
            l.attempt += 1;
            let attempt = l.attempt;
            // `ensure` after the 2nd failed reconnect (§7.2).
            if attempt > 2 && p.caps.has(bootstrap::PROCESS_GRANT) && !link(p, root).stopped {
                let l = link(p, root);
                l.next_ms = now;
                l.attempt = 0;
                p.roots.entry(root.to_string()).or_default().mode = Mode::Ensuring { since_ms: now };
            } else {
                let next = now + bootstrap::reconnect_backoff(attempt);
                link(p, root).next_ms = next;
                p.roots.entry(root.to_string()).or_default().mode = Mode::Reconnecting { attempt, next_ms: next };
            }
        }
        Mode::Ensuring { .. } => retry_ensure(p, root, now),
        Mode::Probing => {
            if p.caps.has(bootstrap::PROCESS_GRANT) {
                link(p, root).next_ms = now;
                p.roots.entry(root.to_string()).or_default().mode = Mode::Ensuring { since_ms: now };
            } else {
                bootstrap::to_fallback(p, root, crate::state::FallbackReason::NoProcessGrant, ctx);
            }
        }
        Mode::Fallback(_) => {}
    }
}

/// The next tick delay of `root` (§6.5).
pub fn next_delay(p: &Gleisdreieck, root: &str) -> Option<u32> {
    let l = p.roots.get(root)?.daemon.as_ref()?;
    let now = sys::now_ms();
    let wait = |t: u64| u32::try_from(t.saturating_sub(now)).unwrap_or(u32::MAX).clamp(TICK_FAST_MS, 60_000);
    match mode(p, root) {
        Mode::Fallback(_) => {
            let u = &p.daemon_update;
            (u.running() || now < u.reconnect_until).then_some(TICK_SLOW_MS.max(1_000))
        }
        Mode::Ensuring { .. } | Mode::Probing => Some(if l.client.is_some() { TICK_FAST_MS } else { wait(l.next_ms) }),
        Mode::Reconnecting { .. } => Some(if l.client.is_some() { TICK_FAST_MS } else { wait(l.next_ms) }),
        Mode::Daemon => {
            let (outstanding, events) = l
                .client
                .as_ref()
                .map(|c| c.with(|c| (c.has_outstanding(), c.meta.e > c.last_seen)))
                .unwrap_or((false, false));
            if outstanding || events {
                Some(TICK_FAST_MS)
            } else if l.busy {
                Some(TICK_BUSY_MS)
            } else if now.saturating_sub(l.last_busy_ms) < AFTER_BUSY_MS || bootstrap::stores_pending() {
                // Queued storage writes (the resume token) are flushed before the tick stops.
                Some(TICK_SLOW_MS)
            } else {
                None
            }
        }
    }
}

/// Roots linked to `client`.
fn roots_of(p: &Gleisdreieck, client: &Client) -> Vec<String> {
    p.roots
        .iter()
        .filter(|(_, u)| u.daemon.as_ref().and_then(|l| l.client.as_ref()).is_some_and(|c| c.same(client)))
        .map(|(r, _)| r.clone())
        .collect()
}

/// Services `root`'s client within `budget`: flush, collect, act on completed replies, poll events, check health.
pub fn pump(p: &mut Gleisdreieck, root: &str, ctx: &Invocation, budget: &mut IpcBudget, poll_wait_ms: u32) {
    let Some(client) = p.roots.get(root).and_then(|u| u.daemon.as_ref()).and_then(|l| l.client.clone()) else {
        return;
    };
    let io = crate::prof::span("d.pump.io");
    client.with(|c| {
        // Drain the send queue as far as acks arrive (each round: write ≤ credit, read the acks without waiting).
        for _ in 0..8 {
            let queued = c.conn.as_ref().map_or(0, conn::DaemonConn::queued);
            if queued == 0 || budget.exhausted() {
                break;
            }
            c.flush(budget);
            c.collect(budget, None);
        }
        c.flush(budget);
        // With replies outstanding, wait up to 5 ms: they usually arrive, and an EOF shows as an instant empty read
        // (presumed EOF, §6.0 rule 5). Idle connections are probed by the periodic `events.poll` write instead. Under
        // IPC pressure (gate G3-4) a wait holds the call queue many times longer than asked: read only what has
        // arrived, and probe for EOF only once a request has waited a whole tick (`EOF_PROBE_AFTER_MS`).
        let probe = c.pending_count() > 0 && (!c.under_pressure() || c.oldest_pending_ms() >= EOF_PROBE_AFTER_MS);
        let wait = if probe { conn::EOF_PROBE_TIMEOUT_MS } else { 0 };
        c.collect_with(budget, None, wait);
    });
    drop(io);
    handle_completed(p, &client, ctx, budget);
    // Events (§6.5): poll when a reply header announced newer events.
    let poll = client.with(|c| c.should_poll());
    if poll {
        let sent = client.with(|c| {
            let params = gd_proto::EventsPoll { after: c.last_seen, wait_ms: 0, max_bytes: events::POLL_MAX_BYTES };
            c.send::<m::EventsPollM>(&params, Purpose::Poll, budget).is_ok()
        });
        // Under IPC pressure the page is read by the next tick: a read right after the request finds nothing yet and
        // costs a host wake-up (gate G3-4).
        if sent && !client.with(|c| c.under_pressure()) {
            client.with(|c| c.collect_with(budget, None, poll_wait_ms));
            handle_completed(p, &client, ctx, budget);
        }
    }
    // Prefetched BUILD files whose labels' packages changed are prefetched again (keeps the editor hit rate, §6.4).
    client.with(|c| {
        for path in std::mem::take(&mut c.caches.refetch) {
            cache::prefetch(c, cache::FillKey::Prefetch(path), budget);
        }
    });
    let health = crate::prof::span("d.health");
    let alive = client.with(|c| c.check_health(budget));
    drop(health);
    let hello_late = client.with(|c| !c.ready())
        && link(p, root).client.as_ref().is_some_and(|c| c.same(&client))
        && sys::now_ms().saturating_sub(link(p, root).connected_ms) > bootstrap::HELLO_TIMEOUT_MS;
    if !alive || hello_late {
        if hello_late {
            client.with(|c| c.disconnect(Dead::Unresponsive));
        }
        for r in roots_of(p, &client) {
            connect_failed(p, &r, ctx);
        }
    }
}

/// Acts on the replies a tick (or adoption) collected.
fn handle_completed(p: &mut Gleisdreieck, client: &Client, ctx: &Invocation, budget: &mut IpcBudget) {
    let done = client.with(client::Core::completed);
    let _s = crate::prof::span("d.handle_completed");
    for c in done {
        let Completed { purpose, payload, .. } = c;
        match purpose {
            Purpose::Hello => {
                let _s = crate::prof::span("d.hello");
                on_hello(p, client, &payload, ctx, budget)
            }
            Purpose::RootOpen(root) => {
                let _s = crate::prof::span("d.root_open");
                on_root_open(p, client, &root, &payload, ctx)
            }
            Purpose::Poll => on_poll(p, client, &payload, ctx, budget),
            Purpose::Fill(key) => {
                let _s = crate::prof::span("d.fill");
                client.with(|c| c.caches.fill(&key, &payload));
            }
            Purpose::Other(root, tag) => {
                let _s = crate::prof::span("d.other");
                on_other(p, &root, tag, &payload, ctx)
            }
            Purpose::Wait | Purpose::Discard | Purpose::Ping => {}
        }
    }
}

fn on_hello(p: &mut Gleisdreieck, client: &Client, payload: &[u8], ctx: &Invocation, budget: &mut IpcBudget) {
    let roots = roots_of(p, client);
    let reply = match decode_payload::<m::HelloM>(payload) {
        Ok((_, h)) => h,
        Err(e) => {
            let reason = match &e {
                client::CallError::Rpc(r) if r.code == gd_proto::ErrorCode::Version => incompatible_of(&r.msg),
                other => crate::state::FallbackReason::Other(format!("daemon handshake failed: {other}")),
            };
            for r in roots {
                bootstrap::to_fallback(p, &r, reason.clone(), ctx);
            }
            return;
        }
    };
    if !bootstrap::compatible(reply.proto) {
        let reason = crate::state::FallbackReason::Incompatible {
            daemon: reply.daemon.version.clone(),
            side: bootstrap::incompatible_side(Some(reply.proto)),
        };
        client.with(|c| c.disconnect(Dead::Closed));
        for r in roots {
            bootstrap::to_fallback(p, &r, reason.clone(), ctx);
        }
        return;
    }
    let key = gd_proto::paths::hash12(&reply.daemon.workspace);
    let resumed = reply.resumed;
    client.with(|c| {
        if let Some(conn) = c.conn.as_mut() {
            conn.set_max_unacked(reply.limits.max_unacked);
        }
        if !resumed {
            c.last_seen = 0;
            c.caches.evict_all(reply.generation);
        }
        c.meta.g = c.meta.g.max(reply.generation);
        c.meta.e = c.meta.e.max(reply.ev);
        c.key = key.clone();
        bootstrap::store_resume_later(
            &key,
            &gd_proto::Resume { session: reply.session, token: reply.resume_token.clone(), after: c.last_seen },
        );
        c.hello = Some(reply);
    });
    // One connection per workspace daemon: a second probe of the same daemon gives way to the first.
    if let Some(existing) = p.daemons.get(&key).cloned()
        && !existing.same(client)
        && existing.with(|c| c.ready())
    {
        for r in &roots {
            link(p, r).client = Some(existing.clone());
            link(p, r).opened = false;
            let params = bootstrap::root_open_params(p, r);
            let _ = existing.with(|c| c.send::<m::RootOpenM>(&params, Purpose::RootOpen(r.clone()), budget));
        }
        client.with(|c| c.disconnect(Dead::Closed));
        return;
    }
    if !p.daemons.contains_key(&key) && p.daemons.len() >= MAX_CLIENTS {
        client.with(|c| c.disconnect(Dead::Closed));
        for r in roots {
            bootstrap::to_fallback(
                p,
                &r,
                crate::state::FallbackReason::Other("too many Bazel workspaces open".into()),
                ctx,
            );
        }
        return;
    }
    p.daemons.insert(key, client.clone());
}

fn on_root_open(p: &mut Gleisdreieck, client: &Client, root: &str, payload: &[u8], ctx: &Invocation) {
    if !p
        .roots
        .get(root)
        .and_then(|u| u.daemon.as_ref())
        .and_then(|l| l.client.as_ref())
        .is_some_and(|c| c.same(client))
    {
        return; // the root moved on (closed, other client)
    }
    match decode_payload::<m::RootOpenM>(payload) {
        Ok((_, state)) => {
            let ws = ws_root_of(root, Some(&state), client);
            let changed = state.bazel.as_ref().filter(|b| b.changed_since_first_use).map(|b| b.path.clone());
            let l = link(p, root);
            l.opened = true;
            l.state = Some(state);
            bootstrap::to_daemon(p, root, ctx);
            set_route_ws(root, ws);
            if let Some(path) = changed
                && !link(p, root).bazel_warned
            {
                link(p, root).bazel_warned = true;
                let n = messages::bazel_changed_notice(&path);
                let bound = crate::effects::window_root(ctx).as_deref() == Some(root);
                crate::effects::notify(Some(root), bound, n.level, &n.title, &n.body, &n.actions);
            }
        }
        Err(e) => {
            use crate::state::FallbackReason as F;
            let reason = match &e {
                client::CallError::Rpc(r) if r.code == gd_proto::ErrorCode::NotFound => {
                    F::Other("the daemon serves a different workspace".into())
                }
                client::CallError::Rpc(r) if r.code == gd_proto::ErrorCode::Version => incompatible_of(&r.msg),
                client::CallError::Rpc(r)
                    if matches!(r.code, gd_proto::ErrorCode::NotReady | gd_proto::ErrorCode::Busy) =>
                {
                    // Retry on the next tick.
                    let mut budget = IpcBudget::none();
                    let params = bootstrap::root_open_params(p, root);
                    let _ = client
                        .with(|c| c.send::<m::RootOpenM>(&params, Purpose::RootOpen(root.to_string()), &mut budget));
                    return;
                }
                other => F::Other(format!("the daemon refused the project: {other}")),
            };
            bootstrap::to_fallback(p, root, reason, ctx);
        }
    }
}

fn on_poll(p: &mut Gleisdreieck, client: &Client, payload: &[u8], ctx: &Invocation, budget: &mut IpcBudget) {
    let decode = crate::prof::span("d.poll.decode");
    let Ok((_, page)) = decode_payload::<m::EventsPollM>(payload) else { return };
    let decoded = gd_proto::decode_events(&page);
    drop(decode);
    let roots: Vec<String> = roots_of(p, client).into_iter().filter(|r| link(p, r).opened).collect();
    let drained = client.with(|c| {
        if page.reset {
            c.caches.evict_all(0);
        }
        let d = events::apply_page(&mut c.caches, &decoded.frames, &roots);
        // The moved resume point is not written to host storage (gate G4-5; see `bootstrap`'s deferred storage
        // writes): the next `events.poll` acknowledges it, and only a new session changes the stored token.
        c.last_seen = c.last_seen.max(page.next).max(decoded.max_seq);
        d
    });
    let now = sys::now_ms();
    for (root, busy) in &drained.busy {
        let l = link(p, root);
        l.busy = *busy;
        if *busy {
            l.last_busy_ms = now;
        }
    }
    let _w = crate::prof::span("d.poll.written");
    let mut io = crate::hostio::SdkHostIo::new(&p.caps);
    for (root, files) in &drained.written {
        events::record_written(&mut io, root, files);
    }
    let mut by_root: BTreeMap<String, Vec<gd_engine::Effect>> = BTreeMap::new();
    for (root, e) in drained.effects {
        by_root.entry(root).or_default().push(e);
    }
    drop(_w);
    for (root, effects) in by_root {
        let _s = crate::prof::span("d.poll.effects");
        crate::effects::apply(p, &root, effects, ctx);
    }
    if drained.refetch || page.reset {
        for r in &roots {
            let _ = client.with(|c| {
                c.send::<m::Status>(&m::RootRef { root: r.clone() }, Purpose::Other(r.clone(), "status"), budget)
            });
        }
    }
    if page.more {
        // Collected on the next tick (250 ms; `has_outstanding` keeps it fast).
        client.with(|c| c.meta.e = c.meta.e.max(c.last_seen + 1));
    }
}

fn on_other(p: &mut Gleisdreieck, root: &str, tag: &str, payload: &[u8], ctx: &Invocation) {
    if let Some(err) = client::Core::rpc_error(payload) {
        if tag == "job" {
            let title = if err.code == gd_proto::ErrorCode::Denied || err.code == gd_proto::ErrorCode::Untrusted {
                "Bazel is not allowed to run"
            } else {
                "Bazel: request failed"
            };
            let actions = [gd_engine::UiAction::new("Grant access", messages::cmd::OPEN_PERMISSIONS)];
            let bound = crate::effects::window_root(ctx).as_deref() == Some(root);
            let acts: &[gd_engine::UiAction] = if title.starts_with("Bazel is not") { &actions } else { &[] };
            crate::effects::notify(Some(root), bound, gd_engine::Level::Warning, title, &err.msg, acts);
        }
        return;
    }
    if tag == "status"
        && let Ok((_, st)) = decode_payload::<m::Status>(payload)
    {
        let l = link(p, root);
        l.busy = st.busy;
        if st.busy {
            l.last_busy_ms = sys::now_ms();
        }
        if let Some(s) = l.state.as_mut() {
            s.status = st.clone();
        }
        let effects = vec![gd_engine::Effect::Status { root: root.to_string(), text: st.text, tooltip: st.tooltip }];
        crate::effects::apply(p, root, effects, ctx);
    }
}

// ------------------------------------------------------------------------------- jobs while the decision is pending

/// Whether the engine decision of `root` is pending: adoption headed for the daemon (`Probing` / `Ensuring`, the local
/// engine stands aside) and no daemon answered `root.open` yet. Jobs submitted now can run nowhere yet.
pub fn decision_pending(p: &Gleisdreieck, root: &str) -> bool {
    p.roots.get(root).is_some_and(|u| {
        matches!(u.mode, Mode::Probing | Mode::Ensuring { .. }) && u.daemon.as_ref().is_some_and(|l| l.local_closed)
    })
}

/// A job request of a command (all callers of `events::submit` are commands) while the engine decision of `root` is
/// pending (§7.2): the decision is advanced now — a command may start `ensure`, and a start error ("not found on PATH
/// when this permission was allowed", a missing or changed program) decides at once; a connection made now may finish
/// its handshake within the command's 1 s. `None` = decided: the caller submits the request as usual (to the daemon or
/// the local engine). Still pending (`ensure` running): the request is queued, the call succeeds, and the tick that
/// decides submits it ([`flush_queued`]).
pub fn submit_pending(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    req: &Request,
) -> Option<Result<Option<JobId>, Error>> {
    if !decision_pending(p, root) {
        return None;
    }
    let _m = meter::enter("submit");
    if !advance_pending(p, ctx, root) {
        return None;
    }
    let l = link(p, root);
    if matches!(req, Request::Cancel(_)) {
        // Nothing runs yet: cancelling drops what waits.
        l.queued.clear();
    } else if !l.queued.contains(req) && l.queued.len() < bootstrap::MAX_QUEUED {
        l.queued.push(req.clone());
    }
    crate::effects::show_status(
        p,
        root,
        messages::CONNECTING,
        "Starting gleisdreieck-daemon; the requested Bazel job starts as soon as the engine is chosen.",
    );
    want_tick(p, root, ctx, TICK_FAST_MS);
    Some(Ok(None))
}

/// Advances a pending engine decision of `root` within a command (≤ 1 s, like [`submit_pending`]): probes, starts
/// `ensure` without waiting for its backoff (a start error decides at once) and waits for a handshake made now.
/// Returns whether the decision is still pending (`ensure` still running).
pub fn advance_pending(p: &mut Gleisdreieck, ctx: &Invocation, root: &str) -> bool {
    if !decision_pending(p, root) {
        return false;
    }
    let mut budget = IpcBudget::command();
    if link(p, root).client.is_none() && mode(p, root) == Mode::Probing {
        bootstrap::select(p, root, ctx, &mut budget);
    }
    if link(p, root).client.is_none() && matches!(mode(p, root), Mode::Ensuring { .. }) {
        // A user command does not wait for the `ensure` backoff.
        let now = sys::now_ms();
        let l = link(p, root);
        l.next_ms = l.next_ms.min(now);
        tick_ensuring(p, root, ctx, &mut budget, now);
    }
    let mut rounds = 0;
    while rounds < 20 && !budget.exhausted() && decision_pending(p, root) && link(p, root).client.is_some() {
        pump(p, root, ctx, &mut budget, 50);
        rounds += 1;
    }
    decision_pending(p, root)
}

/// Submits the jobs queued while the decision was pending, now that `root` is decided (daemon, local engine, or the
/// local engine during the `ensure` grace period). Called from ticks: daemon requests are sent without waiting for
/// their job ids (errors arrive as replies the tick reports).
pub fn flush_queued(p: &mut Gleisdreieck, root: &str, ctx: &Invocation) {
    if decision_pending(p, root) {
        return;
    }
    let jobs = std::mem::take(&mut link(p, root).queued);
    for req in jobs {
        let r = if is_daemon(p, root) {
            submit_job(p, ctx, root, req, false)
        } else {
            crate::events::submit(p, ctx, root, req)
        };
        if let Err(e) = r {
            let bound = crate::effects::window_root(ctx).as_deref() == Some(root);
            crate::effects::notify(
                Some(root),
                bound,
                gd_engine::Level::Warning,
                "Bazel: request failed",
                &e.to_string(),
                &[],
            );
        }
    }
}

/// A job request for a daemon-mode root (only called when [`is_daemon`]; all callers are commands). The request is
/// sent at once; the job id is awaited ≤ 1 s (Job class from commands, §4.5), else the reply is handled by the tick.
pub fn submit(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, req: Request) -> Result<Option<JobId>, Error> {
    submit_job(p, ctx, root, req, true)
}

/// [`submit`]; `wait = false` (ticks): within the tick's budget, without waiting for the job id.
fn submit_job(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    root: &str,
    req: Request,
    wait: bool,
) -> Result<Option<JobId>, Error> {
    let _m = meter::enter("submit");
    let mut budget = if wait { IpcBudget::command() } else { IpcBudget::tick() };
    let Some(client) = link(p, root).client.clone().filter(|c| c.with(|c| c.ready())) else {
        return Err(Error::Failed(format!(
            "{} (Bazel jobs run in gleisdreieck-daemon)",
            client::CallError::Disconnected
        )));
    };
    let settings = crate::events::settings_of(p, root);
    let r = root.to_string();
    let tag = || if wait { Purpose::Wait } else { Purpose::Other(r.clone(), "job") };
    let retry = req.clone();
    let id = client.with(|c| -> Result<Option<u64>, client::CallError> {
        let job = |mode: gd_proto::SyncMode| m::SyncStartParams { root: r.clone(), mode, interactive: true };
        Ok(Some(match req {
            Request::QuickSync => c.send::<m::SyncStart>(&job(gd_proto::SyncMode::Quick), tag(), &mut budget)?,
            Request::Sync { build } => {
                c.send::<m::SyncStart>(&job(gd_proto::SyncMode::Full { build }), tag(), &mut budget)?
            }
            Request::SyncPatterns { patterns, .. } => {
                c.send::<m::SyncStart>(&job(gd_proto::SyncMode::Patterns { patterns }), tag(), &mut budget)?
            }
            Request::Build { patterns, title } => {
                return send_build(c, &r, patterns, title, tag(), &mut budget).map(Some);
            }
            Request::Command { args, title, channel, diagnostics } => c.send::<m::BazelCommand>(
                &m::BazelCommandParams {
                    root: r.clone(),
                    args,
                    title,
                    channel: if channel == "Bazel Build" {
                        gd_proto::Channel::BazelBuild
                    } else {
                        gd_proto::Channel::Bazel
                    },
                    diagnostics,
                },
                tag(),
                &mut budget,
            )?,
            Request::Cancel(job) => {
                c.send::<m::JobCancel>(&m::JobRef { job }, Purpose::Other(r.clone(), "job"), &mut budget)?;
                return Ok(None);
            }
            Request::WriteModel => {
                let mut files = Vec::new();
                if settings.write_eclipse {
                    files.push(gd_proto::ModelFile::Eclipse);
                }
                if settings.write_pyright {
                    files.push(gd_proto::ModelFile::Pyright);
                }
                c.send::<m::ModelWriteM>(
                    &m::ModelWriteParams { root: r.clone(), files, force: false },
                    tag(),
                    &mut budget,
                )?
            }
            Request::ApplyIdeSettings => {
                c.send::<m::ModelApplyIdeSettings>(
                    &m::RootRef { root: r.clone() },
                    Purpose::Other(r.clone(), "job"),
                    &mut budget,
                )?;
                return Ok(None);
            }
            Request::AddGitignore => {
                c.send::<m::ModelAddGitignore>(
                    &m::RootRef { root: r.clone() },
                    Purpose::Other(r.clone(), "job"),
                    &mut budget,
                )?;
                return Ok(None);
            }
        }))
    });
    let id = match id {
        Ok(Some(id)) if wait => id,
        Ok(_) => {
            want_tick(p, root, ctx, TICK_FAST_MS);
            return Ok(None);
        }
        Err(e) if client::is_transient(&e) => {
            // 0.2.1: a busy daemon is not an error the user has to act on: the job waits in the queue and the next
            // ticks send it ([`flush_queued`]).
            let l = link(p, root);
            if !l.queued.contains(&retry) && l.queued.len() < bootstrap::MAX_QUEUED {
                l.queued.push(retry);
            }
            crate::effects::show_status(
                p,
                root,
                "Bazel: daemon busy",
                "gleisdreieck-daemon has many requests in flight; the Bazel job is sent as soon as it has room.",
            );
            want_tick(p, root, ctx, TICK_FAST_MS);
            return Ok(None);
        }
        Err(e) => return Err(Error::Failed(e.to_string())),
    };
    let got = client.with(|c| {
        c.collect(&mut budget, Some(id));
        c.take::<m::SyncStart>(id)
    });
    want_tick(p, root, ctx, TICK_FAST_MS);
    match got {
        Some(Ok(job)) => Ok(Some(job)),
        Some(Err(e)) => {
            let msg = e.to_string();
            if let client::CallError::Rpc(r) = &e
                && matches!(r.code, gd_proto::ErrorCode::Denied | gd_proto::ErrorCode::Untrusted)
            {
                crate::effects::notify(
                    Some(root),
                    true,
                    gd_engine::Level::Warning,
                    "Bazel is not allowed to run",
                    &format!("{msg}."),
                    &[gd_engine::UiAction::new("Grant access", messages::cmd::OPEN_PERMISSIONS)],
                );
                return Ok(None);
            }
            Err(Error::Failed(msg))
        }
        None => {
            // Not within 1 s: the job id arrives later (errors are reported by the tick).
            client.with(|c| c.abandon(id));
            Ok(None)
        }
    }
}

/// `build.start`, staged through `build.stage` chunks of ≤ 4 KiB when the patterns do not fit one request (§4.6).
fn send_build(
    c: &mut client::Core,
    root: &str,
    patterns: Vec<String>,
    title: String,
    tag: Purpose,
    budget: &mut IpcBudget,
) -> Result<u64, client::CallError> {
    let size: usize = patterns.iter().map(|p| p.len() + 3).sum();
    if patterns.len() <= 100 && size <= FILES_CHUNK_BYTES {
        return c.send::<m::BuildStart>(
            &m::BuildStartParams { root: root.to_string(), patterns, stage_id: None, title },
            tag,
            budget,
        );
    }
    let stage_id = sys::mono_us() ^ (sys::now_ms() << 20);
    for chunk in chunk_by_bytes(&patterns, FILES_CHUNK_BYTES, 3) {
        c.send::<m::BuildStage>(&m::BuildStageParams { stage_id, patterns: chunk }, Purpose::Discard, budget)?;
    }
    c.send::<m::BuildStart>(
        &m::BuildStartParams { root: root.to_string(), patterns: Vec::new(), stage_id: Some(stage_id), title },
        tag,
        budget,
    )
}

/// Splits `items` into chunks whose JSON size (item + `overhead`) stays ≤ `max` bytes (at least one item each).
pub fn chunk_by_bytes(items: &[String], max: usize, overhead: usize) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut cur = Vec::new();
    let mut size = 0;
    for it in items {
        let n = it.len() + overhead;
        if !cur.is_empty() && size + n > max {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += n;
        cur.push(it.clone());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `files-changed` of a daemon-mode root (absolute paths): `files.changed` chunks ≤ 4 KiB queued within the credit
/// (written by this and later calls as credit arrives, §4.6); bursts over 2 000 paths → `reconcile` (§5.5.1).
pub fn on_files_changed(p: &mut Gleisdreieck, root: &str, paths: &[String], ctx: &Invocation) {
    let _m = meter::enter("files_changed");
    let mut budget = IpcBudget::tick();
    let Some(client) = link(p, root).client.clone().filter(|c| c.with(|c| c.ready())) else {
        // Not connected: the daemon reconciles after the reconnect (its own stat sweep, §5.5.1). The root's tick may
        // have stopped while idle (§6.5) with the connection dying meanwhile: re-arm it so the reconnect starts.
        want_tick(p, root, ctx, TICK_FAST_MS);
        return;
    };
    let prefix =
        link(p, root).state.as_ref().map(|s| s.workspace_rel.trim_matches('/').to_string()).unwrap_or_default();
    let rel: Vec<String> = paths
        .iter()
        .filter_map(|abs| gd_core::paths::strip_root(root, abs))
        .filter(|r| !r.is_empty())
        .map(|r| if prefix.is_empty() { r.to_string() } else { format!("{prefix}/{r}") })
        .collect();
    if rel.is_empty() {
        return;
    }
    let tag = Purpose::Other(root.to_string(), "files");
    client.with(|c| {
        if rel.len() > RECONCILE_PATHS {
            let _ = c.send::<m::FilesChanged>(
                &m::FilesChangedParams { root: root.to_string(), changes: Vec::new(), more: false, reconcile: true },
                tag.clone(),
                &mut budget,
            );
            return;
        }
        let chunks = chunk_by_bytes(&rel, FILES_CHUNK_BYTES, 32);
        let n = chunks.len();
        for (i, chunk) in chunks.into_iter().enumerate() {
            let changes = chunk
                .into_iter()
                .map(|path| gd_proto::FileChange { path, kind: gd_proto::ChangeKind::Modified })
                .collect();
            let params = m::FilesChangedParams { root: root.to_string(), changes, more: i + 1 < n, reconcile: false };
            if c.send::<m::FilesChanged>(&params, tag.clone(), &mut budget).is_err() {
                break;
            }
        }
    });
    want_tick(p, root, ctx, TICK_FAST_MS);
}

/// `ProjectClosed(root)`: `root.close`, drop the root's link (and the client when no root uses it).
pub fn on_project_closed(p: &mut Gleisdreieck, root: &str) {
    let _m = meter::enter("project_closed");
    bootstrap::flush_stores(true);
    let mut budget = IpcBudget::tick();
    if let Some(client) = p.roots.get(root).and_then(|u| u.daemon.as_ref()).and_then(|l| l.client.clone()) {
        client.with(|c| {
            let _ = c.send::<m::RootClose>(&m::RootRef { root: root.to_string() }, Purpose::Discard, &mut budget);
            c.flush(&mut budget);
        });
    }
    bootstrap::drop_connection(p, root);
    unregister_route(root);
    if let Some(u) = p.roots.get_mut(root) {
        u.daemon = None;
    }
}

/// `settings-changed` of an adopted root (`keys` as sent by the host; empty = unknown): `root.update` in daemon mode,
/// re-selection when `engine` changed (§7.2).
pub fn on_settings_changed(p: &mut Gleisdreieck, root: &str, keys: &[String], ctx: &Invocation) {
    let _m = meter::enter("settings_changed");
    let mut budget = IpcBudget::tick();
    let fresh = bootstrap::read_v3_settings();
    let old = std::mem::replace(&mut link(p, root).v3, fresh.clone());
    if old.engine != fresh.engine {
        if fresh.engine == EngineSetting::InIde {
            bootstrap::to_fallback(p, root, crate::state::FallbackReason::Forced, ctx);
        } else {
            if fresh.engine == EngineSetting::Daemon || !matches!(mode(p, root), Mode::Daemon) {
                bootstrap::drop_connection(p, root);
                if matches!(mode(p, root), Mode::Fallback(_)) {
                    p.roots.entry(root.to_string()).or_default().mode = Mode::Probing;
                }
                bootstrap::select(p, root, ctx, &mut budget);
            }
            want_tick(p, root, ctx, TICK_FAST_MS);
        }
        return;
    }
    let _ = keys;
    if mode(p, root) == Mode::Daemon {
        send_root_update(p, root, &mut budget);
        want_tick(p, root, ctx, TICK_FAST_MS);
    } else if matches!(mode(p, root), Mode::Fallback(_)) && !link(p, root).stopped {
        // §7.2: a settings change re-probes.
        if bootstrap::try_connect(p, root, &mut budget) {
            p.roots.entry(root.to_string()).or_default().mode = Mode::Probing;
            want_tick(p, root, ctx, TICK_FAST_MS);
        }
    }
}

#[cfg(test)]
mod tests;
