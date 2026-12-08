//! Background full T1 (docs/DESIGN-v3-daemon.md §5.4.2 item 2, S-5, S-14): the authoritative package list
//! (`query //... --output=package`), then shards of ≤ 3 000 packages in order (recently used packages first, then path
//! order) as P2 `T1Shard` jobs on the index lane, each streaming records into the store's external sort tagged
//! `(shard, attempt)`, then one commit. The previous generation is served until then; overlay records newer than a
//! package's shard survive the commit (§5.6.4).
//!
//! Resume: `jobs/t1.json` names the `build-<g>` directory, the shard plan and the shards already done; a restart
//! re-opens the builder with that resume point and runs only the remaining shards. An interrupted (preempted,
//! cancelled, crashed) attempt never reaches `shard_done`, so its partial records are dropped at the merge.
//!
//! Exits (S-14): 0 → all packages ok; 3 → packages named by `ERROR:` lines are flagged `PKG_FAILED` (their previous
//! records are kept), the rest is ok, **no halving**; 2/7/other with errors that name no package → the shard is
//! halved and retried, down to single packages (a failing single package is flagged); 33/37 → retried once (the
//! crashed server restarts; `qob` heap policy of the lanes); 9 → the lanes park/reroute. Packages the stream printed
//! apart from their first group (U-34 violated) are re-queried in an extra shard so no package record is partial.

use super::records::{ErrScan, PkgTargets, RecordReader};
use super::{Driver, Msg, SeqGen, t0_walk};
use crate::lanes::{After, AttemptCx, AttemptEnd, Disposition, JobBody, JobClass, JobSpec, LaneChoice, Prio};
use gd_bazel_cli::Invocation;
use gd_bazel_cli::index_query::{self, IndexFormat};
use gd_proto::{JobKind, Phase};
use gd_store::{BaseBuilder, BaseMeta, BuildResume, PackageRecord, PkgState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;

static RUN_KEYS: AtomicU64 = AtomicU64::new(1);

/// `jobs/t1.json`: the resume point of a full T1.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct T1Job {
    /// Repository (`""` = main).
    pub repo: String,
    /// `build-<g>` of the store.
    pub generation: u64,
    /// Shard plan (packages per shard).
    pub shards: Vec<Vec<String>>,
    /// Shards finished (indices into `shards`).
    pub done: Vec<u32>,
    /// Shards replaced by their halves (never committed).
    pub dropped: Vec<u32>,
    /// The store's resume pairs (shard, attempt).
    pub pairs: Vec<(u32, u32)>,
    /// Why the build runs.
    pub reason: String,
    /// [`super::attrs_hash`] of the build.
    pub attrs_hash: u64,
    /// Started (ms since the epoch).
    pub started_ms: u64,
    /// Packages indexed so far (progress).
    pub packages_done: u64,
    /// Rule-less T0 packages indexed as empty without a query ([`LOCAL_SHARD`]).
    pub local: Vec<String>,
}

/// The pseudo-shard of the rule-less packages.
pub const LOCAL_SHARD: u32 = u32::MAX - 1;

impl T1Job {
    /// Loads `jobs/t1.json`.
    pub fn load(path: &std::path::Path) -> Option<T1Job> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    /// The next shard to submit: the first one neither done, dropped nor `finishing` (whose records are complete but
    /// not yet marked done; it counts as done), and whether it is the last one.
    pub fn next_undone(&self, finishing: Option<u32>) -> Option<(u32, bool)> {
        let done: HashSet<u32> = self.done.iter().chain(&self.dropped).chain(&finishing).copied().collect();
        let n = self.shards.len();
        (0..n as u32).find(|i| !done.contains(i)).map(|i| (i, done.len() + 1 >= n))
    }

    fn total_packages(&self) -> u64 {
        let dropped: HashSet<u32> = self.dropped.iter().copied().collect();
        self.shards
            .iter()
            .enumerate()
            .filter(|(i, _)| !dropped.contains(&(*i as u32)))
            .map(|(_, s)| s.len() as u64)
            .sum()
    }
}

/// Phase of a full T1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullPhase {
    /// Waiting for the authoritative package list.
    PackageList,
    /// Running shards.
    Shards,
}

