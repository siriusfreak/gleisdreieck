//! Shared setup of the Bazel-driving commands (`sync`, `build`, `runconfigs`, `record`): workspace resolution, the D11
//! version guard, the [`StdHostIo`] with its state dir, the engine and the output normaliser.

use crate::args::Args;
use crate::driver::{self, Drive, Driven};
use crate::normalise::{self, Normaliser};
use gd_engine::persist::{self, Meta};
use gd_engine::{Effect, Engine, Request, Settings};
use gd_hostio_std::{StdHostIo, StdLimits};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Flags every Bazel-driving command accepts.
pub const COMMON_VALUES: &[&str] =
    &["state", "bazel-bin", "startup", "grant", "revoke", "timeout", "info-source", "setting", "cancel-after"];
/// Switches every Bazel-driving command accepts.
pub const COMMON_SWITCHES: &[&str] = &["verbose", "any-bazel", "untrusted"];

/// Default executable for program `bazel`: `$GD_BAZEL`, else `bazel` from `PATH`.
pub fn default_bazel() -> String {
    std::env::var("GD_BAZEL").ok().filter(|b| !b.is_empty()).unwrap_or_else(|| "bazel".to_string())
}

/// The Bazel version bazelisk will run in `ws`: `USE_BAZEL_VERSION`, else `.bazelversion` (first line).
pub fn pinned_version(ws: &Path) -> Option<String> {
    if let Ok(v) = std::env::var("USE_BAZEL_VERSION")
        && !v.trim().is_empty()
    {
        return Some(v.trim().to_string());
    }
    let text = std::fs::read_to_string(ws.join(".bazelversion")).ok()?;
    text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string)
}

/// D11: e2e and recording never run Bazel < 7 (the locally cached 6.1.0 in particular). `Err` explains why.
pub fn guard_version(version: Option<&str>) -> Result<(), String> {
    let Some(v) = version else {
        return Err("no Bazel version pinned (.bazelversion or USE_BAZEL_VERSION); pass --any-bazel to allow".into());
    };
    let major = v.split('.').next().and_then(|m| m.parse::<u32>().ok());
    match major {
        Some(m) if m >= 7 => Ok(()),
        Some(_) => Err(format!("Bazel {v} is not supported (D11: 7.5+, 8.2+, 9.x); refusing to run it")),
        None => Err(format!("cannot tell the Bazel major version of '{v}'; pass --any-bazel to allow")),
    }
}

/// Settings from `--info-source` and `--setting key=value` (the §3.9 `settings.schema.json` keys; the short forms
/// `program`, `writeEclipse`, `writePyright` and `fileNotes` are accepted too).
pub fn settings_from(a: &Args) -> Result<Settings, String> {
    let mut s = Settings::default();
    if let Some(v) = a.value("info-source") {
        if !matches!(v, "auto" | "outputBase" | "query") {
            return Err(format!("--info-source: expected auto|outputBase|query, got {v}"));
        }
        s.info_source = v.to_string();
    }
    for kv in a.all("setting") {
        let (k, v) = kv.split_once('=').ok_or_else(|| format!("--setting {kv}: expected key=value"))?;
        let bool_of = |v: &str| match v {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!("--setting {k}: expected true|false, got {v}")),
        };
        match k {
            "bazelProgram" | "program" => s.program = v.to_string(),
            "syncOnOpen" => s.sync_on_open = v.to_string(),
            "infoSource" => s.info_source = v.to_string(),
            "buildOnSync" => s.build_on_sync = bool_of(v)?,
            "autoSync" => s.auto_sync = v.to_string(),
            "writeEclipseFiles" | "writeEclipse" => s.write_eclipse = bool_of(v)?,
            "writePyrightConfig" | "writePyright" => s.write_pyright = bool_of(v)?,
            "testOutput" => s.test_output = v.to_string(),
            "extraBazelFlags" => s.extra_flags = v.split_whitespace().map(str::to_string).collect(),
            "javaDebugPort" => s.java_debug_port = v.parse().map_err(|_| format!("--setting {k}: not a port"))?,
            "maxRunConfigurations" => {
                s.max_run_configs = v.parse().map_err(|_| format!("--setting {k}: not a number"))?;
            }
            "projectViewFile" => s.project_view_file = v.to_string(),
            "unsyncedFileNotes" | "fileNotes" => s.file_notes = bool_of(v)?,
            _ => return Err(format!("--setting: unknown key {k}")),
        }
    }
    Ok(s)
}

