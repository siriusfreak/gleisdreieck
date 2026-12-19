//! `gleisdreieckd self-update --to <version> [--check] [--allow-downgrade]` (0.2.2; docs/DESIGN-v3-daemon.md
//! "Self-update"). A **stable CLI subcommand**, not part of the 0.x protocol, so that every later engine keeps it: the
//! plugin runs it through the approved, hash-pinned launcher (`process:gleisdreieck-daemon`, launcher-v1 unchanged)
//! when the daemon is older than the plugin.
//!
//! Trust chain: the plugin chooses only the **version**. The engine downloads from the fixed base
//! [`RELEASE_BASE`]`/daemon-v<V>/` with the system `curl --proto =https --tlsv1.2` (proxy variables honoured, no TLS
//! code in the daemon): the tarball of its own triple, `SHA256SUMS` and `SHA256SUMS.sig`. `SHA256SUMS.sig` must be an
//! Ed25519 signature (minisign format, `scripts/sign-sums.sh`) by the release key whose public half is compiled in
//! ([`PUBLIC_KEY`], `packaging/daemon-release-key.pub`); the tarball's SHA-256 must be the one `SHA256SUMS` lists. So
//! a plugin (or anyone who can run the launcher) cannot make the engine install anything but a release signed by the
//! project's key.
//!
//! What it changes: only an install it owns — the launcher and the engine side by side in one directory (install.sh's
//! `~/.local/bin` or its `--bin-dir`), the directory owned by the user and not group/world-writable (the launcher's
//! rule). Homebrew and cargo installs are never touched (`managed_by` + the exact command). It replaces `gleisdreieckd`
//! (and gleisdreieck's `gopackagesdriver` shim) atomically — a temporary file in the same directory, fsync, rename —
//! and never the launcher: when the release's launcher differs from the installed one it stops with
//! `launcher_mismatch` ("re-run install.sh"). Downgrades are refused unless `--allow-downgrade` (a human at a terminal;
//! the plugin never passes it). Running daemons switch to the new engine at their next idle point (the engine-change
//! re-exec of [`super::upgrade`]); a running sync is not interrupted.
//!
//! Output: one JSON line `{"ok","status","from","to","managed_by","message","command"}`; exit 0 when `ok`, else 3.
//! A line also goes to `~/.cache/gleisdreieck/self-update.log`.

use crate::config::{self, Env};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The only download base of release builds.
pub const RELEASE_BASE: &str = "https://github.com/siriusfreak/gleisdreieck/releases/download";
/// The daemon release public key (minisign format).
pub const PUBLIC_KEY: &str = include_str!("../../../../packaging/daemon-release-key.pub");
/// The launcher's file name.
pub const LAUNCHER_NAME: &str = "gleisdreieck-daemon";
/// The engine's file name.
pub const ENGINE_NAME: &str = "gleisdreieckd";
/// The Homebrew command.
pub const BREW_COMMAND: &str = "brew upgrade siriusfreak/tap/gleisdreieck-daemon";
/// Longest time one download may take.
const DOWNLOAD_SECS: u64 = 600;

/// The release triple of this build.
pub const TRIPLE: &str = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "aarch64-apple-darwin"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "x86_64-apple-darwin"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "x86_64-unknown-linux-gnu"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "aarch64-unknown-linux-gnu"
} else {
    "unsupported"
};

/// `self-update` arguments.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Args {
    /// Target version (`0.2.2`; a leading `v`/`daemon-v` is accepted).
    pub to: String,
    /// Report only (`update_available`, `up_to_date`, `managed`, …); nothing is downloaded.
    pub check: bool,
    /// Allow a lower version (CLI only).
    pub allow_downgrade: bool,
}

/// The result line.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct Outcome {
    /// Success.
    pub ok: bool,
    /// `updated` | `up_to_date` | `update_available` | `managed` | `downgrade_refused` | `launcher_mismatch` |
    /// `unsafe_dir` | `unsupported_layout` | `bad_version` | `download_failed` | `verify_failed` | `install_failed`.
    pub status: String,
    /// Running engine version.
    pub from: String,
    /// Requested version.
    pub to: String,
    /// `local` | `homebrew` | `cargo` | `unknown`.
    pub managed_by: String,
    /// Human-readable text.
    pub message: String,
    /// The command to run instead (Homebrew, cargo, install.sh), when the engine does not update itself.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
}

impl Outcome {
    fn new(ok: bool, status: &str, from: &str, to: &str, managed_by: &str, message: impl Into<String>) -> Outcome {
        Outcome {
            ok,
            status: status.into(),
            from: from.into(),
            to: to.into(),
            managed_by: managed_by.into(),
            message: message.into(),
            command: String::new(),
        }
    }

