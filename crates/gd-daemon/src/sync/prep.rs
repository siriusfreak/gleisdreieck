//! S1–S6 of a daemon sync (docs/DESIGN.md §4.2.2 as adapted by DESIGN-v3-daemon §5.4.3/§11.1): the project view,
//! `bazel info`, the options probe, gazelle, the repository mapping (`mod dump_repo_mapping`, the root module's direct
//! dependencies from `MODULE.bazel` — `mod graph` only when the file cannot be used —, `mod show_repo`, `//external:*`
//! in WORKSPACE mode) and the aspect files under `.bazelbsp/`. S4 (the per-sync query) does not exist in daemon mode:
//! T1 is the index. Every Bazel command goes through the lanes ([`super::bazel::run`]); the metadata commands have
//! time limits ([`gd_bazel_cli::timeouts`]) after which the step's failure fallback applies.
//! The result ([`Prepared`]) is cached per root; T3 batches reuse it while its inputs are unchanged.

use super::bazel::{self, Command, usable};
use super::view::{self, Origin, Placement, ViewData};
use super::{Ctx, TOOL_TAG, action, repos};
use crate::lanes::{Audience, JobClass, JobSpec, LaneChoice, Prio};
use crate::server::RootConsent;
use gd_bazel_cli::mod_out::{ModuleDep, ShowRepo};
use gd_bazel_cli::{self as cli, BazelInfo, BazelStatus, Common, EffectiveOptions, timeouts};
use gd_bep::diagnostics::BuildDiag;
use gd_bep::tail::TailItem;
use gd_core::{Severity, paths};
use gd_label::RepoMapping;
use gd_label::patterns::TargetPattern;
use gd_proto::{JobId, JobKind, Level, Phase, UiAction};
use gd_sync::aspect::{self, AspectConfig};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// `show_repo` retries without a rejected repository (HG `resolveOneModuleBatch`).
const MAX_SHOW_RETRIES: u32 = 8;
/// A cached [`Prepared`] older than this is recomputed even when its inputs are unchanged.
pub const PREPARED_TTL_S: u64 = 3600;

/// The result of S1–S6.
#[derive(Debug, Clone)]
pub struct Prepared {
    /// Project view.
    pub view: ViewData,
    /// Package prefix (`""` or `"sub/"`).
    pub prefix: String,
    /// The view's sync patterns (`derived_patterns`).
    pub patterns: Vec<TargetPattern>,
    /// Where each pattern comes from.
    pub origins: Vec<Origin>,
    /// `bazel info`.
    pub info: BazelInfo,
    /// Effective options of the probe.
    pub eff: EffectiveOptions,
    /// Repository mapping.
    pub mapping: RepoMapping,
    /// Repositories known not to be local.
    pub nonlocal: BTreeSet<String>,
    /// The aspect configuration.
    pub aspect: AspectConfig,
    /// Apparent name of rules_go's repository in the root module (A22, `gd_sync::rulesets::rules_go_repo`).
    pub rules_go: String,
    /// Builder options (tool tag, project-view flags + the root's sync flags).
    pub common: Common,
    /// Unsupported Bazel version (D11).
    pub unsupported: Option<String>,
    /// Fingerprint of the inputs (view files, MODULE/WORKSPACE/.bazelversion, `.bazelrc` and the rc files it
    /// imports, `~/.bazelrc`, `MODULE.bazel.lock`, settings): the cheap key of docs/DESIGN-v4-lsp.md §1.2.
    pub key: u64,
    /// The effective configuration of this preparation (D29): the options key of the model.
    pub config: gd_sync::config::EffectiveConfig,
    /// The companion aspect's label when generated sources are on (`generatedSources = auto` and a JVM rule set;
    /// docs/DESIGN-v4-lsp.md §2.1).
    pub gensrc: Option<String>,
    /// The companion aspect's label when the sync builds library jars (`libraryJars = auto` and a JVM rule set;
    /// 0.2.2, [`gd_sync::libjars`]).
    pub libjars: Option<String>,
    /// Metadata commands that timed out (`"<what>: timed out after N s; continuing without …"`): shown in the sync's
    /// final status; such a result is not reused by the next sync.
    pub degraded: Vec<String>,
    /// When it was computed.
    pub at: Instant,
}

/// Why S1–S6 stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepError {
    /// Cancelled.
    Cancelled,
    /// No `project.write` (aspect files) or `infoSource = query`: the sync is index-only.
    QueryOnly(String),
    /// Failed: notification title, body, actions.
    Failed {
        /// Title.
        title: String,
        /// Body.
        body: String,
        /// Actions.
        actions: Vec<UiAction>,
    },
}

