//! `convert` (§4.10): internal ↔ wire round trips, and the `Unknown` fallbacks.

use crate::convert::*;
use crate::types::*;
use gd_bep::diagnostics::BuildDiag;
use gd_bep::junit::{Failure, TestCase, TestSuite};
use gd_core::Severity;
use gd_index::*;
use gd_runtest::configs::ConfigSpec;

fn rt<A: Clone + PartialEq + std::fmt::Debug + From<W>, W: From<A>>(a: A) {
    let w: W = a.clone().into();
    let back: A = w.into();
    assert_eq!(back, a);
}

fn tb(label: &str, flags: u16) -> TargetBrief {
    TargetBrief {
        label: label.into(),
        kind: "java_test".into(),
        flags: TargetFlags(flags),
        build_file: Some("a/BUILD".into()),
        line: Some(3),
    }
}

#[test]
fn index_types_round_trip() {
    rt::<TargetBrief, TargetBriefWire>(tb("//a:b", TargetFlags::TEST | TargetFlags::IN_SCOPE));
    for r in [
        Resolution::Target { kind: "k".into(), flags: TargetFlags(5) },
        Resolution::File,
        Resolution::Output,
        Resolution::Package,
        Resolution::Missing,
        Resolution::Unknown,
    ] {
        rt::<Resolution, ResolutionWire>(r);
    }
    for d in [
        DirState::Package { build_file: "a/BUILD".into() },
        DirState::Dir { has_packages_below: true },
        DirState::Missing,
        DirState::Unknown,
    ] {
        rt::<DirState, DirStateWire>(d);
    }
    rt::<Owners, OwnersWire>(Owners {
        path: "a/X.java".into(),
        direct: vec![tb("//a:b", 0)],
        executables: vec![tb("//a:c", 2)],
        in_scope: true,
        analysed: true,
    });
    let kinds = [
        CompletionKind::Target,
        CompletionKind::Package,
        CompletionKind::Directory,
        CompletionKind::Repo,
        CompletionKind::BzlFile,
    ];
    rt::<Completions, CompletionsWire>(Completions {
        items: kinds
            .iter()
            .map(|k| Completion { text: format!("{k:?}"), kind: *k, detail: Some("d".into()) })
            .collect(),
        complete: true,
    });
    for m in [CompleteMode::Labels, CompleteMode::Packages, CompleteMode::Directories, CompleteMode::Bzl] {
        rt::<CompleteMode, CompleteModeWire>(m);
    }
    for k in
        [KindFilter::Any, KindFilter::Test, KindFilter::Executable, KindFilter::Runnable, KindFilter::Kind("x".into())]
    {
        rt::<SearchFilter, SearchFilterWire>(SearchFilter {
            kind: k.clone(),
            repo: Some(String::new()),
            in_scope_only: true,
        });
        rt::<TreeFilter, TreeFilterWire>(TreeFilter { kind: k, scope_only: true });
    }
    rt::<SearchHit, SearchHitWire>(SearchHit { target: tb("//a:b", 1), score: 3, matched: vec![(0, 2), (4, 5)] });
    for k in [
        TreeKind::Repo,
        TreeKind::Dir,
        TreeKind::Package,
        TreeKind::Test,
        TreeKind::Binary,
        TreeKind::Other,
        TreeKind::More,
    ] {
        rt::<TreeNode, TreeNodeWire>(TreeNode {
            key: NodeKey("p:a".into()),
            label: "a".into(),
            kind: k,
            expandable: true,
            count: Some(4),
            flags: TargetFlags(64),
        });
    }
    for k in EdgeKind::ALL {
        rt::<EdgeRow, EdgeRowWire>(EdgeRow { from: "//a:b".into(), to: "//c:d".into(), depth: 2, kind: k });
    }
    rt::<gd_index::PageReq, crate::PageReq>(gd_index::PageReq { cursor: Some("c".into()), limit: 7 });
    // Pages convert item-wise in both directions.
    let p = gd_index::Page {
        items: vec![tb("//a:b", 0)],
        next: Some("n".into()),
        total: Some(9),
        generation: 3,
        restarted: true,
        truncated: true,
    };
    let w: crate::Page<TargetBriefWire> = p.clone().into();
    assert_eq!((w.generation, w.total, w.restarted, w.truncated), (3, Some(9), true, true));
    let back: gd_index::Page<TargetBrief> = w.into();
    assert_eq!(back, p);
    assert_eq!(edge_mask_wire(EdgeMask::ALL), 0);
    assert_eq!(edge_mask_of(0), EdgeMask::ALL);
    assert_eq!(edge_mask_of(0xff), EdgeMask::ALL);
    let one = EdgeMask(EdgeKind::Data.bit());
    assert_eq!(edge_mask_of(edge_mask_wire(one)), one);
}