/// A running full T1.
pub struct FullT1 {
    /// Repository (`""` = main).
    pub repo: String,
    /// Run key (messages of older runs are ignored).
    pub key: u64,
    /// Phase.
    pub phase: FullPhase,
    /// The builder (after the package list).
    pub builder: Option<BaseBuilder>,
    /// The plan.
    pub plan: T1Job,
    /// The running job.
    pub job: Option<u64>,
    /// Shard of the running job.
    pub shard: Option<u32>,
    /// Packages seen per attempt of the running shard.
    pub seen: HashMap<u32, HashSet<String>>,
    /// Packages to re-query (split groups).
    pub requery: BTreeSet<String>,
    /// When the last shard attempt's Bazel command ended (until the next shard is submitted or the commit starts).
    pub ended: Option<std::time::Instant>,
    /// Indexer time between a shard's end and the next submission (or the commit), per shard: the part of the
    /// daemon share (§1.4 rule 3) that is ours rather than the lanes' P2 gap or the store commit.
    pub between: Vec<std::time::Duration>,
    /// Main repository: `MODULE.bazel.lock` as Bazel left it after the package list (`None` = not captured, e.g. a
    /// resumed run). The commit records it as the lockfile "as last seen": the new base reflects that resolution, so
    /// a lockfile that Bazel created or extended during this run is no repository change (post-release: the first
    /// `bazel` run of a workspace without a lockfile writes one, and the next reconciliation re-queried every package
    /// using an external repository and re-indexed the indexed external repositories).
    pub lockfile: Option<Option<String>>,
}

impl FullT1 {
    /// Writes `jobs/t1.json` (after the package list).
    pub fn persist(&self, cfg: &super::IndexConfig) {
        if self.phase != FullPhase::Shards {
            return;
        }
        let path = cfg.t1_job_path();
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(bytes) = serde_json::to_vec(&self.plan)
            && let Err(e) = crate::lifecycle::write_atomic(&path, &bytes)
        {
            crate::lifecycle::log::line(&format!("index: cannot write jobs/t1.json: {e}"));
        }
    }
}

/// End of the package-list job.
pub struct PkgListEnd {
    pub key: u64,
    pub code: Option<i32>,
    pub cancelled: bool,
    pub packages: Vec<String>,
    pub err: ErrScan,
}

/// How a shard attempt ended.
pub enum ShardOutcome {
    /// Exit 0 or 3: records valid.
    Done {
        code: i32,
        err: ErrScan,
        too_large: BTreeSet<(String, String)>,
        split: BTreeSet<(String, String)>,
        parse_errors: u64,
    },
    /// Errors without packages: halve.
    Halve { code: Option<i32>, err: ErrScan },
    /// Cancelled: stop the run (resumable).
    Cancelled,
}

/// Messages of shard jobs.
pub enum ShardMsg {
    /// Complete package groups of an attempt (`bytes` = query output they came from, for the backpressure).
    Records { key: u64, shard: u32, attempt: u32, seq: u64, pkgs: Vec<PkgTargets>, bytes: u64 },
    /// The attempt ended (`ended` = when its Bazel command ended).
    End { key: u64, shard: u32, attempt: u32, seq: u64, outcome: ShardOutcome, ended: std::time::Instant },
}

fn write_query_inv(dir: &std::path::Path, name: &str, expr: &str, format: IndexFormat) -> Invocation {
    let file = dir.join(name);
    index_query::index_query(&file.to_string_lossy(), Some(expr), format)
}

/// The job body of one shard.
pub struct ShardBody {
    key: u64,
    shard: u32,
    repo: String,
    packages: Vec<String>,
    format: IndexFormat,
    ws: String,
    dir: PathBuf,
    tx: Sender<Msg>,
    seq: Arc<SeqGen>,
    attempts: Arc<AtomicU32>,
    attempt: u32,
    cur_seq: u64,
    reader: Option<RecordReader>,
    err: ErrScan,
    crash_retried: bool,
    pending: Arc<AtomicU64>,
    sent_bytes: u64,
    started: std::time::Instant,
}

/// Parsed-but-not-added query output above which a shard's reader thread waits (the pipe then throttles Bazel), so
/// the driver's builder bounds the memory of a full T1 (§5.8).
pub const MAX_PENDING_BYTES: u64 = 8 << 20;

/// Set in the pending-bytes counter when the indexer thread stops: shard readers stop waiting for it (records of
/// messages it will never handle would otherwise hold a reader, and with it the lanes' shutdown, for 60 s).
pub const PENDING_STOPPED: u64 = 1 << 62;

impl ShardBody {
    fn send_ready(&mut self, all: bool) {
        let Some(r) = self.reader.as_mut() else { return };
        let pkgs = if all { r.finish() } else { r.take_ready() };
        if !pkgs.is_empty() {
            let bytes = r.bytes.saturating_sub(self.sent_bytes);
            self.sent_bytes = r.bytes;
            self.pending.fetch_add(bytes, Ordering::SeqCst);
            let _ = self.tx.send(Msg::Shard(ShardMsg::Records {
                key: self.key,
                shard: self.shard,
                attempt: self.attempt,
                seq: self.cur_seq,
                pkgs,
                bytes,
            }));
        }
    }
}

impl JobBody for ShardBody {
    fn command(&mut self, _cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        self.attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
        self.cur_seq = self.seq.next();
        self.reader = Some(RecordReader::streaming(self.format, &self.ws));
        self.err = ErrScan::default();
        self.sent_bytes = 0;
        self.started = std::time::Instant::now();
        let expr = index_query::index_expression(&self.repo, &self.packages);
        Ok(write_query_inv(&self.dir, &format!("q-{}-{}.txt", self.key, self.shard), &expr, self.format))
    }

