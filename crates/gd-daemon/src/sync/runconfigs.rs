//! Run configurations in daemon mode (docs/DESIGN-v3-daemon.md §5.10, S-16): `runconfigs.list` computes the top
//! `maxRunConfigurations` (≤ 1 200) runnable targets by the v2.1 sort key — recent entries first, then the project-view
//! scope, then tests before binaries, label — with a bounded heap over `Snapshot::iter_runnable`
//! (`gd_runtest::configs::export_from_tiered`); only that top-k is cached, per (root, index generation, aspect
//! generation, settings, view). The scope tier applies v2.1's tag filter (`manual` / `no-ide` substrings,
//! `gd_runtest::configs::v21_scope_tags_allowed`). The export runs on a background thread (cancellable, background
//! QoS); a call waits for it at most [`WAIT`] and otherwise answers `NotReady` with a retry hint.
//! `runconfigs.for_target` builds one configuration (with the JVM debug patch when a port is given). BEP files of
//! exported configurations go to the daemon's runs directory (the plugin rewrites them per root, §6.6).

use super::{Ctx, view};
use crate::server::RootConsent;
use gd_label::patterns::TargetPattern;
use gd_proto::{ConfigSpecWire, ErrorCode, Page, PageReq, RpcError};
use gd_runtest::argv::{Debug, TestOutput, debug_patch};
use gd_runtest::configs::{self, ConfigSpec, Prefs};
use gd_store::{CancelToken, Snapshot};
use std::cell::Cell;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Hard cap of exported configurations (§5.10).
pub const MAX_EXPORT: usize = 1_200;
/// Page size cap (§4.9 #35).
pub const PAGE_MAX: usize = 300;

/// The cached export of a root: the inputs' key and the slot a background computation fills.
#[derive(Debug, Clone)]
pub struct Cached {
    key: u64,
    slot: Arc<Slot>,
}

/// State of one background export.
#[derive(Debug)]
enum State {
    Running,
    Done(Arc<Vec<ConfigSpec>>),
    /// Cancelled or panicked: the next call starts a new computation.
    Failed,
}

/// Where a background export leaves its result.
#[derive(Debug)]
struct Slot {
    state: Mutex<State>,
    cv: Condvar,
    /// Set when newer inputs replace this computation.
    cancel: CancelToken,
}

impl Slot {
    fn new() -> Slot {
        Slot { state: Mutex::new(State::Running), cv: Condvar::new(), cancel: CancelToken::new() }
    }

    fn set(&self, s: State) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*g, State::Running) {
            *g = s;
        }
        self.cv.notify_all();
    }
}

/// Marks the slot failed if the computing thread ends without a result (panic).
struct FailGuard(Arc<Slot>);

impl Drop for FailGuard {
    fn drop(&mut self) {
        self.0.set(State::Failed);
    }
}

/// What a computation needs besides the snapshot.
struct Inputs {
    common: gd_bazel_cli::Common,
    prefs: Prefs,
    key: u64,
    allow_manual: bool,
    /// The scope patterns of the last sync (`None`: derive them from `view`).
    patterns: Option<Vec<TargetPattern>>,
    view: view::ViewData,
    workspace_rel: String,
}

/// Builder options and preferences of a root (view flags read without Bazel, `extraBazelFlags`, MRU, test output).
fn inputs(ctx: &Ctx, root: &str, consent: &RootConsent) -> Inputs {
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
    let patterns = prepared.as_ref().map(|p| p.patterns.clone());
    let mut pattern_text = String::new();
    for p in patterns.iter().flatten() {
        pattern_text.push(if p.exclude { '-' } else { '+' });
        pattern_text.push_str(&p.text);
        pattern_text.push('\n');
    }
    let key_text = format!(
        "{}\u{0}{:?}\u{0}{}\u{0}{}\u{0}{:?}\u{0}{:?}\u{0}{}\u{0}{}\u{0}{pattern_text}",
        v.fingerprint(),
        s.extra_flags,
        s.test_output,
        prefs.max,
        s.recent,
        prefs.version,
        patterns.is_some(),
        consent.workspace_rel,
    );
    Inputs {
        common,
        prefs,
        key: gd_core::fnv1a64(key_text.as_bytes()),
        allow_manual: v.view().allow_manual_targets_sync,
        patterns,
        view: v,
        workspace_rel: consent.workspace_rel.clone(),
    }
}