/// One `gd-cli` run against one workspace.
#[derive(Debug)]
pub struct Session {
    /// Canonical workspace root (the project root).
    pub root: String,
    /// State dir (data dir + storage file).
    pub state: PathBuf,
    /// The host.
    pub io: StdHostIo,
    /// The engine.
    pub engine: Engine,
    /// Settings of every call.
    pub settings: Settings,
    /// Loop options.
    pub drive: Drive,
}

impl Session {
    /// Resolves `ws`, checks the pinned version (unless `--any-bazel`), prepares the state dir (`--state`, else
    /// `default_state`) and the host from the common flags.
    pub fn open(ws: &str, a: &Args, default_state: &Path, settings: Settings) -> Result<Self, String> {
        let root_path = std::fs::canonicalize(ws).map_err(|e| format!("{ws}: {e}"))?;
        if !root_path.is_dir() {
            return Err(format!("{ws}: not a directory"));
        }
        if !a.has("any-bazel") {
            guard_version(pinned_version(&root_path).as_deref())?;
        }
        let root = root_path.to_string_lossy().into_owned();
        let state = a.value("state").map(PathBuf::from).unwrap_or_else(|| default_state.to_path_buf());
        std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
        let state = std::fs::canonicalize(&state).map_err(|e| format!("{}: {e}", state.display()))?;
        let mut io = StdHostIo::with_limits(&state, StdLimits::host())?;
        let bazel = a.value("bazel-bin").map(str::to_string).unwrap_or_else(default_bazel);
        io.set_program("bazel", &bazel);
        io.set_program("bazelisk", &bazel);
        io.set_startup(a.all("startup"));
        for g in a.all("grant") {
            io.grant(&g);
        }
        for r in a.all("revoke") {
            io.revoke(&r);
        }
        io.set_trusted(!a.has("untrusted"));
        let drive = Drive {
            timeout: a.millis("timeout")?.map(Duration::from_millis).or(Some(Duration::from_secs(1800))),
            cancel_after: a.millis("cancel-after")?.map(Duration::from_millis),
            verbose: a.has("verbose"),
        };
        Ok(Self { root, state, io, engine: Engine::new(), settings, drive })
    }

    /// `open_project` (detection, status, the automatic syncs of `syncOnOpen`) and the loop until idle.
    pub fn open_project(&mut self) -> Driven {
        let t = self.engine.open_project(&mut self.io, &self.root, &self.settings);
        driver::drive(&mut self.engine, &mut self.io, &self.root, &self.settings, t, &self.drive)
    }

    /// Submits `r` and loops until idle.
    pub fn run(&mut self, r: Request) -> Result<Driven, String> {
        let (_, t) = self.engine.submit(&mut self.io, &self.root, &self.settings, r)?;
        Ok(driver::drive(&mut self.engine, &mut self.io, &self.root, &self.settings, t, &self.drive))
    }

    /// Ends the session: checks the engine's handle discipline (every handle released after its exit, §2.4.13), prints
    /// host statistics with `--verbose`, then kills and releases anything left. `false` = handles were leaked.
    pub fn finish(&mut self) -> bool {
        let live = self.io.live_handles();
        if self.drive.verbose {
            eprintln!(
                "gd-cli: {} processes spawned, {} bytes dropped by tail mode, capabilities: {}",
                self.io.spawned().len(),
                self.io.dropped_bytes(),
                self.io.capabilities().join(" ")
            );
        }
        if live > 0 && !self.engine.busy(&self.root) {
            eprintln!("gd-cli: {live} process handle(s) not released by the engine");
        }
        self.io.shutdown();
        live == 0 || self.engine.busy(&self.root)
    }

    /// Root hash (`persist::root_hash`).
    pub fn h(&self) -> String {
        persist::root_hash(&self.root)
    }

    /// The stored meta record.
    pub fn meta(&mut self) -> Option<Meta> {
        Meta::load(&mut self.io, &self.root)
    }

