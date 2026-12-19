//! Event router (docs/DESIGN.md §3.1, §3.6). The router [`route`] and the timer-id constants are FROZEN (WP0, changes
//! through the integrator); the handlers below the marker belong to 13c (activation, warm-up, adoption, per-root
//! ticks, settings, project close).
//!
//! `Timer("gd.tick.<h>"|"gd.warm")` → 13c; `Timer("gd.ra")` → `run::anything::on_timer`; `FilesChanged` →
//! `editor::on_files_changed` then 13c; `EditorFocused` → `ui::status::on_editor_focused`; `run-*` →
//! `run::launch::on_run_event`; settings-changed / ProjectClosed / project-tree-expanded → 13c.

use crate::state::Gleisdreieck;
use openidea_plugin::{Context, Error, Event, FilesChanged, Invocation};

/// Client-less warm-up timer (§3.6).
pub const WARM_TIMER: &str = "gd.warm";
/// Run Anything deferred start (§4.4.6).
pub const RA_TIMER: &str = "gd.ra";
/// Per-root engine tick: `gd.tick.<h>`, `<h>` = `gd_engine::persist::root_hash(root)` (§3.4).
pub const TICK_TIMER_PREFIX: &str = "gd.tick.";

/// Entry point of `Plugin::handle_events`.
pub fn route(p: &mut Gleisdreieck, events: &[Event], ctx: &Invocation) {
    {
        let _s = crate::prof::span("adopt_invoking");
        adopt_invoking(p, ctx);
    }
    for e in events {
        let _s = crate::prof::span(match e {
            Event::Timer(id) if id.starts_with(TICK_TIMER_PREFIX) => "ev.tick",
            Event::Timer(_) => "ev.timer",
            Event::FilesChanged(_) => "ev.files_changed",
            Event::EditorFocused(_) => "ev.editor_focused",
            Event::ProjectClosed(_) => "ev.project_closed",
            _ => "ev.other",
        });
        match e {
            Event::Timer(id) if id == WARM_TIMER => on_warm_timer(p, ctx),
            Event::Timer(id) if id == RA_TIMER => crate::run::anything::on_timer(p, ctx),
            Event::Timer(id) => {
                if let Some(h) = id.strip_prefix(TICK_TIMER_PREFIX) {
                    on_tick_timer(p, h, ctx);
                }
            }
            Event::FilesChanged(fc) => {
                crate::editor::on_files_changed(p, fc);
                on_files_changed(p, fc, ctx);
            }
            Event::EditorFocused(path) => crate::ui::status::on_editor_focused(p, path.as_deref(), ctx),
            Event::ProjectClosed(root) => on_project_closed(p, root, ctx),
            Event::Other { kind, data } => match kind.as_str() {
                "settings-changed" => on_settings_changed(p, data, ctx),
                "project-tree-expanded" => on_project_tree_expanded(p, data, ctx),
                k if k.starts_with("run-") => crate::run::launch::on_run_event(p, k, data, ctx),
                _ => {}
            },
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- 13c handlers (not frozen) ----------------------
//
// Activation (§3.6) does only subscriptions, console links and `schedule("gd.warm")`. The client-less warm-up
// preloads every Bazel root (engine meta + index, BUILD index) and the builtins in ≤ 200 ms steps. A root is
// *adopted* by the first command, event or view call from its window: its settings are read there (project-over-
// global resolution needs that window) and `Engine::open_project` runs. `gd.tick.<h>` is armed only from calls bound
// to that root's window, so every Bazel process of a root is spawned in, and bound to, its own window (§3.4).

use crate::effects::{self, window_root};
use crate::hostio::SdkHostIo;
use gd_engine::persist::root_hash;
use gd_engine::{JobId, Request, Settings};
use openidea_plugin::{ConsoleLinkRule, EventKind, LogLevel, SubscriptionOptions, host};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// Paths whose changes the plugin follows (§3.6; project-relative globs).
pub const WATCHED_GLOBS: [&str; 16] = [
    "**/BUILD",
    "**/BUILD.bazel",
    "**/*.bzl",
    "MODULE.bazel",
    "**/*.MODULE.bazel",
    "MODULE.bazel.lock",
    "WORKSPACE",
    "WORKSPACE.bazel",
    "WORKSPACE.bzlmod",
    "REPO.bazel",
    "**/*.bazelproject",
    "**/.bazelrc",
    "**/*.bazelrc",
    ".bazelversion",
    ".bazeliskrc",
    ".bazelignore",
];
/// Debounce of `files-changed` batches.
pub const FILES_CHANGED_DEBOUNCE_MS: u32 = 500;
/// Console links: Bazel labels (Appendix A). Three rules, tried in this order; a match that overlaps an earlier
/// rule's match is dropped (`src/ui/consoleRules.ts` `evaluateLinks`):
/// 1. [`REPO_MAIN_LABEL_LINK_PATTERN`]: main-repository labels with a repo prefix (`@//pkg:t`, `@@//pkg:t`) →
///    `open-label`;
/// 2. [`EXTERNAL_LABEL_LINK_PATTERN`]: labels of other repositories (`@maven//:x`, `@@rules_java+//java:y`) →
///    `copy-label`. `open-label` opens main-repository targets only, so a link there would always fail; the rule must
///    still exist, or rule 3 would link the `//…` tail as a main-repository label (the host has no lookbehind);
/// 3. [`MAIN_LABEL_LINK_PATTERN`]: bare labels (`//pkg:t`, `//:t`) → `open-label`.
///
/// One rule with an optional `(?:@@?repo)?` prefix is refused by the host (API 1.21
/// `console_rules::validate_pattern`: the optional group around `@@?…*` multiplies the backtracking estimate past
/// its limit; seen with the runtime harness, docs/runtime-harness.md).
pub const REPO_MAIN_LABEL_LINK_PATTERN: &str = r"@@?//[A-Za-z0-9_\-./+]*:[A-Za-z0-9_\-./+=,@~]+";
/// Labels of other repositories (`@repo//pkg:t`, `@@canonical+//pkg:t`; non-empty repo name).
pub const EXTERNAL_LABEL_LINK_PATTERN: &str = r"@[@A-Za-z0-9_.~+-]+//[A-Za-z0-9_\-./+]*:[A-Za-z0-9_\-./+=,@~]+";
/// Main-repository labels (`//pkg:t`, `//:t`).
pub const MAIN_LABEL_LINK_PATTERN: &str = r"//[A-Za-z0-9_\-./+]*:[A-Za-z0-9_\-./+=,@~]+";
/// The host's minimum timer delay (`schedule` refuses less; §3.6 asks for `gd.warm` "at once").
pub const MIN_TIMER_MS: u32 = 250;
/// CPU budget of one warm-up step (§3.2).
pub const WARM_SLICE_MS: u64 = 200;
/// The builtins load (≤ 150 ms native) starts only this early in a warm-up step.
const BUILTINS_START_BEFORE_MS: u64 = 50;
/// Window-bound ticks re-read a root's settings at most this often (`settings-changed` re-reads them at once).
pub const SETTINGS_REFRESH_MS: u64 = 5_000;
/// Tick period while a run of the root is live (its BEP is read every 2 s by `run::launch::poll_live`).
pub const LIVE_RUN_TICK_MS: u32 = 500;
/// Files whose presence at the project root makes it a Bazel workspace (§4.1).
pub const WORKSPACE_MARKERS: [&str; 4] = ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
/// Files suggesting the root lies inside a workspace (§4.1; confirmed by `bazel info workspace`).
pub const INSIDE_MARKERS: [&str; 3] = ["BUILD", "BUILD.bazel", ".bazelproject"];
/// Event kinds subscribed at activation (`RunOutput` only with `run.output`).
pub const SUBSCRIBED: [EventKind; 6] = [
    EventKind::EditorFocused,
    EventKind::SettingsChanged,
    EventKind::ProjectClosed,
    EventKind::RunStarted,
    EventKind::RunExited,
    EventKind::ProjectTreeExpanded,
];

/// `gd.tick.<h>` of a root.
pub fn tick_timer(root: &str) -> String {
    format!("{TICK_TIMER_PREFIX}{}", root_hash(root))
}

fn warn(msg: &str) {
    host::log(LogLevel::Warn, &format!("gleisdreieck: {msg}"));
}

/// `activate(ctx)` (no window, 5 s budget): capabilities, global settings, subscriptions, console links,
/// `schedule("gd.warm")` — nothing else (§3.6). Failures are logged: the plugin still serves editors.
pub fn activate(p: &mut Gleisdreieck, ctx: &Context) -> Result<(), Error> {
    p.caps = crate::state::CapSet::from_capabilities(&ctx.capabilities);
    crate::hostio::set_capabilities(&p.caps);
    p.global_settings = read_settings();
    let opts = SubscriptionOptions::new(WATCHED_GLOBS).with_debounce_ms(FILES_CHANGED_DEBOUNCE_MS);
    if let Err(e) = host::subscribe_paths_with_options("files-changed", &opts) {
        warn(&format!("files-changed subscription: {e}"));
    }
    for kind in SUBSCRIBED {
        if let Err(e) = host::subscribe(kind) {
            warn(&format!("subscription {}: {e}", kind.name()));
        }
    }
    if p.caps.has("run.output")
        && let Err(e) = host::subscribe(EventKind::RunOutput)
    {
        warn(&format!("subscription run-output: {e}"));
    }
    let links = console_links();
    if let Err(e) = host::set_console_links(&links) {
        warn(&format!("console links: {e}"));
    }
    schedule_warm(p);
    // v3 (WP19 router hook, §6.5): a rebuilt instance re-arms the ticks of daemon-mode roots.
    crate::daemon::on_activate(p);
    Ok(())
}

/// The console link rules in host order (see [`REPO_MAIN_LABEL_LINK_PATTERN`] for why three).
pub fn console_links() -> [ConsoleLinkRule; 3] {
    let with_tooltip = |mut link: ConsoleLinkRule, tooltip: &str| {
        link.tooltip = Some(tooltip.to_string());
        link
    };
    [
        with_tooltip(ConsoleLinkRule::new(REPO_MAIN_LABEL_LINK_PATTERN, "open-label"), "Open the Bazel target"),
        with_tooltip(
            ConsoleLinkRule::new(EXTERNAL_LABEL_LINK_PATTERN, "copy-label"),
            "Copy the label (only targets of the main repository open)",
        ),
        with_tooltip(ConsoleLinkRule::new(MAIN_LABEL_LINK_PATTERN, "open-label"), "Open the Bazel target"),
    ]
}

/// Arms `gd.warm` and remembers when it is due (a timer armed from a window dies with that window's project; the
/// next window-bound call re-arms an overdue one, see [`adopt_invoking`]).
fn schedule_warm(p: &mut Gleisdreieck) {
    match host::schedule(WARM_TIMER, MIN_TIMER_MS) {
        Ok(()) => p.warm.due_ms = Some(crate::hostio::now_ms().saturating_add(u64::from(MIN_TIMER_MS))),
        Err(e) => warn(&format!("warm-up timer: {e}")),
    }
}

/// Nothing to persist: the engine writes meta at every commit; child handles die with the instance (D12).
pub fn deactivate(p: &mut Gleisdreieck) {
    let _ = p;
}

// ---------------------------------------------------------------- settings

fn setting_enum(key: &str, allowed: &[&str], into: &mut String) {
    if let Some(v) = host::setting_string(key)
        && allowed.contains(&v.as_str())
    {
        *into = v;
    }
}

fn setting_bool(key: &str, into: &mut bool) {
    if let Some(v) = host::setting_bool(key) {
        *into = v;
    }
}

/// The §3.9 settings as `host::setting` resolves them for this call (project over global over the schema default;
/// in calls without a window only the global values). Invalid values keep the default.
pub fn read_settings() -> Settings {
    let mut s = Settings::default();
    setting_enum("bazelProgram", &["auto", "bazel", "bazelisk"], &mut s.program);
    setting_enum("syncOnOpen", &["ifNeeded", "always", "never"], &mut s.sync_on_open);
    setting_enum("infoSource", &["auto", "outputBase", "query"], &mut s.info_source);
    setting_bool("buildOnSync", &mut s.build_on_sync);
    setting_enum("autoSync", &["off", "notify", "partial"], &mut s.auto_sync);
    setting_bool("writeEclipseFiles", &mut s.write_eclipse);
    setting_bool("writePyrightConfig", &mut s.write_pyright);
    setting_enum("testOutput", &["all", "errors", "streamed", "summary"], &mut s.test_output);
    if let Some(flags) = host::setting("extraBazelFlags").and_then(|j| serde_json::from_str::<Vec<String>>(&j).ok()) {
        s.extra_flags = flags.into_iter().map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect();
    }
    if let Some(port) = host::setting_number("javaDebugPort")
        && port.fract() == 0.0
        && (1.0..=65535.0).contains(&port)
    {
        s.java_debug_port = u16::try_from(port as i64).unwrap_or(s.java_debug_port);
    }
    if let Some(n) = host::setting_number("maxRunConfigurations")
        && n.is_finite()
    {
        s.max_run_configs = usize::try_from(n.clamp(10.0, 990.0) as i64).unwrap_or(s.max_run_configs);
    }
    if let Some(v) = host::setting_string("projectViewFile") {
        s.project_view_file = v.trim().to_string();
    }
    setting_bool("unsyncedFileNotes", &mut s.file_notes);
    setting_enum("generatedSources", &["auto", "off"], &mut s.generated_sources);
    setting_enum("libraryJars", &["auto", "off"], &mut s.library_jars);
    s
}

/// Settings of `root` (read in a call from its window, §3.3), else the global ones.
pub fn settings_of(p: &Gleisdreieck, root: &str) -> Settings {
    p.roots.get(root).map_or_else(|| p.global_settings.clone(), |u| u.settings.clone())
}

// ---------------------------------------------------------------- detection and adoption

/// Whether `root` is a Bazel project (workspace marker or BUILD/.bazelproject at the root, §4.1); cached per root and
/// re-probed after marker files appear.
pub fn is_bazel_root(p: &mut Gleisdreieck, root: &str) -> bool {
    if let Some(known) = p.warm.detected.get(root) {
        return *known;
    }
    let Some(project) = host::project_of(root) else { return false };
    let found = WORKSPACE_MARKERS
        .iter()
        .chain(INSIDE_MARKERS.iter())
        .any(|m| project.exists(&gd_core::paths::join(root, m)).unwrap_or(false));
    p.warm.detected.insert(root.to_string(), found);
    found
}

/// Whether a run of `root` started by the plugin is live (its tick reads the run's BEP, §3.6).
fn has_live_run(p: &Gleisdreieck, root: &str) -> bool {
    p.pending.runs().iter().any(|(_, r)| r.root == root && r.live)
}

/// A pending `gd.tick.<h>` that has not fired this long after its due time is taken as lost (the host dropped it)
/// and re-armed by the next call from the root's window (§3.4 self-healing). Re-arming a live timer only replaces it.
pub const LOST_TICK_GRACE_MS: u64 = 15_000;

/// Per-root tick bookkeeping that `ProjectUi` (frozen) has no field for: when the pending tick is due, and which
/// roots need a tick that could not be armed (the engine asked for one in a call not bound to the root's window:
/// a debounced partial sync, the "Build OK" revert — work that does not make `Engine::busy` true).
#[derive(Default)]
struct TickBook {
    due: BTreeMap<String, u64>,
    wanted: BTreeSet<String>,
}

thread_local! {
    static TICKS: RefCell<TickBook> = RefCell::new(TickBook::default());
}

fn ticks<R>(f: impl FnOnce(&mut TickBook) -> R) -> R {
    TICKS.with(|t| f(&mut t.borrow_mut()))
}

/// Remembers that `root` needs a tick that this call may not arm; the next call from its window arms it.
fn want_tick(root: &str) {
    ticks(|t| t.wanted.insert(root.to_string()));
}

/// Whether `root` waits for a tick that could not be armed (tests, diagnostics).
pub fn tick_wanted(root: &str) -> bool {
    ticks(|t| t.wanted.contains(root))
}

/// Arms `gd.tick.<h>` of `root` (only from a call bound to that root's window, §3.4).
pub fn arm_tick(p: &mut Gleisdreieck, root: &str, ms: u32) {
    let ms = ms.max(MIN_TIMER_MS);
    match host::schedule(&tick_timer(root), ms) {
        Ok(()) => {
            p.roots.entry(root.to_string()).or_default().tick_armed = true;
            let due = crate::hostio::now_ms().saturating_add(u64::from(ms));
            ticks(|t| {
                t.due.insert(root.to_string(), due);
                t.wanted.remove(root);
            });
        }
        Err(e) => {
            want_tick(root);
            warn(&format!("tick timer of {root}: {e}"));
        }
    }
}

/// Whether the pending tick of `root` is overdue by more than [`LOST_TICK_GRACE_MS`].
fn tick_lost(root: &str) -> bool {
    let now = crate::hostio::now_ms();
    ticks(|t| t.due.get(root).is_some_and(|d| now > d.saturating_add(LOST_TICK_GRACE_MS)))
}

/// Adoption of the invoking root (§3.6) and self-healing re-arm of its `gd.tick.<h>` (§3.4). Called by both
/// routers before dispatching; view/detail/search handlers of 13b call it too.
pub fn adopt_invoking(p: &mut Gleisdreieck, ctx: &Invocation) {
    crate::hostio::set_capabilities(&p.caps);
    let Some(root) = window_root(ctx) else { return };
    // `gd.warm` re-armed from a window whose project closed was dropped with it: re-arm it from this window.
    let now = crate::hostio::now_ms();
    if !p.warm.done && p.warm.due_ms.is_some_and(|d| now > d.saturating_add(LOST_TICK_GRACE_MS)) {
        schedule_warm(p);
    }
    if !is_bazel_root(p, &root) {
        return;
    }
    if !p.roots.get(&root).is_some_and(|u| u.adopted) {
        adopt(p, &root, ctx);
        return;
    }
    if let Some((text, tooltip)) = p.roots.get_mut(&root).and_then(|u| u.status.take()) {
        effects::show_status(p, &root, &text, &tooltip);
    }
    let armed = p.roots.get(&root).is_some_and(|u| u.tick_armed) && !tick_lost(&root);
    if !armed && (p.engine.busy(&root) || has_live_run(p, &root) || tick_wanted(&root)) {
        arm_tick(p, &root, MIN_TIMER_MS);
    }
}

/// First call from `root`'s window: settings, `open_project` (detection, status item, onboarding, `syncOnOpen`),
/// the root's tick when a job was queued, and the warm-up of anything not loaded yet (U-25 fallback).
fn adopt(p: &mut Gleisdreieck, root: &str, ctx: &Invocation) {
    let settings = {
        let _s = crate::prof::span("adopt.read_settings");
        read_settings()
    };
    let stashed = {
        let ui = p.roots.entry(root.to_string()).or_default();
        ui.settings = settings.clone();
        ui.settings_read_ms = crate::hostio::now_ms();
        ui.adopted = true;
        ui.status.take()
    };
    let _ = host::set_context("workspace", true);
    let mut io = SdkHostIo::new(&p.caps);
    let tick = {
        let _s = crate::prof::span("adopt.open_project");
        p.engine.open_project(&mut io, root, &settings)
    };
    let shows_status = tick.effects.iter().any(|e| matches!(e, gd_engine::Effect::Status { .. }));
    if !shows_status && let Some((text, tooltip)) = stashed {
        effects::show_status(p, root, &text, &tooltip);
    }
    effects::apply(p, root, tick.effects, ctx);
    {
        // The host keeps a contributed Project Structure in memory only: hand over the last sync's at every session.
        let _s = crate::prof::span("adopt.project_structure");
        crate::structure::apply(p, root);
    }
    if tick.next_tick_ms.is_some() || p.engine.busy(root) {
        arm_tick(p, root, tick.next_tick_ms.unwrap_or(MIN_TIMER_MS));
    }
    let index_loaded = p.build_index.get(root).is_some_and(crate::buildindex::RootIndex::loaded);
    if !index_loaded && !p.warm.roots.iter().any(|r| r == root) {
        p.warm.roots.push(root.to_string());
        p.warm.done = false;
    }
    if !p.warm.done {
        schedule_warm(p);
    }
    // v3 (WP19 router hook, §7.2): mode selection starts here (no-op until WP25).
    let _s = crate::prof::span("adopt.daemon");
    crate::daemon::on_adopt(p, root, ctx);
}

// ---------------------------------------------------------------- warm-up

/// Warm-up step (≤ 200 ms, re-armed until done): list the open Bazel roots, then per root `Engine::preload` (meta +
/// index) and the BUILD index (one glob per call), then the builtins. Client-less: no window APIs, no processes.
pub fn on_warm_timer(p: &mut Gleisdreieck, ctx: &Invocation) {
    let _ = ctx;
    p.warm.due_ms = None;
    if p.warm.done {
        return;
    }
    let start = crate::hostio::now_ms();
    let elapsed = || crate::hostio::now_ms().saturating_sub(start);
    if !p.warm.started {
        p.warm.started = true;
        let roots: Vec<String> = host::projects()
            .unwrap_or_default()
            .iter()
            .filter_map(|pr| pr.root().ok())
            .map(|r| crate::run::norm_root(&r))
            .collect();
        for r in roots {
            // A root the daemon will most likely serve is not warmed here (its BUILD-index globs and the local index
            // load took 220 ms at R100k and more at R1M, in one call right where the first editor calls arrive; gate
            // G3-4 item 2). Adoption queues it again when the local engine serves it after all.
            if is_bazel_root(p, &r) && !crate::daemon::bootstrap::defers_local_warm(p, &r) && !p.warm.roots.contains(&r)
            {
                p.warm.roots.push(r);
            }
        }
    }
    let mut io = SdkHostIo::new(&p.caps);
    while elapsed() < WARM_SLICE_MS {
        if let Some(root) = p.warm.roots.first().cloned() {
            let left = u32::try_from(WARM_SLICE_MS.saturating_sub(elapsed())).unwrap_or(0).max(1);
            let _s = crate::prof::span("warm.root");
            if p.engine.preload(&mut io, &root, left) && crate::buildindex::warm(p, &root) {
                p.warm.roots.retain(|r| r != &root);
            }
        } else if !p.warm.builtins_done {
            if elapsed() > BUILTINS_START_BEFORE_MS {
                break;
            }
            let _s = crate::prof::span("warm.builtins");
            let version = gd_builtins::select_version(builtins_bazel_version(p, &mut io).as_ref());
            let _ = gd_builtins::builtins(version);
            p.builtins_version = Some(version);
            p.warm.builtins_done = true;
        } else {
            p.warm.done = true;
            return;
        }
    }
    schedule_warm(p);
}

/// The Bazel version the builtins are chosen for: the first Bazel root's last `bazel info release` (session or
/// meta), else its `.bazelversion`; `None` = the latest shipped version.
fn builtins_bazel_version(p: &Gleisdreieck, io: &mut SdkHostIo) -> Option<gd_core::BazelVersion> {
    let roots: Vec<&String> = p.warm.detected.iter().filter(|(_, b)| **b).map(|(r, _)| r).collect();
    for root in roots {
        if let Some(v) = p.engine.project(root).and_then(|s| s.info.as_ref()).and_then(|i| i.release.clone()) {
            return Some(v);
        }
        if let Some(v) = gd_engine::persist::Meta::load(io, root)
            .and_then(|m| m.bazel_release)
            .and_then(|r| gd_core::BazelVersion::parse(&r))
        {
            return Some(v);
        }
        if let Some(v) = host::project_of(root)
            .and_then(|pr| pr.read_file(&gd_core::paths::join(root, ".bazelversion")).ok())
            .and_then(|t| crate::world::parse_bazelversion(&t))
        {
            return Some(v);
        }
    }
    None
}

// ---------------------------------------------------------------- ticks

/// Engine tick for the root with hash `h` (§3.4): advances only that root's jobs, applies the effects (window-bound)
/// and re-arms the root's timer while the engine or a live run needs it.
pub fn on_tick_timer(p: &mut Gleisdreieck, h: &str, ctx: &Invocation) {
    let Some(root) = p.roots.keys().find(|r| root_hash(r) == h).cloned() else { return };
    let window = window_root(ctx);
    let bound = window.as_deref() == Some(root.as_str());
    if let Some(ui) = p.roots.get_mut(&root) {
        // The timer is no longer pending, whatever window it fired in.
        ui.tick_armed = false;
        // The settings are re-read here as a safety net for changes whose `settings-changed` event reached another
        // window; ≈ 20 host calls, so at most every `SETTINGS_REFRESH_MS` (each tick holds the provider call queue,
        // gate G3-4: 1–47 ms per read seen while Bazel loads the machine).
        let now = crate::hostio::now_ms();
        if bound && now.saturating_sub(ui.settings_read_ms) >= SETTINGS_REFRESH_MS {
            let _s = crate::prof::span("tick.read_settings");
            ui.settings = read_settings();
            ui.settings_read_ms = now;
        }
    }
    ticks(|t| t.due.remove(&root));
    if window.is_some() && !bound {
        // Fired in another root's window: spawning here would bind this root's processes to that window. The next
        // call from the root's own window re-arms the tick (self-healing, §3.4).
        want_tick(&root);
        return;
    }
    // v3 (WP19 router hook, §6.5): the daemon client (bootstrap, reply collection, event drain) runs first; a root in
    // `Mode::Daemon` has no local engine work.
    let daemon_next = {
        let _s = crate::prof::span("tick.daemon");
        crate::daemon::on_tick(p, &root, ctx)
    };
    let tick = if crate::daemon::is_daemon(p, &root) {
        gd_engine::Tick::default()
    } else {
        let settings = settings_of(p, &root);
        let mut io = SdkHostIo::new(&p.caps);
        p.engine.tick(&mut io, &root, &settings)
    };
    effects::apply(p, &root, tick.effects, ctx);
    let live = {
        let _s = crate::prof::span("tick.poll_live");
        crate::run::launch::poll_live(p, &root)
    };
    let engine_next = match (tick.next_tick_ms, daemon_next) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let next = match (engine_next, live) {
        (Some(ms), true) => Some(ms.min(LIVE_RUN_TICK_MS)),
        (Some(ms), false) => Some(ms),
        (None, true) => Some(LIVE_RUN_TICK_MS),
        (None, false) => None,
    };
    match next {
        Some(ms) if bound => arm_tick(p, &root, ms),
        Some(_) => want_tick(&root),
        None => {}
    }
}

/// Queues an engine request for `root` from a call bound to its window, applies its effects and arms the root's
/// tick (processes start there). A missing Bazel grant gives one notification with [Grant access].
pub fn submit(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, req: Request) -> Result<Option<JobId>, Error> {
    // v3: while the engine decision is pending (adoption headed for the daemon), the decision is advanced now and the
    // request queued if it is still pending (a Sync right after opening, gleisdreieck-daemon not installed).
    if let Some(r) = crate::daemon::submit_pending(p, ctx, root, &req) {
        return r;
    }
    // v3 (WP19 router hook): daemon-mode roots submit jobs over RPC (§4.9 `sync.start`, `build.start`, …).
    if crate::daemon::is_daemon(p, root) {
        return crate::daemon::submit(p, ctx, root, req);
    }
    let settings = settings_of(p, root);
    let mut io = SdkHostIo::new(&p.caps);
    match p.engine.submit(&mut io, root, &settings, req) {
        Ok((id, tick)) => {
            let next = tick.next_tick_ms;
            effects::apply(p, root, tick.effects, ctx);
            if next.is_some() || p.engine.busy(root) {
                if window_root(ctx).as_deref() == Some(root) {
                    arm_tick(p, root, next.unwrap_or(MIN_TIMER_MS));
                } else {
                    want_tick(root);
                }
            }
            Ok(Some(id))
        }
        Err(msg) if crate::run::program(p, &settings).is_none() && !msg.to_ascii_lowercase().contains("restricted") => {
            effects::notify(
                Some(root),
                true,
                gd_engine::Level::Warning,
                "Bazel is not allowed to run",
                &format!("{msg}."),
                &[gd_engine::UiAction::new("Grant access", "open-permissions")],
            );
            Ok(None)
        }
        Err(msg) => Err(Error::Failed(msg)),
    }
}

// ---------------------------------------------------------------- other events

/// `files-changed`: marker detection is re-probed, then `Engine::files_changed` for the adopted root (status out of
/// date, debounced partial sync, file notes). Editor caches were invalidated by `editor::on_files_changed` first.
pub fn on_files_changed(p: &mut Gleisdreieck, fc: &FilesChanged, ctx: &Invocation) {
    let root = fc.project.as_deref().map(crate::run::norm_root).or_else(|| {
        fc.created.iter().chain(&fc.modified).chain(&fc.removed).find_map(|f| crate::run::root_for_path(p, f))
    });
    let Some(root) = root else { return };
    let abs = |path: &String| -> String {
        if path.starts_with('/') || path.as_bytes().get(1) == Some(&b':') {
            gd_core::paths::normalize(path)
        } else {
            gd_core::paths::join(&root, path)
        }
    };
    let paths: Vec<String> = fc.created.iter().chain(&fc.modified).chain(&fc.removed).map(abs).collect();
    // A marker that appears (or disappears) at the root changes the detection.
    let marker_changed = paths.iter().any(|f| {
        gd_core::paths::parent(f) == Some(root.as_str())
            && f.rsplit('/').next().is_some_and(|n| WORKSPACE_MARKERS.contains(&n) || INSIDE_MARKERS.contains(&n))
    });
    if marker_changed && p.warm.detected.get(&root) == Some(&false) {
        p.warm.detected.remove(&root);
    }
    if !p.roots.get(&root).is_some_and(|u| u.adopted) || paths.is_empty() {
        return;
    }
    // v3 (WP19 router hook, §6.5): daemon-mode roots forward changes as `files.changed` chunks.
    if crate::daemon::is_daemon(p, &root) {
        crate::daemon::on_files_changed(p, &root, &paths, ctx);
        return;
    }
    let settings = settings_of(p, &root);
    let mut io = SdkHostIo::new(&p.caps);
    let tick = p.engine.files_changed(&mut io, &root, &settings, &paths);
    let next = tick.next_tick_ms;
    effects::apply(p, &root, tick.effects, ctx);
    let armed = p.roots.get(&root).is_some_and(|u| u.tick_armed) && !tick_lost(&root);
    if !armed && (next.is_some() || p.engine.busy(&root)) {
        if window_root(ctx).as_deref() == Some(root.as_str()) {
            arm_tick(p, &root, next.unwrap_or(MIN_TIMER_MS));
        } else {
            // A debounced partial sync is not `busy` yet: remember it for the root's next window-bound call.
            want_tick(&root);
        }
    }
}

/// `ProjectClosed(root)`: kills and releases that root's jobs (only those), cancels its timer, clears what was
/// published for it and forgets its per-root state.
pub fn on_project_closed(p: &mut Gleisdreieck, root: &str, ctx: &Invocation) {
    let _ = ctx;
    let root = crate::run::norm_root(root);
    host::cancel_schedule(&tick_timer(&root));
    ticks(|t| {
        t.due.remove(&root);
        t.wanted.remove(&root);
    });
    let mut io = SdkHostIo::new(&p.caps);
    let tick = p.engine.close_project(&mut io, &root);
    for e in tick.effects {
        // The window is going away: only the log survives.
        if let gd_engine::Effect::Output { channel, text } = e {
            let _ = host::output_append(channel, &text);
        }
    }
    effects::clear_root(p, &root);
    // v3 (WP19 router hook): `root.close` and the connection bookkeeping of a daemon-mode root.
    crate::daemon::on_project_closed(p, &root);
    p.roots.remove(&root);
    p.warm.detected.remove(&root);
    p.warm.roots.retain(|r| r != &root);
    p.pending.forget_root(&root);
    p.exported.forget(&root);
    p.ui.forget(&root);
    p.build_index.forget(&root);
    p.nav_budget.forget_root(&root);
    p.world_cache.forget_root(&root);
    crate::structure::forget(&root);
    crate::hostio::forget_root(&root);
}

/// `settings-changed` (`data` = JSON array of keys): re-read the invoking root's settings (or the global ones without
/// a window), let the engine re-export run configurations, drop file notes when they were turned off.
pub fn on_settings_changed(p: &mut Gleisdreieck, data: &str, ctx: &Invocation) {
    let keys: Vec<String> = serde_json::from_str(data).unwrap_or_default();
    let fresh = read_settings();
    if !fresh.file_notes {
        effects::clear_notes();
    }
    let root = window_root(ctx).filter(|r| p.roots.get(r).is_some_and(|u| u.adopted));
    let Some(root) = root else {
        p.global_settings = fresh;
        // Project-over-global values resolve only in each root's window: its next bound tick re-reads them.
        for ui in p.roots.values_mut() {
            ui.settings_read_ms = 0;
        }
        return;
    };
    if let Some(ui) = p.roots.get_mut(&root) {
        ui.settings = fresh.clone();
        ui.settings_read_ms = crate::hostio::now_ms();
    }
    // v3 (WP19 router hook, §7.2): settings changes re-probe the mode / send `root.update` in daemon mode.
    crate::daemon::on_settings_changed(p, &root, &keys, ctx);
    if crate::daemon::is_daemon(p, &root) {
        return;
    }
    let affects_configs = keys.is_empty()
        || keys.iter().any(|k| {
            matches!(
                k.as_str(),
                "bazelProgram"
                    | "testOutput"
                    | "extraBazelFlags"
                    | "javaDebugPort"
                    | "maxRunConfigurations"
                    | "projectViewFile"
            )
        });
    if affects_configs {
        let mut io = SdkHostIo::new(&p.caps);
        let tick = p.engine.refresh_run_configs(&mut io, &root, &fresh);
        let next = tick.next_tick_ms;
        effects::apply(p, &root, tick.effects, ctx);
        let armed = p.roots.get(&root).is_some_and(|u| u.tick_armed) && !tick_lost(&root);
        if let Some(ms) = next
            && !armed
        {
            arm_tick(p, &root, ms);
        }
    }
}

/// `project-tree-expanded`: adoption only (done by the router before dispatching).
pub fn on_project_tree_expanded(p: &mut Gleisdreieck, data: &str, ctx: &Invocation) {
    let _ = (p, data, ctx);
}

#[cfg(test)]
mod tests;
