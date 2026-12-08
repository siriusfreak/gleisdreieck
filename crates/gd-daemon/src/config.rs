//! `DaemonConfig` (paths, limits, `daemon.toml` incl. `[env]`) and `DaemonSettings` (from `gd_proto::WireSettings`)
//! (docs/DESIGN-v3-daemon.md §3.2, §3.8). Owner: WP22.
//!
//! Everything that depends on the process environment goes through [`Env`] (captured once with
//! [`Env::from_process`]), so lifecycle tests run real processes in temporary `HOME`s with injected host ids.

use gd_proto::WireSettings;
use gd_proto::paths;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Semver of `gleisdreieckd`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Build id (0.x: checked against the plugin's, §4.11): [`gd_proto::BUILD_ID`], the one rule both sides use.
pub const BUILD_ID: &str = gd_proto::BUILD_ID;
/// On-disk index format reported in `hello`.
pub const INDEX_FORMAT: u32 = gd_store::FORMAT;
/// Files that mark a Bazel workspace root (§3.3 step 1).
pub const WORKSPACE_MARKERS: &[&str] =
    &["MODULE.bazel", "REPO.bazel", "WORKSPACE", "WORKSPACE.bazel", "WORKSPACE.bzlmod"];
/// Default idle exit (§3.5).
pub const DEFAULT_IDLE_EXIT_MIN: u32 = 30;
/// Idle exit of the least recently active daemon when more than [`LRU_MAX_ALIVE`] are alive (S-10).
pub const LRU_IDLE_EXIT_MIN: u32 = 5;
/// See [`LRU_IDLE_EXIT_MIN`].
pub const LRU_MAX_ALIVE: usize = 3;
/// Environment variables of the launcher/debug handoff that are never passed on to children (§3.3).
pub const STRIPPED_ENV: &[&str] = &["GLEISDREIECK_ENGINE", "GLEISDREIECK_LAUNCHER"];

/// Allocator settings of the `serve` process (§1.4 "memory steady", G3-2). macOS: libmalloc reads them once, at
/// process start, so `ensure` and the upgrade re-exec put them into the environment of the `serve` they start.
/// `MallocLargeCache=0`: freed large blocks go back to the system at once instead of into libmalloc's large cache,
/// which otherwise keeps the T1 commit's sort runs and buffers. R1M, shipped daemon, first T1 + T2 of the
/// 17 909-target scope + query suite (2026-12-07, load 30–70): steady footprint 103 MiB (before: 164; gate round 3:
/// 146–254), T1 peak footprint 200 MiB (before: 323). `MallocSpaceEfficient=1` keeps 80 MiB but costs 11 % more
/// daemon cycles over the same run and 16 % more in the store build + commit (`diag_steady_after_build`: 102.4 vs
/// 87.9 G cycles, 85.9 without either), which is part of the T1 daemon share. Neither lowers the steady RSS (377 MiB;
/// gate round 4: 344–371): pages freed from small allocations stay resident as "reusable" until the system needs
/// them. `sys::pages` takes them out of the RSS after each job (G4-3). `lifecycle::memory`'s
/// `perf_alloc_env_returns_freed_memory` checks both effects.
#[cfg(target_os = "macos")]
pub const ALLOCATOR_ENV: &[(&str, &str)] = &[("MallocLargeCache", "0")];
/// See the macOS definition (glibc trims after jobs instead, `sys::release_free_memory`).
#[cfg(not(target_os = "macos"))]
pub const ALLOCATOR_ENV: &[(&str, &str)] = &[];
/// Names the [`ALLOCATOR_ENV`] variables that `ensure`/the upgrade re-exec added (comma-separated). `serve` removes
/// them and this marker from its own environment at start, so Bazel and every other child inherits the user's
/// environment unchanged (E-34); variables the user set (process environment or `daemon.toml [env]`) are never
/// touched.
pub const ALLOCATOR_ENV_MARK: &str = "GLEISDREIECK_ALLOC_ENV";

/// The variables to add to the environment of a `serve` process: every [`ALLOCATOR_ENV`] entry that `is_set` (the
/// parent environment or `daemon.toml [env]`) does not define, plus [`ALLOCATOR_ENV_MARK`] naming them. Empty when
/// nothing is added.
pub fn allocator_env(is_set: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> =
        ALLOCATOR_ENV.iter().filter(|(k, _)| !is_set(k)).map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    if !out.is_empty() {
        let names: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        let mark = names.join(",");
        out.push((ALLOCATOR_ENV_MARK.to_string(), mark));
    }
    out
}

/// First thing in `serve`: removes the [`ALLOCATOR_ENV`] variables named by [`ALLOCATOR_ENV_MARK`] (the allocator
/// has read them by now) and the marker from this process's environment, so children do not inherit them. Returns
/// the `name=value` pairs that were injected (for the log; empty if none were) and whether they were removed (not
/// once the process has a second thread, `sys::remove_env_single_threaded`).
pub fn strip_allocator_env() -> (Vec<String>, bool) {
    let Some(mark) = std::env::var_os(ALLOCATOR_ENV_MARK) else { return (Vec::new(), false) };
    let mark = mark.to_string_lossy().into_owned();
    let names: Vec<&str> = mark.split(',').filter(|n| ALLOCATOR_ENV.iter().any(|(k, _)| k == n)).collect();
    let in_effect: Vec<String> =
        names.iter().map(|n| format!("{n}={}", std::env::var(n).unwrap_or_default())).collect();
    let mut all = names.clone();
    all.push(ALLOCATOR_ENV_MARK);
    let removed = crate::sys::remove_env_single_threaded(&all);
    (in_effect, removed)
}

/// Adds [`allocator_env`] to `cmd` (a `serve` about to be started), given the `daemon.toml [env]` it also gets.
pub fn apply_allocator_env(cmd: &mut std::process::Command, toml_env: &BTreeMap<String, String>) {
    let set = |k: &str| toml_env.contains_key(k) || std::env::var_os(k).is_some();
    for (k, v) in allocator_env(set) {
        cmd.env(k, v);
    }
}

/// The process environment the daemon depends on (captured once; tests construct it directly).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    /// `$HOME`.
    pub home: String,
    /// `$XDG_CACHE_HOME`.
    pub xdg_cache_home: Option<String>,
    /// `$XDG_RUNTIME_DIR`.
    pub xdg_runtime_dir: Option<String>,
    /// `$GLEISDREIECK_STATE_DIR`.
    pub state_dir_override: Option<String>,
    /// `$GLEISDREIECK_HOST_ID` (tests: injected host ids, §13.1).
    pub host_id_override: Option<String>,
    /// `$GLEISDREIECK_IDLE_EXIT_MS` (tests: idle exit in ms instead of minutes).
    pub idle_exit_ms: Option<u64>,
    /// `$GLEISDREIECK_ENGINE_CHECK_MS` (tests: engine-change check period, default 60 s).
    pub engine_check_ms: Option<u64>,
    /// `$GLEISDREIECK_LAUNCHER` (set by the launcher: the path it was invoked as).
    pub launcher: Option<String>,
    /// `$PATH`.
    pub path: String,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Env {
    /// The current process environment.
    pub fn from_process() -> Env {
        Env {
            home: var("HOME").unwrap_or_default(),
            xdg_cache_home: var("XDG_CACHE_HOME"),
            xdg_runtime_dir: var("XDG_RUNTIME_DIR"),
            state_dir_override: var("GLEISDREIECK_STATE_DIR"),
            host_id_override: var("GLEISDREIECK_HOST_ID"),
            idle_exit_ms: var("GLEISDREIECK_IDLE_EXIT_MS").and_then(|v| v.parse().ok()),
            engine_check_ms: var("GLEISDREIECK_ENGINE_CHECK_MS").and_then(|v| v.parse().ok()),
            launcher: var("GLEISDREIECK_LAUNCHER"),
            path: var("PATH").unwrap_or_default(),
        }
    }

    /// The host id (override, else the machine's).
    pub fn host_id(&self) -> String {
        self.host_id_override.clone().unwrap_or_else(crate::sys::host_id)
    }
}

/// Why a configuration could not be computed (maps to the `ensure` codes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// `$HOME` unset or relative.
    NoHome,
    /// No workspace marker above the project.
    NoWorkspace(String),
    /// The socket path would exceed the bind limit (`limit` = longest `$HOME`).
    PathTooLong {
        /// The socket path.
        socket: String,
        /// Longest `$HOME` that still fits.
        limit: u32,
    },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::NoHome => write!(f, "$HOME is not set to an absolute path"),
            ConfigError::NoWorkspace(p) => {
                write!(f, "no MODULE.bazel, REPO.bazel or WORKSPACE file in {p} or any parent directory")
            }
            ConfigError::PathTooLong { socket, limit } => write!(
                f,
                "the daemon socket path {socket} is longer than {} bytes; use a home directory of at most {limit} characters",
                paths::MAX_SOCKET_PATH
            ),
        }
    }
}

