//! Read-side method handlers (`target.*`, `label.*`, `package.*`, `buildfile.prefetch`, `file.*`, `tree.*`,
//! `graph.edges`) over `gd_store::Snapshot` (docs/DESIGN-v3-daemon.md §4.9, D17: answered **only** from the index,
//! never by running Bazel). Owner: WP22 (skeleton), WP21/WP23 (bodies; written by WP23).
//!
//! Every read method has the common prologue: no snapshot installed yet → `not_ready` with the daemon phase and a
//! retry hint. Paged methods pin their snapshot with the cursor ([`resume`], [`finish_page`], §4.9, S-9). Requests
//! that touch a package known only from T0 (a hint target, an unknown name inside a package, an expanded package node,
//! a package-path search, `@repo` labels) report it through [`QueryContext::set_touch`] so the indexer fills it lazily
//! (§5.4.2 item 1) and announces `IndexChanged{packages}`.

use super::repos::RepoNames;
use crate::server::{DaemonState, HandlerTable, RequestCx};
use gd_index::{
    CompleteMode, DirState, EdgeKind, EdgeMask, KindFilter, NodeKey, PageReq as IPageReq, Resolution, SearchFilter,
    TargetFlags, TreeFilter,
};
use gd_proto::methods::{self, Method};
use gd_proto::{
    BuildFileFacts, CompleteModeWire, CompletionsWire, DirStateWire, EdgeKindWire, EdgeRowWire, ErrorCode, GraphDir,
    OwnersWire, Page, PageReq, ResolutionWire, RevealTarget, RpcError, SearchHitWire, TargetBriefWire, TargetWire,
    TreeNodeWire,
};
use gd_store::{Direction, Snapshot, TargetId};
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, RwLock};

type Touch = Arc<dyn Fn(Vec<String>) + Send + Sync>;

/// The snapshot slot read requests use (swapped by the store writer at each commit, §5.2).
pub struct QueryContext {
    snapshot: RwLock<Option<Arc<Snapshot>>>,
    state: Arc<DaemonState>,
    touch: RwLock<Option<Touch>>,
    repos: RepoNames,
}

impl QueryContext {
    /// An empty slot (`not_ready` until [`QueryContext::install`]).
    pub fn new(state: Arc<DaemonState>) -> QueryContext {
        QueryContext { snapshot: RwLock::new(None), state, touch: RwLock::new(None), repos: RepoNames::default() }
    }

    /// Apparent → canonical repository names (filled by the indexer): labels typed with an apparent repository
    /// (`@rules_java//java:x`) are looked up under the canonical name the index keys them by (`@@rules_java+//…`).
    pub fn repos(&self) -> &RepoNames {
        &self.repos
    }

    /// `label` in the form the index keys it by.
    fn canon(&self, label: &str) -> String {
        self.repos.canonical_or_same(label)
    }

    /// Installs the newest snapshot (and the generations in the reply headers). The previous snapshot is dropped after
    /// the slot's lock is released: the indexer runs at background priority, and a request thread waiting for the
    /// slot must not wait for it to free a snapshot (its maps, overlay and memo) while Bazel holds the cores (G4-2).
    pub fn install(&self, snap: Arc<Snapshot>) {
        self.state.set_generation(snap.generation());
        self.state.set_aspect_generation(snap.aspect_generation());
        let old = self.snapshot.write().unwrap_or_else(|e| e.into_inner()).replace(snap);
        drop(old);
    }

    /// The current snapshot, or `not_ready{phase}` (§4.8).
    pub fn snapshot(&self) -> Result<Arc<Snapshot>, RpcError> {
        self.snapshot.read().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| self.not_ready())
    }

    /// `not_ready` with the phase in `msg` and a retry hint.
    pub fn not_ready(&self) -> RpcError {
        let s = self.state.status();
        RpcError::new(ErrorCode::NotReady, format!("{:?}: {}", s.phase, s.text)).retry(500)
    }

    /// Where touched packages go (the indexer's lazy fill; keys `pkg`, `@@repo//pkg` or `@repo`).
    pub fn set_touch(&self, f: impl Fn(Vec<String>) + Send + Sync + 'static) {
        *self.touch.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(f));
    }

    fn touch(&self, keys: Vec<String>) {
        if keys.is_empty() {
            return;
        }
        if let Some(t) = self.touch.read().unwrap_or_else(|e| e.into_inner()).clone() {
            t(keys);
        }
    }
}

/// Paging start: the pinned snapshot and state of `page.cursor`, or the current snapshot and `None` (first page;
/// `restarted` = a cursor was given but is unknown, expired or evicted).
pub fn resume<T: std::any::Any + Send>(
    cx: &RequestCx,
    q: &QueryContext,
    page: &PageReq,
) -> Result<(Arc<Snapshot>, Option<T>, bool), RpcError> {
    if let Some(c) = &page.cursor
        && let Some((snap, st)) = cx.cursors().take::<Snapshot, T>(cx.session, c)
    {
        return Ok((snap, Some(st), false));
    }
    Ok((q.snapshot()?, None, page.cursor.is_some()))
}

