//! T2 shard batching over individual labels (docs/DESIGN-v3-daemon.md §5.4.3, WP24a-3): a port of HG
//! `BazelBuildTargetSharder.calculateTargetBatches` that takes an iterator (the daemon's `Snapshot::scope_iter`, no
//! pattern list; S-16) and a **topological rank** per label, so that shards go dependencies first and later shards
//! hit the analysis cache (S-2), and that can hand out one batch at a time with a different size each time (adaptive
//! shard size, §5.4.3).
//!
//! HG rules, unchanged: labels sorted, one repository per batch, the targets of one package kept together, a batch
//! takes one more package only while it stays at or below the soft size (a single package larger than the soft size
//! still forms one batch), and a package above [`MAX_TARGET_SHARD_SIZE`] is split into chunks of that size.
//!
//! Rank: lower = earlier (a dependency has a lower rank than its dependents, e.g. its position in
//! `Snapshot::closure_topo`). A package's rank is the **highest** rank of its targets (it is ready once its last
//! target's dependencies are). Packages of a repository are taken in (rank, HG order); the next batch comes from the
//! repository whose next package has the lowest rank (ties: the repository that appears first in sorted label order).
//! With equal ranks everything reduces to HG's order exactly.

use std::collections::{HashMap, VecDeque};

use super::MAX_TARGET_SHARD_SIZE;

/// The remaining packages of one repository, in the order they are batched.
#[derive(Debug, Clone)]
struct RepoQueue<L> {
    pkgs: VecDeque<Pkg<L>>,
}

#[derive(Debug, Clone)]
struct Pkg<L> {
    /// Highest rank of the package's targets.
    rank: u64,
    /// Targets in the package before any was taken (decides the HG split rule).
    total: usize,
    /// Remaining targets, sorted by label.
    items: VecDeque<L>,
}

/// Batches handed out one at a time ([`LabelBatcher::next_batch`]); see the module docs for the rules.
#[derive(Debug, Clone)]
pub struct LabelBatcher<L> {
    repos: Vec<RepoQueue<L>>,
    remaining: usize,
}

/// Repository and package of a label in display or canonical form (`"//a/b:c"` → `("", "a/b")`,
/// `"@@r+//x:y"` → `("@@r+", "x")`); `""`, `"@"` and `"@@"` all name the main repository. A label without `:` is its
/// own package path (`"//a/b"` → `"a/b"`).
pub fn label_repo_and_package(label: &str) -> (&str, &str) {
    let label = label.trim();
    let (repo, rest) = label.split_once("//").unwrap_or(("", label));
    let repo = if repo == "@" || repo == "@@" { "" } else { repo };
    let pkg = rest.split_once(':').map_or(rest, |(p, _)| p);
    (repo, pkg)
}

impl<L: AsRef<str>> LabelBatcher<L> {
    /// Sorts and groups `(label, rank)` pairs. A label given more than once is kept once, with its lowest rank.
    pub fn new(labels: impl IntoIterator<Item = (L, u64)>) -> Self {
        let mut all: Vec<(L, u64)> = labels.into_iter().collect();
        all.sort_by(|a, b| a.0.as_ref().cmp(b.0.as_ref()).then(a.1.cmp(&b.1)));
        all.dedup_by(|later, first| later.0.as_ref() == first.0.as_ref());
        let remaining = all.len();

        // Group by repository (in order of first appearance), then by package (likewise), as HG's `groupBy`.
        let mut repos: Vec<Vec<Pkg<L>>> = Vec::new();
        let mut repo_idx: HashMap<String, usize> = HashMap::new();
        let mut pkg_idx: HashMap<(usize, String), usize> = HashMap::new();
        for (label, rank) in all {
            let (repo, pkg) = label_repo_and_package(label.as_ref());
            let ri = match repo_idx.get(repo) {
                Some(&i) => i,
                None => {
                    repo_idx.insert(repo.to_string(), repos.len());
                    repos.push(Vec::new());
                    repos.len() - 1
                }
            };
            let key = (ri, pkg.to_string());
            let Some(pkgs) = repos.get_mut(ri) else { continue };
            let pi = *pkg_idx.entry(key).or_insert_with(|| {
                pkgs.push(Pkg { rank: 0, total: 0, items: VecDeque::new() });
                pkgs.len() - 1
            });
            if let Some(p) = pkgs.get_mut(pi) {
                p.rank = p.rank.max(rank);
                p.total += 1;
                p.items.push_back(label);
            }
        }
        let repos = repos
            .into_iter()
            .map(|mut pkgs| {
                // Stable: equal ranks keep HG's order.
                pkgs.sort_by_key(|p| p.rank);
                RepoQueue { pkgs: pkgs.into() }
            })
            .collect();
        LabelBatcher { repos, remaining }
    }

    /// Labels not yet handed out.
    pub fn remaining(&self) -> usize {
        self.remaining
    }

    /// The next batch with soft size `soft_size` (clamped to `1..=MAX_TARGET_SHARD_SIZE`; HG rejects 0), `None` when
    /// every label was handed out. Calls may use different sizes (adaptive shard size).
    pub fn next_batch(&mut self, soft_size: usize) -> Option<Vec<L>> {
        let soft = soft_size.clamp(1, MAX_TARGET_SHARD_SIZE);
        let queue = self
            .repos
            .iter_mut()
            .filter_map(|q| {
                let rank = q.pkgs.front()?.rank;
                Some((rank, q))
            })
            .min_by_key(|(r, _)| *r)
            .map(|(_, q)| q)?;
        let mut batch: Vec<L> = Vec::new();
        if let Some(head) = queue.pkgs.front_mut()
            && head.total > MAX_TARGET_SHARD_SIZE
        {
            let n = head.items.len().min(MAX_TARGET_SHARD_SIZE);
            batch.extend(head.items.drain(..n));
            if head.items.is_empty() {
                queue.pkgs.pop_front();
            }
        } else {
            while let Some(p) = queue.pkgs.front() {
                let split = p.total > MAX_TARGET_SHARD_SIZE;
                let full = batch.len() + p.items.len() > soft;
                if !batch.is_empty() && (split || full) {
                    break;
                }
                let Some(p) = queue.pkgs.pop_front() else { break };
                batch.extend(p.items);
            }
        }
        self.remaining -= batch.len();
        Some(batch)
    }
}

impl<L: AsRef<str>> Iterator for LabelBatcher<L> {
    type Item = Vec<L>;

    /// [`LabelBatcher::next_batch`] with [`MAX_TARGET_SHARD_SIZE`] as the soft size; prefer `next_batch`.
    fn next(&mut self) -> Option<Vec<L>> {
        self.next_batch(MAX_TARGET_SHARD_SIZE)
    }
}

/// HG `calculateTargetBatches` on individual labels with a topological rank (`(label, rank)`, lower = dependencies;
/// pass a constant rank for HG's plain order), all batches at soft size `soft_size` (clamped to
/// `1..=MAX_TARGET_SHARD_SIZE`; HG rejects 0). No labels → no batches. See the module docs for the rules.
pub fn batch_labels<L: AsRef<str>>(labels: impl IntoIterator<Item = (L, u64)>, soft_size: usize) -> Vec<Vec<L>> {
    let mut b = LabelBatcher::new(labels);
    let mut out = Vec::new();
    while let Some(batch) = b.next_batch(soft_size) {
        out.push(batch);
    }
    out
}

#[cfg(test)]
mod tests;