    fn with_command(mut self, c: impl Into<String>) -> Outcome {
        self.command = c.into();
        self
    }

    /// The JSON line.
    pub fn line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{\"ok\":false}".into())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Versions

/// A release version `major.minor.patch[-pre]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Numbers.
    pub nums: [u64; 3],
    /// Pre-release (sorts before the release).
    pub pre: Option<String>,
}

impl Version {
    /// Parses `0.2.2`, `v0.2.2`, `daemon-v0.2.2`, `0.3.0-rc.1`.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches("daemon-").trim_start_matches('v');
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some(_) => return None,
            None => (s, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        let [a, b, c] = parts.as_slice() else { return None };
        let num = |p: &str| -> Option<u64> {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 9 {
                return None;
            }
            p.parse().ok()
        };
        let nums = [num(a)?, num(b)?, num(c)?];
        if pre.as_deref().is_some_and(|p| !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')) {
            return None;
        }
        Some(Version { nums, pre })
    }

    /// The canonical text.
    pub fn text(&self) -> String {
        let [a, b, c] = self.nums;
        match &self.pre {
            Some(p) => format!("{a}.{b}.{c}-{p}"),
            None => format!("{a}.{b}.{c}"),
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.nums.cmp(&o.nums).then_with(|| match (&self.pre, &o.pre) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => a.cmp(b),
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Layout

/// How this engine was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// Launcher and engine side by side in `dir` (install.sh): the engine updates itself.
    Local {
        /// The install directory.
        dir: PathBuf,
        /// The launcher.
        launcher: PathBuf,
    },
    /// A Homebrew keg.
    Homebrew,
    /// `cargo install`.
    Cargo,
    /// Anything else (reason).
    Unknown(String),
}

impl Layout {
    /// `managed_by`.
    pub fn name(&self) -> &'static str {
        match self {
            Layout::Local { .. } => "local",
            Layout::Homebrew => "homebrew",
            Layout::Cargo => "cargo",
            Layout::Unknown(_) => "unknown",
        }
    }
}

/// The layout of an engine at `engine` (canonical) started by the launcher `launcher` (as invoked; canonicalised
/// here) for the user `env`.
pub fn layout(engine: &Path, launcher: Option<&Path>, env: &Env) -> Layout {
    let e = engine.to_string_lossy();
    let brew_prefixes = ["/opt/homebrew/", "/usr/local/Cellar/", "/home/linuxbrew/.linuxbrew/"];
    if e.contains("/Cellar/") || brew_prefixes.iter().any(|p| e.starts_with(p)) {
        return Layout::Homebrew;
    }
    let cargo_home = std::env::var("CARGO_HOME").ok().filter(|c| !c.is_empty());
    let cargo_bins: Vec<String> = cargo_home
        .into_iter()
        .map(|c| format!("{}/bin/", c.trim_end_matches('/')))
        .chain((!env.home.is_empty()).then(|| format!("{}/.cargo/bin/", env.home.trim_end_matches('/'))))
        .collect();
    if cargo_bins.iter().any(|b| e.starts_with(b.as_str())) {
        return Layout::Cargo;
    }
    let Some(dir) = engine.parent() else { return Layout::Unknown("the engine has no directory".into()) };
    let launcher = match launcher.map(|l| std::fs::canonicalize(l).unwrap_or_else(|_| l.to_path_buf())) {
        Some(l) => l,
        None => dir.join(LAUNCHER_NAME),
    };
    let l = launcher.to_string_lossy();
    if l.contains("/Cellar/") || brew_prefixes.iter().any(|p| l.starts_with(p)) {
        return Layout::Homebrew;
    }
    if launcher.parent() != Some(dir) || !launcher.is_file() {
        return Layout::Unknown(format!(
            "the engine {} is not next to the launcher {} (only install.sh's layout updates itself)",
            engine.display(),
            launcher.display()
        ));
    }
    if engine.file_name().and_then(|n| n.to_str()) != Some(ENGINE_NAME) {
        return Layout::Unknown(format!("the engine file is not named {}", ENGINE_NAME));
    }
    Layout::Local { dir: dir.to_path_buf(), launcher }
}

/// The directory may hold engines: owned by the user (or root) and not group/world-writable (the launcher's rule).
pub fn safe_dir(dir: &Path) -> Result<(), String> {
    let m = std::fs::metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let uid = crate::sys::getuid();
    if m.uid() != uid && m.uid() != 0 {
        return Err(format!("{} is not owned by you", dir.display()));
    }
    if m.permissions().mode() & 0o022 != 0 {
        return Err(format!("{} is writable by other users", dir.display()));
    }
    Ok(())
}

/// The cargo command of a version.
pub fn cargo_command(v: &str) -> String {
    format!(
        "cargo install --locked --profile daemon --git https://github.com/siriusfreak/gleisdreieck --tag daemon-v{v} \
         gd-daemon"
    )
}

/// The one-line install.sh command of a version (the bootstrap for engines older than 0.2.2).
pub fn install_command(v: &str) -> String {
    format!("curl -fsSL {RELEASE_BASE}/daemon-v{v}/install.sh | sh -s -- --version {v}")
}

// ---------------------------------------------------------------------------------------------------------------------
// Verification

/// SHA-256 (FIPS 180-4) of `data`, lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w: Vec<u32> = block.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes(*c)).collect();
        let at = |w: &[u32], i: usize| w.get(i).copied().unwrap_or(0);
        for i in 16..64 {
            let (w15, w2) = (at(&w, i - 15), at(&w, i - 2));
            let s0 = w15.rotate_right(7) ^ w15.rotate_right(18) ^ (w15 >> 3);
            let s1 = w2.rotate_right(17) ^ w2.rotate_right(19) ^ (w2 >> 10);
            w.push(at(&w, i - 16).wrapping_add(s0).wrapping_add(at(&w, i - 7)).wrapping_add(s1));
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for (k, wi) in K.iter().zip(&w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(*k).wrapping_add(*wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// Verifies `sig` (minisign, prehashed) of `sums` with the public key `pubkey` (minisign public key file text).
pub fn verify_signature(sums: &[u8], sig: &str, pubkey: &str) -> Result<(), String> {
    let pk = minisign_verify::PublicKey::decode(pubkey).map_err(|e| format!("bad public key: {e}"))?;
    let s = minisign_verify::Signature::decode(sig).map_err(|e| format!("bad signature file: {e}"))?;
    pk.verify(sums, &s, false).map_err(|e| format!("signature does not verify: {e}"))
}

/// The SHA-256 of `name` in a `SHA256SUMS` text.
pub fn sum_of(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (h, f) = l.split_once(char::is_whitespace)?;
        let f = f.trim_start().trim_start_matches('*');
        (f == name && h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())).then(|| h.to_ascii_lowercase())
    })
}

/// Verifies a downloaded release: the signature of `sums`, then the tarball's hash. Returns the tarball name.
pub fn verify_release(
    sums: &[u8],
    sig: &str,
    pubkey: &str,
    version: &str,
    triple: &str,
    tarball: &[u8],
) -> Result<String, String> {
    verify_signature(sums, sig, pubkey)?;
    let text = std::str::from_utf8(sums).map_err(|_| "SHA256SUMS is not text".to_string())?;
    let name = format!("gleisdreieck-daemon-{version}-{triple}.tar.gz");
    let want = sum_of(text, &name).ok_or_else(|| format!("{name} is not listed in the signed SHA256SUMS"))?;
    let got = sha256_hex(tarball);
    if got != want {
        return Err(format!("{name}: sha256 {got} does not match the signed SHA256SUMS ({want})"));
    }
    Ok(name)
}

// ---------------------------------------------------------------------------------------------------------------------
// Download, install

/// Download base and public key: the fixed ones; debug builds (tests) only may override them with
/// `GD_TEST_SELF_UPDATE_BASE` (a `file://` or `https://` URL) and `GD_TEST_SELF_UPDATE_PUBKEY` (a key file).
fn source() -> (String, String, bool) {
    #[cfg(debug_assertions)]
    {
        if let Some(b) = std::env::var("GD_TEST_SELF_UPDATE_BASE").ok().filter(|b| !b.is_empty()) {
            let key = std::env::var("GD_TEST_SELF_UPDATE_PUBKEY")
                .ok()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .unwrap_or_else(|| PUBLIC_KEY.to_string());
            return (b.trim_end_matches('/').to_string(), key, true);
        }
    }
    (RELEASE_BASE.to_string(), PUBLIC_KEY.to_string(), false)
}

fn curl(url: &str, dest: &Path, allow_file: bool) -> Result<(), String> {
    let proto = if allow_file { "=https,file" } else { "=https" };
    let out = Command::new("curl")
        .args(["--proto", proto, "--proto-redir", "=https", "--tlsv1.2", "-fsSL", "--max-time"])
        .arg(DOWNLOAD_SECS.to_string())
        .arg("-o")
        .arg(dest)
        .arg(url)
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("download of {url} failed: {}", err.lines().last().unwrap_or("curl failed")))
    }
}