/// Finishes a page: pins `snap` with `next` (if any) and fills the cursor, generation and `restarted`.
pub fn finish_page<I, T: std::any::Any + Send>(
    cx: &RequestCx,
    snap: Arc<Snapshot>,
    items: Vec<I>,
    next: Option<T>,
    restarted: bool,
) -> Page<I> {
    let generation = snap.generation();
    cx.computed_on(generation, snap.aspect_generation());
    let next = next.map(|st| cx.cursors().pin(cx.session, snap, st));
    Page { items, next, generation, restarted, ..Default::default() }
}

/// Read methods answered from the index.
pub const READ_METHODS: &[&str] = &[
    methods::TargetBrief::NAME,
    methods::TargetInfo::NAME,
    methods::LabelResolve::NAME,
    methods::LabelComplete::NAME,
    methods::LabelCompleteUi::NAME,
    methods::PackageLookup::NAME,
    methods::PackageTargets::NAME,
    methods::BuildfilePrefetch::NAME,
    methods::FileOwners::NAME,
    methods::FileExecutables::NAME,
    methods::TargetSearch::NAME,
    methods::TargetSearchQuick::NAME,
    methods::TreeChildren::NAME,
    methods::TreeReveal::NAME,
    methods::GraphEdges::NAME,
];

fn bad(msg: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::BadParams, msg)
}

fn store_err(e: gd_store::StoreError) -> RpcError {
    crate::server::table::store_error(e)
}

fn limit_list<T>(v: &[T], max: usize, what: &str) -> Result<(), RpcError> {
    if v.len() > max { Err(bad(format!("at most {max} {what}"))) } else { Ok(()) }
}

/// `(repo, pkg)` of a label as written (`@@r//p:n`, `@r//p`, `//p:n`, `//p`); `None` for relative labels.
fn pkg_of_label(label: &str) -> Option<(String, String)> {
    let l = label.trim();
    let (repo, rest) = if let Some(r) = l.strip_prefix("@@").or_else(|| l.strip_prefix('@')) {
        let (repo, rest) = r.split_once("//")?;
        (repo.to_string(), rest)
    } else {
        (String::new(), l.strip_prefix("//")?)
    };
    let pkg = rest.split_once(':').map_or(rest, |(p, _)| p);
    Some((repo, pkg.trim_end_matches('/').to_string()))
}

fn touch_key(repo: &str, pkg: &str) -> String {
    if repo.is_empty() { pkg.to_string() } else { format!("@@{repo}//{pkg}") }
}

/// The package containing workspace-relative directory `dir` in the snapshot (itself or the nearest above).
fn package_containing(snap: &Snapshot, dir: &str) -> Option<String> {
    let mut d = dir.trim_matches('/');
    loop {
        if snap.package("", d).is_some() {
            return Some(d.to_string());
        }
        if d.is_empty() {
            return None;
        }
        d = d.rsplit_once('/').map_or("", |(p, _)| p);
    }
}

fn brief_wire(snap: &Snapshot, id: TargetId) -> Result<TargetBriefWire, RpcError> {
    snap.brief(id).map(Into::into).map_err(store_err)
}

fn is_hint(b: &TargetBriefWire) -> bool {
    TargetFlags(b.flags).has(TargetFlags::HINT)
}

fn kind_filter(k: gd_proto::KindFilterWire) -> Result<KindFilter, RpcError> {
    if matches!(k, gd_proto::KindFilterWire::Unknown) {
        return Err(bad("unknown kind filter"));
    }
    Ok(k.into())
}

fn complete_mode(m: CompleteModeWire) -> Result<CompleteMode, RpcError> {
    if m == CompleteModeWire::Unknown {
        return Err(bad("unknown completion mode"));
    }
    Ok(m.into())
}

/// Reads at most this much of a BUILD/`.bzl` file for `buildfile.prefetch`.
const PREFETCH_MAX_FILE: u64 = 4 << 20;
/// `graph.edges`: BFS cap (S-20).
const GRAPH_VISIT_CAP: usize = 100_000;

