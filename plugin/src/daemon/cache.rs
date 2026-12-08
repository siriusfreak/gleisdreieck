//! Editor caches (docs/DESIGN-v3-daemon.md §6.4, §6.7): resolution, directory state, completion, owners, target
//! briefs and BuildFileFacts, each an LRU with a hard entry cap, together ≤ 32 MiB independent of the repository size.
//!
//! **Validity is per package** (S-9): entries are indexed by a workspace-relative directory; `IndexChanged{Packages}`
//! evicts exactly the entries of those packages (directory-state and completion entries of their ancestors too, since
//! a new or removed package changes them; owners entries of files below them), `IndexChanged{All}` evicts everything.
//! The cache records `evicted_at[dir] = gen` and stores a reply's entries only if the reply's `g` is at least that of
//! the entry's directory and its ancestors (a reply computed before a commit that arrives after its event is stale).
//! Aspect commits change `ag`, never `g`, and evict nothing here.
//!
//! [`lookup`] is the normative async-fill algorithm of §6.4 (one blocking RPC per provider call at most, 8 ms total
//! IPC wait, misses answered *unknown* and filled by the reply whenever a later provider call or tick collects it).
//! Under IPC pressure ([`super::conn::pressure`], gate G3-4) the RPC is sent but not waited for, and the provider
//! leaves reading to a tick that is due within `TICK_FAST_MS`.

use super::client::{Core, Purpose, decode_payload};
use super::conn::IpcBudget;
use gd_index::{CompleteMode, Completions, DirState, Lookup, Owners, Resolution, TargetBrief};
use gd_proto::ReplyMeta;
use gd_proto::methods::{self as m};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

/// Resolution cache entries (§6.7).
pub const RESOLUTIONS: usize = 32_768;
/// Directory-state cache entries.
pub const DIRS: usize = 16_384;
/// Completion cache entries.
pub const COMPLETIONS: usize = 512;
/// Items kept per completion entry.
pub const COMPLETION_ITEMS: usize = 100;
/// Owners cache entries.
pub const OWNERS: usize = 4_096;
/// Target-brief cache entries (`test-results.parse` lookups).
pub const BRIEFS: usize = 4_096;
/// BuildFileFacts kept.
pub const FACTS: usize = 64;
/// Labels per `label.resolve` / `buildfile.prefetch` reply kept (§4.9).
pub const PREFETCH_LABELS: usize = 2_000;
/// `evicted_at` entries before it is folded into one global generation.
const EVICTED_MAX: usize = 100_000;

/// An LRU keyed by `K` whose entries are indexed by a workspace-relative directory (for per-package eviction). Keys
/// are stored once (looked up through a 64-bit hash, verified on access); directories only as hashes.
pub struct PkgLru<K, V> {
    cap: usize,
    clock: u64,
    slots: Vec<Option<Slot<K, V>>>,
    free: Vec<u32>,
    by_hash: HashMap<u64, u32>,
    order: BTreeMap<u64, u32>,
    by_dir: HashMap<u64, Vec<u32>>,
}

struct Slot<K, V> {
    key: K,
    hash: u64,
    value: V,
    stamp: u64,
    dir: u64,
}

fn hash_of<K: Hash + ?Sized>(k: &K) -> u64 {
    let mut h = DefaultHasher::new();
    k.hash(&mut h);
    h.finish()
}

/// `a/b/c` → `["a/b/c", "a/b", "a"]` (and `""` for the root package itself).
pub fn self_and_ancestors(dir: &str) -> impl Iterator<Item = &str> {
    let mut cur = Some(dir);
    std::iter::from_fn(move || {
        let d = cur?;
        cur = d.rfind('/').map(|i| d.get(..i).unwrap_or(""));
        Some(d)
    })
}

