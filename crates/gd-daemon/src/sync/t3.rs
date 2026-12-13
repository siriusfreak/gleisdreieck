//! T3 — on-demand analysis of files outside the synced scope (docs/DESIGN-v3-daemon.md §5.4.4).
//!
//! `analysis.enable` (command "Enable Analysis for This File") queues the owners of files (or labels) as one job;
//! `analysis.hint` (focus/open) answers from the index which files are in scope / analysed and, with
//! `analysisOnOpen = auto` (downgraded to `ask` while the sync flags are configuration-affecting, [`super::flags`]),
//! queues the rest, or with `ask` sends one `Notify` per package (`analysis:<pkg>`). A coalescer thread collects
//! requests for 400 ms and runs batches of ≤ 50 targets per root as P0 aspect builds on the main lane (a running T2
//! shard is interrupted after 5 s, §5.3.2), commits the summaries (`AnalysisReady{files}`), then merges them into the
//! root's model and rewrites the model files ([`super::t2::finish_sync`]).

use super::infos_pool::InfoPool;
use super::prep::{self, PrepCx, PrepError, Prepared};
use super::shards::ShardItems;
use super::t2::{self, AspectCx, FinishCx};
use super::{Ctx, action, flags};
use crate::lanes::{Audience, JobClass, JobSpec, LaneChoice, Prio};
use crate::server::RootConsent;
use gd_bazel_cli::BazelStatus;
use gd_proto::{Event, HintReply, JobId, JobKind, Level, Outcome, Phase, Priority};
use gd_store::{CancelToken, Snapshot};
use gd_sync::paths::PathResolver;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Targets per T3 batch (§5.4.4).
pub const BATCH: usize = 50;
/// Direct owners analysed per file (§5.4.4: more → the first 8 by same package, non-test first).
pub const OWNERS_PER_FILE: usize = 8;

/// One queued request.
struct Req {
    root: String,
    consent: RootConsent,
    labels: Vec<String>,
    files: Vec<String>,
    session: u64,
    job: JobId,
    cancel: Arc<AtomicBool>,
}

/// The coalescer.
pub struct T3Handle {
    tx: Mutex<Sender<Req>>,
}

impl T3Handle {
    /// Starts the coalescer thread.
    pub fn start(ctx: Arc<Ctx>) -> std::io::Result<T3Handle> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("gd-t3".into()).spawn(move || coalesce(&ctx, &rx))?;
        Ok(T3Handle { tx: Mutex::new(tx) })
    }

    fn send(&self, r: Req) -> bool {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(r).is_ok()
    }
}

/// The owners of a file to analyse: the first [`OWNERS_PER_FILE`] by (same package as the file, non-test first).
pub fn owners_for(snap: &Snapshot, file: &str) -> (Vec<String>, bool) {
    let rel = gd_core::paths::normalize(file.trim_start_matches('/'));
    let t = CancelToken::new();
    let dir = gd_core::paths::parent(&rel).unwrap_or_default().to_string();
    let mut owners: Vec<(bool, bool, String)> = snap
        .owners(&rel, &t)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| snap.brief(id).ok())
        .map(|b| {
            let label = super::scope::bazel_label(&b.label);
            let pkg = label.trim_start_matches("//").split_once(':').map_or("", |(p, _)| p).to_string();
            (pkg != dir, b.flags.has(gd_index::TargetFlags::TEST), label)
        })
        .collect();
    owners.sort();
    let more = owners.len() > OWNERS_PER_FILE;
    (owners.into_iter().take(OWNERS_PER_FILE).map(|(_, _, l)| l).collect(), more)
}

