//! Test doubles of WP26 (UI over RPC): a plugin whose root `/project` is in daemon mode over a
//! `gd_proto::testkit::ScriptedPeer`, a "mirror" peer answering every index method from a `TargetIndex` through its
//! `IndexQuery` implementation (so fallback and daemon answers can be compared byte for byte), and a synthetic
//! 5 M-target tree peer for the targets view.

use crate::daemon::Client;
use crate::daemon::bootstrap::RootLink;
use crate::daemon::conn::meter;
use crate::run::testutil::{ALL_CAPS, ROOT};
use crate::state::{CapSet, Gleisdreieck, Mode, ProjectUi};
use gd_index::{IndexQuery, KindFilter, NodeKey, TargetIndex, TreeFilter};
use gd_proto::methods as m;
use gd_proto::testkit::ScriptedPeer;
use openidea_plugin::mock::MockHost;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The daemon's run directory in the scripted `hello`.
pub const RUNS_DIR: &str = "/state/runs";

/// A MockHost and a plugin whose root is served by `peer`.
pub struct DaemonPlugin {
    /// The host (keep alive for the test).
    pub host: MockHost,
    /// The plugin state.
    pub p: Gleisdreieck,
    /// The daemon side.
    pub peer: ScriptedPeer,
    /// The client.
    pub client: Client,
}

impl DaemonPlugin {
    /// Requests the peer received of `method`.
    pub fn sent(&self, method: &str) -> usize {
        self.peer.requests().iter().filter(|r| r.method == method).count()
    }

    /// The largest IPC wait (µs) of entry point `entry` so far.
    pub fn waited_us(entry: &str) -> u64 {
        meter::report().get(entry).map_or(0, |(us, _)| *us)
    }

    /// Advances the peer's virtual clock.
    pub fn advance(&self, ms: u64) {
        self.peer.advance(ms);
    }
}

impl Drop for DaemonPlugin {
    fn drop(&mut self) {
        crate::daemon::unregister_route(ROOT);
    }
}

/// A plugin with every grant whose root [`ROOT`] is in daemon mode over `peer` (handshake done, route registered,
/// `RootState` reporting `targets` indexed targets).
pub fn daemon_plugin(peer: ScriptedPeer, targets: u64) -> DaemonPlugin {
    let host = MockHost::install().with_capabilities(ALL_CAPS);
    meter::reset();
    crate::run::gutter::reset_memo();
    let client = crate::daemon::testkit::ready_client(peer.clone());
    let mut p = Gleisdreieck {
        caps: CapSet::from_capabilities(&ALL_CAPS.iter().map(|c| (*c).to_string()).collect::<Vec<_>>()),
        ..Default::default()
    };
    let status = gd_proto::WorkspaceStatus {
        phase: gd_proto::Phase::Ready,
        index: gd_proto::IndexStats { targets, ..Default::default() },
        ..Default::default()
    };
    let state = gd_proto::RootState { root: ROOT.to_string(), status, ..Default::default() };
    let mut link = RootLink::default();
    link.client = Some(client.clone());
    link.opened = true;
    link.state = Some(state);
    link.local_closed = true;
    p.roots.insert(
        ROOT.to_string(),
        ProjectUi { adopted: true, mode: Mode::Daemon, daemon: Some(link), ..Default::default() },
    );
    let key = client.with(|c| c.key.clone());
    p.daemons.insert(key, client.clone());
    crate::daemon::register_route(ROOT, &client);
    DaemonPlugin { host, p, peer, client }
}

/// A peer whose `hello` reports workspace [`ROOT`] and run directory [`RUNS_DIR`].
pub fn peer() -> ScriptedPeer {
    let mut hello = gd_proto::testkit::default_hello_reply();
    hello.daemon.workspace = ROOT.into();
    hello.daemon.runs_dir = RUNS_DIR.into();
    hello.daemon.version = "3.0.0".into();
    ScriptedPeer::new(gd_proto::testkit::PeerConfig { hello, ..Default::default() })
}

