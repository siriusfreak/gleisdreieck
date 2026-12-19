//! "Bazel: Run Self-Check" (`selfcheck.start`): active checks of a root's language-server setup, run with what is
//! installed (the daemon, the generated files, the IDE's language servers), each PASS/FAIL/SKIP/INFO with its time,
//! a fixed status code and a fix hint.
//!
//! 1. Environment: versions, grants and the servers the plugin sees running (from the plugin).
//! 2. Sync and model files: the language-server state, each generated file (size, counts) and which of them cover
//!    the checked file (a `.classpath` source folder, a `workspace.json` content root, a `java-analyzer.toml`
//!    module, the Go package list), plus its owning Bazel targets.
//! 3. Go: the `gopackagesdriver` shim gopls finds, then `.bazelbsp/gopackagesdriver.sh` run exactly as gopls runs
//!    it (`./... builtin` in the root, `file=<the .go file>`): exit, stdout size, packages, the error.
//! 4. Java/Kotlin: java-analyzer and kotlin-lsp from the IDE's tools directory (or PATH), started headless on the
//!    root (kotlin-lsp with its own `--system-path`), the checked file opened: error count, a definition of the
//!    first non-JDK import, import problems the server reported.
//! 5. The plugin's nudge results.
//!
//! Two reports, built from different fields of a [`Check`]:
//! - `.bazelbsp/self-check.md` ("Open report", stays local): everything, with real names, raw diagnostics, server
//!   messages and stderr lines ([`Check::detail`]).
//! - `.bazelbsp/self-check.txt` ("Copy report", meant for a public bug report): an allow-list. It is rendered only
//!   from fields that cannot carry a project's names: the fixed title and hint (`&'static str` from this file), the
//!   status code (a fixed `&'static str`), and [`Fact`]s, whose values are numbers, yes/no, fixed words chosen in
//!   code, public tool versions reduced to digits and dots ([`Version`]) and paths reduced to a hash keyed with this
//!   machine's random salt ([`Hashed`], [`init_salt`]). No free text reaches it: module, symbol, target, repository
//!   and file names and diagnostics are never facts.
//!
//! Both start with a marker line that names the format (`gd_proto::methods::SELF_CHECK_TXT_MARKER`,
//! `SELF_CHECK_MD_MARKER`). The plugin copies only a `.txt` with the current marker; reports without it (0.1.4's
//! copied text had names) are deleted when a root opens and when a sync starts ([`purge_legacy_reports`]).

use super::{Ctx, action};
use crate::lanes::Audience;
use gd_model_writers::{go, java_analyzer, kotlin_lsp};
use gd_proto::methods::{
    SELF_CHECK_GRANTS, SELF_CHECK_MD_MARKER, SELF_CHECK_SERVERS, SELF_CHECK_TXT_MARKER, SelfCheckParams,
    self_check_report_is_current,
};
use gd_proto::{JobKind, Level, Priority};
use gd_sync::config::{ChannelState, LspState};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Report files (root-relative).
pub const REPORT_MD: &str = ".bazelbsp/self-check.md";
/// The shareable text to copy.
pub const REPORT_TXT: &str = ".bazelbsp/self-check.txt";
/// Upper bound of the copied text.
pub const MAX_TXT: usize = 20 * 1024;

/// A check's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Works.
    Pass,
    /// Broken: see the hint.
    Fail,
    /// Not checked (not applicable, or a prerequisite is missing).
    Skip,
    /// Facts only.
    Info,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skip => "SKIP",
            Status::Info => "INFO",
        }
    }
}

/// A public tool's version reduced to its leading `digits.digits…` (≤ 24 characters); anything else is dropped, so a
/// custom build string cannot carry a name. Empty = unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version(String);

impl Version {
    /// The first run of digits and dots in `s` that starts with a digit.
    pub fn of(s: &str) -> Version {
        let start = s.find(|c: char| c.is_ascii_digit());
        let v: String = start
            .map(|i| s.get(i..).unwrap_or_default().chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect())
            .unwrap_or_default();
        Version(v.trim_end_matches('.').chars().take(24).collect())
    }
}

/// A path reduced to `#<8 hex digits>` (plus the extension when it is a well-known source or build file type).
///
/// The digits are a keyed hash (SipHash-2-4) under this machine's random self-check salt ([`init_salt`]), so a reader
/// of the copied report cannot confirm a guessed path by hashing it; the same path hashes the same on every run on
/// this machine, so two facts about one path match and two reports can be compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashed(String);

impl Hashed {
    /// Extensions kept after the hash (fixed; anything else is dropped).
    const EXTENSIONS: [&'static str; 16] = [
        "java", "kt", "kts", "go", "py", "proto", "bzl", "bazel", "toml", "json", "sh", "xml", "jar", "srcjar",
        "scala", "md",
    ];

    /// Hashes `path` with this machine's salt.
    pub fn of(path: &str) -> Hashed {
        Hashed::with(salt(), path)
    }

    /// Hashes `path` with `salt` (SipHash-2-4, low 32 bits).
    pub fn with(salt: &Salt, path: &str) -> Hashed {
        let name = gd_core::paths::file_name(path);
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e)
            .and_then(|e| Self::EXTENSIONS.iter().find(|k| k.eq_ignore_ascii_case(e)).copied());
        let h = format!("#{:08x}", siphash24(&salt.0, path.as_bytes()) as u32);
        Hashed(match ext {
            Some(e) => format!("{h}.{e}"),
            None => h,
        })
    }
}

/// The random key of the path hashes: 128 bits, created once per daemon state directory
/// (`<state>/selfcheck-salt`, mode 0600) and never written into a report.
#[derive(Clone, PartialEq, Eq)]
pub struct Salt([u8; 16]);

impl std::fmt::Debug for Salt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Salt(..)")
    }
}

/// The salt file in the daemon's state directory.
pub const SALT_FILE: &str = "selfcheck-salt";

static SALT: std::sync::OnceLock<Salt> = std::sync::OnceLock::new();

/// Loads (or creates) the salt of `state_dir` for this process's [`Hashed::of`]. Called before the checks run; a
/// daemon serves one state directory, so the first call wins.
pub fn init_salt(state_dir: &Path) {
    SALT.get_or_init(|| load_or_create_salt(state_dir));
}

/// The process's salt ([`init_salt`]; a fresh random one, not stored, when it was not called).
fn salt() -> &'static Salt {
    SALT.get_or_init(random_salt)
}

/// Reads `<state_dir>/selfcheck-salt` (32 hex digits); creates it (0600) with a random salt when it is missing or
/// malformed. When it cannot be written, the random salt is used for this run only.
pub fn load_or_create_salt(state_dir: &Path) -> Salt {
    let path = state_dir.join(SALT_FILE);
    if let Some(s) = std::fs::read_to_string(&path).ok().and_then(|t| parse_salt(t.trim())) {
        return s;
    }
    let s = random_salt();
    let hex: String = s.0.iter().map(|b| format!("{b:02x}")).collect();
    if std::fs::create_dir_all(state_dir).is_ok() && crate::lifecycle::write_atomic(&path, hex.as_bytes()).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    s
}

fn parse_salt(t: &str) -> Option<Salt> {
    if t.len() != 32 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(t.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(Salt(out))
}

/// 16 bytes from `/dev/urandom`; if that fails, from the standard library's per-process random hash keys.
fn random_salt() -> Salt {
    use std::io::Read;
    let mut out = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut out)).is_ok() && out != [0u8; 16] {
        return Salt(out);
    }
    use std::hash::{BuildHasher, Hasher};
    for (i, half) in out.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        half.copy_from_slice(&h.finish().to_le_bytes());
    }
    Salt(out)
}

/// SipHash-2-4 of `data` under `key` (Aumasson and Bernstein; the reference test vectors are in the tests).
fn siphash24(key: &[u8; 16], data: &[u8]) -> u64 {
    let word = |b: &[u8]| -> u64 {
        let mut w = [0u8; 8];
        for (d, s) in w.iter_mut().zip(b) {
            *d = *s;
        }
        u64::from_le_bytes(w)
    };
    let (k0, k1) = (word(key.get(..8).unwrap_or_default()), word(key.get(8..).unwrap_or_default()));
    let mut v = [
        k0 ^ 0x736f_6d65_7073_6575,
        k1 ^ 0x646f_7261_6e64_6f6d,
        k0 ^ 0x6c79_6765_6e65_7261,
        k1 ^ 0x7465_6462_7974_6573,
    ];
    fn round(v: &mut [u64; 4]) {
        let [mut v0, mut v1, mut v2, mut v3] = *v;
        v0 = v0.wrapping_add(v1);
        v1 = v1.rotate_left(13) ^ v0;
        v0 = v0.rotate_left(32);
        v2 = v2.wrapping_add(v3);
        v3 = v3.rotate_left(16) ^ v2;
        v0 = v0.wrapping_add(v3);
        v3 = v3.rotate_left(21) ^ v0;
        v2 = v2.wrapping_add(v1);
        v1 = v1.rotate_left(17) ^ v2;
        v2 = v2.rotate_left(32);
        *v = [v0, v1, v2, v3];
    }
    let (chunks, tail) = data.as_chunks::<8>();
    for c in chunks {
        let m = u64::from_le_bytes(*c);
        v[3] ^= m;
        round(&mut v);
        round(&mut v);
        v[0] ^= m;
    }
    let b = ((data.len() as u64) << 56) | word(tail);
    v[3] ^= b;
    round(&mut v);
    round(&mut v);
    v[0] ^= b;
    v[2] ^= 0xff;
    for _ in 0..4 {
        round(&mut v);
    }
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

/// Deletes report files of an older format from `root` (`.bazelbsp/self-check.txt`/`.md` whose first line is not
/// this format's marker): a 0.1.4 `self-check.txt` has raw module, symbol and file names, and "Copy report" must never
/// find it. Returns the files removed (root-relative). Called when a root opens and when a sync starts.
pub fn purge_legacy_reports(root: &Path) -> Vec<&'static str> {
    let mut removed = Vec::new();
    for (rel, marker) in [(REPORT_TXT, SELF_CHECK_TXT_MARKER), (REPORT_MD, SELF_CHECK_MD_MARKER)] {
        let abs = root.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&abs) else { continue };
        if meta.is_dir() {
            continue;
        }
        let current = meta.is_file()
            && std::fs::read(&abs)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .is_some_and(|t| self_check_report_is_current(&t, marker));
        if !current && std::fs::remove_file(&abs).is_ok() {
            removed.push(rel);
        }
    }
    removed
}

/// One shareable fact. Keys and [`Fact::Code`] values are fixed strings from code; nothing here is free text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fact {
    /// Starts a new line in the copied report with a fixed label (`.classpath`, `gopls`).
    Line(&'static str),
    /// A count, size, duration or exit code.
    Num(&'static str, i64),
    /// Yes/no.
    Flag(&'static str, bool),
    /// One of a fixed set of words.
    Code(&'static str, &'static str),
    /// A public tool's version.
    Version(&'static str, Version),
    /// A path, hashed.
    Path(&'static str, Hashed),
}

fn num<T: TryInto<i64>>(key: &'static str, v: T) -> Fact {
    Fact::Num(key, v.try_into().unwrap_or(i64::MAX))
}

/// One check.
#[derive(Debug, Clone)]
pub struct Check {
    /// Fixed title.
    pub title: &'static str,
    /// Fixed status code (`GO_DRIVER_EMPTY_OUTPUT`, `KT_FILE_NOT_IN_MODULE`).
    pub code: &'static str,
    /// Outcome.
    pub status: Status,
    /// Time taken.
    pub ms: u128,
    /// Shareable facts (the copied report).
    pub facts: Vec<Fact>,
    /// Details with real names, diagnostics and server output (the opened report only).
    pub detail: Vec<String>,
    /// Fixed fix hint.
    pub hint: &'static str,
}

impl Check {
    fn new(title: &'static str, status: Status, code: &'static str, t0: Instant) -> Check {
        Check { title, code, status, ms: t0.elapsed().as_millis(), facts: Vec::new(), detail: Vec::new(), hint: "" }
    }
    fn fact(mut self, f: Fact) -> Check {
        self.facts.push(f);
        self
    }
    fn detail(mut self, d: impl Into<String>) -> Check {
        self.detail.push(d.into());
        self
    }
    fn hint(mut self, h: &'static str) -> Check {
        self.hint = h;
        self
    }
}

/// Starts the self-check as a job; the result is the report files and one notification.
pub fn start(ctx: &std::sync::Arc<Ctx>, p: SelfCheckParams) -> Result<u64, String> {
    let (job, _cancel) = ctx.jobs.add(
        JobKind::Command,
        "Bazel self-check",
        Priority::P0Interactive,
        &p.root,
        0,
        super::jobs::Owner::Native,
    );
    ctx.job_started(job, JobKind::Command, "Bazel self-check", Audience::Root(p.root.clone()), 0);
    let c = ctx.clone();
    std::thread::Builder::new()
        .name("gd-selfcheck".into())
        .spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&c, &p)));
            c.job_finished(
                job,
                JobKind::Command,
                res.is_ok(),
                if res.is_ok() {
                    gd_proto::Outcome::Complete
                } else {
                    gd_proto::Outcome::Failed { msg: "the self-check panicked".into() }
                },
                Audience::Root(p.root.clone()),
            );
            let (pass, fail) = res.unwrap_or((0, 1));
            c.notify(
                Audience::Root(p.root.clone()),
                if fail > 0 { Level::Warning } else { Level::Info },
                "Bazel self-check finished",
                &format!(
                    "{pass} passed, {fail} failed. \"Open report\" shows the details (stays on this machine). \"Copy \
                     report\" copies a short version for a bug report: check names, status codes, counts, tool \
                     versions and hashed paths only, without diagnostics or module, symbol, target or file names."
                ),
                vec![action("Open report", "self-check-open"), action("Copy report", "self-check-copy")],
                Some("self-check"),
            );
        })
        .map_err(|e| e.to_string())?;
    Ok(job)
}

