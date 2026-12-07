//! `configs::export_from` (WP24a-3 acceptance, docs/DESIGN-v3-daemon.md §5.10, §12.1 WP24a-3): the bounded top-k
//! equals the first k entries of the full v2.1 export, for random indexes with recent entries (labels and config
//! ids, stale and duplicated), duplicate labels, external and non-runnable targets and invalid entries; `export` is
//! unchanged. The v2.1 algorithm is kept verbatim below as the reference.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_core::testutil::Lcg;
use gd_index::{IndexSource, TargetIndex, TargetSummary};
use gd_runtest::argv::TestOutput;
use gd_runtest::configs::{self, ConfigSpec, Prefs};
use gd_runtest::ids;

/// The v2.1 `configs::export` (before WP24a-3), verbatim apart from the signature: the reference.
fn export_v21(targets: &[TargetSummary], common: &gd_bazel_cli::Common, prefs: &Prefs) -> Vec<ConfigSpec> {
    let mut out: Vec<ConfigSpec> = configs::adhoc().into_iter().filter(configs::is_valid).collect();
    let max = prefs.max.min(configs::MAX_ENTRIES.saturating_sub(out.len()));
    let mut seen: std::collections::BTreeSet<String> = out.iter().map(|c| c.id.clone()).collect();
    let runnable: Vec<&TargetSummary> = targets.iter().filter(|t| !t.external && t.is_runnable()).collect();
    let mut ordered: Vec<&TargetSummary> = Vec::new();
    for r in &prefs.recent {
        let found = if ids::kind_of(r).is_some() {
            runnable.iter().find(|t| {
                let kind = if t.is_test { ids::ConfigKind::Test } else { ids::ConfigKind::Run };
                ids::config_id(kind, &t.label) == *r
            })
        } else {
            let label = gd_index::display_label(r);
            runnable.iter().find(|t| t.label == label)
        };
        if let Some(t) = found {
            ordered.push(t);
        }
    }
    let mut by_label = runnable.clone();
    by_label.sort_by(|a, b| a.label.cmp(&b.label));
    ordered.extend(by_label.iter().filter(|t| t.is_test));
    ordered.extend(by_label.iter().filter(|t| !t.is_test));
    let mut count = 0usize;
    for t in ordered {
        if count >= max {
            break;
        }
        let Some(c) = configs::for_target(t, common, prefs) else { continue };
        if !configs::is_valid(&c) || !seen.insert(c.id.clone()) {
            continue;
        }
        out.push(c);
        count += 1;
    }
    out
}

fn common() -> gd_bazel_cli::Common {
    gd_bazel_cli::Common {
        tool_tag: "gleisdreieck:0.1.0".into(),
        color: false,
        build_flags: vec!["--config=ci".into()],
        sync_flags: Vec::new(),
        debug_flags: Vec::new(),
        user_flags: Vec::new(),
    }
}

const KINDS: &[&str] = &["java_test", "py_test", "go_test", "sh_binary", "py_binary", "java_library", "cc_library"];

/// A random target list: main and external labels, duplicates, over-long names (invalid config), mixed kinds.
fn random_targets(rng: &mut Lcg, n: usize) -> Vec<TargetSummary> {
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let kind = KINDS[rng.below(KINDS.len())];
        let repo = if rng.below(10) == 0 { "@@ext+" } else { "" };
        let name = if rng.below(40) == 0 { "x".repeat(130) } else { format!("t{}", rng.below(30)) };
        let label = format!("{repo}//p{}/q{}:{name}", rng.below(20), rng.below(3));
        let mut t = TargetSummary::new(&label, kind, IndexSource::Query);
        if rng.below(25) == 0 {
            // A test that is also executable, or a library made executable by the aspect.
            t.is_executable = true;
        }
        out.push(t);
    }
    out
}

fn random_recent(rng: &mut Lcg, targets: &[TargetSummary]) -> Vec<String> {
    let mut recent = Vec::new();
    for _ in 0..rng.below(12) {
        let r = match rng.below(5) {
            0 => "//gone:stale".to_string(),
            1 if !targets.is_empty() => {
                let t = &targets[rng.below(targets.len())];
                let kind = if t.is_test { ids::ConfigKind::Test } else { ids::ConfigKind::Run };
                ids::config_id(kind, &t.label)
            }
            2 if !targets.is_empty() => format!("@@{}", targets[rng.below(targets.len())].label),
            _ if !targets.is_empty() => targets[rng.below(targets.len())].label.clone(),
            _ => "//none:none".to_string(),
        };
        recent.push(r);
        if rng.below(4) == 0 {
            recent.push(recent[rng.below(recent.len())].clone());
        }
    }
    recent
}

fn prefs(max: usize, recent: Vec<String>) -> Prefs {
    Prefs {
        max,
        recent,
        bep_dir: "/data".into(),
        test_output: TestOutput::Errors,
        version: gd_core::BazelVersion::parse("8.2.0"),
    }
}