/// The canonical workspace root of `project` (walk up from its canonical form to the first directory with a
/// workspace marker, §3.3 step 1).
pub fn resolve_workspace(project: &Path) -> Result<PathBuf, ConfigError> {
    let shown = project.display().to_string();
    let start = std::fs::canonicalize(project).map_err(|_| ConfigError::NoWorkspace(shown.clone()))?;
    let mut dir = Some(start.as_path());
    while let Some(d) = dir {
        if WORKSPACE_MARKERS.iter().any(|m| d.join(m).is_file()) {
            return Ok(d.to_path_buf());
        }
        dir = d.parent();
    }
    Err(ConfigError::NoWorkspace(shown))
}

/// All paths of one workspace daemon (§3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonPaths {
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// `w12`.
    pub w12: String,
    /// Run directory (`~/.cache/gleisdreieck/run` or `$XDG_RUNTIME_DIR/gleisdreieck`).
    pub run_dir: PathBuf,
    /// The parents of the run directory created/checked 0700 (`~/.cache/gleisdreieck`), outermost first.
    pub private_parents: Vec<PathBuf>,
    /// `run/<w12>.sock`.
    pub socket: PathBuf,
    /// `run/<w12>.lock`.
    pub lock: PathBuf,
    /// `run/<w12>.t`.
    pub temp_bind: PathBuf,
    /// State directory.
    pub state_dir: PathBuf,
    /// `~/.cache/gleisdreieck/daemons.json` (per-user registry).
    pub registry: PathBuf,
    /// `~/.config/gleisdreieck/daemon.toml`.
    pub config_file: PathBuf,
    /// The home directory is on a network file system (F-M8, E-24).
    pub non_local_home: bool,
}