fn failed(title: &str, body: impl Into<String>, actions: Vec<UiAction>) -> PrepError {
    PrepError::Failed { title: title.to_string(), body: body.into(), actions }
}

/// The context of one preparation.
pub struct PrepCx<'a> {
    /// Daemon context.
    pub ctx: &'a Ctx,
    /// Project root.
    pub root: &'a str,
    /// The requesting root's consent.
    pub consent: &'a RootConsent,
    /// Composite job.
    pub job: JobId,
    /// Kind (lanes `JobSpec`).
    pub kind: JobKind,
    /// Owning session.
    pub session: Option<u64>,
    /// Priority of the commands.
    pub priority: Prio,
    /// Cancel flag.
    pub cancel: &'a AtomicBool,
    /// A full sync (gazelle runs, the probe is not skipped).
    pub full: bool,
    /// Log lines (flushed to the job output by the caller).
    pub log: Vec<String>,
    /// Sync diagnostics (view problems, pattern errors).
    pub diags: Vec<BuildDiag>,
}

impl PrepCx<'_> {
    fn to(&self) -> Audience {
        Ctx::audience(self.root, self.session)
    }

    /// Notes a log line (also to the job output at once).
    pub fn note(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.ctx.output(self.job, self.to(), &format!("[gleisdreieck] {msg}\n"));
        self.log.push(msg);
    }

    fn status(&self, text: &str, tooltip: &str) {
        self.ctx.status(self.root, text, tooltip, Phase::Syncing { shard: 0, shards: 0 }, true);
    }

    /// A metadata command timed out and the sync continues with its fallback: log line and status; the message is
    /// returned for [`Prepared::degraded`].
    fn timed_out(&mut self, secs: u64, what: &str, without: &str) -> String {
        let msg = format!("{what}: timed out after {secs} s; continuing without {without}");
        self.status(
            &format!("Bazel: {msg}"),
            "The Bazel command did not finish in time and was stopped; the sync continues with less information.",
        );
        self.note(msg.clone());
        msg
    }

    fn notify_once(&mut self, key: &str, level: Level, title: &str, body: &str, actions: Vec<UiAction>) {
        let k = format!("once:{key}");
        if self.ctx.meta(self.root).onboarding.get(&k).copied().unwrap_or(false) {
            return;
        }
        let _ = self.ctx.update_meta(self.root, |m| {
            m.onboarding.insert(k.clone(), true);
        });
        self.ctx.notify(Audience::Root(self.root.to_string()), level, title, body, actions, Some(key));
    }

    /// The lanes spec of a prep command.
    pub fn spec(&self, title: &str) -> JobSpec {
        let mut s = JobSpec::new(self.kind, title, self.priority);
        s.class = JobClass::Plain;
        s.lane = LaneChoice::Main;
        s.root = Some(self.root.to_string());
        s.session = self.session;
        s
    }

    /// Runs one command (logged like v2.1: `$ bazel …` and `exit N (Status) after T`).
    pub fn run(&mut self, cmd: Command, label: &str, bep: Option<&mut dyn bazel::BepSink>) -> bazel::Run {
        self.status(&format!("Bazel: {label}"), "Sync");
        let shown: Vec<String> = cmd.inv.argv().iter().map(|a| shell_word(a)).collect();
        self.note(format!("$ bazel {}", shown.join(" ")));
        let (ctx, job) = (self.ctx, self.job);
        let r = bazel::run(&ctx.lanes, cmd, self.cancel, bep, &self.consent.workspace_rel, &mut |lj| {
            ctx.jobs.add_lanes(job, lj)
        });
        let secs = r.elapsed.as_secs_f64();
        self.note(format!("{} ({:?}) after {secs:.1} s", r.exit_text(), r.status()));
        r
    }

    fn data_dir(&self) -> PathBuf {
        self.ctx.cfg.state_dir.join("bep")
    }
}

/// A word as a shell would need it (log lines only).
pub fn shell_word(a: &str) -> String {
    if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_=/.,:@+%^".contains(c)) {
        a.to_string()
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

/// Java `os.name` of the machine Bazel runs on, from `bazel info` (v2.1 `os_of`).
pub fn os_of(info: &BazelInfo) -> String {
    let ob = info.output_base.as_str();
    let b = ob.as_bytes();
    let config = info.bazel_bin.rsplit_once("/bazel-out/").map_or("", |(_, c)| c);
    if config.contains("windows")
        || (b.len() >= 3 && b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':'))
    {
        "windows".into()
    } else if config.starts_with("darwin")
        || ["/private/var/", "/var/folders/", "/Users/"].iter().any(|p| ob.starts_with(p))
    {
        "mac os x".into()
    } else {
        "linux".into()
    }
}

