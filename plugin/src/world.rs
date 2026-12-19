//! `SdkWorld`: `impl gd_starlark_sema::World` (and `gd_core::Vfs` for label resolution) over the plugin's caches
//! (docs/DESIGN.md §3.1–§3.3; 13a-1).
//!
//! Editor calls are budgeted (§3.2: 50 ms soft / 500 ms hard, "≤ 2 small `project.read_file` calls"), so the world
//! answers from what is already known and spends a small per-call [`Budget`] on the host for the rest:
//!
//! | Question | Answered from | On a miss |
//! |---|---|---|
//! | `read_parsed(path)` | open documents ([`DocCache`], unsaved text wins), [`WorldCache`] (LRU 256 / 16 MiB) | one host read per budget unit, files ≤ 1 MiB within the call's byte budget; else unknown (`None`) |
//! | `is_file` / `is_dir` (label resolution) | the document itself, cached reads, [`BuildIndex`] (BUILD files, markers, `.bzl`, implied directories), the target index's source files, earlier probes | one `Project::stat` probe per budget unit (≤ 2 per provider call); else unknown |
//! | `glob`, `package_files` | a listing of the package directory (`find_files("<pkg>/**")`, cached per project generation, ≤ [`LISTINGS_KEPT`]; directories precomputed per listing) | one listing per call, only in projects whose walk was measured cheap ([`FindCost`], [`EDITOR_FIND_MAX_MS`]), else unknown; a truncated listing, or one missing a file known to exist (the document, known BUILD files: the host's disk walk may stop early), is unknown; an empty glob whose literal directory exists but is not listed (git-ignored) is unknown |
//! | `target_labels` | the engine's `TargetIndex` (synced/queried targets; same-package targets as `:name`) | empty |
//! | `bzl_labels` | `.bzl` files of the [`BuildIndex`] with their package | empty |
//! | `builtins` | `gd_builtins::builtins(version)` once the warm-up loaded it, else an empty set (= unknown) | — |
//! | `bazel_version` | `bazel info release`, else the workspace's `.bazelversion` (one read, cached) | `None` |
//! | `file_label` | path + [`BuildIndex`] only (§4.7.6; no repository mapping) | the file's directory as package |
//! | `is_loaded_elsewhere` | always `true` (unknown: a project-wide loads index has no budget-safe equivalent) | — |
//!
//! Probe and listing caches are dropped when the project's generation changes (any file-system change); parsed
//! files and `.bazelversion` are invalidated by `files-changed` (`editor::on_files_changed`).

use crate::buildindex::{BuildIndex, Known};
use crate::doccache::DocCache;
use gd_builtins::Builtins;
use gd_core::{BazelVersion, DirEntry, Vfs, paths};
use gd_index::TargetIndex;
use gd_label::glob::GlobSpec;
use gd_label::{BUILD_FILES, RepoMapping, Resolved, Resolver, WORKSPACE_FILES};
use gd_starlark_sema::{TargetHint, World};
use gd_starlark_syntax::Parse;
use openidea_plugin::{Error, FileKind, Project, TextQuery, host};
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// Parsed files kept (§3.3).
pub const CAPACITY: usize = 256;
/// Files larger than this are not parsed by editor calls (unknown instead): parsing 1 MiB takes ≈ 20 ms native,
/// ≈ 100 ms in wasm, and a provider call may read two files within its 500 ms hard limit (§3.2).
pub const MAX_READ_BYTES: usize = 1 << 20;
/// Text bytes the parsed-file cache keeps in total (parses are several times larger than their text; the instance has
/// 256 MiB of linear memory, §3.2).
pub const CACHE_BYTES: usize = 16 << 20;
/// Files listed per package directory; a listing of this size is truncated (unknown).
pub const LISTING_CAP: u32 = 5_000;
/// Package listings kept per generation (each ≤ [`LISTING_CAP`] paths, ≈ 0.5 MiB).
pub const LISTINGS_KEPT: usize = 32;

/// A host answer that is not available (denied, failed, outside the grants): callers treat it as *unknown*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoAnswer;

/// Host file access used by the world and the BUILD index (the SDK implementation is [`ProjectFs`]; tests use an
/// in-memory one).
pub trait HostFs {
    /// Absolute project root (`None` = no project).
    fn root(&self) -> Option<&str>;
    /// Text of a file: `Ok(None)` = absent.
    fn read(&self, abs: &str) -> Result<Option<String>, NoAnswer>;
    /// `Ok(Some(is_dir))`, `Ok(None)` = absent.
    fn stat(&self, abs: &str) -> Result<Option<bool>, NoAnswer>;
    /// Files whose root-relative path matches `glob`, as absolute paths (at most `limit`).
    fn find(&self, glob: &str, limit: u32) -> Result<Vec<String>, NoAnswer>;
    /// The project's file-system generation (changes with every file-system change).
    fn generation(&self) -> Option<u64>;
    /// Files (absolute, distinct, sorted) containing `word` as a whole word (case-sensitive), among the files
    /// matching one of `include` (root-relative globs); at most `limit` hits are considered.
    fn search_files(&self, _word: &str, _include: &[&str], _limit: u32) -> Result<Vec<String>, NoAnswer> {
        Err(NoAnswer)
    }
    /// Whether [`HostFs::find`] is known to be cheap enough for an editor call (500 ms hard deadline, the instance is
    /// killed past it). In-memory file systems are; [`ProjectFs`] only after a measured project walk ([`FindCost`]).
    fn editor_find_ok(&self) -> bool {
        true
    }
}

/// Longest project walk (`find_files`, ms) after which editor calls may still list package directories.
///
/// The host answers `find_files` from its project index (a scan of every indexed path) or, without one, by walking
/// the disk from the project root (≤ 200 000 entries): the cost grows with the repository, not with the package, and
/// is ≈ 1.5 s on a 1M-target repository — three times the 500 ms an editor call may take before the host kills the
/// instance ("timed out after 500ms", the crash loop of the v3 release gate F-1). Editor calls therefore list only
/// in projects whose walk was measured below this (by the warm-up's BUILD-index globs, which run in timer calls with
/// a 5 s budget); elsewhere globs and package files stay unknown (no `glob-empty` diagnostics, no file completion).
pub const EDITOR_FIND_MAX_MS: u64 = 30;

/// Measured cost of `find_files` per project root, shared by every [`ProjectFs`] of the instance (each editor call
/// builds its own). `u64::MAX` = a project-wide glob came back truncated: a large project.
pub struct FindCost;

thread_local! {
    static FIND_COSTS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

impl FindCost {
    /// Records a `find_files` of `root` that took `ms`; `truncated` = it returned its limit. Only project-wide globs
    /// (`**/…`) say how large the project is: a truncated package listing is just a large package.
    pub fn note(root: &str, glob: &str, ms: u64, truncated: bool) {
        let project_wide = glob.starts_with("**");
        let ms = if truncated && project_wide { u64::MAX } else { ms };
        FIND_COSTS.with(|c| {
            let mut c = c.borrow_mut();
            // A package listing may only raise the cost (it is no measure of a full walk when it is fast).
            match c.get_mut(root) {
                Some(v) if !project_wide => *v = (*v).max(ms),
                Some(v) => *v = ms,
                None if project_wide || ms > EDITOR_FIND_MAX_MS => {
                    c.insert(root.to_string(), ms);
                }
                None => {}
            }
        });
    }

    /// The last measured cost of `root` (`None` = not measured yet).
    pub fn of(root: &str) -> Option<u64> {
        FIND_COSTS.with(|c| c.borrow().get(root).copied())
    }

    /// Whether editor calls may run `find_files` in `root`: only after a measurement at most [`EDITOR_FIND_MAX_MS`].
    pub fn editor_ok(root: &str) -> bool {
        Self::of(root).is_some_and(|ms| ms <= EDITOR_FIND_MAX_MS)
    }

    /// Forgets `root` (project closed).
    pub fn forget(root: &str) {
        FIND_COSTS.with(|c| c.borrow_mut().remove(root));
    }
}

fn not_found_is_absent<T>(r: Result<T, Error>) -> Result<Option<T>, NoAnswer> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Error::NotFound(_)) => Ok(None),
        Err(_) => Err(NoAnswer),
    }
}