impl DaemonPaths {
    /// Paths for the canonical workspace `workspace` under `env` (`network_home` = [`crate::sys::is_network_fs`] of
    /// `~/.cache`, passed in so tests can force it).
    pub fn compute(env: &Env, workspace: &Path, network_home: bool) -> Result<DaemonPaths, ConfigError> {
        if !env.home.starts_with('/') {
            return Err(ConfigError::NoHome);
        }
        let ws = workspace.to_string_lossy().to_string();
        let w12 = paths::hash12(&ws);
        let home = env.home.trim_end_matches('/');
        let gd_cache = PathBuf::from(format!("{home}/.cache/gleisdreieck"));
        let xdg_run = if network_home && cfg!(target_os = "linux") { env.xdg_runtime_dir.as_deref() } else { None };
        let (run_dir, private_parents, limit) = match xdg_run {
            Some(x) => {
                let r = paths::xdg_run_dir(x);
                let limit = paths::max_run_dir_len()
                    .saturating_sub(x.trim_end_matches('/').len() + 1 + paths::XDG_RUN_SUBDIR.len());
                (PathBuf::from(r), Vec::new(), limit)
            }
            None => (PathBuf::from(paths::run_dir(home)), vec![gd_cache], paths::max_home_len()),
        };
        let socket = run_dir.join(paths::socket_name(&w12));
        let sock_str = socket.to_string_lossy().to_string();
        if !paths::socket_path_fits(&sock_str) {
            return Err(ConfigError::PathTooLong { socket: sock_str, limit: limit as u32 });
        }
        let uid = crate::sys::getuid();
        let state = paths::state_dir(
            &paths::StateDirEnv {
                override_dir: env.state_dir_override.as_deref(),
                xdg_cache_home: env.xdg_cache_home.as_deref(),
                home,
                non_local_uid: network_home.then_some(uid),
            },
            &ws,
        );
        Ok(DaemonPaths {
            workspace: workspace.to_path_buf(),
            lock: run_dir.join(paths::lock_name(&w12)),
            temp_bind: run_dir.join(paths::temp_bind_name(&w12)),
            socket,
            run_dir,
            private_parents,
            w12,
            state_dir: PathBuf::from(state),
            registry: PathBuf::from(paths::registry_path(home)),
            config_file: PathBuf::from(paths::config_path(home)),
            non_local_home: network_home,
        })
    }

    /// The alias socket of a project root string (`run/<p12>.sock`; `None` when it equals the workspace socket).
    pub fn alias_for(&self, project_root: &str) -> Option<PathBuf> {
        let p12 = paths::hash12(project_root);
        (p12 != self.w12).then(|| self.run_dir.join(paths::socket_name(&p12)))
    }

    /// The workspace as a string.
    pub fn workspace_str(&self) -> String {
        self.workspace.to_string_lossy().to_string()
    }

