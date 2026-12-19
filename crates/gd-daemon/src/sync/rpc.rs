//! WP24b's methods and server extension (docs/DESIGN-v3-daemon.md §4.9, §3.8, §8.4–§8.6) and the [`Wiring`] the
//! integrator adds to `main.rs`:
//!
//! ```ignore
//! // ServeHooks::wire (after the lanes):
//! let s = gd_daemon::sync::Wiring::for_daemon(cx, lanes.lanes.clone(), index.clone())?;
//! s.register(&mut table);
//! extensions.push(s.extension());
//! // ServeHooks::started:
//! s.started(running);
//! ```
//!
//! Methods: `sync.start` (`Full`/`Paths`/`Patterns` = T2; `Quick`/`Reindex` are delegated to the indexer through
//! [`Wiring::set_t1`]), `analysis.enable`, `analysis.hint`, `build.stage`, `build.start`, `bazel.command`,
//! `job.list`, `job.cancel`, `job.output`, `runconfigs.list`, `runconfigs.for_target`, `run.bep_poll`,
//! `output.read`, `model.write`, `model.ide_settings_preview`, `model.apply_ide_settings`, `model.add_gitignore`,
//! `model.configure_go`, `model.files`, `diagnostics.get`, `scope.suggest`.

use super::jobs::Owner;
use super::{Ctx, IndexAccess, SyncConfig, model, runconfigs, scope, t2, t3};
use crate::engine_thread::{EngineHandle, Msg};
use crate::hostio::Consent;
use crate::lanes::{Audience, EventSink, HubSink, Lanes};
use crate::lifecycle::serve::{Running, WireCx};
use crate::security::argv::{PathRoots, check_command, check_user_flags};
use crate::security::validate;
use crate::server::{Extension, HandlerTable, RequestCx, RootConsent, table::bad_params};
use gd_proto::methods::{self as m};
use gd_proto::{
    ErrorCode, GeneratedFile, JobId, JobInfo, JobKind, Level, Outcome, Page, Phase, Priority, RootOpen, RootState,
    RpcError, ScopeFrom, ScopeSuggestion, SyncMode, SyncStatusWire, WorkspaceStatus,
};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The indexer's `sync.start` for `Quick`/`Reindex` (WP23).
pub type T1Start = Arc<dyn Fn(&RequestCx, &m::SyncStartParams) -> Result<JobId, RpcError> + Send + Sync>;

/// Staged `build.stage` patterns expire after this long (§4.9 #29b).
pub const STAGE_TTL: Duration = Duration::from_secs(60);
/// Patterns per stage (§4.9 #29b).
pub const STAGE_MAX: usize = 10_000;
/// Pattern bytes per stage (10 000 patterns of ≈ 800 B; a buggy client cannot park hundreds of MiB for a minute).
pub const STAGE_MAX_BYTES: usize = 8 << 20;
/// Open stages per session.
pub const STAGES_PER_SESSION: usize = 8;
/// Waiting for the engine thread's job id.
const SUBMIT_WAIT: Duration = Duration::from_millis(400);

#[derive(Default)]
struct Stages {
    map: HashMap<(u64, u64), (Vec<String>, Instant)>,
}

/// WP24b's services (see the module docs).
pub struct Wiring {
    /// The shared context.
    pub ctx: Arc<Ctx>,
    hub: Option<Arc<HubSink>>,
    t1: Arc<OnceLock<T1Start>>,
    stages: Arc<Mutex<Stages>>,
}

impl Wiring {
    /// Starts the engine thread and the T3 coalescer over `lanes` and `index`, emitting through `sink`.
    pub fn start(
        cfg: SyncConfig,
        lanes: Arc<Lanes>,
        index: Arc<dyn IndexAccess>,
        sink: Arc<dyn EventSink>,
    ) -> std::io::Result<Wiring> {
        let _ = crate::runs::ensure_runs_dir(&cfg.state_dir);
        let ctx = Arc::new(Ctx::new(cfg, lanes, index, sink));
        let engine = EngineHandle::start(ctx.clone())?;
        let _ = ctx.engine.set(engine);
        let t3 = t3::T3Handle::start(ctx.clone())?;
        let _ = ctx.t3.set(t3);
        Ok(Wiring { ctx, hub: None, t1: Arc::new(OnceLock::new()), stages: Arc::default() })
    }

    /// Production wiring: the daemon's paths, `daemon.toml` (`bazel`, `[env]`) and `PATH`; events through the server's
    /// hub once it runs ([`Wiring::started`]).
    pub fn for_daemon(cx: &WireCx<'_>, lanes: Arc<Lanes>, index: Arc<dyn IndexAccess>) -> std::io::Result<Wiring> {
        let program = crate::lanes::resolve_program(
            cx.toml.bazel.as_deref(),
            crate::config::BazelProgramSetting::Auto,
            &cx.env.path,
        )
        .unwrap_or_else(|| "bazel".into());
        let mut cfg = SyncConfig::new(&cx.paths.workspace, &cx.paths.state_dir, program);
        cfg.env = cx.toml.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        cfg.go_shim =
            Some((crate::go_shim::search_dirs(&cx.env.path, &cx.env.home), crate::go_shim::default_dir(&cx.env.home)));
        let hub = Arc::new(HubSink::new(Some(cx.state.clone())));
        let mut w = Wiring::start(cfg, lanes, index, hub.clone())?;
        w.hub = Some(hub);
        Ok(w)
    }