    fn stdout(&mut self, chunk: &[u8]) {
        // Backpressure: wait (bounded) while the driver is behind.
        let mut waited = 0;
        while self.pending.load(Ordering::SeqCst) & !PENDING_STOPPED > MAX_PENDING_BYTES
            && self.pending.load(Ordering::SeqCst) & PENDING_STOPPED == 0
            && waited < 60_000
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
            waited += 1;
        }
        if let Some(r) = self.reader.as_mut() {
            r.feed(chunk);
        }
        self.send_ready(false);
    }

    fn stderr_line(&mut self, line: &str) {
        self.err.line(line, &self.ws);
    }

    fn finished(&mut self, end: &AttemptEnd) -> After {
        let ended = std::time::Instant::now();
        let _ = std::fs::remove_file(self.dir.join(format!("q-{}-{}.txt", self.key, self.shard)));
        crate::lifecycle::log::line(&format!(
            "index: shard {} attempt {} ({} packages) exit {:?} {:?} after {} ms (Bazel {} ms), {} output bytes",
            self.shard,
            self.attempt,
            self.packages.len(),
            end.code,
            end.disposition,
            self.started.elapsed().as_millis(),
            end.wall.as_millis(),
            self.reader.as_ref().map_or(0, |r| r.bytes)
        ));
        let send = |o: ShardOutcome, me: &Self| {
            let _ = me.tx.send(Msg::Shard(ShardMsg::End {
                key: me.key,
                shard: me.shard,
                attempt: me.attempt,
                seq: me.cur_seq,
                outcome: o,
                ended,
            }));
        };
        if end.cancelled {
            send(ShardOutcome::Cancelled, self);
            return After::Done;
        }
        if end.disposition != Disposition::Final {
            // Preempted, parked or rerouted: this attempt's records are void (no shard_done).
            self.reader = None;
            return After::Done;
        }
        match end.code {
            Some(c @ (0 | 3)) => {
                self.send_ready(true);
                let r = self.reader.take();
                let (too_large, split, parse_errors) =
                    r.map(|r| (r.too_large, r.split, r.parse_errors)).unwrap_or_default();
                send(
                    ShardOutcome::Done { code: c, err: std::mem::take(&mut self.err), too_large, split, parse_errors },
                    self,
                );
                After::Done
            }
            Some(33 | 37) if !self.crash_retried => {
                self.crash_retried = true;
                self.reader = None;
                After::Again
            }
            code => {
                self.reader = None;
                send(ShardOutcome::Halve { code, err: std::mem::take(&mut self.err) }, self);
                After::Done
            }
        }
    }
}

/// Main-repository packages the T0 walk skips (`.git`/`.bazelbsp` directories at any depth, `bazel-*` at the root)
/// and that the index must not show either: Bazel's `//...` lists e.g. the plugin's own `.bazelbsp/config` package
/// after a sync (§5.4.2: "`.bazelbsp` is excluded by T0, not by query subtraction"). Comparisons of the index with an
/// unsharded `kind(rule, //...)` must skip these packages too.
pub fn t0_skipped_package(pkg: &str) -> bool {
    pkg.split('/').next().is_some_and(|first| first.starts_with("bazel-"))
        || pkg.split('/').any(|c| c == ".git" || c == ".bazelbsp")
}

/// Package paths of repository `repo` (`""` = main, else canonical) among the packages error lines named (S-14,
/// [`ErrScan::failed`]): `pkg` for the main repository, `@@<name>//pkg` for an external one, where `name` is `repo` or
/// an apparent name of it (Bazel's messages name packages canonically, but labels it echoes keep the typed form).
pub(crate) fn failed_packages(
    failed: &BTreeSet<String>,
    repo: &str,
    names: &crate::query::repos::RepoNames,
) -> HashSet<String> {
    failed
        .iter()
        .filter_map(|k| {
            if repo.is_empty() {
                return (!k.starts_with('@')).then(|| k.clone());
            }
            let (r, p) = k.trim_start_matches('@').split_once("//")?;
            (r == repo || names.canonical(r).as_deref() == Some(repo)).then(|| p.to_string())
        })
        .collect()
}

/// The job body of the authoritative package list.
pub struct PkgListBody {
    key: u64,
    pattern: String,
    tx: Sender<Msg>,
    out: Vec<u8>,
    err: ErrScan,
    ws: String,
    crash_retried: bool,
}

impl JobBody for PkgListBody {
    fn command(&mut self, _cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        self.out.clear();
        self.err = ErrScan::default();
        Ok(index_query::package_list_query(&self.pattern))
    }

    fn stdout(&mut self, chunk: &[u8]) {
        if self.out.len() < (512 << 20) {
            self.out.extend_from_slice(chunk);
        }
    }

    fn stderr_line(&mut self, line: &str) {
        self.err.line(line, &self.ws);
    }