/// Registers every read method (§4.9) with the snapshot prologue.
pub fn register(table: &mut HandlerTable, q: Arc<QueryContext>) {
    let c = q.clone();
    table.register::<methods::TargetBrief, _>(move |cx, p| {
        limit_list(&p.labels, 64, "labels")?;
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        let mut out = Vec::with_capacity(p.labels.len());
        let mut touch = Vec::new();
        for l in &p.labels {
            let l = &c.canon(l);
            let b = match snap.target_id(l) {
                Some(id) => Some(brief_wire(&snap, id)?),
                None => None,
            };
            if b.as_ref().is_none_or(is_hint)
                && let Some((r, pk)) = pkg_of_label(l)
            {
                touch.push(if r.is_empty() { pk } else { format!("@{r}") });
            }
            out.push(b);
        }
        c.touch(touch);
        Ok(out)
    });
    let c = q.clone();
    table.register::<methods::TargetInfo, _>(move |cx, p| {
        limit_list(&p.labels, 64, "labels")?;
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        let mut out = Vec::with_capacity(p.labels.len());
        for l in &p.labels {
            let Some(id) = snap.target_id(&c.canon(l)) else {
                out.push(None);
                continue;
            };
            let b = snap.brief(id).map_err(store_err)?;
            let s = snap.summary(id).map_err(store_err)?;
            let deps = snap.edges(id, Direction::Deps, EdgeMask::ALL, &cx.token).map_err(store_err)?.len();
            let rdeps = snap.edges(id, Direction::Rdeps, EdgeMask::ALL, &cx.token).map_err(store_err)?.len();
            out.push(Some(TargetWire {
                summary: s.into(),
                flags: b.flags.0,
                deps: u32::try_from(deps).unwrap_or(u32::MAX),
                rdeps: u32::try_from(rdeps).unwrap_or(u32::MAX),
                generator: None,
            }));
        }
        Ok(out)
    });
    let c = q.clone();
    table.register::<methods::LabelResolve, _>(move |cx, p| {
        limit_list(&p.labels, 256, "labels")?;
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        let from_pkg = c.canon(&p.from_pkg);
        let mut touch = Vec::new();
        let out: Vec<ResolutionWire> = p
            .labels
            .iter()
            .map(|l| {
                let l = &c.canon(l);
                let r = snap.resolve(&from_pkg, l);
                if r == Resolution::Unknown {
                    match pkg_of_label(l) {
                        Some((repo, _)) if !repo.is_empty() => touch.push(format!("@{repo}")),
                        Some((_, pk)) => touch.push(pk),
                        None if l.starts_with(':') || !l.contains(':') => touch.push(from_pkg.clone()),
                        None => {}
                    }
                }
                r.into()
            })
            .collect();
        c.touch(touch);
        Ok(out)
    });
    for ui in [false, true] {
        let c = q.clone();
        let f = move |cx: &RequestCx, p: gd_proto::methods::CompleteParams| -> Result<CompletionsWire, RpcError> {
            let mode = complete_mode(p.mode)?;
            let kinds = kind_filter(p.kinds)?;
            let limit = (p.limit as usize).clamp(1, 100);
            let snap = c.snapshot()?;
            cx.computed_on(snap.generation(), snap.aspect_generation());
            // `@rules_java//ja` completes as `@@rules_java+//ja` (the index's key) and answers in the typed form.
            let typed = c.repos.canonical_label(&p.prefix);
            let prefix = typed.as_ref().map_or_else(|| p.prefix.clone(), |r| r.label.clone());
            let from_pkg = c.canon(&p.from_pkg);
            let mut comp = snap.complete(&prefix, &from_pkg, mode, limit, &cx.token).map_err(store_err)?;
            if let Some(r) = &typed {
                for i in &mut comp.items {
                    i.text = r.back(&i.text);
                }
            } else if mode == CompleteMode::Labels
                && let Some(rest) =
                    p.prefix.trim().strip_prefix('@').filter(|r| !r.starts_with('@') && !r.contains("//"))
            {
                // `@rul` also offers the apparent names of the repositories the index knows (`@rules_java//`).
                let known: HashSet<String> = snap.repos().into_iter().collect();
                let names = c.repos.apparent_names(rest, |canonical| known.contains(canonical));
                let shown: HashSet<String> = comp.items.iter().map(|i| i.text.clone()).collect();
                let extra: Vec<gd_index::Completion> = names
                    .into_iter()
                    .map(|a| format!("@{a}//"))
                    .filter(|t| !shown.contains(t))
                    .map(|text| gd_index::Completion { text, kind: gd_index::CompletionKind::Repo, detail: None })
                    .collect();
                if !extra.is_empty() {
                    comp.items.splice(0..0, extra);
                    if comp.items.len() > limit {
                        comp.items.truncate(limit);
                        comp.complete = false;
                    }
                }
            }
            if kinds != KindFilter::Any {
                comp.items.retain(|i| {
                    i.kind != gd_index::CompletionKind::Target || {
                        let label = if i.text.starts_with(':') {
                            format!("//{}{}", from_pkg, i.text)
                        } else {
                            c.canon(&i.text)
                        };
                        snap.target_id(&label)
                            .and_then(|id| snap.brief(id).ok())
                            .is_none_or(|b| kinds.keeps(&b.kind, b.flags))
                    }
                });
            }
            // `//a/b:` or `:x` completes names of a package: fill it if it has T0 data only.
            let mut touch = Vec::new();
            if let Some((pk, _)) = prefix.split_once(':') {
                match pkg_of_label(&format!("{pk}:x")) {
                    Some((r, _)) if !r.is_empty() => touch.push(format!("@{r}")),
                    Some((_, pkg)) => touch.push(pkg),
                    None if pk.is_empty() => touch.push(from_pkg.clone()),
                    None => {}
                }
            } else if let Some(r) = prefix.strip_prefix('@')
                && let Some((repo, _)) = r.trim_start_matches('@').split_once("//")
            {
                touch.push(format!("@{repo}"));
            }
            c.touch(touch);
            Ok(comp.into())
        };
        if ui {
            table.register::<methods::LabelCompleteUi, _>(f);
        } else {
            table.register::<methods::LabelComplete, _>(f);
        }
    }
    let c = q.clone();
    table.register::<methods::PackageLookup, _>(move |cx, p| {
        limit_list(&p.dirs, 256, "dirs")?;
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        Ok(p.dirs.iter().map(|d| DirStateWire::from(snap.dir_state(d))).collect())
    });
    let c = q.clone();
    table.register::<methods::PackageTargets, _>(move |cx, p| {
        let filter = kind_filter(p.filter)?;
        let (snap, st, restarted) = resume::<String>(cx, &c, &p.page)?;
        let (repo, pkg) = pkg_of_label(&format!(
            "{}:x",
            if p.pkg.starts_with('@') || p.pkg.starts_with("//") { c.canon(&p.pkg) } else { format!("//{}", p.pkg) }
        ))
        .unwrap_or_default();
        let Some(pid) = snap.package(&repo, &pkg) else {
            return Ok(finish_page::<TargetBriefWire, String>(cx, snap, Vec::new(), None, restarted));
        };
        let limit = if p.page.limit == 0 { 500 } else { p.page.limit.min(500) } as usize;
        let page = fit_page(
            limit,
            page_budget(cx.reply_limit),
            |n| {
                let req = IPageReq { cursor: st.clone(), limit: n as u32 };
                snap.package_targets(pid, &filter, &req)
                    .map(|pg| {
                        let items: Vec<TargetBriefWire> = pg.items.iter().cloned().map(Into::into).collect();
                        (pg, items)
                    })
                    .map_err(store_err)
            },
            |(_, items)| items,
        )?;
        let (page, items) = page;
        if page.items.iter().any(|b| b.flags.has(TargetFlags::HINT)) {
            c.touch(vec![touch_key(&repo, &pkg)]);
        }
        let total = page.total;
        let mut out = finish_page(cx, snap, items, page.next, restarted);
        out.total = total;
        Ok(out)
    });
    let c = q.clone();
    table.register::<methods::BuildfilePrefetch, _>(move |cx, p| {
        let path = crate::security::validate::ws_rel(&p.path).map_err(|e| bad(e.to_string()))?;
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        let name = path.rsplit('/').next().unwrap_or(&path);
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d).to_string();
        let pkg = if name == "BUILD" || name == "BUILD.bazel" {
            dir.clone()
        } else {
            package_containing(&snap, &dir).unwrap_or_default()
        };
        let abs = cx.state().workspace.join(&path);
        let text = match std::fs::metadata(&abs) {
            Ok(m) if m.len() <= PREFETCH_MAX_FILE => std::fs::read(&abs).unwrap_or_default(),
            _ => Vec::new(),
        };
        let strings = crate::index::scan::string_literals(&text, 2000);
        let mut labels = Vec::new();
        let mut seen = HashSet::new();
        for s in strings {
            let looks_label = s.starts_with(':') || s.starts_with("//") || s.starts_with('@');
            if looks_label && s.len() < 1024 && seen.insert(s.clone()) {
                labels.push((s.clone(), ResolutionWire::from(snap.resolve(&pkg, &c.canon(&s)))));
            }
        }
        let scanned = crate::index::scan::scan(&text, false);
        let ws = cx.state().workspace.clone();
        let loads = scanned
            .loads
            .iter()
            .filter_map(|l| crate::index::scan::load_label(l, &pkg).map(|lab| (l.clone(), lab)))
            .map(|(raw, lab)| {
                let exists = lab
                    .strip_prefix("//")
                    .and_then(|r| r.split_once(':'))
                    .is_some_and(|(p, f)| ws.join(p).join(f).is_file());
                (raw, exists || lab.starts_with('@'))
            })
            .collect();
        if snap.package("", &pkg).is_some() {
            c.touch(vec![pkg.clone()]);
        }
        Ok(BuildFileFacts { pkg, labels, loads, generation: snap.generation() })
    });
    let c = q.clone();
    table.register::<methods::FileOwners, _>(move |cx, p| {
        limit_list(&p.paths, 32, "paths")?;
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        let mut out = Vec::with_capacity(p.paths.len());
        let mut touch = Vec::new();
        for path in &p.paths {
            let rel = gd_store::normalize_path(path);
            let ids = snap.owners(&rel, &cx.token).map_err(store_err)?;
            let mut direct = Vec::new();
            for &id in ids.iter().take(20) {
                direct.push(brief_wire(&snap, id)?);
            }
            let mut executables = Vec::new();
            if p.executables {
                for id in snap.executables_for_file(&rel, 5, &cx.token).map_err(store_err)? {
                    executables.push(brief_wire(&snap, id)?);
                }
            }
            // The aspect index only: reading and decoding each owner's summary (a `pread` of the segment T2 appends
            // to, plus its JSON) was the larger part of a call's work during T2 (G4-2).
            let analysed = direct.iter().any(|b| snap.has_aspect(&b.label));
            if direct.is_empty() || direct.iter().any(is_hint) {
                let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
                if let Some(pk) = package_containing(&snap, dir) {
                    touch.push(pk);
                }
            }
            out.push(OwnersWire { path: path.clone(), direct, executables, in_scope: false, analysed });
        }
        c.touch(touch);
        fit_owners(&mut out, page_budget(cx.reply_limit));
        Ok(out)
    });
    let c = q.clone();
    table.register::<methods::FileExecutables, _>(move |cx, p| {
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        let limit = (p.limit as usize).clamp(1, 5);
        let rel = gd_store::normalize_path(&p.path);
        let ids = snap.executables_for_file(&rel, limit, &cx.token).map_err(store_err)?;
        ids.into_iter().map(|id| brief_wire(&snap, id)).collect()
    });
    for quick in [false, true] {
        let c = q.clone();
        let f = move |cx: &RequestCx, p: gd_proto::methods::SearchParams| -> Result<Page<SearchHitWire>, RpcError> {
            let max = if quick { 50 } else { 200 };
            let limit = (if p.page.limit == 0 { max } else { p.page.limit.min(max) }) as usize;
            let filter: SearchFilter = p.filter.into();
            let (snap, st, restarted) = resume::<String>(cx, &c, &p.page)?;
            let (page, items) = fit_page(
                limit,
                page_budget(cx.reply_limit),
                |n| {
                    snap.search(&p.query, &filter, n, st.as_deref(), &cx.token)
                        .map(|pg| {
                            let items: Vec<SearchHitWire> = pg.items.iter().cloned().map(Into::into).collect();
                            (pg, items)
                        })
                        .map_err(store_err)
                },
                |(_, items)| items,
            )?;
            // A package-path or repository query fills that package/repository (§5.4.2).
            let qy = p.query.trim();
            if let Some(r) = qy.strip_prefix('@') {
                if let Some((repo, _)) = r.trim_start_matches('@').split_once("//") {
                    c.touch(vec![format!("@{repo}")]);
                }
            } else if let Some((pk, _)) = qy.split_once(':') {
                let pk = pk.trim_start_matches("//");
                if snap.package("", pk).is_some() {
                    c.touch(vec![pk.to_string()]);
                }
            }
            let total = page.total;
            let truncated = page.truncated;
            let mut out = finish_page(cx, snap, items, page.next, restarted);
            out.total = total;
            out.truncated = truncated;
            Ok(out)
        };
        if quick {
            table.register::<methods::TargetSearchQuick, _>(f);
        } else {
            table.register::<methods::TargetSearch, _>(f);
        }
    }
    let c = q.clone();
    table.register::<methods::TreeChildren, _>(move |cx, p| {
        let filter: TreeFilter = p.filter.into();
        let (snap, st, restarted) = resume::<String>(cx, &c, &p.page)?;
        let node = NodeKey(p.node.clone());
        let limit = if p.page.limit == 0 { 500 } else { p.page.limit.min(500) } as usize;
        let (page, items) = fit_page(
            limit,
            page_budget(cx.reply_limit),
            |n| {
                let req = IPageReq { cursor: st.clone(), limit: n as u32 };
                snap.children(&node, &filter, None, &req, &cx.token)
                    .map(|pg| {
                        let items: Vec<TreeNodeWire> = pg.items.iter().cloned().map(Into::into).collect();
                        (pg, items)
                    })
                    .map_err(store_err)
            },
            |(_, items)| items,
        )?;
        if let Some(pk) = p
            .node
            .strip_prefix("p:")
            .or_else(|| p.node.strip_prefix("m:").map(|m| m.rsplit_once('#').map_or(m, |(a, _)| a)))
        {
            let key = match pkg_of_label(&format!(
                "{}:x",
                if pk.starts_with('@') { pk.to_string() } else { format!("//{pk}") }
            )) {
                Some((r, pkg)) => touch_key(&r, &pkg),
                None => pk.to_string(),
            };
            c.touch(vec![key]);
        }
        let total = page.total;
        let mut out = finish_page(cx, snap, items, page.next, restarted);
        out.total = total;
        Ok(out)
    });
    let c = q.clone();
    table.register::<methods::TreeReveal, _>(move |cx, p| {
        let snap = c.snapshot()?;
        cx.computed_on(snap.generation(), snap.aspect_generation());
        let (repo, pkg) = match &p.target {
            RevealTarget::Label { label } => {
                pkg_of_label(&c.canon(label)).ok_or_else(|| bad("not an absolute label"))?
            }
            RevealTarget::Package { pkg } => pkg_of_label(&format!(
                "{}:x",
                if pkg.starts_with('@') || pkg.starts_with("//") { c.canon(pkg) } else { format!("//{pkg}") }
            ))
            .ok_or_else(|| bad("not a package"))?,
            RevealTarget::File { path } => {
                let rel = gd_store::normalize_path(path);
                let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
                (String::new(), package_containing(&snap, dir).ok_or_else(|| bad("no package contains the file"))?)
            }
            RevealTarget::Unknown => return Err(bad("unknown reveal target")),
        };
        Ok(reveal_keys(&snap, &repo, &pkg))
    });
    let c = q;
    table.register::<methods::GraphEdges, _>(move |cx, p| {
        let dir = match p.dir {
            GraphDir::Deps => Direction::Deps,
            GraphDir::Rdeps => Direction::Rdeps,
            GraphDir::Unknown => return Err(bad("unknown direction")),
        };
        let depth = p.depth.clamp(1, 3);
        let mask = if p.kinds == 0 { EdgeMask::ALL } else { gd_proto::convert::edge_mask_of(p.kinds) };
        let (snap, st, restarted) = resume::<GraphCursor>(cx, &c, &p.page)?;
        let mut cur = match st {
            Some(cur) => cur,
            None => {
                let start = snap
                    .node_id(&c.canon(&p.label))
                    .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("unknown label {:?}", p.label)))?;
                GraphCursor::new(start, dir, mask, depth)
            }
        };
        let limit = if p.page.limit == 0 { 500 } else { p.page.limit.min(2000) as usize };
        let t = cx.token.clone();
        let items = cur.next_page(
            limit,
            page_budget(cx.reply_limit),
            |n, d, m| snap.edges(n, d, m, &t).map_err(store_err),
            |n| snap.label(n).unwrap_or_default(),
        )?;
        let truncated = cur.truncated;
        let done = cur.is_done();
        let total = (done && !truncated).then_some(cur.emitted);
        let next = (!done).then_some(cur);
        let mut out = finish_page(cx, snap, items, next, restarted);
        out.total = total;
        out.truncated = truncated;
        Ok(out)
    });
}

