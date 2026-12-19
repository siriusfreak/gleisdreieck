//! The library-jar step of a sync (0.2.2, [`gd_sync::libjars`]): after the model files are written, fetch missing
//! Maven downloads and build the compile jars of the library targets whose jars do not exist, then rewrite the
//! language-server files (which list only existing jars). One lanes job per command (cancellable with the sync,
//! progress in the status bar); a failure never fails the sync — the files keep the jars that exist and the log and
//! the self-check (`JARS_MISSING`) say what is missing.

use super::bazel::{self, Command};
use super::prep::{self, Prepared};
use super::{Ctx, model, plural};
use crate::lanes::{Audience, JobClass, JobSpec, LaneChoice, Prio};
use gd_bazel_cli::{self as cli, Targets};
use gd_proto::{JobId, JobKind, Phase};
use gd_sync::model::ProjectModel;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Inputs.
pub struct Cx<'a> {
    /// Daemon context.
    pub ctx: &'a Ctx,
    /// Root.
    pub root: &'a str,
    /// S1–S6.
    pub p: &'a Prepared,
    /// The sync job.
    pub job: JobId,
    /// Its kind.
    pub kind: JobKind,
    /// Priority of the commands.
    pub prio: Prio,
    /// Session.
    pub session: u64,
    /// Where output goes.
    pub to: Audience,
    /// The sync's cancel flag.
    pub cancel: &'a AtomicBool,
    /// Which files to rewrite.
    pub want: model::Want,
}

/// What the step did.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Log lines.
    pub log: Vec<String>,
    /// Missing jars after the step `(missing, total)`.
    pub missing: (u32, u32),
    /// Cancelled while a command ran.
    pub cancelled: bool,
}

fn exists(p: &str) -> bool {
    Path::new(p).exists()
}

/// Bazel ≥ 7.1 knows `fetch --repo`.
fn can_fetch_repos(p: &Prepared) -> bool {
    p.info.release.as_ref().is_some_and(|v| v.major > 7 || (v.major == 7 && v.minor >= 1))
        && p.info.semantics.bzlmod(p.info.release.as_ref())
}

