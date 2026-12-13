use super::*;
use crate::paths::Place;
use crate::reduce::{DepKind, DepSummary, InfoSummary, JarSummary, JvmSummary};
use crate::scope::SyncScope;

fn summary(i: usize) -> InfoSummary {
    InfoSummary {
        label: format!("//pkg{}:t{i}", i % 97),
        kind: if i.is_multiple_of(3) { "java_test".into() } else { "java_library".into() },
        build_file: Some(format!("pkg{}/BUILD", i % 97)),
        tags: if i.is_multiple_of(5) { vec!["manual".into()] } else { vec![] },
        testonly: i.is_multiple_of(3),
        deps: (0..(i % 7)).map(|d| DepSummary { label: format!("//dep{d}:d"), kind: DepKind::Compile }).collect(),
        srcs: vec![Place::Workspace(format!("pkg{}/src/T{i}.java", i % 97))],
        jvm: Some(JvmSummary {
            jars: vec![JarSummary {
                class_jar: Some(format!("/ob/execroot/_main/bazel-out/k8-fastbuild/bin/pkg{}/libt{i}.jar", i % 97)),
                interface_jar: None,
                source_jar: Some(format!(
                    "/ob/execroot/_main/bazel-out/k8-fastbuild/bin/pkg{}/libt{i}-src.jar",
                    i % 97
                )),
            }],
            javac_opts: vec!["-source".into(), "17".into()],
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn snap(n: usize) -> SyncSnapshot {
    let mut mapping = gd_label::RepoMapping::main_only("/ws");
    mapping.mode = gd_label::RepoMode::Bzlmod;
    mapping.apparent_to_canonical.insert("rules_java".into(), "rules_java+".into());
    SyncSnapshot {
        version: SNAPSHOT_VERSION,
        created_ms: 1_765_000_000_000,
        bazel: gd_bazel_cli::BazelInfo {
            release: gd_core::BazelVersion::parse("8.2.0"),
            workspace: "/ws".into(),
            execution_root: "/ob/execroot/_main".into(),
            output_base: "/ob".into(),
            ..Default::default()
        },
        repo_mapping: mapping,
        rule_sets: vec![aspect::RuleSet::Java, aspect::RuleSet::Python],
        scope: SyncScope::Full { build: false },
        outcome: Outcome::Partial { errors: 2 },
        model: model::ProjectModel { excluded_dirs: vec!["bazel-out".into()], ..Default::default() },
        summaries: (0..n).map(summary).collect(),
        roots: vec!["//pkg0:t0".into()],
        config: Some(crate::config::EffectiveConfig {
            cmd_line: vec!["--config=ci".into()],
            lock_hash: Some(7),
            ..Default::default()
        }),
    }
}

fn write_all(s: &SyncSnapshot, max: usize) -> Vec<String> {
    let mut w = ShardWriter::new(max);
    let mut out = Vec::new();
    while let Some(sh) = w.next_shard(s) {
        out.push(sh);
        assert!(out.len() < 100_000, "writer does not terminate");
    }
    out
}

fn read_all(shards: &[String]) -> Result<SyncSnapshot, String> {
    let mut r = ShardReader::new();
    for s in shards {
        r.feed(s)?;
    }
    r.finish()
}

#[test]
fn shard_round_trip_at_1_mib() {
    const MIB: usize = 1024 * 1024;
    let s = snap(12_000);
    let shards = write_all(&s, MIB);
    assert!(shards.len() >= 4, "{} shards", shards.len());
    for (i, sh) in shards.iter().enumerate() {
        assert!(sh.len() <= MIB, "shard {i}: {} bytes", sh.len());
    }
    // every summary shard but the last is reasonably full
    for sh in shards.iter().skip(1).take(shards.len().saturating_sub(2)) {
        assert!(sh.len() > MIB - 4096, "{}", sh.len());
    }
    let back = read_all(&shards).unwrap();
    assert_eq!(back, s);
}

#[test]
fn shard_edge_cases() {
    // no summaries: the header only
    let s = snap(0);
    let shards = write_all(&s, 1024);
    assert_eq!(shards.len(), 1);
    assert_eq!(read_all(&shards).unwrap(), s);
    // a limit smaller than one summary: one summary per shard
    let s = snap(3);
    let shards = write_all(&s, 10);
    assert_eq!(shards.len(), 4);
    assert_eq!(read_all(&shards).unwrap(), s);
    // the default limit
    assert_eq!(write_all(&snap(50), MAX_SHARD_BYTES).len(), 2);
    // snapshots of old writers without `roots`
    let mut v: serde_json::Value = serde_json::from_str(&write_all(&snap(0), 1024)[0]).unwrap();
    v["header"].as_object_mut().unwrap().remove("roots");
    assert_eq!(read_all(&[v.to_string()]).unwrap().roots, Vec::<String>::new());
    // the version field of the input is not trusted: the writer always writes the current version
    let mut old = snap(1);
    old.version = 1;
    assert_eq!(read_all(&write_all(&old, 1 << 20)).unwrap().version, SNAPSHOT_VERSION);
}

#[test]
fn reader_errors() {
    let s = snap(30);
    let shards = write_all(&s, 2000);
    assert!(shards.len() > 3);
    // missing header
    let mut r = ShardReader::new();
    assert!(r.feed(&shards[1]).unwrap_err().contains("before the header"));
    assert!(ShardReader::new().finish().is_err());
    // out of order
    let mut r = ShardReader::new();
    r.feed(&shards[0]).unwrap();
    assert!(r.feed(&shards[2]).unwrap_err().contains("starts at"));
    // incomplete
    let mut r = ShardReader::new();
    r.feed(&shards[0]).unwrap();
    r.feed(&shards[1]).unwrap();
    assert!(r.finish().unwrap_err().contains("of 30"));
    // duplicate header, duplicate shard
    let mut r = ShardReader::new();
    r.feed(&shards[0]).unwrap();
    assert!(r.feed(&shards[0]).unwrap_err().contains("second header"));
    let mut r = ShardReader::new();
    r.feed(&shards[0]).unwrap();
    r.feed(&shards[1]).unwrap();
    assert!(r.feed(&shards[1]).is_err());
    // other version
    let mut v: serde_json::Value = serde_json::from_str(&shards[0]).unwrap();
    v["header"]["version"] = 1.into();
    assert!(ShardReader::new().feed(&v.to_string()).unwrap_err().contains("version 1"));
    // more summaries than announced
    let mut v: serde_json::Value = serde_json::from_str(&shards[0]).unwrap();
    v["header"]["summary_count"] = 1.into();
    let mut r = ShardReader::new();
    r.feed(&v.to_string()).unwrap();
    assert!(r.feed(&shards[1]).unwrap_err().contains("more than 1"));
    // garbage
    for bad in ["", "{}", "[]", r#"{"kind":"other"}"#, r#"{"kind":"header"}"#, r#"{"kind":"summaries","items":[]}"#] {
        let mut r = ShardReader::new();
        let _ = r.feed(&shards[0]);
        assert!(r.feed(bad).is_err(), "{bad}");
    }
}

#[test]
fn mutated_shards_never_panic() {
    let shards = write_all(&snap(4), 1500);
    for (i, sh) in shards.iter().enumerate() {
        for m in gd_core::testutil::mutate(sh, 11 + i as u64, 300) {
            let mut r = ShardReader::new();
            if i > 0 {
                let _ = r.feed(&shards[0]);
            }
            let _ = r.feed(&m);
            let _ = r.finish();
        }
    }
}

#[test]
fn merge_newer_wins_per_label() {
    let mut prev = snap(5); // //pkg0:t0 … //pkg4:t4
    prev.roots = vec!["//pkg0:t0".into(), "//pkg1:t1".into()];
    prev.repo_mapping.canonical_to_path.insert("a+".into(), "/old".into());
    prev.scope = SyncScope::Full { build: true };
    let mut partial = snap(0);
    let mut changed = summary(1);
    changed.kind = "java_binary".into();
    let mut added = summary(200);
    added.label = "//new:x".into();
    partial.summaries = vec![changed.clone(), added.clone()];
    partial.roots = vec!["//new:x".into()];
    partial.created_ms = prev.created_ms + 10;
    partial.bazel.output_base = "/ob2".into();
    partial.rule_sets = vec![aspect::RuleSet::Go];
    partial.repo_mapping.mode = gd_label::RepoMode::Unknown;
    partial.repo_mapping.canonical_to_path.insert("a+".into(), "/new".into());
    partial.repo_mapping.local_repos.insert("a+".into());
    partial.scope = SyncScope::Patterns { patterns: vec!["//new:all".into()], build: false };
    partial.outcome = Outcome::Complete;
    partial.model = model::ProjectModel::default();

    let m = merge(prev.clone(), partial);
    assert_eq!(m.version, SNAPSHOT_VERSION);
    assert_eq!(m.summaries.len(), 6);
    assert!(m.summaries.windows(2).all(|w| w[0].label < w[1].label));
    assert_eq!(m.summaries.iter().find(|s| s.label == changed.label).unwrap().kind, "java_binary");
    assert!(m.summaries.contains(&added));
    assert_eq!(m.roots, vec!["//new:x", "//pkg0:t0", "//pkg1:t1"]);
    assert_eq!(m.created_ms, prev.created_ms + 10);
    assert_eq!(m.bazel.output_base, "/ob2");
    assert_eq!(m.rule_sets, vec![aspect::RuleSet::Java, aspect::RuleSet::Python, aspect::RuleSet::Go]);
    assert_eq!(m.repo_mapping.mode, gd_label::RepoMode::Bzlmod);
    assert_eq!(m.repo_mapping.canonical_to_path.get("a+").map(String::as_str), Some("/new"));
    assert!(m.repo_mapping.local_repos.contains("a+"));
    assert_eq!(m.repo_mapping.canonical_of("rules_java"), Some("rules_java+"));
    assert_eq!(m.scope, SyncScope::Full { build: true });
    assert_eq!(m.outcome, Outcome::Partial { errors: 2 });
    // empty partial model → previous model kept
    assert_eq!(m.model, prev.model);
}

#[test]
fn merge_scope_outcome_and_model() {
    let base = snap(0);
    let with = |scope: SyncScope, outcome: Outcome| SyncSnapshot { scope, outcome, ..base.clone() };
    let pats = |p: &[&str], build| SyncScope::Patterns { patterns: p.iter().map(|s| s.to_string()).collect(), build };
    let m = merge(
        with(pats(&["//a:all"], true), Outcome::Complete),
        with(pats(&["//b:all", "//a:all"], false), Outcome::Complete),
    );
    assert_eq!(m.scope, pats(&["//a:all", "//b:all"], false));
    assert_eq!(m.outcome, Outcome::Complete);
    let m = merge(
        with(pats(&["//a:all"], true), Outcome::Partial { errors: 1 }),
        with(SyncScope::Full { build: false }, Outcome::Partial { errors: 2 }),
    );
    assert_eq!(m.scope, SyncScope::Full { build: false });
    assert_eq!(m.outcome, Outcome::Partial { errors: 3 });
    let m = merge(
        with(SyncScope::Full { build: false }, Outcome::QueryOnly),
        with(SyncScope::Full { build: false }, Outcome::Complete),
    );
    assert_eq!(m.outcome, Outcome::QueryOnly);
    let m = merge(
        with(SyncScope::Full { build: false }, Outcome::Partial { errors: u32::MAX }),
        with(SyncScope::Full { build: false }, Outcome::Partial { errors: 5 }),
    );
    assert_eq!(m.outcome, Outcome::Partial { errors: u32::MAX });
    // a non-empty partial model wins
    let mut p = base.clone();
    p.model.warnings = vec!["w".into()];
    assert_eq!(merge(base.clone(), p.clone()).model, p.model);
}

#[test]
fn snapshot_serde_round_trip() {
    let s = snap(3);
    let j = serde_json::to_string(&s).unwrap();
    assert_eq!(serde_json::from_str::<SyncSnapshot>(&j).unwrap(), s);
}