/// `path` is `dir` or below it (`""` contains everything).
pub fn within(dir: &str, path: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

impl<K: Hash + Eq + Clone, V> PkgLru<K, V> {
    /// An empty cache of at most `cap` entries.
    pub fn new(cap: usize) -> Self {
        PkgLru {
            cap,
            clock: 0,
            slots: Vec::new(),
            free: Vec::new(),
            by_hash: HashMap::new(),
            order: BTreeMap::new(),
            by_dir: HashMap::new(),
        }
    }

    /// Entries.
    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    /// No entries.
    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }

    fn slot_of(&self, k: &K) -> Option<u32> {
        let s = *self.by_hash.get(&hash_of(k))?;
        self.slots.get(s as usize)?.as_ref().filter(|x| &x.key == k).map(|_| s)
    }

    /// The value of `k` (marks it most recently used).
    pub fn get(&mut self, k: &K) -> Option<&V> {
        let s = self.slot_of(k)?;
        self.clock += 1;
        let now = self.clock;
        let slot = self.slots.get_mut(s as usize)?.as_mut()?;
        self.order.remove(&slot.stamp);
        slot.stamp = now;
        self.order.insert(now, s);
        Some(&slot.value)
    }

    /// Whether `k` is cached (without touching the LRU order).
    pub fn contains(&self, k: &K) -> bool {
        self.slot_of(k).is_some()
    }

    fn remove_slot(&mut self, s: u32) {
        let Some(slot) = self.slots.get_mut(s as usize).and_then(Option::take) else { return };
        self.order.remove(&slot.stamp);
        if self.by_hash.get(&slot.hash) == Some(&s) {
            self.by_hash.remove(&slot.hash);
        }
        if let Some(v) = self.by_dir.get_mut(&slot.dir) {
            if let Some(i) = v.iter().position(|x| *x == s) {
                v.swap_remove(i);
            }
            if v.is_empty() {
                self.by_dir.remove(&slot.dir);
            }
        }
        self.free.push(s);
    }

    /// Stores `k → v` under directory `dir`, evicting the least recently used entry when full.
    pub fn put(&mut self, k: K, dir: &str, v: V) {
        if let Some(s) = self.slot_of(&k) {
            self.remove_slot(s);
        }
        while self.len() >= self.cap {
            let Some((stamp, s)) = self.order.first_key_value().map(|(k, v)| (*k, *v)) else { break };
            self.remove_slot(s);
            self.order.remove(&stamp);
        }
        if self.cap == 0 {
            return;
        }
        self.clock += 1;
        let dir = hash_of(dir);
        let hash = hash_of(&k);
        let slot = Slot { key: k, hash, value: v, stamp: self.clock, dir };
        let s = match self.free.pop() {
            Some(s) => {
                if let Some(x) = self.slots.get_mut(s as usize) {
                    *x = Some(slot);
                }
                s
            }
            None => {
                self.slots.push(Some(slot));
                u32::try_from(self.slots.len() - 1).unwrap_or(u32::MAX)
            }
        };
        if let Some(old) = self.by_hash.insert(hash, s)
            && old != s
        {
            // A 64-bit hash collision: the older entry gives way.
            self.remove_slot(old);
        }
        self.order.insert(self.clock, s);
        self.by_dir.entry(dir).or_default().push(s);
    }

    /// Evicts the entries of exactly `dir`.
    pub fn evict_dir(&mut self, dir: &str) -> usize {
        let h = hash_of(dir);
        let slots = self.by_dir.remove(&h).unwrap_or_default();
        let n = slots.len();
        for s in slots {
            self.remove_slot(s);
        }
        n
    }

    /// Evicts every entry whose key matches `pred` (a scan; for small caches such as owners).
    pub fn evict_where(&mut self, pred: impl Fn(&K) -> bool) -> usize {
        let hit: Vec<u32> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().filter(|s| pred(&s.key)).map(|_| u32::try_from(i).unwrap_or(u32::MAX)))
            .collect();
        let n = hit.len();
        for s in hit {
            self.remove_slot(s);
        }
        n
    }

    /// Evicts everything.
    pub fn clear(&mut self) {
        *self = PkgLru::new(self.cap);
    }

    /// Visits every value (memory accounting in tests).
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.slots.iter().flatten().map(|s| &s.value)
    }
}