    /// Connects the event sink to the running server.
    pub fn started(&self, running: &Running) {
        if let Some(h) = &self.hub {
            h.set_hub(running.hub.clone());
        }
    }

    /// The indexer's handler for `sync.start{Quick | Reindex}`.
    pub fn set_t1(&self, f: T1Start) {
        let _ = self.t1.set(f);
    }

    /// rc-file and lockfile changes the indexer sees start an options check (docs/DESIGN-v4-lsp.md §1.4).
    pub fn watch_config_of(&self, ix: &crate::index::Indexer) {
        let c = self.ctx.clone();
        ix.set_config_hook(Arc::new(move |root: &str| super::lsp_state::check_options(&c, root)));
    }

    /// Forwards `sync.start{Quick | Reindex}` to WP23's indexer (`Indexer::sync_start`).
    pub fn forward_t1_to(&self, ix: Arc<crate::index::Indexer>) {
        self.set_t1(Arc::new(move |_cx, p| {
            ix.sync_start(&p.mode).unwrap_or_else(|| Err(bad_params("not an index sync mode")))
        }));
    }

    /// The server extension.
    pub fn extension(&self) -> Arc<dyn Extension> {
        Arc::new(SyncExtension { ctx: self.ctx.clone() })
    }

    /// Stops the engine thread (tests; the extension's `shutdown` does it in the daemon).
    pub fn stop(&self) {
        shutdown(&self.ctx);
    }