/// [`HostFs`] over an SDK project: `Project::{read_file, stat, find_files, generation}` inside the root,
/// `host::fs::{read_file, stat}` outside it (only with an `fs.read:` grant; otherwise unknown).
pub struct ProjectFs {
    project: Project,
    root: String,
}

impl ProjectFs {
    /// The project containing an absolute document path.
    pub fn of_path(abs: &str) -> Option<Self> {
        let project = host::project_of(abs)?;
        let root = paths::normalize(&project.root().ok()?);
        Some(Self { project, root })
    }

    /// The open project whose root is `root`.
    pub fn for_root(root: &str) -> Option<Self> {
        let want = paths::normalize(root);
        let project =
            host::projects().ok()?.into_iter().find(|p| p.root().is_ok_and(|r| paths::normalize(&r) == want))?;
        Some(Self { project, root: want })
    }

    /// The SDK project.
    pub fn project(&self) -> &Project {
        &self.project
    }

    fn inside(&self, abs: &str) -> bool {
        paths::is_within(&self.root, abs)
    }
}

fn stat_kind(kind: FileKind) -> Result<bool, NoAnswer> {
    match kind {
        FileKind::Directory => Ok(true),
        FileKind::File => Ok(false),
        // A symlink may point anywhere; other kinds are not files a label can name.
        FileKind::Symlink | FileKind::Other => Err(NoAnswer),
    }
}

impl HostFs for ProjectFs {
    fn root(&self) -> Option<&str> {
        Some(&self.root)
    }
    fn read(&self, abs: &str) -> Result<Option<String>, NoAnswer> {
        if self.inside(abs) {
            not_found_is_absent(self.project.read_file(abs))
        } else {
            not_found_is_absent(host::fs::read_file(abs))
        }
    }
    fn stat(&self, abs: &str) -> Result<Option<bool>, NoAnswer> {
        let st = if self.inside(abs) { self.project.stat(abs) } else { host::fs::stat(abs) };
        match not_found_is_absent(st)? {
            Some(s) => stat_kind(s.kind).map(Some),
            None => Ok(None),
        }
    }
    fn find(&self, glob: &str, limit: u32) -> Result<Vec<String>, NoAnswer> {
        let start = crate::hostio::now_ms();
        let found = self.project.find_files(glob, limit);
        let ms = crate::hostio::now_ms().saturating_sub(start);
        let truncated = found.as_ref().is_ok_and(|v| v.len() >= limit as usize);
        FindCost::note(&self.root, glob, ms, truncated);
        found.map(|v| v.iter().map(|p| paths::normalize(p)).collect()).map_err(|_| NoAnswer)
    }
    fn editor_find_ok(&self) -> bool {
        FindCost::editor_ok(&self.root)
    }
    fn generation(&self) -> Option<u64> {
        self.project.generation().ok()
    }
    fn search_files(&self, word: &str, include: &[&str], limit: u32) -> Result<Vec<String>, NoAnswer> {
        let q = TextQuery {
            pattern: word.to_string(),
            regex: false,
            case_sensitive: true,
            whole_word: true,
            include: include.iter().map(|g| (*g).to_string()).collect(),
            exclude: Vec::new(),
        };
        let found = self.project.search_text(&q, limit).map_err(|_| NoAnswer)?;
        let mut files: Vec<String> = found.matches.iter().map(|m| paths::normalize(&m.location.path)).collect();
        files.sort();
        files.dedup();
        Ok(files)
    }
}

/// [`HostFs`] for a document outside every project: nothing is known.
pub struct NullFs;

impl HostFs for NullFs {
    fn root(&self) -> Option<&str> {
        None
    }
    fn read(&self, _abs: &str) -> Result<Option<String>, NoAnswer> {
        Err(NoAnswer)
    }
    fn stat(&self, _abs: &str) -> Result<Option<bool>, NoAnswer> {
        Err(NoAnswer)
    }
    fn find(&self, _glob: &str, _limit: u32) -> Result<Vec<String>, NoAnswer> {
        Err(NoAnswer)
    }
    fn generation(&self) -> Option<u64> {
        None
    }
}

/// Host calls one editor call may make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// File reads.
    pub reads: u32,
    /// `stat` probes.
    pub probes: u32,
    /// Directory listings (`find_files`).
    pub finds: u32,
    /// Bytes of text read and parsed.
    pub bytes: usize,
}

impl Budget {
    /// Providers and the syntax provider (50 ms soft / 500 ms hard, §3.2).
    pub const PROVIDER: Budget = Budget { reads: 2, probes: 2, finds: 1, bytes: 2 * MAX_READ_BYTES };
    /// Rename and code-action resolution (5 s budget, §3.2; ≈ 16 MiB parse ≈ 1.5 s in wasm).
    pub const LONG: Budget = Budget { reads: 400, probes: 400, finds: 8, bytes: 16 * MAX_READ_BYTES };
    /// The document indexer: no host calls (O(file), §4.7.6).
    pub const NONE: Budget = Budget { reads: 0, probes: 0, finds: 0, bytes: 0 };
}

/// The files of one package directory (recursive, incl. sub-packages), from one `find_files`, with what a glob needs
/// precomputed: the directories, and which files and directories belong to the package (no sub-package directory
/// between). [`Listing::expand`] then matches every entry against the patterns once: linear in the listing, without
/// host calls or allocations per directory (expanding through `gd_label::glob` over a `MemVfs` scanned every path per
/// `list_dir`, ≈ 80 ms for one `**` glob over 5000 files).
struct Listing {
    /// The package directory (absolute).
    dir: String,
    /// Absolute paths, sorted.
    files: Vec<String>,
    /// Directories strictly below `dir` holding listed files (absolute), sorted.
    dirs: Vec<String>,
    /// Per file: no sub-package directory between `dir` and the file.
    file_in_package: Vec<bool>,
    /// Per directory: neither it nor a directory between `dir` and it is a sub-package.
    dir_in_package: Vec<bool>,
}

impl Listing {
    fn new(dir: &str, mut files: Vec<String>) -> Self {
        files.retain(|f| f != dir && paths::is_within(dir, f));
        files.sort_unstable();
        files.dedup();
        let mut dir_set: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for f in &files {
            let mut cur = paths::parent(f);
            while let Some(d) = cur {
                if d == dir || !dir_set.insert(d) {
                    break;
                }
                cur = paths::parent(d);
            }
        }
        let mut dirs: Vec<String> = dir_set.into_iter().map(str::to_string).collect();
        dirs.sort_unstable();
        let listed = |f: &str| files.binary_search_by(|x| x.as_str().cmp(f)).is_ok();
        // Parents sort before their children, so each directory's parent is decided first.
        let mut dir_in_package: Vec<bool> = Vec::with_capacity(dirs.len());
        for d in &dirs {
            let is_package = BUILD_FILES.iter().any(|n| listed(&paths::join(d, n)));
            let parent_ok = match paths::parent(d) {
                Some(p) if p != dir => {
                    dirs.binary_search_by(|x| x.as_str().cmp(p)).ok().and_then(|i| dir_in_package.get(i)).copied()
                }
                _ => Some(true),
            };
            dir_in_package.push(!is_package && parent_ok == Some(true));
        }
        let in_package = |d: Option<&str>| match d {
            Some(p) if p != dir => {
                dirs.binary_search_by(|x| x.as_str().cmp(p)).ok().and_then(|i| dir_in_package.get(i)).copied()
                    == Some(true)
            }
            _ => true,
        };
        let file_in_package = files.iter().map(|f| in_package(paths::parent(f))).collect();
        Listing { dir: dir.to_string(), files, dirs, file_in_package, dir_in_package }
    }