/// A private temporary directory.
fn temp_dir() -> Result<PathBuf, String> {
    // Exclusive creation (never an existing directory or a planted symlink), private from the start.
    let d = std::env::temp_dir().join(format!("gleisdreieck-update-{}-{}", std::process::id(), config::now_ms()));
    std::fs::DirBuilder::new().mode(0o700).create(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    Ok(d)
}

/// Replaces `dest` with `src`'s bytes atomically (temp file in `dest`'s directory, fsync, rename), mode 0755.
pub fn install_atomic(src: &Path, dest: &Path) -> Result<(), String> {
    let dir = dest.parent().ok_or("no directory")?;
    let name = dest.file_name().and_then(|n| n.to_str()).ok_or("no file name")?;
    let tmp = dir.join(format!(".{name}.update-{}", std::process::id()));
    let bytes = std::fs::read(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(&bytes)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dest)?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("cannot install {}: {e}", dest.display()))
}

fn log(env: &Env, o: &Outcome) {
    let dir = if let Some(x) = &env.xdg_cache_home {
        PathBuf::from(x).join("gleisdreieck")
    } else {
        PathBuf::from(&env.home).join(".cache").join("gleisdreieck")
    };
    if std::fs::create_dir_all(&dir).is_ok()
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("self-update.log"))
    {
        let _ = writeln!(f, "{} {}", config::now_ms(), o.line());
    }
}