/// `analysis.enable`: queues the owners of `files` plus `labels` as one P0 job.
pub fn enable(
    ctx: &Arc<Ctx>,
    root: &str,
    consent: RootConsent,
    files: Vec<String>,
    labels: Vec<String>,
    session: u64,
) -> Result<JobId, String> {
    // §8.4: the root's `sync_flags` setting goes into the aspect build's argv (as for T2).
    let roots = crate::security::argv::PathRoots {
        workspace: &ctx.cfg.workspace,
        output_base: None,
        state_dir: &ctx.cfg.state_dir,
    };
    crate::security::argv::check_user_flags(&consent.settings.wire.sync_flags, &roots).map_err(|e| e.0)?;
    let snap = ctx.index.snapshot().ok_or("the target index is not ready yet")?;
    let mut all: BTreeSet<String> = labels.into_iter().map(|l| super::scope::bazel_label(&l)).collect();
    let mut capped = false;
    for f in &files {
        let (o, more) = owners_for(&snap, f);
        capped |= more;
        all.extend(o);
    }
    if all.is_empty() {
        return Err("no indexed target owns these files".to_string());
    }
    let title = match files.as_slice() {
        [one] => format!("Analyse {}", gd_core::paths::file_name(one)),
        _ => format!("Analyse {} targets", all.len()),
    };
    let (job, cancel) =
        ctx.jobs.add(JobKind::Analysis, &title, Priority::P0Interactive, root, session, super::jobs::Owner::Native);
    let to = Ctx::audience(root, Some(session));
    ctx.job_started(job, JobKind::Analysis, &title, to.clone(), session);
    if capped {
        ctx.notify(
            to,
            Level::Info,
            "Analysing the first owners only",
            &format!("More than {OWNERS_PER_FILE} targets own this file; the first {OWNERS_PER_FILE} (same package, non-test first) are analysed."),
            Vec::new(),
            Some("t3-owner-cap"),
        );
    }
    let req = Req { root: root.to_string(), consent, labels: all.into_iter().collect(), files, session, job, cancel };
    let ok = ctx.t3.get().is_some_and(|t| t.send(req));
    if !ok {
        ctx.job_finished(
            job,
            JobKind::Analysis,
            false,
            Outcome::Failed { msg: "T3 is not running".into() },
            Ctx::audience(root, Some(session)),
        );
        return Err("on-demand analysis is not available".into());
    }
    Ok(job)
}

/// `analysis.hint`: which files are in scope / analysed; queues or offers the rest per `analysisOnOpen`.
pub fn hint(ctx: &Arc<Ctx>, root: &str, consent: RootConsent, files: Vec<String>, session: u64) -> HintReply {
    let mut reply = HintReply::default();
    let Some(snap) = ctx.index.snapshot() else { return reply };
    let prepared = ctx.with_root(root, |e| e.prepared.clone());
    let patterns = match &prepared {
        Some(p) => p.patterns.clone(),
        None => local_patterns(root, &consent),
    };
    let bits = hint_bits(ctx, root, &snap, &patterns);
    let t = CancelToken::new();
    let mut todo: Vec<String> = Vec::new();
    for f in files.iter().take(16) {
        let rel = gd_core::paths::normalize(f.trim_start_matches('/'));
        let owners = snap.owners(&rel, &t).unwrap_or_default();
        if owners.is_empty() {
            continue;
        }
        if owners.iter().any(|id| bits.contains(*id)) {
            reply.in_scope.push(f.clone());
        }
        let analysed =
            owners.iter().any(|id| snap.label(*id).is_some_and(|l| snap.aspect(&l).ok().flatten().is_some()));
        if analysed {
            reply.analysed.push(f.clone());
        } else if !reply.in_scope.contains(f) {
            todo.push(f.clone());
        }
    }
    if todo.is_empty() || !consent.may_run_bazel() {
        return reply;
    }
    let view_flags = prepared.as_ref().map(|p| p.view.view().sync_flags.clone()).unwrap_or_default();
    let (mode, bad) =
        flags::effective(&consent.settings.wire.analysis_on_open, &view_flags, &consent.settings.wire.sync_flags);
    match mode {
        flags::AnalysisOnOpen::Off => {}
        flags::AnalysisOnOpen::Auto => {
            if enable(ctx, root, consent, todo.clone(), Vec::new(), session).is_ok() {
                reply.queued = todo;
            }
        }
        flags::AnalysisOnOpen::Ask => {
            let noted = !bad.is_empty() && !ctx.with_root(root, |e| std::mem::replace(&mut e.flags_noted, true));
            if noted {
                ctx.status(root, "Bazel: analysis on open is off", flags::FLAGS_TEXT, Phase::Ready, false);
            }
            for f in todo {
                let pkg = gd_core::paths::parent(&f).unwrap_or_default().to_string();
                let key = format!("analysis:{pkg}");
                let first = ctx.with_root(root, |e| e.asked.insert(key.clone()));
                if !first {
                    continue;
                }
                let mut body = format!(
                    "{} is outside the synced scope, so it has no analysis results.",
                    gd_core::paths::file_name(&f)
                );
                if !bad.is_empty() {
                    body.push(' ');
                    body.push_str(flags::FLAGS_TEXT);
                }
                let mut enable_action = action("Enable analysis", "enable-analysis");
                enable_action.arg = Some(f.clone());
                ctx.notify(
                    Ctx::audience(root, Some(session)),
                    Level::Info,
                    "This file is outside the synced scope",
                    &body,
                    vec![enable_action, action("Always for opened files", "open-settings")],
                    Some(&key),
                );
            }
        }
    }
    reply
}