    /// Registers the methods.
    #[allow(clippy::too_many_lines)]
    pub fn register(&self, table: &mut HandlerTable) {
        let c = self.ctx.clone();
        let t1 = self.t1.clone();
        table.register::<m::SyncStart, _>(move |cx, p| {
            let mode = match &p.mode {
                SyncMode::Full { build } => t2::Mode::Full { build: *build },
                SyncMode::Patterns { patterns } => {
                    validate::patterns(patterns).map_err(|e| bad_params(e.0))?;
                    t2::Mode::Patterns(patterns.clone())
                }
                SyncMode::Paths { paths } => {
                    let v: Result<Vec<String>, _> = paths.iter().map(|s| validate::ws_rel(s)).collect();
                    t2::Mode::Paths(v.map_err(|e| bad_params(e.0))?)
                }
                SyncMode::Quick | SyncMode::Reindex { .. } => {
                    return match t1.get() {
                        Some(f) => f(cx, &p),
                        None => Err(RpcError::new(
                            ErrorCode::UnknownMethod,
                            "index syncs are not available in this daemon build",
                        )),
                    };
                }
                SyncMode::Unknown => return Err(bad_params("unknown sync mode")),
            };
            let consent = bazel_consent(cx, &p.root)?;
            // §8.4: the root's `sync_flags` setting goes into every aspect build's argv.
            check_user_flags(&consent.settings.wire.sync_flags, &roots_of(&c)).map_err(|e| bad_params(e.0))?;
            let req =
                t2::Request { root: p.root.clone(), consent, mode, interactive: p.interactive, session: cx.session };
            t2::start(&c, req).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        });
        let c = self.ctx.clone();
        table.register::<m::AnalysisEnable, _>(move |cx, p| {
            let consent = bazel_consent(cx, &p.root)?;
            if p.files.len() > 256 || p.labels.len() > 256 {
                return Err(bad_params("at most 256 files and 256 labels"));
            }
            for f in &p.files {
                validate::ws_rel(f).map_err(|e| bad_params(e.0))?;
            }
            for l in &p.labels {
                validate::label(l).map_err(|e| bad_params(e.0))?;
            }
            check_user_flags(&consent.settings.wire.sync_flags, &roots_of(&c)).map_err(|e| bad_params(e.0))?;
            t3::enable(&c, &p.root, consent, p.files.clone(), p.labels.clone(), cx.session)
                .map_err(|e| RpcError::new(ErrorCode::NotReady, e).retry(1000))
        });
        let c = self.ctx.clone();
        table.register::<m::GensrcCheck, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            let rel = validate::ws_rel(&p.path).map_err(|e| bad_params(e.0))?;
            Ok(super::gensrc::missing_for_file(&c, &p.root, &consent.workspace_rel, &rel))
        });
        let c = self.ctx.clone();
        table.register::<m::BuildGenerated, _>(move |cx, p| {
            if p.labels.is_empty() || p.labels.len() > 64 {
                return Err(bad_params("1 to 64 labels"));
            }
            for l in &p.labels {
                validate::label(l).map_err(|e| bad_params(e.0))?;
            }
            let consent = bazel_consent(cx, &p.root)?;
            check_user_flags(&consent.settings.wire.sync_flags, &roots_of(&c)).map_err(|e| bad_params(e.0))?;
            let mode = t2::Mode::Generated(p.labels.clone());
            let req = t2::Request { root: p.root.clone(), consent, mode, interactive: true, session: cx.session };
            t2::start(&c, req).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        });
        let c = self.ctx.clone();
        table.register::<m::SelfCheckStart, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            if !consent.may_write_project() {
                return Err(RpcError::new(ErrorCode::Denied, "project.write is not granted (the report is a file)"));
            }
            if let Some(f) = p.file.as_deref() {
                validate::ws_rel(f).map_err(|e| bad_params(e.0))?;
            }
            super::selfcheck::start(&c, p).map_err(|e| RpcError::new(ErrorCode::Internal, e))
        });
        let c = self.ctx.clone();
        table.register::<m::AnalysisHint, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            // Git-ignored rc files (`user.bazelrc`) send no change events: the focus also checks the cheap key.
            super::lsp_state::check_options_throttled(&c, &p.root);
            let files: Vec<String> = p.files.iter().take(16).filter_map(|f| validate::ws_rel(f).ok()).collect();
            Ok(t3::hint(&c, &p.root, consent, files, cx.session))
        });
        let st = self.stages.clone();
        table.register::<m::BuildStage, _>(move |cx, p| {
            validate::patterns(&p.patterns).map_err(|e| bad_params(e.0))?;
            let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
            g.map.retain(|_, (_, t)| t.elapsed() < STAGE_TTL);
            let key = (cx.session, p.stage_id);
            if !g.map.contains_key(&key) && g.map.keys().filter(|(s, _)| *s == cx.session).count() >= STAGES_PER_SESSION
            {
                return Err(bad_params(format!("more than {STAGES_PER_SESSION} open build stages")));
            }
            let e = g.map.entry(key).or_insert_with(|| (Vec::new(), Instant::now()));
            if e.0.len() + p.patterns.len() > STAGE_MAX {
                return Err(bad_params(format!("more than {STAGE_MAX} staged patterns")));
            }
            let bytes: usize = e.0.iter().chain(&p.patterns).map(String::len).sum();
            if bytes > STAGE_MAX_BYTES {
                return Err(bad_params(format!("more than {} MiB of staged patterns", STAGE_MAX_BYTES >> 20)));
            }
            e.0.extend(p.patterns.iter().cloned());
            e.1 = Instant::now();
            Ok(())
        });
        let c = self.ctx.clone();
        let st = self.stages.clone();
        table.register::<m::BuildStart, _>(move |cx, p| {
            let consent = bazel_consent(cx, &p.root)?;
            let patterns = match p.stage_id {
                Some(id) => {
                    let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
                    g.map
                        .remove(&(cx.session, id))
                        .filter(|(_, t)| t.elapsed() < STAGE_TTL)
                        .map(|(v, _)| v)
                        .ok_or_else(|| bad_params(format!("no staged patterns {id} (expired?)")))?
                }
                None => {
                    if p.patterns.len() > 100 {
                        return Err(bad_params("more than 100 patterns: stage them with build.stage"));
                    }
                    p.patterns.clone()
                }
            };
            validate::patterns(&patterns).map_err(|e| bad_params(e.0))?;
            check_user_flags(&consent.settings.wire.extra_flags, &roots_of(&c)).map_err(|e| bad_params(e.0))?;
            let title = if p.title.is_empty() {
                format!("Build {}", patterns.first().cloned().unwrap_or_default())
            } else {
                p.title.clone()
            };
            let req = gd_engine::Request::Build { patterns, title: title.clone() };
            submit_engine(&c, cx, &p.root, &consent, req, JobKind::Build, &title)
        });
        let c = self.ctx.clone();
        table.register::<m::BazelCommand, _>(move |cx, p| {
            let consent = bazel_consent(cx, &p.root)?;
            check_command(&p.args, &roots_of(&c)).map_err(|e| bad_params(e.0))?;
            let channel = match p.channel {
                gd_proto::Channel::BazelBuild => "Bazel Build",
                _ => "Bazel",
            };
            let title = if p.title.is_empty() { format!("bazel {}", p.args.join(" ")) } else { p.title.clone() };
            let req = gd_engine::Request::Command {
                args: p.args.clone(),
                title: title.clone(),
                channel: channel.to_string(),
                diagnostics: p.diagnostics,
            };
            submit_engine(&c, cx, &p.root, &consent, req, JobKind::Command, &title)
        });
        let c = self.ctx.clone();
        table.register::<m::JobList, _>(move |_cx, p| Ok(job_list(&c, p.root.as_deref())));
        let c = self.ctx.clone();
        table.register::<m::BazelLock, _>(move |cx, p| {
            root_consent(cx, &p.root)?;
            super::bazel_lock::holder(&c, &p.root)
        });
        let c = self.ctx.clone();
        table.register::<m::BazelInterrupt, _>(move |cx, p| {
            bazel_consent(cx, &p.root)?;
            super::bazel_lock::interrupt(&c, &p.root, p.pid)
        });
        let c = self.ctx.clone();
        table.register::<m::JobCancel, _>(move |_cx, p| {
            cancel_job(&c, p.job);
            Ok(())
        });
        let c = self.ctx.clone();
        table.register::<m::JobOutput, _>(move |cx, p| {
            let limit = (cx.reply_limit as usize / 2).saturating_sub(256);
            let max = if p.max_bytes == 0 { limit } else { (p.max_bytes as usize).min(limit) };
            c.jobs
                .output(p.job, p.after, max)
                .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no job {}", p.job)))
        });
        let c = self.ctx.clone();
        table.register::<m::RunconfigsList, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            runconfigs::list(&c, &p.root, &consent, &p.page, &cx.token)
        });
        let c = self.ctx.clone();
        table.register::<m::RunconfigsForTarget, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            runconfigs::for_target(&c, &p.root, &consent, &p.label, p.debug_port)
        });
        let c = self.ctx.clone();
        table.register::<m::RunBepPoll, _>(move |cx, p| {
            let _ = root_consent(cx, &p.root)?;
            let (ws, er) = c
                .with_root(&p.root, |e| {
                    e.prepared.as_ref().map(|x| (x.info.workspace.clone(), x.info.execution_root.clone()))
                })
                .unwrap_or_else(|| (c.cfg.workspace.to_string_lossy().to_string(), String::new()));
            let runs = crate::runs::ensure_runs_dir(&c.cfg.state_dir)
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
            let runs = std::fs::canonicalize(&runs).unwrap_or(runs);
            // The serialised results + diagnostics stay below the reply limit (envelope and escaping margin).
            let budget = (cx.reply_limit as usize).saturating_sub(16 << 10).clamp(1 << 10, crate::runs::PAGE_BUDGET);
            crate::runs::bep_poll_within(&runs, &p.path, p.after, &ws, &er, budget)
        });
        let c = self.ctx.clone();
        table.register::<m::OutputRead, _>(move |cx, p| {
            let _ = root_consent(cx, &p.root)?;
            let info = c.with_root(&p.root, |e| e.prepared.as_ref().map(|x| x.info.clone()));
            let Some(info) = info else {
                return Err(RpcError::new(ErrorCode::NotReady, "bazel info is not known yet (sync first)").retry(2000));
            };
            let ob = std::path::PathBuf::from(&info.output_base);
            let er = std::path::PathBuf::from(&info.execution_root);
            let tl = std::path::PathBuf::from(&info.bazel_testlogs);
            let limit = (cx.reply_limit as usize / 2).saturating_sub(256);
            let max = if p.max_bytes == 0 { limit } else { (p.max_bytes as usize).min(limit) };
            crate::runs::output_read(&p.path, &[ob.as_path(), er.as_path(), tl.as_path()], p.offset, max)
        });
        let c = self.ctx.clone();
        table.register::<m::ModelWriteM, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            model_write(&c, cx.session, &consent, &p.files)
        });
        let c = self.ctx.clone();
        table.register::<m::ModelIdeSettingsPreview, _>(move |cx, p| {
            let _ = root_consent(cx, &p.root)?;
            let saved = model::load(&c.cfg.root_dir(&p.root));
            let (existing, patched) =
                model::settings_patch(&p.root, saved.as_ref()).map_err(|e| RpcError::new(ErrorCode::BadParams, e))?;
            let old = existing.unwrap_or_default();
            Ok((old != patched).then(|| format!("{}:\n{}", model::SETTINGS_TOML, model::line_diff(&old, &patched))))
        });
        let c = self.ctx.clone();
        table.register::<m::ModelApplyIdeSettings, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            if !consent.may_write_project() {
                return Err(RpcError::new(ErrorCode::Denied, "project.write is not granted"));
            }
            let saved = model::load(&c.cfg.root_dir(&p.root));
            let (existing, patched) = model::settings_patch(&p.root, saved.as_ref()).map_err(|e| RpcError::new(ErrorCode::BadParams, e))?;
            let mut rep = gd_proto::WriteReport::default();
            // A22: the settings name the Go packages driver; write the script (mode 0755) first.
            let driver = gd_model_writers::go::configured_driver(Some(&patched));
            if let Some(d) = saved.as_ref().and_then(|s| s.model.go_driver.as_ref())
                && driver.as_deref().is_some_and(gd_model_writers::go::is_our_driver)
            {
                let text = gd_model_writers::go::driver_script(d);
                if model::write_go_driver(&p.root, &text).map_err(|e| RpcError::new(ErrorCode::Internal, e))? {
                    rep.written.push(gd_model_writers::go::DRIVER_REL.into());
                }
            }
            if existing.as_deref() == Some(patched.as_str()) {
                rep.unchanged.push(model::SETTINGS_TOML.into());
            } else {
                model::write_rel(Path::new(&p.root), model::SETTINGS_TOML, &patched).map_err(|e| RpcError::new(ErrorCode::Internal, e))?;
                rep.written.push(model::SETTINGS_TOML.into());
                c.notify(
                    Ctx::audience(&p.root, Some(cx.session)),
                    Level::Info,
                    "Recommended IDE settings applied",
                    &format!("{} was updated. Reopen the project to apply it (project settings are read when the project opens).", model::SETTINGS_TOML),
                    Vec::new(),
                    None,
                );
            }
            Ok(rep)
        });
        let c = self.ctx.clone();
        table.register::<m::ModelConfigureGo, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            if !consent.may_write_project() {
                return Err(RpcError::new(ErrorCode::Denied, "project.write is not granted"));
            }
            let Some(saved) = model::load(&c.cfg.root_dir(&p.root)) else {
                return Err(RpcError::new(
                    ErrorCode::NotReady,
                    "Sync the project first: the packages driver is set up from the last full sync.",
                ));
            };
            let (rep, configured) =
                model::configure_go(&p.root, &saved).map_err(|e| RpcError::new(ErrorCode::BadParams, e))?;
            let go = gd_model_writers::go::DRIVER_REL;
            let mut body = format!("Wrote {go} (executable)");
            match configured.as_deref() {
                Some(v) if !gd_model_writers::go::is_our_driver(v) => {
                    body.push_str(&format!(". Your own GOPACKAGESDRIVER ({v}) in {} is kept", model::SETTINGS_TOML));
                }
                _ => body.push_str(&format!(" and set GOPACKAGESDRIVER in {}", model::SETTINGS_TOML)),
            }
            body.push_str(". ");
            body.push_str(gd_model_writers::go::REOPEN_HINT);
            c.notify(
                Ctx::audience(&p.root, Some(cx.session)),
                Level::Info,
                "Go packages driver configured",
                &body,
                Vec::new(),
                None,
            );
            Ok(rep)
        });
        let c = self.ctx.clone();
        table.register::<m::ModelAddGitignore, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            if !consent.may_write_project() {
                return Err(RpcError::new(ErrorCode::Denied, "project.write is not granted"));
            }
            let ledger = c.meta(&p.root).written;
            let mut rep = gd_proto::WriteReport::default();
            match model::gitignore_update(&p.root, &ledger).map_err(|e| RpcError::new(ErrorCode::Internal, e))? {
                Some((text, added)) => {
                    model::write_rel(Path::new(&p.root), model::GITIGNORE, &text)
                        .map_err(|e| RpcError::new(ErrorCode::Internal, e))?;
                    rep.written.push(model::GITIGNORE.into());
                    let body = if added.is_empty() {
                        "Updated .gitignore.".to_string()
                    } else {
                        format!("Added {}.", added.join(", "))
                    };
                    c.notify(
                        Ctx::audience(&p.root, Some(cx.session)),
                        Level::Info,
                        "Generated files added to .gitignore",
                        &body,
                        Vec::new(),
                        None,
                    );
                }
                None => rep.unchanged.push(model::GITIGNORE.into()),
            }
            Ok(rep)
        });
        let c = self.ctx.clone();
        table.register::<m::ModelFiles, _>(move |cx, p| {
            let _ = root_consent(cx, &p.root)?;
            let ledger = c.meta(&p.root).written;
            let mut out = Vec::new();
            for (path, h) in &ledger {
                let disk = std::fs::read_to_string(Path::new(&p.root).join(path)).ok();
                let owned = disk.is_some_and(|t| model::hash(&t) == *h);
                out.push(GeneratedFile { path: path.clone(), owned, hash: *h });
            }
            Ok(out)
        });
        let c = self.ctx.clone();
        table.register::<m::DiagnosticsGet, _>(move |cx, p| {
            let _ = root_consent(cx, &p.root)?;
            let key = format!("{:?}", p.set);
            let files = c.with_root(&p.root, |e| e.diags.get(&key).cloned()).unwrap_or_default();
            let start: usize = p.page.cursor.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);
            let limit = if p.page.limit == 0 { 500 } else { (p.page.limit as usize).min(500) };
            let mut items = Vec::new();
            let mut size = 0usize;
            let mut i = start;
            while let Some(f) = files.get(i) {
                let n = serde_json::to_vec(f).map_or(0, |v| v.len());
                if !items.is_empty()
                    && (items.len() >= limit || size + n > (cx.reply_limit as usize).saturating_sub(4096))
                {
                    break;
                }
                size += n;
                items.push(f.clone());
                i += 1;
            }
            Ok(Page {
                items,
                next: (i < files.len()).then(|| i.to_string()),
                total: Some(files.len() as u64),
                ..Default::default()
            })
        });
        let c = self.ctx.clone();
        table.register::<m::ScopeSuggest, _>(move |cx, p| {
            let consent = root_consent(cx, &p.root)?;
            scope_suggest(&c, &p.root, &consent, &p.from, &cx.token)
        });
    }
}