/// Drops trailing executables, then trailing direct owners, of the entry with the most of them until the reply
/// fits `budget` (editor replies are ≤ 16 KiB; 32 paths with 25 owners each would not fit).
fn fit_owners(out: &mut [OwnersWire], budget: usize) {
    let mut sizes: Vec<usize> = out.iter().map(wire_len).collect();
    while sizes.iter().sum::<usize>() > budget {
        let Some((i, o)) = out
            .iter_mut()
            .enumerate()
            .filter(|(_, o)| !o.direct.is_empty() || !o.executables.is_empty())
            .max_by_key(|(_, o)| o.direct.len() + o.executables.len())
        else {
            return;
        };
        if o.executables.pop().is_none() {
            o.direct.pop();
        }
        if let Some(s) = sizes.get_mut(i) {
            *s = wire_len(&*o);
        }
    }
}

/// Bytes of items a page may carry: the reply limit minus the envelope, page fields and JSON slack.
fn page_budget(reply_limit: u32) -> usize {
    (reply_limit as usize).saturating_sub(1024).max(1024)
}

/// Encoded size of one item (as the reply will carry it, plus the separating comma).
fn wire_len<T: serde::Serialize>(item: &T) -> usize {
    serde_json::to_vec(item).map_or(256, |v| v.len() + 1)
}

