//! T0 — the package skeleton without Bazel (docs/DESIGN-v3-daemon.md §5.4.1): a parallel walk of the workspace
//! (one shared queue of directories, background QoS) that finds packages, `.bzl` files and repository markers, and
//! reads every BUILD/`.bzl` file once for its content hash and `load()` edges (BUILD files also for hint targets).
//!
//! Skipped: `bazel-*` at the root, `.git`, `.bazelbsp` directories, the daemon's state directory (and `qob`), the
//! directories of `.bazelignore` and `REPO.bazel` `ignore_directories([...])` (globs, Bazel 8+), every directory below
//! the root holding a repository marker (`MODULE.bazel`, `REPO.bazel`, `WORKSPACE`, `WORKSPACE.bazel`: another
//! repository, E-33). Packages named by `--deleted_packages` of the workspace `.bazelrc` chain (`common`/`build`/
//! `query`) are not packages (their sub-directories still are). Symlinks to directories are not followed (Bazel's
//! recursive patterns do; the authoritative package list of §5.4.2 reconciles that). `EPERM`/`EACCES` while reading
//! a directory is reported (macOS TCC, F-m8), never silently skipped.

use super::scan::{self, HintCall};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

/// One package found by the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkPkg {
    /// Package path (`""` = root package).
    pub pkg: String,
    /// `BUILD.bazel` or `BUILD`.
    pub build_name: String,
    /// fnv1a64 of the content.
    pub hash: u64,
    /// mtime (ns since the epoch) and size, for stat sweeps.
    pub mtime_ns: i64,
    /// Size in bytes.
    pub size: u64,
    /// Canonical labels of the `load()`s.
    pub loads: Vec<String>,
    /// Hint targets (top-level calls with a literal name).
    pub hints: Vec<HintCall>,
}

impl WalkPkg {
    /// Workspace-relative BUILD file.
    pub fn build_file(&self) -> String {
        join(&self.pkg, &self.build_name)
    }
}

/// One `.bzl` file found by the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkBzl {
    /// Workspace-relative path.
    pub path: String,
    /// fnv1a64 of the content.
    pub hash: u64,
    /// mtime (ns).
    pub mtime_ns: i64,
    /// Size.
    pub size: u64,
    /// `load()` arguments as written (resolved to labels once the packages are known).
    pub raw_loads: Vec<String>,
}

/// The result of a walk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkResult {
    /// Packages, sorted by path.
    pub packages: Vec<WalkPkg>,
    /// `.bzl` files, sorted by path.
    pub bzls: Vec<WalkBzl>,
    /// Root-level repository files present (`MODULE.bazel`, `*.MODULE.bazel`, `WORKSPACE*`, `REPO.bazel`).
    pub root_files: Vec<String>,
    /// Directories skipped as nested repositories.
    pub nested_repos: Vec<String>,
    /// Packages not counted because of `--deleted_packages`.
    pub deleted_packages: Vec<String>,
    /// Unreadable directories (`Cannot read <dir>: …`).
    pub errors: Vec<String>,
    /// Directories visited.
    pub dirs: u64,
    /// Directory entries seen.
    pub entries: u64,
    /// Wall time (ms).
    pub walk_ms: u64,
}

/// What the walk must skip besides the fixed rules.
#[derive(Debug, Clone, Default)]
pub struct WalkConfig {
    /// Canonical workspace root.
    pub workspace: PathBuf,
    /// Absolute directories never entered (the daemon's state directory, `qob`).
    pub skip_abs: Vec<PathBuf>,
    /// Worker threads (0 = available parallelism).
    pub threads: usize,
    /// Run the workers at background QoS (§5.2).
    pub background: bool,
    /// Collect hint targets (only for the first base: 1 M strings at R1M otherwise thrown away).
    pub hints: bool,
}

/// `a` + `/` + `b` for workspace-relative paths (`""` = root).
pub fn join(a: &str, b: &str) -> String {
    if a.is_empty() { b.to_string() } else { format!("{a}/{b}") }
}

const REPO_MARKERS: &[&str] = &["MODULE.bazel", "REPO.bazel", "WORKSPACE", "WORKSPACE.bazel"];