    fn finished(&mut self, end: &AttemptEnd) -> After {
        if end.disposition != Disposition::Final && !end.cancelled {
            return After::Done;
        }
        if !end.cancelled && matches!(end.code, Some(33 | 37)) && !self.crash_retried {
            self.crash_retried = true;
            return After::Again;
        }
        let packages = index_query::parse_package_list(&String::from_utf8_lossy(&self.out));
        let _ = self.tx.send(Msg::PkgList(PkgListEnd {
            key: self.key,
            code: end.code,
            cancelled: end.cancelled,
            packages,
            err: std::mem::take(&mut self.err),
        }));
        After::Done
    }
}

impl Driver {
    /// Starts (or resumes) a full T1 of `repo`.
    pub(crate) fn start_full(&mut self, repo: String, reason: String) {
        let key = RUN_KEYS.fetch_add(1, Ordering::SeqCst);
        if let Some(job) =
            T1Job::load(&self.cfg.t1_job_path()).filter(|j| j.repo == repo && j.attrs_hash == super::attrs_hash())
        {
            let resume = BuildResume { generation: job.generation, done: job.pairs.clone() };
            match self.store.begin_base(self.base_meta(&repo), Some(resume)) {
                Ok(b) => {
                    crate::lifecycle::log::line(&format!(
                        "index: resuming the full T1 ({}): {}/{} shards done",
                        job.reason,
                        job.done.len(),
                        job.shards.len()
                    ));
                    // Shards marked done in the plan but not by the store (crash between the two writes) re-run.
                    let pairs: HashSet<u32> = b.resume_point().done.iter().map(|(s, _)| *s).collect();
                    let mut plan = job;
                    plan.done.retain(|s| pairs.contains(s));
                    plan.generation = b.resume_point().generation;
                    self.full = Some(FullT1 {
                        repo,
                        key,
                        phase: FullPhase::Shards,
                        builder: Some(b),
                        plan,
                        job: None,
                        shard: None,
                        seen: HashMap::new(),
                        requery: BTreeSet::new(),
                        ended: None,
                        between: Vec::new(),
                        lockfile: None,
                    });
                    self.next_shard();
                    return;
                }
                Err(e) => {
                    crate::lifecycle::log::line(&format!("index: cannot resume the full T1: {e:?}"));
                }
            }
        }
        let _ = std::fs::remove_file(self.cfg.t1_job_path());
        let pattern = if repo.is_empty() {
            "//...".to_string()
        } else if repo.starts_with('@') {
            // An apparent name (`index.repo`): Bazel resolves it; the canonical name comes from the output.
            format!("{repo}//...")
        } else {
            format!("@@{repo}//...")
        };
        let mut spec = JobSpec::new(JobKind::Index, "Index: listing packages", Prio::P2);
        spec.class = JobClass::T1Shard;
        spec.lane = LaneChoice::Index;
        let body = PkgListBody {
            key,
            pattern,
            tx: self.tx.clone(),
            out: Vec::new(),
            err: ErrScan::default(),
            ws: self.ws.clone(),
            crash_retried: false,
        };
        let job = self.lanes.submit(spec, Box::new(body));
        self.full = Some(FullT1 {
            repo,
            key,
            phase: FullPhase::PackageList,
            builder: None,
            plan: T1Job {
                reason: reason.clone(),
                attrs_hash: super::attrs_hash(),
                started_ms: super::now_ms(),
                ..Default::default()
            },
            job: Some(job),
            shard: None,
            seen: HashMap::new(),
            requery: BTreeSet::new(),
            ended: None,
            between: Vec::new(),
            lockfile: None,
        });
        self.status(Phase::Indexing { done: 0, total: None }, format!("Index: refreshing ({reason})"), true);
    }

    fn base_meta(&self, repo: &str) -> BaseMeta {
        BaseMeta {
            repo: repo.to_string(),
            bazel_release: None,
            attrs_hash: super::attrs_hash(),
            commit: self.t0.commit.clone(),
            t0: if repo.is_empty() { Some(self.t0.t0_data()) } else { None },
        }
    }