/// Builder options of a root: the view's flags plus the root's `sync_flags` setting.
pub fn common(view: &gd_projectview::ProjectView, consent: &RootConsent) -> Common {
    let mut sync_flags = view.sync_flags.clone();
    sync_flags.extend(consent.settings.wire.sync_flags.iter().cloned());
    Common {
        tool_tag: TOOL_TAG.to_string(),
        color: false,
        build_flags: view.build_flags.clone(),
        sync_flags,
        debug_flags: view.debug_flags.clone(),
        user_flags: Vec::new(),
    }
}

/// The inputs fingerprint of a root (cheap, no Bazel; the cheap key of docs/DESIGN-v4-lsp.md §1.2): view files, the
/// workspace's MODULE/WORKSPACE/`.bazelversion`/`MODULE.bazel.lock`, the `.bazelrc` chain (every `import`/`try-import`
/// inside the workspace, e.g. `%workspace%/user.bazelrc`), `~/.bazelrc`, the settings that shape the aspect.
pub fn inputs_key(root: &Path, workspace: &Path, view: &ViewData, consent: &RootConsent) -> u64 {
    let w = &consent.settings.wire;
    let mut text =
        format!("{}\u{0}{:?}\u{0}{}\u{0}{}", view.fingerprint(), w.sync_flags, w.generated_sources, w.library_jars);
    for f in ["MODULE.bazel", "MODULE.bazel.lock", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod", ".bazelversion"]
    {
        text.push_str(&format!("\u{0}{f}\u{1}"));
        if let Ok(c) = std::fs::read_to_string(workspace.join(f)) {
            text.push_str(&c);
        }
    }
    for (rel, rc) in crate::index::t0_walk::read_bazelrc_chain(workspace) {
        text.push_str(&format!("\u{0}{rel}\u{1}{rc}"));
    }
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(c) = std::fs::read_to_string(Path::new(&home).join(".bazelrc"))
    {
        text.push_str("\u{0}~/.bazelrc\u{1}");
        text.push_str(&c);
    }
    text.push_str(&root.to_string_lossy());
    gd_core::fnv1a64(text.as_bytes())
}

/// `fnv1a64` of `MODULE.bazel.lock`, else of `MODULE.bazel` (`EffectiveConfig::lock_hash`).
pub fn lock_hash(workspace: &Path) -> Option<u64> {
    ["MODULE.bazel.lock", "MODULE.bazel"]
        .iter()
        .find_map(|f| std::fs::read(workspace.join(f)).ok())
        .map(|b| gd_core::fnv1a64(&b))
}

/// The effective configuration of a probe (`cmd_line` empty when the probe failed or was skipped).
pub fn effective_config(
    common: &Common,
    cmd_line: Vec<String>,
    release: Option<String>,
    program: &Path,
    workspace: &Path,
) -> gd_sync::config::EffectiveConfig {
    gd_sync::config::EffectiveConfig {
        cmd_line,
        sync_flags: common.sync_flags.clone(),
        build_flags: common.build_flags.clone(),
        startup: Vec::new(),
        bazel_binary: Some(program.to_string_lossy().to_string()),
        bazel_release: release,
        lock_hash: lock_hash(workspace),
    }
}

/// Whether generated sources are materialised for a root: setting `generatedSources` ≠ `off` and a JVM rule set.
pub fn gensrc_enabled(consent: &RootConsent, cfg: &AspectConfig) -> bool {
    let on = !consent.settings.wire.generated_sources.trim().eq_ignore_ascii_case("off");
    on && (cfg.bindings.contains_key(&aspect::RuleSet::Java) || cfg.bindings.contains_key(&aspect::RuleSet::Kotlin))
}

/// Whether the sync builds library jars for a root (0.2.2): setting `libraryJars` ≠ `off` and a JVM rule set.
pub fn libjars_enabled(consent: &RootConsent, cfg: &AspectConfig) -> bool {
    let on = !consent.settings.wire.library_jars.trim().eq_ignore_ascii_case("off");
    on && (cfg.bindings.contains_key(&aspect::RuleSet::Java) || cfg.bindings.contains_key(&aspect::RuleSet::Kotlin))
}

/// S1: the view (diagnostics of its problems go to `px.diags`).
pub fn load_view(px: &mut PrepCx<'_>) -> ViewData {
    let root = Path::new(px.root);
    let (v, log) = view::load(
        root,
        &px.consent.settings.wire.project_view_file,
        px.consent.pv_override.as_deref(),
        px.consent.may_write_project(),
    );
    for l in log {
        px.note(l);
    }
    px.diags.extend(view::problem_diags(px.root, &v));
    if let Some(b) = v.view().bazel_binary.clone() {
        px.notify_once(
            "bazel-binary",
            Level::Info,
            "bazel_binary is not used",
            &format!(
                "The project view sets bazel_binary: {b}. The daemon runs the Bazel program on its PATH (or \
                 `bazel` in daemon.toml) instead."
            ),
            Vec::new(),
        );
    }
    v
}

/// S1–S6 (see the module docs). `cached`: a previous result of the same root (its repository mapping and aspect are
/// reused when the inputs fingerprint is unchanged; `bazel info` always runs again).
pub fn prepare(px: &mut PrepCx<'_>, cached: Option<&Prepared>) -> Result<Prepared, PrepError> {
    let v = load_view(px);
    // ---- S2: bazel info
    let cmd = Command::new(cli::info(), px.spec("Reading bazel info")).timed(timeouts::INFO_S);
    let r = px.run(cmd, "reading bazel info", None);
    if r.timed_out {
        px.note(format!("bazel info timed out after {} s", timeouts::INFO_S));
        return Err(failed(
            "Bazel sync failed",
            format!(
                "bazel info did not finish within {} s and was stopped. Check that Bazel can start in this workspace \
                 (e.g. `bazel info` in a terminal) and sync again.",
                timeouts::INFO_S
            ),
            vec![action("Show log", "show-log")],
        ));
    }
    if r.was_cancelled() {
        return Err(PrepError::Cancelled);
    }
    let info = match usable(r.status()).then(|| cli::parse_info(&r.stdout)) {
        Some(Ok(i)) => i,
        other => {
            let e = match other {
                Some(Err(e)) => e.to_string(),
                _ => String::new(),
            };
            let first = r.first_error().unwrap_or(e);
            let low = r.stderr_tail.to_lowercase();
            if low.contains("within a workspace") {
                return Err(failed(
                    "Not a Bazel workspace",
                    "Open the Bazel workspace directory (the one containing MODULE.bazel) as the project.",
                    Vec::new(),
                ));
            }
            let body = if first.is_empty() {
                format!("bazel info failed ({}).", r.exit_text())
            } else {
                format!("bazel info failed: {first}")
            };
            return Err(failed("Bazel sync failed", body, vec![action("Show log", "show-log")]));
        }
    };
    let mut unsupported = None;
    if let Some(ver) = &info.release
        && let Some(msg) = cli::unsupported_version_message(ver)
    {
        px.notify_once(
            &format!("unsupported-bazel-{ver}"),
            Level::Warning,
            &format!("Bazel {ver} is not supported"),
            &msg,
            Vec::new(),
        );
        unsupported = Some(ver.to_string());
    }
    let prefix = match view::package_prefix(&info.workspace, px.root) {
        Placement::Prefix(p) => p,
        Placement::WorkspaceBelowRoot => {
            return Err(failed(
                "Not a Bazel workspace",
                "Open the Bazel workspace directory (the one containing MODULE.bazel) as the project.",
                Vec::new(),
            ));
        }
        Placement::Elsewhere => {
            let body = format!("The project root {} is not inside the Bazel workspace {}.", px.root, info.workspace);
            return Err(failed("Bazel sync failed", body, Vec::new()));
        }
    };
    if !prefix.is_empty() {
        px.note(format!("project root is below the workspace root: package prefix //{prefix}"));
    }
    if prefix.is_empty()
        && let Some(text) = view::read_project(Path::new(px.root), ".bazelignore")
        && view::bazelignore_lists_aspect(&text, &prefix)
    {
        let path = paths::join(px.root, ".bazelignore");
        px.diags.push(view::diag(&path, 1, None, Severity::Error, ".bazelbsp must not be listed in .bazelignore"));
        return Err(failed(
            "Bazel sync failed",
            ".bazelignore lists .bazelbsp: Bazel cannot load the aspect from an ignored directory. Remove the entry \
             and sync again.",
            vec![action("Show log", "show-log")],
        ));
    }
    // ---- patterns
    let answers = view::build_file_answers(Path::new(px.root), v.view());
    let patterns = match view::patterns(v.view(), &prefix, &answers).and_then(|p| {
        if p.iter().any(|t| !t.exclude) {
            Ok(p)
        } else {
            Err("no `targets:` or derived `directories:` to sync".to_string())
        }
    }) {
        Ok(p) => p,
        Err(e) => {
            px.diags.push(view::file_diag(px.root, &v, Severity::Error, &e));
            return Err(failed(
                "Bazel sync failed",
                format!("The project view selects no targets: {e}"),
                vec![action("Open project view", "open-project-view")],
            ));
        }
    };
    let origins = view::origins(v.view(), &prefix);
    // ---- route (§4.2.3 in daemon mode: the aspect needs project.write; `infoSource = query` = index only)
    if !px.consent.may_write_project() {
        px.notify_once(
            "grant-project-write",
            Level::Info,
            "Full Bazel sync needs write access",
            "Full sync writes the IntelliJ aspect into .bazelbsp/ — grant 'project.write' for libraries, Python paths \
             and test data.",
            vec![action("Grant access", "open-permissions")],
        );
        return Err(PrepError::QueryOnly("Info source: query (grant 'project.write' for the aspect sync)".into()));
    }
    if px.consent.settings.wire.info_source == "query" {
        return Err(PrepError::QueryOnly("Info source: query (setting infoSource)".into()));
    }
    px.note(format!("info source: output base ({})", info.output_base));
    let common = common(v.view(), px.consent);
    let key = inputs_key(Path::new(px.root), &px.ctx.cfg.workspace, &v, px.consent);
    if let Some(c) = cached.filter(|c| c.key == key && c.info.release == info.release && c.degraded.is_empty()) {
        // Same inputs: the probe, repository mapping and aspect files are still valid.
        let mut p = c.clone();
        p.view = v;
        p.info = info;
        p.patterns = patterns;
        p.origins = origins;
        p.prefix = prefix;
        p.common = common;
        p.unsupported = unsupported;
        p.at = Instant::now();
        p.gensrc = gensrc_enabled(px.consent, &p.aspect).then(|| gd_sync::gensrc::aspect_label(&p.aspect));
        p.libjars = libjars_enabled(px.consent, &p.aspect).then(|| gd_sync::gensrc::aspect_label(&p.aspect));
        write_aspect(px, &p.aspect, p.gensrc.is_some() || p.libjars.is_some())?;
        return Ok(p);
    }
    let mut degraded = Vec::new();
    // ---- S2b: options probe
    let (eff, cmd_line) = probe(px, &common, &mut degraded)?;
    let release = info.release.as_ref().map(ToString::to_string);
    let config = effective_config(&common, cmd_line, release, &px.ctx.cfg.program, &px.ctx.cfg.workspace);
    // ---- S3: gazelle
    if px.full
        && let Some(label) = v.view().gazelle_target.clone().filter(|l| !l.trim().is_empty())
    {
        let inv = cli::run_label(&common, label.trim(), &[]);
        let r = px.run(Command::new(inv, px.spec("Running gazelle")), "running gazelle", None);
        if r.was_cancelled() {
            return Err(PrepError::Cancelled);
        }
        if !usable(r.status()) {
            px.ctx.notify(
                px.to(),
                Level::Warning,
                "Gazelle failed",
                &format!("{label} failed ({}); the sync continues.", r.exit_text()),
                vec![action("Show log", "show-log")],
                None,
            );
        }
    }
    // ---- S5: repository mapping
    let (mapping, nonlocal, direct, show) = repo_mapping(px, &info, &v, &mut degraded)?;
    // ---- S6: aspect
    let detected = gd_sync::rulesets::detect(
        &mapping,
        &v.view().enabled_rules,
        info.release.as_ref(),
        &info.semantics,
        &direct,
        &show,
    );
    for n in &detected.notes {
        px.note(n.clone());
        px.notify_once(&format!("ruleset-note:{n}"), Level::Warning, "Bazel rule set", n, Vec::new());
    }
    let cfg = AspectConfig {
        dir: aspect::DIR_NAME.to_string(),
        package_prefix: prefix.clone(),
        bazel_version: info.release.clone().unwrap_or(cli::FALLBACK_VERSION),
        os: os_of(&info),
        bindings: detected.bindings,
        attr_aspects: v.view().aspects_attrs.clone(),
        drop_no_ide: v.view().drop_no_ide,
    };
    let gensrc = gensrc_enabled(px.consent, &cfg).then(|| gd_sync::gensrc::aspect_label(&cfg));
    let libjars = libjars_enabled(px.consent, &cfg).then(|| gd_sync::gensrc::aspect_label(&cfg));
    write_aspect(px, &cfg, gensrc.is_some() || libjars.is_some())?;
    let rules_go = gd_sync::rulesets::rules_go_repo(&mapping, &direct);
    Ok(Prepared {
        view: v,
        prefix,
        patterns,
        origins,
        info,
        eff,
        mapping,
        nonlocal,
        aspect: cfg,
        rules_go,
        common,
        unsupported,
        key,
        config,
        gensrc,
        libjars,
        degraded,
        at: Instant::now(),
    })
}

/// S6: writes the aspect files that differ (atomic, never through a symlink outside the root); with `gensrc`, the
/// companion aspect `.bazelbsp/gd/gd_gensrc.bzl` too (docs/DESIGN-v4-lsp.md §2.1).
fn write_aspect(px: &mut PrepCx<'_>, cfg: &AspectConfig, gensrc: bool) -> Result<(), PrepError> {
    let mut files = aspect::materialize(cfg);
    if gensrc {
        files.extend(gd_sync::gensrc::materialize(cfg));
    }
    let total = files.len();
    let mut written = 0usize;
    let root = Path::new(px.root);
    for (path, text) in files {
        let abs = root.join(&path);
        if std::fs::read_to_string(&abs).ok().as_deref() == Some(text.as_str()) {
            continue;
        }
        let res = abs
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| crate::lifecycle::write_atomic(&abs, text.as_bytes()));
        if let Err(e) = res {
            return Err(failed(
                "Bazel sync failed",
                format!("Cannot write the aspect file {path}: {e}"),
                vec![action("Show log", "show-log")],
            ));
        }
        written += 1;
    }
    let names: Vec<&str> = cfg.bindings.keys().map(|r| r.ia_name()).collect();
    px.note(format!("aspect: {written} of {total} files written; rule sets: [{}]", names.join(", ")));
    Ok(())
}