/// Runs the step for `m` (workspace-relative model, as `finish_sync` built it). `m` gets pinned downloads relocated
/// ([`gd_sync::libjars::relocate`]); it is saved again when that changed it.
pub fn run(cx: &Cx<'_>, m: &mut ProjectModel) -> Outcome {
    let mut out = Outcome::default();
    let ob = cx.p.info.output_base.clone();
    let names: Vec<String> = std::fs::read_dir(Path::new(&ob).join("external"))
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().to_string())).collect())
        .unwrap_or_default();
    let mut relocated = 0;
    if let Some(j) = m.java.as_mut() {
        relocated = gd_sync::libjars::relocate(j, &ob, &names, &exists);
    }
    if relocated > 0 {
        out.log.push(format!("library jars: {relocated} Maven downloads found under another repository name"));
        let dir = cx.ctx.cfg.root_dir(cx.root);
        if let Some(mut saved) = model::load(&dir) {
            saved.model.java.clone_from(&m.java);
            let _ = model::save(&dir, &saved);
        }
    }
    let plan = gd_sync::libjars::plan(m, &ob, &exists, gd_sync::libjars::MAX_TARGETS);
    out.missing = (plan.missing, plan.total);
    let enabled = cx.p.libjars.is_some();
    if plan.is_empty() || !enabled {
        if !enabled && plan.missing > 0 {
            out.log.push(format!(
                "{} of {} library jars do not exist and libraryJars = off: they are left out of the language-server \
                 files (Build and Sync builds them)",
                plan.missing, plan.total
            ));
        }
        if relocated > 0 {
            rewrite(cx, m, &mut out);
        }
        return out;
    }
    out.log.push(format!(
        "library jars: {} of {} missing; fetching {}, building the compile jars of {}{}",
        plan.missing,
        plan.total,
        plural(plan.fetch.len() as u64, "repository"),
        plural(plan.build.len() as u64, "target"),
        if plan.capped > 0 {
            format!(" ({} more over the cap of {})", plan.capped, gd_sync::libjars::MAX_TARGETS)
        } else {
            String::new()
        }
    ));
    if !plan.fetch.is_empty() && can_fetch_repos(cx.p) && !cx.cancel.load(Ordering::Relaxed) {
        for chunk in plan.fetch.chunks(200) {
            status(cx, &format!("Bazel: fetching {}", plural(chunk.len() as u64, "Maven repository")));
            match cli::fetch_repos(&cx.p.common, chunk) {
                Ok(inv) => {
                    let r = run_cmd(cx, inv, "Fetch library jars", None);
                    out.log.push(format!("fetch: {} ({:.1} s)", r.exit_text(), r.elapsed.as_secs_f64()));
                    if r.was_cancelled() {
                        out.cancelled = true;
                        return out;
                    }
                }
                Err(e) => out.log.push(format!("fetch: invalid command: {e}")),
            }
        }
    }
    if let Some(label) = cx.p.libjars.as_deref().filter(|_| !plan.build.is_empty()) {
        status(cx, &format!("Bazel: building library jars ({})", plural(plan.build.len() as u64, "target")));
        let h = gd_proto::paths::hash16(cx.root);
        let state = &cx.ctx.cfg.state_dir;
        let file = state.join("shards").join(format!("libjars-{h}.txt"));
        let bep = state.join("bep").join(format!("libjars-{h}.json"));
        let version = cx.p.info.release.clone().unwrap_or(cli::FALLBACK_VERSION);
        let inv = cli::sync_build_with(
            &cx.p.common,
            &cx.p.eff,
            &version,
            &[label],
            &[gd_sync::gensrc::COMPILE_JARS_GROUP],
            cx.p.view.view().allow_manual_targets_sync,
            Targets::PatternFile(file.to_string_lossy().to_string()),
            &bep.to_string_lossy(),
        );
        match inv {
            Ok(inv) => {
                let text: String = plan.build.iter().map(|l| format!("{}\n", super::scope::bazel_label(l))).collect();
                let shown: Vec<String> = inv.argv().iter().map(|x| prep::shell_word(x)).collect();
                cx.ctx.output(cx.job, cx.to.clone(), &format!("[gleisdreieck] $ bazel {}\n", shown.join(" ")));
                let r = run_cmd(cx, inv, "Build library jars", Some((file.clone(), text)));
                let _ = std::fs::remove_file(&file);
                let _ = std::fs::remove_file(&bep);
                out.log.push(format!("library jars build: {} ({:.1} s)", r.exit_text(), r.elapsed.as_secs_f64()));
                if let Some(e) = r.first_error() {
                    out.log.push(format!("library jars build: {e}"));
                }
                if r.was_cancelled() {
                    out.cancelled = true;
                }
            }
            Err(e) => out.log.push(format!("library jars: invalid command: {e}")),
        }
    }
    rewrite(cx, m, &mut out);
    out
}

fn status(cx: &Cx<'_>, text: &str) {
    cx.ctx.status(
        cx.root,
        text,
        "After the analysis, the sync builds only the jars the language servers need (setting libraryJars).",
        Phase::Syncing { shard: 0, shards: 0 },
        true,
    );
}

fn run_cmd(
    cx: &Cx<'_>,
    inv: gd_bazel_cli::Invocation,
    title: &str,
    file: Option<(std::path::PathBuf, String)>,
) -> bazel::Run {
    let mut spec = JobSpec::new(cx.kind, title, cx.prio);
    spec.class = JobClass::T2Shard;
    spec.lane = LaneChoice::Main;
    spec.root = Some(cx.root.to_string());
    spec.session = Some(cx.session);
    let mut cmd = Command::new(inv, spec);
    if let Some(f) = file {
        cmd.files.push(f);
    }
    cmd.stdout_max = 1 << 16;
    let job = cx.job;
    bazel::run(&cx.ctx.lanes, cmd, cx.cancel, None, &cx.p.prefix, &mut |lj| cx.ctx.jobs.add_lanes(job, lj))
}

/// Rewrites the language-server files when they may be written.
fn rewrite(cx: &Cx<'_>, m: &ProjectModel, out: &mut Outcome) {
    if !(cx.want.eclipse || cx.want.pyright) {
        return;
    }
    let rep = super::t2::write_model_files(cx.ctx, cx.root, m, &cx.p.prefix, cx.want);
    if let Some(c) = &rep.jars {
        out.missing = (c.missing, c.total);
        if c.missing > 0 {
            out.log.push(format!(
                "{} of {} library jars still do not exist (left out of the language-server files), e.g. {}",
                c.missing,
                c.total,
                c.examples.join(", ")
            ));
        } else {
            out.log.push(format!("library jars: all {} exist", c.total));
        }
    }
    out.log.extend(rep.log_lines());
}