/// A cache fill request (the key a pending reply fills).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FillKey {
    /// `label.resolve{from_pkg, labels}`.
    Resolve {
        /// Package the labels are written in.
        from_pkg: String,
        /// Labels.
        labels: Vec<String>,
    },
    /// `package.lookup{dirs}`.
    Dirs(Vec<String>),
    /// `label.complete`.
    Complete(CompleteKey),
    /// `file.owners{paths, executables}`.
    Owners {
        /// Workspace-relative files.
        paths: Vec<String>,
        /// Executables wanted.
        executables: bool,
    },
    /// `target.brief{labels}`.
    Briefs(Vec<String>),
    /// `buildfile.prefetch{path}` (Interactive class: applied by the tick).
    Prefetch(String),
}

/// Key of a completion entry: (prefix, from_pkg, mode).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CompleteKey {
    /// Typed prefix.
    pub prefix: String,
    /// Package of the file being edited.
    pub from_pkg: String,
    /// Mode ([`mode_tag`]).
    pub mode: u8,
}

/// The `u8` of a completion mode (`CompleteMode` is not `Hash`).
pub fn mode_tag(m: CompleteMode) -> u8 {
    match m {
        CompleteMode::Labels => 0,
        CompleteMode::Packages => 1,
        CompleteMode::Directories => 2,
        CompleteMode::Bzl => 3,
    }
}

/// The mode of a [`mode_tag`].
pub fn mode_of(tag: u8) -> CompleteMode {
    match tag {
        1 => CompleteMode::Packages,
        2 => CompleteMode::Directories,
        3 => CompleteMode::Bzl,
        _ => CompleteMode::Labels,
    }
}

/// Key of the resolution cache: `from_pkg` and `label` in one string (one allocation per entry, §6.7).
pub fn res_key(from_pkg: &str, label: &str) -> String {
    let mut k = String::with_capacity(from_pkg.len() + 1 + label.len());
    k.push_str(from_pkg);
    k.push('\0');
    k.push_str(label);
    k
}

/// The package a label written in `from_pkg` names (`//a/b:c` → `a/b`, `:c`/`c` → `from_pkg`, `@r//x` →
/// `@r//x`).
pub fn label_package(from_pkg: &str, label: &str) -> String {
    let l = label.strip_prefix("@@//").or_else(|| label.strip_prefix("@//")).map(|r| format!("//{r}"));
    let l = l.as_deref().unwrap_or(label);
    if let Some(rest) = l.strip_prefix("//") {
        return rest.split(':').next().unwrap_or("").to_string();
    }
    if l.starts_with('@') {
        return l.split(':').next().unwrap_or(l).to_string();
    }
    from_pkg.to_string()
}

/// The directory a completion prefix lists (`//a/b/c` → `a/b`, `//a/b:` → `a/b`, relative → `from_pkg`).
pub fn prefix_dir(from_pkg: &str, prefix: &str) -> String {
    match prefix.strip_prefix("//") {
        Some(rest) => match rest.split_once(':') {
            Some((pkg, _)) => pkg.to_string(),
            None => rest.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string()),
        },
        None => from_pkg.to_string(),
    }
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// The editor caches of one workspace daemon.
pub struct Caches {
    /// [`res_key`]`(from_pkg, label)` → resolution.
    pub resolutions: PkgLru<String, Resolution>,
    /// Workspace-relative directory → state.
    pub dirs: PkgLru<String, DirState>,
    /// Completions.
    pub completions: PkgLru<CompleteKey, Completions>,
    /// Workspace-relative file → owners.
    pub owners: PkgLru<String, Owners>,
    /// Label → brief (`None` = no such target).
    pub briefs: PkgLru<String, Option<TargetBrief>>,
    /// BuildFileFacts per BUILD file (labels and loads; ≤ 64).
    pub facts: PkgLru<String, gd_proto::BuildFileFacts>,
    evicted_at: HashMap<String, u64>,
    all_evicted_at: u64,
    /// Entries refused because their reply predates an eviction.
    pub stale_refused: u64,
    /// hash(package) → bit set of [`Caches::fact_paths`] slots whose labels name it (re-prefetched when it changes).
    facts_refs: HashMap<u64, u64>,
    /// Paths of the prefetched BUILD files (≤ 64 slots, reused round robin).
    fact_paths: Vec<String>,
    next_fact: usize,
    /// BUILD files to prefetch again (their labels' packages changed); taken by the tick.
    pub refetch: Vec<String>,
}