    /// A data-dir file.
    pub fn data(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.io.data_path().join(name)).ok()
    }

    /// The normaliser for this session's outputs: workspace, data and state dirs, the Bazel output dirs of the last
    /// `bazel info`, `$HOME`, the macOS user dir, root hash, plugin version, host and user name, durations.
    pub fn normaliser(&self) -> Normaliser {
        let mut n = Normaliser::new();
        n.path(&self.root, "$WORKSPACE");
        n.path(&self.io.data_path().to_string_lossy(), "$DATA");
        n.path(&self.state.to_string_lossy(), "$STATE");
        if let Some(info) = self.engine.project(&self.root).and_then(|p| p.info.as_ref()) {
            n.path(&info.execution_root, "$EXEC_ROOT");
            n.path(&info.output_base, "$OUTPUT_BASE");
            if let Some(our) = gd_engine::gd_core::paths::parent(&info.output_base) {
                n.path(our, "$OUTPUT_USER_ROOT");
            }
        }
        if let Ok(home) = std::env::var("HOME")
            && home.len() > 1
        {
            n.path(&home, "$HOME");
        }
        if let Some(d) = normalise::darwin_user_dir() {
            n.path(&d, "$DARWIN_USER_DIR");
        }
        n.literal(&self.h(), "<h>");
        n.literal(&format!("gleisdreieck:{}", env!("CARGO_PKG_VERSION")), "gleisdreieck:<V>");
        for host in normalise::host_names() {
            n.word(&host, "gd-host");
        }
        if let Some(u) = normalise::user_name() {
            n.word(&u, "gd-user");
        }
        n.durations(true);
        n
    }
}

/// Serialises effects as JSONL through `n`.
pub fn effects_jsonl(effects: &[Effect], n: &Normaliser) -> String {
    let mut out = String::new();
    for e in effects {
        let line = serde_json::to_string(e).unwrap_or_default();
        out.push_str(&n.apply(&line));
        out.push('\n');
    }
    out
}

/// Writes `text` to `dir/rel`, creating directories.
pub fn write_out(dir: &Path, rel: &str, text: &str) -> Result<(), String> {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))
}

/// Pretty-prints JSON text (unchanged when it does not parse).
pub fn pretty_json(text: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(v) => {
            let mut s = serde_json::to_string_pretty(&v).unwrap_or_else(|_| text.to_string());
            s.push('\n');
            s
        }
        Err(_) => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Spec;

    #[test]
    fn version_guard() {
        assert!(guard_version(Some("8.2.0")).is_ok());
        assert!(guard_version(Some("7.5.0")).is_ok());
        assert!(guard_version(Some("9.3.3")).is_ok());
        assert!(guard_version(Some("6.1.0")).unwrap_err().contains("D11"));
        assert!(guard_version(None).is_err());
        assert!(guard_version(Some("latest")).is_err());
    }

    #[test]
    fn settings_flags() {
        let spec = Spec { values: COMMON_VALUES, switches: COMMON_SWITCHES };
        let argv: Vec<String> =
            ["--info-source", "query", "--setting", "writePyright=false", "--setting", "maxRunConfigurations=7"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        let s = settings_from(&Args::parse(&argv, &spec).unwrap()).unwrap();
        assert_eq!((s.info_source.as_str(), s.write_pyright, s.max_run_configs), ("query", false, 7));
        let bad: Vec<String> = ["--info-source", "aquery"].iter().map(|s| s.to_string()).collect();
        assert!(settings_from(&Args::parse(&bad, &spec).unwrap()).is_err());
        let schema: Vec<String> = [
            "--setting",
            "writeEclipseFiles=false",
            "--setting",
            "writePyrightConfig=false",
            "--setting",
            "unsyncedFileNotes=false",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let s = settings_from(&Args::parse(&schema, &spec).unwrap()).unwrap();
        assert_eq!((s.write_eclipse, s.write_pyright, s.file_notes), (false, false, false), "§3.9 key names");
        let bad: Vec<String> = ["--setting", "nope=1"].iter().map(|s| s.to_string()).collect();
        assert!(settings_from(&Args::parse(&bad, &spec).unwrap()).is_err());
    }

    #[test]
    fn pinned_version_reads_bazelversion() {
        let d = std::env::temp_dir().join(format!("gd-cli-pin-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".bazelversion"), "\n8.2.0\n").unwrap();
        if std::env::var("USE_BAZEL_VERSION").is_err() {
            assert_eq!(pinned_version(&d).as_deref(), Some("8.2.0"));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pretty_json_keeps_invalid_text() {
        assert_eq!(pretty_json("{\"a\":1}"), "{\n  \"a\": 1\n}\n");
        assert_eq!(pretty_json("nope"), "nope");
    }
}
