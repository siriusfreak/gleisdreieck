//! T2 shard planning and resume (docs/DESIGN-v3-daemon.md §5.4.3, S-2).
//!
//! - Up to `shard_threshold` (5 000) scope targets: **one** shard with the project view's patterns themselves (the
//!   v2.1 sync build, byte for byte).
//! - Above: `gd_sync::scope::LabelBatcher` over the scope labels (HG `calculateTargetBatches`: sorted, one repository
//!   per batch, packages kept together) with a **dependency-first** rank from `Snapshot::closure_topo`, so later
//!   shards hit the analysis cache. External patterns the index does not hold form their own first shard.
//! - **Adaptive size**: start at `targetShardSize` (default 1 000), then scale each next shard so that the previous
//!   shard's wall time approaches 5 s (clamp 100–10 000).
//! - **OOM halving**: exit 33 splits the failed shard in two (run next) and halves the size of the rest.
//! - **Resume**: `<state>/jobs/t2-<h>.json` (header) + append-only `.done` (scope labels of committed shards), `.sum`
//!   (labels of committed summaries) and `.roots` (BEP root labels) survive a crash; a sync of the same scope continues
//!   with the labels not yet done.

use gd_sync::scope::LabelBatcher;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Smallest adaptive shard size (§5.4.3).
pub const MIN_SHARD: usize = 100;
/// Largest adaptive shard size (§5.4.3).
pub const MAX_SHARD: usize = 10_000;
/// Default `targetShardSize`.
pub const DEFAULT_SHARD: usize = 1_000;

/// What a shard builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShardItems {
    /// Target labels (one per line in the pattern file).
    Labels(Vec<String>),
    /// Target patterns verbatim (`-` = exclusion).
    Patterns(Vec<String>),
}

impl ShardItems {
    /// Number of items.
    pub fn len(&self) -> usize {
        match self {
            Self::Labels(v) | Self::Patterns(v) => v.len(),
        }
    }

    /// No items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The pattern file text.
    pub fn file_text(&self) -> String {
        let v = match self {
            Self::Labels(v) | Self::Patterns(v) => v,
        };
        let mut s = String::new();
        for l in v {
            s.push_str(l);
            s.push('\n');
        }
        s
    }
}

/// The shard plan of one sync.
pub struct Plan {
    batcher: Option<LabelBatcher<String>>,
    first: VecDeque<ShardItems>,
    /// Current soft size.
    pub size: usize,
    /// Shards handed out.
    pub issued: usize,
}

impl Plan {
    /// One shard of the view's `patterns`.
    pub fn single(patterns: Vec<String>) -> Plan {
        let n = patterns.len();
        Plan { batcher: None, first: VecDeque::from([ShardItems::Patterns(patterns)]), size: n.max(1), issued: 0 }
    }

    /// Label shards (`labels` with their dependency rank; lower = earlier), plus a first shard of `external` patterns.
    pub fn sharded(labels: Vec<(String, u64)>, external: Vec<String>, size: usize) -> Plan {
        let mut first = VecDeque::new();
        if !external.is_empty() {
            first.push_back(ShardItems::Patterns(external));
        }
        Plan { batcher: Some(LabelBatcher::new(labels)), first, size: size.clamp(MIN_SHARD, MAX_SHARD), issued: 0 }
    }

    /// The next shard.
    pub fn next_shard(&mut self) -> Option<ShardItems> {
        let s = match self.first.pop_front() {
            Some(s) => Some(s),
            None => self.batcher.as_mut().and_then(|b| b.next_batch(self.size)).map(ShardItems::Labels),
        };
        let s = s.filter(|s| !s.is_empty())?;
        self.issued += 1;
        Some(s)
    }

    /// Estimated number of shards in total.
    pub fn estimated_total(&self) -> usize {
        let rest = self.batcher.as_ref().map_or(0, |b| b.remaining().div_ceil(self.size.max(1)));
        self.issued + self.first.len() + rest
    }

