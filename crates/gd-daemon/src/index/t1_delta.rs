//! Lazy fills and deltas (docs/DESIGN-v3-daemon.md §5.4.2 items 1 and 3, §5.5.3): P1 queries of a few packages
//! (≤ 200 lazy, coalesced for 100 ms; ≤ 500 per delta batch) on the index lane (`--noblock_for_lock` on main; exit 9
//! reroutes to `qob` when enabled, else the job is parked), applied to the overlay as `Replace` (stored as `Patch`
//! above 5 000 targets by the store, S-6) or `Delete` with the query's `query_seq`, then `IndexChanged{packages}`.
//!
//! Failure handling: packages named by errors are flagged `PKG_FAILED` with their previous records; errors that
//! name no package split the batch in two (single packages are flagged); a package whose BUILD file is gone is
//! deleted.

use super::records::{ErrScan, PkgTargets, RecordReader};
use super::{Batch, Driver, Msg, SeqGen};
use crate::lanes::{After, AttemptCx, AttemptEnd, Disposition, JobBody, JobSpec, LaneChoice, Prio};
use gd_bazel_cli::Invocation;
use gd_bazel_cli::index_query::{self, IndexFormat};
use gd_proto::JobKind;
use gd_store::{DeltaEntry, PackageDelta, PkgState};
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// The lazy coalescer: packages touched within the window are queried together.
#[derive(Debug, Default)]
pub struct Lazy {
    pending: Vec<String>,
    set: HashSet<String>,
    due: Option<Instant>,
}

impl Lazy {
    /// Adds a package; the window starts with the first one.
    pub fn add(&mut self, pkg: String, now: Instant, window: Duration) {
        if self.set.insert(pkg.clone()) {
            self.pending.push(pkg);
        }
        if self.due.is_none() {
            self.due = Some(now + window);
        }
    }

    /// The window ended.
    pub fn due(&self, now: Instant) -> bool {
        self.due.is_some_and(|d| now >= d)
    }

    /// When the window ends.
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Takes everything pending.
    pub fn take(&mut self) -> Vec<String> {
        self.due = None;
        self.set.clear();
        std::mem::take(&mut self.pending)
    }
}

/// A batch in flight.
#[derive(Debug, Clone)]
pub struct Inflight {
    pub repo: String,
    pub packages: Vec<String>,
    /// BUILD hashes of `packages` (T0) when the query was submitted, and the driver's `load_epoch` then: a package
    /// asked for again while the query runs is re-queried only if one of them moved (a T0 re-walk racing the query
    /// re-reports unchanged packages).
    pub stamps: Vec<u64>,
    pub epoch: u64,
    pub why: &'static str,
    pub started: Instant,
}

/// End of a delta/lazy query.
pub struct DeltaEnd {
    pub job: u64,
    pub code: Option<i32>,
    pub cancelled: bool,
    pub seq: u64,
    pub pkgs: Vec<PkgTargets>,
    pub err: ErrScan,
    pub too_large: BTreeSet<(String, String)>,
    pub parse_errors: u64,
}

/// The job body of a lazy/delta query.
pub struct DeltaBody {
    job: Arc<std::sync::atomic::AtomicU64>,
    repo: String,
    packages: Vec<String>,
    format: IndexFormat,
    ws: String,
    dir: PathBuf,
    tx: Sender<Msg>,
    seq: Arc<SeqGen>,
    cur_seq: u64,
    reader: Option<RecordReader>,
    err: ErrScan,
    crash_retried: bool,
    name: String,
}

impl JobBody for DeltaBody {
    fn command(&mut self, cx: &AttemptCx<'_>) -> Result<Invocation, String> {
        self.job.store(cx.job, std::sync::atomic::Ordering::SeqCst);
        self.cur_seq = self.seq.next();
        self.reader = Some(RecordReader::buffered(self.format, &self.ws));
        self.err = ErrScan::default();
        self.name = format!("d-{}-{}.txt", cx.job, cx.attempt);
        let expr = index_query::index_expression(&self.repo, &self.packages);
        let file = self.dir.join(&self.name);
        Ok(index_query::index_query(&file.to_string_lossy(), Some(&expr), self.format))
    }