struct ProbeBep {
    cmd_line: Option<Vec<String>>,
    finished: bool,
}

impl bazel::BepSink for ProbeBep {
    fn attempt(&mut self, _attempt: u32) {
        self.cmd_line = None;
        self.finished = false;
    }

    fn items(&mut self, items: Vec<TailItem>) {
        for i in items {
            match i {
                TailItem::Event(e) => {
                    if let gd_bep::Payload::OptionsParsed { cmd_line } = e.payload {
                        self.cmd_line = Some(cmd_line);
                    }
                }
                TailItem::Finished => self.finished = true,
                _ => {}
            }
        }
    }
}

/// S2b: the options probe (`build --nobuild`; BEP `optionsParsed.cmdLine`): the effective options and the command
/// line itself (empty when the probe failed), which the options key is computed from (D29).
pub fn probe(
    px: &mut PrepCx<'_>,
    common: &Common,
    degraded: &mut Vec<String>,
) -> Result<(EffectiveOptions, Vec<String>), PrepError> {
    let bep = px.data_dir().join(format!("probe-{}.json", gd_proto::paths::hash16(px.root)));
    let inv = cli::options_probe(common, &bep.to_string_lossy());
    let mut cmd = Command::new(inv, px.spec("Checking options"));
    cmd.bep = Some(bep.clone());
    cmd.keep_options = true;
    let cmd = cmd.timed(timeouts::OPTIONS_PROBE_S);
    let mut sink = ProbeBep { cmd_line: None, finished: false };
    let r = px.run(cmd, "checking options", Some(&mut sink));
    let _ = std::fs::remove_file(&bep);
    if r.timed_out {
        let without = "the effective --build_tag_filters/--remote_download_outputs";
        degraded.push(px.timed_out(timeouts::OPTIONS_PROBE_S, "checking options", without));
        return Ok((EffectiveOptions::default(), Vec::new()));
    }
    if r.was_cancelled() {
        return Err(PrepError::Cancelled);
    }
    Ok(match sink.cmd_line {
        Some(cl) if usable(r.status()) => {
            let eff = cli::parse_effective_options(&cl);
            px.note(format!(
                "effective options: build_tag_filters={}, remote_download_outputs={}",
                eff.build_tag_filters.as_deref().unwrap_or("(unset)"),
                eff.remote_download_outputs.as_deref().unwrap_or("(unset)")
            ));
            (eff, cl)
        }
        _ => {
            px.note(format!(
                "options probe failed ({}): effective --build_tag_filters/--remote_download_outputs unknown; a \
                 .bazelrc --build_tag_filters is overridden by the sync",
                r.exit_text()
            ));
            (EffectiveOptions::default(), Vec::new())
        }
    })
}

