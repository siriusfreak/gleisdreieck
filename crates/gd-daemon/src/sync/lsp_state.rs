//! The language-server state of a root (docs/DESIGN-v4-lsp.md §1.4, D29): what every channel was derived from, and
//! whether that still holds.
//!
//! - After a sync ([`after_sync`]): the options key and the cheap key of the sync's preparation, `fresh` channels
//!   (`.classpath`, `workspace.json`, `.bazelbsp/flags`, generated sources), `incomplete(gensrc)` when targets are
//!   over the cap or their generated code is not built. Persisted in the root's meta.
//! - When a `.bazelrc` (or an rc file it imports) or `MODULE.bazel.lock` changes ([`check_options`], from the
//!   indexer's `files.changed`, and once per daemon run on `root.open`): the cheap key is recomputed without Bazel;
//!   only when it differs does one options probe (`build --nobuild`) run. A different options key makes the model
//!   `stale(options)`, naming the changed flags, in the status and in one notification with [Sync]. A large repo is
//!   never re-synced automatically (D26).

use super::prep::{self, PrepCx};
use super::{Ctx, action};
use crate::lanes::{Audience, Prio};
use gd_proto::{JobKind, Level, LspStatusWire, Phase, Priority};
use gd_sync::config::{ChannelState, ChannelStatus, EffectiveConfig, LspState};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The status text while the model is `stale(options)`.
pub const STALE_TEXT: &str = "Bazel: language servers out of date";
/// Notification key of the staleness notification.
const STALE_KEY: &str = "lsp-stale-options";

/// The wire form of a state.
pub fn wire(s: &LspState) -> LspStatusWire {
    LspStatusWire {
        state: s.state.label().to_string(),
        reason: s.reason.clone(),
        line: s.status_line(),
        options_key: gd_core::hex16(s.options_key),
    }
}

/// What [`after_sync`] needs about the sync.
pub struct SyncFacts<'a> {
    /// S1–S6 of the sync.
    pub prepared: &'a prep::Prepared,
    /// The requesting root's consent (the cheap key is recomputed with it).
    pub consent: &'a crate::server::RootConsent,
    /// A partial sync (patterns, paths, T3, "Build generated sources"): most of the model keeps the configuration of
    /// the last full sync.
    pub partial: bool,
    /// The language-server files now ours (`(path, hash)`).
    pub written: &'a [(String, u64)],
    /// The materialiser's persisted index (`None` when generated sources are off or not materialised).
    pub gensrc: Option<&'a gd_sync::gensrc::GensrcIndex>,
    /// Channels decided by the sync itself (the Go packages driver).
    pub extra: Vec<ChannelStatus>,
}

/// The state after a committed sync (persisted in the root's meta). The recorded configuration and the cheap key are
/// taken **after** the sync: Bazel may have rewritten `MODULE.bazel.lock` while it ran. A partial sync whose options
/// differ from the last full sync's keeps `stale(options)`: the rest of the model still has the old options.
pub fn after_sync(ctx: &Ctx, root: &str, f: &SyncFacts<'_>) -> LspState {
    let prev = ctx.meta(root);
    let p = f.prepared;
    let mut channels: Vec<ChannelStatus> = f
        .written
        .iter()
        .map(|(file, hash)| ChannelStatus { file: file.clone(), hash: *hash, ..ChannelStatus::default() })
        .collect();
    if let Some(idx) = f.gensrc {
        let over: Vec<String> = idx.over_cap().iter().map(|s| s.to_string()).collect();
        let missing: Vec<String> = idx.targets.iter().filter(|(_, t)| t.missing).map(|(l, _)| l.clone()).collect();
        let mut reason = Vec::new();
        if !over.is_empty() {
            reason.push(format!("{} over the size cap ({})", over.len(), short_list(&over)));
        }
        if !missing.is_empty() {
            reason.push(format!("{} not built ({})", missing.len(), short_list(&missing)));
        }
        let state = if reason.is_empty() { ChannelState::Fresh } else { ChannelState::IncompleteGensrc };
        channels.push(ChannelStatus { file: "generated sources".into(), hash: 0, state, reason: reason.join("; ") });
    }
    channels.extend(f.extra.iter().cloned());
    let mut config = p.config.clone();
    config.lock_hash = prep::lock_hash(&ctx.cfg.workspace);
    let (v, _) = super::view::load(
        Path::new(root),
        &f.consent.settings.wire.project_view_file,
        f.consent.pv_override.as_deref(),
        false,
    );
    let cheap_key = prep::inputs_key(Path::new(root), &ctx.cfg.workspace, &v, f.consent);
    let mut s = LspState {
        options_key: config.options_key(),
        cheap_key,
        generation: prev.lsp.generation.saturating_add(1),
        state: ChannelState::Fresh,
        reason: String::new(),
        channels,
    };
    let mut keep_config = false;
    if f.partial
        && let Some(old) = prev.config.as_ref()
        && old.options_key() != s.options_key
    {
        // The full model is still the old configuration's.
        s.options_key = old.options_key();
        s.state = ChannelState::StaleOptions;
        let c = config.changes_since(old);
        s.reason = if c.is_empty() { "the Bazel options changed".to_string() } else { c.join(" ") };
        keep_config = true;
    }
    let st = s.clone();
    let _ = ctx.update_meta(root, |m| {
        m.lsp = st;
        if !keep_config {
            m.config = Some(config);
        }
    });
    s
}

fn short_list(v: &[String]) -> String {
    let shown: Vec<&str> = v.iter().take(3).map(String::as_str).collect();
    if v.len() > 3 { format!("{} and {} more", shown.join(", "), v.len() - 3) } else { shown.join(", ") }
}