/// The session's consent of `root` (the root must be open in this session).
fn root_consent(cx: &RequestCx, root: &str) -> Result<RootConsent, RpcError> {
    cx.root(root).ok_or_else(|| bad_params(format!("root {root} is not open in this session")))
}

/// The consent of `root` for Bazel work (§8.5): trusted and a Bazel program granted.
fn bazel_consent(cx: &RequestCx, root: &str) -> Result<RootConsent, RpcError> {
    let c = root_consent(cx, root)?;
    if !c.trusted {
        return Err(RpcError::new(ErrorCode::Untrusted, "the project is not trusted (Restricted Mode)"));
    }
    if !(c.grants.bazel || c.grants.bazelisk) {
        return Err(RpcError::new(
            ErrorCode::Denied,
            "running Bazel is not allowed: grant 'process:bazel' or 'process:bazelisk'",
        ));
    }
    Ok(c)
}

fn roots_of(c: &Ctx) -> PathRoots<'_> {
    PathRoots { workspace: &c.cfg.workspace, output_base: None, state_dir: &c.cfg.state_dir }
}

fn host_consent(c: &RootConsent) -> Consent {
    Consent { trusted: c.trusted, grants: c.grants.clone() }
}

fn submit_engine(
    c: &Ctx,
    cx: &RequestCx,
    root: &str,
    consent: &RootConsent,
    req: gd_engine::Request,
    kind: JobKind,
    title: &str,
) -> Result<JobId, RpcError> {
    let Some(engine) = c.engine.get() else {
        return Err(RpcError::new(ErrorCode::Internal, "the engine thread is not running"));
    };
    engine
        .submit(root, host_consent(consent), consent.settings.wire.clone(), req, kind, title, cx.session, SUBMIT_WAIT)
        .map_err(|e| RpcError::new(ErrorCode::BadParams, e))
}

