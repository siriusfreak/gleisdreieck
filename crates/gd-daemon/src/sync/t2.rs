//! T2 — the scoped, sharded aspect sync (docs/DESIGN-v3-daemon.md §5.4.3, D28, S-2, S-11, S-17). One driver thread
//! per sync job runs S1–S6 ([`super::prep`]), the scope and closure guard ([`super::scope`]), the shards
//! ([`super::shards`]) and S8–S11:
//!
//! - every shard is one lanes job (P2 class `T2Shard`, preemptible after a 5 s P0 wait; P0 for an interactive sync)
//!   building `intellij-info` with the v2.1 `sync_build` argv and `--target_pattern_file`;
//! - its BEP is **tailed** while Bazel runs; the info files of each `targetCompleted`'s `intellij-info` output group
//!   go to the info pool at once; a shard's summaries are committed to the store (`put_aspect`, new `aspect_gen`,
//!   `AnalysisReady`) as soon as it ends, its BEP file is deleted afterwards (the last failed one is kept) and the
//!   resume record grows;
//! - exit 33 halves the shard and the rest (with one `Notify` naming the suggested `target_shard_size`);
//! - after the last shard: S8a (local repositories found in infos), the target graph, the model (persisted for T3 and
//!   `model.write`), the model files under the ownership ledger (`ModelWritten`), the sync diagnostics and status.
//!
//! Partial syncs (`Patterns`, `Paths`) analyse only their targets and merge them per target with the previous sync
//! (aspect records in the store; the model is rebuilt over both, [`finish_sync`]).

use super::bazel::{self, BepSink, Command};
use super::diags::{self, BuildFailures};
use super::infos_pool::{InfoError, InfoPool};
use super::prep::{self, PrepCx, PrepError, Prepared};
use super::scope::{self, Scope};
use super::shards::{Plan, ResumeFiles, ResumeHeader, ShardItems};
use super::{Ctx, action, group_thousands, model, plural, repos};
use crate::lanes::{Audience, JobClass, JobSpec, LaneChoice, Prio};
use crate::server::RootConsent;
use gd_bazel_cli::{self as cli, BazelStatus, Cmd, Targets};
use gd_bep::tail::TailItem;
use gd_bep::{BepFile, BepModel, Payload};
use gd_label::patterns::TargetPattern;
use gd_proto::{Event, JobId, JobKind, Level, Outcome, Phase, Priority, UiAction};
use gd_store::CancelToken;
use gd_sync::graph::{Roots, TargetGraph};
use gd_sync::paths::PathResolver;
use gd_sync::reduce::InfoSummary;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// "Sync anyway" window after the closure guard fired.
pub const GUARD_OVERRIDE: Duration = Duration::from_secs(600);
/// `AnalysisReady.files` lists at most this many files (more → empty = "everything").
const READY_FILES: usize = 1_000;
/// Onboarding flags (`RootMeta::onboarding`).
const FLAG_FIRST_SYNC: &str = "first-sync-notified";
const FLAG_FORMATTER_HINT: &str = "formatter-hint";

/// What to sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// The project-view scope; `build` = also `intellij-build` ("Build and Sync").
    Full {
        /// Build outputs.
        build: bool,
    },
    /// These patterns (partial sync).
    Patterns(Vec<String>),
    /// The targets owning these workspace-relative paths (partial sync).
    Paths(Vec<String>),
    /// "Build generated sources" (docs/DESIGN-v4-lsp.md §2.1, WP46): a partial sync of exactly these labels that also
    /// builds `intellij-build` (annotation-processing and KSP output; `gd-gensrc` is part of every sync).
    Generated(Vec<String>),
}

/// A sync request.
#[derive(Debug, Clone)]
pub struct Request {
    /// Root.
    pub root: String,
    /// The requesting session's consent of the root.
    pub consent: RootConsent,
    /// Mode.
    pub mode: Mode,
    /// User-initiated (P0 instead of P2).
    pub interactive: bool,
    /// Requesting session.
    pub session: u64,
}

/// Starts a sync job (one per root: a running sync's id is returned instead).
pub fn start(ctx: &Arc<Ctx>, req: Request) -> std::io::Result<JobId> {
    let kind = match req.mode {
        Mode::Full { .. } => JobKind::Sync,
        _ => JobKind::PartialSync,
    };
    let title = match &req.mode {
        Mode::Full { build: true } => "Build and sync".to_string(),
        Mode::Full { build: false } => "Sync".to_string(),
        Mode::Patterns(p) | Mode::Paths(p) => match p.as_slice() {
            [one] => format!("Partial sync {one}"),
            many => format!("Partial sync ({} items)", many.len()),
        },
        Mode::Generated(p) => match p.as_slice() {
            [one] => format!("Build generated sources for {one}"),
            many => format!("Build generated sources ({} targets)", many.len()),
        },
    };
    let prio = if req.interactive { Priority::P0Interactive } else { Priority::P2Background };
    let root = req.root.clone();
    super::selfcheck::purge_legacy_reports(std::path::Path::new(&root));
    // Check and register under the root's lock: two concurrent requests start one sync.
    let reserved = ctx.with_root(&root, |e| match e.t2 {
        Some(j) => Err(j),
        None => {
            let (job, cancel) = ctx.jobs.add(kind, &title, prio, &root, req.session, super::jobs::Owner::Native);
            e.t2 = Some(job);
            Ok((job, cancel))
        }
    });
    let (job, cancel) = match reserved {
        Ok(r) => r,
        Err(running) => return Ok(running),
    };
    let to = Ctx::audience(&root, Some(req.session));
    ctx.job_started(job, kind, &title, to, req.session);
    let c = ctx.clone();
    let spawned = std::thread::Builder::new().name("gd-t2".into()).spawn(move || {
        // The model step and the aspect commits are CPU work beside editor-class queries (§5.2, S-18).
        crate::sys::set_background_qos();
        let root = req.root.clone();
        let mut s = Sync { ctx: c.clone(), req, job, kind, cancel, log: Vec::new() };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.run()));
        if r.is_err() {
            let id = crate::lifecycle::log::line(&format!("t2: sync job {job} panicked"));
            s.end(false, Outcome::Failed { msg: format!("internal error (log line {id})") }, "Bazel: sync failed", "");
        }
        c.with_root(&root, |e| {
            if e.t2 == Some(job) {
                e.t2 = None;
            }
        });
    });
    if let Err(e) = spawned {
        ctx.with_root(&root, |e| e.t2 = None);
        ctx.jobs.finish(job);
        return Err(e);
    }
    Ok(job)
}

/// The info files of one shard's BEP (`targetCompleted` → `intellij-info` output group → named-set closure), sent
/// to the info pool as they appear; every other event goes into a per-shard `BepModel` (roots, failures, exit).
struct ShardBep<'a> {
    pool: &'a mut InfoPool,
    resolver: Arc<PathResolver>,
    exec_root: String,
    tag: u64,
    sets: HashMap<String, (Vec<BepFile>, Vec<String>)>,
    visited: HashSet<String>,
    wanted: HashSet<String>,
    dispatched: HashSet<String>,
    model: BepModel,
    finished: bool,
    too_large: u64,
    paths: Vec<String>,
    /// Named-set ids of the `gd-gensrc` output groups (resolved after the build, [`ShardBep::gensrc_records`]).
    gensrc_sets: Vec<String>,
}

impl ShardBep<'_> {
    /// The companion aspect's record files (absolute) of the `gd-gensrc` output groups seen.
    fn gensrc_records(&self) -> Vec<String> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut queue: Vec<&str> = self.gensrc_sets.iter().map(String::as_str).collect();
        while let Some(id) = queue.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some((files, children)) = self.sets.get(id) else { continue };
            for f in files {
                if let Some(p) = gd_bep::file_path(f, &self.exec_root)
                    && p.ends_with(gd_sync::gensrc::RECORD_SUFFIX)
                {
                    out.insert(p);
                }
            }
            queue.extend(children.iter().map(String::as_str));
        }
        out.into_iter().collect()
    }
    fn dispatch_set(&mut self, id: String) {
        let mut queue = vec![id];
        while let Some(id) = queue.pop() {
            if self.visited.contains(&id) {
                continue;
            }
            let Some((files, children)) = self.sets.get(&id).cloned() else {
                self.wanted.insert(id);
                continue;
            };
            self.visited.insert(id);
            for f in files {
                if let Some(p) = gd_bep::file_path(&f, &self.exec_root)
                    && self.dispatched.insert(p.clone())
                {
                    self.pool.submit(self.tag, p.clone(), &self.resolver);
                    self.paths.push(p);
                }
            }
            queue.extend(children);
        }
    }
}