/// Runs every check and writes the reports; returns (passed, failed).
pub fn run(ctx: &Ctx, p: &SelfCheckParams) -> (usize, usize) {
    init_salt(&ctx.cfg.state_dir);
    let root = p.root.trim_end_matches('/').to_string();
    let mut checks = Vec::new();
    let meta = ctx.meta(&p.root);
    checks.push(environment(&EnvInputs {
        plugin_version: p.plugin_version.clone(),
        host: p.host.clone(),
        bazel_program: ctx.cfg.program.display().to_string(),
        bazel_release: meta.config.as_ref().map(|c| c.bazel_release.clone().unwrap_or_default()),
        grants: p.grants.clone(),
        servers: p.servers.clone(),
    }));
    let file = p.file.as_deref().map(|f| f.trim_start_matches('/').to_string()).filter(|f| !f.is_empty());
    if let Some(c) = ctx.consent(&root) {
        checks.push(project_view(&c.settings.wire.project_view_file, c.pv_override.as_deref()));
    }
    checks.push(last_sync(&meta.lsp, model_files_age(&root)));
    checks.push(model_files(&root, &meta.model_skip));
    checks.push(jars(&root, meta.jars_missing, &|p| Path::new(p).exists()));
    if let Some(f) = &file {
        let owners = ctx.index.snapshot().map(|snap| {
            let ws_rel = ctx.consent(&root).map(|c| c.workspace_rel.clone()).unwrap_or_default();
            let t = gd_store::CancelToken::new();
            snap.owners(&format!("{ws_rel}{f}"), &t)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|id| snap.label(id))
                .map(|l| gd_index::display_label(&l))
                .take(5)
                .collect()
        });
        checks.push(coverage(&root, f, owners));
    }
    go_checks(ctx, &root, file.as_deref(), p.active, &mut checks);
    if p.active {
        jvm_servers(&root, file.as_deref(), &mut checks);
    }
    checks.push(nudges(&p.nudges));
    let md = render_full(&checks, p, &root);
    let txt = render_shareable(&checks, p);
    let _ = super::model::write_rel(Path::new(&root), REPORT_MD, &md);
    let _ = super::model::write_rel(Path::new(&root), REPORT_TXT, &txt);
    let pass = checks.iter().filter(|c| c.status == Status::Pass).count();
    let fail = checks.iter().filter(|c| c.status == Status::Fail).count();
    (pass, fail)
}

/// What [`environment`] reports (from the plugin and the daemon's configuration).
#[derive(Debug, Clone, Default)]
pub struct EnvInputs {
    /// The plugin's version (from the plugin).
    pub plugin_version: String,
    /// The host description (from the plugin).
    pub host: String,
    /// The Bazel program path.
    pub bazel_program: String,
    /// `bazel info release` of the last sync, if there was one.
    pub bazel_release: Option<String>,
    /// Grants (`name` granted, `!name` missing).
    pub grants: Vec<String>,
    /// Servers as the plugin sees them (`gopls=running`).
    pub servers: Vec<String>,
}

/// The fixed form of a server state the plugin reported (`running`, `not running`, `unknown (no lsp:x grant)`).
fn server_state_code(state: &str) -> &'static str {
    if state.starts_with("running") {
        "running"
    } else if state.starts_with("not running") {
        "not_running"
    } else if state.contains("grant") {
        "no_grant"
    } else {
        "unknown"
    }
}

/// 1. Environment.
pub fn environment(e: &EnvInputs) -> Check {
    let t0 = Instant::now();
    let missing = e.grants.iter().any(|g| g.starts_with('!'));
    let mut c = Check::new("Environment", Status::Info, if missing { "ENV_GRANTS_MISSING" } else { "ENV_OK" }, t0)
        .fact(Fact::Line("versions"))
        .fact(Fact::Version("plugin", Version::of(&e.plugin_version)))
        .fact(Fact::Version("daemon", Version::of(crate::config::VERSION)))
        .fact(Fact::Code("build", if crate::config::BUILD_ID == crate::config::VERSION { "release" } else { "custom" }))
        .fact(Fact::Version("plugin_api", Version::of(&e.host)))
        .fact(Fact::Code("os", std::env::consts::OS))
        .fact(Fact::Code("arch", std::env::consts::ARCH))
        .fact(Fact::Line("bazel"))
        .fact(Fact::Code(
            "program",
            match gd_core::paths::file_name(&e.bazel_program) {
                "bazel" => "bazel",
                "bazelisk" => "bazelisk",
                _ => "other",
            },
        ))
        .fact(Fact::Path("path", Hashed::of(&e.bazel_program)))
        .detail(format!(
            "plugin {} | daemon {} (build {}) | host API {}",
            e.plugin_version,
            crate::config::VERSION,
            crate::config::BUILD_ID,
            e.host
        ))
        .detail(format!("os {} {}", std::env::consts::OS, std::env::consts::ARCH))
        .detail(format!("bazel program {}", e.bazel_program));
    if let Some(r) = &e.bazel_release {
        c = c.fact(Fact::Version("release", Version::of(r))).detail(format!("bazel release {r}"));
    }
    // Only the grants and servers this daemon knows by name; anything else the plugin sent stays in the details.
    if !e.grants.is_empty() {
        c = c.fact(Fact::Line("grants"));
        for g in SELF_CHECK_GRANTS {
            if e.grants.iter().any(|x| x == g) {
                c = c.fact(Fact::Flag(g, true));
            } else if e.grants.iter().any(|x| x.strip_prefix('!') == Some(g)) {
                c = c.fact(Fact::Flag(g, false));
            }
        }
        c = c.detail(format!("grants: {}", e.grants.join(" ")));
    }
    if !e.servers.is_empty() {
        c = c.fact(Fact::Line("servers"));
        for s in SELF_CHECK_SERVERS {
            if let Some(state) = e.servers.iter().find_map(|x| x.strip_prefix(s).and_then(|r| r.strip_prefix('='))) {
                c = c.fact(Fact::Code(s, server_state_code(state)));
            }
        }
        c = c.detail(format!("servers: {}", e.servers.join(", ")));
    }
    if missing {
        c = c.hint(
            "Settings › Plugins › Bazel (gleisdreieck): grant the missing ones (=no here, ! in Open report) to let the \
             plugin reload and check those servers",
        );
    }
    c
}

fn file_info(root: &str, rel: &str) -> Option<(u64, u64)> {
    let m = std::fs::metadata(Path::new(root).join(rel)).ok()?;
    let age = m.modified().ok().and_then(|t| t.elapsed().ok()).map_or(0, |d| d.as_secs());
    Some((m.len(), age))
}

fn read(root: &str, rel: &str) -> Option<String> {
    std::fs::read_to_string(Path::new(root).join(rel)).ok()
}

pub(crate) fn ago(s: u64) -> String {
    match s {
        0..=119 => format!("{s} s ago"),
        120..=7199 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

/// `.classpath` source folders.
fn classpath_srcs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in text.split("<classpathentry").skip(1) {
        if part.contains("kind=\"src\"")
            && let Some(p) = attr(part, "path")
        {
            out.push(p);
        }
    }
    out
}

fn attr(s: &str, name: &str) -> Option<String> {
    let k = format!("{name}=\"");
    let i = s.find(&k)? + k.len();
    let j = s.get(i..)?.find('"')? + i;
    Some(s.get(i..j)?.replace("&amp;", "&").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">"))
}

/// workspace.json: (module name, content root paths, dependencies count) per module.
fn ws_modules(v: &Value) -> Vec<(String, Vec<String>, usize)> {
    let mut out = Vec::new();
    for m in v.get("modules").and_then(Value::as_array).into_iter().flatten() {
        let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        let mut roots = Vec::new();
        for c in m.get("contentRoots").and_then(Value::as_array).into_iter().flatten() {
            if let Some(p) = c.get("path").and_then(Value::as_str) {
                roots.push(p.trim_start_matches(kotlin_lsp::WORKSPACE_MACRO).trim_start_matches('/').to_string());
            }
        }
        let deps = m.get("dependencies").and_then(Value::as_array).map_or(0, Vec::len);
        out.push((name, roots, deps));
    }
    out
}

fn within(dir: &str, file: &str) -> bool {
    let d = dir.trim_matches('/');
    d.is_empty() || d == "." || file == d || file.starts_with(&format!("{d}/"))
}

/// The files the sync writes, by their fixed names.
const MODEL_FILES: [&str; 7] = [
    ".classpath",
    kotlin_lsp::WORKSPACE_JSON,
    java_analyzer::FILE,
    "pyrightconfig.json",
    gd_sync::config::FLAGS_REL,
    go::DRIVER_REL,
    go::PACKAGES_REL,
];

/// A channel's file as a fixed word when it is one of ours (`gensrc`, `.classpath`), else `None`.
fn known_channel(file: &str) -> Option<&'static str> {
    MODEL_FILES
        .iter()
        .chain(["gensrc", "proto", "go", "jvm", "python", "kotlin", "java"].iter())
        .find(|k| **k == file)
        .copied()
}

/// 1b. Which project view the daemon uses (0.2.1): the setting `projectViewFile`, the one chosen with "Bazel: Use This
/// Project View", or the default lookup.
pub fn project_view(setting: &str, chosen: Option<&str>) -> Check {
    let t0 = Instant::now();
    let chosen = chosen.map(str::trim).filter(|c| !c.is_empty());
    let (code, file, how) = if !setting.trim().is_empty() {
        ("PV_SETTING", setting.trim(), "the setting projectViewFile")
    } else if let Some(c) = chosen {
        ("PV_CHOSEN", c, "chosen with Bazel: Use This Project View")
    } else {
        ("PV_DEFAULT", ".bazelproject / .bazelbsp/.bazelproject", "the default lookup")
    };
    Check::new("Project view", Status::Info, code, t0)
        .fact(Fact::Path("file", Hashed::of(file)))
        .fact(nested_flag(file))
        .detail(format!("{file} ({how})"))
}

fn nested_flag(file: &str) -> Fact {
    Fact::Flag("nested", file.trim_start_matches("./").contains('/') && !file.starts_with(".bazelbsp/"))
}

/// Seconds since the newest language-server file was written (`None`: there is none).
pub fn model_files_age(root: &str) -> Option<u64> {
    MODEL_FILES.iter().filter_map(|rel| file_info(root, rel)).map(|(_, age)| age).min()
}

/// 2a. The language-server state of the last sync. `files_age`: the newest model file's age ([`model_files_age`]), to
/// tell "never synced" from "synced by the in-IDE engine before the daemon took over".
pub fn last_sync(lsp: &LspState, files_age: Option<u64>) -> Check {
    let t0 = Instant::now();
    if lsp.generation == 0
        && let Some(age) = files_age
    {
        return Check::new("Last sync", Status::Info, "SYNC_NOT_WITH_DAEMON", t0)
            .fact(num("generation", 0))
            .fact(Fact::Code("files_from", "in_ide_engine"))
            .fact(num("files_age_s", age))
            .detail(format!(
                "no sync with the daemon yet; the language-server files are from the in-IDE engine (written {})",
                ago(age)
            ))
            .hint("Run Bazel: Sync Project once with the daemon");
    }
    let (status, code, hint) = if lsp.generation == 0 {
        (Status::Fail, "SYNC_NEVER_RAN", "Run Bazel: Sync Project; the language-server files are written by a sync")
    } else if lsp.state != ChannelState::Fresh || lsp.channels.iter().any(|c| c.state != ChannelState::Fresh) {
        (Status::Info, "SYNC_NOT_FRESH", "")
    } else {
        (Status::Info, "SYNC_FRESH", "")
    };
    let mut c = Check::new("Last sync", status, code, t0)
        .fact(num("generation", lsp.generation))
        .fact(Fact::Code("state", lsp.state.label()))
        .detail(lsp.status_line());
    for ch in &lsp.channels {
        if !ch.reason.is_empty() || ch.state != ChannelState::Fresh {
            c = match known_channel(&ch.file) {
                Some(k) => c.fact(Fact::Line(k)),
                None => c.fact(Fact::Line("channel")).fact(Fact::Path("file", Hashed::of(&ch.file))),
            };
            c = c
                .fact(Fact::Code("state", ch.state.label()))
                .fact(Fact::Flag("reason_given", !ch.reason.is_empty()))
                .detail(format!("  {} [{}] {}", ch.file, ch.state.label(), ch.reason));
        }
    }
    c.hint(hint)
}