impl Default for Caches {
    fn default() -> Self {
        Caches {
            resolutions: PkgLru::new(RESOLUTIONS),
            dirs: PkgLru::new(DIRS),
            completions: PkgLru::new(COMPLETIONS),
            owners: PkgLru::new(OWNERS),
            briefs: PkgLru::new(BRIEFS),
            facts: PkgLru::new(FACTS),
            evicted_at: HashMap::new(),
            all_evicted_at: 0,
            stale_refused: 0,
            facts_refs: HashMap::new(),
            fact_paths: Vec::new(),
            next_fact: 0,
            refetch: Vec::new(),
        }
    }
}

impl Caches {
    /// `IndexChanged{Packages}`: evicts those packages (and the derived entries of their ancestors / descendants).
    pub fn evict_packages(&mut self, packages: &[String], generation: u64) {
        if self.evicted_at.len() + packages.len() * 4 > EVICTED_MAX {
            self.evicted_at.clear();
            self.all_evicted_at = self.all_evicted_at.max(generation);
        }
        for p in packages {
            for a in self_and_ancestors(p) {
                let e = self.evicted_at.entry(a.to_string()).or_insert(0);
                *e = (*e).max(generation);
                self.dirs.evict_dir(a);
                self.completions.evict_dir(a);
            }
            self.resolutions.evict_dir(p);
            self.briefs.evict_dir(p);
            self.facts.evict_dir(p);
            let mask = self.facts_refs.remove(&hash_of(p.as_str())).unwrap_or(0);
            for (bit, path) in self.fact_paths.iter().enumerate() {
                if mask & (1u64 << bit) != 0 && !self.refetch.contains(path) && self.refetch.len() < FACTS {
                    self.refetch.push(path.clone());
                }
            }
        }
        // Owners of files at or below an evicted package: one scan of the owners cache per event, not one per package
        // (an event page can name ~10 000 packages; 10 000 × 4 096 scans would stall the tick for seconds).
        if !self.owners.is_empty() {
            let set: HashSet<&str> = packages.iter().map(String::as_str).collect();
            let all = set.contains("");
            self.owners.evict_where(|path| all || self_and_ancestors(parent_dir(path)).any(|d| set.contains(d)));
        }
    }

    /// `IndexChanged{All}` (and `reset`/`Overflow`): evicts everything.
    pub fn evict_all(&mut self, generation: u64) {
        let keep = (self.all_evicted_at.max(generation), self.stale_refused);
        *self = Caches::default();
        self.all_evicted_at = keep.0;
        self.stale_refused = keep.1;
    }

    /// The slot (bit) of a prefetched BUILD file in [`Caches::facts_refs`]; slots are reused round robin, so a stale
    /// bit only causes one extra prefetch.
    fn fact_slot(&mut self, path: &str) -> usize {
        if let Some(i) = self.fact_paths.iter().position(|p| p == path) {
            return i;
        }
        if self.fact_paths.len() < 64 {
            self.fact_paths.push(path.to_string());
            return self.fact_paths.len() - 1;
        }
        let i = self.next_fact % 64;
        self.next_fact = (i + 1) % 64;
        if let Some(p) = self.fact_paths.get_mut(i) {
            *p = path.to_string();
        }
        i
    }

    /// Whether a reply computed on generation `g` may fill entries under `dir`.
    pub fn fresh(&self, dir: &str, g: u64) -> bool {
        g >= self.all_evicted_at
            && self_and_ancestors(dir)
                .chain((!dir.is_empty()).then_some(""))
                .all(|d| self.evicted_at.get(d).is_none_or(|e| g >= *e))
    }

    fn put_resolution(&mut self, g: u64, from_pkg: &str, label: &str, r: Resolution) {
        let pkg = label_package(from_pkg, label);
        if self.fresh(&pkg, g) {
            self.resolutions.put(res_key(from_pkg, label), &pkg, r);
        } else {
            self.stale_refused += 1;
        }
    }