/// A peer answering the index methods from `index` (the fallback implementation of `IndexQuery`), so a daemon-mode
/// plugin sees exactly what the fallback plugin sees.
pub fn mirror_peer(index: TargetIndex) -> ScriptedPeer {
    let peer = peer();
    let ix = Arc::new(index);
    let i = ix.clone();
    peer.on_typed::<m::TargetSearch>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(IndexQuery::search(&mut q, &p.query, &p.filter.into(), &p.page.into()).ready().unwrap_or_default().into())
    });
    let i = ix.clone();
    peer.on_typed::<m::TargetSearchQuick>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(IndexQuery::search(&mut q, &p.query, &p.filter.into(), &p.page.into()).ready().unwrap_or_default().into())
    });
    let i = ix.clone();
    peer.on_typed::<m::TargetInfo>(move |p| {
        Ok(p.labels
            .iter()
            .map(|l| {
                i.get(&gd_index::display_label(l)).map(|t| gd_proto::TargetWire {
                    summary: t.clone().into(),
                    flags: gd_index::TargetFlags::of_summary(t).0,
                    deps: u32::try_from(i.deps_of(&t.label).len()).unwrap_or(0),
                    ..Default::default()
                })
            })
            .collect())
    });
    let i = ix.clone();
    peer.on_typed::<m::TargetBrief>(move |p| {
        Ok(p.labels
            .iter()
            .map(|l| i.get(&gd_index::display_label(l)).map(|t| gd_index::TargetBrief::of_summary(t).into()))
            .collect())
    });
    let i = ix.clone();
    peer.on_typed::<m::FileOwners>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(p.paths
            .iter()
            .map(|path| {
                let direct = IndexQuery::targets_for_file(&mut q, path).ready().unwrap_or_default();
                let executables = if p.executables {
                    IndexQuery::executables_for_file(&mut q, path).ready().unwrap_or_default()
                } else {
                    Vec::new()
                };
                gd_index::Owners { path: path.clone(), direct, executables, in_scope: true, analysed: false }.into()
            })
            .collect())
    });
    let i = ix.clone();
    peer.on_typed::<m::FileExecutables>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(IndexQuery::executables_for_file(&mut q, &p.path)
            .ready()
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect())
    });
    let i = ix.clone();
    peer.on_typed::<m::GraphEdges>(move |p| {
        let mut q: &TargetIndex = &i;
        match p.dir {
            gd_proto::GraphDir::Rdeps => {
                let label = gd_index::display_label(&p.label);
                let rows: Vec<gd_index::EdgeRow> = i
                    .deps
                    .iter()
                    .filter(|(_, ds)| ds.contains(&label))
                    .map(|(from, _)| gd_index::EdgeRow {
                        from: from.clone(),
                        to: label.clone(),
                        depth: 1,
                        kind: gd_index::EdgeKind::Other,
                    })
                    .collect();
                Ok(gd_index::Page { items: rows, ..Default::default() }.into())
            }
            _ => Ok(IndexQuery::deps_of(&mut q, &p.label, &p.page.into()).ready().unwrap_or_default().into()),
        }
    });
    let i = ix.clone();
    peer.on_typed::<m::TreeChildren>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(IndexQuery::tree_children(&mut q, &NodeKey(p.node), &p.filter.into(), &p.page.into())
            .ready()
            .unwrap_or_default()
            .into())
    });
    let i = ix.clone();
    peer.on_typed::<m::PackageTargets>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(IndexQuery::package(&mut q, &p.pkg, &p.filter.into(), &p.page.into()).ready().unwrap_or_default().into())
    });
    let i = ix.clone();
    peer.on_typed::<m::PackageLookup>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(p.dirs
            .iter()
            .map(|d| IndexQuery::dir_state(&mut q, d).ready().unwrap_or(gd_index::DirState::Unknown).into())
            .collect())
    });
    let i = ix.clone();
    peer.on_typed::<m::LabelResolve>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(p.labels
            .iter()
            .map(|l| {
                IndexQuery::resolve(&mut q, &p.from_pkg, l).ready().unwrap_or(gd_index::Resolution::Unknown).into()
            })
            .collect())
    });
    let i = ix;
    peer.on_typed::<m::LabelComplete>(move |p| {
        let mut q: &TargetIndex = &i;
        Ok(IndexQuery::complete(&mut q, &p.prefix, &p.from_pkg, p.mode.into(), p.limit as usize)
            .ready()
            .unwrap_or_default()
            .into())
    });
    peer
}

/// Shape of the synthetic 5 M-target workspace: 50 top-level directories × 50 sub-directories × 100 packages × 20
/// targets, plus `huge` with 100 000 targets.
pub const TOP: u32 = 50;
/// Sub-directories per top-level directory.
pub const SUB: u32 = 50;
/// Packages per sub-directory.
pub const PKGS: u32 = 100;
/// Targets per package.
pub const PER_PKG: u32 = 20;
/// Targets of the macro package `huge`.
pub const HUGE: u32 = 100_000;

/// Targets of the synthetic workspace.
pub fn synthetic_targets() -> u64 {
    u64::from(TOP * SUB * PKGS * PER_PKG + HUGE)
}

fn node(key: String, label: String, kind: gd_proto::TreeKindWire, count: Option<u32>) -> gd_proto::TreeNodeWire {
    let expandable =
        !matches!(kind, gd_proto::TreeKindWire::Test | gd_proto::TreeKindWire::Binary | gd_proto::TreeKindWire::Other);
    let flags = match kind {
        gd_proto::TreeKindWire::Test => 1,
        gd_proto::TreeKindWire::Binary => 2,
        _ => 0,
    };
    gd_proto::TreeNodeWire { key, label, kind, expandable, count, flags }
}