    /// HG/Bazel glob expansion over the listing (`gd_label::glob::try_expand` semantics: patterns are validated,
    /// `**` spans zero or more directories, only the last pattern segment matches a file, directories are results
    /// unless `exclude_directories`, sub-packages are not entered), as sorted package-relative paths.
    fn expand(&self, spec: &GlobSpec) -> Vec<String> {
        fn split(ps: &[String]) -> Vec<Vec<&str>> {
            ps.iter()
                .filter(|p| gd_label::glob::validate_pattern(p).is_none())
                .map(|p| p.split('/').collect())
                .collect()
        }
        let (include, exclude) = (split(&spec.include), split(&spec.exclude));
        if include.is_empty() {
            return Vec::new();
        }
        let files = self.files.iter().zip(&self.file_in_package).map(|(p, ok)| (p, ok, false));
        let dirs = self.dirs.iter().zip(&self.dir_in_package).map(|(p, ok)| (p, ok, true));
        let dirs = dirs.take(if spec.exclude_directories { 0 } else { usize::MAX });
        let mut out: Vec<&str> = Vec::new();
        let mut segs: Vec<&str> = Vec::new();
        let mut dp: Vec<bool> = Vec::new();
        for (abs, ok, is_dir) in files.chain(dirs) {
            let Some(rel) = paths::strip_root(&self.dir, abs).filter(|_| *ok) else { continue };
            segs.clear();
            segs.extend(rel.split('/'));
            if include.iter().any(|p| path_matches(p, &segs, is_dir, &mut dp))
                && !exclude.iter().any(|p| path_matches(p, &segs, is_dir, &mut dp))
            {
                out.push(rel);
            }
        }
        if !spec.exclude_directories {
            out.sort_unstable();
        }
        out.into_iter().map(str::to_string).collect()
    }
}

/// Whether a package-relative path (segments) matches a pattern (segments): `**` spans zero or more directories; a
/// file's name must be matched by the last pattern segment (`x.txt/**` does not match the file `x.txt`; a last `**`
/// matches any file below), a directory may be followed by `**` segments matching nothing. `dp` is scratch space.
fn path_matches(pattern: &[&str], path: &[&str], is_dir: bool, dp: &mut Vec<bool>) -> bool {
    let (dirs, last, pat) = if is_dir {
        (path, None, pattern)
    } else {
        let (Some((name, dirs)), Some((lp, pat))) = (path.split_last(), pattern.split_last()) else { return false };
        // A last `**` also spans the file's directories: the whole pattern has to match them.
        (dirs, Some((*lp, *name)), if *lp == "**" { pattern } else { pat })
    };
    if let Some((lp, name)) = last
        && !segment_matches(lp, name)
    {
        return false;
    }
    // dp[j]: the pattern so far matches the first j directory segments.
    dp.clear();
    dp.resize(dirs.len() + 1, false);
    if let Some(first) = dp.first_mut() {
        *first = true;
    }
    for p in pat {
        if *p == "**" {
            let mut any = false;
            for v in dp.iter_mut() {
                any |= *v;
                *v = any;
            }
        } else {
            for j in (1..dp.len()).rev() {
                let prev = dp.get(j - 1).copied().unwrap_or(false);
                let m = prev && dirs.get(j - 1).is_some_and(|d| segment_matches(p, d));
                if let Some(v) = dp.get_mut(j) {
                    *v = m;
                }
            }
            if let Some(first) = dp.first_mut() {
                *first = false;
            }
        }
    }
    dp.last().copied().unwrap_or(false)
}

/// HG `partMatches` for one segment, without allocating: `*`/`**` match any name, a literal segment only itself, a
/// wildcard pattern not starting with `.` no name starting with `.`.
fn segment_matches(pattern: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if pattern == "*" || pattern == "**" {
        return true;
    }
    if !pattern.contains(['*', '?']) {
        return pattern == name;
    }
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    wildcard_matches(pattern.as_bytes(), name.as_bytes())
}

/// `*` = any run of characters, `?` = one character (UTF-8 aware), iterative backtracking.
fn wildcard_matches(p: &[u8], t: &[u8]) -> bool {
    let char_len = |i: usize| match t.get(i) {
        Some(b) if *b < 0x80 => 1,
        Some(b) if *b < 0xe0 => 2,
        Some(b) if *b < 0xf0 => 3,
        _ => 4,
    };
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some(b'*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(b'?') => {
                pi += 1;
                ti += char_len(ti);
            }
            Some(c) if t.get(ti) == Some(c) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    let next = st + char_len(st);
                    (pi, ti) = (sp + 1, next);
                    star = Some((sp, next));
                }
                None => return false,
            },
        }
    }
    p.get(pi..).is_some_and(|rest| rest.iter().all(|&c| c == b'*'))
}

/// A file's text and parse, as `World::read_parsed` returns it.
pub type Parsed = Rc<(String, Parse)>;

/// Parsed BUILD/`.bzl` files of other documents and per-generation probe/listing caches (§3.3).
#[derive(Default)]
pub struct WorldCache {
    /// `abs → (last use, parse)`; `None` = known absent.
    files: HashMap<String, (u64, Option<Parsed>)>,
    /// Text bytes of the cached parses (≤ [`CACHE_BYTES`]).
    bytes: usize,
    clock: u64,
    /// `abs → Some(is_dir)` / `None` = absent (dropped when the generation changes).
    probes: HashMap<String, Option<bool>>,
    /// Package directory → listing (`None` = truncated/unknown).
    listings: HashMap<String, Option<Rc<Listing>>>,
    /// Project root → generation the probes/listings belong to.
    generations: HashMap<String, u64>,
    /// Workspace root → parsed `.bazelversion`.
    versions: HashMap<String, Option<BazelVersion>>,
}

impl WorldCache {
    /// Drops probes and listings of `root` when its generation changed.
    pub fn sync_generation(&mut self, root: &str, generation: Option<u64>) {
        let Some(g) = generation else { return };
        if self.generations.get(root) == Some(&g) {
            return;
        }
        self.generations.insert(root.to_string(), g);
        self.probes.retain(|p, _| !paths::is_within(root, p));
        self.listings.retain(|p, _| !paths::is_within(root, p));
    }

    /// Forgets everything known about `abs` (a created, modified or removed file).
    pub fn invalidate(&mut self, abs: &str) {
        let abs = paths::normalize(abs);
        self.remove_file(&abs);
        self.probes.remove(&abs);
        if let Some(dir) = paths::parent(&abs) {
            // A created file creates its directories; drop negative probes of the ancestors.
            let mut cur = Some(dir);
            while let Some(d) = cur {
                if self.probes.get(d).is_some_and(Option::is_none) {
                    self.probes.remove(d);
                }
                cur = paths::parent(d);
            }
            self.versions.remove(dir);
        }
        self.listings.retain(|d, _| !paths::is_within(d, &abs));
    }

    /// Drops everything below `root` (project closed).
    pub fn forget_root(&mut self, root: &str) {
        self.files.retain(|p, _| !paths::is_within(root, p));
        self.bytes = self.files.values().filter_map(|(_, v)| v.as_ref()).map(|v| v.0.len()).sum();
        self.probes.retain(|p, _| !paths::is_within(root, p));
        self.listings.retain(|p, _| !paths::is_within(root, p));
        self.versions.retain(|p, _| !paths::is_within(root, p));
        self.generations.remove(root);
        FindCost::forget(root);
    }