/// Cancellation checks of [`export`] (every this many runnable targets).
const CHECK_EVERY: u64 = 1_024;

/// The top-k export of `snap` (no cache): tier 0 = in `scope` and passing v2.1's tag filter
/// (`gd_runtest::configs::v21_scope_tags_allowed`), tier 1 = every other runnable main-repository target. `Err` when
/// `token` fires.
pub fn export(
    snap: &Snapshot,
    common: &gd_bazel_cli::Common,
    prefs: &Prefs,
    scope: &[TargetPattern],
    allow_manual: bool,
    token: &CancelToken,
) -> Result<Vec<ConfigSpec>, gd_store::StoreError> {
    let bits = if scope.is_empty() { None } else { Some(snap.scope_bits(scope)) };
    token.check()?;
    // `export_from_tiered` calls `tier` for the summary the iterator yielded last; the iterator records that
    // summary's scope membership (and a hash of its label, so a mismatch can never borrow another target's tier).
    let current: Cell<(u64, bool)> = Cell::new((0, false));
    let stopped: Cell<Option<gd_store::StoreError>> = Cell::new(None);
    let mut n = 0u64;
    let targets = snap
        .iter_runnable()
        .take_while(|_| {
            n += 1;
            if n.is_multiple_of(CHECK_EVERY)
                && let Err(e) = token.check()
            {
                stopped.set(Some(e));
                return false;
            }
            true
        })
        .filter_map(|id| {
            let s = snap.summary(id).ok()?;
            let in_scope = bits.as_ref().is_some_and(|b| b.contains(id));
            current.set((gd_core::fnv1a64(s.label.as_bytes()), in_scope));
            Some(s)
        });
    let tier = |t: &gd_index::TargetSummary| {
        let (h, in_scope) = current.get();
        let ok = in_scope
            && h == gd_core::fnv1a64(t.label.as_bytes())
            && configs::v21_scope_tags_allowed(&t.tags, allow_manual);
        u32::from(!ok)
    };
    let specs = configs::export_from_tiered(targets, common, prefs, prefs.max, &tier);
    match stopped.take() {
        Some(e) => Err(e),
        None => Ok(specs),
    }
}

/// Longest wait of one `runconfigs.list` call for a background export (the `Export` class deadline is 400 ms).
const WAIT: Duration = Duration::from_millis(300);

/// The export of `snap` for the root's current inputs: from the cache, else computed on a background thread (one per
/// root; newer inputs cancel an older computation) and awaited for at most [`WAIT`] (or `token`), then `NotReady`
/// with a retry hint — the computation goes on and a later call picks the result up (S-16: no query thread spends
/// seconds over 300 k runnable targets at 1 M).
fn cached(
    ctx: &Ctx,
    root: &str,
    consent: &RootConsent,
    snap: &Arc<Snapshot>,
    token: &CancelToken,
) -> Result<Arc<Vec<ConfigSpec>>, RpcError> {
    let inp = inputs(ctx, root, consent);
    let key =
        gd_core::fnv1a64(format!("{}\u{0}{}\u{0}{}", inp.key, snap.generation(), snap.aspect_generation()).as_bytes());
    let (slot, start) = ctx.with_root(root, |e| {
        if let Some(c) = e.runconfigs.as_ref().filter(|c| c.key == key) {
            let failed = matches!(*c.slot.state.lock().unwrap_or_else(|p| p.into_inner()), State::Failed);
            if !failed {
                return (c.slot.clone(), false);
            }
        }
        if let Some(old) = e.runconfigs.take() {
            old.slot.cancel.cancel();
        }
        let slot = Arc::new(Slot::new());
        e.runconfigs = Some(Cached { key, slot: slot.clone() });
        (slot, true)
    });
    if start {
        let s = slot.clone();
        let snap = snap.clone();
        let root_path = root.to_string();
        let spawned = std::thread::Builder::new().name("gd-runconfigs".into()).spawn(move || {
            crate::sys::set_background_qos();
            let guard = FailGuard(s.clone());
            let patterns = inp.patterns.unwrap_or_else(|| {
                let answers = view::build_file_answers(Path::new(&root_path), inp.view.view());
                view::patterns(inp.view.view(), &inp.workspace_rel, &answers).unwrap_or_default()
            });
            if let Ok(specs) = export(&snap, &inp.common, &inp.prefs, &patterns, inp.allow_manual, &s.cancel) {
                s.set(State::Done(Arc::new(specs)));
            }
            drop(guard);
        });
        if let Err(e) = spawned {
            slot.set(State::Failed);
            return Err(RpcError::new(ErrorCode::Internal, format!("cannot start the export: {e}")));
        }
    }
    await_slot(&slot, token, WAIT)
}