/// A repository-mapping command.
fn data(px: &PrepCx<'_>, inv: gd_bazel_cli::Invocation) -> Command {
    Command::new(inv, px.spec("Resolving repositories"))
}

type Mapping = (RepoMapping, BTreeSet<String>, Vec<ModuleDep>, Vec<ShowRepo>);

/// The root module's direct dependencies from `MODULE.bazel` and its includes (read in the workspace).
fn module_file_deps(
    info: &BazelInfo,
) -> Result<gd_sync::module_file::RootModule, gd_sync::module_file::ModuleFileError> {
    let ws = Path::new(&info.workspace);
    gd_sync::module_file::parse_root_module(&mut |rel: &str| match std::fs::read_to_string(ws.join(rel)) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    })
}

/// Fallback direct dependencies: the module repositories of the root repository mapping.
fn deps_from_mapping(px: &mut PrepCx<'_>, root: Option<&BTreeMap<String, String>>) -> Vec<ModuleDep> {
    let Some(root) = root else {
        px.note("no repository mapping either: rule sets are detected from the project view and builtins only");
        return Vec::new();
    };
    let deps = gd_sync::module_file::deps_from_repo_mapping(root);
    let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
    px.note(format!("module dependencies taken from the repository mapping: [{}]", names.join(", ")));
    deps
}

