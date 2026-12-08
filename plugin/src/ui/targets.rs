//! `Views` (tree) and `Details` for the `targets` view (docs/DESIGN.md §4.6; 13b; v3: docs/DESIGN-v3-daemon.md §6.6,
//! WP26).
//!
//! The tree is one flat list, parents first (≤ 20 000 items): `d:<dir>` (a directory that only contains packages),
//! `p:<pkg>` (a package, label `//pkg`), `tt:<label>` / `tb:<label>` / `tl:<label>` (test / binary / other rule), and
//! in daemon mode `r:<repo>` (an external repository) and `m:<pkg>#<cursor>` ("more…", the next targets of a big
//! package). Lazy: only expanded nodes are fetched, through `IndexQuery::tree_children` in fallback mode and
//! `tree.children` pages over RPC in daemon mode (≤ 500 items per page, "more…" nodes for the rest), so a render
//! costs O(visible). Fetched pages are cached per root until the index changes (daemon: the reply generation `g`;
//! fallback: the sync status and target count). `Expand(key)` adds the key to the root's expanded set and refreshes
//! the view; expanding "more…" shows the next page in its place. The filter cycles All → Runnable → Testable; daemon
//! mode adds "Project scope only" (default on when the index holds more than `largeRepoTargets` targets).
//!
//! Each render in daemon mode is a Command-class call (≤ 1 s of IPC wait in total, §6.0): the requests of every
//! missing page are pipelined, and a page that does not arrive in time renders a "Loading…" row; the root's tick
//! collects it ([`on_tick`]) and refreshes the view.
//!
//! Details (`detail = true`): "Info" (fallback index / `target.info`) and "BUILD" (text) for targets, plus "Query"
//! (a `ProcessLog` the IDE runs with `--noblock_for_lock`, exit 9 in < 0.1 s when another command holds the lock,
//! U-23) and "Deps" (fallback: a `ProcessLog` query; daemon: the direct dependencies from `graph.edges`). While a
//! fallback sync or build of the root runs the process tabs say "Bazel is busy …" instead.

use std::collections::{BTreeMap, BTreeSet};

use crate::daemon::Client;
use crate::daemon::backend::with_index;
use crate::daemon::client::Core;
use crate::daemon::conn::{IpcBudget, meter};
use crate::run;
use crate::run::launch::remote::{self, Inflight, Polled};
use crate::state::Gleisdreieck;
use gd_index::{
    DirState, IndexQuery, KindFilter, Lookup, NodeKey, Page, PageReq, SearchFilter, TargetSummary, TreeFilter,
    TreeKind, TreeNode,
};
use gd_proto::CallClass;
use gd_proto::methods as m;
use openidea_plugin::details::{Pane, ProcessLog, Tab};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Viewport};
use openidea_plugin::{Error, Invocation, host};

/// The view id.
pub const VIEW: &str = "targets";
/// Host limit of tree items per view.
pub const MAX_ITEMS: usize = 20_000;
/// Items of one `tree.children` page (§4.9).
pub const PAGE_LIMIT: u32 = 500;
/// Most cached tree items per root (§6.7 "Tree pages (expanded nodes only) ≤ 20 000 items").
pub const MAX_CACHED_ITEMS: usize = 20_000;
/// Most source files listed in the Info tab.
const MAX_SRCS: usize = 50;
/// Most dependency rows listed in the daemon's Deps tab.
const MAX_DEPS: u32 = 500;
/// Largest BUILD file read for the BUILD tab.
const MAX_BUILD_BYTES: usize = 1 << 20;
/// Rounds of "fetch the missing expanded nodes" per render (each round reaches one tree level deeper).
const MAX_ROUNDS: usize = 32;
/// Message of the process tabs while a job runs (§4.6).
pub const BUSY_MESSAGE: &str = "Bazel is busy (sync/build running) — try again when it finishes";
/// Key of the fallback view's "Large repository" row (§7.1; activate = open the project view).
pub const LARGE_KEY: &str = "large:";
/// Row shown for an expanded node whose page has not arrived yet (§6.6).
pub const LOADING: &str = "Loading…";

/// Which targets the tree shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, PartialOrd, Ord)]
pub enum Filter {
    /// Every rule.
    #[default]
    All,
    /// Binaries and tests.
    Runnable,
    /// Tests only.
    Testable,
}

impl Filter {
    /// The next filter of the toolbar cycle.
    pub fn next(self) -> Self {
        match self {
            Filter::All => Filter::Runnable,
            Filter::Runnable => Filter::Testable,
            Filter::Testable => Filter::All,
        }
    }

    /// Status-line name.
    pub fn name(self) -> &'static str {
        match self {
            Filter::All => "all",
            Filter::Runnable => "runnable",
            Filter::Testable => "testable",
        }
    }

    /// The index kind filter.
    pub fn kind(self) -> KindFilter {
        match self {
            Filter::All => KindFilter::Any,
            Filter::Runnable => KindFilter::Runnable,
            Filter::Testable => KindFilter::Test,
        }
    }
}

/// The loaded children of one node: its pages in order and the cursor of the next one.
#[derive(Debug, Clone, Default)]
struct Children {
    pages: Vec<Vec<TreeNode>>,
    /// Cursor of the next page (`None` = all loaded).
    next: Option<String>,
    /// Rule class per target label (fallback index / `package.targets` of a package's first page).
    kinds: BTreeMap<String, String>,
}

impl Children {
    fn items(&self) -> usize {
        self.pages.iter().map(Vec::len).sum()
    }
}

/// A missing page: the node and the cursor (`None` = first page).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Need {
    node: String,
    cursor: Option<String>,
}