/// A reason code of `RootMeta::model_skip` as fixed words: (reason, file).
fn skip_code(s: &str) -> (&'static str, Option<&'static str>) {
    let (reason, file) = s.split_once(':').map_or((s, None), |(r, f)| (r, Some(f)));
    let reason = match reason {
        "no_jvm_targets_in_scope" => "no_jvm_targets_in_scope",
        "user_owned" => "user_owned",
        "user_edited" => "user_edited",
        "write_eclipse_off" => "write_eclipse_off",
        "no_project_write" => "no_project_write",
        "write_error" => "write_error",
        _ => "other",
    };
    (reason, file.and_then(known_channel))
}

/// 2b. The generated model files: size, age, counts. `skipped`: why the last committed sync did not write some of
/// them (`RootMeta::model_skip`).
pub fn model_files(root: &str, skipped: &[String]) -> Check {
    let t0 = Instant::now();
    let mut facts = Vec::new();
    let mut d = Vec::new();
    let mut missing_java = false;
    let mut user_java_analyzer = false;
    let mut invalid_json = false;
    let has_java = read(root, ".classpath").is_some() || read(root, kotlin_lsp::WORKSPACE_JSON).is_some();
    for rel in MODEL_FILES {
        let Some((size, age)) = file_info(root, rel) else {
            if rel == java_analyzer::FILE && has_java {
                missing_java = true;
            }
            continue;
        };
        let text = read(root, rel).unwrap_or_default();
        facts.push(Fact::Line(rel));
        facts.push(num("bytes", size));
        facts.push(num("age_s", age));
        let counts = match rel {
            ".classpath" => {
                let (s, l) = (classpath_srcs(&text).len(), text.matches("kind=\"lib\"").count());
                facts.push(num("source_folders", s));
                facts.push(num("libraries", l));
                format!("{s} source folders, {l} libraries")
            }
            r if r == kotlin_lsp::WORKSPACE_JSON => match serde_json::from_str::<Value>(&text) {
                Ok(v) => {
                    let m = v.get("modules").and_then(Value::as_array).map_or(0, Vec::len);
                    let l = v.get("libraries").and_then(Value::as_array).map_or(0, Vec::len);
                    let c = ws_modules(&v).iter().map(|m| m.1.len()).sum::<usize>();
                    facts.push(num("modules", m));
                    facts.push(num("libraries", l));
                    facts.push(num("content_roots", c));
                    format!("{m} modules, {l} libraries, {c} content roots")
                }
                Err(e) => {
                    invalid_json = true;
                    facts.push(Fact::Flag("valid_json", false));
                    format!("NOT VALID JSON: {e}")
                }
            },
            r if r == java_analyzer::FILE => {
                let (m, s, j) = java_analyzer::summary(&text);
                if java_analyzer::looks_generated(&text) {
                    facts.push(num("modules", m));
                    facts.push(num("source_roots", s));
                    facts.push(num("jars", j));
                    format!("{m} modules (classpath worlds), {s} source roots, {j} jars")
                } else {
                    user_java_analyzer = true;
                    facts.push(Fact::Code("owner", "user"));
                    "the user's own file (not ours)".to_string()
                }
            }
            r if r == go::PACKAGES_REL => {
                let n = text.lines().filter(|l| !l.is_empty()).count();
                facts.push(num("go_packages", n));
                format!("{n} Go packages")
            }
            r if r == gd_sync::config::FLAGS_REL => {
                let n = text.lines().filter(|l| !l.is_empty()).count();
                facts.push(num("flags", n));
                format!("{n} flags")
            }
            _ => String::new(),
        };
        d.push(format!("{rel}: {size} bytes, written {}; {counts}", ago(age)));
    }
    for f in gd_model_writers::COMPETING_ROOT_FILES {
        if Path::new(root).join(f).exists() {
            facts.push(Fact::Line("competing build file at the root"));
            facts.push(Fact::Code("file", f));
            d.push(format!("competing build file at the root: {f}"));
        }
    }
    for sk in skipped {
        let (reason, file) = skip_code(sk);
        facts.push(Fact::Line("not written by the last sync"));
        facts.push(Fact::Code("reason", reason));
        if let Some(f) = file {
            facts.push(Fact::Code("file", f));
        }
        d.push(format!("not written by the last sync: {sk}"));
    }
    let (status, code, hint) = if !skipped.is_empty() {
        (
            Status::Fail,
            "MODEL_NOT_WRITTEN_BY_LAST_SYNC",
            "The last sync left language-server files unwritten (reason above): no_jvm_targets_in_scope = add the \
             Java/Kotlin directories to the project view; user_edited = you edited the file after the plugin wrote it, \
             so syncs keep it: delete it or run Bazel: Regenerate Language Server Files to hand it back; user_owned = \
             your own file (no generated mark): rename or delete it to have it generated; \
             no_project_write / write_eclipse_off = grant project.write / turn writeEclipseFiles on; then sync",
        )
    } else if missing_java {
        (
            Status::Fail,
            "JAVA_ANALYZER_TOML_MISSING",
            "java-analyzer.toml is missing although the project has Java: sync again with this daemon version",
        )
    } else if d.is_empty() {
        (Status::Fail, "MODEL_FILES_NONE", "No language-server files: grant 'project.write' and sync")
    } else if invalid_json {
        (Status::Fail, "WORKSPACE_JSON_INVALID", "workspace.json is not valid JSON: sync again")
    } else if user_java_analyzer {
        (Status::Pass, "JAVA_ANALYZER_TOML_USER_OWNED", "")
    } else {
        (Status::Pass, "MODEL_FILES_OK", "")
    };
    let mut c = Check::new("Model files", status, code, t0).hint(hint);
    c.facts = facts;
    c.detail = d;
    c
}

/// The files whose jars [`jars`] checks (the language servers' and OpenIDEA's Project Structure).
pub const JAR_CONSUMERS: [&str; 4] =
    [".classpath", kotlin_lsp::WORKSPACE_JSON, java_analyzer::FILE, gd_model_writers::project_structure::FILE];

/// Hint of `JARS_MISSING`.
pub const JARS_MISSING_HINT: &str = gd_model_writers::jars::JARS_MISSING_FIX;

/// 2b'. 0.2.2: jars the language servers are given that do not exist (per file on disk), and library jars of the
/// last sync's model left out because they did not exist (`model_left_out` = `RootMeta::jars_missing`).
pub fn jars(root: &str, model_left_out: Option<(u32, u32)>, exists: &dyn Fn(&str) -> bool) -> Check {
    let t0 = Instant::now();
    let mut facts = Vec::new();
    let mut d = Vec::new();
    let mut listed_missing = 0usize;
    for rel in JAR_CONSUMERS {
        let Some(text) = read(root, rel) else { continue };
        let all = gd_model_writers::jars::file_jars(&text);
        let missing: Vec<&String> = all.iter().filter(|j| !exists(j)).collect();
        listed_missing += missing.len();
        facts.push(Fact::Line(rel));
        facts.push(num("jars", all.len()));
        facts.push(num("missing", missing.len()));
        let ex: Vec<&str> = missing.iter().take(3).map(|s| gd_core::paths::file_name(s)).collect();
        d.push(format!(
            "{rel}: {} of {} jars missing{}",
            missing.len(),
            all.len(),
            if ex.is_empty() { String::new() } else { format!(" (e.g. {})", ex.join(", ")) }
        ));
    }
    let left_out = model_left_out.map_or(0, |(m, _)| m);
    if let Some((m, t)) = model_left_out {
        facts.push(Fact::Line("model library jars"));
        facts.push(num("total", t));
        facts.push(num("left_out_missing", m));
        d.push(format!("last sync: {m} of {t} library jars of the model did not exist and were left out of the files"));
    }
    let (status, code, hint) = if listed_missing > 0 || left_out > 0 {
        (Status::Fail, "JARS_MISSING", JARS_MISSING_HINT)
    } else if d.is_empty() {
        (Status::Skip, "JARS_NO_JVM_FILES", "")
    } else {
        (Status::Pass, "JARS_OK", "")
    };
    let mut c = Check::new("Library jars", status, code, t0).hint(hint);
    c.facts = facts;
    c.detail = d;
    c
}

/// 2c. Which model covers the checked file; `owners` = its owning Bazel targets (`None` = no index).
pub fn coverage(root: &str, file: &str, owners: Option<Vec<String>>) -> Check {
    let t0 = Instant::now();
    let kind = file_kind(file);
    if kind != "source" {
        // 0.2.1: a project view, BUILD/.bzl file or document has no owning target by nature (the user's focused
        // dts/.bazelproject was reported as NO_OWNING_TARGET FAIL).
        return Check::new("Coverage of the checked file", Status::Skip, "COVERAGE_NOT_A_SOURCE", t0)
            .fact(Fact::Path("file", Hashed::of(file)))
            .fact(Fact::Code("file_kind", kind))
            .detail(format!(
                "file {file}: a {} file, not a source of a Bazel target; focus a source file to check its coverage",
                kind.replace('_', " ")
            ));
    }
    let mut facts = vec![Fact::Path("file", Hashed::of(file)), Fact::Code("file_kind", kind)];
    let mut d = vec![format!("file {file}")];
    let mut covered_any = false;
    // (code, text)
    let mut problems: Vec<(&'static str, String)> = Vec::new();
    let ext = file.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if let Some(owners) = owners {
        facts.push(num("owning_targets", owners.len()));
        if owners.is_empty() {
            problems.push((
                "NO_OWNING_TARGET",
                "no Bazel target has this file in its srcs (add it to a BUILD target)".to_string(),
            ));
        } else {
            d.push(format!("owning targets: {}", owners.join(", ")));
        }
    }
    if matches!(ext, "java" | "kt") {
        if let Some(cp) = read(root, ".classpath") {
            let hits: Vec<String> = classpath_srcs(&cp).into_iter().filter(|s| within(s, file)).collect();
            facts.push(num("classpath_source_folders", hits.len()));
            if hits.is_empty() {
                d.push(".classpath: no source folder contains it".into());
            } else {
                covered_any = true;
                d.push(format!(".classpath source folder: {}", hits.join(", ")));
            }
        }
        if let Some(v) = read(root, kotlin_lsp::WORKSPACE_JSON).and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            let hits: Vec<String> = ws_modules(&v)
                .into_iter()
                .filter(|(_, roots, _)| roots.iter().any(|c| within(c, file)))
                .map(|(n, _, deps)| format!("{n} ({deps} dependencies)"))
                .collect();
            facts.push(num("workspace_json_modules", hits.len()));
            if hits.is_empty() {
                d.push("workspace.json: no module content root contains it".into());
                if ext == "kt" {
                    problems.push((
                        "KT_FILE_NOT_IN_MODULE",
                        "kotlin-lsp has no module for this file: it gets no resolution".into(),
                    ));
                }
            } else {
                covered_any = true;
                d.push(format!("workspace.json module: {}", hits.join(", ")));
            }
        }
        if ext == "kt" {
            let exists = |rel: &str| Path::new(root).join(rel).is_file();
            match kotlin_lsp::kotlin_lsp_root(file, &exists) {
                // OpenIDEA 0.1.61+: the root workspace.json is the outermost marker, so it roots kotlin-lsp.
                (dir, Some(marker @ "workspace.json")) if dir.is_empty() => {
                    facts.push(Fact::Code("kotlin_lsp_root_marker", marker));
                    facts.push(Fact::Code("kotlin_lsp_root", "project root"));
                }
                (dir, Some(marker)) if !dir.is_empty() => {
                    facts.push(Fact::Code("kotlin_lsp_root_marker", marker));
                    facts.push(Fact::Path("kotlin_lsp_root", Hashed::of(&dir)));
                    problems.push((
                        "KT_NESTED_BUILD_ROOT",
                        format!(
                            "OpenIDEA starts kotlin-lsp for this file in {dir} (because of {dir}/{marker}): there it \
                             imports that build, not workspace.json"
                        ),
                    ));
                }
                (_, Some(marker)) => {
                    facts.push(Fact::Code("kotlin_lsp_root_marker", marker));
                    facts.push(Fact::Code("kotlin_lsp_root", "project root"));
                    problems.push((
                        "KT_ROOT_BUILD_FILE",
                        format!("the project root has {marker}: kotlin-lsp imports that build and its JSON importer steps aside"),
                    ));
                }
                _ => {
                    facts.push(Fact::Code("kotlin_lsp_root", "project root"));
                    d.push("kotlin-lsp root: the project root (reads workspace.json)".into());
                }
            }
        }
        if ext == "java"
            && let Some(t) = read(root, java_analyzer::FILE)
            && let Ok(doc) = t.parse::<toml_edit::DocumentMut>()
        {
            let mut hits = Vec::new();
            for m in doc.get("module").and_then(|x| x.as_array_of_tables()).into_iter().flat_map(|a| a.iter()) {
                let srcs = ["sources", "test_sources"]
                    .iter()
                    .filter_map(|k| m.get(k).and_then(|x| x.as_array()))
                    .flat_map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)))
                    .collect::<Vec<_>>();
                if srcs.iter().any(|s| within(s, file)) {
                    hits.push(m.get("name").and_then(|x| x.as_str()).unwrap_or("?").to_string());
                }
            }
            facts.push(num("java_analyzer_modules", hits.len()));
            if hits.is_empty() {
                d.push("java-analyzer.toml: no module source root contains it".into());
                problems.push(("JAVA_FILE_NOT_IN_MODULE", "java-analyzer has no module for this file".into()));
            } else {
                covered_any = true;
                d.push(format!("java-analyzer.toml module: {}", hits.join(", ")));
            }
        }
        if !covered_any {
            problems.push(("FILE_NOT_IN_ANY_MODEL", "no language-server model covers this file".into()));
        }
    } else if ext == "go" {
        let dir = gd_core::paths::parent(file).unwrap_or_default().to_string();
        match read(root, go::PACKAGES_REL) {
            Some(t) if t.lines().any(|l| l == dir) => {
                facts.push(Fact::Flag("go_package_listed", true));
                d.push(format!("{}: lists {dir}", go::PACKAGES_REL));
            }
            Some(_) => {
                facts.push(Fact::Flag("go_package_listed", false));
                problems.push((
                    "GO_PACKAGE_NOT_SYNCED",
                    format!("{} does not list {dir}: its package is not synced", go::PACKAGES_REL),
                ));
            }
            None => problems.push((
                "GO_PACKAGES_MISSING",
                format!("{} is missing (sync with this daemon version)", go::PACKAGES_REL),
            )),
        }
    } else {
        facts.push(Fact::Code("language", "not checked"));
    }
    let (status, code) = match problems.first() {
        Some((code, _)) => (Status::Fail, *code),
        None => (Status::Pass, "COVERAGE_OK"),
    };
    for (code, text) in &problems {
        facts.push(Fact::Code("problem", code));
        d.push(format!("problem: {text}"));
    }
    let mut c = Check::new("Coverage of the checked file", status, code, t0);
    if status == Status::Fail {
        c = c.hint("Add the file's directory to the project view (directories:) and sync, or give it a Bazel target");
    }
    c.facts = facts;
    c.detail = d;
    c
}