    pub(crate) fn on_pkg_list(&mut self, e: PkgListEnd) {
        let Some(full) = self.full.as_mut().filter(|f| f.key == e.key && f.phase == FullPhase::PackageList) else {
            return;
        };
        full.job = None;
        if e.cancelled {
            crate::lifecycle::log::line("index: full T1 cancelled while listing packages");
            self.full = None;
            self.ready_status();
            return;
        }
        // An external repository's list names only that repository: canonically with `--consistent_labels`
        // (`@@rules_java+//java`), by its apparent name without (`@rules_java//java`, what Bazel 7.5–9.3 print for a
        // repository the root module sees, even for a `@@rules_java+//...` pattern; post-release, every external
        // repository was indexed with 0 packages).
        let asked = full.repo.clone();
        let (shown, ext_packages) =
            if asked.is_empty() { (None, Vec::new()) } else { index_query::external_packages(&e.packages) };
        if let Some(apparent) = asked.strip_prefix('@').map(str::to_string) {
            let canonical = shown
                .clone()
                .or_else(|| self.query.repos().canonical(&apparent).filter(|c| !c.is_empty()))
                .or_else(|| self.ext.output_base().and_then(|ob| super::extrepo::fetched_repo(ob, &apparent)));
            let Some(canonical) = canonical else {
                crate::lifecycle::log::line(&format!(
                    "index: @{apparent}//... has no packages or no known canonical name (exit {:?}, {} packages)",
                    e.code,
                    ext_packages.len()
                ));
                self.full = None;
                self.ready_status();
                return;
            };
            self.learn_name(&apparent, &canonical);
            let Some(full) = self.full.as_mut() else { return };
            full.repo = canonical;
        } else if let Some(c) = shown.as_deref().filter(|c| !asked.is_empty() && *c != asked) {
            crate::lifecycle::log::line(&format!("index: @@{asked}//... listed packages of @@{c}"));
        }
        let Some(full) = self.full.as_mut() else { return };
        let repo = full.repo.clone();
        if repo.is_empty() {
            full.lockfile = Some(std::fs::read_to_string(self.cfg.workspace.join("MODULE.bazel.lock")).ok());
        }
        let mut local: Vec<String> = Vec::new();
        let mut packages: Vec<String> = if repo.is_empty() {
            e.packages.into_iter().filter(|p| !p.starts_with('@') && !t0_skipped_package(p)).collect()
        } else {
            ext_packages
        };
        if !matches!(e.code, Some(0 | 3)) || (packages.is_empty() && repo.is_empty()) {
            crate::lifecycle::log::line(&format!(
                "index: package list failed (exit {:?}, {:?}); using the T0 packages",
                e.code,
                e.err.sample.first()
            ));
            if repo.is_empty() {
                packages = self.t0.packages.keys().cloned().collect();
            } else if packages.is_empty() {
                self.full = None;
                self.ready_status();
                return;
            }
        }
        if repo.is_empty() {
            // Bazel's list omits packages that failed to load and packages without rules; both are known to T0. The
            // former (named by the list's errors) are queried, so that they are flagged PKG_FAILED; the latter are
            // indexed as empty packages without a query (instead of staying T0 hints).
            let listed: BTreeSet<String> = packages.iter().cloned().collect();
            let errs: Vec<String> = e
                .err
                .failed
                .iter()
                .filter(|p| !p.starts_with("@@") && !listed.contains(*p) && !t0_skipped_package(p))
                .cloned()
                .collect();
            let t0_only: Vec<String> = self.t0.packages.keys().filter(|p| !listed.contains(*p)).cloned().collect();
            let only_bazel = listed.iter().filter(|p| !self.t0.packages.contains_key(*p)).count();
            if only_bazel + t0_only.len() + errs.len() > 0 {
                crate::lifecycle::log::line(&format!(
                    "index: package list differs from T0: {only_bazel} only in Bazel's list (symlinked dirs?), {} only in \
                     T0 (no rules or broken), {} named by errors",
                    t0_only.len(),
                    errs.len()
                ));
            }
            packages.extend(errs.iter().cloned());
            local = t0_only.into_iter().filter(|p| !errs.contains(p)).collect();
        }
        // Order: recently used packages first, then path order (§5.4.2 step 2).
        let set: HashSet<&String> = packages.iter().collect();
        let mut ordered: Vec<String> = Vec::with_capacity(packages.len());
        let mut used: HashSet<String> = HashSet::new();
        if repo.is_empty() {
            for p in &self.recent {
                if set.contains(p) && used.insert(p.clone()) {
                    ordered.push(p.clone());
                }
            }
        }
        packages.sort();
        for p in packages {
            if !used.contains(&p) {
                ordered.push(p);
            }
        }
        let shards = index_query::shard_packages(&ordered, self.cfg.shard_packages);
        let meta = self.base_meta(&repo);
        let local_recs: Vec<PackageRecord> =
            local.iter().map(|p| self.package_record(p, None, PkgState::Ok, Vec::new())).collect();
        let Some(full) = self.full.as_mut() else { return };
        match self.store.begin_base(meta, None).and_then(|mut b| {
            // Rule-less packages: one local pseudo-shard, done at once.
            for r in local_recs {
                b.add_package(r, LOCAL_SHARD, 0, 0)?;
            }
            b.shard_done(LOCAL_SHARD, 0)?;
            Ok(b)
        }) {
            Ok(b) => {
                full.plan.local = local.clone();
                full.plan.generation = b.resume_point().generation;
                full.plan.repo = repo;
                full.plan.shards = shards;
                full.builder = Some(b);
                full.phase = FullPhase::Shards;
                full.persist(&self.cfg);
                for p in &local {
                    self.mark_indexed(p, true, Some(&[]));
                }
                self.next_shard();
            }
            Err(err) => {
                crate::lifecycle::log::line(&format!("index: cannot start a base build: {err:?}"));
                self.full = None;
                self.ready_status();
            }
        }
    }