fn is_root_file(name: &str) -> bool {
    REPO_MARKERS.contains(&name)
        || name == "WORKSPACE.bzlmod"
        || (name.len() > ".MODULE.bazel".len() && name.ends_with(".MODULE.bazel"))
}

/// `.bazelignore` lines: workspace-relative directories (comments and blank lines dropped).
pub fn parse_bazelignore(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| gd_core::paths::normalize(l.trim_start_matches("./")).trim_end_matches('/').to_string())
        .filter(|l| !l.is_empty() && l != ".")
        .collect()
}

/// The string arguments of the top-level `ignore_directories(…)` call of a `REPO.bazel` (Bazel 8+).
pub fn parse_ignore_directories(text: &str) -> Vec<String> {
    let Some(at) = text.find("ignore_directories") else { return Vec::new() };
    let rest = text.get(at..).unwrap_or("");
    let Some(open) = rest.find('(') else { return Vec::new() };
    let body = rest.get(open + 1..).unwrap_or("");
    let mut out = Vec::new();
    let mut depth = 1i32;
    let mut it = body.char_indices().peekable();
    while let Some((_, c)) = it.next() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            '#' => {
                for (_, d) in it.by_ref() {
                    if d == '\n' {
                        break;
                    }
                }
            }
            '"' | '\'' => {
                let mut s = String::new();
                let mut esc = false;
                for (_, d) in it.by_ref() {
                    if esc {
                        s.push(d);
                        esc = false;
                    } else if d == '\\' {
                        esc = true;
                    } else if d == c {
                        break;
                    } else {
                        s.push(d);
                    }
                }
                out.push(s);
            }
            _ => {}
        }
    }
    out
}

/// Glob match of a workspace-relative directory against an `ignore_directories` pattern (`*`, `?` within a segment,
/// `**` = any number of segments).
pub fn glob_match(pattern: &str, path: &str) -> bool {
    fn seg(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => {
                seg(p.get(1..).unwrap_or(&[]), s) || (!s.is_empty() && seg(p, s.get(1..).unwrap_or(&[])))
            }
            (Some(b'?'), Some(_)) => seg(p.get(1..).unwrap_or(&[]), s.get(1..).unwrap_or(&[])),
            (Some(a), Some(b)) if a == b => seg(p.get(1..).unwrap_or(&[]), s.get(1..).unwrap_or(&[])),
            _ => false,
        }
    }
    fn segs(p: &[&str], s: &[&str]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some(&"**") => (0..=s.len()).any(|k| segs(p.get(1..).unwrap_or(&[]), s.get(k..).unwrap_or(&[]))),
            Some(first) => match s.first() {
                Some(x) if seg(first.as_bytes(), x.as_bytes()) => {
                    segs(p.get(1..).unwrap_or(&[]), s.get(1..).unwrap_or(&[]))
                }
                _ => false,
            },
        }
    }
    let p: Vec<&str> = pattern.trim_matches('/').split('/').filter(|x| !x.is_empty()).collect();
    let s: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    if p.len() > 64 || s.len() > 256 {
        return false;
    }
    segs(&p, &s)
}

/// The workspace `.bazelrc` chain: `(workspace-relative path, text)` of `.bazelrc` and every `import`/`try-import`
/// it reaches inside the workspace (`%workspace%`-relative or relative to the importing file), in import order,
/// at most 32 files.
pub fn read_bazelrc_chain(ws: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    fn visit(ws: &Path, rel: &str, out: &mut Vec<(String, String)>, seen: &mut BTreeSet<String>, depth: u32) {
        if depth > 8 || out.len() >= 32 || !seen.insert(rel.to_string()) {
            return;
        }
        let Ok(text) = std::fs::read_to_string(ws.join(rel)) else { return };
        let rc = gd_bazelrc::rc::parse(&text);
        let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
        let wsr = ws.to_string_lossy().to_string();
        let mut imports = Vec::new();
        for (_, abs) in gd_bazelrc::rc::import_targets(&rc, &ws.join(dir).to_string_lossy(), &wsr) {
            let abs = gd_core::paths::normalize(&abs);
            if let Some(r) = gd_core::paths::strip_root(&gd_core::paths::normalize(&wsr), &abs) {
                imports.push(r.to_string());
            }
        }
        out.push((rel.to_string(), text));
        for i in imports {
            visit(ws, &i, out, seen, depth + 1);
        }
    }
    visit(ws, ".bazelrc", &mut out, &mut seen, 0);
    out
}