impl BepSink for ShardBep<'_> {
    fn attempt(&mut self, attempt: u32) {
        self.tag = (self.tag & !0xffff) | u64::from(attempt & 0xffff);
        self.sets.clear();
        self.visited.clear();
        self.wanted.clear();
        self.dispatched.clear();
        self.model = BepModel::new();
        self.finished = false;
        self.too_large = 0;
        self.paths.clear();
        self.gensrc_sets.clear();
    }

    fn items(&mut self, items: Vec<TailItem>) {
        for it in items {
            match it {
                TailItem::Event(e) => match e.payload {
                    Payload::NamedSet { id, files, file_sets } => {
                        let want = self.wanted.remove(&id);
                        self.sets.insert(id.clone(), (files, file_sets));
                        if want {
                            self.dispatch_set(id);
                        }
                    }
                    Payload::TargetCompleted { ref output_groups, .. } => {
                        let ids: Vec<String> = output_groups
                            .iter()
                            .filter(|(n, _, _)| n == "intellij-info")
                            .flat_map(|(_, s, _)| s.iter().cloned())
                            .collect();
                        self.gensrc_sets.extend(
                            output_groups
                                .iter()
                                .filter(|(n, _, _)| n == gd_sync::gensrc::OUTPUT_GROUP)
                                .flat_map(|(_, s, _)| s.iter().cloned()),
                        );
                        for id in ids {
                            self.dispatch_set(id);
                        }
                        self.model.apply(&e);
                    }
                    _ => self.model.apply(&e),
                },
                TailItem::Finished => self.finished = true,
                TailItem::TooLarge { .. } => self.too_large += 1,
                TailItem::Skipped { .. } => {}
            }
        }
    }
}

struct Sync {
    ctx: Arc<Ctx>,
    req: Request,
    job: JobId,
    kind: JobKind,
    cancel: Arc<AtomicBool>,
    log: Vec<String>,
}

/// How a shard ended.
enum ShardEnd {
    Ok,
    Cancelled,
    Failed(String, Vec<UiAction>),
}

impl Sync {
    fn to(&self) -> Audience {
        Ctx::audience(&self.req.root, Some(self.req.session))
    }

    fn root(&self) -> &str {
        &self.req.root
    }

    fn note(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.ctx.output(self.job, self.to(), &format!("[gleisdreieck] {msg}\n"));
        self.log.push(msg);
    }

    fn status(&self, text: &str, tooltip: &str, phase: Phase, busy: bool) {
        self.ctx.status(self.root(), text, tooltip, phase, busy);
    }

    fn notify(&self, level: Level, title: &str, body: &str, actions: Vec<UiAction>, key: Option<&str>) {
        self.ctx.notify(Audience::Root(self.root().to_string()), level, title, body, actions, key);
    }

    fn end(&mut self, ok: bool, outcome: Outcome, text: &str, tooltip: &str) {
        if !text.is_empty() {
            self.status(text, tooltip, Phase::Ready, false);
        }
        // The root is free before `JobFinished` goes out: a client that starts the next sync on that event gets a new
        // job, not this finished one.
        let job = self.job;
        self.ctx.with_root(&self.req.root, |e| {
            if e.t2 == Some(job) {
                e.t2 = None;
            }
        });
        self.ctx.job_finished(self.job, self.kind, ok, outcome, self.to());
    }

    fn fail(&mut self, title: &str, body: &str, actions: Vec<UiAction>, diags: Vec<gd_bep::diagnostics::BuildDiag>) {
        self.ctx.publish_diags(self.root(), gd_proto::DiagSet::Sync, diags::group(diags));
        self.notify(Level::Error, title, body, actions, None);
        let short: String = body.lines().next().unwrap_or(body).chars().take(300).collect();
        self.end(false, Outcome::Failed { msg: short.clone() }, "Bazel: sync failed", &short);
    }

    fn cancelled(&mut self) {
        self.note("sync cancelled; the committed shards are kept");
        self.end(false, Outcome::Cancelled, "Bazel: cancelled", "The sync was cancelled; the previous sync is kept.");
    }

    fn build(&self) -> bool {
        matches!(self.req.mode, Mode::Full { build: true }) || self.req.consent.settings.wire.build_on_sync
    }

    /// The patterns of a partial sync.
    fn partial_patterns(list: &[String]) -> Vec<TargetPattern> {
        list.iter().filter_map(|s| gd_label::patterns::parse_pattern(s).ok()).collect()
    }

    fn prio(&self) -> Prio {
        if self.req.interactive { Prio::P0 } else { Prio::P2 }
    }

    fn run(&mut self) {
        self.status("Bazel: syncing", "Preparing the analysis sync", Phase::Syncing { shard: 0, shards: 0 }, true);
        let cached = self.ctx.with_root(self.root(), |e| e.prepared.clone());
        let consent = self.req.consent.clone();
        let cancel = self.cancel.clone();
        let mut px = PrepCx {
            ctx: &self.ctx,
            root: &self.req.root,
            consent: &consent,
            job: self.job,
            kind: self.kind,
            session: Some(self.req.session),
            priority: self.prio(),
            cancel: &cancel,
            full: matches!(self.req.mode, Mode::Full { .. }),
            log: Vec::new(),
            diags: Vec::new(),
        };
        let prepared = prep::prepare(&mut px, cached.as_deref());
        let mut sync_diags = std::mem::take(&mut px.diags);
        drop(px);
        let p = match prepared {
            Ok(p) => Arc::new(p),
            Err(PrepError::Cancelled) => return self.cancelled(),
            Err(PrepError::QueryOnly(tip)) => {
                self.ctx.publish_diags(self.root(), gd_proto::DiagSet::Sync, diags::group(sync_diags));
                self.end(true, Outcome::QueryOnly, "Bazel: synced (query only)", &tip);
                return;
            }
            Err(PrepError::Failed { title, body, actions }) => return self.fail(&title, &body, actions, sync_diags),
        };
        self.ctx.with_root(self.root(), |e| e.prepared = Some(p.clone()));
        let Some(snap) = self.ctx.index.snapshot() else {
            return self.fail(
                "Bazel sync failed",
                "The target index is not ready yet (indexing has not finished); sync again when it is.",
                vec![action("Retry", "sync")],
                sync_diags,
            );
        };
        // ---- scope
        let patterns: Vec<TargetPattern> = match &self.req.mode {
            Mode::Full { .. } => p.patterns.clone(),
            Mode::Patterns(list) | Mode::Generated(list) => Self::partial_patterns(list),
            Mode::Paths(paths) => {
                let t = CancelToken::new();
                let mut out = Vec::new();
                for path in paths {
                    let rel = gd_core::paths::normalize(path.trim_start_matches('/'));
                    for id in snap.owners(&rel, &t).unwrap_or_default() {
                        if let Some(l) = snap.label(id) {
                            out.push(TargetPattern { exclude: false, text: scope::bazel_label(&l) });
                        }
                    }
                }
                out
            }
        };
        if !patterns.iter().any(|t| !t.exclude) {
            return self.fail(
                "Bazel sync failed",
                "No indexed target owns these files or matches these patterns.",
                Vec::new(),
                sync_diags,
            );
        }
        let allow_manual = p.view.view().allow_manual_targets_sync;
        // Apparent repository names select the index's canonically keyed external targets.
        let mut sc = scope::compute(&snap, &scope::canonical_patterns(&patterns, &p.mapping), allow_manual);
        let large = consent.settings.workspace.large_repo_targets.max(1);
        let token = CancelToken::new();
        let est = scope::estimate(&snap, &sc.ids, p.view.view().import_depth, large, &token);
        self.note(format!(
            "scope: {} targets ({} patterns passed through), analysis closure {}{}",
            group_thousands(est.scope),
            sc.external.len(),
            if est.capped { "> " } else { "≈ " },
            group_thousands(est.closure)
        ));
        if matches!(self.req.mode, Mode::Full { .. }) {
            let view_missing = p.view.created_default;
            let whole = scope::whole_repo(&patterns);
            let total = snap.stats().targets;
            if let Some(reason) = scope::guard(&est, large, view_missing, whole, total) {
                let anyway = self.req.interactive
                    && self.ctx.with_root(self.root(), |e| {
                        e.guard.is_some_and(|(t, k)| k == sc.key && t.elapsed() < GUARD_OVERRIDE)
                    });
                if anyway {
                    self.note(format!("{reason} — [Sync anyway]: starting"));
                } else {
                    self.ctx.with_root(self.root(), |e| e.guard = Some((Instant::now(), sc.key)));
                    self.note(format!("sync not started: {reason}"));
                    self.ctx.publish_diags(self.root(), gd_proto::DiagSet::Sync, diags::group(sync_diags));
                    self.notify(
                        Level::Warning,
                        "Analysis scope too large",
                        &reason,
                        scope::guard_actions(),
                        Some("closure-guard"),
                    );
                    self.end(false, Outcome::TooLarge, "Bazel: scope too large for analysis", &reason);
                    return;
                }
            }
        }
        sc.ensure_labels(&snap);
        self.run_shards(&p, &snap, &patterns, &sc, &mut sync_diags);
    }

