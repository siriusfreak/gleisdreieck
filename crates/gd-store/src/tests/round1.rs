//! Regression tests of the v3 integration round 1 (store fixes): aspect summaries merged over the T1 summary as the
//! v2.1 engine does after a sync, `srcs` naming rules of other packages, `in_scope_only` search, and the writer
//! poisoned by a MANIFEST commit that failed after its rename.

use super::util::{cfg, package, target, tempdir};
use crate::fsutil::fp;
use crate::*;
use gd_index::{EdgeKind, EdgeMask, IndexSource, KindFilter, Lang, SearchFilter, TargetFlags};
use gd_sync::reduce::{InfoSummary, JvmSummary, PySummary};

fn tok() -> CancelToken {
    CancelToken::new()
}

fn build(dir: &std::path::Path, pkgs: Vec<PackageRecord>) -> Store {
    let mut s = Store::open(cfg(dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    for p in pkgs {
        b.add_package(p, 0, 0, 10).unwrap();
    }
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    s
}

fn info(label: &str, kind: &str) -> InfoSummary {
    InfoSummary {
        label: label.to_string(),
        kind: kind.to_string(),
        build_file: None,
        tags: vec![],
        testonly: false,
        deps: vec![],
        srcs: vec![],
        jvm: None,
        python: None,
        go: None,
        executable: false,
        external: false,
        generator_name: None,
    }
}

fn dep_labels(s: &Snapshot, label: &str, dir: Direction) -> Vec<(String, EdgeKind)> {
    let id = s.target_id(label).unwrap();
    s.edges(id, dir, EdgeMask::ALL, &tok()).unwrap().into_iter().map(|(d, k)| (s.label(d).unwrap(), k)).collect()
}

// ------------------------------------------------------------------------------------------------ aspect merge

/// ws-multilang / ws-minimal goldens (`outputBase/index.json`): after a sync, a test with `executable_info` stays
/// non-executable, a Kotlin test gets its `main_class`, generated Python libraries get `langs` from the Python
/// provider, and a library rule with `executable_info` becomes executable — v2.1 `TargetIndex::merge`.
#[test]
fn summary_merges_the_aspect_like_v21() {
    let dir = tempdir("r1-aspect");
    let mut kt = target("test", "kt_jvm_test");
    kt.srcs = vec!["kotlin/Test.kt".into()];
    kt.line = 7;
    let mut gen_py = target("generated_lib", "py_library");
    gen_py.line = 3;
    let mut words = target("words", "greeting");
    words.tags = vec!["t1".into()];
    let mut pass = target("pass_test", "sh_test");
    pass.srcs = vec!["tests/pass.sh".into()];
    let mut store = build(
        &dir,
        vec![
            package("kotlin", vec![kt]),
            package("python/generated", vec![gen_py]),
            package("lib", vec![words]),
            package("tests", vec![pass, target("gone", "sh_test")]),
        ],
    );
    let mut a_kt = info("//kotlin:test", "kt_jvm_test");
    a_kt.executable = true;
    a_kt.jvm = Some(JvmSummary {
        main_class: Some("com.google.testing.junit.runner.BazelTestRunner".into()),
        kotlin: true,
        ..JvmSummary::default()
    });
    let mut a_py = info("//python/generated:generated_lib", "py_library");
    a_py.python = Some(PySummary::default());
    let mut a_words = info("//lib:words", "greeting");
    a_words.executable = true;
    a_words.tags = vec!["aspect".into()];
    let mut a_pass = info("//tests:pass_test", "sh_test");
    a_pass.executable = true;
    // A `no-ide` tombstone (no rule class) carries no data.
    let tomb = info("//tests:gone", "");
    store.put_aspect(vec![a_kt, a_py, a_words.clone(), a_pass, tomb]).unwrap();
    // `run //lib:words`: a custom rule with `executable_info` is runnable after the sync (v2.1 run configurations).
    let runnable = |s: &Snapshot| -> Vec<String> { s.iter_runnable().map(|i| s.label(i).unwrap()).collect() };
    let want = ["//kotlin:test", "//lib:words", "//tests:gone", "//tests:pass_test"];
    assert_eq!(runnable(&store.snapshot()), want);
    let words_id = store.snapshot().target_id("//lib:words").unwrap();
    assert!(store.snapshot().brief(words_id).unwrap().flags.has(TargetFlags::EXECUTABLE | TargetFlags::ANALYSED));
    // The flag survives a reopen (tail replay), checkpoints and segment compaction.
    for _ in 0..(1100 / 4) {
        store.put_aspect(vec![a_words.clone(), info("//x:a", "x"), info("//x:b", "x"), info("//x:c", "x")]).unwrap();
    }
    assert_eq!(runnable(&store.snapshot()), want);
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    assert_eq!(runnable(&store.snapshot()), want);
    let s = store.snapshot();
    let sum = |l: &str| s.summary(s.target_id(l).unwrap()).unwrap();

    let t = sum("//kotlin:test");
    assert_eq!(t.source, IndexSource::Aspect);
    assert!(t.is_test && !t.is_executable, "a test with executable_info stays a test: {t:?}");
    assert_eq!(t.main_class.as_deref(), Some("com.google.testing.junit.runner.BazelTestRunner"));
    assert_eq!(t.srcs, vec!["kotlin/Test.kt".to_string()], "empty aspect srcs keep the query's");
    assert_eq!((t.build_file.as_deref(), t.build_line), (Some("kotlin/BUILD.bazel"), Some(7)));
    assert!(t.langs.contains(&Lang::Kotlin), "{:?}", t.langs);

    let p = sum("//python/generated:generated_lib");
    assert_eq!(p.langs, vec![Lang::Python]);
    assert_eq!(p.build_line, Some(3));

    let w = sum("//lib:words");
    assert!(w.is_executable && !w.is_test);
    assert_eq!(w.tags, vec!["aspect".to_string()]);

    let pt = sum("//tests:pass_test");
    assert!(pt.is_test && !pt.is_executable);

    let g = sum("//tests:gone");
    assert_eq!(g.source, IndexSource::Query);

    // The same as the v2.1 merge of the same data (query index, then the aspect summary merged over it).
    let mut v21 = gd_index::TargetIndex::default();
    let mut q = gd_index::TargetSummary::new("//kotlin:test", "kt_jvm_test", IndexSource::Query);
    q.srcs = vec!["kotlin/Test.kt".into()];
    q.build_file = Some("kotlin/BUILD.bazel".into());
    q.build_line = Some(7);
    v21.targets.push(q);
    v21.finish();
    let mut aspect = gd_index::TargetIndex::default();
    aspect.targets.push(crate::aspect::summary_of_aspect(&s.aspect("//kotlin:test").unwrap().unwrap()));
    v21.merge(aspect);
    assert_eq!(v21.get("//kotlin:test").unwrap(), &t);
}

// ------------------------------------------------------------------------------------------------ srcs → rules

fn rule_srcs_workspace() -> Vec<PackageRecord> {
    let mut docs = target("docs", "filegroup");
    docs.srcs = vec!["fg/a.txt".into()];
    let mut nested = target("nested", "filegroup");
    nested.srcs = vec!["fg/sub/b.txt".into()];
    let mut bin = target("bin", "py_binary");
    // `//fg:docs` (another package), `//fg/sub:nested` (a subpackage of `fg`), a file of `fg` and an own source.
    bin.srcs = vec!["fg/docs".into(), "fg/sub/nested".into(), "fg/a.txt".into(), "app/bin.py".into()];
    bin.deps = vec![("//app:lib".into(), EdgeKind::Compile)];
    vec![
        package("app", vec![bin, target("lib", "py_library")]),
        package("fg", vec![docs]),
        package("fg/sub", vec![nested]),
    ]
}

fn assert_rule_srcs(s: &Snapshot, ctx: &str) {
    let bin = s.target_id("//app:bin").unwrap();
    let sum = s.summary(bin).unwrap();
    assert_eq!(sum.srcs, vec!["fg/a.txt".to_string(), "app/bin.py".to_string()], "{ctx}: srcs");
    let mut deps = dep_labels(s, "//app:bin", Direction::Deps);
    deps.sort();
    assert_eq!(
        deps,
        vec![
            ("//app:lib".to_string(), EdgeKind::Compile),
            ("//fg/sub:nested".to_string(), EdgeKind::Other),
            ("//fg:docs".to_string(), EdgeKind::Other),
        ],
        "{ctx}: deps"
    );
    assert_eq!(dep_labels(s, "//fg:docs", Direction::Rdeps), vec![("//app:bin".to_string(), EdgeKind::Other)], "{ctx}");
    // The rule's path is no file: no owners, not a known file.
    assert!(s.owners("fg/docs", &tok()).unwrap().is_empty(), "{ctx}: owners of a rule path");
    assert_eq!(
        s.resolve("fg", ":docs"),
        gd_index::Resolution::Target {
            kind: "filegroup".into(),
            flags: s.brief(s.target_id("//fg:docs").unwrap()).unwrap().flags,
        }
    );
    // The executable behind a file of the filegroup (v2.1 `executables_for_file` follows the edge).
    let ex = s.executables_for_file("fg/sub/b.txt", 5, &tok()).unwrap();
    assert_eq!(ex.iter().map(|&i| s.label(i).unwrap()).collect::<Vec<_>>(), ["//app:bin"], "{ctx}");
}

#[test]
fn srcs_naming_rules_of_other_packages_are_edges() {
    let dir = tempdir("r1-rule-srcs");
    let store = build(&dir, rule_srcs_workspace());
    assert_rule_srcs(&store.snapshot(), "base");
    let files = store.snapshot().stats().files;
    assert_eq!(files, 3, "fg/a.txt, fg/sub/b.txt, app/bin.py; no rule paths");
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    assert_rule_srcs(&store.snapshot(), "reopen");
    drop(store);

    // Overlay: the package re-queried (same records) resolves the same way, as does a compaction of it.
    let mut store = Store::open(cfg(&dir)).unwrap();
    let app = rule_srcs_workspace().into_iter().next().unwrap();
    store.apply(vec![DeltaEntry { query_seq: 20, delta: PackageDelta::Replace(app) }]).unwrap();
    assert_rule_srcs(&store.snapshot(), "overlay");
    store.compact(&tok()).unwrap();
    assert_rule_srcs(&store.snapshot(), "compacted");
}

// ------------------------------------------------------------------------------------------------ in_scope_only

#[test]
fn search_honours_in_scope_only() {
    let dir = tempdir("r1-scope");
    let mut pkgs = Vec::new();
    for p in ["a", "a/x", "b", "c"] {
        pkgs.push(package(p, (0..30).map(|i| target(&format!("t{i}"), "java_library")).collect()));
    }
    let mut store = build(&dir, pkgs);
    store
        .apply(vec![DeltaEntry {
            query_seq: 20,
            delta: PackageDelta::Replace(package("a/new", vec![target("t_new", "java_library")])),
        }])
        .unwrap();
    let s = store.snapshot();
    let pats: Vec<gd_label::patterns::TargetPattern> =
        ["//a/...", "-//a/x/..."].iter().map(|p| gd_label::patterns::parse_pattern(p).unwrap()).collect();
    let bits = s.scope_bits(&pats);
    assert_eq!(bits.len(), 31);
    let f = SearchFilter { kind: KindFilter::Any, repo: None, in_scope_only: true };
    for q in ["", "t", "t1", "t_new"] {
        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = s.search_scoped(q, &f, Some(&bits), 7, cursor.as_deref(), &tok()).unwrap();
            assert!(page.items.len() == 7 || page.next.is_none(), "{q}: short page {}", page.items.len());
            if let Some(t) = page.total {
                assert_eq!(t as usize, s.search_scoped(q, &f, Some(&bits), 1000, None, &tok()).unwrap().items.len());
            }
            seen.extend(page.items.into_iter().map(|h| h.target.label));
            match page.next {
                Some(n) => cursor = Some(n),
                None => break,
            }
        }
        assert!(!seen.is_empty(), "{q}");
        assert!(seen.iter().all(|l| l.starts_with("//a:") || l.starts_with("//a/new:")), "{q}: {seen:?}");
        // Without the flag (or without bits) nothing is filtered.
        let all = SearchFilter { in_scope_only: false, ..f.clone() };
        let n_all = s.search_scoped(q, &all, Some(&bits), 1000, None, &tok()).unwrap().items.len();
        let n_plain = s.search(q, &f, 1000, None, &tok()).unwrap().items.len();
        assert_eq!(n_all, n_plain);
        assert!(n_all > seen.len() || q == "t_new", "{q}");
    }
    let t_new = s.search_scoped("t_new", &f, Some(&bits), 10, None, &tok()).unwrap();
    assert_eq!(t_new.items.first().map(|h| h.target.label.as_str()), Some("//a/new:t_new"));
    assert!(t_new.items.first().is_some_and(|h| !h.target.flags.has(TargetFlags::HINT)));
}

// ------------------------------------------------------------------------------------------------ poisoning

#[test]
fn writer_is_poisoned_after_a_commit_failing_past_the_manifest_rename() {
    let dir = tempdir("r1-poison");
    let mut store = build(&dir, rule_srcs_workspace());
    // A failure before the rename leaves the writer usable.
    fp::arm("manifest.tmp", 0);
    let r = store.set_meta(|m| m.commit = Some("x".into()));
    fp::disarm();
    assert!(r.is_err());
    assert!(!store.is_poisoned());
    store.set_meta(|m| m.commit = Some("y".into())).unwrap();

    // A compaction whose MANIFEST rename happened but whose commit then failed: the disk names a new overlay log.
    store
        .apply(vec![DeltaEntry {
            query_seq: 20,
            delta: PackageDelta::Replace(package("fg", vec![target("docs", "filegroup"), target("more", "genrule")])),
        }])
        .unwrap();
    fp::arm("manifest.rename", 0);
    let r = store.compact(&tok());
    fp::disarm();
    assert!(r.is_err());
    assert!(store.is_poisoned());
    let before = store.snapshot().generation();
    let edit =
        || vec![DeltaEntry { query_seq: 30, delta: PackageDelta::Replace(package("z", vec![target("z", "x")])) }];
    assert!(store.apply(edit()).is_err(), "appends to a log the MANIFEST no longer names are refused");
    assert!(store.put_aspect(vec![info("//fg:docs", "filegroup")]).is_err());
    assert!(store.mark_all_stale().is_err());
    assert!(store.set_meta(|m| m.t1_complete = true).is_err());
    assert!(store.begin_base(BaseMeta::default(), None).is_err());
    assert!(!store.needs_compaction());
    assert_eq!(store.snapshot().generation(), before, "reads keep the last snapshot");
    drop(store);
    // Reopen: the committed state (the compaction) with the edit before it, and a usable writer.
    let mut store = Store::open(cfg(&dir)).unwrap();
    assert!(!store.is_poisoned());
    let s = store.snapshot();
    assert!(s.target_id("//fg:more").is_some());
    assert_rule_srcs(&s, "after poison + reopen");
    store.apply(edit()).unwrap();
    drop(store);
    let store = Store::open(cfg(&dir)).unwrap();
    assert!(store.snapshot().target_id("//z:z").is_some(), "the edit after the reopen survives");
}