/// The walk's shared work queue.
struct Shared {
    queue: Mutex<Queue>,
    cv: Condvar,
}

#[derive(Default)]
struct Queue {
    /// Directories not yet taken (workspace-relative; `""` = the root).
    dirs: Vec<String>,
    /// Workers processing a directory.
    busy: usize,
    /// No directory left anywhere: workers exit.
    done: bool,
    /// Workers waiting for a directory.
    waiting: usize,
}

struct Local {
    pkgs: Vec<WalkPkg>,
    bzls: Vec<WalkBzl>,
    root_files: Vec<String>,
    nested: Vec<String>,
    deleted: Vec<String>,
    errors: Vec<String>,
    dirs: u64,
    entries: u64,
}

struct Rules {
    ws: PathBuf,
    skip_abs: Vec<PathBuf>,
    ignore: BTreeSet<String>,
    ignore_globs: Vec<String>,
    deleted: BTreeSet<String>,
    hints: bool,
}

impl Rules {
    fn skip_dir(&self, rel: &str, name: &str, at_root: bool) -> bool {
        if name == ".git" || name == ".bazelbsp" || (at_root && name.starts_with("bazel-")) {
            return true;
        }
        if self.ignore.contains(rel) || self.ignore_globs.iter().any(|g| glob_match(g, rel)) {
            return true;
        }
        if !self.skip_abs.is_empty() {
            let abs = self.ws.join(rel);
            if self.skip_abs.contains(&abs) {
                return true;
            }
        }
        false
    }
}

/// Reads one file: (content hash, mtime ns, size, content).
pub fn read_file(path: &Path) -> std::io::Result<(u64, i64, u64, Vec<u8>)> {
    use std::io::Read;
    // One path lookup: the metadata comes from the open file (`fstat`), not from a second `stat` of the path.
    let mut f = std::fs::File::open(path)?;
    let meta = f.metadata()?;
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0).saturating_add(1));
    f.read_to_end(&mut bytes)?;
    Ok((gd_core::fnv1a64(&bytes), mtime_ns(&meta), meta.len(), bytes))
}

/// mtime of a metadata in ns since the epoch (0 when unknown).
pub fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.mtime().saturating_mul(1_000_000_000).saturating_add(meta.mtime_nsec())
}

/// Scans one BUILD file of package `pkg`.
pub fn scan_build(ws: &Path, pkg: &str, build_name: &str) -> std::io::Result<WalkPkg> {
    scan_build_with(ws, pkg, build_name, true)
}

/// [`scan_build`], with or without hint targets.
pub fn scan_build_with(ws: &Path, pkg: &str, build_name: &str, hints: bool) -> std::io::Result<WalkPkg> {
    let (hash, mtime_ns, size, bytes) = read_file(&ws.join(join(pkg, build_name)))?;
    let s = scan::scan(&bytes, hints);
    let mut loads: Vec<String> = Vec::new();
    for l in s.loads.iter().filter_map(|l| scan::load_label(l, pkg)) {
        if !loads.contains(&l) {
            loads.push(l);
        }
    }
    Ok(WalkPkg {
        pkg: pkg.to_string(),
        build_name: build_name.to_string(),
        hash,
        mtime_ns,
        size,
        loads,
        hints: s.calls,
    })
}

/// Scans one `.bzl` file.
pub fn scan_bzl(ws: &Path, path: &str) -> std::io::Result<WalkBzl> {
    let (hash, mtime_ns, size, bytes) = read_file(&ws.join(path))?;
    let s = scan::scan(&bytes, false);
    Ok(WalkBzl { path: path.to_string(), hash, mtime_ns, size, raw_loads: s.loads })
}