/// The result of `slot`, waiting at most `wait` (or until `token` fires): `NotReady` + retry hint while it runs.
fn await_slot(slot: &Slot, token: &CancelToken, wait: Duration) -> Result<Arc<Vec<ConfigSpec>>, RpcError> {
    let until = Instant::now() + wait;
    let mut g = slot.state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        match &*g {
            State::Done(specs) => return Ok(specs.clone()),
            State::Failed => return Err(RpcError::new(ErrorCode::Internal, "run configurations: export failed")),
            State::Running => {}
        }
        let now = Instant::now();
        if now >= until || token.check().is_err() {
            return Err(RpcError::new(ErrorCode::NotReady, "computing run configurations").retry(250));
        }
        let step = (until - now).min(Duration::from_millis(20));
        g = slot.cv.wait_timeout(g, step).unwrap_or_else(|e| e.into_inner()).0;
    }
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
    let specs = cached(ctx, root, consent, &snap, token)?;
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
    let inp = inputs(ctx, root, consent);
    let mut spec = configs::for_target(&t, &inp.common, &inp.prefs)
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

#[cfg(test)]
mod tests {
    use super::*;
    use gd_store::{BaseMeta, PackageRecord, PkgState, Store, StoreConfig, TargetRecord};

    fn rec(pkg: &str, name: &str, kind: &str, tags: &[&str]) -> TargetRecord {
        let tags: Vec<String> = tags.iter().map(|t| format!("\"{t}\"")).collect();
        let line = format!(
            r#"{{"type":"RULE","rule":{{"name":"@@//{pkg}:{name}","ruleClass":"{kind}","location":"{pkg}/BUILD:1:1","attribute":[{{"name":"tags","type":"STRING_LIST","stringListValue":[{}]}}]}}}}"#,
            tags.join(",")
        );
        let q = gd_bazel_cli::query_out::parse_streamed_jsonproto_line(&line).unwrap();
        TargetRecord::from_query(&q, "/ws").unwrap()
    }

    fn pkg(pkg: &str, targets: Vec<TargetRecord>) -> PackageRecord {
        PackageRecord {
            repo: String::new(),
            pkg: pkg.into(),
            build_file: format!("{pkg}/BUILD"),
            build_hash: 0,
            state: PkgState::Ok,
            loads: Vec::new(),
            targets,
        }
    }

    fn store(dir: &Path) -> Store {
        let _ = std::fs::remove_dir_all(dir);
        let mut store = Store::open(StoreConfig::new(dir)).unwrap();
        let mut b = store.begin_base(BaseMeta::default(), None).unwrap();
        let pkgs = vec![
            pkg(
                "t",
                vec![
                    rec("t", "a_test", "sh_test", &[]),
                    rec("t", "m_test", "sh_test", &["manual"]),
                    rec("t", "mo_test", "sh_test", &["manual-only"]),
                    rec("t", "n_test", "sh_test", &["no-ide"]),
                    rec("t", "bin", "sh_binary", &["exclusive"]),
                ],
            ),
            pkg("other", vec![rec("other", "z_test", "sh_test", &[])]),
        ];
        for (i, p) in pkgs.into_iter().enumerate() {
            b.add_package(p, 0, 1, i as u64 + 1).unwrap();
        }
        b.shard_done(0, 1).unwrap();
        store.commit_base(b).unwrap();
        store
    }