/// What the checked file is (gd_proto::methods::self_check_file_kind).
pub fn file_kind(file: &str) -> &'static str {
    gd_proto::methods::self_check_file_kind(file)
}

/// The Go load mode gopls asks for (name, files, compiled files, imports, deps, sizes, module, embed files).
const GOPLS_MODE: u32 = 1 | 2 | 4 | 8 | 16 | 512 | 2048 | 4096;

/// One run of the driver script.
#[derive(Debug, Clone, Default)]
pub struct DriverRun {
    /// The script did not start (the reason).
    pub not_started: Option<String>,
    /// Killed after this many seconds.
    pub timed_out: Option<u64>,
    /// Exit code (`None` = signal).
    pub code: Option<i32>,
    /// Stdout size.
    pub bytes: usize,
    /// `Packages` in the response.
    pub packages: usize,
    /// The last stderr lines.
    pub stderr: String,
    /// Duration.
    pub ms: u128,
}

fn run_driver(root: &str, args: &[&str], timeout: Duration) -> DriverRun {
    let t0 = Instant::now();
    let script = Path::new(root).join(go::DRIVER_REL);
    let mut cmd = std::process::Command::new(&script);
    cmd.args(args)
        .current_dir(root)
        .env("PWD", root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return DriverRun { not_started: Some(e.to_string()), ..Default::default() },
    };
    if let Some(mut i) = child.stdin.take() {
        use std::io::Write;
        let _ = i.write_all(json!({"mode": GOPLS_MODE, "tests": true}).to_string().as_bytes());
    }
    let out = child.stdout.take();
    let err = child.stderr.take();
    let (otx, orx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut o = Vec::new();
        let mut e = Vec::new();
        if let Some(mut s) = out {
            let _ = s.read_to_end(&mut o);
        }
        if let Some(mut s) = err {
            let _ = s.read_to_end(&mut e);
        }
        let _ = otx.send((o, e));
    });
    let (o, e) = match orx.recv_timeout(timeout) {
        Ok(x) => x,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return DriverRun {
                timed_out: Some(timeout.as_secs()),
                ms: t0.elapsed().as_millis(),
                ..Default::default()
            };
        }
    };
    let code = child.wait().ok().and_then(|s| s.code());
    let packages = serde_json::from_slice::<Value>(&o)
        .ok()
        .and_then(|v| v.get("Packages").and_then(Value::as_array).map(Vec::len))
        .unwrap_or(0);
    let stderr = String::from_utf8_lossy(&e);
    let tail: Vec<&str> = stderr.lines().rev().take(3).collect();
    let stderr = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
    DriverRun {
        not_started: None,
        timed_out: None,
        code,
        bytes: o.len(),
        packages,
        stderr,
        ms: t0.elapsed().as_millis(),
    }
}

/// Where gopls would find a packages driver.
#[derive(Debug, Clone)]
pub enum ShimLookup {
    /// The daemon does not know the language servers' PATH.
    NotChecked,
    /// Our shim.
    Ours(PathBuf),
    /// Another program named `gopackagesdriver`.
    Other(PathBuf),
    /// None on the PATH.
    Missing,
}

/// 3a. The packages driver gopls finds: `configured` = `GOPACKAGESDRIVER` in `.openidea/settings.toml`.
pub fn go_driver_lookup(configured: Option<&str>, shim: &ShimLookup) -> Check {
    let t0 = Instant::now();
    const TITLE: &str = "Go: gopls finds the packages driver";
    match (configured, shim) {
        (Some(v), _) => Check::new(TITLE, Status::Pass, "GO_DRIVER_CONFIGURED", t0)
            .fact(Fact::Path("GOPACKAGESDRIVER", Hashed::of(v)))
            .detail(format!("GOPACKAGESDRIVER = {v} (.openidea/settings.toml)")),
        (None, ShimLookup::Ours(p)) => Check::new(TITLE, Status::Pass, "GO_SHIM_FOUND", t0)
            .fact(Fact::Path("shim", Hashed::of(&p.display().to_string())))
            .detail(format!("gopls finds the gleisdreieck shim: {}", p.display())),
        (None, ShimLookup::Other(p)) => Check::new(TITLE, Status::Fail, "GO_OTHER_DRIVER_FIRST", t0)
            .fact(Fact::Path("other_driver", Hashed::of(&p.display().to_string())))
            .detail(format!("another gopackagesdriver comes first: {}", p.display()))
            .hint("Remove or rename that program, or let the sync set GOPACKAGESDRIVER (then reopen the project once)"),
        (None, ShimLookup::Missing) => Check::new(TITLE, Status::Fail, "GO_NO_DRIVER_ON_PATH", t0)
            .detail("no gopackagesdriver on the language servers' PATH")
            .hint("Run `gleisdreieck-daemon install-gopackagesdriver`, then restart gopls (or reopen the project)"),
        (None, ShimLookup::NotChecked) => {
            Check::new(TITLE, Status::Skip, "GO_DRIVER_NOT_CHECKED", t0).detail("not checked")
        }
    }
}

/// 3b. The last driver run gopls made (`.bazelbsp/gopackagesdriver.state`); `now` = epoch seconds.
pub fn go_last_run(state: Option<&go::DriverState>, now: u64) -> Check {
    let t0 = Instant::now();
    const TITLE: &str = "Go: last driver run by gopls";
    let Some(s) = state else {
        return Check::new(TITLE, Status::Info, "GO_NO_RUN_YET", t0)
            .detail("gopls has not run the driver (no Go file opened yet, or gopls started without it)")
            .hint("If a Go file is open and imports are red: restart gopls (status bar) or reopen the project once");
    };
    let code = if s.failed() {
        "GO_LAST_RUN_FAILED"
    } else if s.exit.is_none() {
        "GO_LAST_RUN_UNFINISHED"
    } else {
        "GO_LAST_RUN_OK"
    };
    let mut c = Check::new(TITLE, if s.failed() { Status::Fail } else { Status::Pass }, code, t0)
        .fact(num("age_s", now.saturating_sub(s.start)))
        .fact(match s.exit {
            Some(e) => num("exit", e),
            None => Fact::Code("exit", "none"),
        })
        .fact(match s.duration() {
            Some(x) => num("duration_s", x),
            None => Fact::Code("duration_s", "running or killed"),
        })
        .fact(Fact::Flag("error_reported", !s.error.is_empty()))
        .detail(format!(
            "last request '{}' {}: exit {}, {}",
            s.args,
            ago(now.saturating_sub(s.start)),
            s.exit.map_or_else(|| "none".to_string(), |e| e.to_string()),
            s.duration().map_or("still running or killed".into(), |x| format!("{x} s"))
        ));
    if !s.error.is_empty() {
        c = c.detail(format!("error: {}", s.error));
    }
    if s.failed() {
        c = c.hint("See .bazelbsp/gopackagesdriver.log and the error in Open report; it is what gopls shows");
    }
    c
}

/// Which query [`go_driver_run`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoQuery {
    /// `./... builtin` in the root.
    Workspace,
    /// `file=<the checked .go file>`.
    File,
}

/// 3c. One driver run made like gopls.
pub fn go_driver_run(q: GoQuery, r: &DriverRun) -> Check {
    let t0 = Instant::now();
    let title = match q {
        GoQuery::Workspace => "Go: driver run like gopls (./... builtin)",
        GoQuery::File => "Go: driver run like gopls (file= the checked file)",
    };
    let (status, code) = if r.not_started.is_some() {
        (Status::Fail, "GO_DRIVER_NOT_STARTED")
    } else if r.timed_out.is_some() {
        (Status::Fail, "GO_DRIVER_TIMEOUT")
    } else {
        match r.code {
            None => (Status::Fail, "GO_DRIVER_SIGNAL"),
            Some(c) if c != 0 => (Status::Fail, "GO_DRIVER_EXIT_NONZERO"),
            Some(_) if r.bytes == 0 => (Status::Fail, "GO_DRIVER_EMPTY_OUTPUT"),
            Some(_) if r.packages == 0 => (Status::Pass, "GO_DRIVER_NO_PACKAGES"),
            Some(_) => (Status::Pass, "GO_DRIVER_OK"),
        }
    };
    let mut c = Check::new(title, status, code, t0);
    c.ms = r.ms;
    if let Some(e) = &r.not_started {
        return c.detail(format!("cannot start the driver script: {e}")).hint("Sync again: the sync writes the script");
    }
    if let Some(s) = r.timed_out {
        return c
            .fact(num("timeout_s", s))
            .detail(format!("timed out after {s} s"))
            .hint(".bazelbsp/gopackagesdriver.log has the Bazel output");
    }
    c = c
        .fact(match r.code {
            Some(e) => num("exit", e),
            None => Fact::Code("exit", "signal"),
        })
        .fact(num("stdout_bytes", r.bytes))
        .fact(num("packages", r.packages))
        .fact(num("seconds", r.ms / 1000))
        .fact(Fact::Flag("stderr", !r.stderr.is_empty()))
        .detail(format!(
            "exit {}, {} bytes, {} packages, {} s",
            r.code.map_or_else(|| "signal".to_string(), |c| c.to_string()),
            r.bytes,
            r.packages,
            r.ms / 1000
        ));
    if status == Status::Fail {
        if !r.stderr.is_empty() {
            c = c.detail(format!("stderr: {}", r.stderr));
        }
        c = c.hint(
            "The stderr line in Open report is the driver's own error; .bazelbsp/gopackagesdriver.log has the Bazel \
             output",
        );
    }
    c
}