/// Whether a regular file named `name` matters to the walk: BUILD files, `.bzl` files, repository markers (nested
/// repository boundaries) and, at the root, the repository files of [`WalkResult::root_files`]. Non-UTF-8 names never
/// match any of them.
fn walk_relevant_file(name: &str, at_root: bool) -> bool {
    name == "BUILD.bazel"
        || name == "BUILD"
        || name.ends_with(".bzl")
        || REPO_MARKERS.contains(&name)
        || (at_root && is_root_file(name))
}

fn process_dir(rules: &Rules, rel: &str, local: &mut Local, push: &mut Vec<String>) {
    let abs = if rel.is_empty() { rules.ws.clone() } else { rules.ws.join(rel) };
    let rd = match std::fs::read_dir(&abs) {
        Ok(r) => r,
        Err(e) => {
            if rel.is_empty() || matches!(e.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)) {
                local.errors.push(format!("Cannot read {}: {e}", if rel.is_empty() { "." } else { rel }));
            }
            return;
        }
    };
    local.dirs += 1;
    let at_root = rel.is_empty();
    // Only the entries the rules below look at are kept (3.9 M entries at R1M, almost all plain source files):
    // directories, symlinks (resolved below), BUILD files, `.bzl` files and repository files.
    let mut names: Vec<(String, std::fs::FileType)> = Vec::new();
    for e in rd.flatten() {
        local.entries += 1;
        let Ok(ft) = e.file_type() else { continue };
        let os = e.file_name();
        if ft.is_file() && !os.to_str().is_some_and(|n| walk_relevant_file(n, at_root)) {
            continue;
        }
        names.push((os.into_string().unwrap_or_else(|o| o.to_string_lossy().into_owned()), ft));
    }
    let is_file_like = |name: &str, ft: &std::fs::FileType| -> bool {
        ft.is_file() || (ft.is_symlink() && std::fs::metadata(abs.join(name)).is_ok_and(|m| m.is_file()))
    };
    if !at_root && names.iter().any(|(n, ft)| REPO_MARKERS.contains(&n.as_str()) && is_file_like(n, ft)) {
        local.nested.push(rel.to_string());
        return;
    }
    let mut build: Option<&str> = None;
    for (n, ft) in &names {
        let name = n.as_str();
        if ft.is_dir() {
            let child = join(rel, name);
            if !rules.skip_dir(&child, name, at_root) {
                push.push(child);
            }
            continue;
        }
        if !is_file_like(name, ft) {
            continue;
        }
        match name {
            "BUILD.bazel" => build = Some("BUILD.bazel"),
            "BUILD" if build.is_none() => build = Some("BUILD"),
            _ if name.ends_with(".bzl") => match scan_bzl(&rules.ws, &join(rel, name)) {
                Ok(b) => local.bzls.push(b),
                Err(e) => local.errors.push(format!("Cannot read {}: {e}", join(rel, name))),
            },
            _ if at_root && is_root_file(name) => local.root_files.push(name.to_string()),
            _ => {}
        }
    }
    if let Some(b) = build {
        if rules.deleted.contains(rel) {
            local.deleted.push(rel.to_string());
        } else {
            match scan_build_with(&rules.ws, rel, b, rules.hints) {
                Ok(p) => local.pkgs.push(p),
                Err(e) => local.errors.push(format!("Cannot read {}: {e}", join(rel, b))),
            }
        }
    }
}