/// The targets of package `pkg` from offset `from` (≤ 499, then a "more…" node), as the store pages them.
fn package_nodes(pkg: &str, n: u32, from: u32, filter: &TreeFilter, out: &mut Vec<gd_proto::TreeNodeWire>) {
    use gd_proto::TreeKindWire as K;
    let keep = |i: u32| match filter.kind {
        KindFilter::Test => i.is_multiple_of(4),
        KindFilter::Runnable => i % 4 <= 1,
        _ => true,
    };
    let mut emitted = 0;
    let mut i = from;
    while i < n && emitted < 499 {
        if keep(i) {
            let (prefix, kind) = match i % 4 {
                0 => ("tt", K::Test),
                1 => ("tb", K::Binary),
                _ => ("tl", K::Other),
            };
            let name = format!("t{i:06}");
            out.push(node(format!("{prefix}://{pkg}:{name}"), name, kind, None));
            emitted += 1;
        }
        i += 1;
    }
    if i < n {
        out.push(node(format!("m:{pkg}#{i}"), "more…".into(), K::More, None));
    }
}

/// `tree.children` of the synthetic workspace (computed per request: nothing of 5 M targets is materialised).
pub fn synthetic_children(p: &m::TreeChildrenParams) -> gd_proto::Page<gd_proto::TreeNodeWire> {
    use gd_proto::TreeKindWire as K;
    let filter: TreeFilter = p.filter.clone().into();
    let mut out = Vec::new();
    let key = p.node.as_str();
    if key.is_empty() {
        for t in 0..TOP {
            out.push(node(format!("d:d{t:02}"), format!("d{t:02}"), K::Dir, None));
        }
        out.push(node("p:huge".into(), "huge".into(), K::Package, Some(HUGE)));
    } else if let Some(rest) = key.strip_prefix("m:") {
        let (pkg, at) = rest.rsplit_once('#').unwrap_or((rest, "0"));
        let n = if pkg == "huge" { HUGE } else { PER_PKG };
        package_nodes(pkg, n, at.parse().unwrap_or(0), &filter, &mut out);
    } else if key == "p:huge" {
        package_nodes("huge", HUGE, 0, &filter, &mut out);
    } else if let Some(d) = key.strip_prefix("d:") {
        let depth = d.matches('/').count();
        if depth == 0 {
            for s in 0..SUB {
                out.push(node(format!("d:{d}/s{s:02}"), format!("s{s:02}"), K::Dir, None));
            }
        } else {
            for k in 0..PKGS {
                out.push(node(format!("p:{d}/p{k:03}"), format!("p{k:03}"), K::Package, Some(PER_PKG)));
            }
        }
    } else if let Some(pkg) = key.strip_prefix("p:") {
        package_nodes(pkg, PER_PKG, 0, &filter, &mut out);
    }
    // Offset paging over the node's children (≤ 500 per page).
    let start: usize = p.page.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
    let limit = if p.page.limit == 0 { 500 } else { p.page.limit.min(500) as usize };
    let total = out.len();
    let end = (start + limit).min(total);
    let items: Vec<_> = out.into_iter().skip(start).take(end.saturating_sub(start)).collect();
    gd_proto::Page {
        items,
        next: (end < total).then(|| end.to_string()),
        total: Some(total as u64),
        generation: 7,
        restarted: false,
        truncated: false,
    }
}

/// A peer serving the synthetic 5 M-target tree (`tree.children`, `package.targets` with rule classes); the time
/// spent in its handlers is added to `peer_us` (so tests can subtract it from the plugin's time).
pub fn synthetic_peer(peer_us: Arc<AtomicU64>) -> ScriptedPeer {
    let peer = peer();
    let us = peer_us.clone();
    peer.on_typed::<m::TreeChildren>(move |p| {
        let t = std::time::Instant::now();
        let page = synthetic_children(&p);
        us.fetch_add(u64::try_from(t.elapsed().as_micros()).unwrap_or(0), Ordering::Relaxed);
        Ok(page)
    });
    peer.on_typed::<m::PackageTargets>(move |p| {
        let t = std::time::Instant::now();
        let n = if p.pkg == "huge" { HUGE } else { PER_PKG };
        let items: Vec<gd_proto::TargetBriefWire> = (0..n.min(500))
            .map(|i| gd_proto::TargetBriefWire {
                label: format!("//{}:t{i:06}", p.pkg),
                kind: ["sh_test", "sh_binary", "java_library", "genrule"][(i % 4) as usize].to_string(),
                ..Default::default()
            })
            .collect();
        peer_us.fetch_add(u64::try_from(t.elapsed().as_micros()).unwrap_or(0), Ordering::Relaxed);
        Ok(gd_proto::Page {
            items,
            next: None,
            total: Some(u64::from(n)),
            generation: 7,
            restarted: false,
            truncated: false,
        })
    });
    peer
}

/// The sample index of `run::testutil` as a standalone `TargetIndex` (deps included).
pub fn sample_index() -> TargetIndex {
    let mut index = TargetIndex::default();
    index.targets = crate::run::testutil::sample_targets();
    index.deps.insert("//java/com/x:app".into(), vec!["//java/com/x:lib".into()]);
    index.deps.insert("//java/com/x:FooTest".into(), vec!["//java/com/x:lib".into()]);
    index.finish();
    index
}