    fn stdout(&mut self, chunk: &[u8]) {
        if let Some(r) = self.reader.as_mut() {
            r.feed(chunk);
        }
    }

    fn stderr_line(&mut self, line: &str) {
        self.err.line(line, &self.ws);
    }

    fn finished(&mut self, end: &AttemptEnd) -> After {
        let _ = std::fs::remove_file(self.dir.join(&self.name));
        if !end.cancelled && end.disposition != Disposition::Final {
            self.reader = None;
            return After::Done;
        }
        if !end.cancelled && matches!(end.code, Some(33 | 37)) && !self.crash_retried {
            self.crash_retried = true;
            return After::Again;
        }
        let (pkgs, too_large, parse_errors) = match self.reader.take() {
            Some(mut r) => {
                let p = r.finish();
                (p, r.too_large, r.parse_errors)
            }
            None => (Vec::new(), BTreeSet::new(), 0),
        };
        let _ = self.tx.send(Msg::Delta(Box::new(DeltaEnd {
            job: end.job,
            code: end.code,
            cancelled: end.cancelled,
            seq: self.cur_seq,
            pkgs,
            err: std::mem::take(&mut self.err),
            too_large,
            parse_errors,
        })));
        After::Done
    }
}

impl Driver {
    pub(crate) fn flush_lazy(&mut self) {
        let pkgs: Vec<String> = self
            .lazy
            .take()
            .into_iter()
            .filter(|p| !self.inflight_pkgs.contains(p))
            .filter(|p| self.t0.packages.get(p).is_some_and(|x| x.ix == super::t0_walk::PkgIx::Hint))
            .collect();
        for chunk in pkgs.chunks(self.cfg.lazy_packages.max(1)) {
            self.queue_batch(Batch { repo: String::new(), packages: chunk.to_vec(), prio: Prio::P1, why: "lazy" });
        }
        self.pump();
    }

    /// Queues re-queries of main-repository packages in batches of ≤ `delta_packages`.
    pub(crate) fn queue_delta(&mut self, pkgs: Vec<String>, why: &'static str) {
        let mut pkgs: Vec<String> = pkgs
            .into_iter()
            .filter(|p| {
                if self.inflight_pkgs.contains(p) {
                    // Already queued or running: a running query may have read the old BUILD file, so query the
                    // package once more when it ends (dropped again if its batch had not been submitted yet).
                    self.requery_after.insert(p.clone());
                    false
                } else {
                    true
                }
            })
            .collect();
        pkgs.sort();
        pkgs.dedup();
        for chunk in pkgs.chunks(self.cfg.delta_packages.max(1)) {
            self.queue_batch(Batch { repo: String::new(), packages: chunk.to_vec(), prio: Prio::P1, why });
        }
        self.pump();
    }

    fn queue_batch(&mut self, b: Batch) {
        for p in &b.packages {
            self.inflight_pkgs.insert(p.clone());
        }
        self.batches.push_back(b);
    }

