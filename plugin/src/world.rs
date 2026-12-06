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
//! | `glob`, `package_files` | a listing of the package directory (`find_files("<pkg>/**")`, cached per project generation) | one listing per call; a truncated listing is unknown; an empty glob whose literal directory exists but is not listed (git-ignored) is unknown |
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
use gd_core::{BazelVersion, DirEntry, MemVfs, Vfs, paths};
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
        self.project
            .find_files(glob, limit)
            .map(|v| v.iter().map(|p| paths::normalize(p)).collect())
            .map_err(|_| NoAnswer)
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

/// The files of one package directory (recursive, incl. sub-packages), from one `find_files`.
struct Listing {
    /// Absolute paths.
    files: Vec<String>,
    /// The same as an in-memory file system (for `gd_label::glob`).
    vfs: MemVfs,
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

/// What the engine knows about the document's project (all optional).
#[derive(Default, Clone, Copy)]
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
}

impl<'a> Facts<'a> {
    /// The facts of the engine's project `root` (empty when the engine does not know it).
    pub fn of(engine: &'a gd_engine::Engine, root: Option<&str>) -> Self {
        let Some(s) = root.and_then(|r| engine.project(r)) else { return Facts::default() };
        Facts {
            workspace_root: s.workspace_root.as_deref(),
            index: Some(&s.index),
            mapping: Some(&s.repo_mapping),
            output_base: s.info.as_ref().map(|i| i.output_base.as_str()).filter(|o| !o.is_empty()),
            release: s.info.as_ref().and_then(|i| i.release.as_ref()),
        }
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
        let ws_root = facts.workspace_root.map(paths::normalize).or_else(|| root.clone());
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

    /// Definite knowledge whether `abs` is a regular file, without host calls.
    fn known_file(&self, abs: &str) -> Option<bool> {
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
        if self.known_file(abs) == Some(true) {
            return Some(false);
        }
        None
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
        if b.finds == 0 {
            return None;
        }
        b.finds -= 1;
        self.budget.set(b);
        let glob = if rel.is_empty() { "**".to_string() } else { format!("{}/**", escape_glob(rel)) };
        let listing = match self.fs.find(&glob, LISTING_CAP) {
            Ok(files) if files.len() < LISTING_CAP as usize => {
                let mut vfs = MemVfs::new();
                for f in &files {
                    vfs.add(f, "");
                }
                vfs.add_dir(&dir);
                Some(Rc::new(Listing { files, vfs }))
            }
            Ok(_) => None,
            Err(NoAnswer) => return None,
        };
        self.cache.borrow_mut().listings.insert(dir, listing.clone());
        listing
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
    fn resolve_label(&self, label: &str, only_files: bool) -> Resolved {
        Resolver { vfs: self, mapping: &self.mapping, output_base: self.facts.output_base }
            .resolve(label, &self.path, only_files)
    }
    fn read_parsed(&self, abs_path: &str) -> Option<Rc<(String, Parse)>> {
        self.parsed(abs_path)
    }
    fn target_labels(&self, prefix: &str, limit: usize) -> Vec<TargetHint> {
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
        let files = gd_label::glob::try_expand(&listing.vfs, &dir, spec)?;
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