/// A page request in flight (daemon mode): `tree.children` and, for a package's first page, `package.targets`.
#[derive(Debug, Clone)]
struct Pending {
    need: Need,
    tree: Inflight,
    kinds: Option<Inflight>,
    client: Client,
}

/// What the cached pages were computed on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    /// Daemon: the index generation (`g`); fallback: a fingerprint of the sync status and target count.
    stamp: u64,
    daemon: bool,
    filter: Filter,
    scope_only: bool,
}

/// Cached pages of one root (expanded nodes only).
#[derive(Debug, Clone, Default)]
struct PageCache {
    key: Option<CacheKey>,
    nodes: BTreeMap<String, Children>,
    /// Pages that could not be fetched (`Unavailable`): the reason, shown in place of the children.
    failed: BTreeMap<String, String>,
    pending: Vec<Pending>,
    /// A page came back busy / not ready / gone (or could not be sent): the next tick asks for a new render.
    retry: bool,
    /// Targets passing the filter (fallback: counted once per key).
    count: Option<u64>,
}

impl PageCache {
    fn items(&self) -> usize {
        self.nodes.values().map(Children::items).sum()
    }

    fn clear(&mut self) {
        for x in std::mem::take(&mut self.pending) {
            abandon(&x);
        }
        self.nodes.clear();
        self.failed.clear();
        self.retry = false;
        self.count = None;
    }

    fn reset_to(&mut self, key: CacheKey) {
        if self.key.as_ref() != Some(&key) {
            self.clear();
            self.key = Some(key);
        }
    }
}

fn abandon(x: &Pending) {
    if let Ok(mut core) = x.client.0.try_borrow_mut() {
        x.tree.abandon(&mut core);
        if let Some(k) = &x.kinds {
            k.abandon(&mut core);
        }
    }
}

/// Expanded keys, filter and cached pages of one root's view.
#[derive(Debug, Clone, Default)]
pub struct RootTree {
    /// Expanded `d:`/`p:`/`r:`/`m:`/`+:` keys.
    pub expanded: BTreeSet<String>,
    /// Current filter.
    pub filter: Filter,
    /// "Project scope only" (daemon mode); `None` = the default (on when the index is larger than
    /// `largeRepoTargets`).
    pub scope_only: Option<bool>,
    cache: PageCache,
}

impl RootTree {
    /// Whether a page request is in flight.
    pub fn loading(&self) -> bool {
        !self.cache.pending.is_empty()
    }

    /// Cached tree items (≤ [`MAX_CACHED_ITEMS`]).
    pub fn cached_items(&self) -> usize {
        self.cache.items()
    }
}

/// Expanded keys, filter (All|Runnable|Testable), per view (one per root: each window shows its own project).
#[derive(Debug, Clone, Default)]
pub struct TreeState {
    roots: BTreeMap<String, RootTree>,
}

impl TreeState {
    /// The state of `root`.
    pub fn get(&self, root: &str) -> Option<&RootTree> {
        self.roots.get(root)
    }

    fn get_mut(&mut self, root: &str) -> &mut RootTree {
        self.roots.entry(root.to_string()).or_default()
    }

    fn take(&mut self, root: &str) -> RootTree {
        self.roots.remove(root).unwrap_or_default()
    }

    fn put(&mut self, root: &str, t: RootTree) {
        self.roots.insert(root.to_string(), t);
    }

    /// Forgets a root (project closed); requests in flight are given up.
    pub fn forget(&mut self, root: &str) {
        if let Some(mut t) = self.roots.remove(root) {
            t.cache.clear();
        }
    }
}

/// The item key of a target.
pub fn target_key(t: &TargetSummary) -> String {
    let k = if t.is_test {
        "tt"
    } else if t.is_executable {
        "tb"
    } else {
        "tl"
    };
    format!("{k}:{}", t.label)
}

/// "1,234" (thousands separators).
pub fn thousands(n: usize) -> String {
    let d = n.to_string();
    let mut s = String::with_capacity(d.len() + d.len() / 3);
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    s
}

/// "just now" / "5 min ago" / "3 h ago" / "2 d ago".
pub fn age(now: u64, at: u64) -> String {
    let s = now.saturating_sub(at) / 1000;
    match s {
        0..60 => "just now".to_string(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86_400),
    }
}

// ------------------------------------------------------------------------------------------------ tree building

/// The continuation node of `node` after `pages` loaded pages.
fn continuation_key(node: &str, pages: usize) -> String {
    format!("+:{node}#{pages}")
}

/// Expanded nodes (reachable from the top level) whose next page is needed, in tree order.
fn missing(st: &RootTree) -> Vec<Need> {
    let mut out = Vec::new();
    let mut stack: Vec<String> = vec![String::new()];
    let mut seen = 0usize;
    while let Some(node) = stack.pop() {
        seen += 1;
        if seen > MAX_ITEMS {
            break;
        }
        if st.cache.failed.contains_key(&node) {
            continue;
        }
        let Some(ch) = st.cache.nodes.get(&node) else {
            out.push(Need { node, cursor: None });
            continue;
        };
        let mut kids: Vec<String> = Vec::new();
        for n in ch.pages.iter().flatten() {
            if n.expandable && st.expanded.contains(&n.key.0) {
                kids.push(n.key.0.clone());
            }
        }
        if let Some(next) = &ch.next
            && st.expanded.contains(&continuation_key(&node, ch.pages.len()))
        {
            out.push(Need { node: node.clone(), cursor: Some(next.clone()) });
        }
        stack.extend(kids.into_iter().rev());
    }
    out
}

