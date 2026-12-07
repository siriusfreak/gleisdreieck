//! Run configurations in daemon mode (docs/DESIGN-v3-daemon.md §5.10, S-16): `runconfigs.list` computes the top
//! `maxRunConfigurations` (≤ 1 200) runnable targets by the v2.1 sort key — recent entries first, then the project-view
//! scope, then tests before binaries, label — with a bounded heap over `Snapshot::iter_runnable`
//! (`gd_runtest::configs::export_from_tiered`); only that top-k is cached, per (root, index generation, settings,
//! view). `runconfigs.for_target` builds one configuration (with the JVM debug patch when a port is given). BEP files
//! of exported configurations go to the daemon's runs directory (the plugin rewrites them per root, §6.6).

use super::{Ctx, view};
use crate::server::RootConsent;
use gd_proto::{ConfigSpecWire, ErrorCode, Page, PageReq, RpcError};
use gd_runtest::argv::{Debug, TestOutput, debug_patch};
use gd_runtest::configs::{self, ConfigSpec, Prefs};
use gd_store::{CancelToken, Snapshot};
use std::path::Path;
use std::sync::Arc;

/// Hard cap of exported configurations (§5.10).
pub const MAX_EXPORT: usize = 1_200;
/// Page size cap (§4.9 #35).
pub const PAGE_MAX: usize = 300;

/// The cached export of a root.
#[derive(Debug, Clone)]
pub struct Cached {
    key: u64,
    specs: Arc<Vec<ConfigSpec>>,
}

/// Builder options and preferences of a root (view flags read without Bazel, `extraBazelFlags`, MRU, test output).
fn inputs(ctx: &Ctx, root: &str, consent: &RootConsent) -> (gd_bazel_cli::Common, Prefs, u64) {
    let prepared = ctx.with_root(root, |e| e.prepared.clone());
    let v = match &prepared {
        Some(p) => p.view.clone(),
        None => {
            view::load(Path::new(root), &consent.settings.wire.project_view_file, consent.pv_override.as_deref(), false)
                .0
        }
    };
    let s = &consent.settings.wire;
    let common = gd_bazel_cli::Common {
        tool_tag: String::new(),
        color: true,
        build_flags: v.view().build_flags.clone(),
        sync_flags: v.view().sync_flags.clone(),
        debug_flags: v.view().debug_flags.clone(),
        user_flags: s.extra_flags.clone(),
    };
    let version = prepared
        .as_ref()
        .and_then(|p| p.info.release.clone())
        .or_else(|| ctx.meta(root).bazel_release.as_deref().and_then(gd_core::BazelVersion::parse));
    let max = if s.max_run_configs == 0 { 300 } else { s.max_run_configs as usize };
    let prefs = Prefs {
        max: max.min(MAX_EXPORT),
        recent: s.recent.clone(),
        bep_dir: ctx.cfg.runs_dir().to_string_lossy().to_string(),
        test_output: TestOutput::parse(&s.test_output).unwrap_or(TestOutput::All),
        version,
    };
    let key_text = format!(
        "{}\u{0}{:?}\u{0}{}\u{0}{}\u{0}{:?}\u{0}{:?}",
        v.fingerprint(),
        s.extra_flags,
        s.test_output,
        prefs.max,
        s.recent,
        prefs.version
    );
    (common, prefs, gd_core::fnv1a64(key_text.as_bytes()))
}

/// The top-k export of `snap` (no cache).
pub fn export(
    snap: &Snapshot,
    common: &gd_bazel_cli::Common,
    prefs: &Prefs,
    scope: &[gd_label::patterns::TargetPattern],
) -> Vec<ConfigSpec> {
    let bits = snap.scope_bits(scope);
    let targets = snap.iter_runnable().filter_map(|id| snap.summary(id).ok().map(|s| (id, s)));
    // `tier` sees summaries only: scope membership is looked up by label.
    let in_scope: std::collections::HashSet<String> =
        snap.iter_runnable().filter(|id| bits.contains(*id)).filter_map(|id| snap.label(id)).collect();
    let tier = move |t: &gd_index::TargetSummary| u32::from(!in_scope.contains(&t.label));
    configs::export_from_tiered(targets.map(|(_, s)| s), common, prefs, prefs.max, &tier)
}

fn cached(ctx: &Ctx, root: &str, consent: &RootConsent, snap: &Snapshot) -> Arc<Vec<ConfigSpec>> {
    let (common, prefs, k) = inputs(ctx, root, consent);
    let key = gd_core::fnv1a64(format!("{k}\u{0}{}\u{0}{}", snap.generation(), snap.aspect_generation()).as_bytes());
    if let Some(c) = ctx.with_root(root, |e| e.runconfigs.clone()).filter(|c| c.key == key) {
        return c.specs;
    }
    let scope = ctx.with_root(root, |e| e.prepared.as_ref().map(|p| p.patterns.clone())).unwrap_or_default();
    let specs = Arc::new(export(snap, &common, &prefs, &scope));
    ctx.with_root(root, |e| e.runconfigs = Some(Cached { key, specs: specs.clone() }));
    specs
}

/// `runconfigs.list`: one page (decimal offset cursor).
pub fn list(
    ctx: &Ctx,
    root: &str,
    consent: &RootConsent,
    page: &PageReq,
    token: &CancelToken,
) -> Result<Page<ConfigSpecWire>, RpcError> {
    let snap = ctx.index.snapshot().ok_or_else(|| RpcError::new(ErrorCode::NotReady, "index not ready").retry(500))?;
    token.check().map_err(crate::server::table::store_error)?;
    let specs = cached(ctx, root, consent, &snap);
    let start: usize = page.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
    let limit = if page.limit == 0 { PAGE_MAX } else { (page.limit as usize).min(PAGE_MAX) };
    let end = start.saturating_add(limit).min(specs.len());
    let items: Vec<ConfigSpecWire> =
        specs.get(start.min(end)..end).unwrap_or_default().iter().cloned().map(Into::into).collect();
    Ok(Page {
        items,
        next: (end < specs.len()).then(|| end.to_string()),
        total: Some(specs.len() as u64),
        generation: snap.generation(),
        restarted: false,
        truncated: false,
    })
}

/// `runconfigs.for_target`.
pub fn for_target(
    ctx: &Ctx,
    root: &str,
    consent: &RootConsent,
    label: &str,
    debug_port: Option<u16>,
) -> Result<ConfigSpecWire, RpcError> {
    let snap = ctx.index.snapshot().ok_or_else(|| RpcError::new(ErrorCode::NotReady, "index not ready").retry(500))?;
    let display = gd_index::display_label(label);
    let id = snap
        .target_id(&display)
        .or_else(|| snap.target_id(label))
        .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no target {label}")))?;
    let t = snap.summary(id).map_err(crate::server::table::store_error)?;
    let (common, prefs, _) = inputs(ctx, root, consent);
    let mut spec = configs::for_target(&t, &common, &prefs)
        .ok_or_else(|| RpcError::new(ErrorCode::BadParams, format!("{label} is neither a test nor an executable")))?;
    if let Some(port) = debug_port {
        let jvm =
            t.langs.iter().any(|l| matches!(l, gd_index::Lang::Java | gd_index::Lang::Kotlin | gd_index::Lang::Scala));
        if jvm {
            let d = if spec.test { Debug::JavaTest { port } } else { Debug::JavaBinary { port } };
            spec.args = debug_patch(&spec.args, &d);
        }
    }
    Ok(spec.into())
}