    #[allow(clippy::too_many_lines)]
    fn run_shards(
        &mut self,
        p: &Arc<Prepared>,
        snap: &Arc<gd_store::Snapshot>,
        patterns: &[TargetPattern],
        sc: &Scope,
        sync_diags: &mut Vec<gd_bep::diagnostics::BuildDiag>,
    ) {
        let full = matches!(self.req.mode, Mode::Full { .. });
        let build = self.build();
        let resume_files = ResumeFiles::new(&self.ctx.cfg.state_dir, self.root());
        let resumed = full
            .then(|| resume_files.load())
            .flatten()
            .filter(|r| r.header.key == sc.key && r.header.build == build && r.header.root == self.req.root);
        let threshold = self.ctx.cfg.shard_threshold;
        let configured = self.req.consent.settings.wire.target_shard_size as usize;
        let view_size = p.view.view().target_shard_size as usize;
        let start_size = if configured > 0 {
            configured
        } else if p.view.view().shard_sync && view_size > 0 {
            view_size
        } else {
            super::shards::DEFAULT_SHARD
        };
        let mut header = ResumeHeader {
            root: self.req.root.clone(),
            key: sc.key,
            build,
            size: start_size,
            started_ms: crate::config::now_ms(),
            ..ResumeHeader::default()
        };
        // Summaries are committed per shard and read back from the store for the model: only their labels stay in
        // memory during the shards (a summary is ≈ 2–4 KiB in memory; R100k would hold ≈ 400 MiB).
        let mut summary_labels: BTreeSet<String> = BTreeSet::new();
        let mut unstored: BTreeMap<String, InfoSummary> = BTreeMap::new();
        let mut roots: BTreeSet<String> = BTreeSet::new();
        let mut done: BTreeSet<String> = BTreeSet::new();
        if let Some(r) = &resumed {
            header = r.header.clone();
            done = r.done.clone();
            roots.extend(r.roots.iter().cloned());
            let mut missing = 0usize;
            for l in &r.summaries {
                if snap.aspect(l).ok().flatten().is_some() {
                    summary_labels.insert(l.clone());
                } else {
                    missing += 1;
                }
            }
            self.note(format!(
                "resuming the interrupted sync at shard {}/{} ({} targets done, {} summaries kept{})",
                header.shards_done.saturating_add(1),
                header.shards_total.max(header.shards_done.saturating_add(1)),
                done.len(),
                summary_labels.len(),
                if missing > 0 { format!(", {missing} missing") } else { String::new() }
            ));
        }
        let mut plan = if sc.len() <= threshold && done.is_empty() {
            let texts: Vec<String> =
                patterns.iter().map(|t| if t.exclude { format!("-{}", t.text) } else { t.text.clone() }).collect();
            Plan::single(texts)
        } else {
            let large = self.req.consent.settings.workspace.large_repo_targets.max(1);
            let cap = (sc.ids.len() as u64).saturating_mul(4).max(large.saturating_mul(2));
            let topo = snap.closure_topo(&sc.ids, cap, &CancelToken::new()).unwrap_or_default();
            let rank: HashMap<gd_store::TargetId, u64> =
                topo.into_iter().enumerate().map(|(i, id)| (id, i as u64)).collect();
            let labels: Vec<(String, u64)> = sc
                .ids
                .iter()
                .zip(&sc.labels)
                .filter(|(_, l)| !done.contains(*l))
                .map(|(id, l)| (l.clone(), rank.get(id).copied().unwrap_or(u64::MAX / 2)))
                .collect();
            let ext: Vec<String> = sc.external.iter().filter(|e| !done.contains(*e)).cloned().collect();
            Plan::sharded(labels, ext, header.size.max(1))
        };
        if resumed.is_none() && full {
            header.shards_total = u32::try_from(plan.estimated_total()).unwrap_or(u32::MAX);
            if let Err(e) = resume_files.begin(&header) {
                self.note(format!("cannot write the resume record: {e}"));
            }
        }
        let resolver = Arc::new(PathResolver::from_info(&p.info, &p.mapping));
        let mut pool = match InfoPool::new(self.ctx.cfg.info_threads) {
            Ok(pl) => pl,
            Err(e) => {
                return self.fail(
                    "Bazel sync failed",
                    &format!("cannot start the info pool: {e}"),
                    Vec::new(),
                    std::mem::take(sync_diags),
                );
            }
        };
        let h = gd_proto::paths::hash16(self.root());
        let bep_path = self.ctx.cfg.state_dir.join("bep").join(format!("t2-{h}.json"));
        let shard_dir = self.ctx.cfg.state_dir.join("shards");
        let mut groups: Vec<&str> = if build { vec!["intellij-info", "intellij-build"] } else { vec!["intellij-info"] };
        if matches!(self.req.mode, Mode::Generated(_)) && !groups.contains(&"intellij-build") {
            groups.push("intellij-build");
        }
        let mut gensrc_records: BTreeSet<String> = BTreeSet::new();
        self.first_gensrc_notice(p);
        let mut failures = BuildFailures::default();
        let mut info_paths: Vec<String> = Vec::new();
        let (mut unreadable, mut invalid) = (0u32, 0u32);
        let mut bep_incomplete = false;
        let mut too_large_events = 0u64;
        let mut build_error = false;
        let mut oom_noted = false;
        let base_done = header.shards_done;
        let mut shard_no = 0u32;
        while let Some(items) = plan.next_shard() {
            if self.cancel.load(Ordering::Relaxed) {
                return self.cancelled();
            }
            shard_no += 1;
            let k = base_done.saturating_add(shard_no);
            let total = (base_done as usize + plan.estimated_total()).max(k as usize) as u32;
            header.shards_total = total;
            self.status(
                &format!("Bazel: syncing {k}/{total}"),
                &format!("Analysing {} targets", items.len()),
                Phase::Syncing { shard: k, shards: total },
                true,
            );
            self.ctx.emit(
                self.to(),
                Event::JobProgress {
                    job: self.job,
                    phase: "shard".into(),
                    done: u64::from(k - 1),
                    total: Some(u64::from(total)),
                },
            );
            let file = shard_dir.join(format!("t2-{h}-{k}.txt"));
            let mut spec = JobSpec::new(self.kind, format!("Sync shard {k}/{total}"), self.prio());
            spec.class = JobClass::T2Shard;
            spec.lane = LaneChoice::Main;
            spec.root = Some(self.req.root.clone());
            spec.session = Some(self.req.session);
            let a = match aspect_build(
                &self.ctx,
                AspectCx {
                    p,
                    items: &items,
                    groups: &groups,
                    spec,
                    bep: &bep_path,
                    file: &file,
                    job: self.job,
                    tag: u64::from(k) << 16,
                    to: self.to(),
                },
                &mut pool,
                &resolver,
                &self.cancel,
            ) {
                Ok(a) => a,
                Err(e) => return self.fail("Bazel sync failed", &e, Vec::new(), std::mem::take(sync_diags)),
            };
            for l in &a.log {
                self.note(l.clone());
            }
            unreadable += a.unreadable;
            invalid += a.invalid;
            let AspectRun { run, model, finished, too_large: tl, paths, summaries: shard_summaries, gensrc, .. } = a;
            gensrc_records.extend(gensrc);
            let status = a_status(&run, &model);
            too_large_events += tl;
            let end = if run.was_cancelled() {
                ShardEnd::Cancelled
            } else {
                match status {
                    BazelStatus::Success
                    | BazelStatus::NoTests
                    | BazelStatus::QueryPartial
                    | BazelStatus::TestsFailed
                        if !finished && tl == 0 && model.exit().is_none() =>
                    {
                        bep_incomplete = true;
                        ShardEnd::Failed(
                            "The sync build finished but its build event file is incomplete or unreadable; the \
                             committed shards are kept."
                                .into(),
                            vec![action("Show log", "show-log"), action("Retry", "sync")],
                        )
                    }
                    BazelStatus::Success
                    | BazelStatus::NoTests
                    | BazelStatus::QueryPartial
                    | BazelStatus::TestsFailed => ShardEnd::Ok,
                    BazelStatus::BuildError if !shard_summaries.is_empty() || tl > 0 => {
                        build_error = true;
                        ShardEnd::Ok
                    }
                    BazelStatus::BuildError => {
                        let first = run.first_error().unwrap_or_else(|| run.exit_text());
                        ShardEnd::Failed(
                            format!(
                                "The sync build failed without producing target information ({first}); the committed shards are kept."
                            ),
                            vec![action("Show log", "show-log"), action("Retry", "sync")],
                        )
                    }
                    BazelStatus::Oom => {
                        if plan.halve(items.clone()) {
                            header.size = plan.size;
                            if !oom_noted {
                                oom_noted = true;
                                self.notify(
                                    Level::Warning,
                                    "Bazel ran out of memory",
                                    &format!(
                                        "Bazel ran out of memory (exit 33); the sync continues with smaller shards. \
                                         Set targetShardSize (or target_shard_size in the project view) to {} to \
                                         start with that size.",
                                        plan.size
                                    ),
                                    vec![action("Open settings", "open-settings")],
                                    Some("t2-oom"),
                                );
                            }
                            self.note(format!(
                                "exit 33 (out of memory): shard split, next shards ≤ {} targets",
                                plan.size
                            ));
                            let _ = std::fs::remove_file(&bep_path);
                            continue;
                        }
                        ShardEnd::Failed(
                            "Bazel ran out of memory (exit 33) on a single target. Increase Bazel's heap \
                             (--host_jvm_args=-Xmx…) or narrow the project view."
                                .into(),
                            vec![action("Open project view", "open-project-view"), action("Show log", "show-log")],
                        )
                    }
                    BazelStatus::Cancelled | BazelStatus::Killed => ShardEnd::Cancelled,
                    BazelStatus::BadCommandLine => {
                        let first = run.first_error().unwrap_or_else(|| run.exit_text());
                        let body = match &p.unsupported {
                            Some(v) => format!("Bazel {v} is not supported: {first}"),
                            None => format!("Bazel rejected the sync command line: {first}"),
                        };
                        ShardEnd::Failed(
                            body,
                            vec![action("Show log", "show-log"), action("Open project view", "open-project-view")],
                        )
                    }
                    BazelStatus::RemoteCacheEvicted => ShardEnd::Failed(
                        "The remote cache evicted outputs twice (exit 39); the committed shards are kept.".into(),
                        vec![action("Retry", "sync")],
                    ),
                    BazelStatus::Fatal | BazelStatus::LockHeld => ShardEnd::Failed(
                        format!("Bazel failed: {}", run.first_error().unwrap_or_else(|| run.exit_text())),
                        vec![action("Show log", "show-log"), action("Retry", "sync")],
                    ),
                }
            };
            match end {
                ShardEnd::Cancelled => return self.cancelled(),
                ShardEnd::Failed(body, actions) => {
                    if bep_incomplete {
                        self.note("build event file incomplete");
                    }
                    return self.fail("Bazel sync failed", &body, actions, std::mem::take(sync_diags));
                }
                ShardEnd::Ok => {}
            }
            // ---- commit the shard
            let shard_summaries = {
                let now = self.ctx.index.snapshot();
                let prior = |l: &str| {
                    if !summary_labels.contains(l) && !unstored.contains_key(l) {
                        return None;
                    }
                    unstored.get(l).cloned().or_else(|| now.as_ref().and_then(|s| s.aspect(l).ok().flatten()))
                };
                merge_same_label(shard_summaries, &prior)
            };
            let labels: Vec<String> = shard_summaries.iter().map(|s| s.label.clone()).collect();
            let mut ready: BTreeSet<String> = BTreeSet::new();
            for s in &shard_summaries {
                for src in &s.srcs {
                    if ready.len() > READY_FILES {
                        break;
                    }
                    if let Some(rel) = src.workspace_rel() {
                        ready.insert(rel.to_string());
                    }
                }
            }
            let stored = match self.ctx.index.put_aspect(shard_summaries.clone()) {
                Ok(ag) => {
                    let files = if ready.len() > READY_FILES { Vec::new() } else { ready.into_iter().collect() };
                    self.ctx.emit(Audience::All, Event::AnalysisReady { aspect_gen: ag, files });
                    true
                }
                Err(e) => {
                    self.note(format!("cannot commit the shard's aspect records: {e}"));
                    false
                }
            };
            let shard_roots = model.root_labels();
            failures.extend(diags::build_failures(
                &model,
                &p.info.workspace,
                &p.info.execution_root,
                Some(snap),
                Vec::new(),
            ));
            drop(model);
            for s in shard_summaries {
                summary_labels.insert(s.label.clone());
                if stored {
                    // Merged into the committed record (`merge_same_label`).
                    unstored.remove(&s.label);
                } else {
                    unstored.insert(s.label.clone(), s);
                }
            }
            roots.extend(shard_roots.iter().cloned());
            info_paths.extend(paths);
            let done_items: Vec<String> = match &items {
                ShardItems::Labels(v) | ShardItems::Patterns(v) => v.clone(),
            };
            header.shards_done = k;
            header.errors = failures.errors;
            if full && let Err(e) = resume_files.shard_done(&header, &done_items, &labels, &shard_roots) {
                self.note(format!("cannot update the resume record: {e}"));
            }
            let _ = std::fs::remove_file(&bep_path);
            plan.adapt(items.len(), run.wall, self.ctx.cfg.shard_target);
            header.size = plan.size;
        }
        if unreadable > 0 || invalid > 0 {
            self.note(format!("{unreadable} info files unreadable, {invalid} invalid"));
        }
        if !info_paths.is_empty() && summary_labels.is_empty() {
            return self.fail(
                "Bazel sync failed",
                "None of the aspect's info files could be read; the previous sync is kept.",
                vec![action("Show log", "show-log"), action("Retry", "sync")],
                std::mem::take(sync_diags),
            );
        }
        // ---- S8a: local repositories seen in infos but not in the mapping
        let mut p = (**p).clone();
        let mut resolver = resolver;
        if p.info.semantics.bzlmod(p.info.release.as_ref()) {
            let unknown = unknown_repos_of(summary_labels.iter().map(String::as_str), &p.mapping, &p.nonlocal);
            if !unknown.is_empty() {
                let names: Vec<String> =
                    unknown.into_iter().take(repos::MAX_UNKNOWN_REPOS).map(|r| format!("@@{r}")).collect();
                let consent = self.req.consent.clone();
                let cancel = self.cancel.clone();
                let mut px = PrepCx {
                    ctx: &self.ctx,
                    root: &self.req.root,
                    consent: &consent,
                    job: self.job,
                    kind: self.kind,
                    session: Some(self.req.session),
                    priority: self.prio(),
                    cancel: &cancel,
                    full,
                    log: Vec::new(),
                    diags: Vec::new(),
                };
                let show = match prep::show_repos(&mut px, &p.info, &names, &mut p.degraded) {
                    Ok(s) => s,
                    Err(_) => {
                        drop(px);
                        return self.cancelled();
                    }
                };
                drop(px);
                let info = p.info.clone();
                let new_local = repos::add_show_results(&mut p.mapping, &mut p.nonlocal, &info, &show, &names);
                if new_local > 0 {
                    self.note(format!("{new_local} local repositories discovered: reading the info files again"));
                    resolver = Arc::new(PathResolver::from_info(&p.info, &p.mapping));
                    for path in &info_paths {
                        pool.submit(0, path.clone(), &resolver);
                    }
                    let mut again = Vec::new();
                    for (_, _, r) in pool.wait_all() {
                        if let Ok(s) = r {
                            again.push(s);
                        }
                    }
                    let again = merge_same_label(again, &|_| None);
                    if !again.is_empty() {
                        match self.ctx.index.put_aspect(again.clone()) {
                            Ok(_) => {
                                for s in &again {
                                    unstored.remove(&s.label);
                                }
                            }
                            Err(e) => {
                                self.note(format!("cannot commit the re-read aspect records: {e}"));
                                for s in again {
                                    unstored.insert(s.label.clone(), s);
                                }
                            }
                        }
                    }
                }
                let pa = Arc::new(p.clone());
                self.ctx.with_root(self.root(), |e| e.prepared = Some(pa));
            }
        }
        drop(pool);
        // ---- S8b–S11
        let outcome = if build_error || too_large_events > 0 {
            Outcome::Partial { errors: failures.errors.max(u32::from(build_error)) }
        } else {
            Outcome::Complete
        };
        if too_large_events > 0 {
            self.note(format!("{too_large_events} BEP events exceeded 64 MiB and were not read"));
        }
        let new_summaries: Vec<InfoSummary> = unstored.into_values().collect();
        let new_labels: Vec<String> = summary_labels.into_iter().collect();
        let new_roots: Vec<String> = roots.into_iter().collect();
        let scope_targets = sc.ids.len() as u64;
        let result = finish_sync(
            &self.ctx,
            FinishCx {
                root: &self.req.root,
                consent: &self.req.consent,
                prepared: &p,
                resolver: &resolver,
                job: self.job,
                session: self.req.session,
                partial: !full,
                built: build,
                gensrc: &gensrc_records.into_iter().collect::<Vec<_>>(),
                gensrc_complete: resumed.is_none() && !build_error && too_large_events == 0 && !bep_incomplete,
            },
            new_labels,
            new_summaries,
            new_roots,
        );
        match result {
            Ok(mut fin) => {
                for l in &fin.log {
                    self.note(l.clone());
                }
                // 0.2.2: the jars the language servers need, then the files again (one kick, no Build and Sync).
                let s = &self.req.consent.settings.wire;
                let may = self.req.consent.may_write_project();
                if fin.model.java.is_none() {
                    let _ = self.ctx.update_meta(self.root(), |mm| mm.jars_missing = None);
                } else if s.write_eclipse && may && !self.cancel.load(Ordering::Relaxed) {
                    let want = model::Want {
                        eclipse: s.write_eclipse && may,
                        pyright: s.write_pyright && may,
                        explicit: false,
                    };
                    let lj = super::libjars::run(
                        &super::libjars::Cx {
                            ctx: &self.ctx,
                            root: &self.req.root,
                            p: &p,
                            job: self.job,
                            kind: self.kind,
                            prio: self.prio(),
                            session: self.req.session,
                            to: self.to(),
                            cancel: &self.cancel,
                            want,
                        },
                        &mut fin.model,
                    );
                    for l in lj.log {
                        self.note(l);
                    }
                    let (missing, total) = lj.missing;
                    let _ = self.ctx.update_meta(self.root(), |mm| mm.jars_missing = Some((missing, total)));
                    if lj.cancelled {
                        // The sync itself is committed: only the jar build stopped (the files list what exists).
                        self.note("library-jar build cancelled; the sync is kept");
                    }
                }
                if full {
                    resume_files.clear();
                }
                let _ = self.ctx.update_meta(self.root(), |m| {
                    if full {
                        m.synced_targets = scope_targets;
                    }
                    m.last_sync_ms = Some(crate::config::now_ms());
                    m.partial = outcome != Outcome::Complete;
                    m.bazel_release = p.info.release.as_ref().map(ToString::to_string);
                    m.prefix = p.prefix.clone();
                    m.built = build;
                });
                if full {
                    self.onboarding(scope_targets);
                }
                sync_diags.extend(failures.diags);
                for u in failures.unplaced.iter().take(20) {
                    self.note(format!(
                        "build failure without a BUILD location: {}",
                        u.lines().next().unwrap_or_default()
                    ));
                }
                self.ctx.publish_diags(self.root(), gd_proto::DiagSet::Sync, diags::group(std::mem::take(sync_diags)));
                self.ctx.with_root(self.root(), |e| e.runconfigs = None);
                self.ctx.emit(
                    Audience::Root(self.root().to_string()),
                    Event::RunConfigsChanged { generation: snap.generation() },
                );
                let mut tip = format!("Info source: output base ({})", p.info.output_base);
                for d in &p.degraded {
                    tip.push_str(&format!(" · {d}"));
                }
                if let Some(n) = &fin.model_note {
                    tip.push_str(&format!(" · {n}"));
                }
                if let Some(l) = &fin.lsp_line {
                    tip.push_str(&format!("\n{l}"));
                }
                let (text, tooltip) = match &outcome {
                    Outcome::Partial { .. } if too_large_events > 0 => {
                        self.notify(
                            Level::Warning,
                            "Build events too large",
                            &format!("{too_large_events} BEP events exceeded 64 MiB; target information is missing."),
                            vec![action("Open project view", "open-project-view")],
                            None,
                        );
                        ("Bazel: synced (partial)".to_string(), tip)
                    }
                    Outcome::Partial { errors } => {
                        let e = plural(u64::from(*errors), "error");
                        self.notify(
                            Level::Warning,
                            &format!("Bazel sync finished with {e}"),
                            "Some targets failed to build; their information may be incomplete. The problems are \
                             listed as warnings.",
                            vec![action("Show log", "show-log")],
                            None,
                        );
                        (format!("Bazel: synced with {e}"), tip)
                    }
                    _ => ("Bazel: synced".to_string(), format!("Last sync just now · {tip}")),
                };
                self.end(true, outcome, &text, &tooltip);
            }
            Err(e) => self.fail("Bazel sync failed", &e, Vec::new(), std::mem::take(sync_diags)),
        }
    }

