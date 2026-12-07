//! `batch_labels` / `LabelBatcher`: the HG test vectors of `BazelBuildTargetSharderTest` (calculateTargetBatches
//! part), the split rule, equivalence with [`super::super::shard`] on labels, topological rank and adaptive sizes.

use super::*;
use crate::scope::shard;
use gd_core::testutil::Lcg;
use gd_label::patterns::TargetPattern;

/// HG order: every rank 0.
fn hg(labels: &[&str], soft: usize) -> Vec<Vec<String>> {
    batch_labels(labels.iter().map(|l| (l.to_string(), 0)), soft)
}

fn v(labels: &[&str]) -> Vec<String> {
    labels.iter().map(|s| s.to_string()).collect()
}

fn sorted(labels: &[&str]) -> Vec<String> {
    let mut v = v(labels);
    v.sort();
    v
}

// --- HG BazelBuildTargetSharderTest (calculateTargetBatches) ---

#[test]
fn hg_two_repositories_never_share_a_batch() {
    let (main, canonical, apparent) = ("//a:a", "@@rules_java+//a:a", "@rules_java//a:a");
    let b = hg(&[main, canonical, apparent], 100);
    assert_eq!(b.len(), 3);
    assert!(b.iter().all(|x| x.len() == 1));
    assert_eq!(b.concat(), v(&[main, canonical, apparent]));
}

#[test]
fn hg_a_batch_of_one_repository_still_fills_up_to_the_soft_shard_size() {
    let main = ["//a:a", "//b:b"];
    let other = ["@@other//a:a", "@@other//b:b"];
    assert_eq!(hg(&[main[0], main[1], other[0], other[1]], 4), vec![v(&main), v(&other)]);
}

#[test]
fn hg_the_targets_of_one_package_stay_in_one_batch() {
    let pkg = ["//a:one", "//a:two", "//a:three"];
    assert_eq!(hg(&pkg, 2), vec![sorted(&pkg)]);
}

#[test]
fn hg_a_package_that_passes_the_soft_shard_size_does_not_take_the_next_package() {
    let big = ["//a:one", "//a:two", "//a:three"];
    assert_eq!(hg(&[big[0], big[1], big[2], "//b:one"], 2), vec![sorted(&big), v(&["//b:one"])]);
}

#[test]
fn hg_a_batch_takes_several_small_packages() {
    assert_eq!(hg(&["//a:a", "//b:b", "//c:c"], 2), vec![v(&["//a:a", "//b:b"]), v(&["//c:c"])]);
    // Input order does not matter (HG sorts).
    assert_eq!(hg(&["//c:c", "//a:a", "//b:b"], 2), vec![v(&["//a:a", "//b:b"]), v(&["//c:c"])]);
}

#[test]
fn hg_a_subpackage_is_a_package_of_its_own() {
    let b = hg(&["//a:a", "//a/b:b"], 1);
    assert_eq!(b.len(), 2);
    assert_eq!(b.concat(), v(&["//a/b:b", "//a:a"]));
}

#[test]
fn hg_no_target_gives_no_batch() {
    assert!(hg(&[], 10).is_empty());
    assert!(LabelBatcher::<String>::new(Vec::new()).next_batch(10).is_none());
}

#[test]
fn hg_shard_size_zero_is_clamped() {
    // HG rejects 0 (`require`); a library without panics clamps to 1 like `scope::shard`.
    assert_eq!(hg(&["//a:a", "//b:b"], 0), vec![v(&["//a:a"]), v(&["//b:b"])]);
}