fn go_checks(ctx: &Ctx, root: &str, file: Option<&str>, active: bool, out: &mut Vec<Check>) {
    let script = Path::new(root).join(go::DRIVER_REL);
    if !script.exists() {
        out.push(
            Check::new("Go packages driver", Status::Skip, "GO_NO_DRIVER_SCRIPT", Instant::now())
                .detail("no .bazelbsp/gopackagesdriver.sh (no Go in the last sync)"),
        );
        return;
    }
    let settings = read(root, ".openidea/settings.toml");
    let configured = go::configured_driver(settings.as_deref());
    let shim = match &ctx.cfg.go_shim {
        Some((dirs, _)) => match crate::go_shim::find(dirs) {
            Some(p) if std::fs::read_to_string(&p).is_ok_and(|t| go::is_our_shim(&t)) => ShimLookup::Ours(p),
            Some(p) => ShimLookup::Other(p),
            None => ShimLookup::Missing,
        },
        None => ShimLookup::NotChecked,
    };
    out.push(go_driver_lookup(configured.as_deref(), &shim));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |n| n.as_secs());
    let state = read(root, go::STATE_REL).as_deref().and_then(go::DriverState::parse);
    out.push(go_last_run(state.as_ref(), now));
    if !active {
        return;
    }
    let mut runs: Vec<(GoQuery, Vec<String>)> = vec![(GoQuery::Workspace, vec!["./...".into(), "builtin".into()])];
    if let Some(f) = file.filter(|f| f.ends_with(".go")) {
        runs.push((GoQuery::File, vec![format!("file={root}/{f}")]));
    }
    for (q, args) in runs {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        out.push(go_driver_run(q, &run_driver(root, &a, Duration::from_secs(600))));
    }
}

/// Where the IDE installs language servers (`<data>/ai.l0ng.openidea/tools`).
fn tools_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("GD_SELFCHECK_TOOLS") {
        v.push(PathBuf::from(d));
    }
    if let Some(d) = std::env::var_os("OPENIDEA_DATA_DIR") {
        v.push(Path::new(&d).join("ai.l0ng.openidea/tools"));
    }
    if let Some(h) = std::env::var_os("HOME") {
        let h = PathBuf::from(h);
        v.push(h.join("Library/Application Support/ai.l0ng.openidea/tools"));
        let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| h.join(".local/share"));
        v.push(xdg.join("ai.l0ng.openidea/tools"));
    }
    v
}

fn find_tool(candidates: &[&str]) -> Option<PathBuf> {
    for t in tools_dirs() {
        for c in candidates {
            if let Some((dir, rest)) = c.split_once("/*/") {
                // One version directory level (`kotlin-lsp/*/bin/intellij-server`).
                if let Ok(rd) = std::fs::read_dir(t.join(dir)) {
                    let mut subs: Vec<PathBuf> =
                        rd.flatten().map(|e| e.path().join(rest)).filter(|p| p.is_file()).collect();
                    subs.sort();
                    if let Some(p) = subs.pop() {
                        return Some(p);
                    }
                }
            } else if t.join(c).is_file() {
                return Some(t.join(c));
            }
        }
    }
    let name = candidates.first().map(|c| gd_core::paths::file_name(c).to_string()).unwrap_or_default();
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join(&name)).find(|p| p.is_file()))
        .unwrap_or_default()
}

/// The position of the first use of the first non-JDK import's simple name (0-based line, character), and the name.
fn probe_position(text: &str) -> Option<(u32, u32, String)> {
    let mut name = None;
    let mut after = 0usize;
    for (i, l) in text.lines().enumerate() {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("import ") {
            let q = rest.trim_end_matches(';').trim();
            let q = q.split(" as ").next().unwrap_or(q).trim();
            if q.starts_with("java.")
                || q.starts_with("javax.")
                || q.starts_with("kotlin.")
                || q.ends_with('*')
                || q.starts_with("static ")
            {
                continue;
            }
            if name.is_none() {
                // `import a.B as C` (Kotlin): the code uses the alias.
                let alias = rest.trim_end_matches(';').split(" as ").nth(1).map(|a| a.trim().to_string());
                name = alias.or_else(|| q.rsplit('.').next().map(str::to_string));
            }
            after = i + 1;
        }
    }
    let name = name?;
    for (i, l) in text.lines().enumerate().skip(after) {
        let mut from = 0;
        while let Some(at) = l.get(from..).and_then(|s| s.find(&name)).map(|x| x + from) {
            let before = l.get(..at).and_then(|x| x.chars().last());
            let next = l.get(at + name.len()..).and_then(|x| x.chars().next());
            let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
            if !word(before) && !word(next) {
                let ch = l.get(..at).map_or(0, |x| x.encode_utf16().count()) as u32 + 1;
                return Some((i as u32, ch, name));
            }
            from = at + name.len();
        }
    }
    None
}

/// Where a definition landed: a fixed code and the text for the opened report.
fn classify(uri: &str, root: &str) -> (&'static str, String) {
    match super::lsp_client::uri_path(uri) {
        Some(p) if p.starts_with(&format!("{root}/.bazelbsp/gensrc/")) => {
            ("generated_sources", "generated sources (.bazelbsp/gensrc)".into())
        }
        Some(p) if p.starts_with(&format!("{root}/")) => {
            ("workspace", format!("workspace {}", p.get(root.len() + 1..).unwrap_or_default()))
        }
        Some(p) if p.contains("/external/") => ("external_repository", format!("an external repository: {p}")),
        Some(p) if p.contains("src.zip") || p.contains("/jdk") => ("jdk", "the JDK".into()),
        Some(p) => ("library_sources", format!("library sources (server cache): {p}")),
        None => ("non_file", format!("a non-file location ({uri})")),
    }
}

/// Which headless server [`server_check`] reports on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    /// java-analyzer.
    JavaAnalyzer,
    /// kotlin-lsp.
    KotlinLsp,
}

impl Server {
    fn title(self) -> &'static str {
        match self {
            Server::JavaAnalyzer => "java-analyzer (headless)",
            Server::KotlinLsp => "kotlin-lsp (headless)",
        }
    }
}

/// What a headless server run gave, raw (names, messages); [`server_check`] decides what is shareable.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    /// The server did not start (why).
    pub start_error: Option<String>,
    /// Start time.
    pub started_ms: u128,
    /// The checked file, if one of this server's language.
    pub file: Option<String>,
    /// The checked file could not be read.
    pub unreadable: bool,
    /// java-analyzer's `projectClasspath`: Ok(module, classpath entries, JDK, language level) or the error.
    pub classpath: Option<Result<(String, usize, String, String), String>>,
    /// Errors (line, message) once diagnostics settled; `None` = no diagnostics published.
    pub errors: Option<Vec<(u64, String)>>,
    /// The definition probe: (symbol, 0-based line, Ok(first location URI, if any) or the error).
    pub definition: Option<(String, u32, Result<Option<String>, String>)>,
    /// `window/showMessage`/`logMessage` (type, text).
    pub messages: Vec<(u64, String)>,
    /// Total duration.
    pub ms: u128,
}

fn run_probe(root: &str, file: Option<&str>, cmd: std::process::Command, init: Value, java_analyzer: bool) -> Probe {
    let t0 = Instant::now();
    let mut pr = Probe { file: file.map(str::to_string), ..Default::default() };
    let mut c = match super::lsp_client::Client::start(cmd, root, init, Duration::from_secs(180)) {
        Ok(c) => c,
        Err(e) => {
            pr.start_error = Some(e);
            pr.ms = t0.elapsed().as_millis();
            return pr;
        }
    };
    pr.started_ms = t0.elapsed().as_millis();
    let Some(f) = file else {
        c.pump(Duration::from_secs(20));
        pr.messages = c.messages.iter().take(5).cloned().collect();
        c.stop();
        pr.ms = t0.elapsed().as_millis();
        return pr;
    };
    let abs = format!("{root}/{f}");
    let Ok(text) = std::fs::read_to_string(&abs) else {
        c.stop();
        pr.unreadable = true;
        pr.ms = t0.elapsed().as_millis();
        return pr;
    };
    let lang = if f.ends_with(".kt") { "kotlin" } else { "java" };
    let uri = c.open(&abs, lang, &text);
    if java_analyzer {
        pr.classpath =
            Some(c.request("java-analyzer/projectClasspath", json!({"uri": uri}), Duration::from_secs(180)).map(|v| {
                (
                    v.get("module").and_then(Value::as_str).unwrap_or("?").to_string(),
                    v.get("classPaths").and_then(Value::as_array).map_or(0, Vec::len),
                    v.get("jdkVersion").map(|x| x.to_string()).unwrap_or_default(),
                    v.get("languageLevel").map(|x| x.to_string()).unwrap_or_default(),
                )
            }));
    }
    let wait = if java_analyzer { Duration::from_secs(120) } else { Duration::from_secs(420) };
    pr.errors = c.settled_errors(&uri, Duration::from_secs(8), wait).map(|errs| {
        errs.iter()
            .map(|e| {
                (
                    e.pointer("/range/start/line").and_then(Value::as_u64).unwrap_or(0) + 1,
                    e.get("message").and_then(Value::as_str).unwrap_or("").chars().take(160).collect(),
                )
            })
            .collect()
    });
    if let Some((line, ch, name)) = probe_position(&text) {
        let res = c.request(
            "textDocument/definition",
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": ch}}),
            Duration::from_secs(120),
        );
        pr.definition = Some((name, line, res.map(|v| super::lsp_client::locations(&v).into_iter().next())));
    }
    pr.messages = c.messages.iter().take(5).cloned().collect();
    c.stop();
    pr.ms = t0.elapsed().as_millis();
    pr
}

/// Whether a server error says that another process holds its database or cache (RocksDB `LOCK`, IntelliJ's
/// "Another process holds the database", a locked system directory).
fn cache_locked(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("another process holds")
        || t.contains("lock: resource temporarily unavailable")
        || t.contains("is locked by")
}

/// 4. A headless server's result.
pub fn server_check(server: Server, pr: &Probe, root: &str) -> Check {
    let t0 = Instant::now();
    let title = server.title();
    let finish = |mut c: Check| {
        c.ms = pr.ms;
        let (errs, warns) =
            pr.messages.iter().fold((0, 0), |(e, w), (ty, _)| if *ty == 1 { (e + 1, w) } else { (e, w + 1) });
        if !pr.messages.is_empty() {
            c = c.fact(num("server_error_messages", errs)).fact(num("server_warning_messages", warns));
        }
        for (ty, m) in &pr.messages {
            c = c.detail(format!("server {}: {m}", if *ty == 1 { "error" } else { "warning" }));
        }
        c
    };
    if let Some(e) = &pr.start_error {
        if cache_locked(e) || pr.messages.iter().any(|(_, m)| cache_locked(m)) {
            // 0.2.1: the IDE's own kotlin-lsp holds its per-workspace index; the headless check is not the place to
            // fight it (the user's 0.2.0 report said "Reinstall the server").
            return Check::new(title, Status::Skip, "SERVER_CACHE_IN_USE", t0)
                .detail(format!("not probed: the IDE's running server holds its cache ({e})"))
                .hint("The IDE's server is running and holds its cache: nothing to fix; close the project in the IDE to probe headless");
        }
        return Check::new(title, Status::Fail, "SERVER_DID_NOT_START", t0)
            .detail(format!("did not start: {e}"))
            .hint("See the detail in Open report; if the server's files are damaged, reinstall it from the IDE's language-server status");
    }
    let base = |status, code| {
        Check::new(title, status, code, t0)
            .fact(num("started_ms", pr.started_ms))
            .detail(format!("started in {} ms", pr.started_ms))
    };
    let Some(file) = &pr.file else {
        return finish(
            base(Status::Info, "SERVER_STARTED_NO_FILE")
                .hint("Focus a file of this language and run the self-check again to probe it"),
        );
    };
    if pr.unreadable {
        return finish(base(Status::Skip, "SERVER_FILE_UNREADABLE").detail(format!("cannot read {file}")));
    }
    let mut c = base(Status::Pass, "SERVER_OK").fact(Fact::Path("file", Hashed::of(file)));
    let mut codes: Vec<&'static str> = Vec::new();
    match &pr.classpath {
        Some(Ok((module, cp, jdk, level))) => {
            c = c
                .fact(num("classpath_entries", *cp))
                .fact(Fact::Version("jdk", Version::of(jdk)))
                .fact(Fact::Version("language_level", Version::of(level)))
                .detail(format!("module {module}: {cp} classpath entries, JDK {jdk} (level {level})"));
            if *cp == 0 {
                codes.push("JAVA_ANALYZER_NO_CLASSPATH");
                c = c.detail("problem: the file's module has no classpath: java-analyzer.toml was not used");
            }
        }
        Some(Err(e)) => {
            c = c.fact(Fact::Code("project_classpath", "request failed")).detail(format!("projectClasspath: {e}"));
        }
        None => {}
    }
    match &pr.errors {
        Some(errs) => {
            c = c.fact(num("errors", errs.len())).detail(format!("{} errors in the file", errs.len()));
            for (line, msg) in errs.iter().take(3) {
                c = c.detail(format!("  line {line}: {msg}"));
            }
            if !errs.is_empty() {
                codes.push("SERVER_FILE_HAS_ERRORS");
            }
        }
        None => c = c.fact(Fact::Flag("diagnostics_published", false)).detail("no diagnostics published"),
    }
    match &pr.definition {
        Some((name, line, Ok(Some(uri)))) => {
            let (code, text) = classify(uri, root);
            c = c
                .fact(Fact::Code("definition", code))
                .detail(format!("definition of {name} (line {}): {text}", line + 1));
        }
        Some((name, line, Ok(None))) => {
            codes.push("SERVER_DEFINITION_NOT_FOUND");
            c = c
                .fact(Fact::Code("definition", "not found"))
                .detail(format!("definition of {name} (line {}): not found", line + 1));
        }
        Some((name, _, Err(e))) => {
            codes.push("SERVER_DEFINITION_FAILED");
            c = c.fact(Fact::Code("definition", "request failed")).detail(format!("definition of {name}: {e}"));
        }
        None => c = c.fact(Fact::Code("definition", "no non-JDK import to probe")),
    }
    if let Some(code) = codes.first() {
        c.status = Status::Fail;
        c.code = *code;
        for code in &codes {
            c = c.fact(Fact::Code("problem", code));
        }
        c = c.hint(
            "Compare with the coverage check above; a module without the file or its libraries gives red imports",
        );
    }
    finish(c)
}

