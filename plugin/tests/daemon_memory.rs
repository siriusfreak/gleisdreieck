//! Plugin memory in daemon mode (docs/DESIGN-v3-daemon.md §6.7; WP25 acceptance "wasm linear memory with full caches
//! ≤ 64 MiB (5 M-target scripted peer)"): every editor cache is filled to its cap through a real client over a
//! scripted daemon whose answers come from a synthetic 5 000 000-target workspace, and the retained heap is measured
//! with a counting global allocator (this test binary only). Native 64-bit sizes are an upper bound of wasm32's.

use gd_proto::methods as m;
use gd_proto::testkit::{IpcError, ScriptedPeer};
use gleisdreieck::daemon::cache::{self, CompleteKey, FillKey};
use gleisdreieck::daemon::client::{Client, Purpose};
use gleisdreieck::daemon::conn::{DaemonConn, IpcBudget};
use gleisdreieck::daemon::sys::Transport;
use openidea_plugin::Error;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Counting;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator unchanged; only counts the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let n = CURRENT.fetch_add(l.size(), Relaxed) + l.size();
        PEAK.fetch_max(n, Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        CURRENT.fetch_sub(l.size(), Relaxed);
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

const MIB: usize = 1 << 20;
const TARGETS: u64 = 5_000_000;
const PACKAGES: u64 = 250_000;

/// The peer side of the connection, on the virtual clock.
struct PeerTransport(ScriptedPeer);

fn host_error(e: IpcError) -> Error {
    match e {
        IpcError::Denied(m) => Error::Denied(m),
        IpcError::NotFound(m) => Error::NotFound(m),
        IpcError::Invalid(m) => Error::Invalid(m),
        IpcError::Cancelled => Error::Cancelled,
        IpcError::Failed(m) => Error::Failed(m),
    }
}

impl Transport for PeerTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.0.write(bytes).map_err(host_error)
    }
    fn read(&mut self, max_bytes: u32, timeout_ms: u32) -> Result<Vec<u8>, Error> {
        self.0.read(max_bytes, timeout_ms).map_err(host_error)
    }
    fn close(&mut self) {
        let _ = self.0.close();
    }
    fn now_us(&self) -> u64 {
        self.0.now_ms() * 1000
    }
}

/// Synthetic 5 M-target workspace: package `k` = `java/com/company/product/module{k/1000}/sub{k}`, 20 targets each.
fn pkg(k: u64) -> String {
    format!("java/com/company/product/module{}/sub{}", k / 1000, k % PACKAGES)
}

fn label(i: u64) -> String {
    let i = i % TARGETS;
    format!("//{}:target_{}", pkg(i / 20), i % 20)
}

fn brief(l: &str, kind: &str) -> gd_proto::TargetBriefWire {
    let p = l.trim_start_matches("//").split(':').next().unwrap_or("").to_string();
    gd_proto::TargetBriefWire {
        label: l.to_string(),
        kind: kind.into(),
        flags: 0,
        build_file: Some(format!("{p}/BUILD.bazel")),
        line: Some(12),
    }
}

fn daemon() -> ScriptedPeer {
    let peer = ScriptedPeer::default();
    peer.on_typed::<m::LabelResolve>(|p| {
        Ok(p.labels
            .iter()
            .map(|_| gd_proto::ResolutionWire::Target { kind: "java_library".into(), flags: 0 })
            .collect())
    });
    peer.on_typed::<m::PackageLookup>(|p| {
        Ok(p.dirs.iter().map(|d| gd_proto::DirStateWire::Package { build_file: format!("{d}/BUILD.bazel") }).collect())
    });
    peer.on_typed::<m::LabelComplete>(|p| {
        Ok(gd_proto::CompletionsWire {
            items: (0..u64::from(p.limit))
                .map(|i| gd_proto::CompletionWire {
                    text: format!("{}{}", p.prefix, label(i * 7919).rsplit(':').next().unwrap_or("")),
                    kind: gd_proto::CompletionKindWire::Target,
                    detail: Some("java_library".into()),
                })
                .collect(),
            complete: false,
        })
    });
    peer.on_typed::<m::FileOwners>(|p| {
        Ok(p.paths
            .iter()
            .enumerate()
            .map(|(i, path)| gd_proto::OwnersWire {
                path: path.clone(),
                direct: (0..3).map(|k| brief(&label(i as u64 * 31 + k), "java_library")).collect(),
                executables: (0..2).map(|k| brief(&label(i as u64 * 37 + k), "java_binary")).collect(),
                in_scope: true,
                analysed: false,
            })
            .collect())
    });
    peer.on_typed::<m::TargetBrief>(|p| Ok(p.labels.iter().map(|l| Some(brief(l, "java_test"))).collect()));
    peer.on_typed::<m::BuildfilePrefetch>(|p| {
        let seed: u64 = p.path.bytes().map(u64::from).sum::<u64>() * 1_000_003;
        Ok(gd_proto::BuildFileFacts {
            pkg: p.path.rsplit_once('/').map_or("", |(d, _)| d).to_string(),
            labels: (0..2000)
                .map(|i| (label(seed + i), gd_proto::ResolutionWire::Target { kind: "java_library".into(), flags: 0 }))
                .collect(),
            loads: (0..20).map(|i| (format!("//tools/build_defs/rule{i}.bzl"), true)).collect(),
            generation: 1,
        })
    });
    peer
}

