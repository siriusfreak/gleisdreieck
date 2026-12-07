use super::*;
use crate::daemon::client::{Client, Purpose};
use crate::daemon::testkit::ready_client;
use gd_proto::testkit::{Script, ScriptedPeer};
use gd_proto::{ChangeScope, Event, ResolutionWire};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn lru_evicts_least_recently_used() {
    let mut l: PkgLru<String, u32> = PkgLru::new(3);
    l.put("a".into(), "p", 1);
    l.put("b".into(), "p", 2);
    l.put("c".into(), "q", 3);
    assert_eq!(l.get(&"a".to_string()), Some(&1)); // a is now the newest
    l.put("d".into(), "q", 4);
    assert!(!l.contains(&"b".to_string()));
    assert!(l.contains(&"a".to_string()) && l.contains(&"c".to_string()) && l.contains(&"d".to_string()));
    assert_eq!(l.len(), 3);
    // Replacing a key keeps one entry.
    l.put("a".into(), "r", 9);
    assert_eq!(l.len(), 3);
    assert_eq!(l.get(&"a".to_string()), Some(&9));
    assert_eq!(l.evict_dir("q"), 2);
    assert_eq!(l.len(), 1);
    assert_eq!(l.evict_dir("q"), 0);
    l.clear();
    assert!(l.is_empty());
    let mut z: PkgLru<String, u32> = PkgLru::new(0);
    z.put("a".into(), "", 1);
    assert!(z.is_empty());
}

#[test]
fn lru_dir_index_survives_churn() {
    let mut l: PkgLru<u32, u32> = PkgLru::new(100);
    for i in 0..10_000u32 {
        l.put(i, &format!("d{}", i % 500), i);
    }
    assert_eq!(l.len(), 100);
    assert!(l.by_dir.len() <= 100);
    let before = l.len();
    let n = l.evict_dir(&format!("d{}", 9_999 % 500));
    assert!(n >= 1);
    assert_eq!(l.len(), before - n);
    assert!(l.values().all(|v| v % 500 != 9_999 % 500));
}

#[test]
fn evict_where_and_ancestors() {
    let mut l: PkgLru<String, u32> = PkgLru::new(100);
    for d in ["a", "a/b", "a/b/c", "ab", "x"] {
        l.put(format!("{d}/f"), d, 0);
    }
    assert_eq!(l.evict_where(|k| within("a/b", parent_dir(k))), 2);
    assert!(l.contains(&"a/f".to_string()) && l.contains(&"ab/f".to_string()));
    assert_eq!(l.evict_where(|k| within("", parent_dir(k))), 3);
    assert_eq!(self_and_ancestors("a/b/c").collect::<Vec<_>>(), ["a/b/c", "a/b", "a"]);
    assert_eq!(self_and_ancestors("").collect::<Vec<_>>(), [""]);
    assert!(within("", "x") && within("a", "a") && within("a", "a/b") && !within("a", "ab"));
}

#[test]
fn label_packages_and_prefix_dirs() {
    assert_eq!(label_package("app", "//a/b:c"), "a/b");
    assert_eq!(label_package("app", "@@//a/b:c"), "a/b");
    assert_eq!(label_package("app", "@//a"), "a");
    assert_eq!(label_package("app", ":c"), "app");
    assert_eq!(label_package("app", "c"), "app");
    assert_eq!(label_package("app", "@maven//x:y"), "@maven//x");
    assert_eq!(prefix_dir("app", "//a/b/c"), "a/b");
    assert_eq!(prefix_dir("app", "//a/b:"), "a/b");
    assert_eq!(prefix_dir("app", "//a"), "");
    assert_eq!(prefix_dir("app", ":x"), "app");
    for m in [CompleteMode::Labels, CompleteMode::Packages, CompleteMode::Directories, CompleteMode::Bzl] {
        assert_eq!(mode_of(mode_tag(m)), m);
    }
}