    /// `<state>/<rel>`.
    pub fn state(&self, rel: &str) -> PathBuf {
        self.state_dir.join(rel)
    }

    /// `<state>/log/daemon.log`.
    pub fn log_file(&self) -> PathBuf {
        self.state("log/daemon.log")
    }

    /// `<state>/runs` (run BEP files, §6.6).
    pub fn runs_dir(&self) -> PathBuf {
        self.state("runs")
    }
}

// ------------------------------------------------------------------------------------------------ daemon.toml

/// `~/.config/gleisdreieck/daemon.toml` (optional; never written by the daemon). Unknown keys are ignored.
///
/// ```toml
/// bazel = "/opt/bazel/bin/bazelisk"   # absolute Bazel program (never from the repository or RPC, §8.3)
/// qob_heap_mib = 4096                 # heap of the separate query server
/// disk_budget_gb = 10                 # index + aspect segments + BEP files + qob (S-17)
/// block_cache_mib = 64                # gd-store block cache
/// trust_all_from_cli = false          # background work without an IDE session (§8.5)
/// idle_exit_min = 30                  # default idle exit
/// [env]                               # overrides for Bazel/git children
/// JAVA_HOME = "/opt/jdk"
/// [settings]                          # workspace-level, index-affecting keys (win over every session, §3.8)
/// query_server = "separate"
/// index_external_repos = false
/// large_repo_targets = 100000
/// extra_flags = ["--config=ci"]
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DaemonToml {
    /// Absolute Bazel program.
    pub bazel: Option<String>,
    /// `qob` heap (MiB).
    pub qob_heap_mib: Option<u64>,
    /// Disk budget (GB).
    pub disk_budget_gb: Option<u64>,
    /// Block cache (MiB).
    pub block_cache_mib: Option<u64>,
    /// Background work without a client session.
    pub trust_all_from_cli: bool,
    /// Default idle exit (minutes).
    pub idle_exit_min: Option<u32>,
    /// `[env]` overrides.
    pub env: BTreeMap<String, String>,
    /// `[settings]` workspace-level overrides.
    pub settings: WorkspaceOverrides,
    /// Keys that were ignored (logged).
    pub ignored: Vec<String>,
}

/// Workspace-level settings from `daemon.toml [settings]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceOverrides {
    /// `extra_flags`.
    pub extra_flags: Option<Vec<String>>,
    /// `index_external_repos`.
    pub index_external_repos: Option<bool>,
    /// `query_server`.
    pub query_server: Option<String>,
    /// `large_repo_targets`.
    pub large_repo_targets: Option<u64>,
}

/// A TOML value of the subset `daemon.toml` uses.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TomlValue {
    Str(String),
    Int(i64),
    Bool(bool),
    Strs(Vec<String>),
}

/// Parses a basic or literal string at the start of `s`; returns it and the rest.
fn toml_string(s: &str) -> Result<(String, &str), String> {
    let mut chars = s.char_indices();
    let quote = match chars.next() {
        Some((_, q @ ('"' | '\''))) => q,
        _ => return Err("expected a string".into()),
    };
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Ok((out, s.get(i + 1..).unwrap_or("")));
        }
        if c == '\\' && quote == '"' {
            match chars.next().map(|(_, c)| c) {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(o) => return Err(format!("unsupported escape \\{o}")),
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    Err("unterminated string".into())
}

fn strip_comment(s: &str) -> &str {
    s.trim_start().strip_prefix('#').map_or(s, |_| "")
}

fn toml_value(s: &str) -> Result<TomlValue, String> {
    let s = s.trim();
    if s.starts_with('"') || s.starts_with('\'') {
        let (v, rest) = toml_string(s)?;
        return if strip_comment(rest).trim().is_empty() { Ok(TomlValue::Str(v)) } else { Err("trailing text".into()) };
    }
    if let Some(mut rest) = s.strip_prefix('[') {
        let mut items = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(']') {
                return if strip_comment(after).trim().is_empty() {
                    Ok(TomlValue::Strs(items))
                } else {
                    Err("trailing text".into())
                };
            }
            let (v, r) = toml_string(rest)?;
            items.push(v);
            rest = r.trim_start();
            rest = rest.strip_prefix(',').unwrap_or(rest);
        }
    }
    let word = s.split('#').next().unwrap_or("").trim();
    match word {
        "true" => Ok(TomlValue::Bool(true)),
        "false" => Ok(TomlValue::Bool(false)),
        w => w.replace('_', "").parse().map(TomlValue::Int).map_err(|_| format!("unsupported value {w:?}")),
    }
}