/// S5: the repository mapping and the rule-set inputs.
fn repo_mapping(
    px: &mut PrepCx<'_>,
    info: &BazelInfo,
    v: &ViewData,
    degraded: &mut Vec<String>,
) -> Result<Mapping, PrepError> {
    let bzlmod = info.semantics.bzlmod(info.release.as_ref());
    let mut nonlocal = BTreeSet::new();
    let mut direct: Vec<ModuleDep> = Vec::new();
    let mut show: Vec<ShowRepo> = Vec::new();
    let mut root_names: Option<BTreeMap<String, String>> = None;
    let mut transitive_maps = Vec::new();
    if bzlmod {
        let cmd = data(px, cli::mod_dump_repo_mapping(&[""])).timed(timeouts::MOD_DUMP_REPO_MAPPING_S);
        let r = px.run(cmd, "resolving repositories", None);
        if r.was_cancelled() {
            return Err(PrepError::Cancelled);
        }
        let parsed = if r.timed_out {
            let what = "resolving repositories (mod dump_repo_mapping)";
            degraded.push(px.timed_out(timeouts::MOD_DUMP_REPO_MAPPING_S, what, "the repository mapping"));
            Err("timed out".to_string())
        } else if usable(r.status()) {
            gd_bazel_cli::mod_out::parse_dump_repo_mapping(&r.stdout, 1).map_err(|e| e.to_string())
        } else {
            Err(r.first_error().unwrap_or_else(|| r.exit_text()))
        };
        let mut transitive = Vec::new();
        match parsed.map(|v| v.into_iter().next().unwrap_or_default()) {
            Ok(root) => {
                transitive = repos::transitive_repos(&root);
                root_names = Some(root);
            }
            Err(e) => px.note(format!("mod dump_repo_mapping failed ({e}): repository mapping disabled")),
        }
        if !transitive.is_empty() {
            let refs: Vec<&str> = transitive.iter().map(String::as_str).collect();
            let cmd = data(px, cli::mod_dump_repo_mapping(&refs)).timed(timeouts::MOD_DUMP_REPO_MAPPING_S);
            let r = px.run(cmd, "resolving repositories", None);
            if r.was_cancelled() {
                return Err(PrepError::Cancelled);
            }
            if r.timed_out {
                let what = "resolving repositories (mod dump_repo_mapping of the rule sets)";
                degraded.push(px.timed_out(
                    timeouts::MOD_DUMP_REPO_MAPPING_S,
                    what,
                    "the rule sets' repository mappings",
                ));
            } else {
                match gd_bazel_cli::mod_out::parse_dump_repo_mapping(&r.stdout, transitive.len()) {
                    Ok(maps) if usable(r.status()) => transitive_maps = maps,
                    Ok(_) | Err(_) => px.note(format!("mod dump_repo_mapping of {transitive:?} failed")),
                }
            }
        }
        // The root module's direct dependencies: MODULE.bazel without Bazel; `mod graph` (which resolves the full
        // module graph and may wait for a registry indefinitely) only when the file cannot be used.
        match module_file_deps(info) {
            Ok(m) => {
                direct = m.direct_deps();
                px.note(format!(
                    "{}: {} direct module dependencies (mod graph not needed)",
                    m.files.join(", "),
                    direct.len()
                ));
            }
            Err(e) => {
                px.note(format!(
                    "the module dependencies cannot be read from MODULE.bazel ({e}): asking `bazel mod graph` (at most \
                     {} s)",
                    timeouts::MOD_GRAPH_S
                ));
                let r = px.run(
                    data(px, cli::mod_graph_json()).timed(timeouts::MOD_GRAPH_S),
                    "resolving repositories",
                    None,
                );
                if r.was_cancelled() {
                    return Err(PrepError::Cancelled);
                }
                if r.timed_out {
                    let what = "resolving repositories (mod graph)";
                    degraded.push(px.timed_out(timeouts::MOD_GRAPH_S, what, "the module graph"));
                    direct = deps_from_mapping(px, root_names.as_ref());
                } else {
                    match gd_bazel_cli::mod_out::parse_mod_graph_direct_deps(&r.stdout) {
                        Ok((_, deps)) => direct = deps,
                        Err(e) => {
                            px.note(format!("mod graph failed ({}): {e}", r.exit_text()));
                            direct = deps_from_mapping(px, root_names.as_ref());
                        }
                    }
                }
            }
        }
        let mut names = gd_sync::rulesets::repos_to_show(&direct);
        for r in repos::target_repos(v.view()) {
            if !names.contains(&r) {
                names.push(r);
            }
        }
        show = show_repos(px, info, &names, degraded)?;
    }
    let ws_enabled = info.semantics.workspace(info.release.as_ref());
    if ws_enabled && v.view().enabled_rules.is_empty() {
        let cmd = data(px, cli::workspace_external_query()).timed(timeouts::EXTERNAL_QUERY_S);
        let r = px.run(cmd, "resolving repositories", None);
        if r.was_cancelled() {
            return Err(PrepError::Cancelled);
        }
        if r.timed_out {
            let what = "resolving repositories (query //external:*)";
            degraded.push(px.timed_out(timeouts::EXTERNAL_QUERY_S, what, "the WORKSPACE rule-set names"));
        } else if usable(r.status()) {
            let names = gd_bazel_cli::query_out::workspace_ruleset_names(&r.stdout);
            direct.extend(gd_sync::rulesets::workspace_deps(&names));
        } else {
            px.note(format!("query //external:* failed ({})", r.exit_text()));
        }
    }
    let mapping = match root_names {
        Some(root) if bzlmod => {
            let names = repos::merge_name_maps(root, transitive_maps);
            repos::bzlmod_mapping(info, names, &show, &mut nonlocal)
        }
        _ => repos::workspace_mapping(info),
    };
    Ok((mapping, nonlocal, direct, show))
}