/// Stores a fetched page of `need`.
fn store(st: &mut RootTree, need: &Need, page: Page<TreeNode>, kinds: BTreeMap<String, String>) {
    if page.restarted && need.cursor.is_some() {
        // The pinned snapshot expired: start the node over.
        st.cache.nodes.remove(&need.node);
        return;
    }
    let ch = st.cache.nodes.entry(need.node.clone()).or_default();
    if need.cursor.is_none() {
        *ch = Children::default();
    }
    ch.pages.push(page.items);
    ch.next = page.next;
    ch.kinds.extend(kinds);
}

/// Drops cached children of nodes that are no longer expanded once the cache is over its cap (§6.7); the pages of
/// expanded nodes stay (the fill loops stop fetching at the cap, and the view shows at most [`MAX_ITEMS`] anyway).
fn prune(st: &mut RootTree) {
    if st.cache.items() <= MAX_CACHED_ITEMS {
        return;
    }
    let keep: BTreeSet<String> = std::iter::once(String::new()).chain(st.expanded.iter().cloned()).collect();
    st.cache.nodes.retain(|k, _| keep.contains(k));
}

/// The cache holds as many items as the view can show: no further fetching.
fn full(st: &RootTree) -> bool {
    st.cache.items() >= MAX_CACHED_ITEMS
}

/// The tree items of the cached pages (parents first) and whether a row says "Loading…".
fn build_items(st: &RootTree) -> (Vec<TreeItem>, bool) {
    let mut out: Vec<TreeItem> = Vec::new();
    let mut loading = false;
    emit(st, "", None, &mut out, &mut loading, 0);
    out.truncate(MAX_ITEMS);
    (out, loading)
}

/// Emits the children of `node` with `parent` as their parent key (inline "more…" pages keep the package's key).
fn emit(st: &RootTree, node: &str, parent: Option<&str>, out: &mut Vec<TreeItem>, loading: &mut bool, depth: usize) {
    if out.len() >= MAX_ITEMS || depth > 256 {
        return;
    }
    let with_parent = |item: TreeItem| match parent {
        Some(pk) => item.parent(pk),
        None => item,
    };
    if let Some(msg) = st.cache.failed.get(node) {
        out.push(with_parent(TreeItem::new(&format!("!:{node}"), msg).icon("warning")));
        return;
    }
    let Some(ch) = st.cache.nodes.get(node) else {
        *loading = true;
        out.push(with_parent(TreeItem::new(&format!("…:{node}"), LOADING)));
        return;
    };
    for n in ch.pages.iter().flatten() {
        if out.len() >= MAX_ITEMS {
            return;
        }
        let key = n.key.0.as_str();
        let open = n.expandable && st.expanded.contains(key);
        if n.kind == TreeKind::More && open {
            // "more…" expanded: its page takes its place under the same parent.
            emit(st, key, parent, out, loading, depth + 1);
            continue;
        }
        out.push(with_parent(item_of(n, open, &ch.kinds)));
        if open {
            emit(st, key, Some(key), out, loading, depth + 1);
        }
    }
    if ch.next.is_some() && out.len() < MAX_ITEMS {
        let ck = continuation_key(node, ch.pages.len());
        if st.expanded.contains(&ck) {
            *loading = true;
            out.push(with_parent(TreeItem::new(&format!("…:{ck}"), LOADING)));
        } else {
            out.push(with_parent(TreeItem::new(&ck, "more…").expandable(false)));
        }
    }
}

/// The view item of one node (v2.1 icons and details).
fn item_of(n: &TreeNode, open: bool, kinds: &BTreeMap<String, String>) -> TreeItem {
    let key = n.key.0.as_str();
    match n.kind {
        TreeKind::Package => {
            let path = key.strip_prefix("p:").unwrap_or(key);
            let item = TreeItem::new(key, &n.label).icon("icons/package.svg").expandable(open);
            if path.is_empty() || path.ends_with("//") {
                item.detail(&n.count.unwrap_or(0).to_string())
            } else if path.contains("//") {
                item.detail(path)
            } else {
                item.detail(&format!("//{path}"))
            }
        }
        TreeKind::Dir => TreeItem::new(key, &n.label).icon("folder").expandable(open),
        TreeKind::Repo => TreeItem::new(key, &n.label).icon("folder").detail("external repository").expandable(open),
        TreeKind::More => TreeItem::new(key, &n.label).expandable(open),
        TreeKind::Test | TreeKind::Binary | TreeKind::Other => {
            let label = key.split_once(':').map_or(key, |(_, l)| l);
            let (icon, word) = match n.kind {
                TreeKind::Test => ("icons/test.svg", "test"),
                TreeKind::Binary => ("run", "binary"),
                _ => ("icons/build.svg", "rule"),
            };
            let detail = kinds.get(label).map_or(word, String::as_str);
            TreeItem::new(key, &n.label).icon(icon).detail(detail)
        }
    }
}

// ------------------------------------------------------------------------------------------------ fetching

/// Fallback mode: fills the missing pages from the in-memory index (always `Ready`).
fn fill_local(st: &mut RootTree, q: &mut dyn IndexQuery, filter: &TreeFilter) {
    for _ in 0..MAX_ROUNDS {
        prune(st);
        let needs = missing(st);
        if needs.is_empty() || full(st) {
            return;
        }
        for need in needs {
            // The fallback index answers a node at once; no page limit below the view cap.
            let req = PageReq { cursor: need.cursor.clone(), limit: u32::try_from(MAX_ITEMS).unwrap_or(u32::MAX) };
            match q.tree_children(&NodeKey(need.node.clone()), filter, &req) {
                Lookup::Ready(page) => {
                    let mut kinds = BTreeMap::new();
                    for n in &page.items {
                        if matches!(n.kind, TreeKind::Test | TreeKind::Binary | TreeKind::Other)
                            && let Some((_, label)) = n.key.0.split_once(':')
                            && let Some(Some(t)) = q.get(label).ready()
                        {
                            kinds.insert(label.to_string(), t.kind);
                        }
                    }
                    store(st, &need, page, kinds);
                }
                Lookup::Pending => {
                    st.cache.failed.insert(need.node, LOADING.to_string());
                }
                Lookup::Unavailable(why) => {
                    st.cache.failed.insert(need.node, why);
                }
            }
        }
    }
}