    /// Number of cached file entries.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// No file entry is cached.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    fn get_file(&mut self, abs: &str) -> Option<Option<Rc<(String, Parse)>>> {
        self.clock += 1;
        let now = self.clock;
        let (used, v) = self.files.get_mut(abs)?;
        *used = now;
        Some(v.clone())
    }

    fn remove_file(&mut self, abs: &str) {
        if let Some((_, Some(v))) = self.files.remove(abs) {
            self.bytes = self.bytes.saturating_sub(v.0.len());
        }
    }

    /// Text bytes of the cached parses.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn put_file(&mut self, abs: &str, v: Option<Rc<(String, Parse)>>) {
        self.clock += 1;
        self.remove_file(abs);
        let size = v.as_ref().map_or(0, |v| v.0.len());
        // Least recently used first, until both the entry and the byte caps hold.
        while !self.files.is_empty() && (self.files.len() >= CAPACITY || self.bytes + size > CACHE_BYTES) {
            let Some(oldest) = self.files.iter().min_by_key(|(_, (u, _))| *u).map(|(k, _)| k.clone()) else { break };
            self.remove_file(&oldest);
        }
        self.bytes += size;
        self.files.insert(abs.to_string(), (self.clock, v));
    }
}

/// An empty builtins set: "unknown" for sema (before the warm-up loaded the real data, §3.6).
pub fn empty_builtins() -> &'static Builtins {
    static EMPTY: std::sync::OnceLock<Builtins> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Builtins::from_functions("", Vec::new()))
}

/// What the engine knows about the document's project (all optional). In daemon mode (docs/DESIGN-v3-daemon.md
/// §6.4) the local engine has no project for the root and [`Facts::remote`] routes index questions to the daemon's
/// editor caches instead.
#[derive(Default, Clone)]
pub struct Facts<'a> {
    /// `bazel info workspace` (else the project root is assumed).
    pub workspace_root: Option<&'a str>,
    /// The target index.
    pub index: Option<&'a TargetIndex>,
    /// The repository mapping of the last sync.
    pub mapping: Option<&'a RepoMapping>,
    /// `bazel info output_base`.
    pub output_base: Option<&'a str>,
    /// `bazel info release`.
    pub release: Option<&'a BazelVersion>,
    /// `incompatible_disallow_empty_glob` of `bazel info starlark-semantics` (`None` = not reported).
    pub disallow_empty_glob: Option<bool>,
    /// Daemon mode: the root's daemon client (v3, WP25).
    pub remote: Option<crate::daemon::Route>,
}

impl<'a> Facts<'a> {
    /// The facts of the engine's project `root` (empty when the engine does not know it), plus the daemon route of a
    /// daemon-mode root.
    pub fn of(engine: &'a gd_engine::Engine, root: Option<&str>) -> Self {
        let remote = root.and_then(crate::daemon::route_for);
        let Some(s) = root.and_then(|r| engine.project(r)) else { return Facts { remote, ..Facts::default() } };
        Facts {
            workspace_root: s.workspace_root.as_deref(),
            index: if remote.is_some() { None } else { Some(&s.index) },
            mapping: Some(&s.repo_mapping),
            output_base: s.info.as_ref().map(|i| i.output_base.as_str()).filter(|o| !o.is_empty()),
            release: s.info.as_ref().and_then(|i| i.release.as_ref()),
            disallow_empty_glob: s.info.as_ref().and_then(|i| i.semantics.disallow_empty_glob),
            remote,
        }
    }
}

/// The daemon side of one editor call's world (§6.4): the root's client and the call's [`EditorCall`] (8 ms IPC
/// budget, one blocking RPC). Every answer comes from the editor caches; a miss is *unknown*.
///
/// [`EditorCall`]: crate::daemon::cache::EditorCall
pub struct RemoteWorld {
    route: crate::daemon::Route,
    call: RefCell<crate::daemon::cache::EditorCall>,
}

impl RemoteWorld {
    /// The world's view of `route` for one provider call.
    pub fn new(route: crate::daemon::Route) -> Self {
        RemoteWorld { route, call: RefCell::new(crate::daemon::cache::EditorCall::new()) }
    }

    /// IPC wait spent by this call (µs) and its blocking RPCs.
    pub fn spent(&self) -> (u64, u32) {
        let c = self.call.borrow();
        (c.budget.spent_us(), c.blocking)
    }

    fn lookup<T>(
        &self,
        key: crate::daemon::cache::FillKey,
        get: impl Fn(&mut crate::daemon::cache::Caches) -> Option<T>,
    ) -> Option<T> {
        let mut call = self.call.borrow_mut();
        let mut core = self.route.client.0.try_borrow_mut().ok()?;
        crate::daemon::cache::lookup(&mut core, &mut call, key, get).ready()
    }

    /// Directory state of a workspace-relative directory (`None` = unknown).
    pub fn dir_state(&self, rel: &str) -> Option<gd_index::DirState> {
        let rel = rel.to_string();
        self.lookup(crate::daemon::cache::FillKey::Dirs(vec![rel.clone()]), |c| c.dirs.get(&rel).cloned())
            .filter(|d| !matches!(d, gd_index::DirState::Unknown))
    }

    /// What `label` written in package `from_pkg` names (`None` = unknown).
    pub fn resolution(&self, from_pkg: &str, label: &str) -> Option<gd_index::Resolution> {
        let key = crate::daemon::cache::res_key(from_pkg, label);
        let fill =
            crate::daemon::cache::FillKey::Resolve { from_pkg: from_pkg.to_string(), labels: vec![label.to_string()] };
        self.lookup(fill, |c| c.resolutions.get(&key).cloned()).filter(|r| !matches!(r, gd_index::Resolution::Unknown))
    }

    /// Label completions of `prefix` typed in `from_pkg`.
    pub fn completions(&self, prefix: &str, from_pkg: &str) -> Option<gd_index::Completions> {
        self.complete(prefix, from_pkg, gd_index::CompleteMode::Labels)
    }

    /// Completions of `prefix` typed in `from_pkg` in `mode` (`label.complete`).
    pub fn complete(
        &self,
        prefix: &str,
        from_pkg: &str,
        mode: gd_index::CompleteMode,
    ) -> Option<gd_index::Completions> {
        let key = crate::daemon::cache::CompleteKey {
            prefix: prefix.to_string(),
            from_pkg: from_pkg.to_string(),
            mode: crate::daemon::cache::mode_tag(mode),
        };
        self.lookup(crate::daemon::cache::FillKey::Complete(key.clone()), |c| c.completions.get(&key).cloned())
    }

    /// Fire-and-forget `buildfile.prefetch` of a BUILD/.bzl file (workspace-relative), once while its facts are
    /// cached (§6.4 prefetch trigger "document open of a BUILD file").
    pub fn prefetch(&self, rel: &str) {
        let Ok(mut core) = self.route.client.0.try_borrow_mut() else { return };
        if core.caches.facts.contains(&rel.to_string()) {
            return;
        }
        let mut call = self.call.borrow_mut();
        crate::daemon::cache::prefetch(
            &mut core,
            crate::daemon::cache::FillKey::Prefetch(rel.to_string()),
            &mut call.budget,
        );
    }
}

/// The world of one editor call on one document.
pub struct SdkWorld<'a> {
    path: String,
    text: &'a str,
    root: Option<String>,
    ws_root: Option<String>,
    builtins: &'a Builtins,
    facts: Facts<'a>,
    remote: Option<RemoteWorld>,
    mapping: Cow<'a, RepoMapping>,
    docs: &'a DocCache,
    build_index: &'a BuildIndex,
    cache: RefCell<&'a mut WorldCache>,
    fs: &'a dyn HostFs,
    budget: Cell<Budget>,
    version: OnceCell<Option<BazelVersion>>,
}

/// Inputs of [`SdkWorld::new`] that come from the plugin state.
pub struct Shared<'a> {
    /// Open documents.
    pub docs: &'a DocCache,
    /// BUILD index.
    pub build_index: &'a BuildIndex,
    /// Parsed-file cache.
    pub cache: &'a mut WorldCache,
    /// Builtins (empty before the warm-up).
    pub builtins: &'a Builtins,
}