impl DaemonToml {
    /// Parses the subset of TOML the file uses (tables `[env]`, `[settings]`; strings, integers, booleans, string
    /// arrays on one line; comments). Errors name the line.
    pub fn parse(text: &str) -> Result<DaemonToml, String> {
        let mut out = DaemonToml::default();
        let mut table = String::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(t) = line.strip_prefix('[') {
                let name = t.split(']').next().unwrap_or("").trim();
                table = name.to_string();
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                return Err(format!("daemon.toml line {}: expected key = value", n + 1));
            };
            let key = k.trim().trim_matches('"').to_string();
            let val = toml_value(v).map_err(|e| format!("daemon.toml line {}: {e}", n + 1))?;
            out.set(&table, &key, val).map_err(|e| format!("daemon.toml line {}: {e}", n + 1))?;
        }
        Ok(out)
    }

    fn set(&mut self, table: &str, key: &str, v: TomlValue) -> Result<(), String> {
        let int = |v: &TomlValue| match v {
            TomlValue::Int(i) if *i >= 0 => Ok(*i as u64),
            _ => Err(format!("{key} must be a non-negative integer")),
        };
        let boolean = |v: &TomlValue| match v {
            TomlValue::Bool(b) => Ok(*b),
            _ => Err(format!("{key} must be true or false")),
        };
        let string = |v: TomlValue| match v {
            TomlValue::Str(s) => Ok(s),
            _ => Err(format!("{key} must be a string")),
        };
        match (table, key) {
            ("", "bazel") => {
                let s = string(v)?;
                if !s.starts_with('/') {
                    return Err("bazel must be an absolute path".into());
                }
                self.bazel = Some(s);
            }
            ("", "qob_heap_mib") => self.qob_heap_mib = Some(int(&v)?),
            ("", "disk_budget_gb") => self.disk_budget_gb = Some(int(&v)?),
            ("", "block_cache_mib") => self.block_cache_mib = Some(int(&v)?),
            ("", "trust_all_from_cli") => self.trust_all_from_cli = boolean(&v)?,
            ("", "idle_exit_min") => self.idle_exit_min = Some(int(&v)?.min(u32::MAX as u64) as u32),
            ("env", k) => {
                self.env.insert(k.to_string(), string(v)?);
            }
            ("settings", "extra_flags") => match v {
                TomlValue::Strs(s) => self.settings.extra_flags = Some(s),
                _ => return Err("extra_flags must be an array of strings".into()),
            },
            ("settings", "index_external_repos") => self.settings.index_external_repos = Some(boolean(&v)?),
            ("settings", "query_server") => self.settings.query_server = Some(string(v)?),
            ("settings", "large_repo_targets") => self.settings.large_repo_targets = Some(int(&v)?),
            (t, k) => self.ignored.push(if t.is_empty() { k.to_string() } else { format!("{t}.{k}") }),
        }
        Ok(())
    }

    /// Reads the file; a missing file is the default configuration.
    pub fn load(path: &Path) -> Result<DaemonToml, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => DaemonToml::parse(&t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DaemonToml::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Disk budget in bytes (default 10 GB).
    pub fn disk_budget_bytes(&self) -> u64 {
        self.disk_budget_gb.unwrap_or(10).saturating_mul(1_000_000_000)
    }
}

// ------------------------------------------------------------------------------------------------ settings

/// `bazelProgram`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BazelProgramSetting {
    /// `bazelisk` if on `PATH`, else `bazel`.
    #[default]
    Auto,
    /// `bazel`.
    Bazel,
    /// `bazelisk`.
    Bazelisk,
}

/// `queryServer` (§5.3.6; §16.6: `main` by default, `separate` opt-in).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueryServer {
    /// T1 on the main output base.
    #[default]
    Main,
    /// T1 on the separate query output base `qob`.
    Separate,
}

/// `allowBazelShutdown` (§5.3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AllowBazelShutdown {
    /// Ask with a notification (default).
    #[default]
    Ask,
    /// Restart when no P0/P1 job waits and the lock is free.
    Always,
    /// Never.
    Never,
}

/// `analysisOnOpen` (§5.4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnalysisOnOpen {
    /// Analyse opened out-of-scope files automatically when cheap.
    #[default]
    Auto,
    /// Always.
    Always,
    /// Ask first.
    Ask,
    /// Never.
    Never,
}

/// Default `largeRepoTargets` (§16.6 item 10).
pub const DEFAULT_LARGE_REPO_TARGETS: u64 = 100_000;