/// Sends `send` batches until the editor-path request fits the 2 KiB limit, collecting each reply.
fn fill(
    client: &Client,
    key: FillKey,
    send: impl FnOnce(&mut gleisdreieck::daemon::client::Core, FillKey, &mut IpcBudget) -> u64,
) {
    client.with(|c| {
        let mut b = IpcBudget::command();
        let id = send(c, key, &mut b);
        c.collect(&mut b, Some(id));
        for done in c.completed() {
            if let Purpose::Fill(k) = done.purpose {
                c.caches.fill(&k, &done.payload);
            }
        }
    });
}

fn chunks(items: Vec<String>, max_bytes: usize) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut cur = Vec::new();
    let mut size = 0;
    for it in items {
        if size + it.len() + 3 > max_bytes && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += it.len() + 3;
        cur.push(it);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[test]
fn full_caches_stay_within_the_plugin_memory_budget() {
    let base = CURRENT.load(Relaxed);
    PEAK.store(base, Relaxed);
    let peer = daemon();
    let client = Client::new(DaemonConn::new(Box::new(PeerTransport(peer.clone()))));
    client.with(|c| {
        let mut b = IpcBudget::command();
        let hello = gleisdreieck::daemon::bootstrap::hello_params(None, 30);
        let id = c.send::<m::HelloM>(&hello, Purpose::Wait, &mut b).unwrap();
        c.collect(&mut b, Some(id));
        c.hello = Some(c.take::<m::HelloM>(id).unwrap().unwrap());
    });
    let after_connect = CURRENT.load(Relaxed);
    // BuildFileFacts: 64 BUILD files × 2 000 labels (also fills resolutions).
    for f in 0..cache::FACTS {
        let path = format!("{}/BUILD.bazel", pkg(f as u64 * 977));
        let key = FillKey::Prefetch(path.clone());
        fill(&client, key, |c, k, b| {
            c.send::<m::BuildfilePrefetch>(&m::PathParams { path }, Purpose::Fill(k), b).unwrap()
        });
    }
    // Resolutions to the cap.
    let labels: Vec<String> = (0..cache::RESOLUTIONS as u64).map(|i| label(i * 104_729)).collect();
    for batch in chunks(labels, 1700) {
        let key = FillKey::Resolve { from_pkg: pkg(3), labels: batch.clone() };
        fill(&client, key, |c, k, b| {
            c.send::<m::LabelResolve>(&m::ResolveParams { from_pkg: pkg(3), labels: batch }, Purpose::Fill(k), b)
                .unwrap()
        });
    }
    // Directory states.
    let dirs: Vec<String> = (0..cache::DIRS as u64).map(|i| pkg(i * 13)).collect();
    for batch in chunks(dirs, 1700) {
        let key = FillKey::Dirs(batch.clone());
        fill(&client, key, |c, k, b| {
            c.send::<m::PackageLookup>(&m::DirsParams { dirs: batch }, Purpose::Fill(k), b).unwrap()
        });
    }
    // Completions: 512 prefixes × 100 items.
    for i in 0..cache::COMPLETIONS as u64 {
        let k = CompleteKey { prefix: format!("//{}:", pkg(i * 389)), from_pkg: pkg(5), mode: 0 };
        let params = m::CompleteParams {
            prefix: k.prefix.clone(),
            from_pkg: k.from_pkg.clone(),
            mode: gd_proto::CompleteModeWire::Labels,
            kinds: gd_proto::KindFilterWire::Any,
            limit: cache::COMPLETION_ITEMS as u32,
        };
        fill(&client, FillKey::Complete(k), |c, k, b| {
            c.send::<m::LabelComplete>(&params, Purpose::Fill(k), b).unwrap()
        });
    }
    // Owners of 4 096 files.
    let files: Vec<String> =
        (0..cache::OWNERS as u64).map(|i| format!("{}/src/main/java/Foo{i}.java", pkg(i * 7))).collect();
    for batch in chunks(files, 1700) {
        let key = FillKey::Owners { paths: batch.clone(), executables: true };
        fill(&client, key, |c, k, b| {
            c.send::<m::FileOwners>(&m::OwnersParams { paths: batch, executables: true }, Purpose::Fill(k), b).unwrap()
        });
    }
    // Target briefs.
    let briefs: Vec<String> = (0..cache::BRIEFS as u64).map(|i| label(i * 7_727)).collect();
    for batch in chunks(briefs, 1700) {
        let key = FillKey::Briefs(batch.clone());
        fill(&client, key, |c, k, b| {
            c.send::<m::TargetBrief>(&m::LabelsParams { labels: batch }, Purpose::Fill(k), b).unwrap()
        });
    }
    let (res, dirs, comps, owners, briefs, facts) = client.with(|c| {
        (
            c.caches.resolutions.len(),
            c.caches.dirs.len(),
            c.caches.completions.len(),
            c.caches.owners.len(),
            c.caches.briefs.len(),
            c.caches.facts.len(),
        )
    });
    assert_eq!(
        (res, dirs, comps, owners, briefs, facts),
        (cache::RESOLUTIONS, cache::DIRS, cache::COMPLETIONS, cache::OWNERS, cache::BRIEFS, cache::FACTS)
    );
    // More of the same: the caps hold (LRU), memory does not grow.
    let full = CURRENT.load(Relaxed);
    let more: Vec<String> = (0..20_000u64).map(|i| label(i * 15_485_863 + 11)).collect();
    for batch in chunks(more, 1700) {
        let key = FillKey::Resolve { from_pkg: pkg(4), labels: batch.clone() };
        fill(&client, key, |c, k, b| {
            c.send::<m::LabelResolve>(&m::ResolveParams { from_pkg: pkg(4), labels: batch }, Purpose::Fill(k), b)
                .unwrap()
        });
    }
    assert_eq!(client.with(|c| c.caches.resolutions.len()), cache::RESOLUTIONS);
    let after_churn = CURRENT.load(Relaxed);
    // What the caches hold, exactly: the bytes freed by dropping each of them (the scripted peer's request log is
    // not plugin memory).
    let mut sizes = Vec::new();
    client.with(|c| {
        let mut freed = |name: &'static str, f: &mut dyn FnMut(&mut cache::Caches)| {
            let before = CURRENT.load(Relaxed);
            f(&mut c.caches);
            sizes.push((name, before - CURRENT.load(Relaxed)));
        };
        freed("resolutions", &mut |c| c.resolutions.clear());
        freed("dirs", &mut |c| c.dirs.clear());
        freed("completions", &mut |c| c.completions.clear());
        freed("owners", &mut |c| c.owners.clear());
        freed("briefs", &mut |c| c.briefs.clear());
        freed("facts", &mut |c| c.facts.clear());
        freed("rest", &mut |c| *c = cache::Caches::default());
    });
    let caches: usize = sizes.iter().map(|(_, n)| n).sum();
    let peak = PEAK.load(Relaxed) - base;
    let breakdown: Vec<String> = sizes.iter().map(|(n, b)| format!("{n} {:.1}", *b as f64 / MIB as f64)).collect();
    println!(
        "daemon-mode plugin memory (5 M-target peer): caches {:.1} MiB (budget 32: {}), connection {:.2} MiB, peak \
         {:.1} MiB incl. the scripted peer (budget 64)",
        caches as f64 / MIB as f64,
        breakdown.join(", "),
        (after_connect - base) as f64 / MIB as f64,
        peak as f64 / MIB as f64,
    );
    assert!(caches <= 32 * MIB, "caches {caches}");
    assert!(after_churn.saturating_sub(full) <= 4 * MIB, "caches grew past their caps: {}", after_churn - full);
    assert!(peak <= 64 * MIB, "peak {peak}");
    drop(client);
    drop(peer);
}