    /// Scales the size so that a shard of `n` items taking `wall` would take `target`.
    pub fn adapt(&mut self, n: usize, wall: Duration, target: Duration) {
        if n == 0 || wall.is_zero() || self.batcher.is_none() {
            return;
        }
        let per = wall.as_secs_f64() / n as f64;
        let want = (target.as_secs_f64() / per.max(1e-6)).round();
        let want = if want.is_finite() { want as usize } else { MAX_SHARD };
        self.size = want.clamp(MIN_SHARD, MAX_SHARD);
    }

    /// OOM: `failed` is split in two halves that run next; later shards get half the size. `false` when the shard
    /// cannot be split (one item).
    pub fn halve(&mut self, failed: ShardItems) -> bool {
        let (a, b) = match failed {
            ShardItems::Labels(mut v) if v.len() > 1 => {
                let b = v.split_off(v.len() / 2);
                (ShardItems::Labels(v), ShardItems::Labels(b))
            }
            ShardItems::Patterns(mut v) if v.iter().filter(|p| !p.starts_with('-')).count() > 1 => {
                let excl: Vec<String> = v.iter().filter(|p| p.starts_with('-')).cloned().collect();
                v.retain(|p| !p.starts_with('-'));
                let mut b = v.split_off(v.len() / 2);
                v.extend(excl.iter().cloned());
                b.extend(excl);
                (ShardItems::Patterns(v), ShardItems::Patterns(b))
            }
            _ => return false,
        };
        self.issued = self.issued.saturating_sub(1);
        self.first.push_front(b);
        self.first.push_front(a);
        self.size = (self.size / 2).max(MIN_SHARD.min(self.size.max(1)));
        true
    }

    /// The plan uses label shards.
    pub fn is_sharded(&self) -> bool {
        self.batcher.is_some()
    }
}

/// The resume header (`jobs/t2-<h>.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResumeHeader {
    /// Root.
    pub root: String,
    /// Scope fingerprint.
    pub key: u64,
    /// "Build and Sync".
    pub build: bool,
    /// Shards committed.
    pub shards_done: u32,
    /// Shards estimated.
    pub shards_total: u32,
    /// Current adaptive size.
    pub size: usize,
    /// Errors so far (partial outcome).
    pub errors: u32,
    /// Start (ms since the epoch).
    pub started_ms: u64,
}

/// The resume files of one root.
#[derive(Debug, Clone)]
pub struct ResumeFiles {
    base: PathBuf,
}

/// What a previous, interrupted sync left.
#[derive(Debug, Clone, Default)]
pub struct Resumed {
    /// Header.
    pub header: ResumeHeader,
    /// Scope labels already done.
    pub done: BTreeSet<String>,
    /// Labels whose summaries were committed.
    pub summaries: Vec<String>,
    /// BEP roots so far.
    pub roots: Vec<String>,
}

