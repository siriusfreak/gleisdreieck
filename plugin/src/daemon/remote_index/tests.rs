use super::*;
use crate::daemon::testkit::ready_client;
use gd_proto::testkit::{Script, ScriptedPeer};
use gd_proto::{TargetBriefWire, TargetSummaryWire, TargetWire};

fn brief(label: &str, kind: &str, flags: u16) -> TargetBriefWire {
    TargetBriefWire { label: label.into(), kind: kind.into(), flags, build_file: Some("a/BUILD".into()), line: Some(3) }
}

/// A scripted daemon answering every index method from a tiny workspace.
fn daemon() -> ScriptedPeer {
    let peer = ScriptedPeer::default();
    peer.on_typed::<m::TargetInfo>(|p| {
        Ok(p.labels
            .iter()
            .map(|l| {
                (l == "//a:x").then(|| TargetWire {
                    summary: TargetSummaryWire {
                        label: l.clone(),
                        kind: "java_test".into(),
                        is_test: true,
                        ..Default::default()
                    },
                    ..Default::default()
                })
            })
            .collect())
    });
    peer.on_typed::<m::TargetBrief>(|p| {
        Ok(p.labels.iter().map(|l| Some(brief(l, "java_test", TargetFlags::TEST))).collect())
    });
    peer.on_typed::<m::FileOwners>(|p| {
        Ok(p.paths
            .iter()
            .map(|path| gd_proto::OwnersWire {
                path: path.clone(),
                direct: vec![brief("//a:x", "java_library", 0)],
                executables: vec![brief("//a:bin", "java_binary", TargetFlags::EXECUTABLE)],
                ..Default::default()
            })
            .collect())
    });
    peer.on_typed::<m::FileExecutables>(|_| Ok(vec![brief("//a:bin", "java_binary", TargetFlags::EXECUTABLE)]));
    peer.on_typed::<m::PackageTargets>(|p| {
        Ok(gd_proto::Page {
            items: vec![brief(&format!("//{}:x", p.pkg), "lib", 0)],
            total: Some(1),
            ..Default::default()
        })
    });
    peer.on_typed::<m::PackageLookup>(|p| {
        Ok(p.dirs
            .iter()
            .map(|d| {
                if d == "a" {
                    gd_proto::DirStateWire::Package { build_file: "a/BUILD".into() }
                } else {
                    gd_proto::DirStateWire::Missing
                }
            })
            .collect())
    });
    peer.on_typed::<m::LabelResolve>(|p| Ok(p.labels.iter().map(|_| gd_proto::ResolutionWire::File).collect()));
    let complete = |p: m::CompleteParams| {
        Ok(gd_proto::CompletionsWire {
            items: (0..p.limit.min(3))
                .map(|i| gd_proto::CompletionWire {
                    text: format!("{}{i}", p.prefix),
                    kind: gd_proto::CompletionKindWire::Target,
                    detail: Some("lib".into()),
                })
                .collect(),
            complete: true,
        })
    };
    peer.on_typed::<m::LabelComplete>(complete);
    peer.on_typed::<m::LabelCompleteUi>(complete);
    let search = |p: m::SearchParams| {
        Ok(gd_proto::Page {
            items: (0..p.page.limit.min(3))
                .map(|i| gd_proto::SearchHitWire {
                    target: brief(&format!("//{}:{i}", p.query), "lib", 0),
                    score: 1,
                    matched: vec![],
                })
                .collect(),
            ..Default::default()
        })
    };
    peer.on_typed::<m::TargetSearch>(search);
    peer.on_typed::<m::TargetSearchQuick>(search);
    peer.on_typed::<m::GraphEdges>(|p| {
        Ok(gd_proto::Page {
            items: vec![gd_proto::EdgeRowWire {
                from: p.label.clone(),
                to: "//b:y".into(),
                depth: 1,
                kind: gd_proto::EdgeKindWire::Compile,
            }],
            ..Default::default()
        })
    });
    peer.on_typed::<m::TreeChildren>(|p| {
        Ok(gd_proto::Page {
            items: vec![gd_proto::TreeNodeWire {
                key: format!("{}/x", p.node),
                label: p.root.clone(),
                ..Default::default()
            }],
            ..Default::default()
        })
    });
    peer
}