/// Runs `self-update` and logs the outcome.
pub fn run(env: &Env, a: &Args) -> Outcome {
    let engine = std::env::current_exe().and_then(std::fs::canonicalize).unwrap_or_default();
    let launcher = env.launcher.as_deref().map(PathBuf::from);
    let o = update(env, a, &engine, launcher.as_deref(), config::VERSION, TRIPLE);
    log(env, &o);
    o
}

/// The update of the engine at `engine` (version `current`, triple `triple`).
pub fn update(env: &Env, a: &Args, engine: &Path, launcher: Option<&Path>, current: &str, triple: &str) -> Outcome {
    let from = current.to_string();
    let Some(to) = Version::parse(&a.to) else {
        return Outcome::new(false, "bad_version", &from, &a.to, "", format!("not a release version: {:?}", a.to));
    };
    let to_s = to.text();
    let lay = layout(engine, launcher, env);
    let managed_by = lay.name();
    let cur = Version::parse(current);
    match &lay {
        Layout::Homebrew => {
            return Outcome::new(
                false,
                "managed",
                &from,
                &to_s,
                managed_by,
                "installed with Homebrew: update it with Homebrew (the engine never changes a Homebrew keg)",
            )
            .with_command(BREW_COMMAND);
        }
        Layout::Cargo => {
            return Outcome::new(
                false,
                "managed",
                &from,
                &to_s,
                managed_by,
                "installed with cargo install: update it with cargo",
            )
            .with_command(cargo_command(&to_s));
        }
        Layout::Unknown(why) => {
            return Outcome::new(false, "unsupported_layout", &from, &to_s, managed_by, why.clone())
                .with_command(install_command(&to_s));
        }
        Layout::Local { .. } => {}
    }
    if let Some(c) = &cur {
        if *c == to {
            return Outcome::new(true, "up_to_date", &from, &to_s, managed_by, format!("gleisdreieckd is {to_s}"));
        }
        if to < *c && !a.allow_downgrade {
            return Outcome::new(
                false,
                "downgrade_refused",
                &from,
                &to_s,
                managed_by,
                format!(
                    "{to_s} is older than the running {from}; a downgrade needs --allow-downgrade (from a terminal)"
                ),
            );
        }
    }
    let Layout::Local { dir, launcher } = lay else { return Outcome::default() };
    if let Err(e) = safe_dir(&dir) {
        return Outcome::new(false, "unsafe_dir", &from, &to_s, managed_by, e);
    }
    if triple == "unsupported" {
        return Outcome::new(false, "unsupported_layout", &from, &to_s, managed_by, "no release for this platform");
    }
    if a.check {
        return Outcome::new(
            true,
            "update_available",
            &from,
            &to_s,
            managed_by,
            format!("gleisdreieckd {from} can update itself to {to_s} in {}", dir.display()),
        );
    }
    let (base, pubkey, test) = source();
    let tmp = match temp_dir() {
        Ok(t) => t,
        Err(e) => return Outcome::new(false, "install_failed", &from, &to_s, managed_by, e),
    };
    let r = download_verify_install(&base, &pubkey, test, &tmp, &dir, &launcher, &to_s, triple);
    let _ = std::fs::remove_dir_all(&tmp);
    match r {
        Ok(msg) => Outcome::new(true, "updated", &from, &to_s, managed_by, msg),
        Err((status, msg)) => {
            let o = Outcome::new(false, status, &from, &to_s, managed_by, msg);
            if status == "launcher_mismatch" { o.with_command(install_command(&to_s)) } else { o }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn download_verify_install(
    base: &str,
    pubkey: &str,
    test: bool,
    tmp: &Path,
    dir: &Path,
    launcher: &Path,
    v: &str,
    triple: &str,
) -> Result<String, (&'static str, String)> {
    let name = format!("gleisdreieck-daemon-{v}-{triple}.tar.gz");
    let rel = format!("{base}/daemon-v{v}");
    for f in ["SHA256SUMS", "SHA256SUMS.sig", name.as_str()] {
        curl(&format!("{rel}/{f}"), &tmp.join(f), test).map_err(|e| ("download_failed", e))?;
    }
    let read = |f: &str| std::fs::read(tmp.join(f)).map_err(|e| ("download_failed", format!("{f}: {e}")));
    let sums = read("SHA256SUMS")?;
    let sig = String::from_utf8(read("SHA256SUMS.sig")?).map_err(|_| ("verify_failed", "bad signature file".into()))?;
    let tarball = read(&name)?;
    verify_release(&sums, &sig, pubkey, v, triple, &tarball).map_err(|e| ("verify_failed", e))?;
    let x = tmp.join("x");
    std::fs::create_dir_all(&x).map_err(|e| ("install_failed", e.to_string()))?;
    let out = Command::new("tar")
        .arg("-xzf")
        .arg(tmp.join(&name))
        .arg("-C")
        .arg(&x)
        .output()
        .map_err(|e| ("install_failed", format!("cannot run tar: {e}")))?;
    if !out.status.success() {
        return Err((
            "install_failed",
            format!("cannot unpack {name}: {}", String::from_utf8_lossy(&out.stderr).trim()),
        ));
    }
    let top = x.join(name.trim_end_matches(".tar.gz"));
    let new_engine = top.join("bin").join(ENGINE_NAME);
    let new_launcher = top.join("bin").join(LAUNCHER_NAME);
    if !new_engine.is_file() || !new_launcher.is_file() {
        return Err(("install_failed", format!("{name} has no bin/{}", ENGINE_NAME)));
    }
    // The launcher is never replaced (OpenIDEA pins it by hash): a release with another launcher needs install.sh.
    let have = std::fs::read(launcher).map(|b| sha256_hex(&b)).unwrap_or_default();
    let want = std::fs::read(&new_launcher).map(|b| sha256_hex(&b)).unwrap_or_default();
    if have != want {
        return Err((
            "launcher_mismatch",
            format!(
                "daemon-v{v} comes with another launcher than the installed {} (a new launcher-vN is needed): re-run \
                 install.sh, then approve 'process:gleisdreieck-daemon' again",
                launcher.display()
            ),
        ));
    }
    let dest = dir.join(ENGINE_NAME);
    let same = std::fs::read(&dest).ok() == std::fs::read(&new_engine).ok();
    if !same {
        install_atomic(&new_engine, &dest).map_err(|e| ("install_failed", e))?;
    }
    // gleisdreieck's gopls shim: installed or refreshed, never over somebody else's program.
    let shim_new = top.join("bin").join(gd_model_writers::go::SHIM_NAME);
    let shim = dir.join(gd_model_writers::go::SHIM_NAME);
    let mut shim_note = "";
    if shim_new.is_file() {
        let ours = match std::fs::read_to_string(&shim) {
            Ok(t) => gd_model_writers::go::is_our_shim(&t),
            Err(_) => !shim.exists(),
        };
        if ours && std::fs::read(&shim).ok() != std::fs::read(&shim_new).ok() {
            // The engine is in place already: a shim that cannot be replaced is a remark, not a failure.
            shim_note = match install_atomic(&shim_new, &shim) {
                Ok(()) => " and the gopls driver shim",
                Err(_) => " (the gopls driver shim could not be refreshed; install.sh does it)",
            };
        }
    }
    Ok(if same {
        format!("gleisdreieckd in {} already is {v}", dir.display())
    } else {
        format!(
            "installed gleisdreieckd {v}{shim_note} into {} (signature and sha256 verified); running daemons switch to \
             it when idle",
            dir.display()
        )
    })
}

#[cfg(test)]
#[path = "selfupdate_tests.rs"]
mod tests;