impl<'a> SdkWorld<'a> {
    /// The world of the document `path` with `text`.
    pub fn new(
        path: &str,
        text: &'a str,
        facts: Facts<'a>,
        shared: Shared<'a>,
        fs: &'a dyn HostFs,
        budget: Budget,
    ) -> Self {
        let path = paths::normalize(path);
        let root = fs.root().map(paths::normalize);
        shared.cache.sync_generation(root.as_deref().unwrap_or(""), fs.generation());
        let ws_root = facts
            .workspace_root
            .map(paths::normalize)
            .or_else(|| facts.remote.as_ref().map(|r| paths::normalize(&r.ws_root)))
            .or_else(|| root.clone());
        let remote = facts.remote.clone().map(RemoteWorld::new);
        if let (Some(r), Some(ws)) = (&remote, &ws_root)
            && let Some(rel) = paths::strip_root(ws, &path)
            && (BUILD_FILES.contains(&paths::file_name(rel)) || rel.ends_with(".bzl"))
        {
            r.prefetch(rel);
        }
        let mapping = match (facts.mapping, &ws_root) {
            (Some(m), _) if m.canonical_to_path.contains_key("") => Cow::Borrowed(m),
            (Some(m), Some(ws)) => {
                let mut m = m.clone();
                m.canonical_to_path.insert(String::new(), ws.clone());
                m.apparent_to_canonical.entry(String::new()).or_default();
                Cow::Owned(m)
            }
            (Some(m), None) => Cow::Borrowed(m),
            (None, Some(ws)) => Cow::Owned(RepoMapping::main_only(ws)),
            (None, None) => Cow::Owned(RepoMapping {
                mode: gd_label::RepoMode::Unknown,
                apparent_to_canonical: std::collections::BTreeMap::from([(String::new(), String::new())]),
                canonical_to_path: std::collections::BTreeMap::new(),
                local_repos: std::collections::BTreeSet::new(),
            }),
        };
        SdkWorld {
            path,
            text,
            root,
            ws_root,
            builtins: shared.builtins,
            facts,
            remote,
            mapping,
            docs: shared.docs,
            build_index: shared.build_index,
            cache: RefCell::new(shared.cache),
            fs,
            budget: Cell::new(budget),
            version: OnceCell::new(),
        }
    }