/// The `package.targets` package of a `p:` node (`""` = the root package).
fn package_of(node: &str) -> Option<&str> {
    node.strip_prefix("p:")
}

/// Daemon mode: pipelines the requests of every missing page and waits for them within `budget_ms` in total; pages
/// that do not arrive stay in flight for the tick.
fn fill_remote(st: &mut RootTree, c: &Client, root: &str, filter: &TreeFilter, budget_ms: u32) {
    let mut spent_us = 0u64;
    let mut tried: BTreeSet<Need> = st.cache.pending.iter().map(|x| x.need.clone()).collect();
    for _ in 0..MAX_ROUNDS {
        let left = budget_ms.saturating_sub(u32::try_from(spent_us / 1000).unwrap_or(u32::MAX));
        prune(st);
        let needs: Vec<Need> = missing(st).into_iter().filter(|n| !tried.contains(n)).collect();
        if needs.is_empty() || full(st) {
            break;
        }
        let sent = c.with(|core| send_pages(core, root, filter, &needs));
        let sent = match sent {
            Ok(v) => v,
            // Credit or queue full: "Loading…" now, asked again by the render the next tick asks for.
            Err(e) if crate::daemon::client::is_transient(&e) => {
                st.cache.retry = true;
                break;
            }
            Err(e) => {
                for n in needs {
                    st.cache.failed.insert(n.node, format!("Cannot list: {e}"));
                }
                break;
            }
        };
        tried.extend(sent.iter().map(|(n, ..)| n.clone()));
        let ids: Vec<u64> =
            sent.iter().flat_map(|(_, t, k)| std::iter::once(t.id).chain(k.as_ref().map(|k| k.id))).collect();
        let (_, spent) = c.with(|core| remote::gather(core, &ids, left));
        spent_us += spent;
        for (need, tree, kinds) in sent {
            st.cache.pending.push(Pending { need, tree, kinds, client: c.clone() });
        }
        let arrived = collect_pending(st);
        if arrived == 0 || left == 0 {
            break;
        }
    }
}

/// Sends `tree.children` (and, for a package's first page, `package.targets` for the rule classes) of each need.
fn send_pages(
    core: &mut Core,
    root: &str,
    filter: &TreeFilter,
    needs: &[Need],
) -> Result<Vec<(Need, Inflight, Option<Inflight>)>, crate::daemon::client::CallError> {
    let mut out = Vec::new();
    let mut b = IpcBudget::none();
    for need in needs {
        let params = m::TreeChildrenParams {
            root: root.to_string(),
            node: need.node.clone(),
            filter: filter.clone().into(),
            page: gd_proto::PageReq { cursor: need.cursor.clone(), limit: PAGE_LIMIT },
        };
        let tree = match Inflight::send::<m::TreeChildren>(core, &params, &mut b) {
            Ok(t) => t,
            Err(e) if out.is_empty() => return Err(e),
            Err(_) => break, // queue full: the rest is asked by the next render
        };
        let kinds = match (package_of(&need.node), &need.cursor) {
            (Some(pkg), None) => Inflight::send::<m::PackageTargets>(
                core,
                &m::PackageTargetsParams {
                    pkg: pkg.to_string(),
                    filter: gd_proto::KindFilterWire::Any,
                    page: gd_proto::PageReq { cursor: None, limit: PAGE_LIMIT },
                },
                &mut b,
            )
            .ok(),
            _ => None,
        };
        out.push((need.clone(), tree, kinds));
    }
    Ok(out)
}

/// Claims every in-flight page that arrived; returns how many did.
fn collect_pending(st: &mut RootTree) -> usize {
    let mut arrived = 0;
    for x in std::mem::take(&mut st.cache.pending) {
        let Ok(mut core) = x.client.0.try_borrow_mut() else {
            st.cache.pending.push(x);
            continue;
        };
        match x.tree.poll::<m::TreeChildren>(&mut core) {
            Polled::Waiting => {
                drop(core);
                st.cache.pending.push(x);
            }
            Polled::Gone => {
                if let Some(k) = &x.kinds {
                    k.abandon(&mut core);
                }
                // Asked again by the next render (the tick refreshes the view).
                st.cache.retry = true;
                arrived += 1;
            }
            Polled::Done(r) => {
                // The rule classes are optional: whatever arrived with the page (else the kind words).
                let kinds: BTreeMap<String, String> =
                    match x.kinds.as_ref().map(|k| k.poll::<m::PackageTargets>(&mut core)) {
                        Some(Polled::Done(Ok(p))) => p.items.into_iter().map(|b| (b.label, b.kind)).collect(),
                        Some(Polled::Waiting) => {
                            if let Some(k) = &x.kinds {
                                k.abandon(&mut core);
                            }
                            BTreeMap::new()
                        }
                        _ => BTreeMap::new(),
                    };
                drop(core);
                arrived += 1;
                match r {
                    Ok(page) => store(st, &x.need, page.into(), kinds),
                    Err(e) if crate::daemon::client::is_transient(&e) => {
                        // Busy / not ready: asked again by the next render (the tick refreshes the view).
                        st.cache.retry = true;
                    }
                    Err(e) => {
                        st.cache.failed.insert(x.need.node.clone(), format!("Cannot list: {e}"));
                    }
                }
            }
        }
    }
    arrived
}