fn jvm_servers(root: &str, file: Option<&str>, out: &mut Vec<Check>) {
    let ext = file.and_then(|f| f.rsplit_once('.')).map(|(_, e)| e).unwrap_or("");
    let java_present = Path::new(root).join(java_analyzer::FILE).exists();
    let kotlin_present = Path::new(root).join(kotlin_lsp::WORKSPACE_JSON).exists();
    let t0 = Instant::now();
    if !java_present {
        out.push(
            Check::new(Server::JavaAnalyzer.title(), Status::Skip, "SERVER_NO_MODEL", t0)
                .detail("no java-analyzer.toml"),
        );
    } else if let Some(bin) = find_tool(&["java-analyzer/bin/java-analyzer", "java-analyzer/java-analyzer"]) {
        let f = file.filter(|_| ext == "java");
        let pr = run_probe(root, f, std::process::Command::new(&bin), json!({"newFileTemplate": false}), true);
        out.push(server_check(Server::JavaAnalyzer, &pr, root));
    } else {
        out.push(
            Check::new(Server::JavaAnalyzer.title(), Status::Skip, "SERVER_NOT_INSTALLED", t0)
                .detail("java-analyzer is not installed in the IDE's tools"),
        );
    }
    let t0 = Instant::now();
    if !kotlin_present {
        out.push(
            Check::new(Server::KotlinLsp.title(), Status::Skip, "SERVER_NO_MODEL", t0).detail("no workspace.json"),
        );
    } else if let Some(bin) =
        find_tool(&["kotlin-lsp/*/bin/intellij-server", "kotlin-lsp/bin/intellij-server", "kotlin-lsp/kotlin-lsp.sh"])
    {
        let sys = std::env::temp_dir().join(format!("gd-selfcheck-kotlin-{}", gd_proto::paths::hash16(root)));
        let mut cmd = std::process::Command::new(&bin);
        cmd.arg("--stdio").arg(format!("--system-path={}", sys.display()));
        // 0.2.1: kotlin-lsp keeps its per-workspace index under the user's caches
        // (~/Library/Caches/JetBrains/IntelliJServer/workspaces/<id>/…) even with --system-path, where the IDE's
        // running kotlin-lsp holds the RocksDB LOCK. A private home (user.home, HOME, XDG_CACHE_HOME) moves those
        // caches out of its way.
        let home = sys.join("home");
        let _ = std::fs::create_dir_all(home.join(".cache"));
        let opts = std::env::var("JAVA_TOOL_OPTIONS").unwrap_or_default();
        cmd.env("HOME", &home)
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("JAVA_TOOL_OPTIONS", format!("{opts} -Duser.home={}", home.display()).trim());
        let f = file.filter(|_| ext == "kt");
        let pr = run_probe(root, f, cmd, Value::Null, false);
        out.push(server_check(Server::KotlinLsp, &pr, root));
    } else {
        out.push(
            Check::new(Server::KotlinLsp.title(), Status::Skip, "SERVER_NOT_INSTALLED", t0)
                .detail("kotlin-lsp is not installed in the IDE's tools"),
        );
    }
}

/// The fixed form of a nudge result the plugin recorded (`kotlin-lsp intellij/reloadWorkspace: acknowledged`).
pub fn nudge_outcome(n: &str) -> &'static str {
    if let Some(ps) = n.strip_prefix("project structure: ") {
        return structure_outcome(ps);
    }
    let o = n.split_once(": ").map_or("", |(_, o)| o);
    let lower = o.to_ascii_lowercase();
    match o {
        "sent" => "sent",
        "acknowledged" => "acknowledged",
        _ if o.starts_with("not running") => "not_running",
        _ if o.starts_with("not sent") => "not_sent",
        // The host's "not found" for a server that is not running (0.2.0 reported it as an error).
        _ if lower.contains("not running") || lower.starts_with("not found") || lower.contains("no running") => {
            "not_running"
        }
        _ => "error",
    }
}

/// The outcome of a Project Structure line (`plugin/src/structure.rs` `Outcome::line`).
fn structure_outcome(s: &str) -> &'static str {
    match s {
        _ if s.starts_with("applied") => "applied",
        _ if s.starts_with("not sent") => "not_sent",
        _ if s.starts_with("no model") => "no_model",
        _ if s.starts_with("unchanged") => "unchanged",
        _ if s.starts_with("cleared") => "cleared",
        _ if s.starts_with("not applied") => "error",
        _ => "other",
    }
}

/// The counts of an applied Project Structure line: `applied (26 roots, 8 excluded, 450 libraries, 1 modules, module
/// JDK left to the IDE)` → facts (numbers and a fixed `jdk` word only).
fn structure_facts(s: &str) -> Vec<Fact> {
    let mut out = Vec::new();
    let inner = s.split_once('(').and_then(|(_, r)| r.rsplit_once(')')).map_or("", |(i, _)| i);
    for part in inner.split(", ") {
        let mut w = part.split_whitespace();
        if let (Some(n), Some(k)) = (w.next().and_then(|n| n.parse::<i64>().ok()), w.next()) {
            let key = match k {
                "roots" => "roots",
                "excluded" => "excluded",
                "libraries" => "libraries",
                "modules" => "modules",
                _ => continue,
            };
            out.push(Fact::Num(key, n));
        }
    }
    if s.starts_with("applied") {
        out.push(Fact::Code("jdk", if inner.contains("module JDK left to the IDE") { "ide" } else { "module" }));
    }
    out
}

/// 5. The plugin's nudge results.
pub fn nudges(list: &[String]) -> Check {
    let t0 = Instant::now();
    const TITLE: &str = "Language-server nudges";
    if list.is_empty() {
        return Check::new(TITLE, Status::Skip, "NUDGES_NONE", t0).detail("none sent in this session");
    }
    let mut c = Check::new(TITLE, Status::Info, "NUDGES_SENT", t0).fact(num("count", list.len()));
    for n in list {
        if let Some(ps) = n.strip_prefix("project structure: ") {
            c = c.fact(Fact::Line("project_structure")).fact(Fact::Code("outcome", structure_outcome(ps)));
            for f in structure_facts(ps) {
                c = c.fact(f);
            }
            c = c.detail(n.clone());
            continue;
        }
        let server = SELF_CHECK_SERVERS.iter().find(|s| n.split(' ').next() == Some(**s)).copied().unwrap_or("other");
        c = c.fact(Fact::Line(server)).fact(Fact::Code("outcome", nudge_outcome(n))).detail(n.clone());
    }
    c
}

/// The opened report (stays local): everything, with names.
pub fn render_full(checks: &[Check], p: &SelfCheckParams, root: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let tidy = |l: &str| -> String {
        let l = if root.is_empty() { l.to_string() } else { l.replace(root, "<root>") };
        if home.is_empty() { l } else { l.replace(&home, "~") }
    };
    let mut s = format!("{SELF_CHECK_MD_MARKER}\n\n");
    s.push_str(
        "This report has file, module, symbol and target names and raw diagnostics. For a bug report use \"Copy \
         report\" (Bazel: Copy Self-Check Report): it has none of them.\n\n",
    );
    s.push_str(&summary(checks, p));
    for c in checks {
        s.push_str(&format!("## {} {} [{}] ({} ms)\n", c.status.label(), c.title, c.code, c.ms));
        for l in &c.detail {
            s.push_str("- ");
            s.push_str(&tidy(l));
            s.push('\n');
        }
        if !c.hint.is_empty() {
            s.push_str(&format!("  fix: {}\n", c.hint));
        }
        s.push('\n');
    }
    s
}

fn summary(checks: &[Check], p: &SelfCheckParams) -> String {
    let pass = checks.iter().filter(|c| c.status == Status::Pass).count();
    let fail = checks.iter().filter(|c| c.status == Status::Fail).count();
    format!(
        "{}{pass} passed, {fail} failed, {} checks{}\n\n",
        run_line(p),
        checks.len(),
        if p.active { "" } else { " (quick)" }
    )
}

/// The report's run line (0.2.1): versions and the run time as milliseconds since the epoch, which the plugin turns
/// into an age ("ran 7 min ago") when it opens or copies the report, so a copied report never carries a clock time
/// and an old report is recognised as old (`gd_proto::methods::SELF_CHECK_RUN_PREFIX`).
fn run_line(p: &SelfCheckParams) -> String {
    format!(
        "{}plugin={} daemon={} ran_at_ms={}\n",
        gd_proto::methods::SELF_CHECK_RUN_PREFIX,
        Version::of(&p.plugin_version).0,
        Version::of(env!("CARGO_PKG_VERSION")).0,
        crate::config::now_ms()
    )
}

fn fact_text(f: &Fact) -> String {
    match f {
        Fact::Line(l) => format!("{l}:"),
        Fact::Num(k, v) => format!("{k}={v}"),
        Fact::Flag(k, v) => format!("{k}={}", if *v { "yes" } else { "no" }),
        Fact::Code(k, v) => format!("{k}={v}"),
        Fact::Version(k, Version(v)) => format!("{k}={}", if v.is_empty() { "unknown" } else { v }),
        Fact::Path(k, Hashed(h)) => format!("{k}={h}"),
    }
}