#[test]
fn hg_huge_package_is_split_into_max_chunks() {
    let n = MAX_TARGET_SHARD_SIZE * 2 + 5;
    let mut labels: Vec<String> = (0..n).map(|i| format!("//big:t{i:06}")).collect();
    labels.push("//a:a".into());
    labels.push("//c:c".into());
    let b = batch_labels(labels.iter().map(|l| (l.as_str(), 0)), 50_000);
    let sizes: Vec<usize> = b.iter().map(Vec::len).collect();
    // `//a:a` closes before the split package, the split chunks stand alone, `//c:c` starts a new batch.
    assert_eq!(sizes, vec![1, MAX_TARGET_SHARD_SIZE, MAX_TARGET_SHARD_SIZE, 5, 1]);
    assert_eq!(b[0], vec!["//a:a"]);
    assert_eq!(b[1][0], "//big:t000000");
    assert_eq!(b[3][4], format!("//big:t{:06}", n - 1));
    assert_eq!(b[4], vec!["//c:c"]);
    // A package of exactly MAX is not split and fills its own batch.
    let exact: Vec<String> = (0..MAX_TARGET_SHARD_SIZE).map(|i| format!("//e:t{i:06}")).collect();
    let b = batch_labels(exact.iter().map(|l| (l.as_str(), 0)).chain([("//f:f", 0)]), 10);
    assert_eq!(b.iter().map(Vec::len).collect::<Vec<_>>(), vec![MAX_TARGET_SHARD_SIZE, 1]);
}

#[test]
fn duplicates_are_kept_once_with_lowest_rank() {
    let b = batch_labels([("//b:b", 9), ("//a:a", 5), ("//b:b", 1), ("//a:a", 7)], 1);
    // //b:b has rank 1 (< 5): it goes first.
    assert_eq!(b, vec![vec!["//b:b"], vec!["//a:a"]]);
}

#[test]
fn repo_and_package_of_labels() {
    assert_eq!(label_repo_and_package("//a/b:c"), ("", "a/b"));
    assert_eq!(label_repo_and_package("//:c"), ("", ""));
    assert_eq!(label_repo_and_package("@@r+//x:y"), ("@@r+", "x"));
    assert_eq!(label_repo_and_package("@r//x/y"), ("@r", "x/y"));
    assert_eq!(label_repo_and_package("@@//x:y"), ("", "x"));
    assert_eq!(label_repo_and_package("@//x:y"), ("", "x"));
    assert_eq!(label_repo_and_package(" //p:q:r "), ("", "p"));
}

/// Same answers as the pattern sharder (HG `shardTargetsToBatches` without excludes) on random concrete labels.
#[test]
fn equals_pattern_shard_on_labels() {
    let mut rng = Lcg::new(2403);
    let repos = ["", "@@rules_x+", "@ext", "@@zz"];
    for round in 0..200 {
        let n = rng.below(60);
        let mut labels: Vec<String> = Vec::new();
        for _ in 0..n {
            let repo = repos[rng.below(repos.len())];
            let depth = rng.below(3);
            let pkg: Vec<String> = (0..depth).map(|_| format!("p{}", rng.below(4))).collect();
            labels.push(format!("{repo}//{}:t{}", pkg.join("/"), rng.below(5)));
        }
        labels.sort();
        labels.dedup();
        let soft = 1 + rng.below(8);
        let pats: Vec<TargetPattern> =
            labels.iter().map(|l| TargetPattern { text: l.clone(), exclude: false }).collect();
        let want: Vec<Vec<String>> =
            shard(&pats, soft).into_iter().map(|b| b.into_iter().map(|p| p.text).collect()).collect();
        // Shuffled input with a constant rank.
        let mut shuffled = labels.clone();
        for i in (1..shuffled.len()).rev() {
            shuffled.swap(i, rng.below(i + 1));
        }
        assert_eq!(batch_labels(shuffled.into_iter().map(|l| (l, 7)), soft), want, "round {round} soft {soft}");
    }
}

/// Packages whose labels sort opposite to their dependency order: `//p0` depends on `//p1` … on `//p9` (the deepest).
#[test]
fn topological_rank_puts_dependencies_first() {
    // Rank = position in a dependencies-first topological order: p9 → 0, p8 → 1, …
    let mut labels: Vec<(String, u64)> = Vec::new();
    for p in 0..10u64 {
        for t in 0..3u64 {
            // Within a package, targets may have different ranks; the package rank is the highest.
            labels.push((format!("//p{p}:t{t}"), (9 - p) * 10 + t));
        }
    }
    let ranked = batch_labels(labels.iter().map(|(l, r)| (l.as_str(), *r)), 6);
    let pkgs: Vec<Vec<&str>> = ranked.iter().map(|b| b.iter().map(|l| label_repo_and_package(l).1).collect()).collect();
    assert_eq!(
        pkgs,
        vec![
            vec!["p9", "p9", "p9", "p8", "p8", "p8"],
            vec!["p7", "p7", "p7", "p6", "p6", "p6"],
            vec!["p5", "p5", "p5", "p4", "p4", "p4"],
            vec!["p3", "p3", "p3", "p2", "p2", "p2"],
            vec!["p1", "p1", "p1", "p0", "p0", "p0"],
        ]
    );
    // Every dependency is in the same or an earlier batch.
    let batch_of = |p: u64| ranked.iter().position(|b| b.iter().any(|l| l.starts_with(&format!("//p{p}:")))).unwrap();
    for p in 0..9 {
        assert!(batch_of(p + 1) <= batch_of(p));
    }
    // Without ranks: HG's label order.
    let plain = batch_labels(labels.iter().map(|(l, _)| (l.as_str(), 0)), 6);
    assert_eq!(plain[0][0], "//p0:t0");
    // Same multiset of labels either way.
    let mut a = ranked.concat();
    let mut b = plain.concat();
    a.sort();
    b.sort();
    assert_eq!(a, b);
}