    /// Submits the next undone shard, or commits.
    pub(crate) fn next_shard(&mut self) {
        self.submit_next(None);
    }

    /// Submits the next undone shard other than `finishing` (a shard whose records are complete but not yet marked
    /// done); without one, and with `finishing = None`, re-queries split packages or commits. Returns whether a shard
    /// was submitted.
    fn submit_next(&mut self, finishing: Option<u32>) -> bool {
        let Some(full) = self.full.as_mut() else { return false };
        if full.job.is_some() {
            return false;
        }
        let Some((i, last)) = full.plan.next_undone(finishing) else {
            if finishing.is_some() {
                // The finishing shard is the last one: it is marked done first, then this runs again.
                return false;
            }
            if !full.requery.is_empty() {
                let pkgs: Vec<String> = std::mem::take(&mut full.requery).into_iter().collect();
                crate::lifecycle::log::line(&format!(
                    "index: re-querying {} packages printed in pieces (U-34)",
                    pkgs.len()
                ));
                full.plan.shards.push(pkgs);
                full.persist(&self.cfg);
                return self.submit_next(None);
            }
            self.commit_full();
            return false;
        };
        if !self.shared.may_run() {
            // Resumed when the gate opens (pump → start_full is not re-run; poll from tick).
            return false;
        }
        let n = full.plan.shards.len();
        let packages = full.plan.shards.get(i as usize).cloned().unwrap_or_default();
        let body = ShardBody {
            key: full.key,
            shard: i,
            repo: full.repo.clone(),
            packages,
            format: self.cfg.format,
            ws: self.ws.clone(),
            dir: self.cfg.shard_dir(),
            tx: self.tx.clone(),
            seq: self.seq.clone(),
            attempts: self.attempts.clone(),
            attempt: 0,
            cur_seq: 0,
            reader: None,
            err: ErrScan::default(),
            crash_retried: false,
            pending: self.pending_bytes.clone(),
            sent_bytes: 0,
            started: std::time::Instant::now(),
        };
        let title = if full.repo.is_empty() {
            format!("Index: shard {}/{}", i + 1, n)
        } else {
            format!("Index @{}: shard {}/{}", full.repo, i + 1, n)
        };
        let mut spec = JobSpec::new(JobKind::Index, title, Prio::P2);
        spec.class = JobClass::T1Shard;
        spec.lane = LaneChoice::Index;
        spec.probe_heap_after = last;
        full.seen.clear();
        if let Some(e) = full.ended.take() {
            full.between.push(e.elapsed());
        }
        full.shard = Some(i);
        full.job = Some(self.lanes.submit(spec, Box::new(body)));
        true
    }

    pub(crate) fn on_shard(&mut self, m: ShardMsg) {
        match m {
            ShardMsg::Records { key, shard, attempt, seq, pkgs, bytes } => {
                let pending = self.pending_bytes.clone();
                let _release = Release(pending, bytes);
                let Some(full) = self.full.as_ref().filter(|f| f.key == key && f.shard == Some(shard)) else { return };
                let repo = full.repo.clone();
                let mut recs: Vec<PackageRecord> = Vec::with_capacity(pkgs.len());
                let mut names: Vec<String> = Vec::with_capacity(pkgs.len());
                for mut p in pkgs {
                    if p.repo != repo {
                        // An apparent name (the shard query passes `--consistent_labels`; kept as a safety net).
                        if repo.is_empty() || self.query.repos().canonical(&p.repo).as_deref() != Some(repo.as_str()) {
                            continue;
                        }
                        p.repo = repo.clone();
                    }
                    if repo.is_empty() {
                        self.note_targets(&p.pkg, &p.targets);
                    }
                    names.push(p.pkg.clone());
                    recs.push(self.record_of(&repo, p, PkgState::Ok));
                }
                let Some(full) = self.full.as_mut() else { return };
                let seen = full.seen.entry(attempt).or_default();
                seen.extend(names);
                let Some(b) = full.builder.as_mut() else { return };
                for r in recs {
                    if let Err(e) = b.add_package(r, shard, attempt, seq) {
                        crate::lifecycle::log::line(&format!("index: add_package failed: {e:?}"));
                    }
                }
            }
            ShardMsg::End { key, shard, attempt, seq, outcome, ended } => {
                let Some(full) = self.full.as_mut().filter(|f| f.key == key && f.shard == Some(shard)) else { return };
                full.job = None;
                full.shard = None;
                full.ended = Some(ended);
                match outcome {
                    ShardOutcome::Cancelled => {
                        crate::lifecycle::log::line("index: full T1 cancelled; resumable");
                        if let Some(f) = self.full.take() {
                            f.persist(&self.cfg);
                        }
                        self.ready_status();
                    }
                    ShardOutcome::Halve { code, err } => self.halve(shard, attempt, seq, code, err),
                    ShardOutcome::Done { code, err, too_large, split, parse_errors } => {
                        // Pipelining: the next shard's Bazel command starts before this shard's records are spilled
                        // and marked done (sort, fsync, `jobs/t1.json`), so that indexer time overlaps Bazel time
                        // instead of adding to the daemon share (§1.4 rule 3). A crash in between re-runs this shard.
                        let seen = full.seen.remove(&attempt).unwrap_or_default();
                        self.submit_next(Some(shard));
                        self.shard_done(shard, attempt, seq, code, err, too_large, split, parse_errors, seen)
                    }
                }
            }
        }
    }