    pub(crate) fn submit_batch(&mut self, b: Batch) {
        // The query has not run yet, so it reads the latest files: no extra re-query needed for these.
        for p in &b.packages {
            self.requery_after.remove(p);
        }
        let job_cell = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let body = DeltaBody {
            job: job_cell,
            repo: b.repo.clone(),
            packages: b.packages.clone(),
            format: self.cfg.format,
            ws: self.ws.clone(),
            dir: self.cfg.shard_dir(),
            tx: self.tx.clone(),
            seq: self.seq.clone(),
            cur_seq: 0,
            reader: None,
            err: ErrScan::default(),
            crash_retried: false,
            name: String::new(),
        };
        let title =
            format!("Index: {} {} package{}", b.why, b.packages.len(), if b.packages.len() == 1 { "" } else { "s" });
        let mut spec = JobSpec::new(JobKind::Index, title, b.prio);
        spec.lane = LaneChoice::Index;
        spec.reroute_to_qob = true;
        let id = self.lanes.submit(spec, Box::new(body));
        let stamps = b.packages.iter().map(|p| self.build_stamp(&b.repo, p)).collect();
        self.inflight.insert(
            id,
            Inflight {
                repo: b.repo,
                packages: b.packages,
                stamps,
                epoch: self.load_epoch,
                why: b.why,
                started: Instant::now(),
            },
        );
    }

    pub(crate) fn on_delta(&mut self, e: DeltaEnd) {
        let Some(fl) = self.inflight.remove(&e.job) else { return };
        for p in &fl.packages {
            self.inflight_pkgs.remove(p);
        }
        let again: Vec<String> = fl
            .packages
            .iter()
            .zip(&fl.stamps)
            .filter(|(p, stamp)| {
                self.requery_after.remove(*p)
                    && (fl.epoch != self.load_epoch || self.build_stamp(&fl.repo, p) != **stamp)
            })
            .map(|(p, _)| p.clone())
            .collect();
        if e.cancelled {
            return;
        }
        self.on_delta_result(e, fl);
        // Changed while this query ran: query them again (after the result above, so the newer record wins).
        if !again.is_empty() {
            self.queue_delta(again, "edit");
        }
    }

    fn on_delta_result(&mut self, e: DeltaEnd, fl: Inflight) {
        if e.parse_errors > 0 {
            self.shared.update(|s| s.parse_errors += e.parse_errors);
        }
        let repo = fl.repo.clone();
        let ext_key = |p: &str| if repo.is_empty() { p.to_string() } else { format!("@@{repo}//{p}") };
        let ok_exit = matches!(e.code, Some(0 | 3));
        let named: Vec<String> = fl
            .packages
            .iter()
            .filter(|p| e.err.failed.contains(&ext_key(p)) || e.too_large.contains(&(repo.clone(), (*p).clone())))
            .cloned()
            .collect();
        if !ok_exit {
            // Not a keep_going result: only the named packages are known to be broken; the rest is queried again
            // (split in two when nothing was named, down to single packages, which are then flagged).
            let rest: Vec<String> = fl.packages.iter().filter(|p| !named.contains(p)).cloned().collect();
            let retry: Vec<Vec<String>> = if !named.is_empty() {
                if rest.is_empty() { Vec::new() } else { vec![rest] }
            } else if fl.packages.len() > 1 {
                let mid = fl.packages.len() / 2;
                vec![
                    fl.packages.get(..mid).unwrap_or_default().to_vec(),
                    fl.packages.get(mid..).unwrap_or_default().to_vec(),
                ]
            } else {
                Vec::new()
            };
            if !retry.is_empty() || !named.is_empty() {
                for r in retry {
                    self.queue_batch(Batch { repo: repo.clone(), packages: r, prio: Prio::P1, why: fl.why });
                }
                let named_set: BTreeSet<String> = named.iter().cloned().collect();
                self.flag_failed(&repo, &named_set, e.seq);
                self.pump();
                return;
            }
        }
        let attributable = ok_exit;
        let snap = self.store.snapshot();
        let mut by_pkg: std::collections::HashMap<String, PkgTargets> =
            e.pkgs.into_iter().filter(|p| p.repo == repo).map(|p| (p.pkg.clone(), p)).collect();
        let mut entries: Vec<DeltaEntry> = Vec::new();
        let mut changed: BTreeSet<String> = BTreeSet::new();
        for p in &fl.packages {
            let gone = repo.is_empty()
                && !self.t0.packages.contains_key(p)
                && !self.cfg.workspace.join(p).join("BUILD.bazel").is_file()
                && !self.cfg.workspace.join(p).join("BUILD").is_file();
            let failed =
                !attributable || e.err.failed.contains(&ext_key(p)) || e.too_large.contains(&(repo.clone(), p.clone()));
            if gone && !by_pkg.contains_key(p) {
                entries.push(DeltaEntry {
                    query_seq: e.seq,
                    delta: PackageDelta::Delete { repo: repo.clone(), pkg: p.clone() },
                });
                changed.insert(p.clone());
                continue;
            }
            if failed {
                let prev = self.previous_targets(&snap, &repo, p);
                let rec = self.record_of(
                    &repo,
                    PkgTargets { repo: repo.clone(), pkg: p.clone(), build_file: None, targets: prev },
                    PkgState::Failed,
                );
                entries.push(DeltaEntry { query_seq: e.seq, delta: PackageDelta::Replace(rec) });
                if repo.is_empty() {
                    self.mark_indexed(p, false, None);
                }
                changed.insert(p.clone());
                continue;
            }
            let pt = by_pkg.remove(p).unwrap_or(PkgTargets {
                repo: repo.clone(),
                pkg: p.clone(),
                build_file: None,
                targets: Vec::new(),
            });
            if repo.is_empty() {
                self.mark_indexed(p, true, Some(&pt.targets));
            }
            let rec = self.record_of(&repo, pt, PkgState::Ok);
            entries.push(DeltaEntry { query_seq: e.seq, delta: PackageDelta::Replace(rec) });
            changed.insert(p.clone());
        }
        self.apply_entries(entries, changed);
    }