/// The copied report, for a public bug report: built only from the fixed title, status code and hint of each check
/// and its [`Fact`]s. `SelfCheckParams::reveal` is ignored: names never reach this text.
pub fn render_shareable(checks: &[Check], p: &SelfCheckParams) -> String {
    let mut s = format!("{SELF_CHECK_TXT_MARKER}\n\n");
    s.push_str(
        "(shareable: fixed check names, status codes, counts, tool versions and hashed paths only; no diagnostics or \
         module, symbol, target, repository or file names; Open report has the details. Paths are hashed with a \
         random key that stays on this machine, so a guessed path cannot be confirmed from its hash.)\n\n",
    );
    s.push_str(&summary(checks, p));
    for c in checks {
        s.push_str(&format!("## {} {} [{}] ({} ms)\n", c.status.label(), c.title, c.code, c.ms));
        let mut line = String::new();
        for f in &c.facts {
            if matches!(f, Fact::Line(_)) && !line.is_empty() {
                s.push_str(&format!("- {line}\n"));
                line.clear();
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&fact_text(f));
        }
        if !line.is_empty() {
            s.push_str(&format!("- {line}\n"));
        }
        if !c.hint.is_empty() {
            s.push_str(&format!("  fix: {}\n", c.hint));
        }
        s.push('\n');
    }
    if s.len() > MAX_TXT {
        let mut cut = MAX_TXT - 64;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s = format!("{}\n… (truncated to {} KB)\n", s.get(..cut).unwrap_or_default(), MAX_TXT / 1024);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user's 0.2.0 report: the IDE's kotlin-lsp held its RocksDB LOCK and the headless check failed with "Reinstall
    /// the server". That is a SKIP now.
    #[test]
    fn a_cache_held_by_the_ides_server_is_skipped() {
        let pr = Probe {
            start_error: Some(
                "initialize failed: Another process holds the database /u/Library/Caches/JetBrains/IntelliJServer/\
                 workspaces/abc/index/kotlin-server/rocks/v667/LOCK"
                    .into(),
            ),
            ..Default::default()
        };
        let c = server_check(Server::KotlinLsp, &pr, "/r");
        assert_eq!((c.status, c.code), (Status::Skip, "SERVER_CACHE_IN_USE"));
        let pr = Probe { start_error: Some("No such file or directory".into()), ..Default::default() };
        let c = server_check(Server::KotlinLsp, &pr, "/r");
        assert_eq!((c.status, c.code), (Status::Fail, "SERVER_DID_NOT_START"));
        assert!(!c.hint.starts_with("Reinstall"));
    }

    #[test]
    fn jars_missing_per_consumer() {
        let root = std::env::temp_dir().join(format!("gd-sc-jars-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".bazelbsp")).unwrap();
        std::fs::write(root.join(".classpath"), r#"<x path="/ob/a.jar" sourcepath="/ob/gone-src.jar"/>"#).unwrap();
        std::fs::write(root.join("java-analyzer.toml"), "classpath = [\"/ob/a.jar\"]\n").unwrap();
        let r = root.to_string_lossy().to_string();
        let exists = |p: &str| !p.contains("gone");
        let c = jars(&r, Some((0, 3)), &exists);
        assert_eq!((c.status, c.code), (Status::Fail, "JARS_MISSING"));
        assert!(c.detail.iter().any(|l| l == ".classpath: 1 of 2 jars missing (e.g. gone-src.jar)"), "{:?}", c.detail);
        let txt = render_shareable(std::slice::from_ref(&c), &SelfCheckParams::default());
        assert!(!txt.contains("gone-src"), "no file names in the shareable report: {txt}");
        let ok = jars(&r, Some((0, 3)), &|_| true);
        assert_eq!((ok.status, ok.code), (Status::Pass, "JARS_OK"));
        let left = jars(&r, Some((2, 3)), &|_| true);
        assert_eq!((left.status, left.code), (Status::Fail, "JARS_MISSING"));
        assert!(left.hint.contains("Build and Sync"));
        let none = jars("/nonexistent-gd", None, &|_| true);
        assert_eq!(none.status, Status::Skip);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn coverage_of_non_source_files_is_skipped_with_their_kind() {
        for (f, kind) in [
            ("dts/.bazelproject", "project_view"),
            ("a/BUILD.bazel", "build"),
            ("tools/defs.bzl", "build"),
            ("README.md", "other"),
            (".bazelbsp/gensrc/jvm/0123456789abcdef/com/x/Y.java", "generated"),
            (".bazelbsp/aspects/intellij/aspect.bzl", "generated"),
            ("sub/.bazelbsp/gd/BUILD", "generated"),
            ("bazel-out/k8-fastbuild/bin/x/Gen.java", "generated"),
            ("bazel-ide-out/classes/X.java", "generated"),
        ] {
            let c = coverage("/nonexistent", f, Some(Vec::new()));
            assert_eq!((c.status, c.code), (Status::Skip, "COVERAGE_NOT_A_SOURCE"), "{f}");
            let txt = render_shareable(std::slice::from_ref(&c), &SelfCheckParams::default());
            assert!(txt.contains(&format!("file_kind={kind}")), "{txt}");
        }
        let c = coverage("/nonexistent", "a/Main.java", Some(Vec::new()));
        assert_eq!((c.status, c.code), (Status::Fail, "NO_OWNING_TARGET"));
        assert!(c.facts.contains(&Fact::Code("file_kind", "source")));
    }

    /// The user's 0.2.0 shareable report rendered a Project Structure success as "other: outcome=error" and a jdtls
    /// that was not running as "jdtls: outcome=error". The shareable and the full rendering agree on every nudge kind.
    #[test]
    fn shareable_nudges_agree_with_the_full_report() {
        let cases = [
            (
                "project structure: applied (26 roots, 8 excluded, 450 libraries, 1 modules, module JDK left to the IDE)",
                "project_structure",
                "applied",
            ),
            (
                "project structure: applied (3 roots, 2 excluded, 1 libraries, 1 modules)",
                "project_structure",
                "applied",
            ),
            (
                "project structure: not sent (no project.structure grant; the files are the model)",
                "project_structure",
                "not_sent",
            ),
            ("project structure: not applied (refused as invalid)", "project_structure", "error"),
            ("project structure: no model yet", "project_structure", "no_model"),
            ("jdtls java/projectConfigurationUpdate: not running", "jdtls", "not_running"),
            ("jdtls java/projectConfigurationUpdate: not found: language server jdtls", "jdtls", "not_running"),
            ("jdtls java/projectConfigurationUpdate: sent", "jdtls", "sent"),
            ("kotlin-lsp intellij/reloadWorkspace: acknowledged", "kotlin-lsp", "acknowledged"),
            ("kotlin-lsp intellij/reloadWorkspace: not running (reads it at start)", "kotlin-lsp", "not_running"),
            ("kotlin-lsp intellij/reloadWorkspace: not sent (no lsp:kotlin-lsp grant)", "kotlin-lsp", "not_sent"),
            ("kotlin-lsp intellij/reloadWorkspace: failed: timeout", "kotlin-lsp", "error"),
        ];
        let list: Vec<String> = cases.iter().map(|(n, _, _)| n.to_string()).collect();
        let c = nudges(&list);
        let p = SelfCheckParams::default();
        let txt = render_shareable(std::slice::from_ref(&c), &p);
        let md = render_full(std::slice::from_ref(&c), &p, "/work/ws");
        for (n, line, outcome) in cases {
            assert!(txt.contains(&format!("- {line}: outcome={outcome}")), "{n} → {line}/{outcome} in\n{txt}");
            assert!(md.contains(n), "{n}");
        }
        assert!(!txt.contains("other:"), "{txt}");
        assert!(
            txt.contains("project_structure: outcome=applied roots=26 excluded=8 libraries=450 modules=1 jdk=ide"),
            "{txt}"
        );
        assert!(txt.contains("modules=1 jdk=module"), "{txt}");
    }

    #[test]
    fn versions_and_hashes_carry_no_names() {
        assert_eq!(Version::of("7.4.1").0, "7.4.1");
        assert_eq!(Version::of("release 8.2.0-PaymentsBackend").0, "8.2.0");
        assert_eq!(Version::of("OpenIDEA plugin API 1.21+").0, "1.21");
        assert_eq!(Version::of("\"21\"").0, "21");
        assert_eq!(Version::of("development version").0, "");
        let h = Hashed::of("svc/payments/LedgerEntry.java");
        assert!(h.0.starts_with('#') && h.0.ends_with(".java") && !h.0.contains("Ledger"), "{h:?}");
        assert_eq!(Hashed::of("a/b.Secretext").0.len(), 9);
        assert_eq!(Hashed::of("x/y.go"), Hashed::of("x/y.go"));
    }

    /// Names a user must never see in the copied report. Each goes into a different free-text input.
    const SENTINELS: [&str; 26] = [
        "SentinelDirName",
        "SentinelFileName",
        "SentinelRootDir",
        "SentinelHomeDir",
        "SentinelPluginVer",
        "SentinelHostName",
        "SentinelBazelProg",
        "SentinelBazelRel",
        "SentinelGrantName",
        "SentinelServerName",
        "SentinelServerState",
        "SentinelNudgeText",
        "SentinelChannelFile",
        "SentinelChannelReason",
        "PaymentsBackend",
        "LedgerEntry",
        "SentinelLabelTarget",
        "SentinelRepoName",
        "SentinelTargetKind",
        "SentinelDiagMessage",
        "SentinelServerMessage",
        "SentinelGoPkg",
        "SentinelStderr",
        "SentinelDriverArgs",
        "SentinelDriverError",
        "SentinelDefinitionUri",
    ];

    struct TmpRoot(PathBuf);
    impl Drop for TmpRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sentinel_root() -> (TmpRoot, String) {
        let dir = std::env::temp_dir().join(format!("gd-selfcheck-SentinelRootDir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = TmpRoot(dir);
        let root = tmp.0.to_string_lossy().to_string();
        let w = |rel: &str, text: &str| {
            let p = tmp.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        w(
            ".classpath",
            "<classpath><classpathentry kind=\"src\" path=\"PaymentsBackend/src\"/>\
             <classpathentry kind=\"lib\" path=\"/x/SentinelRepoName/LedgerEntry.jar\"/></classpath>",
        );
        w(
            "workspace.json",
            &json!({"modules": [{"name": "PaymentsBackend.SentinelLabelTarget", "contentRoots": [{"path": "<WORKSPACE>/PaymentsBackend"}],
                    "dependencies": [{"type": "library", "name": "@SentinelRepoName//:LedgerEntry"}]}],
                    "libraries": [{"name": "SentinelRepoName"}]})
            .to_string(),
        );
        w(
            "java-analyzer.toml",
            "# Generated by gleisdreieck\n[[module]]\nname = \"PaymentsBackend\"\nsources = [\"PaymentsBackend/src\"]\n",
        );
        w(".bazelbsp/flags", "--config=SentinelRepoName\n");
        w(".bazelbsp/go-packages", "SentinelGoPkg/cmd\n");
        w(".bazelbsp/gopackagesdriver.sh", "#!/bin/sh\n");
        w(
            "PaymentsBackend/src/LedgerEntry.java",
            "package PaymentsBackend;\nimport com.x.LedgerEntry;\nclass A { LedgerEntry e; }\n",
        );
        w("SentinelGoPkg/other/main.go", "package main\n");
        w("PaymentsBackend/SentinelTargetKind/build.gradle.kts", "");
        w("PaymentsBackend/SentinelTargetKind/Ledger.kt", "");
        (tmp, root)
    }

    /// Every producer, fed sentinel names in every free-text input: none of them may reach the copied report.
    #[test]
    fn shareable_report_carries_no_sentinel() {
        let (_tmp, root) = sentinel_root();
        let mut checks = Vec::new();
        checks.push(environment(&EnvInputs {
            plugin_version: "0.1.5-SentinelPluginVer".into(),
            host: "SentinelHostName 1.21".into(),
            bazel_program: "/SentinelHomeDir/SentinelBazelProg/bazel".to_string(),
            bazel_release: Some("SentinelBazelRel 8.0".into()),
            grants: vec![
                "project.write".into(),
                "!lsp:gopls".into(),
                "SentinelGrantName".into(),
                "!SentinelGrantName".into(),
            ],
            servers: vec![
                "gopls=running".into(),
                "jdtls=unknown (SentinelServerState)".into(),
                "SentinelServerName=running".into(),
            ],
        }));
        let mut lsp = LspState {
            generation: 3,
            state: ChannelState::StaleOptions,
            reason: "+--config=SentinelRepoName".into(),
            ..Default::default()
        };
        lsp.channels.push(gd_sync::config::ChannelStatus {
            file: "SentinelChannelFile/x".into(),
            state: ChannelState::Blocked,
            reason: "SentinelChannelReason in PaymentsBackend".into(),
            ..Default::default()
        });
        lsp.channels.push(gd_sync::config::ChannelStatus {
            file: "gensrc".into(),
            state: ChannelState::IncompleteGensrc,
            reason: "SentinelLabelTarget over the cap".into(),
            ..Default::default()
        });
        checks.push(last_sync(&lsp, None));
        checks.push(last_sync(&gd_sync::config::LspState::default(), Some(452_156)));
        checks.push(project_view("", Some("SentinelDirName/SentinelFileName.bazelproject")));
        checks.push(project_view("SentinelDirName/x.bazelproject", None));
        checks.push(model_files(&root, &[]));
        // 0.2.2: missing jars are counted, never named, in the shareable report.
        checks.push(jars(&root, Some((3, 9)), &|p| !p.contains("Sentinel")));
        checks.push(model_files(
            &root,
            &[
                "user_owned:.classpath".into(),
                "no_jvm_targets_in_scope".into(),
                "user_owned:SentinelFileName.toml".into(),
                "user_edited:workspace.json".into(),
                "user_edited:SentinelFileName.json".into(),
            ],
        ));
        let owners = Some(vec!["//PaymentsBackend:SentinelLabelTarget".to_string(), "@SentinelRepoName//:x".into()]);
        checks.push(coverage(&root, "PaymentsBackend/src/LedgerEntry.java", owners.clone()));
        checks.push(coverage(&root, "PaymentsBackend/SentinelTargetKind/Ledger.kt", owners.clone()));
        // Without a root workspace.json (which roots kotlin-lsp on OpenIDEA 0.1.61+), the nested pom.xml roots it.
        let ws_json = std::path::Path::new(&root).join("workspace.json");
        std::fs::rename(&ws_json, ws_json.with_extension("off")).unwrap();
        checks.push(coverage(&root, "PaymentsBackend/SentinelTargetKind/Ledger.kt", owners.clone()));
        std::fs::rename(ws_json.with_extension("off"), &ws_json).unwrap();
        checks.push(coverage(&root, "SentinelGoPkg/other/main.go", Some(Vec::new())));
        checks.push(coverage(&root, "SentinelGoPkg/x.SentinelTargetKind", None));
        checks.push(go_driver_lookup(Some("/SentinelHomeDir/bin/SentinelRepoName-driver"), &ShimLookup::Missing));
        for s in [
            ShimLookup::Ours("/SentinelHomeDir/bin/gopackagesdriver".into()),
            ShimLookup::Other("/SentinelHomeDir/SentinelRepoName/gopackagesdriver".into()),
            ShimLookup::Missing,
            ShimLookup::NotChecked,
        ] {
            checks.push(go_driver_lookup(None, &s));
        }
        let st = go::DriverState {
            pid: 1,
            start: 100,
            end: Some(110),
            exit: Some(1),
            args: "file=SentinelDriverArgs/main.go".into(),
            error: "SentinelDriverError: no package LedgerEntry".into(),
        };
        checks.push(go_last_run(Some(&st), 200));
        checks.push(go_last_run(None, 200));
        for r in [
            DriverRun {
                code: Some(0),
                bytes: 0,
                stderr: "SentinelStderr PaymentsBackend".into(),
                ..Default::default()
            },
            DriverRun { code: Some(2), bytes: 10, stderr: "SentinelStderr".into(), ..Default::default() },
            DriverRun { not_started: Some("SentinelStderr".into()), ..Default::default() },
            DriverRun { timed_out: Some(600), ..Default::default() },
            DriverRun { code: Some(0), bytes: 10, packages: 3, ..Default::default() },
        ] {
            checks.push(go_driver_run(GoQuery::File, &r));
        }
        let messages = vec![(1, "SentinelServerMessage PaymentsBackend".to_string()), (2, "LedgerEntry".to_string())];
        let full = Probe {
            started_ms: 5,
            file: Some("PaymentsBackend/src/LedgerEntry.java".into()),
            classpath: Some(Ok(("PaymentsBackend".into(), 0, "\"21-SentinelBazelRel\"".into(), "\"JDK_21\"".into()))),
            errors: Some(vec![(3, "cannot find symbol LedgerEntry SentinelDiagMessage".into())]),
            definition: Some((
                "LedgerEntry".into(),
                2,
                Ok(Some(format!("file://{root}/SentinelDefinitionUri/LedgerEntry.java"))),
            )),
            messages: messages.clone(),
            ..Default::default()
        };
        let variants = [
            full.clone(),
            Probe { start_error: Some("SentinelServerMessage".into()), ..Default::default() },
            Probe { file: None, messages: messages.clone(), ..Default::default() },
            Probe { unreadable: true, ..full.clone() },
            Probe {
                classpath: Some(Err("SentinelServerMessage".into())),
                errors: None,
                definition: Some(("LedgerEntry".into(), 2, Err("SentinelServerMessage".into()))),
                ..full.clone()
            },
            Probe { definition: Some(("LedgerEntry".into(), 2, Ok(None))), ..full.clone() },
            Probe {
                definition: Some((
                    "LedgerEntry".into(),
                    2,
                    Ok(Some("file:///cache/SentinelRepoName/external/SentinelRepoName/LedgerEntry.java".into())),
                )),
                ..full.clone()
            },
            Probe {
                definition: Some(("LedgerEntry".into(), 2, Ok(Some("jdt://SentinelDefinitionUri".into())))),
                ..full.clone()
            },
        ];
        for pr in &variants {
            checks.push(server_check(Server::JavaAnalyzer, pr, &root));
            checks.push(server_check(Server::KotlinLsp, pr, &root));
        }
        checks.push(nudges(&[
            "kotlin-lsp intellij/reloadWorkspace: SentinelNudgeText".into(),
            "SentinelServerName x: sent".into(),
        ]));
        checks.push(nudges(&[]));
        let p = SelfCheckParams { active: true, reveal: true, ..Default::default() };
        let shared = render_shareable(&checks, &p);
        let opened = render_full(&checks, &p, "");
        for s in SENTINELS {
            assert!(!shared.contains(s), "{s} leaked into the shareable report:\n{shared}");
        }
        // The inputs did carry the names: the opened report shows them (except the bare home/root markers).
        for s in ["PaymentsBackend", "LedgerEntry", "SentinelDiagMessage", "SentinelStderr", "SentinelLabelTarget"] {
            assert!(opened.contains(s), "{s} missing from the full report");
        }
        // Coarse case-insensitive check, too (a fragment of a name in some other form).
        let lower = shared.to_lowercase();
        for s in ["payments", "ledger", "sentinel"] {
            assert!(!lower.contains(s), "{s} leaked:\n{shared}");
        }
        // Codes reach it.
        for code in
            ["GO_DRIVER_EMPTY_OUTPUT", "KT_NESTED_BUILD_ROOT", "SERVER_FILE_HAS_ERRORS", "JAVA_ANALYZER_NO_CLASSPATH"]
        {
            assert!(shared.contains(code), "{code}:\n{shared}");
        }
    }

    #[test]
    fn shareable_report_is_bounded() {
        let mut c = nudges(&["x: sent".into()]);
        c.facts = (0..5000).map(|i| num("n", i)).collect();
        let s = render_shareable(&[c], &SelfCheckParams::default());
        assert!(s.len() <= MAX_TXT && s.ends_with("KB)\n"), "{}", s.len());
    }

    #[test]
    fn siphash24_reference_vectors() {
        let key: [u8; 16] = std::array::from_fn(|i| i as u8);
        let msg: Vec<u8> = (0u8..64).collect();
        // From the SipHash paper (appendix A) and the reference implementation's vectors.h.
        assert_eq!(siphash24(&key, &msg[..15]), 0xa129_ca61_49be_45e5);
        assert_eq!(siphash24(&key, &[]), 0x726f_db47_dd0e_0e31);
        assert_eq!(siphash24(&key, &msg[..8]), 0x93f5_f579_9a93_2462);
        assert_eq!(siphash24(&key, &msg[..63]), 0x958a_324c_eb06_4572);
    }

    #[test]
    fn path_hashes_are_salted_and_stable_per_machine() {
        let dir = std::env::temp_dir().join(format!("gd-selfcheck-salt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _tmp = TmpRoot(dir.clone());
        let a = load_or_create_salt(&dir);
        let file = dir.join(SALT_FILE);
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let hex = std::fs::read_to_string(&file).unwrap();
        assert_eq!(hex.len(), 32);
        // Stable across runs (a new process reads the same file).
        assert_eq!(load_or_create_salt(&dir), a);
        let p = "svc/payments/LedgerEntry.java";
        assert_eq!(Hashed::with(&a, p), Hashed::with(&load_or_create_salt(&dir), p));
        // Another machine (another salt) hashes the same path differently; an unsalted guess does not match.
        let other = Salt([7u8; 16]);
        assert_ne!(Hashed::with(&a, p), Hashed::with(&other, p));
        assert_ne!(Hashed::with(&a, p).0, format!("#{:08x}.java", gd_core::fnv1a64(p.as_bytes()) as u32));
        assert_ne!(Hashed::with(&a, p).0, format!("#{:08x}.java", siphash24(&[0u8; 16], p.as_bytes()) as u32));
        // A malformed file is replaced by a new salt.
        std::fs::write(&file, "not hex").unwrap();
        let b = load_or_create_salt(&dir);
        assert_ne!(b, a);
        assert_eq!(parse_salt(std::fs::read_to_string(&file).unwrap().trim()), Some(b));
        assert_eq!(format!("{a:?}"), "Salt(..)");
    }

    #[test]
    fn reports_start_with_the_format_marker_and_carry_no_salt() {
        let dir = std::env::temp_dir().join(format!("gd-selfcheck-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _tmp = TmpRoot(dir.clone());
        init_salt(&dir);
        let c = environment(&EnvInputs { bazel_program: "/opt/bazel".into(), ..EnvInputs::default() });
        let p = SelfCheckParams::default();
        let txt = render_shareable(std::slice::from_ref(&c), &p);
        let md = render_full(std::slice::from_ref(&c), &p, "");
        assert!(self_check_report_is_current(&txt, SELF_CHECK_TXT_MARKER), "{txt}");
        assert!(self_check_report_is_current(&md, SELF_CHECK_MD_MARKER), "{md}");
        assert!(!self_check_report_is_current(&md, SELF_CHECK_TXT_MARKER));
        // Hashed under the process salt (the state directory's when init_salt ran first in this process).
        assert!(txt.contains(&Hashed::with(salt(), "/opt/bazel").0), "{txt}");
        let key: String = salt().0.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!txt.contains(&key) && !md.contains(&key));
        assert!(!txt.contains("/opt/bazel") && txt.contains("random key"), "{txt}");
    }

    #[test]
    fn legacy_reports_are_purged() {
        let dir = std::env::temp_dir().join(format!("gd-selfcheck-purge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _tmp = TmpRoot(dir.clone());
        std::fs::create_dir_all(dir.join(".bazelbsp")).unwrap();
        assert!(purge_legacy_reports(&dir).is_empty(), "nothing to remove");
        // 0.1.4: raw names in the copied text.
        std::fs::write(dir.join(REPORT_TXT), "# gleisdreieck self-check\n\nmodule PaymentsBackend\n").unwrap();
        std::fs::write(dir.join(REPORT_MD), "# gleisdreieck self-check (full report, stays on this machine)\n")
            .unwrap();
        assert_eq!(purge_legacy_reports(&dir), [REPORT_TXT, REPORT_MD]);
        assert!(!dir.join(REPORT_TXT).exists() && !dir.join(REPORT_MD).exists());
        // Not UTF-8, empty, a symlink to elsewhere: removed too.
        std::fs::write(dir.join(REPORT_TXT), [0xffu8, 0xfe]).unwrap();
        assert_eq!(purge_legacy_reports(&dir), [REPORT_TXT]);
        std::fs::write(dir.join(REPORT_TXT), "").unwrap();
        assert_eq!(purge_legacy_reports(&dir), [REPORT_TXT]);
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, format!("{SELF_CHECK_TXT_MARKER}\n")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join(REPORT_TXT)).unwrap();
        assert_eq!(purge_legacy_reports(&dir), [REPORT_TXT]);
        assert!(outside.exists(), "the link target is not touched");
        // Current reports stay.
        let txt = render_shareable(&[nudges(&[])], &SelfCheckParams::default());
        let md = render_full(&[nudges(&[])], &SelfCheckParams::default(), "");
        std::fs::write(dir.join(REPORT_TXT), &txt).unwrap();
        std::fs::write(dir.join(REPORT_MD), &md).unwrap();
        assert!(purge_legacy_reports(&dir).is_empty());
        assert_eq!(std::fs::read_to_string(dir.join(REPORT_TXT)).unwrap(), txt);
        // A swapped pair (each file with the other's marker) is not current either.
        std::fs::write(dir.join(REPORT_TXT), &md).unwrap();
        assert_eq!(purge_legacy_reports(&dir), [REPORT_TXT]);
    }

    #[test]
    fn probe_position_finds_the_first_non_jdk_import_use() {
        let text =
            "package a;\n\nimport java.util.List;\nimport com.x.Foo;\nimport com.y.Bar;\n\nclass A { Foo f; Bar b; }\n";
        assert_eq!(probe_position(text), Some((6, 11, "Foo".into())));
        let kt = "package a\nimport kotlinx.serialization.Json as J\nimport com.x.Foo\nfun f() = J.x + Foo()\n";
        assert_eq!(probe_position(kt).map(|x| (x.0, x.2)), Some((3, "J".into())));
        assert_eq!(probe_position("package a;\nclass A {}\n"), None);
    }

    #[test]
    fn classpath_and_workspace_parsing() {
        let cp = "<classpath>\n<classpathentry kind=\"src\" path=\"java\"/>\n<classpathentry kind=\"lib\" path=\"/x.jar\"/>\n\
                  <classpathentry including=\"a\" kind=\"src\" path=\".bazelbsp/gensrc/jvm/1\"/>\n</classpath>";
        assert_eq!(classpath_srcs(cp), ["java", ".bazelbsp/gensrc/jvm/1"]);
        let ws = json!({"modules": [{"name": "m", "contentRoots": [{"path": "<WORKSPACE>/kotlin/app"}], "dependencies": [1, 2]}]});
        let m = ws_modules(&ws);
        assert_eq!(m, [("m".to_string(), vec!["kotlin/app".to_string()], 2)]);
        assert!(within("kotlin/app", "kotlin/app/A.kt") && !within("kotlin/ap", "kotlin/app/A.kt") && within("", "x"));
    }
}