/// Walks the workspace (§5.4.1).
pub fn walk(cfg: &WalkConfig) -> WalkResult {
    let started = Instant::now();
    let ws = cfg.workspace.clone();
    let mut ignore: BTreeSet<String> = std::fs::read_to_string(ws.join(".bazelignore"))
        .map(|t| parse_bazelignore(&t))
        .unwrap_or_default()
        .into_iter()
        .collect();
    let ignore_globs =
        std::fs::read_to_string(ws.join("REPO.bazel")).map(|t| parse_ignore_directories(&t)).unwrap_or_default();
    // Plain names in ignore_directories are directories relative to the root as well.
    for g in &ignore_globs {
        if !g.contains(['*', '?']) {
            ignore.insert(gd_core::paths::normalize(g).trim_end_matches('/').to_string());
        }
    }
    let rc = gd_bazelrc::Options::from_files(&read_bazelrc_chain(&ws));
    let deleted: BTreeSet<String> = rc.deleted_packages().into_iter().collect();
    let rules =
        Rules { ws: ws.clone(), skip_abs: cfg.skip_abs.clone(), ignore, ignore_globs, deleted, hints: cfg.hints };
    let threads = if cfg.threads == 0 {
        std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16)
    } else {
        cfg.threads
    };
    let shared =
        Shared { queue: Mutex::new(Queue { dirs: vec![String::new()], ..Queue::default() }), cv: Condvar::new() };
    let mut locals: Vec<Local> = Vec::new();
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for _ in 0..threads {
            let shared = &shared;
            let rules = &rules;
            let background = cfg.background;
            handles.push(s.spawn(move || {
                if background {
                    crate::sys::set_background_qos();
                }
                let mut local = Local {
                    pkgs: Vec::new(),
                    bzls: Vec::new(),
                    root_files: Vec::new(),
                    nested: Vec::new(),
                    deleted: Vec::new(),
                    errors: Vec::new(),
                    dirs: 0,
                    entries: 0,
                };
                let mut push = Vec::new();
                let mut next: Option<String> = None;
                loop {
                    let taken = next.take().or_else(|| {
                        let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(d) = q.dirs.pop() {
                                q.busy += 1;
                                return Some(d);
                            }
                            if q.busy == 0 || q.done {
                                q.done = true;
                                shared.cv.notify_all();
                                return None;
                            }
                            q.waiting += 1;
                            q = shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                            q.waiting -= 1;
                        }
                    });
                    let Some(dir) = taken else { break };
                    process_dir(rules, &dir, &mut local, &mut push);
                    // Depth first on this thread: one child is kept (no queue round trip), the rest is shared and
                    // only as many idle workers are woken as there are new directories for them.
                    next = push.pop();
                    if next.is_some() && push.is_empty() {
                        continue;
                    }
                    let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                    if next.is_none() {
                        q.busy -= 1;
                    }
                    let n = push.len();
                    q.dirs.append(&mut push);
                    if q.busy == 0 {
                        shared.cv.notify_all();
                    } else {
                        for _ in 0..n.min(q.waiting) {
                            shared.cv.notify_one();
                        }
                    }
                }
                local
            }));
        }
        for h in handles {
            if let Ok(l) = h.join() {
                locals.push(l);
            }
        }
    });
    let mut r = WalkResult::default();
    for l in locals {
        r.packages.extend(l.pkgs);
        r.bzls.extend(l.bzls);
        r.root_files.extend(l.root_files);
        r.nested_repos.extend(l.nested);
        r.deleted_packages.extend(l.deleted);
        r.errors.extend(l.errors);
        r.dirs += l.dirs;
        r.entries += l.entries;
    }
    r.packages.sort_by(|a, b| a.pkg.cmp(&b.pkg));
    r.bzls.sort_by(|a, b| a.path.cmp(&b.path));
    r.root_files.sort();
    r.nested_repos.sort();
    r.deleted_packages.sort();
    r.errors.sort();
    r.walk_ms = started.elapsed().as_millis() as u64;
    r
}

// ------------------------------------------------------------------------------------------------ T0 state

/// Index state of one package as the daemon knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PkgIx {
    /// T0 only (never queried).
    #[default]
    Hint,
    /// Queried; [`T0Pkg::indexed_hash`] is the BUILD hash it was queried with.
    Ok,
    /// The last query failed (previous records kept).
    Failed,
}

/// A package of the T0 state.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct T0Pkg {
    /// `BUILD.bazel` / `BUILD`.
    pub build_name: String,
    /// Current content hash.
    pub hash: u64,
    /// mtime (ns).
    pub mtime_ns: i64,
    /// Size.
    pub size: u64,
    /// Loads (canonical labels).
    pub loads: Vec<String>,
    /// Index state.
    pub ix: PkgIx,
    /// The BUILD hash of the last successful query (0 = none).
    pub indexed_hash: u64,
    /// Targets at the last query (for the 5 000-target debounce, S-6).
    pub targets: u32,
}