#[test]
fn command_class_reads_answer_from_the_daemon() {
    let peer = daemon();
    let client = ready_client(peer.clone());
    client.with(|core| {
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Command);
        let t = ri.get("//a:x").ready().unwrap().unwrap();
        assert!(t.is_test);
        assert_eq!(ri.get("//a:nope"), Lookup::Ready(None));
        assert_eq!(ri.targets_for_file("a/X.java").ready().unwrap()[0].label, "//a:x");
        assert_eq!(ri.executables_for_file("a/X.java").ready().unwrap()[0].label, "//a:bin");
        let page = ri.package("a", &KindFilter::Any, &PageReq::default()).ready().unwrap();
        assert_eq!(page.items[0].label, "//a:x");
        assert_eq!(ri.dir_state("a"), Lookup::Ready(DirState::Package { build_file: "a/BUILD".into() }));
        assert_eq!(ri.resolve("a", ":x.txt"), Lookup::Ready(Resolution::File));
        assert_eq!(ri.complete("//a:", "a", CompleteMode::Labels, 2).ready().unwrap().items.len(), 2);
        let hits = ri.search("foo", &SearchFilter::default(), &PageReq { cursor: None, limit: 500 }).ready().unwrap();
        assert_eq!(hits.items.len(), 3);
        assert_eq!(ri.deps_of("//a:x", &PageReq::default()).ready().unwrap().items[0].to, "//b:y");
        let kids =
            ri.tree_children(&NodeKey("d:a".into()), &TreeFilter::default(), &PageReq::default()).ready().unwrap();
        assert_eq!(kids.items[0].key.0, "d:a/x");
        assert!(ri.spent_us() <= 1_000_000);
    });
    // The search limit is clamped to 200 (§4.9), the tree root is passed.
    let search = peer.requests().into_iter().find(|r| r.method == "target.search").unwrap();
    assert_eq!(search.params::<m::TargetSearch>().unwrap().page.limit, 200);
    let tree = peer.requests().into_iter().find(|r| r.method == "tree.children").unwrap();
    assert_eq!(tree.params::<m::TreeChildren>().unwrap().root, "/ws");
}

#[test]
fn editor_class_is_cache_first_with_one_blocking_rpc() {
    let peer = daemon();
    let client = ready_client(peer.clone());
    client.with(|core| {
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Editor);
        // First miss: the one blocking RPC fills it.
        assert_eq!(ri.dir_state("a"), Lookup::Ready(DirState::Package { build_file: "a/BUILD".into() }));
        // Every further miss of this call is Pending (≤ 1 blocking RPC per provider call).
        assert_eq!(ri.resolve("a", ":x"), Lookup::Pending);
        assert_eq!(ri.targets_for_file("a/X.java"), Lookup::Pending);
        assert_eq!(ri.get("//a:x"), Lookup::Pending);
        assert_eq!(ri.complete("//a:", "a", CompleteMode::Labels, 5), Lookup::Pending);
        assert_eq!(ri.blocking_rpcs(), 1);
        assert!(ri.spent_us() <= 8_000);
        // Paged and ranked questions are not editor-class questions.
        assert_eq!(ri.package("a", &KindFilter::Any, &PageReq::default()), Lookup::Pending);
        assert_eq!(ri.search("x", &SearchFilter::default(), &PageReq::default()), Lookup::Pending);
        assert_eq!(ri.deps_of("//a:x", &PageReq::default()), Lookup::Pending);
        assert_eq!(ri.tree_children(&NodeKey::default(), &TreeFilter::default(), &PageReq::default()), Lookup::Pending);
        // The next provider calls fill one question each.
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Editor);
        assert_eq!(ri.dir_state("a"), Lookup::Ready(DirState::Package { build_file: "a/BUILD".into() }));
        assert_eq!(ri.blocking_rpcs(), 0, "a hit costs no RPC");
        assert_eq!(ri.resolve("a", ":x"), Lookup::Ready(Resolution::File));
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Editor);
        let owners = ri.targets_for_file("a/X.java").ready().unwrap();
        assert_eq!(owners[0].label, "//a:x");
        // `file.owners` asked for executables too, so the executables question is a hit now.
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Editor);
        assert_eq!(ri.executables_for_file("a/X.java").ready().unwrap()[0].label, "//a:bin");
        assert_eq!(ri.blocking_rpcs(), 0);
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Editor);
        let t = ri.get("//a:x").ready().unwrap().unwrap();
        assert!(t.is_test && t.build_line == Some(3));
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Editor);
        assert_eq!(ri.complete("//a:", "a", CompleteMode::Labels, 2).ready().unwrap().items.len(), 2);
        assert_eq!(ri.generation(), core_g(&ri));
    });
}