/// Marks the model of `root` as written by an older version (no recorded configuration): `stale(options)` until
/// the next sync, so the status offers [Sync] (snapshot v2 → v3).
pub fn mark_old_model(ctx: &Ctx, root: &str) {
    let _ = ctx.update_meta(root, |m| {
        m.lsp.state = ChannelState::StaleOptions;
        m.lsp.reason = "the language-server files were written by an older plugin version".into();
    });
}

/// Checks the options of `root` in the background (see the module docs). `quiet_if_unchanged` = no Bazel command
/// unless the cheap key changed.
pub fn check_options(ctx: &Arc<Ctx>, root: &str) {
    let busy = ctx.with_root(root, |e| {
        if e.t2.is_some() || e.lsp_check {
            true
        } else {
            e.lsp_check = true;
            false
        }
    });
    if busy {
        return;
    }
    let c = ctx.clone();
    let r = root.to_string();
    let spawned = std::thread::Builder::new().name("gd-lsp-check".into()).spawn(move || {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_check(&c, &r)));
        if res.is_err() {
            crate::lifecycle::log::line(&format!("lsp-state: option check of {r} panicked"));
        }
        c.with_root(&r, |e| e.lsp_check = false);
    });
    if spawned.is_err() {
        ctx.with_root(root, |e| e.lsp_check = false);
    }
}

/// [`check_options`] at most every [`HINT_CHECK_EVERY`] (from `analysis.hint`: file focus).
pub fn check_options_throttled(ctx: &Arc<Ctx>, root: &str) {
    let due = ctx.with_root(root, |e| {
        let due = e.lsp_hint_check.is_none_or(|t| t.elapsed() >= HINT_CHECK_EVERY);
        if due {
            e.lsp_hint_check = Some(std::time::Instant::now());
        }
        due
    });
    if due {
        check_options(ctx, root);
    }
}

/// Throttle of [`check_options_throttled`].
pub const HINT_CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

fn run_check(ctx: &Arc<Ctx>, root: &str) {
    let Some(consent) = ctx.consent(root) else { return };
    if !consent.trusted || !consent.may_run_bazel() {
        return;
    }
    let meta = ctx.meta(root);
    let generation = meta.lsp.generation;
    let Some(old) = meta.config.clone() else { return };
    let (v, _) = super::view::load(
        Path::new(root),
        &consent.settings.wire.project_view_file,
        consent.pv_override.as_deref(),
        false,
    );
    let key = prep::inputs_key(Path::new(root), &ctx.cfg.workspace, &v, &consent);
    if key == meta.lsp.cheap_key {
        return;
    }
    // The cheap key changed: one options probe.
    let (job, cancel) = ctx.jobs.add(
        JobKind::Command,
        "Checking Bazel options",
        Priority::P2Background,
        root,
        0,
        super::jobs::Owner::Native,
    );
    let cancel: Arc<AtomicBool> = cancel;
    let common = prep::common(v.view(), &consent);
    let mut px = PrepCx {
        ctx,
        root,
        consent: &consent,
        job,
        kind: JobKind::Command,
        session: None,
        priority: Prio::P2,
        cancel: &cancel,
        full: false,
        log: Vec::new(),
        diags: Vec::new(),
    };
    let mut degraded = Vec::new();
    let probed = prep::probe(&mut px, &common, &mut degraded);
    drop(px);
    ctx.jobs.finish(job);
    let Ok((_, cmd_line)) = probed else { return };
    if cmd_line.is_empty() {
        return;
    }
    let new =
        prep::effective_config(&common, cmd_line, old.bazel_release.clone(), &ctx.cfg.program, &ctx.cfg.workspace);
    // A sync that started or committed while the probe ran owns the state now.
    let superseded = ctx.with_root(root, |e| e.t2.is_some()) || ctx.meta(root).lsp.generation != generation;
    if !superseded {
        apply_check(ctx, root, &old, &new, key);
    }
}

/// Records the result of an options check: `fresh` again when the options key equals the sync's, else
/// `stale(options)` with the changed flags (status + one notification).
pub fn apply_check(ctx: &Ctx, root: &str, old: &EffectiveConfig, new: &EffectiveConfig, cheap_key: u64) {
    let changes = new.changes_since(old);
    let stale = new.options_key() != old.options_key();
    let was_stale = ctx.meta(root).lsp.state == ChannelState::StaleOptions;
    let reason = if changes.is_empty() { "the Bazel options changed".to_string() } else { changes.join(" ") };
    let _ = ctx.update_meta(root, |m| {
        m.lsp.cheap_key = cheap_key;
        if stale {
            m.lsp.state = ChannelState::StaleOptions;
            m.lsp.reason = reason.clone();
        } else if m.lsp.state == ChannelState::StaleOptions {
            m.lsp.state = ChannelState::Fresh;
            m.lsp.reason.clear();
        }
    });
    if stale {
        let tooltip = format!(
            "Language servers: stale(options): {reason}. The language-server files reflect the Bazel options of the \
             last sync; Sync to update them."
        );
        ctx.status(root, STALE_TEXT, &tooltip, Phase::Ready, false);
        ctx.notify(
            Audience::Root(root.to_string()),
            Level::Warning,
            "Bazel options changed since the last sync",
            &format!("{reason}. Navigation and diagnostics still follow the old configuration until the next sync."),
            vec![action("Sync", "sync")],
            Some(STALE_KEY),
        );
    } else if was_stale {
        ctx.status(root, "Bazel: synced", "Language servers: up to date", Phase::Ready, false);
    }
}