/// The scope bits of `patterns` in `snap`, cached per root for the snapshot's generation.
fn hint_bits(
    ctx: &Ctx,
    root: &str,
    snap: &Snapshot,
    patterns: &[gd_label::patterns::TargetPattern],
) -> Arc<gd_store::ScopeBits> {
    let mut text = String::new();
    for p in patterns {
        text.push(if p.exclude { '-' } else { '+' });
        text.push_str(&p.text);
        text.push('\n');
    }
    let key = gd_core::fnv1a64(text.as_bytes());
    let generation = snap.generation();
    let cached = ctx.with_root(root, |e| {
        e.hint_bits.as_ref().filter(|(g, k, _)| *g == generation && *k == key).map(|(_, _, b)| b.clone())
    });
    if let Some(b) = cached {
        return b;
    }
    let bits = Arc::new(snap.scope_bits(patterns));
    ctx.with_root(root, |e| e.hint_bits = Some((generation, key, bits.clone())));
    bits
}

/// The view's patterns without Bazel (no `bazel info`: the root is assumed to be the workspace or the recorded
/// prefix).
fn local_patterns(root: &str, consent: &RootConsent) -> Vec<gd_label::patterns::TargetPattern> {
    let (v, _) = super::view::load(
        Path::new(root),
        &consent.settings.wire.project_view_file,
        consent.pv_override.as_deref(),
        false,
    );
    let answers = super::view::build_file_answers(Path::new(root), v.view());
    super::view::patterns(v.view(), &consent.workspace_rel, &answers).unwrap_or_default()
}

fn coalesce(ctx: &Arc<Ctx>, rx: &Receiver<Req>) {
    let mut pending: Vec<Req> = Vec::new();
    let mut since: Option<Instant> = None;
    loop {
        let wait = match since {
            Some(t) => ctx.cfg.t3_window.saturating_sub(t.elapsed()),
            None => Duration::from_secs(3600),
        };
        match rx.recv_timeout(wait) {
            Ok(r) => {
                since.get_or_insert_with(Instant::now);
                pending.push(r);
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if since.is_some_and(|t| t.elapsed() >= ctx.cfg.t3_window) {
            since = None;
            let mut by_root: BTreeMap<String, Vec<Req>> = BTreeMap::new();
            for r in pending.drain(..) {
                by_root.entry(r.root.clone()).or_default().push(r);
            }
            for (root, reqs) in by_root {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_root(ctx, &root, &reqs)));
                if r.is_err() {
                    let id = crate::lifecycle::log::line(&format!("t3: batch of {root} panicked"));
                    for q in &reqs {
                        ctx.job_finished(
                            q.job,
                            JobKind::Analysis,
                            false,
                            Outcome::Failed { msg: format!("internal error (log line {id})") },
                            Ctx::audience(&root, Some(q.session)),
                        );
                    }
                }
            }
        }
    }
}

fn finish_all(ctx: &Ctx, root: &str, reqs: &[Req], ok: bool, outcome: &Outcome) {
    for q in reqs {
        ctx.job_finished(q.job, JobKind::Analysis, ok, outcome.clone(), Ctx::audience(root, Some(q.session)));
    }
}