    /// A query result → a package record (T0 facts for the main repository).
    pub(crate) fn record_of(&self, repo: &str, p: PkgTargets, state: PkgState) -> PackageRecord {
        if repo.is_empty() {
            self.package_record(&p.pkg, p.build_file, state, p.targets)
        } else {
            PackageRecord {
                repo: repo.to_string(),
                build_file: p.build_file.unwrap_or_else(|| t0_walk::join(&p.pkg, "BUILD.bazel")),
                pkg: p.pkg,
                build_hash: 0,
                state,
                loads: Vec::new(),
                targets: p.targets,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn shard_done(
        &mut self,
        shard: u32,
        attempt: u32,
        seq: u64,
        code: i32,
        err: ErrScan,
        too_large: BTreeSet<(String, String)>,
        split: BTreeSet<(String, String)>,
        parse_errors: u64,
        seen: HashSet<String>,
    ) {
        let snap = self.store.snapshot();
        let Some(full) = self.full.as_ref() else { return };
        let repo = full.repo.clone();
        let packages: Vec<String> = full.plan.shards.get(shard as usize).cloned().unwrap_or_default();
        let named = failed_packages(&err.failed, &repo, self.query.repos());
        let mut failed: BTreeSet<String> = BTreeSet::new();
        for p in &packages {
            if named.contains(p) || too_large.contains(&(repo.clone(), p.clone())) {
                failed.insert(p.clone());
            }
        }
        let split: BTreeSet<String> =
            split.into_iter().filter(|(r, p)| *r == repo && !failed.contains(p)).map(|(_, p)| p).collect();
        let mut extra: Vec<PackageRecord> = Vec::new();
        for p in &failed {
            let prev = self.previous_targets(&snap, &repo, p);
            let mut r = self.record_of(
                &repo,
                PkgTargets { repo: repo.clone(), pkg: p.clone(), build_file: None, targets: prev },
                PkgState::Failed,
            );
            r.state = PkgState::Failed;
            extra.push(r);
        }
        for p in packages.iter().filter(|p| !seen.contains(*p) && !failed.contains(*p)) {
            extra.push(self.record_of(
                &repo,
                PkgTargets { repo: repo.clone(), pkg: p.clone(), build_file: None, targets: Vec::new() },
                PkgState::Ok,
            ));
        }
        let Some(full) = self.full.as_mut() else { return };
        let Some(b) = full.builder.as_mut() else { return };
        for r in extra {
            if let Err(e) = b.add_package(r, shard, attempt, seq) {
                crate::lifecycle::log::line(&format!("index: add_package failed: {e:?}"));
            }
        }
        match b.shard_done(shard, attempt) {
            Ok(resume) => {
                full.plan.pairs = resume.done;
                full.plan.done.push(shard);
                full.plan.packages_done += packages.len() as u64;
                full.requery.extend(split);
                full.persist(&self.cfg);
            }
            Err(e) => {
                crate::lifecycle::log::line(&format!("index: shard_done failed: {e:?}; retrying the shard"));
                return self.next_shard();
            }
        }
        if code == 3 || !failed.is_empty() {
            crate::lifecycle::log::line(&format!(
                "index: shard {shard}: {} packages failed ({:?})",
                failed.len(),
                err.sample.first()
            ));
        }
        if repo.is_empty() {
            for p in &packages {
                self.mark_indexed(p, !failed.contains(p), None);
            }
        }
        if parse_errors > 0 {
            self.shared.update(|s| s.parse_errors += parse_errors);
        }
        let (done, total) = self.full.as_ref().map_or((0, 0), |f| (f.plan.packages_done, f.plan.total_packages()));
        self.shared.update(|s| s.progress = Some((done, total)));
        let reason = self.full.as_ref().map(|f| f.plan.reason.clone()).unwrap_or_default();
        self.status(
            Phase::Indexing { done, total: Some(total) },
            format!("Index: refreshing ({reason}) {done}/{total} packages"),
            true,
        );
        self.next_shard();
    }

    fn halve(&mut self, shard: u32, attempt: u32, seq: u64, code: Option<i32>, err: ErrScan) {
        let snap = self.store.snapshot();
        let Some(full) = self.full.as_mut() else { return };
        let packages: Vec<String> = full.plan.shards.get(shard as usize).cloned().unwrap_or_default();
        let repo = full.repo.clone();
        crate::lifecycle::log::line(&format!(
            "index: shard {shard} ({} packages) failed with exit {code:?} without package errors ({:?}); halving",
            packages.len(),
            err.sample.first()
        ));
        if packages.len() > 1 {
            let mid = packages.len() / 2;
            full.plan.shards.push(packages.get(..mid).unwrap_or_default().to_vec());
            full.plan.shards.push(packages.get(mid..).unwrap_or_default().to_vec());
            full.plan.dropped.push(shard);
            full.persist(&self.cfg);
            self.next_shard();
            return;
        }
        // A single package that fails on its own: flagged, previous records kept.
        let Some(p) = packages.first().cloned() else {
            full.plan.dropped.push(shard);
            return self.next_shard();
        };
        let prev = previous_targets_for(&snap, &repo, &p);
        let rec = self.record_of(
            &repo,
            PkgTargets { repo: repo.clone(), pkg: p.clone(), build_file: None, targets: prev },
            PkgState::Failed,
        );
        let Some(full) = self.full.as_mut() else { return };
        if let Some(b) = full.builder.as_mut() {
            let _ = b.add_package(rec, shard, attempt, seq);
            if let Ok(resume) = b.shard_done(shard, attempt) {
                full.plan.pairs = resume.done;
                full.plan.done.push(shard);
                full.plan.packages_done += 1;
            }
        }
        full.persist(&self.cfg);
        if repo.is_empty() {
            self.mark_indexed(&p, false, None);
        }
        self.next_shard();
    }

    fn commit_full(&mut self) {
        let Some(mut full) = self.full.take() else { return };
        let Some(b) = full.builder.take() else { return };
        if let Some(e) = full.ended.take() {
            full.between.push(e.elapsed());
        }
        let repo = full.repo.clone();
        self.status(
            Phase::Indexing { done: full.plan.packages_done, total: Some(full.plan.packages_done) },
            "Index: committing".into(),
            true,
        );
        let started = std::time::Instant::now();
        match self.store.commit_base(b) {
            Ok(g) => {
                let _ = std::fs::remove_file(self.cfg.t1_job_path());
                if repo.is_empty() {
                    if let Some(lock) = full.lockfile.take() {
                        self.save_lock_copy(lock.as_deref());
                    }
                    let commit = self.t0.commit.clone();
                    let gcd = self.t0.git_common_dir.clone();
                    let walk_ms = self.t0.walk_ms;
                    if let Err(e) = self.store.set_meta(|m| {
                        m.t1_complete = true;
                        m.attrs_hash = super::attrs_hash();
                        m.commit = commit;
                        m.git_common_dir = gcd;
                        m.t0_walk_ms = walk_ms;
                    }) {
                        crate::lifecycle::log::line(&format!("index: set_meta failed: {e:?}"));
                    }
                    let exts = self.t0.top_src_exts();
                    // The value a restarted daemon reports for this base (its files' newest mtime), so that
                    // `built_at_ms` stays put across a restart (daemon-e2e reopen `no-reindex`).
                    let built_at = match super::base_built_at_ms(&self.cfg.store.dir) {
                        0 => super::now_ms(),
                        t => t,
                    };
                    self.shared.update(|s| {
                        s.t1_complete = true;
                        s.built_at_ms = built_at;
                        s.progress = None;
                        s.src_exts = exts;
                    });
                } else {
                    self.ext.indexed(&repo);
                }
                crate::lifecycle::log::line(&format!(
                    "index: full T1 {} committed as generation {g} in {} ms (commit), {} packages; indexer {} ms \
                     between shards (max {} ms, {} shards)",
                    if repo.is_empty() { "//...".to_string() } else { format!("@@{repo}//...") },
                    started.elapsed().as_millis(),
                    full.plan.packages_done,
                    full.between.iter().sum::<std::time::Duration>().as_millis(),
                    full.between.iter().max().copied().unwrap_or_default().as_millis(),
                    full.between.len()
                ));
                self.install(Some(Vec::new()));
                self.refresh_disk();
                self.t0_dirty = true;
                self.save_t0(true);
            }
            Err(e) => {
                crate::lifecycle::log::line(&format!("index: commit of the full T1 failed: {e:?}"));
            }
        }
        self.ready_status();
        self.pump();
    }
}

/// Releases backpressure bytes when dropped (after the records were added, or dropped as stale).
struct Release(Arc<AtomicU64>, u64);

impl Drop for Release {
    fn drop(&mut self) {
        let _ = self.0.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(v.saturating_sub(self.1)));
    }
}

fn previous_targets_for(snap: &gd_store::Snapshot, repo: &str, pkg: &str) -> Vec<gd_store::TargetRecord> {
    super::previous_targets(snap, repo, pkg)
}