#[test]
fn summaries_round_trip() {
    let mut t = TargetSummary::new("//a:b", "kt_jvm_test", IndexSource::Aspect);
    t.tags = vec!["manual".into()];
    t.srcs = vec!["a/B.kt".into()];
    t.main_class = Some("M".into());
    t.test_class = Some("T".into());
    t.main_file = Some("a/b.py".into());
    t.build_file = Some("a/BUILD".into());
    t.build_line = Some(4);
    t.langs = vec![
        Lang::Java,
        Lang::Kotlin,
        Lang::Scala,
        Lang::Python,
        Lang::Go,
        Lang::Cc,
        Lang::Proto,
        Lang::Shell,
        Lang::Other,
    ];
    rt::<TargetSummary, TargetSummaryWire>(t.clone());
    let w: TargetSummaryWire = t.into();
    assert_eq!(w.source, "aspect");
    assert_eq!(w.langs[1], "Kotlin");
    // Unknown names from a newer peer.
    let back: TargetSummary =
        TargetSummaryWire { langs: vec!["Zig".into()], source: "remote".into(), ..Default::default() }.into();
    assert_eq!(back.langs, [Lang::Other]);
    assert_eq!(back.source, IndexSource::Query);
}

#[test]
fn run_and_test_types_round_trip() {
    rt::<ConfigSpec, ConfigSpecWire>(ConfigSpec {
        id: "bz-1".into(),
        name: "test //a:b".into(),
        args: vec!["test".into(), "//a:b".into()],
        test: true,
        plugin_tests: true,
    });
    let case = TestCase {
        name: "t".into(),
        class_name: Some("C".into()),
        time_s: Some(0.5),
        failure: Some(Failure { message: "m".into(), kind: Some("E".into()), details: "d".into(), is_error: true }),
        skipped: Some(String::new()),
        stdout: Some("o".into()),
        file: Some("f".into()),
        line: Some(2),
    };
    let suites = vec![TestSuite {
        name: "S".into(),
        cases: vec![case.clone()],
        suites: vec![TestSuite { name: "N".into(), ..Default::default() }],
        time_s: Some(1.5),
    }];
    assert_eq!(suites_of(suites_wire(suites.clone())), suites);
    rt::<TestCase, TestCaseWire>(case);
    for sev in [Severity::Error, Severity::Warning, Severity::Info, Severity::Hint] {
        rt::<BuildDiag, BuildDiagWire>(BuildDiag {
            path: "/a/B.java".into(),
            line: 3,
            column: Some(4),
            severity: sev,
            message: "m".into(),
            label: Some("//a:b".into()),
        });
    }
}

#[test]
fn unknown_wire_values_map_to_the_weakest_internal_claim() {
    assert_eq!(Resolution::from(ResolutionWire::Unknown), Resolution::Unknown);
    assert_eq!(DirState::from(DirStateWire::Unknown), DirState::Unknown);
    assert_eq!(EdgeKind::from(EdgeKindWire::Unknown), EdgeKind::Other);
    assert_eq!(TreeKind::from(TreeKindWire::Unknown), TreeKind::Other);
    assert_eq!(CompletionKind::from(CompletionKindWire::Unknown), CompletionKind::Target);
    assert_eq!(CompleteMode::from(CompleteModeWire::Unknown), CompleteMode::Labels);
    assert_eq!(KindFilter::from(KindFilterWire::Unknown), KindFilter::Any);
    assert_eq!(Severity::from(SeverityWire::Unknown), Severity::Info);
    assert_eq!(lang_of(lang_name(Lang::Cc)), Lang::Cc);
    assert_eq!(source_of(source_name(IndexSource::Query)), IndexSource::Query);
}

/// The fallback `IndexQuery` (TargetIndex) answers convert losslessly through the wire (what the daemon sends is
/// what the plugin's `RemoteIndex` hands to callers).
#[test]
fn index_query_answers_survive_the_wire() {
    let mut idx = TargetIndex::default();
    let mut t = TargetSummary::new("//app:server", "java_binary", IndexSource::Query);
    t.srcs = vec!["app/Main.java".into()];
    t.build_file = Some("app/BUILD".into());
    idx.targets.push(t);
    idx.finish();
    let hits = IndexQuery::search(&mut idx, "serv", &SearchFilter::default(), &gd_index::PageReq::first(10));
    if let Lookup::Ready(page) = hits {
        let json = serde_json::to_string(&crate::Page::<SearchHitWire>::from(page.clone())).unwrap();
        let back: crate::Page<SearchHitWire> = serde_json::from_str(&json).unwrap();
        assert_eq!(gd_index::Page::<SearchHit>::from(back), page);
    } else {
        panic!("fallback index is always ready");
    }
}