/// A `.bzl` file of the T0 state.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct T0Bzl {
    /// Canonical label.
    pub label: String,
    /// Content hash.
    pub hash: u64,
    /// mtime (ns).
    pub mtime_ns: i64,
    /// Size.
    pub size: u64,
    /// Loads (canonical labels).
    pub loads: Vec<String>,
}

/// The persisted T0 state (`<state>/t0/state.json`): what the walk found plus what the index holds per package.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct T0State {
    /// Format of this file.
    pub version: u32,
    /// `git rev-parse --git-common-dir` (worktree seeding).
    pub git_common_dir: Option<String>,
    /// Git HEAD the state was reconciled against.
    pub commit: Option<String>,
    /// Packages by path.
    pub packages: BTreeMap<String, T0Pkg>,
    /// `.bzl` files by workspace-relative path.
    pub bzls: BTreeMap<String, T0Bzl>,
    /// Root repository files present.
    pub root_files: Vec<String>,
    /// fnv1a64 of the `.bazelrc` chain texts (for the reconciliation at start).
    pub rc_hash: u64,
    /// The `.bazelrc` chain as last seen (`(path, text)`).
    pub rc_files: Vec<(String, String)>,
    /// fnv1a64 of `MODULE.bazel.lock` as last seen.
    pub lock_hash: u64,
    /// Source-file extensions seen in T1 `srcs` with their counts (`RootState.src_exts`, S-8).
    pub src_exts: BTreeMap<String, u64>,
    /// Last walk time (ms).
    pub walk_ms: u64,
    /// Reverse load map, rebuilt on demand (not persisted).
    #[serde(skip)]
    rev: Option<std::collections::HashMap<String, Vec<String>>>,
}

/// Version of `t0/state.json`.
pub const T0_STATE_VERSION: u32 = 1;

impl T0State {
    /// The package containing workspace-relative directory `dir` (itself or the nearest above).
    pub fn package_containing(&self, dir: &str) -> Option<String> {
        let mut d = dir.trim_matches('/');
        loop {
            if self.packages.contains_key(d) {
                return Some(d.to_string());
            }
            if d.is_empty() {
                return None;
            }
            d = d.rsplit_once('/').map_or("", |(p, _)| p);
        }
    }

    /// The label of a workspace-relative `.bzl` path (`//<pkg>:<rest>` of its enclosing package).
    pub fn bzl_label(&self, path: &str) -> String {
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        match self.package_containing(dir) {
            Some(p) => {
                let rest = if p.is_empty() { path } else { path.get(p.len() + 1..).unwrap_or(path) };
                format!("//{p}:{rest}")
            }
            None => format!("//:{path}"),
        }
    }

    /// The canonical form of a main-repository `.bzl` label (`//a/b:c.bzl` → `//a:b/c.bzl` when `a/b` is no package),
    /// so load edges match whatever package boundary a label was written with.
    pub fn canon_label(&self, label: &str) -> String {
        let l = label
            .strip_prefix("@@//")
            .or_else(|| label.strip_prefix("@//"))
            .map_or(label.to_string(), |r| format!("//{r}"));
        match l.strip_prefix("//").and_then(|r| r.split_once(':')) {
            Some((pkg, name)) if !name.is_empty() => self.bzl_label(&join(pkg, name)),
            _ => l,
        }
    }

    /// The package of a `.bzl` label `//p:rest` (for resolving its relative loads).
    fn pkg_of_label(label: &str) -> &str {
        label.strip_prefix("//").and_then(|r| r.split_once(':')).map_or("", |(p, _)| p)
    }

    /// Replaces the walk-derived parts with `w` (index states of surviving packages are kept).
    pub fn apply_walk(&mut self, w: &WalkResult) {
        let mut pkgs = BTreeMap::new();
        for p in &w.packages {
            let prev = self.packages.remove(&p.pkg).unwrap_or_default();
            pkgs.insert(
                p.pkg.clone(),
                T0Pkg {
                    build_name: p.build_name.clone(),
                    hash: p.hash,
                    mtime_ns: p.mtime_ns,
                    size: p.size,
                    loads: p.loads.clone(),
                    ..prev
                },
            );
        }
        self.packages = pkgs;
        let canon: Vec<(String, Vec<String>)> = self
            .packages
            .iter()
            .map(|(p, x)| (p.clone(), x.loads.iter().map(|l| self.canon_label(l)).collect()))
            .collect();
        for (p, loads) in canon {
            if let Some(x) = self.packages.get_mut(&p) {
                x.loads = loads;
            }
        }
        self.bzls.clear();
        for b in &w.bzls {
            self.put_bzl(b);
        }
        self.root_files = w.root_files.clone();
        self.walk_ms = w.walk_ms;
        self.rev = None;
    }