/// Root tick (called from `run::launch::poll_live`): claims pages that arrived after their render and refreshes the
/// view. No waiting (the daemon pump of the same tick already read). Returns whether pages are still in flight.
pub fn on_tick(p: &mut Gleisdreieck, root: &str) -> bool {
    let Some(st) = p.ui.roots.get_mut(root) else { return false };
    let retry = std::mem::take(&mut st.cache.retry);
    if st.cache.pending.is_empty() {
        if retry {
            host::refresh_view(VIEW);
        }
        return false;
    }
    let _m = meter::enter("view_tick");
    if let Some(c) = st.cache.pending.first().map(|x| x.client.clone())
        && let Ok(mut core) = c.0.try_borrow_mut()
    {
        remote::collect_now(&mut core);
    }
    let arrived = collect_pending(st);
    // The render this refresh asks for fetches whatever is still missing.
    st.cache.retry = false;
    if arrived > 0 || retry {
        host::refresh_view(VIEW);
    }
    !st.cache.pending.is_empty()
}

// ------------------------------------------------------------------------------------------------ render

fn toolbar(view: View, filter: Filter, can_collapse: bool, scope: Option<bool>) -> View {
    let view = view
        .button(Button::new("sync", "Sync").icon("refresh"))
        .button(Button::new("sync-build", "Build and Sync").icon("run"))
        .button(Button::new("filter", &format!("Filter: {}", filter.name())).icon("filter"));
    let view = match scope {
        Some(on) => view
            .button(Button::new("scope", if on { "Scope: project view" } else { "Scope: all targets" }).icon("filter")),
        None => view,
    };
    view.button(Button::new("collapse", "Collapse All").icon("collapse-all").enabled(can_collapse))
        .button(Button::new("open-pv", "Open Project View").icon("file"))
}