fn resolve_payload(g: u64, rs: Vec<ResolutionWire>) -> Vec<u8> {
    let mut out = Vec::new();
    gd_proto::encode_reply::<m::LabelResolve>(1, ReplyMeta { g, ag: 0, e: 0 }, 0, &rs, &mut out).unwrap();
    out.split_off(gd_proto::HEADER_LEN)
}

#[test]
fn per_package_validity() {
    let mut c = Caches::default();
    let key = FillKey::Resolve { from_pkg: "app".into(), labels: vec!["//a:x".into(), "//b:y".into()] };
    let t = ResolutionWire::Target { kind: "lib".into(), flags: 0 };
    c.fill(&key, &resolve_payload(5, vec![t.clone(), t.clone()])).unwrap();
    assert_eq!(c.resolutions.len(), 2);
    // A commit of package `a` evicts exactly its entries.
    c.evict_packages(&["a".into()], 6);
    assert!(!c.resolutions.contains(&res_key("app", "//a:x")));
    assert!(c.resolutions.contains(&res_key("app", "//b:y")));
    // A reply computed before that commit (g = 5) may not refill `a`, but still fills `b`.
    c.resolutions.clear();
    c.fill(&key, &resolve_payload(5, vec![t.clone(), t.clone()])).unwrap();
    assert!(!c.resolutions.contains(&res_key("app", "//a:x")));
    assert!(c.resolutions.contains(&res_key("app", "//b:y")));
    assert_eq!(c.stale_refused, 1);
    c.fill(&key, &resolve_payload(6, vec![t.clone(), t.clone()])).unwrap();
    assert!(c.resolutions.contains(&res_key("app", "//a:x")));
    // Directory states of ancestors go with a changed package (a new package changes `has_packages_below`).
    c.dirs.put("a".into(), "a", DirState::Dir { has_packages_below: true });
    c.dirs.put("a/b".into(), "a/b", DirState::Missing);
    c.dirs.put("z".into(), "z", DirState::Missing);
    c.evict_packages(&["a/b".into()], 7);
    assert!(!c.dirs.contains(&"a".to_string()) && !c.dirs.contains(&"a/b".to_string()));
    assert!(c.dirs.contains(&"z".to_string()));
    // Owners of files below a changed package go too.
    c.owners.put("a/b/c/x.java".into(), "a/b/c", Owners::default());
    c.owners.put("q/y.java".into(), "q", Owners::default());
    c.evict_packages(&["a/b".into()], 8);
    assert!(!c.owners.contains(&"a/b/c/x.java".to_string()));
    assert!(c.owners.contains(&"q/y.java".to_string()));
    // `All` evicts everything and refuses older replies everywhere.
    c.evict_all(9);
    assert!(c.resolutions.is_empty() && c.owners.is_empty());
    assert!(!c.fresh("q", 8));
    assert!(c.fresh("q", 9));
}