    /// The same world for another file of the project (rename: label edits in other files).
    pub fn for_other<'b>(&'b self, path: &str, text: &'b str) -> OtherWorld<'b, 'a> {
        OtherWorld { base: self, path: paths::normalize(path), text }
    }

    /// The main repository root (workspace root, else the project root).
    pub fn workspace_root(&self) -> Option<&str> {
        self.ws_root.as_deref()
    }

    /// The budget left.
    pub fn budget_left(&self) -> Budget {
        self.budget.get()
    }

    /// Reads and parses another file through the caches (the [`World::read_parsed`] implementation).
    pub fn parsed(&self, abs: &str) -> Option<Rc<(String, Parse)>> {
        self.parsed_impl(abs, true)
    }

    /// [`SdkWorld::parsed`] for a file the host just reported (e.g. a text-search hit): the BUILD index's negative
    /// knowledge, which may lag behind `files-changed`, is not consulted.
    pub fn parsed_found(&self, abs: &str) -> Option<Rc<(String, Parse)>> {
        self.parsed_impl(abs, false)
    }

    fn parsed_impl(&self, abs: &str, trust_index: bool) -> Option<Rc<(String, Parse)>> {
        let abs = paths::normalize(abs);
        if let Some(d) = self.docs.latest(&abs) {
            return Some(d.src.clone());
        }
        if let Some(v) = self.cache.borrow_mut().get_file(&abs)
            && (v.is_some() || trust_index)
        {
            return v;
        }
        if trust_index && self.known_file(&abs) == Some(false) {
            self.cache.borrow_mut().put_file(&abs, None);
            return None;
        }
        let mut b = self.budget.get();
        if b.reads == 0 || b.bytes == 0 {
            return None;
        }
        b.reads -= 1;
        self.budget.set(b);
        match self.fs.read(&abs) {
            Ok(Some(text)) if text.len() <= MAX_READ_BYTES && text.len() <= b.bytes => {
                b.bytes -= text.len();
                self.budget.set(b);
                let p = gd_starlark_syntax::parse(&text);
                let rc = Rc::new((text, p));
                self.cache.borrow_mut().put_file(&abs, Some(rc.clone()));
                Some(rc)
            }
            Ok(Some(_)) | Err(NoAnswer) => None,
            Ok(None) => {
                self.cache.borrow_mut().put_file(&abs, None);
                None
            }
        }
    }

    fn root_index(&self, abs: &str) -> Option<&crate::buildindex::RootIndex> {
        self.build_index.root_for(abs)
    }

    /// Workspace-relative path of `abs` (main repository only).
    fn ws_rel<'p>(&self, abs: &'p str) -> Option<&'p str> {
        paths::strip_root(self.ws_root.as_deref()?, abs)
    }

    /// Definite knowledge whether `abs` is a regular file, without host calls (daemon mode: also the daemon's
    /// editor caches).
    fn known_file(&self, abs: &str) -> Option<bool> {
        self.known_file_local(abs).or_else(|| self.remote_file(abs))
    }

    /// [`SdkWorld::known_file`] from local knowledge only.
    fn known_file_local(&self, abs: &str) -> Option<bool> {
        if abs == self.path || self.docs.latest(abs).is_some() {
            return Some(true);
        }
        if let Some((_, v)) = self.cache.borrow().files.get(abs) {
            return Some(v.is_some());
        }
        if let Some(p) = self.cache.borrow().probes.get(abs) {
            return Some(matches!(p, Some(false)));
        }
        if let Some(r) = self.root_index(abs)
            && let Some(k) = r.file(abs).as_option()
        {
            return Some(k);
        }
        if let Some(k) = self.outside_root_marker(abs) {
            return Some(k);
        }
        if let (Some(idx), Some(rel)) = (self.facts.index, self.ws_rel(abs))
            && !rel.is_empty()
            && !idx.targets_for_file(rel).is_empty()
        {
            return Some(true);
        }
        None
    }

    /// Daemon mode: what the directory-state cache says about a file — the BUILD file of a package exists, nothing
    /// exists in a missing directory (§6.4; misses are unknown).
    fn remote_file(&self, abs: &str) -> Option<bool> {
        let r = self.remote.as_ref()?;
        let rel = self.ws_rel(abs)?;
        let (dir, name) = match rel.rsplit_once('/') {
            Some((d, n)) => (d, n),
            None => ("", rel),
        };
        // The daemon's directory states say nothing about repository markers.
        if WORKSPACE_FILES.contains(&name) || name == gd_label::REPO_MARKER {
            return None;
        }
        match r.dir_state(dir)? {
            gd_index::DirState::Package { build_file } if build_file == rel || build_file == name => Some(true),
            // Bazel reads BUILD.bazel when both exist: a package whose BUILD file is `BUILD` has no BUILD.bazel.
            gd_index::DirState::Package { build_file }
                if name == "BUILD.bazel" && paths::file_name(&build_file) == "BUILD" =>
            {
                Some(false)
            }
            gd_index::DirState::Missing => Some(false),
            gd_index::DirState::Package { .. } if !BUILD_FILES.contains(&name) => {
                // A name in an indexed package: the daemon knows whether it is a source file (Bazel forbids a rule and
                // a file of the same name, so a target means "no file").
                match r.resolution(dir, &format!(":{name}"))? {
                    gd_index::Resolution::File => Some(true),
                    gd_index::Resolution::Target { .. } => Some(false),
                    // `Missing` = no target and no *indexed* source: an un-indexed file (an extensionless `LICENSE`,
                    // a file created after the last query) may still exist. The file view decides (probe or unknown).
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Daemon mode: the directory-state cache (`package.lookup`, §6.4).
    fn remote_dir(&self, abs: &str) -> Option<bool> {
        let r = self.remote.as_ref()?;
        let rel = self.ws_rel(abs)?;
        match r.dir_state(rel)? {
            gd_index::DirState::Package { .. } | gd_index::DirState::Dir { .. } => Some(true),
            gd_index::DirState::Missing => Some(false),
            gd_index::DirState::Unknown => None,
        }
    }

    /// The daemon's view of the editor call (tests: IPC wait and blocking RPCs of this call).
    pub fn remote(&self) -> Option<&RemoteWorld> {
        self.remote.as_ref()
    }

    /// Markers above the project root, when the project root is below the workspace root (`bazel info workspace`):
    /// the workspace root has one (reported as `MODULE.bazel`, the first name the repository-root search asks for),
    /// the directories in between have none.
    fn outside_root_marker(&self, abs: &str) -> Option<bool> {
        let (root, ws) = (self.root.as_deref()?, self.ws_root.as_deref()?);
        if root == ws || !paths::is_within(ws, root) || paths::is_within(root, abs) {
            return None;
        }
        let name = paths::file_name(abs);
        if !(WORKSPACE_FILES.contains(&name) || name == gd_label::REPO_MARKER) {
            return None;
        }
        let dir = paths::parent(abs)?;
        if dir == ws {
            return Some(name == "MODULE.bazel");
        }
        (paths::is_within(ws, dir) && paths::is_within(dir, root)).then_some(false)
    }

    /// Definite knowledge whether `abs` is a directory, without host calls.
    fn known_dir(&self, abs: &str) -> Option<bool> {
        if let Some(r) = self.root_index(abs)
            && r.dir(abs) == Known::Yes
        {
            return Some(true);
        }
        if self.root.as_deref() == Some(abs) || self.ws_root.as_deref() == Some(abs) {
            return Some(true);
        }
        // Ancestors of the document, and the directories between the workspace root and the project root.
        if paths::is_within(abs, &self.path) && abs != self.path {
            return Some(true);
        }
        if let (Some(root), Some(ws)) = (self.root.as_deref(), self.ws_root.as_deref())
            && paths::is_within(ws, abs)
            && paths::is_within(abs, root)
        {
            return Some(true);
        }
        if let Some(p) = self.cache.borrow().probes.get(abs) {
            return Some(matches!(p, Some(true)));
        }
        if self.known_file_local(abs) == Some(true) {
            return Some(false);
        }
        self.remote_dir(abs)
    }

    /// A `stat` probe within the budget (cached until the generation changes).
    fn probe(&self, abs: &str) -> Option<Option<bool>> {
        let mut b = self.budget.get();
        if b.probes == 0 {
            return None;
        }
        b.probes -= 1;
        self.budget.set(b);
        let r = self.fs.stat(abs).ok()?;
        self.cache.borrow_mut().probes.insert(abs.to_string(), r);
        Some(r)
    }

    /// The listing of a package directory (recursive): cached, or one `find_files` within the budget.
    fn listing(&self, dir: &str) -> Option<Rc<Listing>> {
        let dir = paths::normalize(dir);
        if let Some(l) = self.cache.borrow().listings.get(&dir) {
            return l.clone();
        }
        let root = self.root.as_deref()?;
        let rel = paths::strip_root(root, &dir)?;
        let mut b = self.budget.get();
        if b.finds == 0 || !self.fs.editor_find_ok() {
            // Unknown, and not cached: a later call lists once the project walk is known to be cheap.
            return None;
        }
        b.finds -= 1;
        self.budget.set(b);
        let glob = if rel.is_empty() { "**".to_string() } else { format!("{}/**", escape_glob(rel)) };
        let listing = match self.fs.find(&glob, LISTING_CAP) {
            Ok(files) if files.len() < LISTING_CAP as usize => {
                let listing = Listing::new(&dir, files);
                self.listing_has_known_files(&listing, &dir).then(|| Rc::new(listing))
            }
            Ok(_) => None,
            Err(NoAnswer) => return None,
        };
        let mut cache = self.cache.borrow_mut();
        if cache.listings.len() >= LISTINGS_KEPT
            && let Some(evict) = cache.listings.keys().next().cloned()
        {
            cache.listings.remove(&evict);
        }
        cache.listings.insert(dir, listing.clone());
        listing
    }

    /// Whether a listing of `dir` holds every file below it the plugin knows to exist: the document itself and the
    /// BUILD files of the package and its sub-packages. The host does not say whether a `find_files` result is
    /// complete: without a project index it walks the disk from the root and silently stops after 200 000 entries
    /// (`MAX_WALK`), so a deep package may come back empty or partial. Such a listing is unknown, never a source of
    /// false `glob-empty` errors (a git-ignored known file makes it unknown too, which is the safe side).
    fn listing_has_known_files(&self, listing: &Listing, dir: &str) -> bool {
        let listed = |f: &str| listing.files.binary_search_by(|x| x.as_str().cmp(f)).is_ok();
        if paths::is_within(dir, &self.path) && self.path != dir && !listed(&self.path) {
            return false;
        }
        let Some(root) = self.root_index(dir) else { return true };
        if let (Known::Yes, Some(name)) = root.build_file_in(dir)
            && !listed(&paths::join(dir, name))
        {
            return false;
        }
        root.packages_below(dir).all(|pkg| match root.build_file_in(pkg) {
            (Known::Yes, Some(name)) => listed(&paths::join(pkg, name)),
            _ => true,
        })
    }

    /// Whether an empty glob result can be trusted: the host's listing skips git-ignored files, so an include pattern
    /// whose literal directory prefix (`gen/*.h` → `gen`) exists but shows no files in the listing (typically an
    /// ignored output directory) makes the result unknown. Existence is answered from knowledge or a budgeted probe;
    /// without an answer the result is unknown too (never a false `glob-empty` error).
    fn listing_sees_literal_dirs(&self, listing: &Listing, dir: &str, spec: &GlobSpec) -> bool {
        for pattern in &spec.include {
            let segs: Vec<&str> = pattern.split('/').collect();
            let literal: Vec<&str> = segs
                .iter()
                .take(segs.len().saturating_sub(1))
                .take_while(|s| !s.contains(['*', '?', '[', '{']))
                .copied()
                .collect();
            if literal.is_empty() {
                continue;
            }
            let sub = paths::join(dir, &literal.join("/"));
            if listing.files.iter().any(|f| paths::is_within(&sub, f)) {
                continue;
            }
            let exists = match self.known_dir(&sub) {
                Some(k) => Some(k),
                None => self.probe(&sub).map(|r| r == Some(true)),
            };
            if exists != Some(false) {
                return false;
            }
        }
        true
    }

    /// The document's own package (workspace-relative, `""` = root package).
    fn own_package(&self) -> Option<String> {
        let label = self.file_label(&self.path)?;
        let (pkg, _) = label.strip_prefix("@@//")?.rsplit_once(':')?;
        Some(pkg.to_string())
    }

    /// Daemon mode, when the file-system view left a label unknown: the daemon's resolution (`label.resolve`, §6.4).
    /// A file of the main repository resolves to its path. `Missing` (no target, no *indexed* source file) is a
    /// diagnostic only when the file view also says that no such file exists: the index cannot know un-indexed files
    /// (an extensionless `LICENSE` in `data`, a file created after the last query). Anything else stays unknown.
    fn remote_resolve(&self, label: &str, only_files: bool) -> Option<Resolved> {
        let r = self.remote.as_ref()?;
        let from_pkg = self.own_package().unwrap_or_default();
        match r.resolution(&from_pkg, label)? {
            gd_index::Resolution::Missing => {
                let file = self.remote_file_path(&from_pkg, label)?;
                match self.is_file(&file)? {
                    true => Some(Resolved::File(file)),
                    false => Some(Resolved::Unresolved(format!("{label} is not in the daemon's index"))),
                }
            }
            gd_index::Resolution::File => Some(Resolved::File(self.remote_file_path(&from_pkg, label)?)),
            gd_index::Resolution::Target { .. } if !only_files => {
                let pkg = crate::daemon::cache::label_package(&from_pkg, label);
                let name = label
                    .rsplit_once(':')
                    .map(|(_, n)| n.to_string())
                    .or_else(|| (!label.starts_with("//")).then(|| label.to_string()))
                    .or_else(|| pkg.rsplit('/').next().map(str::to_string))?;
                let gd_index::DirState::Package { build_file } = r.dir_state(&pkg)? else { return None };
                let ws = self.ws_root.as_deref()?;
                let build_file = if build_file.contains('/') || pkg.is_empty() {
                    paths::join(ws, &build_file)
                } else {
                    paths::join(&paths::join(ws, &pkg), &build_file)
                };
                Some(Resolved::Target { build_file, name })
            }
            _ => None,
        }
    }

    /// The path of the file `label` (written in `from_pkg`) names in the main repository; `None` for other
    /// repositories and labels without a target name.
    fn remote_file_path(&self, from_pkg: &str, label: &str) -> Option<String> {
        let pkg = crate::daemon::cache::label_package(from_pkg, label);
        let name = label.rsplit_once(':').map_or_else(|| if label.starts_with("//") { "" } else { label }, |(_, n)| n);
        if pkg.starts_with('@') || name.is_empty() {
            return None;
        }
        Some(paths::join(&paths::join(self.ws_root.as_deref()?, &pkg), name))
    }

    /// Daemon mode: label completion from the completion cache (`label.complete`, §6.4).
    fn remote_target_labels(&self, r: &RemoteWorld, prefix: &str, limit: usize) -> Vec<TargetHint> {
        let from_pkg = self.own_package().unwrap_or_default();
        let Some(c) = r.completions(prefix, &from_pkg) else { return Vec::new() };
        c.items
            .into_iter()
            .filter(|i| i.kind == gd_index::CompletionKind::Target)
            .take(limit)
            .map(|i| {
                let kind = i.detail.unwrap_or_default();
                TargetHint {
                    is_test: kind.ends_with("_test") || kind == "test_suite",
                    is_executable: kind.ends_with("_binary"),
                    kind,
                    label: i.text,
                }
            })
            .collect()
    }

    /// Daemon mode: `.bzl` labels from the completion cache (`label.complete` mode `Bzl`, labels `//pkg:file.bzl`);
    /// a `:` prefix completes the document's own package, written relative (`:file.bzl`) like the local index does.
    fn remote_bzl_labels(&self, r: &RemoteWorld, prefix: &str, limit: usize) -> Vec<String> {
        let own = self.own_package().unwrap_or_default();
        let own_prefix = format!("//{own}:");
        let query = match prefix.strip_prefix(':') {
            Some(rest) => format!("{own_prefix}{rest}"),
            None => prefix.to_string(),
        };
        let Some(c) = r.complete(&query, &own, gd_index::CompleteMode::Bzl) else { return Vec::new() };
        let mut out: Vec<String> = c
            .items
            .into_iter()
            .filter(|i| i.kind == gd_index::CompletionKind::BzlFile)
            .filter_map(|i| {
                if prefix.starts_with(':') {
                    i.text.strip_prefix(&own_prefix).map(|rel| format!(":{rel}"))
                } else {
                    Some(i.text)
                }
            })
            .filter(|l| l.starts_with(prefix))
            .collect();
        out.sort();
        out.dedup();
        out.truncate(limit);
        out
    }

    fn hint(t: &gd_index::TargetSummary, label: String) -> TargetHint {
        TargetHint { label, kind: t.kind.clone(), is_test: t.is_test, is_executable: t.is_executable }
    }
}

impl Vfs for SdkWorld<'_> {
    fn read(&self, path: &str) -> Option<String> {
        let abs = paths::normalize(path);
        if abs == self.path {
            return Some(self.text.to_string());
        }
        self.parsed(&abs).map(|p| p.0.clone())
    }
    fn is_file(&self, path: &str) -> Option<bool> {
        let abs = paths::normalize(path);
        if let Some(k) = self.known_file(&abs) {
            return Some(k);
        }
        if self.known_dir(&abs) == Some(true) {
            return Some(false);
        }
        self.probe(&abs).map(|r| r == Some(false))
    }
    fn is_dir(&self, path: &str) -> Option<bool> {
        let abs = paths::normalize(path);
        if let Some(k) = self.known_dir(&abs) {
            return Some(k);
        }
        self.probe(&abs).map(|r| r == Some(true))
    }
    fn list_dir(&self, _path: &str) -> Option<Vec<DirEntry>> {
        None
    }
}

/// `path` as a host glob (globset syntax) matching only itself: every metacharacter (Bazel package names may contain
/// `*?[]{}`) becomes a one-character class (`!` is special only inside a class).
pub fn escape_glob(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '*' | '?' | '[' | ']' | '{' | '}' | '\\' => {
                out.push('[');
                out.push(c);
                out.push(']');
            }
            _ => out.push(c),
        }
    }
    out
}