fn read_lines(p: &Path) -> Vec<String> {
    std::fs::read_to_string(p)
        .map(|t| t.lines().filter(|l| !l.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

impl ResumeFiles {
    /// The files of `root` under `<state>/jobs/`.
    pub fn new(state_dir: &Path, root: &str) -> ResumeFiles {
        ResumeFiles { base: state_dir.join("jobs").join(format!("t2-{}", gd_proto::paths::hash16(root))) }
    }

    fn path(&self, ext: &str) -> PathBuf {
        self.base.with_extension(ext)
    }

    /// The interrupted sync, if any.
    pub fn load(&self) -> Option<Resumed> {
        let header: ResumeHeader = serde_json::from_slice(&std::fs::read(self.path("json")).ok()?).ok()?;
        Some(Resumed {
            header,
            done: read_lines(&self.path("done")).into_iter().collect(),
            summaries: read_lines(&self.path("sum")),
            roots: read_lines(&self.path("roots")),
        })
    }

    /// Starts a fresh record (empty lists).
    pub fn begin(&self, h: &ResumeHeader) -> std::io::Result<()> {
        if let Some(d) = self.base.parent() {
            std::fs::create_dir_all(d)?;
        }
        for ext in ["done", "sum", "roots"] {
            std::fs::write(self.path(ext), "")?;
        }
        self.write_header(h)
    }

    /// Rewrites the header.
    pub fn write_header(&self, h: &ResumeHeader) -> std::io::Result<()> {
        let json = serde_json::to_vec(h).map_err(std::io::Error::other)?;
        crate::lifecycle::write_atomic(&self.path("json"), &json)
    }

    /// Appends a committed shard (lists first, header last: a crash in between repeats at most that shard).
    pub fn shard_done(
        &self,
        h: &ResumeHeader,
        done: &[String],
        summaries: &[String],
        roots: &[String],
    ) -> std::io::Result<()> {
        for (ext, list) in [("done", done), ("sum", summaries), ("roots", roots)] {
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(self.path(ext))?;
            let mut buf = String::new();
            for l in list {
                buf.push_str(l);
                buf.push('\n');
            }
            f.write_all(buf.as_bytes())?;
            f.sync_data()?;
        }
        self.write_header(h)
    }

    /// Deletes the record (the sync committed or was abandoned).
    pub fn clear(&self) {
        for ext in ["json", "done", "sum", "roots"] {
            let _ = std::fs::remove_file(self.path(ext));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_and_sharded_plans() {
        let mut p = Plan::single(vec!["//...".into(), "-//broken/...".into()]);
        assert_eq!(p.next_shard(), Some(ShardItems::Patterns(vec!["//...".into(), "-//broken/...".into()])));
        assert_eq!(p.next_shard(), None);
        let labels: Vec<(String, u64)> = (0..2_500).map(|i| (format!("//p{:04}:t", i), (2_500 - i) as u64)).collect();
        let mut p = Plan::sharded(labels, vec!["@ext//...".into()], 1_000);
        assert_eq!(p.next_shard(), Some(ShardItems::Patterns(vec!["@ext//...".into()])));
        let first = p.next_shard().unwrap();
        let ShardItems::Labels(v) = &first else { panic!() };
        assert_eq!(v.len(), 1_000);
        assert_eq!(v[0], "//p2499:t", "dependencies (lowest rank) first");
        p.adapt(1_000, Duration::from_secs(10), Duration::from_secs(5));
        assert_eq!(p.size, 500);
        p.adapt(500, Duration::from_millis(1), Duration::from_secs(5));
        assert_eq!(p.size, MAX_SHARD);
        p.adapt(100, Duration::from_secs(1000), Duration::from_secs(5));
        assert_eq!(p.size, MIN_SHARD);
    }

    #[test]
    fn oom_halves_the_shard_and_the_size() {
        let labels: Vec<(String, u64)> = (0..4_000).map(|i| (format!("//p{i:04}:t"), 0)).collect();
        let mut p = Plan::sharded(labels, Vec::new(), 2_000);
        let s = p.next_shard().unwrap();
        assert_eq!(s.len(), 2_000);
        assert!(p.halve(s));
        assert_eq!(p.size, 1_000);
        assert_eq!(p.next_shard().unwrap().len(), 1_000);
        assert_eq!(p.next_shard().unwrap().len(), 1_000);
        assert!(!p.halve(ShardItems::Labels(vec!["//a:b".into()])));
        let mut q = Plan::single(vec!["//a/...".into(), "//b/...".into(), "-//a/x/...".into()]);
        let s = q.next_shard().unwrap();
        assert!(q.halve(s));
        assert_eq!(q.next_shard(), Some(ShardItems::Patterns(vec!["//a/...".into(), "-//a/x/...".into()])));
        assert_eq!(q.next_shard(), Some(ShardItems::Patterns(vec!["//b/...".into(), "-//a/x/...".into()])));
    }

    #[test]
    fn resume_files_roundtrip() {
        let d = std::env::temp_dir().join(format!("gd24b-resume-{}", std::process::id()));
        let f = ResumeFiles::new(&d, "/root");
        assert!(f.load().is_none());
        let mut h = ResumeHeader { root: "/root".into(), key: 9, shards_total: 3, ..Default::default() };
        f.begin(&h).unwrap();
        h.shards_done = 1;
        f.shard_done(&h, &["//a:1".into()], &["//a:1".into(), "//dep:x".into()], &["//a:1".into()]).unwrap();
        let r = f.load().unwrap();
        assert_eq!(r.header.shards_done, 1);
        assert!(r.done.contains("//a:1"));
        assert_eq!(r.summaries.len(), 2);
        f.clear();
        assert!(f.load().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