#[test]
fn top_k_equals_first_k_of_full_export() {
    let mut rng = Lcg::new(24_0003);
    let c = common();
    for round in 0..300 {
        let n = rng.below(400);
        let targets = random_targets(&mut rng, n);
        let recent = random_recent(&mut rng, &targets);
        let full = export_v21(&targets, &c, &prefs(usize::MAX, recent.clone()));
        assert!(full.iter().all(configs::is_valid));
        for k in [0, 1, 2, 5, 17, 100, 1200, usize::MAX] {
            let p = prefs(usize::MAX, recent.clone());
            let want: Vec<ConfigSpec> = full.iter().take(3usize.saturating_add(k)).cloned().collect();
            assert_eq!(configs::export_from(targets.iter(), &c, &p, k), want, "round {round} k {k}");
            // Owned items, and `prefs.max` as the limit.
            let p = prefs(k, recent.clone());
            assert_eq!(configs::export_from(targets.clone(), &c, &p, usize::MAX), want, "round {round} max {k}");
            // `export` (now a wrapper) still equals v2.1.
            let mut idx = TargetIndex::default();
            idx.targets = targets.clone();
            assert_eq!(configs::export(&idx, &c, &p), export_v21(&targets, &c, &p), "round {round} max {k}");
        }
    }
}

#[test]
fn host_limit_and_adhoc_entries() {
    let targets: Vec<TargetSummary> =
        (0..3000).map(|i| TargetSummary::new(&format!("//p:t{i:05}"), "sh_test", IndexSource::Query)).collect();
    let c = common();
    let p = prefs(usize::MAX, Vec::new());
    let all = configs::export_from(targets.iter(), &c, &p, usize::MAX);
    assert_eq!(all.len(), configs::MAX_ENTRIES);
    assert_eq!(all[..3], configs::adhoc()[..]);
    assert_eq!(all, export_v21(&targets, &c, &p));
    assert_eq!(all[3].name, "test //p:t00000");
    let top = configs::export_from(targets.iter().rev(), &c, &p, 1200);
    assert_eq!(top, all, "iteration order does not matter for distinct labels");
}

#[test]
fn tiers_rank_after_recent_before_test_split() {
    let mk = |l: &str, k: &str| TargetSummary::new(l, k, IndexSource::Query);
    let targets =
        [mk("//a:test", "sh_test"), mk("//b:bin", "sh_binary"), mk("//c:test", "sh_test"), mk("//d:bin", "sh_binary")];
    let c = common();
    let p = prefs(10, vec!["//d:bin".into()]);
    // Scope = //b and //c (tier 0), the rest tier 1.
    let scope = |t: &TargetSummary| u32::from(!(t.label.starts_with("//b") || t.label.starts_with("//c")));
    let names: Vec<String> =
        configs::export_from_tiered(targets.iter(), &c, &p, 10, &scope).into_iter().skip(3).map(|c| c.name).collect();
    assert_eq!(names, ["run //d:bin", "test //c:test", "run //b:bin", "test //a:test"]);
    let names: Vec<String> =
        configs::export_from_tiered(targets.iter(), &c, &p, 2, &scope).into_iter().skip(3).map(|c| c.name).collect();
    assert_eq!(names, ["run //d:bin", "test //c:test"]);
    // A constant tier is `export_from`.
    assert_eq!(
        configs::export_from_tiered(targets.iter(), &c, &p, 10, &|_| 7),
        configs::export_from(targets.iter(), &c, &p, 10)
    );
}

/// Budget (§1.4: `runconfigs.list` feeds an IDE export; chosen here): the top 1 200 of 300 000 runnable targets
/// (R1M, ≈ 30 % runnable) in ≤ 300 ms, holding ≤ 1 200 configurations.
#[test]
#[ignore]
fn perf_export_from_300k() {
    let mut rng = Lcg::new(7);
    let targets: Vec<TargetSummary> = (0..300_000)
        .map(|i| {
            let kind = if rng.below(2) == 0 { "java_test" } else { "java_binary" };
            TargetSummary::new(
                &format!("//dir{}/pkg{}:target_{i}", rng.below(97), rng.below(5000)),
                kind,
                IndexSource::Query,
            )
        })
        .collect();
    let c = common();
    let p = prefs(usize::MAX, vec!["//dir1/pkg1:target_1".into()]);
    let start = std::time::Instant::now();
    let top = configs::export_from(targets.iter(), &c, &p, 1200);
    let ms = start.elapsed().as_secs_f64() * 1e3;
    println!("perf_export_from_300k: {ms:.1} ms, {} entries", top.len());
    assert_eq!(top.len(), 3 + 997);
    let full = export_v21(&targets, &c, &p);
    assert_eq!(top, full);
    assert!(ms <= 3.0 * 300.0, "{ms} ms");
}