/// `job.list`: the daemon's jobs plus the lanes' jobs no composite job owns (WP23's T1, MCP queries).
pub fn job_list(c: &Ctx, root: Option<&str>) -> Vec<JobInfo> {
    let mut out = c.jobs.running(root);
    let owned = c.jobs.owned_lanes();
    out.extend(c.lanes.jobs(root).into_iter().filter(|j| !owned.contains(&j.job)));
    out
}

/// `job.cancel` of any job.
pub fn cancel_job(c: &Ctx, job: JobId) {
    match c.jobs.get(job) {
        Some((Owner::Engine, cancel, _, false)) => {
            cancel.store(true, Ordering::Relaxed);
            if let Some(e) = c.engine.get() {
                e.send(Msg::Cancel(job));
            }
        }
        Some((Owner::Native, cancel, _, false)) => {
            cancel.store(true, Ordering::Relaxed);
        }
        Some((_, _, _, true)) => {}
        None => match c.jobs.owner_of_lanes(job) {
            Some(composite) => cancel_job(c, composite),
            None => c.lanes.cancel(job),
        },
    }
}

/// `model.write` (the user's explicit "Regenerate"): the saved model's files, user-owned ones merged / replaced.
fn model_write(c: &Ctx, session: u64, consent: &RootConsent, files: &[gd_proto::ModelFile]) -> Result<JobId, RpcError> {
    let root = consent.root.clone();
    if !consent.may_write_project() {
        return Err(RpcError::new(ErrorCode::Denied, "project.write is not granted"));
    }
    let to = Ctx::audience(&root, Some(session));
    let title = "Regenerate language-server files";
    let (job, _) = c.jobs.add(JobKind::ModelWrite, title, Priority::P0Interactive, &root, session, Owner::Native);
    c.job_started(job, JobKind::ModelWrite, title, to.clone(), session);
    let Some(saved) = model::load(&c.cfg.root_dir(&root)) else {
        c.notify(
            to.clone(),
            Level::Info,
            "Sync the project first",
            "Language-server files are generated from the last full sync, and there is none yet.",
            vec![super::action("Sync", "sync")],
            None,
        );
        c.job_finished(job, JobKind::ModelWrite, false, Outcome::Failed { msg: "no sync yet".into() }, to);
        return Ok(job);
    };
    let eclipse = files.is_empty() || files.contains(&gd_proto::ModelFile::Eclipse);
    let pyright = files.is_empty() || files.contains(&gd_proto::ModelFile::Pyright);
    let want = model::Want { eclipse, pyright, explicit: true };
    if model::wanted(&saved.model, want).is_empty() {
        c.notify(
            to.clone(),
            Level::Info,
            "No language-server files to write",
            "The project has no Java, Kotlin or Python targets.",
            Vec::new(),
            None,
        );
        c.job_finished(job, JobKind::ModelWrite, true, Outcome::Complete, to);
        return Ok(job);
    }
    let rep = t2::write_model_files(c, &root, &saved.model, &saved.prefix, want);
    if rep.errors.is_empty() {
        // The explicit write replaced what the last sync had to leave alone (a hand-written file stays listed).
        let kept = rep.user_owned.clone();
        let _ = c.update_meta(&root, |m| {
            m.model_skip.retain(|s| match s.split_once(':') {
                Some(("user_owned" | "user_edited", f)) => kept.iter().any(|k| k == f),
                _ => s != "write_error",
            })
        });
    }
    for l in rep.log_lines() {
        c.output(job, to.clone(), &format!("[gleisdreieck] {l}\n"));
    }
    if !rep.errors.is_empty() {
        c.notify(
            to.clone(),
            Level::Error,
            "Language-server files could not be written",
            &rep.errors.join("\n"),
            vec![super::action("Show log", "show-log")],
            None,
        );
        c.job_finished(job, JobKind::ModelWrite, false, Outcome::Failed { msg: rep.errors.join("; ") }, to);
        return Ok(job);
    }
    let mut body = if rep.written.is_empty() {
        "The files are up to date.".to_string()
    } else {
        format!("Written: {}.", rep.written.join(", "))
    };
    if !rep.user_owned.is_empty() {
        body.push_str(&format!(
            " Kept your own {} (not generated by the plugin; delete it to have it generated).",
            rep.user_owned.join(", ")
        ));
    }
    let t = if rep.written.is_empty() { "Language-server files unchanged" } else { "Language-server files updated" };
    c.notify(to.clone(), Level::Info, t, &body, Vec::new(), None);
    c.job_finished(job, JobKind::ModelWrite, true, Outcome::Complete, to);
    Ok(job)
}