    /// The T0 BUILD hash of a main-repository package (0 otherwise).
    fn build_stamp(&self, repo: &str, pkg: &str) -> u64 {
        if repo.is_empty() { self.t0.packages.get(pkg).map_or(0, |x| x.hash) } else { 0 }
    }

    /// Flags `pkgs` `PKG_FAILED` with their previous records (S-14).
    pub(crate) fn flag_failed(&mut self, repo: &str, pkgs: &BTreeSet<String>, seq: u64) {
        if pkgs.is_empty() {
            return;
        }
        let snap = self.store.snapshot();
        let mut entries = Vec::new();
        for p in pkgs {
            let prev = self.previous_targets(&snap, repo, p);
            let rec = self.record_of(
                repo,
                PkgTargets { repo: repo.to_string(), pkg: p.clone(), build_file: None, targets: prev },
                PkgState::Failed,
            );
            entries.push(DeltaEntry { query_seq: seq, delta: PackageDelta::Replace(rec) });
            if repo.is_empty() {
                self.mark_indexed(p, false, None);
            }
        }
        self.apply_entries(entries, pkgs.clone());
    }

    /// Applies overlay deltas and announces the packages.
    pub(crate) fn apply_entries(&mut self, entries: Vec<DeltaEntry>, changed: BTreeSet<String>) {
        if entries.is_empty() {
            return;
        }
        match self.store.apply(entries) {
            Ok(_) => {
                self.install(Some(super::sorted(&changed)));
                self.maybe_compact();
            }
            Err(e) => {
                crate::lifecycle::log::line(&format!("index: overlay append failed: {e:?}"));
            }
        }
    }

    /// Compacts when the store says so (never while a base build is open, S-5; the store enforces it too).
    fn maybe_compact(&mut self) {
        if self.full.is_some() || !self.store.needs_compaction() {
            return;
        }
        let t = gd_store::CancelToken::new();
        let started = Instant::now();
        match self.store.compact(&t) {
            Ok(g) => {
                crate::lifecycle::log::line(&format!(
                    "index: compaction → generation {g} in {} ms",
                    started.elapsed().as_millis()
                ));
                self.install(None);
                self.refresh_disk();
            }
            Err(e) => {
                crate::lifecycle::log::line(&format!("index: compaction failed: {e:?}"));
            }
        }
    }
}