/// Runs a page query with `limit` and, when the encoded items exceed `budget`, again with a proportionally smaller
/// limit (the store's cursor of the smaller page continues exactly after its last item), so a page never makes the
/// reply `TooLarge` (§4.9: pageable handlers stop at the reply limit themselves).
fn fit_page<T: serde::Serialize, P>(
    limit: usize,
    budget: usize,
    mut run: impl FnMut(usize) -> Result<P, RpcError>,
    items: impl Fn(&P) -> &[T],
) -> Result<P, RpcError> {
    let mut limit = limit.max(1);
    loop {
        let page = run(limit)?;
        let its = items(&page);
        let size: usize = its.iter().map(wire_len).sum();
        if size <= budget || limit == 1 || its.len() <= 1 {
            return Ok(page);
        }
        // Scale by the measured bytes per item, with 10 % slack.
        let per = size / its.len().max(1) + 1;
        limit =
            ((budget * 9 / 10) / per).clamp(1, limit.saturating_sub(1).max(1)).min(its.len().saturating_sub(1).max(1));
    }
}

/// The node a [`GraphCursor`] is expanding: its label, the depth of its rows, its edges and the next one to emit.
type Expanding = (String, u8, Vec<(TargetId, EdgeKind)>, usize);

/// The lazy `graph.edges` BFS kept in the pinned cursor (S-20): the queue of nodes still to expand, the row
/// position inside the node being expanded and the visited set (capped at [`GRAPH_VISIT_CAP`]). Every page expands
/// only as many nodes as its rows need, so neither time nor memory depends on the size of the whole traversal.
pub struct GraphCursor {
    dir: Direction,
    mask: EdgeMask,
    max_depth: u8,
    /// Nodes to expand and the depth of the rows they produce.
    queue: VecDeque<(TargetId, u8)>,
    /// The node being expanded: its label, the depth of its rows, its edges and the next one to emit.
    cur: Option<Expanding>,
    seen: HashSet<TargetId>,
    /// Rows emitted so far (the total once done).
    emitted: u64,
    /// The visit cap was hit.
    truncated: bool,
}