/// `scope.suggest`: the packages of the open files / directories / git working set as a `.bazelproject`, with the
/// scope and closure sizes.
fn scope_suggest(
    c: &Ctx,
    _root: &str,
    consent: &RootConsent,
    from: &ScopeFrom,
    token: &gd_store::CancelToken,
) -> Result<ScopeSuggestion, RpcError> {
    let snap = c.index.snapshot().ok_or_else(|| RpcError::new(ErrorCode::NotReady, "index not ready").retry(500))?;
    let dirs: BTreeSet<String> = match from {
        ScopeFrom::OpenFiles { files } => {
            let v: Vec<String> = files.iter().filter_map(|f| validate::ws_rel(f).ok()).take(1_000).collect();
            scope::packages_of_files(&snap, &v)
        }
        ScopeFrom::Dirs { dirs } => dirs.iter().filter_map(|d| validate::ws_rel(d).ok()).take(1_000).collect(),
        ScopeFrom::WorkingSet => {
            let files = working_set(&c.cfg.workspace);
            scope::packages_of_files(&snap, &files)
        }
        ScopeFrom::Unknown => return Err(bad_params("unknown scope source")),
    };
    if dirs.is_empty() {
        return Err(bad_params("no files or directories to build a scope from"));
    }
    let patterns = scope::dir_patterns(&dirs);
    let sc = scope::compute(&snap, &patterns, false);
    token.check().map_err(crate::server::table::store_error)?;
    let large = consent.settings.workspace.large_repo_targets.max(1);
    let est = scope::estimate(&snap, &sc.ids, -1, large, token);
    Ok(ScopeSuggestion {
        view_text: scope::view_text(&dirs),
        targets_estimate: est.scope,
        closure_estimate: est.closure,
    })
}