    /// Adds or replaces one `.bzl` file (its loads resolved against the current packages).
    pub fn put_bzl(&mut self, b: &WalkBzl) {
        let label = self.bzl_label(&b.path);
        let pkg = Self::pkg_of_label(&label).to_string();
        let loads =
            b.raw_loads.iter().filter_map(|l| scan::load_label(l, &pkg)).map(|l| self.canon_label(&l)).collect();
        self.bzls.insert(b.path.clone(), T0Bzl { label, hash: b.hash, mtime_ns: b.mtime_ns, size: b.size, loads });
        self.rev = None;
    }

    /// Adds or replaces one package from a fresh scan (index state kept).
    pub fn put_package(&mut self, p: &WalkPkg) {
        let loads: Vec<String> = p.loads.iter().map(|l| self.canon_label(l)).collect();
        let prev = self.packages.remove(&p.pkg).unwrap_or_default();
        self.packages.insert(
            p.pkg.clone(),
            T0Pkg { build_name: p.build_name.clone(), hash: p.hash, mtime_ns: p.mtime_ns, size: p.size, loads, ..prev },
        );
        self.rev = None;
    }

    /// Removes a package.
    pub fn remove_package(&mut self, pkg: &str) {
        self.packages.remove(pkg);
        self.rev = None;
    }

    /// Removes a `.bzl` file.
    pub fn remove_bzl(&mut self, path: &str) {
        self.bzls.remove(path);
        self.rev = None;
    }

    /// Load edges for a base (`p:<pkg>` / `.bzl` label → loaded labels), as `gd_store::T0Data` wants them.
    pub fn t0_data(&self) -> gd_store::T0Data {
        let mut loads: Vec<(String, Vec<String>)> = Vec::new();
        for (p, x) in &self.packages {
            if !x.loads.is_empty() {
                loads.push((format!("p:{p}"), x.loads.clone()));
            }
        }
        for b in self.bzls.values() {
            if !b.loads.is_empty() {
                loads.push((b.label.clone(), b.loads.clone()));
            }
        }
        gd_store::T0Data {
            packages: self.packages.iter().map(|(p, x)| (p.clone(), join(p, &x.build_name), x.hash)).collect(),
            loads,
            walk_ms: self.walk_ms,
        }
    }

    fn rev(&mut self) -> &std::collections::HashMap<String, Vec<String>> {
        if self.rev.is_none() {
            let mut m: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
            for (p, x) in &self.packages {
                for l in &x.loads {
                    m.entry(l.clone()).or_default().push(format!("p:{p}"));
                }
            }
            for b in self.bzls.values() {
                for l in &b.loads {
                    m.entry(l.clone()).or_default().push(b.label.clone());
                }
            }
            self.rev = Some(m);
        }
        self.rev.get_or_insert_with(Default::default)
    }

    /// Packages whose loads reach `label` (reverse closure), at most `limit` (`Err(n)` when more).
    pub fn packages_loading_label(&mut self, label: &str, limit: usize) -> Result<Vec<String>, usize> {
        let label = self.canon_label(label);
        let rev = self.rev();
        let mut seen: BTreeSet<String> = BTreeSet::from([label.clone()]);
        let mut stack = vec![label];
        let mut found: BTreeSet<String> = BTreeSet::new();
        while let Some(cur) = stack.pop() {
            for l in rev.get(&cur).map(Vec::as_slice).unwrap_or_default() {
                if !seen.insert(l.clone()) {
                    continue;
                }
                match l.strip_prefix("p:") {
                    Some(p) => {
                        found.insert(p.to_string());
                        if found.len() > limit {
                            return Err(found.len());
                        }
                    }
                    None => stack.push(l.clone()),
                }
            }
        }
        Ok(found.into_iter().collect())
    }