#[test]
fn fill_decodes_every_editor_reply() {
    let mut c = Caches::default();
    let payload = |v: serde_json::Value| -> Vec<u8> {
        let mut out = Vec::new();
        gd_proto::encode_reply_raw(1, 2, ReplyMeta { g: 1, ag: 0, e: 0 }, u32::MAX, &v, &mut out).unwrap();
        out.split_off(gd_proto::HEADER_LEN)
    };
    let dirs = payload(
        serde_json::json!([{"t": "Package", "build_file": "a/BUILD.bazel"}, {"t": "Unknown"}, {"t": "Missing"}]),
    );
    c.fill(&FillKey::Dirs(vec!["a".into(), "b".into(), "c".into()]), &dirs).unwrap();
    assert_eq!(c.dirs.get(&"a".to_string()), Some(&DirState::Package { build_file: "a/BUILD.bazel".into() }));
    assert_eq!(c.dirs.get(&"b".to_string()), Some(&DirState::Unknown), "the daemon's unknown is cached too");
    assert_eq!(c.dirs.get(&"c".to_string()), Some(&DirState::Missing));
    let items: Vec<serde_json::Value> =
        (0..150).map(|i| serde_json::json!({"text": format!("//a:t{i}"), "kind": "target"})).collect();
    let comp = payload(serde_json::json!({"items": items, "complete": true}));
    let key = CompleteKey { prefix: "//a:".into(), from_pkg: "app".into(), mode: 0 };
    c.fill(&FillKey::Complete(key.clone()), &comp).unwrap();
    assert_eq!(c.completions.get(&key).unwrap().items.len(), COMPLETION_ITEMS);
    let owners =
        payload(serde_json::json!([{"path": "a/x.java", "direct": [{"label": "//a:x", "kind": "java_library"}]}]));
    c.fill(&FillKey::Owners { paths: vec!["a/x.java".into()], executables: true }, &owners).unwrap();
    assert_eq!(c.owners.get(&"a/x.java".to_string()).unwrap().direct[0].label, "//a:x");
    let briefs = payload(serde_json::json!([{"label": "//a:x", "kind": "java_library"}, null]));
    c.fill(&FillKey::Briefs(vec!["//a:x".into(), "//a:y".into()]), &briefs).unwrap();
    assert!(c.briefs.get(&"//a:x".to_string()).unwrap().is_some());
    assert_eq!(c.briefs.get(&"//a:y".to_string()), Some(&None));
    let facts =
        payload(serde_json::json!({"pkg": "app", "labels": [["//a:x", {"t": "Missing"}]], "loads": [], "gen": 1}));
    c.fill(&FillKey::Prefetch("app/BUILD".into()), &facts).unwrap();
    assert_eq!(c.resolutions.get(&res_key("app", "//a:x")), Some(&Resolution::Missing));
    assert!(c.facts.contains(&"app/BUILD".to_string()));
    // A change of a package the file's labels name asks the tick to prefetch the file again.
    c.evict_packages(&["a".into()], 2);
    assert_eq!(c.refetch, ["app/BUILD"]);
    // Garbage does not decode.
    assert!(c.fill(&FillKey::Dirs(vec!["a".into()]), b"{nope").is_none());
}

#[test]
fn lookup_follows_the_async_fill_algorithm() {
    let peer = ScriptedPeer::default();
    peer.on_typed::<m::PackageLookup>(|p| Ok(p.dirs.iter().map(|_| gd_proto::DirStateWire::Missing).collect()));
    let client = ready_client(peer.clone());
    client.with(|core| {
        let mut call = EditorCall::new();
        let get = |k: &str| {
            let k = k.to_string();
            move |c: &mut Caches| c.dirs.get(&k).cloned()
        };
        // Miss → one blocking RPC → filled within the call.
        assert_eq!(
            lookup(core, &mut call, FillKey::Dirs(vec!["a".into()]), get("a")),
            Lookup::Ready(DirState::Missing)
        );
        assert_eq!(call.blocking, 1);
        // A second miss in the same call: no second blocking RPC.
        assert_eq!(lookup(core, &mut call, FillKey::Dirs(vec!["b".into()]), get("b")), Lookup::Pending);
        assert_eq!(peer.methods().iter().filter(|m| *m == "package.lookup").count(), 1);
        // Hit in a new call: no RPC at all.
        let mut call2 = EditorCall::new();
        assert_eq!(
            lookup(core, &mut call2, FillKey::Dirs(vec!["a".into()]), get("a")),
            Lookup::Ready(DirState::Missing)
        );
        assert_eq!(call2.blocking, 0);
        assert!(call.budget.spent_us() <= 8_000);
    });
}

#[test]
fn lookup_against_a_silent_peer_is_pending_within_8_ms() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    peer.silence();
    client.with(|core| {
        let mut call = EditorCall::new();
        let r = lookup(core, &mut call, FillKey::Dirs(vec!["a".into()]), |c| c.dirs.get(&"a".to_string()).cloned());
        assert_eq!(r, Lookup::Pending);
        assert!(call.budget.spent_us() <= 8_000, "{}", call.budget.spent_us());
        // Next call: the request is still pending, so no new request and no wait beyond the 0 ms collect.
        let mut call = EditorCall::new();
        let r = lookup(core, &mut call, FillKey::Dirs(vec!["a".into()]), |c| c.dirs.get(&"a".to_string()).cloned());
        assert_eq!(r, Lookup::Pending);
        assert_eq!(call.blocking, 0);
        assert_eq!(call.budget.spent_us(), 0);
    });
    assert_eq!(peer.methods().iter().filter(|m| *m == "package.lookup").count(), 1);
}