    /// docs/DESIGN-v4-lsp.md §5.1 decision 2: the first sync with generated sources may build protoc and the grpc
    /// plugins from source; say so (once per project) instead of looking stuck.
    fn first_gensrc_notice(&mut self, p: &Prepared) {
        const FLAG: &str = "gensrc-first-build";
        if p.gensrc.is_none() || self.ctx.meta(self.root()).onboarding.get(FLAG).copied().unwrap_or(false) {
            return;
        }
        let _ = self.ctx.update_meta(self.root(), |m| {
            m.onboarding.insert(FLAG.into(), true);
        });
        let msg = "The first sync with generated sources also builds the code generators (protoc and its plugins, \
                   from source when the repository does so). That can take several minutes once; later syncs reuse \
                   them. Setting generatedSources = off skips generated sources.";
        self.note("generated sources: first build; protoc and its plugins may be compiled (several minutes once)");
        self.status(
            "Bazel: syncing (first build of generated sources)",
            msg,
            Phase::Syncing { shard: 0, shards: 0 },
            true,
        );
        self.notify(Level::Info, "Building generated sources for the first time", msg, Vec::new(), Some(FLAG));
    }

    /// The notifications after the first successful full sync (§4.1 step 5), once per project.
    fn onboarding(&mut self, targets: u64) {
        let meta = self.ctx.meta(self.root());
        if meta.onboarding.get(FLAG_FIRST_SYNC).copied().unwrap_or(false) {
            return;
        }
        let mut actions = vec![action("Apply recommended IDE settings", "apply-ide-settings")];
        if model::gitignore_update(self.root(), &meta.written).ok().flatten().is_some() {
            actions.push(action("Add generated files to .gitignore", "gitignore-add"));
        }
        actions.push(action("Open project view", "open-project-view"));
        self.notify(
            Level::Info,
            &format!("Bazel sync finished: {} targets", group_thousands(targets)),
            "Targets, run configurations and language-server files are up to date.",
            actions,
            None,
        );
        let hint = !meta.onboarding.get(FLAG_FORMATTER_HINT).copied().unwrap_or(false);
        if hint {
            self.notify(
                Level::Info,
                "Format BUILD and .bzl files with buildifier",
                "Select \"Bazel (gleisdreieck)\" under Settings › Editor › Code Style › Formatter › Plugin Formatters (or \
                 apply the recommended IDE settings) to format Starlark files with buildifier.",
                Vec::new(),
                None,
            );
        }
        let _ = self.ctx.update_meta(self.root(), |m| {
            m.onboarding.insert(FLAG_FIRST_SYNC.into(), true);
            m.onboarding.insert(FLAG_FORMATTER_HINT.into(), true);
        });
    }
}