    /// Applies the reply `payload` of a fill request; returns its meta when it decoded.
    pub fn fill(&mut self, key: &FillKey, payload: &[u8]) -> Option<ReplyMeta> {
        match key {
            FillKey::Resolve { from_pkg, labels } => {
                let (meta, rs) = decode_payload::<m::LabelResolve>(payload).ok()?;
                for (label, r) in labels.iter().zip(rs) {
                    self.put_resolution(meta.g, from_pkg, label, r.into());
                }
                Some(meta)
            }
            FillKey::Dirs(dirs) => {
                let (meta, states) = decode_payload::<m::PackageLookup>(payload).ok()?;
                for (d, s) in dirs.iter().zip(states) {
                    // `Unknown` is cached too: the daemon's answer until the package changes (re-asking would spend
                    // every provider call's one blocking RPC on it).
                    let s: DirState = s.into();
                    if self.fresh(d, meta.g) {
                        self.dirs.put(d.clone(), d, s);
                    } else {
                        self.stale_refused += 1;
                    }
                }
                Some(meta)
            }
            FillKey::Complete(k) => {
                let (meta, c) = decode_payload::<m::LabelComplete>(payload).ok()?;
                let mut c: Completions = c.into();
                c.items.truncate(COMPLETION_ITEMS);
                let dir = prefix_dir(&k.from_pkg, &k.prefix);
                if self.fresh(&dir, meta.g) {
                    self.completions.put(k.clone(), &dir, c);
                } else {
                    self.stale_refused += 1;
                }
                Some(meta)
            }
            FillKey::Owners { paths, .. } => {
                let (meta, os) = decode_payload::<m::FileOwners>(payload).ok()?;
                for (path, o) in paths.iter().zip(os) {
                    let dir = parent_dir(path);
                    if self.fresh(dir, meta.g) {
                        self.owners.put(path.clone(), dir, o.into());
                    } else {
                        self.stale_refused += 1;
                    }
                }
                Some(meta)
            }
            FillKey::Briefs(labels) => {
                let (meta, bs) = decode_payload::<m::TargetBrief>(payload).ok()?;
                for (label, b) in labels.iter().zip(bs) {
                    let pkg = label_package("", label);
                    if self.fresh(&pkg, meta.g) {
                        self.briefs.put(label.clone(), &pkg, b.map(Into::into));
                    } else {
                        self.stale_refused += 1;
                    }
                }
                Some(meta)
            }
            FillKey::Prefetch(path) => {
                let (meta, mut facts) = decode_payload::<m::BuildfilePrefetch>(payload).ok()?;
                facts.labels.truncate(PREFETCH_LABELS);
                let g = meta.g.max(facts.generation);
                for (label, r) in &facts.labels {
                    self.put_resolution(g, &facts.pkg, label, r.clone().into());
                }
                let pkg = facts.pkg.clone();
                if self.fresh(&pkg, g) {
                    let bit = 1u64 << self.fact_slot(path);
                    if self.facts_refs.len() > FACTS * PREFETCH_LABELS {
                        self.facts_refs.clear();
                    }
                    for (label, _) in &facts.labels {
                        *self.facts_refs.entry(hash_of(label_package(&pkg, label).as_str())).or_insert(0) |= bit;
                    }
                    *self.facts_refs.entry(hash_of(pkg.as_str())).or_insert(0) |= bit;
                    // The labels live in the resolution cache; the facts keep the rest (§6.7: ≤ 8 MB for 64 files).
                    facts.labels = Vec::new();
                    self.facts.put(path.clone(), &pkg, facts);
                }
                Some(meta)
            }
        }
    }
}

/// Per provider call: the fixed editor budget and the one-blocking-RPC rule (§6.0, §6.4).
#[derive(Debug, Clone, Copy)]
pub struct EditorCall {
    /// 8 ms in total.
    pub budget: IpcBudget,
    /// Blocking RPCs made (≤ 1).
    pub blocking: u32,
    /// `collect_own(0)` ran at the start of this call.
    pub collected: bool,
}