/// Changed files of the git working set (`git status --porcelain=v1 -z`; empty when git is unavailable).
fn working_set(workspace: &Path) -> Vec<String> {
    let Ok(args) =
        crate::security::argv::git_argv(&crate::security::argv::GitCmd::Status { pathspecs: Vec::new() }, false)
    else {
        return Vec::new();
    };
    let mut cmd = std::process::Command::new("git");
    cmd.args(&args).current_dir(workspace);
    for (k, v) in crate::security::argv::GIT_ENV {
        cmd.env(k, v);
    }
    let Ok(out) = cmd.output() else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    out.stdout
        .split(|b| *b == 0)
        .filter_map(|e| std::str::from_utf8(e).ok())
        .filter(|e| e.len() > 3)
        .filter_map(|e| e.get(3..))
        .map(str::to_string)
        .take(10_000)
        .collect()
}

fn shutdown(c: &Ctx) {
    for root in c.root_names() {
        for (_, _, cancel, _) in c.jobs.of_root(&root) {
            cancel.store(true, Ordering::Relaxed);
        }
    }
    if let Some(e) = c.engine.get() {
        e.stop();
    }
}

/// Whether the daemon has never committed a sync of `root`.
fn meta_never_synced(c: &Ctx, root: &str) -> bool {
    let m = c.meta(root);
    m.last_sync_ms.is_none() && m.lsp.generation == 0
}

/// The server extension of WP24b.
pub struct SyncExtension {
    ctx: Arc<Ctx>,
}

impl SyncExtension {
    fn consent_of(open: &RootOpen, state: &RootState) -> RootConsent {
        RootConsent {
            root: open.root.clone(),
            workspace_rel: state.workspace_rel.clone(),
            trusted: open.trusted,
            grants: open.grants.clone(),
            settings: Arc::new(crate::config::DaemonSettings::from(&open.settings)),
            written: Arc::new(open.written.clone()),
            pv_override: open.pv_override.clone(),
        }
    }
}

impl Extension for SyncExtension {
    fn busy(&self) -> bool {
        self.ctx.jobs.busy()
    }