impl GraphCursor {
    fn new(start: TargetId, dir: Direction, mask: EdgeMask, max_depth: u8) -> GraphCursor {
        GraphCursor {
            dir,
            mask,
            max_depth,
            queue: VecDeque::from([(start, 1)]),
            cur: None,
            seen: HashSet::from([start]),
            emitted: 0,
            truncated: false,
        }
    }

    fn is_done(&self) -> bool {
        self.queue.is_empty() && self.cur.as_ref().is_none_or(|(_, _, e, i)| *i >= e.len())
    }

    /// The next rows: at most `limit` and `budget` encoded bytes (at least one row).
    fn next_page(
        &mut self,
        limit: usize,
        budget: usize,
        mut edges: impl FnMut(TargetId, Direction, EdgeMask) -> Result<Vec<(TargetId, EdgeKind)>, RpcError>,
        label: impl Fn(TargetId) -> String,
    ) -> Result<Vec<EdgeRowWire>, RpcError> {
        let mut out = Vec::new();
        let mut bytes = 0usize;
        while out.len() < limit.max(1) {
            let pending = self.cur.as_ref().is_some_and(|(_, _, e, i)| *i < e.len());
            if !pending {
                let Some((n, d)) = self.queue.pop_front() else {
                    self.cur = None;
                    break;
                };
                let e = edges(n, self.dir, self.mask)?;
                self.cur = Some((label(n), d, e, 0));
                continue;
            }
            let Some((from, d, e, i)) = self.cur.as_mut() else { break };
            let Some(&(m, k)) = e.get(*i) else { continue };
            let row = EdgeRowWire { from: from.clone(), to: label(m), depth: *d, kind: edge_kind_wire(k) };
            let len = wire_len(&row);
            if !out.is_empty() && bytes + len > budget {
                break;
            }
            *i += 1;
            let d = *d;
            bytes += len;
            out.push(row);
            self.emitted += 1;
            if self.seen.insert(m) {
                if self.seen.len() >= GRAPH_VISIT_CAP {
                    // The cap ends the traversal (rows of this page stay valid).
                    self.truncated = true;
                    self.queue.clear();
                    self.cur = None;
                    break;
                }
                if d < self.max_depth {
                    self.queue.push_back((m, d + 1));
                }
            }
        }
        Ok(out)
    }
}