/// Workspace-level, index-affecting settings (§3.8, E-26): `daemon.toml` wins, else the first session that opened
/// the workspace; later sessions with different values get one `Notify` and are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceSettings {
    /// `extra_flags` (as far as they feed `query_flags_hash`).
    pub extra_flags: Vec<String>,
    /// `indexExternalRepos`.
    pub index_external_repos: bool,
    /// `queryServer`.
    pub query_server: QueryServer,
    /// `largeRepoTargets` (applied to the analysis closure).
    pub large_repo_targets: u64,
}

fn query_server(s: &str) -> QueryServer {
    if s.eq_ignore_ascii_case("separate") { QueryServer::Separate } else { QueryServer::Main }
}

impl WorkspaceSettings {
    /// The workspace-level part of a root's settings.
    pub fn from_wire(w: &WireSettings) -> WorkspaceSettings {
        WorkspaceSettings {
            extra_flags: w.extra_flags.clone(),
            index_external_repos: w.index_external_repos,
            query_server: query_server(&w.query_server),
            large_repo_targets: if w.large_repo_targets == 0 {
                DEFAULT_LARGE_REPO_TARGETS
            } else {
                w.large_repo_targets
            },
        }
    }

    /// With the `daemon.toml [settings]` overrides applied.
    pub fn with_overrides(mut self, o: &WorkspaceOverrides) -> WorkspaceSettings {
        if let Some(f) = &o.extra_flags {
            self.extra_flags = f.clone();
        }
        if let Some(v) = o.index_external_repos {
            self.index_external_repos = v;
        }
        if let Some(q) = &o.query_server {
            self.query_server = query_server(q);
        }
        if let Some(n) = o.large_repo_targets {
            self.large_repo_targets = n;
        }
        self
    }