/// Version of a `.bazelversion` text (fork prefix `name/` dropped; `latest`, `8.x` → `None`).
pub fn parse_bazelversion(text: &str) -> Option<BazelVersion> {
    let line = text.trim_start_matches('\u{feff}').lines().next()?.trim();
    let v = match line.split_once('/') {
        Some((fork, v)) if !fork.is_empty() && !v.is_empty() => v,
        _ => line,
    };
    BazelVersion::parse(v)
}

impl World for SdkWorld<'_> {
    fn file_path(&self) -> &str {
        &self.path
    }
    fn builtins(&self) -> &Builtins {
        self.builtins
    }
    fn bazel_version(&self) -> Option<&BazelVersion> {
        self.version
            .get_or_init(|| {
                if let Some(v) = self.facts.release {
                    return Some(v.clone());
                }
                let ws = self.ws_root.clone()?;
                if let Some(v) = self.cache.borrow().versions.get(&ws) {
                    return v.clone();
                }
                let file = paths::join(&ws, ".bazelversion");
                let mut b = self.budget.get();
                if b.reads == 0 {
                    return None;
                }
                b.reads -= 1;
                self.budget.set(b);
                let v = match self.fs.read(&file) {
                    Ok(Some(text)) => parse_bazelversion(&text),
                    Ok(None) => None,
                    Err(NoAnswer) => return None,
                };
                self.cache.borrow_mut().versions.insert(ws, v.clone());
                v
            })
            .as_ref()
    }
    fn disallow_empty_glob(&self) -> Option<bool> {
        self.facts.disallow_empty_glob
    }
    fn resolve_label(&self, label: &str, only_files: bool) -> Resolved {
        let r = Resolver { vfs: self, mapping: &self.mapping, output_base: self.facts.output_base }
            .resolve(label, &self.path, only_files);
        match r {
            Resolved::Unknown => self.remote_resolve(label, only_files).unwrap_or(Resolved::Unknown),
            r => r,
        }
    }
    fn read_parsed(&self, abs_path: &str) -> Option<Rc<(String, Parse)>> {
        self.parsed(abs_path)
    }
    fn target_labels(&self, prefix: &str, limit: usize) -> Vec<TargetHint> {
        if let Some(r) = self.remote.as_ref() {
            return self.remote_target_labels(r, prefix, limit);
        }
        let Some(index) = self.facts.index else { return Vec::new() };
        let mut out = Vec::new();
        if prefix.is_empty() || prefix.starts_with(':') {
            if let Some(pkg) = self.own_package() {
                for t in index.package(&pkg) {
                    let label = format!(":{}", t.name());
                    if label.starts_with(prefix) {
                        out.push(Self::hint(t, label));
                    }
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
            if prefix.starts_with(':') {
                return out;
            }
        }
        let prefix = match prefix.strip_prefix("@@//").or_else(|| prefix.strip_prefix("@//")) {
            Some(rest) => Cow::Owned(format!("//{rest}")),
            None => Cow::Borrowed(prefix),
        };
        for t in &index.targets {
            if out.len() >= limit {
                break;
            }
            if t.label.starts_with(prefix.as_ref()) {
                out.push(Self::hint(t, t.label.clone()));
            }
        }
        out
    }
    fn package_files(&self, package_dir: &str, limit: usize) -> Vec<String> {
        let dir = paths::normalize(package_dir);
        let Some(listing) = self.listing(&dir) else { return Vec::new() };
        // Sub-packages: directories below `dir` with a BUILD file (the listing has all of them).
        let subpackages: Vec<&str> = listing
            .files
            .iter()
            .filter(|f| BUILD_FILES.contains(&paths::file_name(f)))
            .filter_map(|f| paths::parent(f))
            .filter(|d| *d != dir)
            .collect();
        let mut out: Vec<String> = listing
            .files
            .iter()
            .filter(|f| !(paths::parent(f) == Some(dir.as_str()) && BUILD_FILES.contains(&paths::file_name(f))))
            .filter(|f| !subpackages.iter().any(|s| paths::is_within(s, f)))
            .filter_map(|f| paths::strip_root(&dir, f).map(str::to_string))
            .collect();
        out.sort();
        out.truncate(limit);
        out
    }
    fn bzl_labels(&self, prefix: &str, limit: usize) -> Vec<String> {
        if let Some(r) = self.remote.as_ref()
            && !self.root_index(&self.path).is_some_and(crate::buildindex::RootIndex::loaded)
        {
            // Daemon mode skips the in-WASM BUILD-index warm-up (gate G2-1): the daemon's index lists the `.bzl` files.
            return self.remote_bzl_labels(r, prefix, limit);
        }
        let (Some(ws), Some(root)) = (self.ws_root.as_deref(), self.root_index(&self.path)) else { return Vec::new() };
        let own = self.own_package();
        let mut out = Vec::new();
        for f in root.bzl_files() {
            let Some(dir) = paths::parent(f) else { continue };
            if root.marker_dir_between(ws, dir) {
                continue;
            }
            let Some(pkg_dir) = root.nearest_package(dir) else { continue };
            let (Some(pkg), Some(rel)) = (paths::strip_root(ws, pkg_dir), paths::strip_root(pkg_dir, f)) else {
                continue;
            };
            let label = if prefix.starts_with(':') {
                if own.as_deref() != Some(pkg) {
                    continue;
                }
                format!(":{rel}")
            } else {
                format!("//{pkg}:{rel}")
            };
            if label.starts_with(prefix) {
                out.push(label);
            }
        }
        out.sort();
        out.truncate(limit);
        out
    }
    fn glob(&self, package_dir: &str, spec: &GlobSpec) -> Option<Vec<String>> {
        let dir = paths::normalize(package_dir);
        let listing = self.listing(&dir)?;
        let files = listing.expand(spec);
        if files.is_empty() && !self.listing_sees_literal_dirs(&listing, &dir, spec) {
            return None;
        }
        Some(files)
    }
    fn label_display(&self, canonical: &str) -> String {
        gd_label::parse(canonical).map(|l| l.display_short(&self.mapping)).unwrap_or_else(|_| canonical.to_string())
    }
    fn is_loaded_elsewhere(&self, _symbol: &str) -> bool {
        // Unknown: HG answers from a project-wide loads index; the plugin has none it could consult within an
        // editor call, and unknown answers must never produce diagnostics.
        true
    }
    fn document_text(&self) -> Option<&str> {
        Some(self.text)
    }
    fn file_label(&self, abs_path: &str) -> Option<String> {
        file_label(self.ws_root.as_deref()?, self.build_index, abs_path)
    }
}

/// `@@//<pkg>:<rel>` of a file of the main repository (§4.7.6): the package is the nearest directory known to the
/// [`BuildIndex`] to contain a BUILD file, else the file's directory. `None` outside the workspace root and inside
/// nested repositories (a marker file between the workspace root and the file).
pub fn file_label(ws_root: &str, build_index: &BuildIndex, abs_path: &str) -> Option<String> {
    let abs = paths::normalize(abs_path);
    let ws = paths::normalize(ws_root);
    if abs == ws || !paths::is_within(&ws, &abs) {
        return None;
    }
    let parent = paths::parent(&abs)?;
    let root = build_index.root_for(&abs);
    if root.is_some_and(|r| r.marker_dir_between(&ws, parent)) {
        return None;
    }
    let pkg_dir = root.and_then(|r| r.nearest_package(parent)).filter(|d| paths::is_within(&ws, d)).unwrap_or(parent);
    let pkg = paths::strip_root(&ws, pkg_dir)?;
    let rel = paths::strip_root(pkg_dir, &abs)?;
    if rel.is_empty() {
        return None;
    }
    Some(format!("@@//{pkg}:{rel}"))
}

/// [`SdkWorld`] seen from another file (same caches and budget): used to compute label edits in the other files of a
/// rename.
pub struct OtherWorld<'b, 'a> {
    base: &'b SdkWorld<'a>,
    path: String,
    text: &'b str,
}

impl Vfs for OtherWorld<'_, '_> {
    fn read(&self, path: &str) -> Option<String> {
        if paths::normalize(path) == self.path {
            return Some(self.text.to_string());
        }
        self.base.read(path)
    }
    fn is_file(&self, path: &str) -> Option<bool> {
        if paths::normalize(path) == self.path {
            return Some(true);
        }
        self.base.is_file(path)
    }
    fn is_dir(&self, path: &str) -> Option<bool> {
        let abs = paths::normalize(path);
        if paths::is_within(&abs, &self.path) && abs != self.path {
            return Some(true);
        }
        self.base.is_dir(path)
    }
    fn list_dir(&self, _path: &str) -> Option<Vec<DirEntry>> {
        None
    }
}

impl World for OtherWorld<'_, '_> {
    fn file_path(&self) -> &str {
        &self.path
    }
    fn builtins(&self) -> &Builtins {
        self.base.builtins
    }
    fn bazel_version(&self) -> Option<&BazelVersion> {
        self.base.bazel_version()
    }
    fn disallow_empty_glob(&self) -> Option<bool> {
        self.base.disallow_empty_glob()
    }
    fn resolve_label(&self, label: &str, only_files: bool) -> Resolved {
        Resolver { vfs: self, mapping: &self.base.mapping, output_base: self.base.facts.output_base }
            .resolve(label, &self.path, only_files)
    }
    fn read_parsed(&self, abs_path: &str) -> Option<Rc<(String, Parse)>> {
        self.base.parsed(abs_path)
    }
    fn target_labels(&self, _prefix: &str, _limit: usize) -> Vec<TargetHint> {
        Vec::new()
    }
    fn package_files(&self, _package_dir: &str, _limit: usize) -> Vec<String> {
        Vec::new()
    }
    fn bzl_labels(&self, _prefix: &str, _limit: usize) -> Vec<String> {
        Vec::new()
    }
    fn glob(&self, _package_dir: &str, _spec: &GlobSpec) -> Option<Vec<String>> {
        None
    }
    fn label_display(&self, canonical: &str) -> String {
        self.base.label_display(canonical)
    }
    fn is_loaded_elsewhere(&self, _symbol: &str) -> bool {
        true
    }
    fn document_text(&self) -> Option<&str> {
        Some(self.text)
    }
    fn file_label(&self, abs_path: &str) -> Option<String> {
        self.base.file_label(abs_path)
    }
}

#[cfg(test)]
#[allow(clippy::string_slice)]
pub(crate) mod tests;

/// The loaded project view of `root` (in-IDE engine; `None` in daemon mode and before the first sync). The document
/// index's budget uses its directories (crate::navindex).
pub fn project_view<'a>(p: &'a crate::state::Gleisdreieck, root: &str) -> Option<&'a gd_projectview::ProjectView> {
    p.engine.project(root).and_then(|s| s.view.as_ref()).map(|v| &v.view)
}

/// The in-IDE engine's sync state of `root` for the in-IDE self-check: status text, the failure message of a failed
/// sync, whether the repository is large, and the number of targets known.
pub fn local_sync_state(p: &crate::state::Gleisdreieck, root: &str) -> Option<(String, Option<String>, bool, usize)> {
    let s = p.engine.project(root)?;
    let failed = match &s.status {
        gd_engine::SyncStatus::Failed(m) => Some(m.clone()),
        _ => None,
    };
    Some((s.status.status_text().to_string(), failed, s.is_large(), s.index.targets.len()))
}