/// S8a input from labels (`repos::unknown_repos` over the graph's labels): canonical repositories of `@@repo//`
/// labels that are neither local nor known to be non-local (`bazel_tools` never), sorted; empty in WORKSPACE mode.
pub fn unknown_repos_of<'a>(
    labels: impl Iterator<Item = &'a str>,
    m: &gd_label::RepoMapping,
    nonlocal: &BTreeSet<String>,
) -> Vec<String> {
    if m.mode == gd_label::RepoMode::Workspace {
        return Vec::new();
    }
    let mut out: BTreeSet<&str> = BTreeSet::new();
    for l in labels {
        let Some(rest) = l.strip_prefix("@@") else { continue };
        let Some((repo, _)) = rest.split_once("//") else { continue };
        if repo.is_empty() || repo == "bazel_tools" || m.local_repos.contains(repo) || nonlocal.contains(repo) {
            continue;
        }
        out.insert(repo);
    }
    out.into_iter().map(str::to_string).collect()
}

/// Inputs of one aspect build ([`aspect_build`]).
pub struct AspectCx<'a> {
    /// S1–S6.
    pub p: &'a Prepared,
    /// What to build.
    pub items: &'a ShardItems,
    /// Output groups.
    pub groups: &'a [&'a str],
    /// Scheduling.
    pub spec: JobSpec,
    /// BEP file.
    pub bep: &'a Path,
    /// Pattern file.
    pub file: &'a Path,
    /// Composite job (lanes jobs are recorded under it).
    pub job: JobId,
    /// Info-pool tag of the build (the attempt is added to its low 16 bits).
    pub tag: u64,
    /// Where the job's output goes.
    pub to: Audience,
}

/// What one aspect build produced.
pub struct AspectRun {
    /// The command.
    pub run: bazel::Run,
    /// The BEP (named sets excluded).
    pub model: BepModel,
    /// `lastMessage` seen.
    pub finished: bool,
    /// BEP lines over 64 MiB.
    pub too_large: u64,
    /// Info files read.
    pub paths: Vec<String>,
    /// Their summaries.
    pub summaries: Vec<InfoSummary>,
    /// Unreadable info files.
    pub unreadable: u32,
    /// Invalid info files.
    pub invalid: u32,
    /// Log lines.
    pub log: Vec<String>,
    /// Record files of the companion aspect's `gd-gensrc` group (absolute).
    pub gensrc: Vec<String>,
}

/// The status of an aspect build: the BEP `finished` exit code wins over the process status (HG).
pub fn a_status(run: &bazel::Run, model: &BepModel) -> BazelStatus {
    match model.exit() {
        Some((code, _)) => gd_bazel_cli::status_of(Some(code), Cmd::Build),
        None => run.status(),
    }
}