impl Default for EditorCall {
    fn default() -> Self {
        EditorCall { budget: IpcBudget::editor(), blocking: 0, collected: false }
    }
}

impl EditorCall {
    /// A provider call with the editor budget.
    pub fn new() -> Self {
        Self::default()
    }
}

fn pending_fill(core: &Core, key: &FillKey) -> bool {
    core.pending_fill(key)
}

fn send_fill(core: &mut Core, key: &FillKey, budget: &mut IpcBudget) -> Option<u64> {
    let purpose = Purpose::Fill(key.clone());
    let r = match key {
        FillKey::Resolve { from_pkg, labels } => core.send::<m::LabelResolve>(
            &m::ResolveParams { from_pkg: from_pkg.clone(), labels: labels.clone() },
            purpose,
            budget,
        ),
        FillKey::Dirs(dirs) => core.send::<m::PackageLookup>(&m::DirsParams { dirs: dirs.clone() }, purpose, budget),
        FillKey::Complete(k) => core.send::<m::LabelComplete>(
            &m::CompleteParams {
                prefix: k.prefix.clone(),
                from_pkg: k.from_pkg.clone(),
                mode: mode_of(k.mode).into(),
                kinds: gd_proto::KindFilterWire::Any,
                limit: COMPLETION_ITEMS as u32,
            },
            purpose,
            budget,
        ),
        FillKey::Owners { paths, executables } => core.send::<m::FileOwners>(
            &m::OwnersParams { paths: paths.clone(), executables: *executables },
            purpose,
            budget,
        ),
        FillKey::Briefs(labels) => {
            core.send::<m::TargetBrief>(&m::LabelsParams { labels: labels.clone() }, purpose, budget)
        }
        FillKey::Prefetch(path) => {
            core.send::<m::BuildfilePrefetch>(&m::PathParams { path: path.clone() }, purpose, budget)
        }
    };
    r.ok()
}

/// Fire-and-forget fill (prefetches from events and ticks): sent if not already pending.
pub fn prefetch(core: &mut Core, key: FillKey, budget: &mut IpcBudget) -> bool {
    if !core.ready() || pending_fill(core, &key) {
        return false;
    }
    send_fill(core, &key, budget).is_some()
}

/// The §6.4 async-fill algorithm for one key: cache hit → `Ready`; else collect own replies (0 ms; skipped under IPC
/// pressure with a tick due soon) and look again; else, if no request for the key is pending, this call has not made
/// its blocking RPC yet and the request fits the credit, send it and wait for it within what is left of the 8 ms (not
/// at all under IPC pressure); `Pending` otherwise (the reply fills the cache later).
pub fn lookup<T>(
    core: &mut Core,
    call: &mut EditorCall,
    key: FillKey,
    get: impl Fn(&mut Caches) -> Option<T>,
) -> Lookup<T> {
    if let Some(v) = get(&mut core.caches) {
        return Lookup::Ready(v);
    }
    if !core.ready() {
        return Lookup::Unavailable("not connected to gleisdreieck-daemon".into());
    }
    if !call.collected && core.provider_may_read() {
        call.collected = true;
        let _s = crate::prof::span("lookup.collect");
        core.collect(&mut call.budget, None);
        if let Some(v) = get(&mut core.caches) {
            return Lookup::Ready(v);
        }
    }
    if pending_fill(core, &key) || call.blocking >= 1 || call.budget.exhausted() {
        return Lookup::Pending;
    }
    let Some(id) = send_fill(core, &key, &mut call.budget) else { return Lookup::Pending };
    call.blocking += 1;
    if core.under_pressure() {
        // The host's reads overshoot their timeouts (gate G3-4): waiting would hold the call queue past the 50 ms soft
        // deadline. The reply fills the cache for the next call (collected by it or by the tick).
        return Lookup::Pending;
    }
    let _s = crate::prof::span("lookup.wait");
    core.collect(&mut call.budget, Some(id));
    match get(&mut core.caches) {
        Some(v) => Lookup::Ready(v),
        None => Lookup::Pending,
    }
}

#[cfg(test)]
mod tests;