pub fn render(p: &mut Gleisdreieck, view: &str, viewport: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> {
    let _ = viewport;
    crate::events::adopt_invoking(p, ctx);
    if view != VIEW {
        return Err(Error::NotFound(format!("view {view}")));
    }
    let Some(root) = run::ctx_root(ctx) else { return Ok(View::message("Open a Bazel project to see its targets.")) };
    let mut st = p.ui.take(&root);
    let daemon = remote::is_daemon(p, &root);
    let v = if daemon { render_daemon(p, &root, &mut st) } else { render_local(p, &root, &mut st) };
    // Pages left in flight or to ask again are handled by the root's tick, which may be idle: arm it (§6.6 "the tick
    // refreshes the view").
    let wants_tick = daemon && (st.loading() || st.cache.retry);
    p.ui.put(&root, st);
    if wants_tick {
        crate::daemon::want_tick(p, &root, ctx, crate::daemon::TICK_FAST_MS);
    }
    Ok(v)
}

/// The fallback (in-IDE engine) view: v2.1 output.
fn render_local(p: &Gleisdreieck, root: &str, st: &mut RootTree) -> View {
    // The only direct engine read of the view: sync status (and a fingerprint of the index for the page cache).
    let Some((status, too_large, fingerprint, synced_any)) = p.engine.project(root).map(|ps| {
        // `.index` is read only for its size here (the fingerprint); every other read goes through the seam.
        let n = ps.index.targets.len();
        (ps.status.clone(), ps.too_large, gd_core::fnv1a64(format!("{:?}|{n}", ps.status).as_bytes()), n > 0)
    }) else {
        return toolbar(View::message("Not synced: run Bazel: Sync Project."), st.filter, false, None)
            .status("Not synced");
    };
    let _m = meter::enter("view");
    st.cache.reset_to(CacheKey { stamp: fingerprint, daemon: false, filter: st.filter, scope_only: false });
    let filter = TreeFilter { kind: st.filter.kind(), scope_only: false };
    let count = with_index(p, root, CallClass::Command, |q| {
        fill_local(st, q, &filter);
        if st.cache.count.is_none() {
            let f = SearchFilter { kind: st.filter.kind(), repo: Some(String::new()), in_scope_only: false };
            st.cache.count = q.search("", &f, &PageReq::first(1)).ready().and_then(|pg| pg.total);
        }
        st.cache.count.unwrap_or(0)
    });
    let (mut items, _) = build_items(st);
    let syncing = matches!(status, gd_engine::SyncStatus::Syncing);
    let status = match &status {
        gd_engine::SyncStatus::Syncing => "Syncing…".to_string(),
        gd_engine::SyncStatus::NeverSynced if !synced_any && too_large.is_none() => "Not synced".to_string(),
        s => format!(
            "{} targets · {} · filter: {}",
            thousands(usize::try_from(count).unwrap_or(usize::MAX)),
            local_when(s, too_large.as_ref(), run::now_ms()),
            st.filter.name()
        ),
    };
    let busy = p.engine.busy(root) && !syncing;
    let status = if busy { format!("{status} · Bazel busy") } else { status };
    // §7.1: a root whose last sync stopped at an in-IDE guard shows one "Large repository" row (activate = open the
    // project view) above the targets it kept.
    if too_large.is_some() && !syncing {
        items.insert(0, TreeItem::new(LARGE_KEY, gd_engine::TooLarge::ROW).icon("warning"));
        items.truncate(MAX_ITEMS);
    }
    let body = if items.is_empty() {
        let msg = if synced_any { "No targets to show." } else { "No targets yet: run Bazel: Sync Project." };
        Body::Message(msg.to_string())
    } else {
        Body::Tree(items)
    };
    toolbar(View::new(body), st.filter, !st.expanded.is_empty(), None).status(&status)
}

/// The sync part of the fallback view's status line. A `TooLarge` marker (§7.1) is named next to the sync state rather
/// than replacing it, so a later failure (say a partial sync) stays visible; the failure that set the marker reads
/// "too large for in-IDE mode" once.
pub fn local_when(status: &gd_engine::SyncStatus, too_large: Option<&gd_engine::TooLarge>, now: u64) -> String {
    const TOO_LARGE: &str = "too large for in-IDE mode";
    let when = match status {
        gd_engine::SyncStatus::Synced { at_ms, .. } => format!("synced {}", age(now, *at_ms)),
        gd_engine::SyncStatus::OutOfDate => "out of date".to_string(),
        gd_engine::SyncStatus::Failed(msg) if too_large.is_some_and(|t| *msg == t.reason()) => {
            return TOO_LARGE.to_string();
        }
        gd_engine::SyncStatus::Failed(_) => "sync failed".to_string(),
        gd_engine::SyncStatus::Syncing => "syncing".to_string(),
        gd_engine::SyncStatus::NeverSynced => "not synced".to_string(),
    };
    if too_large.is_some() { format!("{when} · {TOO_LARGE}") } else { when }
}

/// Targets in the daemon's index (`RootState.status.index.targets`).
fn indexed_targets(s: &gd_proto::RootState) -> u64 {
    let gd_proto::WorkspaceStatus { index: stats, .. } = &s.status;
    stats.targets
}

/// Whether "Project scope only" is on for a daemon root (default: on above `largeRepoTargets`).
fn scope_on(p: &Gleisdreieck, root: &str, st: &RootTree) -> bool {
    st.scope_only.unwrap_or_else(|| {
        let link = p.roots.get(root).and_then(|u| u.daemon.as_ref());
        let targets = link.and_then(|l| l.state.as_ref()).map_or(0, indexed_targets);
        let limit = link.map_or(0, |l| l.v3.large_repo_targets);
        let limit = if limit == 0 { 100_000 } else { limit };
        targets > limit
    })
}

/// The daemon-mode view (§6.6).
fn render_daemon(p: &Gleisdreieck, root: &str, st: &mut RootTree) -> View {
    let _m = meter::enter("view");
    let scope = scope_on(p, root, st);
    let state = p.roots.get(root).and_then(|u| u.daemon.as_ref()).and_then(|l| l.state.as_ref());
    let Some(c) = remote::client(p, root) else {
        let v = View::message("Connecting to gleisdreieck-daemon…");
        // While the engine decision is pending nothing failed yet (the root may still end up in-IDE).
        let status = if crate::daemon::decision_pending(p, root) {
            crate::daemon::messages::CONNECTING
        } else {
            "Bazel: daemon not connected"
        };
        return toolbar(v, st.filter, !st.expanded.is_empty(), Some(scope)).status(status);
    };
    let generation = c.with(|core| core.meta.g);
    st.cache.reset_to(CacheKey { stamp: generation, daemon: true, filter: st.filter, scope_only: scope });
    let filter = TreeFilter { kind: st.filter.kind(), scope_only: scope };
    fill_remote(st, &c, root, &filter, CallClass::Command.budget().client_wait_ms);
    // Replies of this render may carry a newer generation: the next render starts over (pages stay consistent
    // within one render because every page of a pinned cursor shares its snapshot).
    let (items, loading) = build_items(st);
    let targets = state.map_or(0, indexed_targets);
    let phase = match state.map(|s| &s.status.phase) {
        Some(gd_proto::Phase::Ready) | None => "indexed".to_string(),
        Some(_) => state.map(|s| s.status.text.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| "indexing".into()),
    };
    let mut status = format!(
        "{} targets · {phase} · filter: {}",
        thousands(usize::try_from(targets).unwrap_or(usize::MAX)),
        st.filter.name()
    );
    if scope {
        status.push_str(" · project scope");
    }
    if loading || st.loading() {
        status.push_str(" · Loading…");
    }
    let body = if items.is_empty() {
        Body::Message(if scope {
            "No targets in the project scope: widen the project view or show all targets (Scope).".to_string()
        } else {
            "No targets indexed yet.".to_string()
        })
    } else {
        Body::Tree(items)
    };
    toolbar(View::new(body), st.filter, !st.expanded.is_empty(), Some(scope)).status(&status)
}

pub fn handle(p: &mut Gleisdreieck, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
    crate::events::adopt_invoking(p, ctx);
    if view != VIEW {
        return Ok(());
    }
    let Some(root) = run::ctx_root(ctx) else { return Ok(()) };
    match event {
        ViewEvent::Expand(key) => {
            p.ui.get_mut(&root).expanded.insert(key);
            host::refresh_view(VIEW);
        }
        ViewEvent::Collapse(key) => {
            p.ui.get_mut(&root).expanded.remove(&key);
        }
        ViewEvent::Button(b) => match b.as_str() {
            "filter" => {
                let s = p.ui.get_mut(&root);
                s.filter = s.filter.next();
                host::refresh_view(VIEW);
            }
            "scope" => {
                let on = {
                    let s = p.ui.roots.get(&root).cloned().unwrap_or_default();
                    scope_on(p, &root, &s)
                };
                p.ui.get_mut(&root).scope_only = Some(!on);
                host::refresh_view(VIEW);
            }
            "collapse" => {
                let s = p.ui.get_mut(&root);
                s.expanded.clear();
                s.cache.clear();
                host::refresh_view(VIEW);
            }
            "sync" | "sync-build" => {
                crate::commands::route(p, &b, ctx, None)?;
            }
            "open-pv" => {
                crate::commands::route(p, "open-project-view", ctx, None)?;
            }
            _ => {}
        },
        ViewEvent::Activate(key) => activate(p, ctx, &root, &key)?,
        _ => {}
    }
    Ok(())
}

/// Double-click / Enter: `tt` → test, `tb` → run, `tl` → jump to the BUILD definition, `p`/`d`/`r`/`m`/`+` → toggle,
/// `large:` → open the project view.
fn activate(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, key: &str) -> Result<(), Error> {
    use run::launch::{Launch, launch};
    let (kind, rest) = key.split_once(':').unwrap_or(("", key));
    match kind {
        "tt" => launch(p, ctx, Launch::new(root, gd_runtest::argv::Mode::Test, vec![rest.to_string()])).map(|_| ()),
        "tb" => launch(p, ctx, Launch::new(root, gd_runtest::argv::Mode::Run, vec![rest.to_string()])).map(|_| ()),
        "tl" => crate::ui::commands::run_command(p, "jump-to-build", ctx, Some(rest)).map(|_| ()),
        "large" => crate::commands::route(p, "open-project-view", ctx, None).map(|_| ()),
        "p" | "d" | "r" | "m" | "+" => {
            let s = p.ui.get_mut(root);
            if !s.expanded.remove(key) {
                s.expanded.insert(key.to_string());
            }
            host::refresh_view(VIEW);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// "Show in Bazel view": expands the ancestors of the target's package and brings the view to the front. Each
/// ancestor's key (`p:` package or `d:` directory) comes from `IndexQuery::dir_state`.
pub fn reveal(p: &mut Gleisdreieck, root: &str, label: &str) {
    let _m = meter::enter("reveal");
    let label = run::norm_label(label);
    let pkg = label.strip_prefix("//").and_then(|l| l.rsplit_once(':')).map_or("", |(p, _)| p).to_string();
    let mut keys = Vec::new();
    if pkg.is_empty() {
        keys.push("p:".to_string());
    } else {
        with_index(p, root, CallClass::Command, |q| {
            let mut path = pkg.as_str();
            loop {
                let is_pkg = matches!(q.dir_state(path), Lookup::Ready(DirState::Package { .. }));
                keys.push(if is_pkg { format!("p:{path}") } else { format!("d:{path}") });
                match gd_core::paths::parent(path) {
                    Some(parent) if !parent.is_empty() => path = parent,
                    _ => break,
                }
            }
        });
    }
    p.ui.get_mut(root).expanded.extend(keys);
    let _ = host::reveal_view(VIEW);
    host::refresh_view(VIEW);
}

// ------------------------------------------------------------------------------------------------ details

pub fn detail(p: &mut Gleisdreieck, view: &str, key: &str, ctx: &Invocation) -> Result<Vec<Tab>, Error> {
    crate::events::adopt_invoking(p, ctx);
    if view != VIEW {
        return Ok(Vec::new());
    }
    let Some(root) = run::ctx_root(ctx) else { return Ok(Vec::new()) };
    let _m = meter::enter("detail");
    let (kind, rest) = key.split_once(':').unwrap_or(("", key));
    match kind {
        "tt" | "tb" | "tl" => Ok(target_tabs(p, ctx, &root, rest)),
        "p" | "d" => Ok(vec![Tab::new("info", "Info", Pane::Text(package_info(p, &root, kind == "p", rest)))]),
        _ => Ok(Vec::new()),
    }
}

/// The summary and direct dependencies of `label` (one Command-class budget for both in daemon mode).
fn target_facts(
    p: &Gleisdreieck,
    root: &str,
    label: &str,
) -> (Lookup<Option<TargetSummary>>, Lookup<Page<gd_index::EdgeRow>>) {
    with_index(p, root, CallClass::Command, |q| {
        let t = q.get(label);
        let deps = q.deps_of(label, &PageReq::first(MAX_DEPS));
        (t, deps)
    })
}

fn target_tabs(p: &Gleisdreieck, ctx: &Invocation, root: &str, label: &str) -> Vec<Tab> {
    let label = run::norm_label(label);
    let daemon = remote::is_daemon(p, root);
    let (t, deps) = target_facts(p, root, &label);
    let t = match t {
        Lookup::Ready(t) => Ok(t),
        Lookup::Pending => Err(format!("{label}\n\n{LOADING} (the daemon did not answer in time; reopen the details)")),
        Lookup::Unavailable(why) => Err(format!("{label}\n\n{why}")),
    };
    let ndeps = match &deps {
        Lookup::Ready(pg) => Some(pg.total.unwrap_or(pg.items.len() as u64)),
        _ => None,
    };
    let info = match &t {
        Ok(Some(t)) => target_info(t, ndeps),
        Ok(None) => format!("{label}\n\nNot in the last sync."),
        Err(msg) => msg.clone(),
    };
    let t = t.ok().flatten();
    let build = t
        .as_ref()
        .and_then(|t| rule_text(p, ctx, root, t))
        .unwrap_or_else(|| "BUILD definition not found.".to_string());
    let mut tabs = vec![Tab::new("info", "Info", Pane::Text(info)), Tab::new("build", "BUILD", Pane::Text(build))];
    let program = run::program_for(p, root);
    let busy = !daemon && p.engine.busy(root);
    let query = if busy {
        Pane::Message(BUSY_MESSAGE.to_string())
    } else {
        match &program {
            Ok(prog) => Pane::Log(ProcessLog::new(prog, &["--noblock_for_lock", "query", "--output=build", &label])),
            Err(e) => Pane::Message(e.clone()),
        }
    };
    let deps_pane = if daemon {
        Pane::Text(deps_text(&label, deps))
    } else if busy {
        Pane::Message(BUSY_MESSAGE.to_string())
    } else {
        match program {
            Ok(prog) => Pane::Log(ProcessLog::new(
                prog,
                &["--noblock_for_lock", "query", &format!("deps({label})"), "--output=label_kind"],
            )),
            Err(e) => Pane::Message(e),
        }
    };
    tabs.push(Tab::new("query", "Query", query));
    tabs.push(Tab::new("deps", "Deps", deps_pane));
    tabs
}

/// The daemon's Deps tab: direct dependencies from `graph.edges` (§6.6).
pub fn deps_text(label: &str, deps: Lookup<Page<gd_index::EdgeRow>>) -> String {
    match deps {
        Lookup::Ready(pg) => {
            let n = pg.total.unwrap_or(pg.items.len() as u64);
            let mut s = format!("Direct dependencies of {label} ({n}):\n\n");
            if pg.items.is_empty() {
                s.push_str("  (none)\n");
            }
            for r in &pg.items {
                let kind = match r.kind {
                    gd_index::EdgeKind::Compile => "deps",
                    gd_index::EdgeKind::Runtime => "runtime_deps",
                    gd_index::EdgeKind::Data => "data",
                    gd_index::EdgeKind::Exports => "exports",
                    gd_index::EdgeKind::Other => "other",
                };
                s.push_str(&format!("  {}  ({kind})\n", r.to));
            }
            if pg.next.is_some() || pg.truncated {
                s.push_str(&format!("  … more (first {} shown)\n", pg.items.len()));
            }
            s
        }
        Lookup::Pending => format!("{label}\n\n{LOADING} (the daemon did not answer in time; reopen the details)"),
        Lookup::Unavailable(why) => format!("{label}\n\n{why}"),
    }
}

/// The Info tab: label, kind, tags, test/main class, BUILD file, srcs (≤ 50), dependency count.
pub fn target_info(t: &TargetSummary, deps: Option<u64>) -> String {
    let mut s = format!("{}\n\nKind: {}\n", t.label, t.kind);
    let what = match (t.is_test, t.is_executable) {
        (true, _) => "test",
        (_, true) => "binary",
        _ => "library / other",
    };
    s.push_str(&format!("Type: {what}\n"));
    if !t.langs.is_empty() {
        let langs: Vec<String> = t.langs.iter().map(|l| format!("{l:?}")).collect();
        s.push_str(&format!("Languages: {}\n", langs.join(", ")));
    }
    if !t.tags.is_empty() {
        s.push_str(&format!("Tags: {}\n", t.tags.join(", ")));
    }
    if let Some(c) = &t.test_class {
        s.push_str(&format!("Test class: {c}\n"));
    }
    if let Some(c) = &t.main_class {
        s.push_str(&format!("Main class: {c}\n"));
    }
    if let Some(f) = &t.build_file {
        match t.build_line {
            Some(l) => s.push_str(&format!("BUILD file: {f}:{l}\n")),
            None => s.push_str(&format!("BUILD file: {f}\n")),
        }
    }
    match deps {
        Some(n) => s.push_str(&format!("Direct dependencies: {n}\n")),
        None => s.push_str("Direct dependencies: unknown\n"),
    }
    if !t.srcs.is_empty() {
        s.push_str(&format!("\nSources ({}):\n", t.srcs.len()));
        for src in t.srcs.iter().take(MAX_SRCS) {
            s.push_str(&format!("  {src}\n"));
        }
        if t.srcs.len() > MAX_SRCS {
            s.push_str(&format!("  … and {} more\n", t.srcs.len() - MAX_SRCS));
        }
    }
    s
}

/// "n" or "n+" of a page total (a page without a total and with a next cursor holds at least its items).
fn total_of<T>(pg: &Page<T>) -> String {
    match pg.total {
        Some(n) => n.to_string(),
        None if pg.next.is_some() => format!("{}+", pg.items.len()),
        None => pg.items.len().to_string(),
    }
}

fn package_info(p: &Gleisdreieck, root: &str, is_pkg: bool, path: &str) -> String {
    with_index(p, root, CallClass::Command, |q| {
        if is_pkg {
            let mut count = |k: KindFilter| q.package(path, &k, &PageReq::first(1)).ready().map(|pg| total_of(&pg));
            let (Some(all), Some(tests), Some(bins)) =
                (count(KindFilter::Any), count(KindFilter::Test), count(KindFilter::Executable))
            else {
                return format!("//{path}\n\n{LOADING}\n");
            };
            format!("//{path}\n\n{all} targets ({tests} tests, {bins} binaries)\n")
        } else {
            // Main-repository labels containing `//<path>/` are exactly the targets below the directory.
            let f = SearchFilter { kind: KindFilter::Any, repo: Some(String::new()), in_scope_only: false };
            match q.search(&format!("//{path}/"), &f, &PageReq::first(1)) {
                Lookup::Ready(pg) => format!("{path}/\n\n{} targets below this directory\n", total_of(&pg)),
                _ => format!("{path}/\n"),
            }
        }
    })
}

/// The rule call of the target in its BUILD file (the BUILD tab).
pub fn rule_text(p: &Gleisdreieck, ctx: &Invocation, root: &str, t: &TargetSummary) -> Option<String> {
    let rel = t.build_file.as_deref()?;
    let abs = remote::abs_in_root(p, root, rel)?;
    let project = ctx.project().or_else(|| host::project_of(&abs))?;
    let text = project.read_file(gd_core::paths::strip_root(root, &abs)?).ok()?;
    if text.len() > MAX_BUILD_BYTES {
        return None;
    }
    let parse = gd_starlark_syntax::parse(&text);
    let bt = gd_starlark_syntax::query::build_targets(&parse, &text).into_iter().find(|b| b.name == t.name())?;
    text.get(bt.call_range.as_usize()).map(str::to_string)
}

#[cfg(test)]
mod tests;