/// One aspect build (T2 shard or T3 batch): the v2.1 `sync_build` argv over a pattern file, the BEP tailed while
/// Bazel runs, info files parsed by the pool as they appear.
pub fn aspect_build(
    ctx: &Ctx,
    a: AspectCx<'_>,
    pool: &mut InfoPool,
    resolver: &Arc<PathResolver>,
    cancel: &AtomicBool,
) -> Result<AspectRun, String> {
    let p = a.p;
    let version = p.info.release.clone().unwrap_or(cli::FALLBACK_VERSION);
    // The companion aspect and its output group ride along (docs/DESIGN-v4-lsp.md §2.1).
    let ia = gd_sync::aspect::aspect_label(&p.aspect);
    let mut aspects: Vec<&str> = vec![ia.as_str()];
    let mut groups: Vec<&str> = a.groups.to_vec();
    if let Some(g) = &p.gensrc {
        aspects.push(g.as_str());
        groups.push(gd_sync::gensrc::OUTPUT_GROUP);
    }
    let inv = cli::sync_build_with(
        &p.common,
        &p.eff,
        &version,
        &aspects,
        &groups,
        p.view.view().allow_manual_targets_sync,
        Targets::PatternFile(a.file.to_string_lossy().to_string()),
        &a.bep.to_string_lossy(),
    )
    .map_err(|e| format!("Invalid sync command: {e}"))?;
    let mut cmd = Command::new(inv, a.spec);
    cmd.files.push((a.file.to_path_buf(), a.items.file_text()));
    cmd.bep = Some(a.bep.to_path_buf());
    cmd.stdout_max = 1 << 20;
    let mut log = Vec::new();
    let shown: Vec<String> = cmd.inv.argv().iter().map(|x| prep::shell_word(x)).collect();
    let line = format!("$ bazel {}", shown.join(" "));
    ctx.output(a.job, a.to.clone(), &format!("[gleisdreieck] {line}\n"));
    let (run, model, finished, too_large, paths, gensrc) = {
        let mut sink = ShardBep {
            pool,
            resolver: resolver.clone(),
            exec_root: p.info.execution_root.clone(),
            tag: a.tag,
            sets: HashMap::new(),
            visited: HashSet::new(),
            wanted: HashSet::new(),
            dispatched: HashSet::new(),
            model: BepModel::new(),
            finished: false,
            too_large: 0,
            paths: Vec::new(),
            gensrc_sets: Vec::new(),
        };
        let job = a.job;
        let run =
            bazel::run(&ctx.lanes, cmd, cancel, Some(&mut sink), &p.prefix, &mut |lj| ctx.jobs.add_lanes(job, lj));
        let gensrc = sink.gensrc_records();
        (run, sink.model, sink.finished, sink.too_large, sink.paths, gensrc)
    };
    let _ = std::fs::remove_file(a.file);
    let current = a.tag | u64::from(run.attempts & 0xffff);
    let (mut unreadable, mut invalid) = (0u32, 0u32);
    let mut summaries = Vec::new();
    for (t, path, r) in pool.wait_all() {
        if t != current {
            continue;
        }
        match r {
            Ok(s) => summaries.push(s),
            Err(InfoError::Read(_)) => unreadable += 1,
            Err(InfoError::Parse(e)) => {
                if invalid < 3 {
                    log.push(format!("invalid info file {path}: {e}"));
                }
                invalid += 1;
            }
        }
    }
    let status = a_status(&run, &model);
    log.push(format!(
        "{} ({status:?}) after {:.1} s: {} info files",
        run.exit_text(),
        run.elapsed.as_secs_f64(),
        paths.len()
    ));
    Ok(AspectRun { run, model, finished, too_large, paths, summaries, unreadable, invalid, log, gensrc })
}

/// Inputs of [`finish_sync`].
pub struct FinishCx<'a> {
    /// Root.
    pub root: &'a str,
    /// Consent (settings, `project.write`).
    pub consent: &'a RootConsent,
    /// S1–S6.
    pub prepared: &'a Prepared,
    /// Resolver the summaries were reduced with.
    pub resolver: &'a PathResolver,
    /// Composite job (output).
    pub job: JobId,
    /// Session.
    pub session: u64,
    /// Merge with the previous sync's summaries (partial sync, T3).
    pub partial: bool,
    /// "Build and Sync".
    pub built: bool,
    /// The companion aspect's record files of this sync (docs/DESIGN-v4-lsp.md §2.1).
    pub gensrc: &'a [String],
    /// Every target of the scope reported its records (no resumed shards, build errors or unread BEP events): a
    /// full sync may then remove the generated sources of targets without a record.
    pub gensrc_complete: bool,
}

/// What [`finish_sync`] did.
#[derive(Debug, Default)]
pub struct Finished {
    /// Log lines.
    pub log: Vec<String>,
    /// The model.
    pub model: gd_sync::model::ProjectModel,
    /// Labels in the graph.
    pub targets: usize,
    /// Why the language-server files are not (completely) on disk, for the status tooltip.
    pub model_note: Option<String>,
    /// The language-server status line (`Language servers: up to date`), when the files were written.
    pub lsp_line: Option<String>,
}

fn write_lines(p: &Path, lines: impl Iterator<Item = String>) -> std::io::Result<()> {
    let mut s = String::new();
    for l in lines {
        s.push_str(&l);
        s.push('\n');
    }
    s.shrink_to_fit();
    crate::lifecycle::write_atomic(p, s.as_bytes())
}