/// `mod show_repo` of `names` in batches (retrying without a repository Bazel rejects). A batch that times out ends
/// the loop (the remaining ones would most likely wait for the same thing); its message goes to `degraded`.
pub fn show_repos(
    px: &mut PrepCx<'_>,
    info: &BazelInfo,
    names: &[String],
    degraded: &mut Vec<String>,
) -> Result<Vec<ShowRepo>, PrepError> {
    let json = info.release.as_ref().is_some_and(|v| v.major >= 9);
    let mut sorted = names.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut queue: Vec<Vec<String>> = sorted.chunks(cli::SHOW_REPO_BATCH).map(<[String]>::to_vec).collect();
    queue.reverse();
    let mut out = Vec::new();
    let mut retries = 0u32;
    while let Some(mut batch) = queue.pop() {
        let inv = cli::mod_show_repo(&batch, json);
        let cmd = Command::new(inv, px.spec("Resolving repositories")).timed(timeouts::MOD_SHOW_REPO_S);
        let r = px.run(cmd, "resolving repositories", None);
        if r.was_cancelled() {
            return Err(PrepError::Cancelled);
        }
        if r.timed_out {
            let skipped: Vec<String> = batch.into_iter().chain(queue.drain(..).flatten()).collect();
            let without = format!("the definitions of {}", skipped.join(" "));
            let what = "resolving repositories (mod show_repo)";
            degraded.push(px.timed_out(timeouts::MOD_SHOW_REPO_S, what, &without));
            break;
        }
        if usable(r.status()) {
            out.extend(repos::parse_show(&r.stdout, json));
        } else if retries < MAX_SHOW_RETRIES && repos::drop_bad_repo(&mut batch, &r.stderr_tail) {
            retries += 1;
            if !batch.is_empty() {
                queue.push(batch);
            }
        } else if r.status() != BazelStatus::Success {
            px.note(format!("mod show_repo failed ({}): {}", r.exit_text(), r.first_error().unwrap_or_default()));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_os() {
        assert_eq!(shell_word("--x=y"), "--x=y");
        assert_eq!(shell_word("a b"), "'a b'");
        assert_eq!(shell_word(""), "''");
        let info =
            |ob: &str, bin: &str| BazelInfo { output_base: ob.into(), bazel_bin: bin.into(), ..BazelInfo::default() };
        assert_eq!(os_of(&info("/home/u/.cache/bazel/x", "/e/bazel-out/k8-fastbuild/bin")), "linux");
        assert_eq!(os_of(&info("/private/tmp/x", "/e/bazel-out/darwin_arm64-fastbuild/bin")), "mac os x");
    }
}