#[test]
fn lookup_late_reply_fills_the_cache_for_the_next_call() {
    let peer = ScriptedPeer::default();
    peer.on("label.resolve", |_| Script::reply(&vec![ResolutionWire::Package]).after(30));
    let client = ready_client(peer.clone());
    let key = res_key("app", "//x");
    let fill = FillKey::Resolve { from_pkg: "app".into(), labels: vec!["//x".into()] };
    client.with(|core| {
        let mut call = EditorCall::new();
        let k = key.clone();
        assert_eq!(lookup(core, &mut call, fill.clone(), move |c| c.resolutions.get(&k).cloned()), Lookup::Pending);
    });
    peer.advance(40);
    client.with(|core| {
        let mut call = EditorCall::new();
        let k = key.clone();
        // The provider's `collect_own(0)` picks the editor-class reply up and fills the cache.
        assert_eq!(
            lookup(core, &mut call, fill, move |c| c.resolutions.get(&k).cloned()),
            Lookup::Ready(Resolution::Package)
        );
        assert_eq!(call.blocking, 0);
    });
}

/// A synthetic daemon for the replay: 50 000 packages `p<k>`, targets `t<j>`, generation bumped by commits.
fn replay_daemon(generation: Arc<AtomicU64>, labels: Vec<String>) -> ScriptedPeer {
    let peer = ScriptedPeer::default();
    let g1 = generation.clone();
    peer.on_typed::<m::LabelResolve>(move |p| {
        let _ = g1.load(Ordering::SeqCst);
        Ok(p.labels.iter().map(|_| ResolutionWire::Target { kind: "java_library".into(), flags: 0 }).collect())
    });
    peer.on_typed::<m::BuildfilePrefetch>(move |p| {
        Ok(gd_proto::BuildFileFacts {
            pkg: p.path.rsplit_once('/').map_or("", |(d, _)| d).to_string(),
            labels: labels
                .iter()
                .map(|l| (l.clone(), ResolutionWire::Target { kind: "java_library".into(), flags: 0 }))
                .collect(),
            loads: Vec::new(),
            generation: generation.load(Ordering::SeqCst),
        })
    });
    peer
}

/// The tick's part of the cache cycle: collect, apply fills, drain events, re-prefetch.
fn tick(client: &Client) {
    client.with(|c| {
        let mut b = IpcBudget::tick();
        c.collect(&mut b, None);
        let mut done = c.completed();
        // The tick polls (the real one when `e > last_seen` or ≥ 1 s after the last poll).
        {
            let p = gd_proto::EventsPoll { after: c.last_seen, wait_ms: 0, max_bytes: 1 << 18 };
            if c.send::<m::EventsPollM>(&p, Purpose::Poll, &mut b).is_ok() {
                c.collect_with(&mut b, None, 2);
                done.extend(c.completed());
            }
        }
        for d in done {
            match d.purpose {
                Purpose::Fill(k) => {
                    c.caches.fill(&k, &d.payload);
                }
                Purpose::Poll => {
                    let (_, page) = crate::daemon::client::decode_payload::<m::EventsPollM>(&d.payload).unwrap();
                    let dec = gd_proto::decode_events(&page);
                    crate::daemon::events::apply_page(&mut c.caches, &dec.frames, &["/ws".to_string()]);
                    c.last_seen = c.last_seen.max(page.next).max(dec.max_seq);
                }
                _ => {}
            }
        }
        for path in std::mem::take(&mut c.caches.refetch) {
            prefetch(c, FillKey::Prefetch(path), &mut b);
        }
    });
}