    fn prefs() -> Prefs {
        Prefs { max: 20, recent: Vec::new(), bep_dir: "/runs".into(), test_output: TestOutput::All, version: None }
    }

    /// Per-target configurations in order, as their labels.
    fn labels(specs: &[ConfigSpec]) -> Vec<String> {
        specs.iter().skip(3).map(|s| s.name.split_whitespace().last().unwrap_or_default().to_string()).collect()
    }

    /// Regression (WP31 ws-minimal): `manual` / `no-ide` tests were ranked inside the scope tier.
    #[test]
    fn manual_and_no_ide_targets_rank_after_the_scope() {
        let dir = std::env::temp_dir().join(format!("gd-runconfigs-tier-{}", std::process::id()));
        let store = store(&dir);
        let snap = store.snapshot();
        let common = gd_bazel_cli::Common::default();
        let scope = vec![gd_label::patterns::parse_pattern("//t/...").unwrap()];
        let t = CancelToken::new();
        let specs = export(&snap, &common, &prefs(), &scope, false, &t).unwrap();
        // Tier 0: in scope without manual/no-ide (test before binary); tier 1: tests then binaries by label.
        assert_eq!(
            labels(&specs),
            ["//t:a_test", "//t:bin", "//other:z_test", "//t:m_test", "//t:mo_test", "//t:n_test"]
        );
        let specs = export(&snap, &common, &prefs(), &scope, true, &t).unwrap();
        assert_eq!(
            labels(&specs),
            ["//t:a_test", "//t:m_test", "//t:mo_test", "//t:bin", "//other:z_test", "//t:n_test"],
            "allow_manual_targets_sync keeps manual tests in the scope tier"
        );
        let none = export(&snap, &common, &prefs(), &[], false, &t).unwrap();
        assert_eq!(labels(&none).len(), 6, "no scope: one tier");
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(export(&snap, &common, &prefs(), &scope, false, &cancelled).is_err());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The background slot: a result is handed to every waiter; a failed computation is reported once and restarted.
    #[test]
    fn slot_states() {
        let s = Arc::new(Slot::new());
        {
            let _g = FailGuard(s.clone());
            s.set(State::Done(Arc::new(Vec::new())));
        }
        assert!(matches!(*s.state.lock().unwrap(), State::Done(_)), "the guard does not overwrite a result");
        let f = Arc::new(Slot::new());
        drop(FailGuard(f.clone()));
        assert!(matches!(*f.state.lock().unwrap(), State::Failed));
    }

    /// A call waits for a running export at most its wait (then `NotReady` with a retry hint) and picks up a result
    /// that arrives in time.
    #[test]
    fn await_slot_is_bounded() {
        let t = CancelToken::new();
        let s = Arc::new(Slot::new());
        let t0 = Instant::now();
        let e = await_slot(&s, &t, Duration::from_millis(50)).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotReady);
        assert!(e.retry_ms.is_some_and(|r| r > 0));
        assert!(t0.elapsed() < Duration::from_secs(2));
        let expired = CancelToken::with_deadline(Instant::now());
        assert_eq!(await_slot(&s, &expired, Duration::from_secs(30)).unwrap_err().code, ErrorCode::NotReady);
        let s2 = s.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            s2.set(State::Done(Arc::new(configs::adhoc())));
        });
        let specs = await_slot(&s, &t, Duration::from_secs(10)).unwrap();
        assert_eq!(specs.len(), 3);
        h.join().unwrap();
        s.set(State::Failed);
        assert!(await_slot(&s, &t, Duration::ZERO).is_ok(), "a result is never replaced");
    }
}