#[test]
fn rank_chooses_between_repositories() {
    // The external repository's packages are dependencies of the main repository's.
    let labels = [("//app:bin", 10), ("//app:lib", 9), ("@@dep+//x:x", 1), ("@@dep+//y:y", 2), ("//tool:t", 3)];
    let b = batch_labels(labels, 10);
    assert_eq!(b, vec![vec!["@@dep+//x:x", "@@dep+//y:y"], vec!["//tool:t", "//app:bin", "//app:lib"]]);
    // Interleaved ranks across repositories: never a mixed batch; ordered by the next package's rank.
    let labels = [("//a:a", 1), ("@@r//b:b", 2), ("//c:c", 3), ("@@r//d:d", 4)];
    let mut batcher = LabelBatcher::new(labels);
    assert_eq!(batcher.next_batch(1), Some(vec!["//a:a"]));
    assert_eq!(batcher.next_batch(1), Some(vec!["@@r//b:b"]));
    assert_eq!(batcher.next_batch(10), Some(vec!["//c:c"]));
    assert_eq!(batcher.next_batch(10), Some(vec!["@@r//d:d"]));
    assert_eq!(batcher.next_batch(10), None);
}

#[test]
fn adaptive_sizes_per_call() {
    let labels: Vec<String> = (0..100).map(|i| format!("//p{i:03}:t")).collect();
    let mut b = LabelBatcher::new(labels.iter().map(|l| (l.as_str(), 0)));
    assert_eq!(b.remaining(), 100);
    let mut sizes = Vec::new();
    for want in [10, 30, 1, 0, 5, 1000] {
        let batch = b.next_batch(want).unwrap();
        sizes.push(batch.len());
    }
    assert_eq!(sizes, vec![10, 30, 1, 1, 5, 53]);
    assert_eq!(b.remaining(), 0);
    assert_eq!(b.next_batch(10), None);
    // The concatenation is HG's sorted order.
    let mut again = LabelBatcher::new(labels.iter().map(|l| (l.as_str(), 0)));
    let mut all = Vec::new();
    while let Some(x) = again.next_batch(7) {
        all.extend(x);
    }
    assert_eq!(all, labels.iter().map(String::as_str).collect::<Vec<_>>());
    // The iterator form uses the hard limit as soft size.
    assert_eq!(LabelBatcher::new(labels.iter().map(|l| (l.as_str(), 0))).count(), 1);
}

/// Budget (chosen here): batching a 200 000-label scope (the largest T2 scope of §1.3) ≤ 300 ms.
#[test]
#[ignore]
fn perf_batch_labels_200k() {
    let labels: Vec<String> = (0..200_000).map(|i| format!("//dir{}/pkg{}:target_{i}", i % 97, i / 20)).collect();
    let start = std::time::Instant::now();
    let b = batch_labels(labels.iter().enumerate().map(|(i, l)| (l.as_str(), (i * 7919 % 200_000) as u64)), 1000);
    let ms = start.elapsed().as_secs_f64() * 1e3;
    println!("perf_batch_labels_200k: {ms:.1} ms, {} batches", b.len());
    assert_eq!(b.iter().map(Vec::len).sum::<usize>(), 200_000);
    assert!(ms <= 3.0 * 300.0, "{ms} ms");
}