/// §6.4 / WP25 acceptance: with a daemon commit every 500 ms the editor hit rate over a 1 000-call replay is ≥ 95 %.
#[test]
fn editor_hit_rate_with_a_commit_every_500_ms() {
    let generation = Arc::new(AtomicU64::new(1));
    // The edited BUILD file names 200 labels in 20 packages.
    let labels: Vec<String> = (0..200).map(|i| format!("//p{}:t{}", i % 20, i)).collect();
    let peer = replay_daemon(generation.clone(), labels.clone());
    peer.set_meta(ReplyMeta { g: 1, ag: 0, e: 0 });
    let client = ready_client(peer.clone());
    // Focus/open of the BUILD file prefetches its labels (sent from the event call, collected by the next tick).
    client.with(|c| prefetch(c, FillKey::Prefetch("app/BUILD".into()), &mut IpcBudget::tick()));
    tick(&client);
    let mut rng = gd_core::testutil::Lcg::new(7);
    let (mut hits, mut ready, calls) = (0, 0, 1000);
    let mut since_commit = 0;
    let mut since_tick = 0;
    for i in 0..calls {
        // One provider call every 50 ms.
        peer.advance(50);
        since_commit += 50;
        since_tick += 50;
        if since_commit >= 500 {
            since_commit = 0;
            let g = generation.fetch_add(1, Ordering::SeqCst) + 1;
            peer.set_meta(ReplyMeta { g, ag: 0, e: 0 });
            // Half the commits touch one of the file's packages (a worst case for an edited BUILD file), the rest
            // another of the 50 000 packages.
            let pkg = if rng.below(2) == 0 { format!("p{}", rng.below(20)) } else { format!("q{}", rng.below(50_000)) };
            peer.queue_event(
                None,
                Event::IndexChanged { generation: g, scope: ChangeScope::Packages { packages: vec![pkg] } },
            );
        }
        if since_tick >= 250 {
            since_tick = 0;
            tick(&client);
        }
        let label = &labels[rng.below(200)];
        let key = res_key("app", label);
        let fill = FillKey::Resolve { from_pkg: "app".into(), labels: vec![label.clone()] };
        let r = client.with(|core| {
            let mut call = EditorCall::new();
            let k = key.clone();
            let r = lookup(core, &mut call, fill, move |c| c.resolutions.get(&k).cloned());
            assert!(call.blocking <= 1);
            assert!(call.budget.spent_us() <= 8_000);
            (r, call.blocking)
        });
        if matches!(r.0, Lookup::Ready(_)) {
            ready += 1;
            if r.1 == 0 {
                hits += 1;
            }
        }
        let _ = i;
    }
    let rate = f64::from(hits) / f64::from(calls);
    println!("editor hit rate {:.1} % (ready {:.1} %)", rate * 100.0, f64::from(ready) / f64::from(calls) * 100.0);
    assert!(rate >= 0.95, "hit rate {rate}");
    // The replay really evicted: ~50 commits hit the file's packages, each followed by a re-prefetch.
    let prefetches = peer.methods().iter().filter(|m| *m == "buildfile.prefetch").count();
    assert!(prefetches > 30, "{prefetches} prefetches");
    assert!(peer.methods().iter().filter(|m| *m == "events.poll").count() > 100);
    assert_eq!(ready, calls, "misses are filled within the call by the one blocking RPC");
}