    fn on_root_open(&self, session: u64, open: &RootOpen, _previous: Option<&RootOpen>, state: &mut RootState) {
        let c = &self.ctx;
        let root = open.root.clone();
        let consent = Self::consent_of(open, state);
        c.with_root(&root, |e| {
            e.consent = Some(consent.clone());
            e.sessions.insert(session);
        });
        if let Some(engine) = c.engine.get() {
            engine.send(Msg::Consent { root: root.clone(), consent: host_consent(&consent) });
        }
        // E-15: files the in-IDE fallback wrote stay ours.
        if !open.written.is_empty() {
            let mut ledger = c.meta(&root).written;
            if model::merge_ledger(&root, &mut ledger, &open.written) {
                let _ = c.update_meta(&root, |m| m.written = ledger);
            }
        }
        if !open.trusted {
            for (job, owner, cancel, _) in c.jobs.of_root(&root) {
                cancel.store(true, Ordering::Relaxed);
                if matches!(owner, Owner::Engine)
                    && let Some(e) = c.engine.get()
                {
                    e.send(Msg::Cancel(job));
                }
            }
            return;
        }
        // A self-check report of an older format (0.1.4's copied text has names): never left for "Copy report".
        super::selfcheck::purge_legacy_reports(std::path::Path::new(&root));
        // An interrupted sync: offer to resume it (once per daemon run and root).
        if let Some(r) = super::shards::ResumeFiles::new(&c.cfg.state_dir, &root).load() {
            let first = c.with_root(&root, |e| !std::mem::replace(&mut e.resume_notified, true));
            let running = c.with_root(&root, |e| e.t2.is_some());
            if first && !running {
                let total = r.header.shards_total.max(r.header.shards_done.saturating_add(1));
                c.notify(
                    Audience::Root(root.clone()),
                    Level::Warning,
                    &format!("Sync interrupted at shard {}/{total}", r.header.shards_done.saturating_add(1)),
                    &format!(
                        "The analysis sync stopped after {} of ≈ {total} shards (the daemon or the IDE stopped while it \
                         ran). Resume continues with the remaining shards.",
                        r.header.shards_done
                    ),
                    vec![super::action("Resume", if r.header.build { "sync-build" } else { "sync" })],
                    Some("t2-resume"),
                );
            }
        }
        // 0.2.1: switched from the in-IDE engine to the daemon: the language-server files are the in-IDE engine's
        // and the daemon has no sync state (its self-check said SYNC_NEVER_RAN). Offer the first daemon sync once
        // (never started by itself: a large repository is never synced automatically, D26).
        if meta_never_synced(c, &root)
            && let Some(age) = super::selfcheck::model_files_age(&root)
            && !c.with_root(&root, |e| std::mem::replace(&mut e.first_sync_offered, true))
        {
            c.notify(
                Audience::Root(root.clone()),
                Level::Info,
                "No sync with gleisdreieck-daemon yet",
                &format!(
                    "The language-server files of this project were written by the in-IDE engine ({}). Sync once \
                     with the daemon so that they follow its index and Bazel's current configuration.",
                    super::selfcheck::ago(age)
                ),
                vec![super::action("Sync", "sync")],
                Some("daemon-first-sync"),
            );
        }
        // docs/DESIGN-v4-lsp.md §1.4: a model of an older version needs a sync; the options are checked once per
        // daemon run (no Bazel command unless the rc files or the lockfile changed since the sync).
        let meta = c.meta(&root);
        if meta.last_sync_ms.is_some()
            && meta.config.is_none()
            && model::load(&c.cfg.root_dir(&root)).is_some_and(|s| s.version < model::MODEL_VERSION)
        {
            super::lsp_state::mark_old_model(c, &root);
        }
        if !c.with_root(&root, |e| std::mem::replace(&mut e.lsp_checked_on_open, true)) {
            super::lsp_state::check_options(c, &root);
        }
        // The `sync_flags` rule shown once in the status tooltip.
        let flags = super::flags::non_neutral(&[], &open.settings.sync_flags);
        if !flags.is_empty()
            && super::flags::setting(&open.settings.analysis_on_open) == super::flags::AnalysisOnOpen::Auto
        {
            state.status.tooltip = format!("{} ({})", super::flags::FLAGS_TEXT, flags.join(" "));
        }
    }

    fn on_root_closed(&self, session: u64, root: &str, last: bool) {
        let c = &self.ctx;
        c.with_root(root, |e| {
            e.sessions.remove(&session);
        });
        if !last {
            return;
        }
        // §3.8: the last close cancels the root's interactive jobs (builds, commands, T3, an interactive sync).
        for (job, owner, cancel, kind) in c.jobs.of_root(root) {
            let interactive = c.jobs.get(job).is_some_and(|(_, _, i, _)| i.priority == Priority::P0Interactive);
            if matches!(kind, JobKind::Build | JobKind::Command | JobKind::Analysis | JobKind::ModelWrite)
                || interactive
            {
                cancel.store(true, Ordering::Relaxed);
                if matches!(owner, Owner::Engine)
                    && let Some(e) = c.engine.get()
                {
                    e.send(Msg::Cancel(job));
                }
            }
        }
        if let Some(e) = c.engine.get() {
            e.send(Msg::Close(root.to_string()));
        }
    }

    fn fill_status(&self, root: Option<&str>, status: &mut WorkspaceStatus) {
        let Some(root) = root else { return };
        let c = &self.ctx;
        let running = c.with_root(root, |e| e.t2.is_some());
        let meta = c.meta(root);
        status.sync = if running {
            SyncStatusWire::Syncing
        } else {
            match meta.last_sync_ms {
                Some(at) => SyncStatusWire::Synced { at_ms: at, partial: meta.partial },
                None => SyncStatusWire::NeverSynced,
            }
        };
        if running {
            status.busy = true;
            if !matches!(status.phase, Phase::Syncing { .. }) && status.phase == Phase::Ready {
                status.phase = Phase::Syncing { shard: 0, shards: 0 };
            }
        }
        if meta.config.is_some() || meta.lsp.state != gd_sync::config::ChannelState::Fresh {
            if !running && meta.lsp.state == gd_sync::config::ChannelState::StaleOptions {
                status.sync = SyncStatusWire::OutOfDate;
            }
            status.lsp = Some(super::lsp_state::wire(&meta.lsp));
        }
    }

    fn shutdown(&self) {
        shutdown(&self.ctx);
    }
}