    /// Packages loading anything from `@repo//` (directly or through `.bzl` files).
    pub fn packages_loading_repo(&mut self, repo: &str, limit: usize) -> Result<Vec<String>, usize> {
        let repo = repo.trim_start_matches('@');
        let prefixes = [format!("@{repo}//"), format!("@@{repo}//")];
        let labels: Vec<String> = {
            let rev = self.rev();
            rev.keys().filter(|k| prefixes.iter().any(|p| k.starts_with(p.as_str()))).cloned().collect()
        };
        let mut found: BTreeSet<String> = BTreeSet::new();
        for l in labels {
            for p in self.packages_loading_label(&l, limit)? {
                found.insert(p);
            }
            if found.len() > limit {
                return Err(found.len());
            }
        }
        Ok(found.into_iter().collect())
    }

    /// Top 32 source extensions (S-8).
    pub fn top_src_exts(&self) -> Vec<String> {
        let mut v: Vec<(&String, &u64)> = self.src_exts.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        v.into_iter().take(32).map(|(e, _)| e.clone()).collect()
    }

    /// Loads `path` (missing or unreadable → `None`).
    pub fn load(path: &Path) -> Option<T0State> {
        let bytes = std::fs::read(path).ok()?;
        let s: T0State = serde_json::from_slice(&bytes).ok()?;
        (s.version == T0_STATE_VERSION).then_some(s)
    }

    /// Writes `path` atomically.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut s = self.clone();
        s.version = T0_STATE_VERSION;
        s.rev = None;
        let bytes = serde_json::to_vec(&s).map_err(std::io::Error::other)?;
        crate::lifecycle::write_atomic(path, &bytes)
    }
}

/// [`gd_sync::affected::LoadGraph`] over the T0 state (exact load edges) plus a snapshot (external dependency edges
/// of [`gd_sync::affected::LoadGraph::packages_using_repo`]).
pub struct T0Graph<'a> {
    /// The T0 state (behind a cell: the reverse load map is built lazily).
    pub t0: std::cell::RefCell<&'a mut T0State>,
    /// The current index snapshot (for ext dependency edges).
    pub snap: Option<&'a gd_store::Snapshot>,
}

impl gd_sync::affected::LoadGraph for T0Graph<'_> {
    fn package_of_build_file(&self, path: &str) -> Option<String> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let t0 = self.t0.borrow();
        t0.packages.get(dir).filter(|p| p.build_name == name).map(|_| dir.to_string())
    }

    fn parent_package(&self, dir: &str) -> Option<String> {
        let t0 = self.t0.borrow();
        let mut d = dir.trim_end_matches('/');
        while !d.is_empty() {
            d = d.rsplit_once('/').map_or("", |(p, _)| p);
            if t0.packages.contains_key(d) {
                return Some(d.to_string());
            }
        }
        None
    }

    fn packages_loading(&self, bzl: &str, limit: usize) -> Result<Vec<String>, gd_sync::affected::Truncated> {
        let mut t0 = self.t0.borrow_mut();
        let label = if bzl.starts_with("//") || bzl.starts_with('@') { bzl.to_string() } else { t0.bzl_label(bzl) };
        t0.packages_loading_label(&label, limit).map_err(|n| gd_sync::affected::Truncated { at_least: n })
    }

    fn packages_using_repo(&self, repo: &str, limit: usize) -> Result<Vec<String>, gd_sync::affected::Truncated> {
        let mut found: BTreeSet<String> = BTreeSet::new();
        {
            let mut t0 = self.t0.borrow_mut();
            found.extend(
                t0.packages_loading_repo(repo, limit).map_err(|n| gd_sync::affected::Truncated { at_least: n })?,
            );
        }
        if let Some(s) = self.snap {
            found.extend(gd_sync::affected::LoadGraph::packages_using_repo(s, repo, limit)?);
        }
        if found.len() > limit {
            return Err(gd_sync::affected::Truncated { at_least: found.len() });
        }
        Ok(found.into_iter().collect())
    }

    fn package_count(&self) -> usize {
        self.t0.borrow().packages.len()
    }
}