fn core_g(ri: &RemoteIndex<'_>) -> u64 {
    ri.generation()
}

#[test]
fn interactive_class_uses_the_quick_methods() {
    let peer = daemon();
    let client = ready_client(peer.clone());
    client.with(|core| {
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Interactive);
        let hits = ri.search("x", &SearchFilter::default(), &PageReq { cursor: None, limit: 500 }).ready().unwrap();
        assert_eq!(hits.items.len(), 3);
        assert_eq!(ri.complete("//", "", CompleteMode::Packages, 500).ready().unwrap().items.len(), 3);
    });
    let methods = peer.methods();
    assert!(methods.contains(&"target.search_quick".to_string()));
    assert!(methods.contains(&"label.complete_ui".to_string()));
    let q = peer.requests().into_iter().find(|r| r.method == "target.search_quick").unwrap();
    assert_eq!(q.params::<m::TargetSearchQuick>().unwrap().page.limit, 50);
}

#[test]
fn a_new_search_cancels_the_previous_one() {
    let peer = daemon();
    peer.on("target.search", |_| Script::Silence);
    let client = ready_client(peer.clone());
    client.with(|core| {
        let mut ri = RemoteIndex::with_budget(core, "/ws", CallClass::Search, crate::daemon::conn::IpcBudget::ms(20));
        assert_eq!(ri.search("a", &SearchFilter::default(), &PageReq::default()), Lookup::Pending);
        let mut ri = RemoteIndex::with_budget(core, "/ws", CallClass::Search, crate::daemon::conn::IpcBudget::ms(20));
        assert_eq!(ri.search("ab", &SearchFilter::default(), &PageReq::default()), Lookup::Pending);
    });
    let cancel = peer.requests().into_iter().find(|r| r.method == "cancel").unwrap();
    let first = peer.requests().into_iter().find(|r| r.method == "target.search").unwrap();
    assert_eq!(cancel.params::<m::Cancel>().unwrap().ids, [first.id]);
}

#[test]
fn errors_map_to_pending_or_unavailable() {
    let peer = daemon();
    peer.on("package.targets", |_| Script::error(gd_proto::ErrorCode::NotReady, "opening_index"));
    peer.on("graph.edges", |_| Script::error(gd_proto::ErrorCode::NotFound, "no such target"));
    let client = ready_client(peer.clone());
    client.with(|core| {
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Command);
        assert_eq!(ri.package("a", &KindFilter::Any, &PageReq::default()), Lookup::Pending);
        assert!(
            matches!(ri.deps_of("//a:x", &PageReq::default()), Lookup::Unavailable(m) if m.contains("no such target"))
        );
    });
    client.with(|core| core.disconnect(crate::daemon::conn::Dead::Closed));
    client.with(|core| {
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Command);
        assert!(matches!(ri.get("//a:x"), Lookup::Unavailable(_)));
        let mut ri = RemoteIndex::new(core, "/ws", CallClass::Editor);
        assert!(matches!(ri.dir_state("a"), Lookup::Unavailable(_)));
    });
}