    /// Setting keys (plugin names) whose values differ.
    pub fn differing_keys(&self, other: &WorkspaceSettings) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.extra_flags != other.extra_flags {
            out.push("extraBazelFlags");
        }
        if self.index_external_repos != other.index_external_repos {
            out.push("indexExternalRepos");
        }
        if self.query_server != other.query_server {
            out.push("queryServer");
        }
        if self.large_repo_targets != other.large_repo_targets {
            out.push("largeRepoTargets");
        }
        out
    }

    /// A short description of the values (for the conflict notification).
    pub fn describe(&self, keys: &[&str]) -> String {
        keys.iter()
            .map(|k| match *k {
                "extraBazelFlags" => format!("extraBazelFlags = {:?}", self.extra_flags),
                "indexExternalRepos" => format!("indexExternalRepos = {}", self.index_external_repos),
                "queryServer" => format!(
                    "queryServer = {}",
                    if self.query_server == QueryServer::Separate { "separate" } else { "main" }
                ),
                _ => format!("largeRepoTargets = {}", self.large_repo_targets),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Per-root settings of the daemon (typed view of [`WireSettings`]; the wire value is kept for the engine).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DaemonSettings {
    /// The wire settings as sent.
    pub wire: WireSettings,
    /// `bazelProgram`.
    pub bazel_program: BazelProgramSetting,
    /// `allowBazelShutdown`.
    pub allow_bazel_shutdown: AllowBazelShutdown,
    /// `analysisOnOpen`.
    pub analysis_on_open: AnalysisOnOpen,
    /// The root's view of the workspace-level keys (the daemon uses [`WorkspaceSettings`] of the workspace).
    pub workspace: WorkspaceSettings,
}

impl From<&WireSettings> for DaemonSettings {
    fn from(w: &WireSettings) -> Self {
        let lower = |s: &str| s.to_ascii_lowercase();
        DaemonSettings {
            wire: w.clone(),
            bazel_program: match lower(&w.bazel_program).as_str() {
                "bazel" => BazelProgramSetting::Bazel,
                "bazelisk" => BazelProgramSetting::Bazelisk,
                _ => BazelProgramSetting::Auto,
            },
            allow_bazel_shutdown: match lower(&w.allow_bazel_shutdown).as_str() {
                "always" => AllowBazelShutdown::Always,
                "never" => AllowBazelShutdown::Never,
                _ => AllowBazelShutdown::Ask,
            },
            analysis_on_open: match lower(&w.analysis_on_open).as_str() {
                "always" => AnalysisOnOpen::Always,
                "ask" => AnalysisOnOpen::Ask,
                "never" => AnalysisOnOpen::Never,
                _ => AnalysisOnOpen::Auto,
            },
            workspace: WorkspaceSettings::from_wire(w),
        }
    }
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &str) -> Env {
        Env { home: home.into(), ..Default::default() }
    }

    #[test]
    fn workspace_resolution() {
        let d = std::env::temp_dir().join(format!("gdd-cfg-{}", std::process::id()));
        std::fs::create_dir_all(d.join("ws/a/b")).unwrap();
        std::fs::write(d.join("ws/MODULE.bazel"), "").unwrap();
        let ws = std::fs::canonicalize(d.join("ws")).unwrap();
        assert_eq!(resolve_workspace(&d.join("ws/a/b")).unwrap(), ws);
        assert_eq!(resolve_workspace(&d.join("ws")).unwrap(), ws);
        // A directory named like a marker does not count.
        std::fs::create_dir_all(d.join("other/WORKSPACE")).unwrap();
        assert!(matches!(resolve_workspace(&d.join("other")), Err(ConfigError::NoWorkspace(_))));
        assert!(matches!(resolve_workspace(&d.join("missing")), Err(ConfigError::NoWorkspace(_))));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn paths_and_limits() {
        let ws = Path::new("/src/mono");
        let p = DaemonPaths::compute(&env("/home/u"), ws, false).unwrap();
        let w12 = paths::hash12("/src/mono");
        assert_eq!(p.socket, PathBuf::from(format!("/home/u/.cache/gleisdreieck/run/{w12}.sock")));
        assert_eq!(p.lock, PathBuf::from(format!("/home/u/.cache/gleisdreieck/run/{w12}.lock")));
        assert_eq!(p.temp_bind, PathBuf::from(format!("/home/u/.cache/gleisdreieck/run/{w12}.t")));
        assert_eq!(p.private_parents, vec![PathBuf::from("/home/u/.cache/gleisdreieck")]);
        assert!(p.state_dir.starts_with("/home/u/.cache/gleisdreieck/ws/"));
        assert_eq!(p.alias_for("/src/mono"), None);
        assert_eq!(p.alias_for("/src/mono/sub").unwrap().parent().unwrap(), p.run_dir);
        // 54 characters of $HOME fit, 55 do not (§3.2).
        let h54 = format!("/{}", "h".repeat(53));
        assert!(DaemonPaths::compute(&env(&h54), ws, false).is_ok());
        let h55 = format!("/{}", "h".repeat(54));
        assert_eq!(
            DaemonPaths::compute(&env(&h55), ws, false).unwrap_err(),
            ConfigError::PathTooLong { socket: format!("{h55}/.cache/gleisdreieck/run/{w12}.sock"), limit: 54 }
        );
        assert_eq!(DaemonPaths::compute(&env(""), ws, false).unwrap_err(), ConfigError::NoHome);
        // Non-local home: state in /var/tmp; the run dir moves only on Linux with $XDG_RUNTIME_DIR.
        let mut e = env("/home/u");
        e.xdg_runtime_dir = Some("/run/user/1000".into());
        let p = DaemonPaths::compute(&e, ws, true).unwrap();
        assert!(p.state_dir.starts_with(format!("/var/tmp/gleisdreieck-{}", crate::sys::getuid())));
        if cfg!(target_os = "linux") {
            assert_eq!(p.run_dir, PathBuf::from("/run/user/1000/gleisdreieck"));
        } else {
            assert_eq!(p.run_dir, PathBuf::from("/home/u/.cache/gleisdreieck/run"));
        }
        e.state_dir_override = Some("/s".into());
        assert_eq!(DaemonPaths::compute(&e, ws, false).unwrap().state_dir, PathBuf::from("/s"));
    }

    #[test]
    fn daemon_toml() {
        let t = DaemonToml::parse(
            r#"
# comment
bazel = "/opt/bin/bazelisk"   # trailing comment
qob_heap_mib = 4_096
trust_all_from_cli = true
future_key = 1
[env]
JAVA_HOME = '/opt/jdk'
"QUOTED" = "a\"b"
[settings]
extra_flags = ["--config=ci", '--x=y', ]
query_server = "separate"
large_repo_targets = 5
index_external_repos = true
"#,
        )
        .unwrap();
        assert_eq!(t.bazel.as_deref(), Some("/opt/bin/bazelisk"));
        assert_eq!(t.qob_heap_mib, Some(4096));
        assert!(t.trust_all_from_cli);
        assert_eq!(t.env.get("JAVA_HOME").map(String::as_str), Some("/opt/jdk"));
        assert_eq!(t.env.get("QUOTED").map(String::as_str), Some("a\"b"));
        assert_eq!(t.settings.extra_flags, Some(vec!["--config=ci".to_string(), "--x=y".to_string()]));
        assert_eq!(t.ignored, vec!["future_key".to_string()]);
        assert_eq!(t.disk_budget_bytes(), 10_000_000_000);
        assert!(DaemonToml::parse("bazel = \"bazel\"").unwrap_err().contains("absolute"));
        assert!(DaemonToml::parse("qob_heap_mib = -1").is_err());
        assert!(DaemonToml::parse("nonsense").is_err());
        assert!(DaemonToml::parse("a = \"unterminated").is_err());
        assert_eq!(DaemonToml::load(Path::new("/nonexistent/daemon.toml")).unwrap(), DaemonToml::default());
        let ws = WorkspaceSettings::from_wire(&WireSettings::default()).with_overrides(&t.settings);
        assert_eq!(ws.query_server, QueryServer::Separate);
        assert_eq!(ws.large_repo_targets, 5);
        assert!(ws.index_external_repos);
    }

    #[test]
    fn settings_conversion_and_conflicts() {
        let w = WireSettings {
            bazel_program: "bazelisk".into(),
            allow_bazel_shutdown: "never".into(),
            analysis_on_open: "always".into(),
            query_server: "auto".into(),
            ..Default::default()
        };
        let s = DaemonSettings::from(&w);
        assert_eq!(s.bazel_program, BazelProgramSetting::Bazelisk);
        assert_eq!(s.allow_bazel_shutdown, AllowBazelShutdown::Never);
        assert_eq!(s.analysis_on_open, AnalysisOnOpen::Always);
        // §16.6: qob is opt-in, `auto` means main.
        assert_eq!(s.workspace.query_server, QueryServer::Main);
        assert_eq!(s.workspace.large_repo_targets, DEFAULT_LARGE_REPO_TARGETS);
        assert_eq!(DaemonSettings::from(&WireSettings::default()).allow_bazel_shutdown, AllowBazelShutdown::Ask);
        let mut w2 = w.clone();
        w2.query_server = "separate".into();
        w2.extra_flags = vec!["--config=x".into()];
        let a = WorkspaceSettings::from_wire(&w);
        let b = WorkspaceSettings::from_wire(&w2);
        let keys = a.differing_keys(&b);
        assert_eq!(keys, vec!["extraBazelFlags", "queryServer"]);
        assert_eq!(a.describe(&keys), "extraBazelFlags = [], queryServer = main");
        assert!(a.differing_keys(&a).is_empty());
    }

    #[test]
    fn allocator_env_respects_the_user_and_names_what_it_adds() {
        let added = allocator_env(|_| false);
        if ALLOCATOR_ENV.is_empty() {
            assert!(added.is_empty());
            return;
        }
        // Every default, then the marker naming them.
        assert_eq!(added.len(), ALLOCATOR_ENV.len() + 1);
        for ((k, v), (dk, dv)) in added.iter().zip(ALLOCATOR_ENV) {
            assert_eq!((k.as_str(), v.as_str()), (*dk, *dv));
        }
        let names: Vec<&str> = ALLOCATOR_ENV.iter().map(|(k, _)| *k).collect();
        assert_eq!(added.last(), Some(&(ALLOCATOR_ENV_MARK.to_string(), names.join(","))));
        // A variable the user set (environment or daemon.toml [env]) is left alone; nothing set → no marker.
        assert!(allocator_env(|_| true).is_empty());
        let first = names[0];
        assert!(allocator_env(|k| k == first).iter().all(|(k, v)| k != first && !v.split(',').any(|n| n == first)));
        // ensure: daemon.toml [env] wins over the default.
        let mut cmd = std::process::Command::new("true");
        let toml: BTreeMap<String, String> = [(first.to_string(), "0".to_string())].into();
        apply_allocator_env(&mut cmd, &toml);
        assert!(cmd.get_envs().all(|(k, _)| k != first));
        let mut cmd = std::process::Command::new("true");
        apply_allocator_env(&mut cmd, &BTreeMap::new());
        let set: Vec<_> = cmd.get_envs().map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))).collect();
        if std::env::var_os(first).is_none() {
            assert!(set.iter().any(|(k, v)| k == first && v.is_some()), "{set:?}");
            assert!(set.iter().any(|(k, _)| k == ALLOCATOR_ENV_MARK), "{set:?}");
        }
    }

    #[test]
    fn strip_allocator_env_without_a_marker_is_a_no_op() {
        // The test process never has the marker (and has many threads, so nothing could be removed anyway).
        if std::env::var_os(ALLOCATOR_ENV_MARK).is_none() {
            assert_eq!(strip_allocator_env(), (Vec::new(), false));
        }
    }
}