/// Runs the queued requests of one root: batches of ≤ [`BATCH`] targets. Once every request is cancelled
/// (`job.cancel`, the root closed or untrusted), the running Bazel command is interrupted (SIGINT), not only the next
/// batch skipped.
fn run_root(ctx: &Arc<Ctx>, root: &str, reqs: &[Req]) {
    let cancel = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let watcher = std::thread::Builder::new().name("gd-t3-cancel".into()).spawn_scoped(s, || {
            while !done.load(Ordering::Relaxed) {
                if !reqs.is_empty() && reqs.iter().all(|q| q.cancel.load(Ordering::Relaxed)) {
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(super::bazel::BEP_POLL / 2);
            }
        });
        if watcher.is_err() {
            // Without the watcher, cancellation still takes effect between batches.
            crate::lifecycle::log::line("t3: cannot start the cancel watcher");
        }
        // Set on every exit, a panic included (the scope joins the watcher before the panic propagates).
        let _stop = StopOnDrop(&done);
        run_root_inner(ctx, root, reqs, &cancel);
    });
}

struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn run_root_inner(ctx: &Arc<Ctx>, root: &str, reqs: &[Req], cancel: &AtomicBool) {
    let reqs: Vec<&Req> = reqs.iter().filter(|q| !q.cancel.load(Ordering::Relaxed)).collect();
    let Some(first) = reqs.first() else { return };
    let consent = first.consent.clone();
    let job = first.job;
    let session = first.session;
    let to = Ctx::audience(root, Some(session));
    let mut labels: BTreeSet<String> = BTreeSet::new();
    let mut files: BTreeSet<String> = BTreeSet::new();
    for q in &reqs {
        labels.extend(q.labels.iter().cloned());
        files.extend(q.files.iter().cloned());
    }
    let all_reqs: Vec<Req> = reqs
        .iter()
        .map(|q| Req {
            root: q.root.clone(),
            consent: q.consent.clone(),
            labels: Vec::new(),
            files: Vec::new(),
            session: q.session,
            job: q.job,
            cancel: q.cancel.clone(),
        })
        .collect();
    if !consent.may_run_bazel() {
        return finish_all(
            ctx,
            root,
            &all_reqs,
            false,
            &Outcome::Failed { msg: "Bazel is not allowed for this root".into() },
        );
    }
    // S1–S6: the cached preparation when its inputs are unchanged (no `bazel info` on the T3 path).
    let cached = ctx.with_root(root, |e| e.prepared.clone());
    let p: Arc<Prepared> = match cached.filter(|c| fresh(c, root, ctx, &consent)) {
        Some(c) => c,
        None => {
            let mut px = PrepCx {
                ctx,
                root,
                consent: &consent,
                job,
                kind: JobKind::Analysis,
                session: Some(session),
                priority: Prio::P0,
                cancel,
                full: false,
                log: Vec::new(),
                diags: Vec::new(),
            };
            match prep::prepare(&mut px, None) {
                Ok(p) => {
                    let p = Arc::new(p);
                    ctx.with_root(root, |e| e.prepared = Some(p.clone()));
                    p
                }
                Err(PrepError::Cancelled) => return finish_all(ctx, root, &all_reqs, false, &Outcome::Cancelled),
                Err(PrepError::QueryOnly(tip)) => {
                    ctx.notify(
                        to,
                        Level::Info,
                        "Analysis needs write access",
                        &tip,
                        vec![action("Grant access", "open-permissions")],
                        None,
                    );
                    return finish_all(ctx, root, &all_reqs, false, &Outcome::QueryOnly);
                }
                Err(PrepError::Failed { title, body, actions }) => {
                    ctx.notify(to, Level::Error, &title, &body, actions, None);
                    return finish_all(ctx, root, &all_reqs, false, &Outcome::Failed { msg: body });
                }
            }
        }
    };
    let resolver = Arc::new(PathResolver::from_info(&p.info, &p.mapping));
    let mut pool = match InfoPool::new(ctx.cfg.info_threads) {
        Ok(pl) => pl,
        Err(e) => return finish_all(ctx, root, &all_reqs, false, &Outcome::Failed { msg: e.to_string() }),
    };
    let h = gd_proto::paths::hash16(root);
    let bep = ctx.cfg.state_dir.join("bep").join(format!("t3-{h}.json"));
    let file = ctx.cfg.state_dir.join("shards").join(format!("t3-{h}.txt"));
    let labels: Vec<String> = labels.into_iter().collect();
    let mut new = Vec::new();
    let mut roots = Vec::new();
    let mut gensrc: Vec<String> = Vec::new();
    let mut ok = true;
    let mut outcome = Outcome::Complete;
    let started = Instant::now();
    for (i, chunk) in labels.chunks(BATCH).enumerate() {
        if all_reqs.iter().all(|q| q.cancel.load(Ordering::Relaxed)) {
            return finish_all(ctx, root, &all_reqs, false, &Outcome::Cancelled);
        }
        let mut spec = JobSpec::new(JobKind::Analysis, format!("Analysis of {} targets", chunk.len()), Prio::P0);
        spec.class = JobClass::Plain;
        spec.lane = LaneChoice::Main;
        spec.root = Some(root.to_string());
        spec.session = Some(session);
        let items = ShardItems::Labels(chunk.to_vec());
        let a = t2::aspect_build(
            ctx,
            AspectCx {
                p: &p,
                items: &items,
                groups: &["intellij-info"],
                spec,
                bep: &bep,
                file: &file,
                job,
                tag: (i as u64 + 1) << 16,
                to: to.clone(),
            },
            &mut pool,
            &resolver,
            cancel,
        );
        let a = match a {
            Ok(a) => a,
            Err(e) => return finish_all(ctx, root, &all_reqs, false, &Outcome::Failed { msg: e }),
        };
        for l in &a.log {
            ctx.output(job, to.clone(), &format!("[gleisdreieck] {l}\n"));
        }
        gensrc.extend(a.gensrc.iter().cloned());
        let status = t2::a_status(&a.run, &a.model);
        if a.run.was_cancelled() {
            return finish_all(ctx, root, &all_reqs, false, &Outcome::Cancelled);
        }
        match status {
            BazelStatus::Success | BazelStatus::QueryPartial | BazelStatus::NoTests | BazelStatus::TestsFailed => {}
            BazelStatus::BuildError if !a.summaries.is_empty() => outcome = Outcome::Partial { errors: 1 },
            other => {
                ok = false;
                outcome = Outcome::Failed { msg: format!("analysis build failed ({other:?})") };
                ctx.notify(
                    to.clone(),
                    Level::Warning,
                    "On-demand analysis failed",
                    &format!("{} ({other:?}); see the log.", a.run.exit_text()),
                    vec![action("Show log", "show-log")],
                    None,
                );
                break;
            }
        }
        let _ = std::fs::remove_file(&bep);
        roots.extend(a.model.root_labels());
        if !a.summaries.is_empty() {
            let summaries = super::t2::merge_same_label(a.summaries, &|_| None);
            match ctx.index.put_aspect(summaries.clone()) {
                Ok(ag) => {
                    let files: Vec<String> = files.iter().cloned().collect();
                    ctx.emit(Audience::All, Event::AnalysisReady { aspect_gen: ag, files });
                }
                Err(e) => ctx.output(job, to.clone(), &format!("[gleisdreieck] cannot commit aspect records: {e}\n")),
            }
            new.extend(summaries);
        }
    }
    drop(pool);
    ctx.output(
        job,
        to.clone(),
        &format!("[gleisdreieck] analysis ready after {:.2} s\n", started.elapsed().as_secs_f64()),
    );
    if ok && !new.is_empty() {
        let fin = t2::finish_sync(
            ctx,
            FinishCx {
                root,
                consent: &consent,
                prepared: &p,
                resolver: &resolver,
                job,
                session,
                partial: true,
                built: false,
                gensrc: &gensrc,
                gensrc_complete: false,
            },
            Vec::new(),
            new,
            roots,
        );
        match fin {
            Ok(f) => {
                for l in f.log {
                    ctx.output(job, to.clone(), &format!("[gleisdreieck] {l}\n"));
                }
            }
            Err(e) => ctx.output(job, to.clone(), &format!("[gleisdreieck] model update failed: {e}\n")),
        }
    }
    finish_all(ctx, root, &all_reqs, ok, &outcome);
}

/// A cached preparation is still valid: same inputs, younger than [`prep::PREPARED_TTL_S`].
fn fresh(p: &Prepared, root: &str, ctx: &Ctx, consent: &RootConsent) -> bool {
    if p.at.elapsed() > Duration::from_secs(prep::PREPARED_TTL_S) {
        return false;
    }
    let (v, _) = super::view::load(
        Path::new(root),
        &consent.settings.wire.project_view_file,
        consent.pv_override.as_deref(),
        false,
    );
    prep::inputs_key(Path::new(root), &ctx.cfg.workspace, &v, consent) == p.key
}