fn edge_kind_wire(k: EdgeKind) -> EdgeKindWire {
    k.into()
}

/// Ancestor node keys of a package in the targets view, top-down (`r:<repo>` first for external repositories).
fn reveal_keys(snap: &Snapshot, repo: &str, pkg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let prefix = if repo.is_empty() { String::new() } else { format!("@@{repo}//") };
    if !repo.is_empty() {
        out.push(format!("r:{repo}"));
    }
    let parts: Vec<&str> = pkg.split('/').filter(|s| !s.is_empty()).collect();
    for i in 1..parts.len() {
        let d = parts.get(..i).unwrap_or_default().join("/");
        let is_pkg = snap.package(repo, &d).is_some();
        if repo.is_empty() && !is_pkg && matches!(snap.dir_state(&d), DirState::Missing) {
            continue;
        }
        out.push(format!("{}:{prefix}{d}", if is_pkg { "p" } else { "d" }));
    }
    out.push(format!("p:{prefix}{pkg}"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_read_method_is_registered_and_not_ready_without_a_snapshot() {
        let state = Arc::new(DaemonState::new(Default::default(), "/w".into(), "/s".into(), None, false));
        let q = Arc::new(QueryContext::new(state));
        let mut t = HandlerTable::new();
        register(&mut t, q.clone());
        for m in READ_METHODS {
            assert!(t.contains(m), "{m}");
        }
        assert_eq!(t.names().len(), READ_METHODS.len());
        let e = q.snapshot().unwrap_err();
        assert_eq!(e.code, ErrorCode::NotReady);
        assert_eq!(e.retry_ms, Some(500));
        assert!(e.msg.contains("Starting"), "{}", e.msg);
    }

    /// A synthetic graph: 0 → 1..=300, every i in 1..=300 → 301..=310 (diamonds), 301 → 0 (a cycle).
    fn diamond(n: TargetId) -> Vec<(TargetId, EdgeKind)> {
        match n.0 {
            0 => (1..=300).map(|i| (TargetId(i), EdgeKind::Compile)).collect(),
            1..=300 => (301..=310).map(|i| (TargetId(i), EdgeKind::Runtime)).collect(),
            301 => vec![(TargetId(0), EdgeKind::Data)],
            _ => Vec::new(),
        }
    }

    fn lab(n: TargetId) -> String {
        format!("//p:t{}", n.0)
    }

    /// The eager BFS of the first implementation (reference for the lazy cursor).
    fn eager(
        start: TargetId,
        depth: u8,
        cap: usize,
        edges: impl Fn(TargetId) -> Vec<(TargetId, EdgeKind)>,
    ) -> (Vec<EdgeRowWire>, bool) {
        let mut rows = Vec::new();
        let mut seen = HashSet::from([start]);
        let mut frontier = vec![start];
        for d in 1..=depth {
            let mut next = Vec::new();
            for &n in &frontier {
                for (m, k) in edges(n) {
                    rows.push(EdgeRowWire { from: lab(n), to: lab(m), depth: d, kind: edge_kind_wire(k) });
                    if seen.insert(m) {
                        next.push(m);
                        if seen.len() >= cap {
                            return (rows, true);
                        }
                    }
                }
            }
            frontier = next;
        }
        (rows, false)
    }

    fn drain(
        cur: &mut GraphCursor,
        limit: usize,
        budget: usize,
        edges: impl Fn(TargetId) -> Vec<(TargetId, EdgeKind)>,
    ) -> (Vec<EdgeRowWire>, usize) {
        let mut all = Vec::new();
        let mut pages = 0;
        while !cur.is_done() {
            let page = cur.next_page(limit, budget, |n, _, _| Ok(edges(n)), lab).unwrap();
            assert!(!page.is_empty() || cur.is_done(), "a page makes progress");
            assert!(page.len() <= limit);
            let bytes: usize = page.iter().map(wire_len).sum();
            assert!(page.len() == 1 || bytes <= budget, "{bytes} > {budget}");
            all.extend(page);
            pages += 1;
        }
        (all, pages)
    }

    #[test]
    fn graph_cursor_pages_lazily_and_equals_the_full_bfs() {
        for depth in 1..=3u8 {
            let (want, trunc) = eager(TargetId(0), depth, GRAPH_VISIT_CAP, diamond);
            assert!(!trunc);
            for (limit, budget) in [(7, 1 << 20), (500, 1 << 20), (2000, 700), (3, 10)] {
                let mut cur = GraphCursor::new(TargetId(0), Direction::Deps, EdgeMask::ALL, depth);
                let (got, pages) = drain(&mut cur, limit, budget, diamond);
                assert_eq!(got, want, "depth {depth} limit {limit} budget {budget}");
                assert_eq!(cur.emitted as usize, want.len());
                assert!(!cur.truncated);
                assert!(pages >= want.len().div_ceil(limit));
            }
        }
        // The first page of a hub expands one node only (no whole-graph BFS before answering).
        let mut cur = GraphCursor::new(TargetId(0), Direction::Deps, EdgeMask::ALL, 3);
        let mut expanded = 0;
        let page = cur
            .next_page(
                5,
                1 << 20,
                |n, _, _| {
                    expanded += 1;
                    Ok(diamond(n))
                },
                lab,
            )
            .unwrap();
        assert_eq!(page.len(), 5);
        assert_eq!(expanded, 1);
    }

    #[test]
    fn graph_cursor_visit_cap_truncates_like_the_full_bfs() {
        let hub = |n: TargetId| -> Vec<(TargetId, EdgeKind)> {
            if n.0 == 0 { (1..=150_000).map(|i| (TargetId(i), EdgeKind::Compile)).collect() } else { Vec::new() }
        };
        let (want, trunc) = eager(TargetId(0), 2, GRAPH_VISIT_CAP, hub);
        assert!(trunc);
        let mut cur = GraphCursor::new(TargetId(0), Direction::Rdeps, EdgeMask::ALL, 2);
        let (got, _) = drain(&mut cur, 2000, 1 << 20, hub);
        assert_eq!(got.len(), want.len());
        assert_eq!(got.len(), GRAPH_VISIT_CAP - 1);
        assert!(cur.truncated);
        assert!(cur.is_done());
    }

    #[test]
    fn fit_page_shrinks_until_the_items_fit() {
        let items: Vec<String> = (0..500).map(|i| format!("{i:0>200}")).collect();
        let mut calls = Vec::new();
        let page = fit_page(
            500,
            16 * 1024,
            |n| {
                calls.push(n);
                Ok(items.get(..n).unwrap_or_default().to_vec())
            },
            |v| v.as_slice(),
        )
        .unwrap();
        let size: usize = page.iter().map(wire_len).sum();
        assert!(size <= 16 * 1024, "{size}");
        assert!(page.len() >= 60, "{}", page.len());
        assert!(calls.len() <= 3, "{calls:?}");
        // One item larger than the budget is still returned (progress).
        let one = fit_page(10, 10, |n| Ok(items.get(..n).unwrap_or_default().to_vec()), |v| v.as_slice()).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(page_budget(16 * 1024), 15 * 1024);
    }

    #[test]
    fn owners_are_trimmed_to_the_reply_budget() {
        let brief = |i: usize| TargetBriefWire {
            label: format!("//some/long/package/path:target_{i:0>40}"),
            kind: "java_library".into(),
            flags: 0,
            build_file: Some("some/long/package/path/BUILD.bazel".into()),
            line: Some(3),
        };
        let mut out: Vec<OwnersWire> = (0..32)
            .map(|p| OwnersWire {
                path: format!("some/long/package/path/F{p}.java"),
                direct: (0..20).map(brief).collect(),
                executables: (0..5).map(brief).collect(),
                in_scope: false,
                analysed: false,
            })
            .collect();
        let budget = page_budget(16 * 1024);
        fit_owners(&mut out, budget);
        assert!(out.iter().map(wire_len).sum::<usize>() <= budget);
        assert_eq!(out.len(), 32, "every path keeps its entry");
        assert!(out.iter().all(|o| !o.direct.is_empty()), "owners are dropped evenly, executables first");
        let mut small = vec![OwnersWire { path: "a".into(), direct: vec![brief(1)], ..Default::default() }];
        fit_owners(&mut small, budget);
        assert_eq!(small[0].direct.len(), 1, "a reply that fits is unchanged");
    }

    #[test]
    fn labels_to_packages() {
        assert_eq!(pkg_of_label("//a/b:c"), Some((String::new(), "a/b".into())));
        assert_eq!(pkg_of_label("//a/b"), Some((String::new(), "a/b".into())));
        assert_eq!(pkg_of_label("@@r+//p:q"), Some(("r+".into(), "p".into())));
        assert_eq!(pkg_of_label("@r//:q"), Some(("r".into(), String::new())));
        assert_eq!(pkg_of_label(":x"), None);
        assert_eq!(touch_key("", "a"), "a");
        assert_eq!(touch_key("r", "a"), "@@r//a");
    }
}