/// Cache-hit path ≤ 0.6 ms native (WP25 acceptance; asserted at 3× in release, v2.1 §6.1).
#[test]
#[ignore = "perf: release build, scripts/perf.sh"]
fn perf_editor_cache_hit_path() {
    let peer = ScriptedPeer::default();
    peer.on_typed::<m::LabelResolve>(|p| Ok(p.labels.iter().map(|_| ResolutionWire::Package).collect()));
    let client = ready_client(peer);
    let labels: Vec<String> = (0..2000).map(|i| format!("//pkg/sub{}/deeper:target_{i}", i % 97)).collect();
    client.with(|core| {
        for chunk in labels.chunks(32) {
            let mut b = IpcBudget::command();
            let key = FillKey::Resolve { from_pkg: "app".into(), labels: chunk.to_vec() };
            let id = core
                .send::<m::LabelResolve>(
                    &m::ResolveParams { from_pkg: "app".into(), labels: chunk.to_vec() },
                    Purpose::Fill(key),
                    &mut b,
                )
                .unwrap();
            core.collect(&mut b, Some(id));
        }
        assert_eq!(core.caches.resolutions.len(), 2000);
        let n = 10_000;
        let start = std::time::Instant::now();
        let mut worst = std::time::Duration::ZERO;
        for i in 0..n {
            let t = std::time::Instant::now();
            let mut call = EditorCall::new();
            let k = res_key("app", &labels[i % 2000]);
            let fill = FillKey::Resolve { from_pkg: "app".into(), labels: vec![labels[i % 2000].clone()] };
            let r = lookup(core, &mut call, fill, move |c| c.resolutions.get(&k).cloned());
            assert!(matches!(r, Lookup::Ready(_)));
            worst = worst.max(t.elapsed());
        }
        let mean = start.elapsed() / n as u32;
        println!("perf_editor_cache_hit_path: mean {mean:?}, worst {worst:?} (budget 0.6 ms)");
        assert!(mean.as_secs_f64() * 1000.0 <= 0.6 * 3.0);
    });
}

#[test]
fn cache_hit_path_is_cheap_in_debug_too() {
    let peer = ScriptedPeer::default();
    let client = ready_client(peer.clone());
    client.with(|core| {
        core.caches.resolutions.put(res_key("app", "//a:b"), "a", Resolution::Package);
        let start = std::time::Instant::now();
        for _ in 0..100 {
            let mut call = EditorCall::new();
            let k = res_key("app", "//a:b");
            let fill = FillKey::Resolve { from_pkg: "app".into(), labels: vec!["//a:b".into()] };
            assert_eq!(
                lookup(core, &mut call, fill, move |c| c.resolutions.get(&k).cloned()),
                Lookup::Ready(Resolution::Package)
            );
        }
        assert!(start.elapsed().as_millis() < 100);
    });
    // A hit never touches the connection.
    assert_eq!(peer.stats().reads, 1);
}

/// A large `IndexChanged{Packages}` (one 256 KiB event page holds ~10 000 package names) on full caches is applied
/// within a tick's CPU share: the owners cache is scanned once per event, not once per package.
#[test]
fn evicting_many_packages_on_full_caches_is_cheap() {
    let mut c = Caches::default();
    for i in 0..OWNERS {
        let path = format!("src/p{}/sub/f{i}.java", i * 5);
        let o =
            Owners { path: path.clone(), direct: Vec::new(), executables: Vec::new(), in_scope: true, analysed: false };
        c.owners.put(path.clone(), parent_dir(&path), o);
    }
    for i in 0..RESOLUTIONS {
        let pkg = format!("src/p{}", i % 20_000);
        c.resolutions.put(res_key("app", &format!("//{pkg}:t{i}")), &pkg, Resolution::Package);
    }
    for i in 0..DIRS {
        let d = format!("src/p{i}");
        c.dirs.put(d.clone(), &d, DirState::Unknown);
    }
    let packages: Vec<String> = (0..10_000).map(|i| format!("src/p{i}")).collect();
    let start = std::time::Instant::now();
    c.evict_packages(&packages, 7);
    let took = start.elapsed();
    println!("evict 10 000 packages on full caches: {took:?}");
    // Owners of files below an evicted package are gone, the others stay.
    assert!(c.owners.values().all(|o| {
        let p: usize = o.path.split('/').nth(1).unwrap().trim_start_matches('p').parse().unwrap();
        p >= 10_000
    }));
    assert!(!c.owners.contains(&"src/p5/sub/f1.java".to_string()));
    assert!(c.owners.contains(&"src/p10000/sub/f2000.java".to_string()));
    assert!(c.owners.len() > 2000);
    assert!(!c.fresh("src/p5/x", 6) && c.fresh("src/p5/x", 7) && c.fresh("other/x", 6));
    // Debug build (release: ~8 ms). The former per-package owners scan alone took ~340 ms in release.
    assert!(took.as_millis() < 500, "{took:?}");
}