fn read_lines(p: &Path) -> Vec<String> {
    std::fs::read_to_string(p)
        .map(|t| t.lines().filter(|l| !l.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The infos of one label in a commit batch merged the way v2.1 merges them (`TargetGraph::new`: the
/// target-configuration info is primary, `executable` is or-ed, deps and sources are united). A tool built in the
/// exec configuration as well has two infos and only the target configuration's carries `executable_info`; the store
/// keeps the last record of a label, so without this the BEP order decided (`run //tools:stamp` vanished after a
/// sync from a warm cache). `prior` returns the record of a label an earlier shard of the same sync committed (merged
/// first, as the earlier info); labels it does not know are replaced.
pub fn merge_same_label(batch: Vec<InfoSummary>, prior: &dyn Fn(&str) -> Option<InfoSummary>) -> Vec<InfoSummary> {
    let mut groups: Vec<Vec<InfoSummary>> = Vec::with_capacity(batch.len());
    let mut at: HashMap<String, usize> = HashMap::with_capacity(batch.len());
    for s in batch {
        match at.get(&s.label) {
            Some(&i) => {
                if let Some(g) = groups.get_mut(i) {
                    g.push(s);
                }
            }
            None => {
                at.insert(s.label.clone(), groups.len());
                let mut g: Vec<InfoSummary> = prior(&s.label).into_iter().collect();
                g.push(s);
                groups.push(g);
            }
        }
    }
    groups
        .into_iter()
        .filter_map(|mut g| {
            if g.len() < 2 {
                return g.pop();
            }
            let label = g.first().map(|s| s.label.clone()).unwrap_or_default();
            let last = g.last().cloned();
            let (mut merged, _) = TargetGraph::new(g, Roots::Bep(Vec::new())).into_parts();
            match merged.pop() {
                Some(mut m) if merged.is_empty() => {
                    m.label = label;
                    Some(m)
                }
                _ => last,
            }
        })
        .collect()
}

/// Labels of the last committed sync's summaries and roots (`<state>/sync/<h>/{summaries,roots}.txt`).
pub fn committed_labels(ctx: &Ctx, root: &str) -> (Vec<String>, Vec<String>) {
    let dir = ctx.cfg.root_dir(root);
    (read_lines(&dir.join("summaries.txt")), read_lines(&dir.join("roots.txt")))
}

/// S8b–S10 shared by T2, partial syncs and T3: merges (`partial`) the previous summaries from the store, builds the
/// graph and the model, persists both, writes the model files (`ModelWritten`, user-owned notice, U-12 check).
pub fn finish_sync(
    ctx: &Ctx,
    f: FinishCx<'_>,
    labels: Vec<String>,
    new: Vec<InfoSummary>,
    new_roots: Vec<String>,
) -> Result<Finished, String> {
    let mut log = Vec::new();
    let dir = ctx.cfg.root_dir(f.root);
    let mut roots: BTreeSet<String> = new_roots.into_iter().collect();
    let mut wanted: BTreeSet<String> = labels.into_iter().collect();
    if f.partial {
        let (old, old_roots) = committed_labels(ctx, f.root);
        wanted.extend(old);
        roots.extend(old_roots);
    }
    for s in &new {
        wanted.remove(&s.label);
    }
    // One vector (sorted by label: `wanted` is ordered, the in-memory ones are merged in), no label-keyed map: at
    // R100k every copy of the labels costs ≈ 10 MiB.
    let mut summaries: Vec<InfoSummary> = Vec::with_capacity(wanted.len() + new.len());
    if let Some(snap) = ctx.index.snapshot() {
        let mut missing = 0usize;
        for l in &wanted {
            match snap.aspect(l) {
                Ok(Some(s)) => summaries.push(s),
                _ => missing += 1,
            }
        }
        if missing > 0 {
            log.push(format!("{missing} aspect records could not be read back from the index"));
        }
    }
    drop(wanted);
    summaries.extend(new);
    summaries.sort_by(|a, b| a.label.cmp(&b.label));
    let roots_v: Vec<String> = roots.into_iter().collect();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    write_lines(&dir.join("summaries.txt"), summaries.iter().map(|s| s.label.clone()))
        .map_err(|e| format!("summaries.txt: {e}"))?;
    write_lines(&dir.join("roots.txt"), roots_v.iter().cloned()).map_err(|e| format!("roots.txt: {e}"))?;
    let graph = TargetGraph::new(summaries, Roots::Bep(roots_v));
    let view = f.prepared.view.view();
    let imported = graph.imported(view.import_depth);
    log.push(format!("target graph: {} targets, {} imported", graph.len(), imported.len()));
    let built = f.built && (!f.partial || model::load(&dir).is_some_and(|s| s.built));
    // Generated sources (docs/DESIGN-v4-lsp.md §2.1): the companion aspect's records → `.bazelbsp/gensrc/`.
    let may_write = f.consent.may_write_project();
    let mut gensrc_index: Option<gd_sync::gensrc::GensrcIndex> = None;
    let model_gensrc = if f.prepared.gensrc.is_some() && may_write {
        let mut st = super::gensrc::State::load(&dir);
        let rep = super::gensrc::materialise(
            &super::gensrc::Inputs {
                root: Path::new(f.root),
                prefix: &f.prepared.prefix,
                exec_root: Path::new(&f.prepared.info.execution_root),
                output_base: Path::new(&f.prepared.info.output_base),
                records: f.gensrc,
                // Only a complete full sync knows every record: a resumed one, one with build errors or unread
                // BEP events may lack the records of targets that still exist.
                full: !f.partial && f.gensrc_complete,
                caps: gd_sync::gensrc::Caps::default(),
            },
            &mut st,
        );
        if let Err(e) = st.save(&dir) {
            log.push(format!("cannot save the generated-sources state: {e}"));
        }
        log.extend(rep.log_lines());
        let idx = st.index();
        gensrc_index = Some(idx.clone());
        idx
    } else {
        // `generatedSources = off` (or no JVM rule set any more): what an earlier sync unpacked goes away.
        if may_write && dir.join("gensrc.json").exists() {
            let _ = std::fs::remove_dir_all(Path::new(f.root).join(gd_sync::gensrc::GENSRC_DIR));
            let _ = std::fs::remove_file(dir.join("gensrc.json"));
            log.push("generated sources are off: .bazelbsp/gensrc removed".into());
        }
        gd_sync::gensrc::GensrcIndex::default()
    };
    let mut m = model::build(
        &graph,
        &imported,
        f.resolver,
        view,
        &f.prepared.prefix,
        built,
        Path::new(&f.prepared.info.workspace),
        model_gensrc,
    );
    // A22: rules_go's packages driver, when the rule-set detection found rules_go or the workspace has Go targets.
    let uses_go = f.prepared.aspect.bindings.contains_key(&gd_sync::aspect::RuleSet::Go)
        || m.go.is_some()
        || graph.iter().any(|s| gd_sync::rulesets::is_go_kind(&s.kind));
    m.go_driver = gd_sync::rulesets::go_driver(
        uses_go,
        f.prepared.rules_go.clone(),
        view.bazel_binary.as_deref(),
        &f.prepared.info.workspace,
    );
    let mut go_packages = String::new();
    if let Some(d) = &mut m.go_driver {
        d.dirs = gd_sync::rulesets::go_load_dirs(view);
        go_packages = gd_model_writers::go::go_packages_text(
            graph.iter().filter(|s| gd_sync::rulesets::is_go_kind(&s.kind)).map(|s| s.label.as_str()),
            &f.prepared.prefix,
        );
    }
    let targets = graph.len();
    drop(graph);
    model::save(
        &dir,
        &model::Saved {
            model: m.clone(),
            prefix: f.prepared.prefix.clone(),
            built,
            workspace: f.prepared.info.workspace.clone(),
            version: model::MODEL_VERSION,
        },
    )?;
    let s = &f.consent.settings.wire;
    let mut model_note: Option<String> = None;
    let mut model_skip: Vec<String> = Vec::new();
    let mut owned: Vec<(String, u64)> = Vec::new();
    // `.bazelbsp/flags`: the sync's flags for every helper that runs Bazel (docs/DESIGN-v4-lsp.md §1.2).
    if may_write {
        let text = gd_sync::config::flags_file(&f.prepared.common.sync_flags, &f.prepared.common.build_flags);
        let rel = gd_sync::config::FLAGS_REL;
        let same = std::fs::read_to_string(Path::new(f.root).join(rel)).ok().as_deref() == Some(text.as_str());
        if !same && let Err(e) = model::write_rel(Path::new(f.root), rel, &text) {
            log.push(e);
        }
        owned.push((rel.to_string(), model::hash(&text)));
    }
    if (s.write_eclipse || s.write_pyright) && f.consent.may_write_project() {
        // 0.2.2: with libraryJars = auto the sync's library-jar step builds them next (`super::libjars`).
        if s.write_eclipse
            && !built
            && f.prepared.libjars.is_none()
            && let Some((missing, checked)) = model::missing_library_jars(&m)
        {
            log.push(format!(
                "{missing} of {checked} checked library jars do not exist yet (the sync did not build them): run Build \
                 and Sync"
            ));
            let shown = ctx.meta(f.root).onboarding.get("once:libraries-not-built").copied().unwrap_or(false);
            if !shown {
                let _ = ctx.update_meta(f.root, |mm| {
                    mm.onboarding.insert("once:libraries-not-built".into(), true);
                });
                ctx.notify(
                    Audience::Root(f.root.to_string()),
                    Level::Info,
                    "Run Build and Sync to resolve libraries",
                    "The sync analysed the targets but did not build their dependencies, so some library jars listed in \
                     .classpath do not exist yet and the Java language server cannot resolve their imports. Build and \
                     Sync builds them.",
                    vec![action("Build and Sync", "sync-build")],
                    Some("libraries-not-built"),
                );
            }
        }
        let want = model::Want { eclipse: s.write_eclipse, pyright: s.write_pyright, explicit: false };
        let rep = write_model_files(ctx, f.root, &m, &f.prepared.prefix, want);
        owned.extend(rep.owned.iter().cloned());
        log.extend(m.warnings.iter().map(|w| format!("model: {w}")));
        log.extend(rep.log_lines());
        if !rep.errors.is_empty() {
            model_skip.push("write_error".to_string());
        }
        model_skip.extend(
            rep.user_owned
                .iter()
                .map(|f| if rep.edited.contains(f) { format!("user_edited:{f}") } else { format!("user_owned:{f}") }),
        );
        if !rep.errors.is_empty() {
            model_note = Some(format!("language-server files not written ({})", rep.errors.join("; ")));
            ctx.notify(
                Audience::Root(f.root.to_string()),
                Level::Error,
                "Language-server files could not be written",
                &format!(
                    "{}\nSave or close the file if it is open with unsaved changes, then run Regenerate.",
                    rep.errors.join("\n")
                ),
                vec![action("Regenerate", "write-model"), action("Show log", "show-log")],
                None,
            );
        }
        if !rep.user_owned.is_empty() {
            ctx.notify(
                Audience::Root(f.root.to_string()),
                Level::Warning,
                "Language-server files were not updated",
                &gd_model_writers::user_owned_message(&rep.edited, &rep.user_owned),
                vec![action("Regenerate", "write-model")],
                Some("model-user-owned"),
            );
        }
    }
    let has_model = m.java.is_some() || m.python.is_some();
    let reason = if !has_model {
        None
    } else if !(s.write_eclipse || s.write_pyright) {
        Some("settings writeEclipseFiles and writePyrightConfig are off")
    } else if !f.consent.may_write_project() {
        Some("'project.write' is not granted")
    } else {
        None
    };
    if let Some(reason) = reason {
        model_skip
            .push(if f.consent.may_write_project() { "write_eclipse_off" } else { "no_project_write" }.to_string());
        log.push(format!("language-server files not written: {reason}"));
        model_note = Some(format!("language-server files not written: {reason}"));
        ctx.notify(
            Audience::Root(f.root.to_string()),
            Level::Warning,
            "Language-server files were not written",
            &format!(
                "The Bazel sync finished, but {reason}. Without .classpath, workspace.json and pyrightconfig.json, \
                 Java, Kotlin and Python navigation work only within open files."
            ),
            vec![action("Show log", "show-log")],
            Some("model-not-written"),
        );
    }
    // 0.2.1: JVM files on disk that this sync did not (re)write because its scope has no Java/Kotlin target (a project
    // view without the JVM directories): they still describe an older scope (often the in-IDE engine's).
    if m.java.is_none()
        && !f.partial
        && [".classpath", gd_model_writers::kotlin_lsp::WORKSPACE_JSON]
            .iter()
            .any(|r| Path::new(f.root).join(r).is_file())
    {
        model_skip.push("no_jvm_targets_in_scope".to_string());
        log.push(
            "no Java or Kotlin target in the sync's scope: .classpath and workspace.json were not rewritten (they \
             describe an earlier scope); add the JVM directories to the project view"
                .to_string(),
        );
    }
    if !f.partial {
        let skip = model_skip.clone();
        let _ = ctx.update_meta(f.root, |mm| mm.model_skip = skip);
    }
    let mut extra_channels = Vec::new();
    if let Some(d) = &m.go_driver {
        let saved = model::Saved {
            model: m.clone(),
            prefix: f.prepared.prefix.clone(),
            built,
            workspace: f.prepared.info.workspace.clone(),
            version: model::MODEL_VERSION,
        };
        extra_channels.push(go_after_sync(
            ctx,
            f.root,
            d,
            &saved,
            &go_packages,
            f.consent.may_write_project(),
            &mut log,
        ));
    }
    if let Some(ch) = kotlin_root_check(f.root, &m, &f.prepared.prefix) {
        log.push(format!("kotlin-lsp: {}", ch.reason));
        if !ctx.meta(f.root).onboarding.get("once:kotlin-blocked").copied().unwrap_or(false) {
            let _ = ctx.update_meta(f.root, |mm| {
                mm.onboarding.insert("once:kotlin-blocked".into(), true);
            });
            ctx.notify(
                Audience::Root(f.root.to_string()),
                Level::Warning,
                "Kotlin: some modules are outside kotlin-lsp's Bazel model",
                &ch.reason,
                vec![action("Run Self-Check", "self-check")],
                Some("kotlin-blocked"),
            );
        }
        extra_channels.push(ch);
    }
    let st = super::lsp_state::after_sync(
        ctx,
        f.root,
        &super::lsp_state::SyncFacts {
            prepared: f.prepared,
            consent: f.consent,
            partial: f.partial,
            written: &owned,
            gensrc: gensrc_index.as_ref(),
            extra: extra_channels,
        },
    );
    let lsp_line = Some(st.status_line());
    log.push(st.status_line());
    let _ = (f.job, f.session);
    Ok(Finished { log, model: m, targets, model_note, lsp_line })
}

/// kotlin-lsp reads the root `workspace.json` only where OpenIDEA roots it at the project root: a nested
/// Gradle/Maven build file between the root and a module's sources roots it there instead
/// (`gd_model_writers::kotlin_lsp::kotlin_lsp_root`). `Some(blocked channel)` naming those directories.
fn kotlin_root_check(
    root: &str,
    m: &gd_sync::model::ProjectModel,
    prefix: &str,
) -> Option<gd_sync::config::ChannelStatus> {
    let j = m.java.as_ref().filter(|j| j.kotlin_present)?;
    let rebased = gd_model_writers::rebase_model(
        &gd_sync::model::ProjectModel { java: Some(j.clone()), ..Default::default() },
        prefix,
    );
    let j = rebased.java?;
    let exists = |rel: &str| Path::new(root).join(rel).is_file();
    let mut blocked: std::collections::BTreeMap<String, (&'static str, usize)> = Default::default();
    let mut total = 0usize;
    for x in j.modules.iter().filter(|x| x.kotlin.is_some() && !x.generated) {
        total += 1;
        let Some(r) = x.roots.first() else { continue };
        if let (dir, Some(marker)) = gd_model_writers::kotlin_lsp::kotlin_lsp_root(&format!("{r}/x.kt"), &exists)
            && !dir.is_empty()
        {
            blocked.entry(dir).or_insert((marker, 0)).1 += 1;
        }
    }
    if blocked.is_empty() {
        return None;
    }
    let n: usize = blocked.values().map(|(_, c)| c).sum();
    let dirs: Vec<String> = blocked.iter().take(3).map(|(d, (mk, _))| format!("{d} ({mk})")).collect();
    Some(gd_sync::config::ChannelStatus {
        file: gd_model_writers::kotlin_lsp::WORKSPACE_JSON.into(),
        hash: 0,
        state: gd_sync::config::ChannelState::Blocked,
        reason: format!(
            "{n} of {total} Kotlin modules lie below a Gradle/Maven build file ({}{}): OpenIDEA starts kotlin-lsp there, \
             where it imports that build instead of workspace.json. Remove or rename those build files (or exclude \
             their directories); otherwise this needs a host change (workspace.json as a kotlin-lsp root marker)",
            dirs.join(", "),
            if blocked.len() > 3 { ", …" } else { "" }
        ),
    })
}

/// Title of the one notification when gopls cannot find the driver without a setting.
pub const GO_FALLBACK_TITLE: &str = "Go: reopen the project once";

/// A22 after a sync, without any click: the driver script and package list written ([`model::go_after_sync`]), the
/// global `gopackagesdriver` shim installed or refreshed ([`crate::go_shim::ensure`]); only when gopls would not find
/// our shim (another `gopackagesdriver` comes first, or it cannot be installed) and no `GOPACKAGESDRIVER` is set, the
/// Go part of `.openidea/settings.toml` is written (no prompt) and one "reopen once" notice is shown. Returns the Go
/// channel of the language-server state.
fn go_after_sync(
    ctx: &Ctx,
    root: &str,
    d: &gd_sync::model::GoDriver,
    saved: &model::Saved,
    packages: &str,
    may_write: bool,
    log: &mut Vec<String>,
) -> gd_sync::config::ChannelStatus {
    use gd_model_writers::go;
    use gd_sync::config::{ChannelState, ChannelStatus};
    let configured = model::go_after_sync(root, d, packages, may_write, log);
    let mut ch = ChannelStatus { file: go::DRIVER_REL.into(), ..ChannelStatus::default() };
    let shim = ctx.cfg.go_shim.as_ref().map(|(dirs, dest)| crate::go_shim::ensure(dirs, dest.as_deref()));
    if let Some(s) = &shim {
        log.push(s.line());
    }
    if !may_write {
        ch.state = ChannelState::NeedsReopen;
        ch.reason = "'project.write' is not granted: the Go packages driver was not written".into();
        return ch;
    }
    match (&configured, &shim) {
        (Some(v), _) => {
            ch.reason = if go::is_our_driver(v) {
                format!("GOPACKAGESDRIVER = {v} (.openidea/settings.toml)")
            } else {
                format!("your own GOPACKAGESDRIVER = {v} is used")
            };
        }
        (None, Some(s)) if s.usable() => ch.reason = s.line(),
        (None, None) => ch.reason = "global gopackagesdriver shim not checked".into(),
        (None, Some(s)) => {
            // gopls would not find our shim: the setting route (read when the project opens).
            match model::configure_go(root, saved).map(|_| ()) {
                Ok(()) => {
                    ch.state = ChannelState::NeedsReopen;
                    ch.reason = format!("{}; GOPACKAGESDRIVER written to .openidea/settings.toml", s.line());
                    let shown = ctx.meta(root).onboarding.get("once:go-fallback").copied().unwrap_or(false);
                    if !shown {
                        let _ = ctx.update_meta(root, |mm| {
                            mm.onboarding.insert("once:go-fallback".into(), true);
                        });
                        ctx.notify(
                            Audience::Root(root.to_string()),
                            Level::Info,
                            GO_FALLBACK_TITLE,
                            &format!(
                                "{}. The sync set GOPACKAGESDRIVER in .openidea/settings.toml instead, which the IDE \
                                 reads when a project opens: close and reopen this project once so that gopls \
                                 resolves Bazel packages.",
                                s.line()
                            ),
                            vec![action("Language Support Status", "lsp-status")],
                            Some("go-fallback"),
                        );
                    }
                }
                Err(e) => {
                    ch.state = ChannelState::NeedsReopen;
                    ch.reason = format!("{}; {e}", s.line());
                }
            }
        }
    }
    ch
}

/// Writes model files under the root's ledger, saves it and reports `ModelWritten`.
pub fn write_model_files(
    ctx: &Ctx,
    root: &str,
    m: &gd_sync::model::ProjectModel,
    prefix: &str,
    want: model::Want,
) -> model::Report {
    let mut ledger = ctx.meta(root).written;
    let rep = model::write_files(root, &mut ledger, m, prefix, want);
    let _ = ctx.update_meta(root, |mm| mm.written = ledger);
    if !rep.owned.is_empty() {
        let files =
            rep.owned.iter().map(|(path, hash)| gd_proto::WrittenFile { path: path.clone(), hash: *hash }).collect();
        ctx.emit(Audience::Root(root.to_string()), Event::ModelWritten { files });
    }
    rep
}

/// The BEP file path of a root's sync (tests).
pub fn bep_path(state_dir: &Path, root: &str) -> PathBuf {
    state_dir.join("bep").join(format!("t2-{}.json", gd_proto::paths::hash16(root)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_sync::reduce::{DepKind, DepSummary};

    fn info(label: &str, executable: bool, deps: &[&str]) -> InfoSummary {
        InfoSummary {
            label: label.into(),
            kind: "genrule".into(),
            build_file: Some("tools/BUILD".into()),
            executable,
            deps: deps.iter().map(|d| DepSummary { label: d.to_string(), kind: DepKind::Compile }).collect(),
            ..InfoSummary::default()
        }
    }

    /// Regression (ws-minimal from a warm cache): `//tools:stamp` is built in the target and in the exec
    /// configuration; only the target configuration's info has `executable_info`. Whatever the BEP order, the
    /// committed record is executable (v2.1 `TargetGraph` merge).
    #[test]
    fn infos_of_one_label_are_merged_in_any_order() {
        for exec_first in [true, false] {
            let target = info("//tools:stamp", true, &[]);
            let exec = info("//tools:stamp", false, &[]);
            let batch = if exec_first {
                vec![info("//a:x", false, &[]), exec, target, info("//b:y", false, &[])]
            } else {
                vec![info("//a:x", false, &[]), target, exec, info("//b:y", false, &[])]
            };
            let out = merge_same_label(batch, &|_| None);
            let labels: Vec<&str> = out.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels, ["//a:x", "//tools:stamp", "//b:y"], "first-seen order, one record per label");
            assert!(out[1].executable, "exec_first={exec_first}");
        }
    }

    /// A label an earlier shard of the same sync committed is merged with that record (deps united); other labels
    /// are replaced, and a batch without duplicates passes unchanged.
    #[test]
    fn earlier_shard_records_are_merged() {
        let earlier = info("//tools:gen", true, &["//d:one"]);
        let prior = move |l: &str| (l == "//tools:gen").then(|| earlier.clone());
        let out = merge_same_label(vec![info("//tools:gen", false, &["//d:two"]), info("//c:z", false, &[])], &prior);
        assert_eq!(out.len(), 2);
        let merged = &out[0];
        assert_eq!(merged.label, "//tools:gen");
        assert!(merged.executable);
        let deps: Vec<&str> = merged.deps.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(deps, ["//d:one", "//d:two"]);
        assert_eq!(out[1], info("//c:z", false, &[]));
        let plain = vec![info("//a:x", false, &["//q:r"]), info("//b:y", true, &[])];
        assert_eq!(merge_same_label(plain.clone(), &|_| None), plain);
    }
}
