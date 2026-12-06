//! `Views` (tree) and `Details` for the `targets` view (docs/DESIGN.md §4.6; 13b).
//!
//! The tree is one flat list, parents first (≤ 20 000 items): `d:<dir>` (a directory that only contains packages),
//! `p:<pkg>` (a package, label `//pkg`), `tt:<label>` / `tb:<label>` / `tl:<label>` (test / binary / other rule).
//! Only main-repository targets are shown (HG). Lazy: top-level nodes first; `Expand(key)` adds the key to the
//! root's expanded set and refreshes the view. The filter cycles All → Runnable → Testable.
//!
//! Details (`detail = true`): "Info" and "BUILD" (text) for targets, plus "Query" and "Deps" tabs that the IDE runs
//! itself as `ProcessLog`s with `--noblock_for_lock` (exit 9 in < 0.1 s when another command holds the lock, U-23);
//! while a sync or build of the root runs both say "Bazel is busy …" instead.

use std::collections::{BTreeMap, BTreeSet};

use crate::run;
use crate::state::Gleisdreieck;
use gd_index::TargetSummary;
use openidea_plugin::details::{Pane, ProcessLog, Tab};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Viewport};
use openidea_plugin::{Error, Invocation, host};

/// The view id.
pub const VIEW: &str = "targets";
/// Host limit of tree items per view.
pub const MAX_ITEMS: usize = 20_000;
/// Most source files listed in the Info tab.
const MAX_SRCS: usize = 50;
/// Largest BUILD file read for the BUILD tab.
const MAX_BUILD_BYTES: usize = 1 << 20;
/// Message of the process tabs while a job runs (§4.6).
pub const BUSY_MESSAGE: &str = "Bazel is busy (sync/build running) — try again when it finishes";

/// Which targets the tree shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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

    fn keeps(self, t: &TargetSummary) -> bool {
        match self {
            Filter::All => true,
            Filter::Runnable => t.is_runnable(),
            Filter::Testable => t.is_test,
        }
    }
}

/// Expanded keys and filter of one root's view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootTree {
    /// Expanded `d:`/`p:` keys.
    pub expanded: BTreeSet<String>,
    /// Current filter.
    pub filter: Filter,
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

    /// Forgets a root (project closed).
    pub fn forget(&mut self, root: &str) {
        self.roots.remove(root);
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

/// The item key of a directory path (`p:` when it is a package).
fn node_key(path: &str, packages: &BTreeSet<&str>) -> String {
    if packages.contains(path) { format!("p:{path}") } else { format!("d:{path}") }
}

fn segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The items of `root`'s tree (parents first) and the number of targets passing the filter.
pub fn tree_items(index: &gd_index::TargetIndex, state: &RootTree) -> (Vec<TreeItem>, usize) {
    let mut by_pkg: BTreeMap<&str, Vec<&TargetSummary>> = BTreeMap::new();
    let mut count = 0usize;
    for t in index.targets.iter().filter(|t| !t.external && state.filter.keeps(t)) {
        by_pkg.entry(t.package()).or_default().push(t);
        count += 1;
    }
    for v in by_pkg.values_mut() {
        v.sort_by(|a, b| a.name().cmp(b.name()));
    }
    let packages: BTreeSet<&str> = by_pkg.keys().copied().collect();
    // Children of every node path ("" = the top level).
    let mut children: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for pkg in packages.iter().filter(|p| !p.is_empty()) {
        let mut path: &str = pkg;
        loop {
            let parent = gd_core::paths::parent(path).unwrap_or("");
            let fresh = children.entry(parent).or_default().insert(path);
            if parent.is_empty() || !fresh {
                break;
            }
            path = parent;
        }
    }
    let mut out = Vec::new();
    if let Some(targets) = by_pkg.get("") {
        let key = "p:".to_string();
        let open = state.expanded.contains(&key);
        out.push(
            TreeItem::new(&key, "//").icon("icons/package.svg").detail(&targets.len().to_string()).expandable(open),
        );
        if open {
            push_targets(&mut out, &key, targets);
        }
    }
    let mut stack: Vec<(&str, Option<String>)> = Vec::new();
    if let Some(top) = children.get("") {
        stack.extend(top.iter().rev().map(|c| (*c, None)));
    }
    while let Some((path, parent)) = stack.pop() {
        if out.len() >= MAX_ITEMS {
            break;
        }
        let key = node_key(path, &packages);
        let open = state.expanded.contains(&key);
        let is_pkg = packages.contains(path);
        let mut item = TreeItem::new(&key, segment(path))
            .icon(if is_pkg { "icons/package.svg" } else { "folder" })
            .expandable(open);
        if is_pkg {
            item = item.detail(&format!("//{path}"));
        }
        if let Some(pk) = &parent {
            item = item.parent(pk);
        }
        out.push(item);
        if !open {
            continue;
        }
        // Targets after sub-directories: push targets first is not possible with a stack, so emit them now and
        // the sub-nodes after them (still parents before children).
        if let Some(targets) = by_pkg.get(path) {
            push_targets(&mut out, &key, targets);
        }
        if let Some(kids) = children.get(path) {
            stack.extend(kids.iter().rev().map(|c| (*c, Some(key.clone()))));
        }
    }
    out.truncate(MAX_ITEMS);
    (out, count)
}

fn push_targets(out: &mut Vec<TreeItem>, parent: &str, targets: &[&TargetSummary]) {
    for t in targets {
        if out.len() >= MAX_ITEMS {
            return;
        }
        let icon = if t.is_test {
            "icons/test.svg"
        } else if t.is_executable {
            "run"
        } else {
            "icons/build.svg"
        };
        out.push(TreeItem::new(&target_key(t), t.name()).parent(parent).icon(icon).detail(&t.kind));
    }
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

fn toolbar(view: View, filter: Filter, can_collapse: bool) -> View {
    view.button(Button::new("sync", "Sync").icon("refresh"))
        .button(Button::new("sync-build", "Build and Sync").icon("run"))
        .button(Button::new("filter", &format!("Filter: {}", filter.name())).icon("filter"))
        .button(Button::new("collapse", "Collapse All").icon("collapse-all").enabled(can_collapse))
        .button(Button::new("open-pv", "Open Project View").icon("file"))
}

pub fn render(p: &mut Gleisdreieck, view: &str, viewport: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> {
    let _ = viewport;
    crate::events::adopt_invoking(p, ctx);
    if view != VIEW {
        return Err(Error::NotFound(format!("view {view}")));
    }
    let Some(root) = run::ctx_root(ctx) else { return Ok(View::message("Open a Bazel project to see its targets.")) };
    let state = p.ui.get(&root).cloned().unwrap_or_default();
    let Some(ps) = p.engine.project(&root) else {
        return Ok(
            toolbar(View::message("Not synced: run Bazel: Sync Project."), state.filter, false).status("Not synced")
        );
    };
    let (items, count) = tree_items(&ps.index, &state);
    let status = match &ps.status {
        gd_engine::SyncStatus::Syncing => "Syncing…".to_string(),
        gd_engine::SyncStatus::NeverSynced if ps.index.targets.is_empty() => "Not synced".to_string(),
        s => {
            let when = match s {
                gd_engine::SyncStatus::Synced { at_ms, .. } => format!("synced {}", age(run::now_ms(), *at_ms)),
                gd_engine::SyncStatus::OutOfDate => "out of date".to_string(),
                gd_engine::SyncStatus::Failed(_) => "sync failed".to_string(),
                _ => "not synced".to_string(),
            };
            format!("{} targets · {when} · filter: {}", thousands(count), state.filter.name())
        }
    };
    let busy = p.engine.busy(&root) && !matches!(ps.status, gd_engine::SyncStatus::Syncing);
    let status = if busy { format!("{status} · Bazel busy") } else { status };
    let body = if items.is_empty() {
        let msg = if ps.index.targets.is_empty() {
            "No targets yet: run Bazel: Sync Project."
        } else {
            "No targets to show."
        };
        Body::Message(msg.to_string())
    } else {
        Body::Tree(items)
    };
    Ok(toolbar(View::new(body), state.filter, !state.expanded.is_empty()).status(&status))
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
            "collapse" => {
                p.ui.get_mut(&root).expanded.clear();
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

/// Double-click / Enter: `tt` → test, `tb` → run, `tl` → jump to the BUILD definition, `p`/`d` → toggle.
fn activate(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, key: &str) -> Result<(), Error> {
    use run::launch::{Launch, launch};
    let (kind, rest) = key.split_once(':').unwrap_or(("", key));
    match kind {
        "tt" => launch(p, ctx, Launch::new(root, gd_runtest::argv::Mode::Test, vec![rest.to_string()])).map(|_| ()),
        "tb" => launch(p, ctx, Launch::new(root, gd_runtest::argv::Mode::Run, vec![rest.to_string()])).map(|_| ()),
        "tl" => crate::ui::commands::run_command(p, "jump-to-build", ctx, Some(rest)).map(|_| ()),
        "p" | "d" => {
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

/// "Show in Bazel view": expands the ancestors of the target's package and brings the view to the front.
pub fn reveal(p: &mut Gleisdreieck, root: &str, label: &str) {
    let label = run::norm_label(label);
    let packages: BTreeSet<String> = run::index(p, root)
        .map(|i| i.targets.iter().filter(|t| !t.external).map(|t| t.package().to_string()).collect())
        .unwrap_or_default();
    let pkg = label.strip_prefix("//").and_then(|l| l.rsplit_once(':')).map_or("", |(p, _)| p).to_string();
    let s = p.ui.get_mut(root);
    if pkg.is_empty() {
        s.expanded.insert("p:".to_string());
    } else {
        let mut path = pkg.as_str();
        loop {
            let key = if packages.contains(path) { format!("p:{path}") } else { format!("d:{path}") };
            s.expanded.insert(key);
            match gd_core::paths::parent(path) {
                Some(parent) if !parent.is_empty() => path = parent,
                _ => break,
            }
        }
    }
    let _ = host::reveal_view(VIEW);
    host::refresh_view(VIEW);
}

pub fn detail(p: &mut Gleisdreieck, view: &str, key: &str, ctx: &Invocation) -> Result<Vec<Tab>, Error> {
    crate::events::adopt_invoking(p, ctx);
    if view != VIEW {
        return Ok(Vec::new());
    }
    let Some(root) = run::ctx_root(ctx) else { return Ok(Vec::new()) };
    let (kind, rest) = key.split_once(':').unwrap_or(("", key));
    match kind {
        "tt" | "tb" | "tl" => Ok(target_tabs(p, ctx, &root, rest)),
        "p" | "d" => Ok(vec![Tab::new("info", "Info", Pane::Text(package_info(p, &root, kind == "p", rest)))]),
        _ => Ok(Vec::new()),
    }
}

fn target_tabs(p: &Gleisdreieck, ctx: &Invocation, root: &str, label: &str) -> Vec<Tab> {
    let label = run::norm_label(label);
    let t = run::target(p, root, &label);
    let info = match t {
        Some(t) => target_info(p, root, t),
        None => format!("{label}\n\nNot in the last sync."),
    };
    let build = t.and_then(|t| rule_text(p, ctx, root, t)).unwrap_or_else(|| "BUILD definition not found.".to_string());
    let mut tabs = vec![Tab::new("info", "Info", Pane::Text(info)), Tab::new("build", "BUILD", Pane::Text(build))];
    let program = run::program_for(p, root);
    let (query, deps) = if p.engine.busy(root) {
        (Pane::Message(BUSY_MESSAGE.to_string()), Pane::Message(BUSY_MESSAGE.to_string()))
    } else {
        match program {
            Ok(prog) => (
                Pane::Log(ProcessLog::new(prog, &["--noblock_for_lock", "query", "--output=build", &label])),
                Pane::Log(ProcessLog::new(
                    prog,
                    &["--noblock_for_lock", "query", &format!("deps({label})"), "--output=label_kind"],
                )),
            ),
            Err(e) => (Pane::Message(e.clone()), Pane::Message(e)),
        }
    };
    tabs.push(Tab::new("query", "Query", query));
    tabs.push(Tab::new("deps", "Deps", deps));
    tabs
}

/// The Info tab: label, kind, tags, test/main class, BUILD file, srcs (≤ 50), dependency count.
pub fn target_info(p: &Gleisdreieck, root: &str, t: &TargetSummary) -> String {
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
    let deps = run::index(p, root).map_or(0, |i| i.deps_of(&t.label).len());
    s.push_str(&format!("Direct dependencies: {deps}\n"));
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

fn package_info(p: &Gleisdreieck, root: &str, is_pkg: bool, path: &str) -> String {
    let Some(index) = run::index(p, root) else { return String::new() };
    if is_pkg {
        let targets = index.package(path);
        let tests = targets.iter().filter(|t| t.is_test).count();
        let bins = targets.iter().filter(|t| t.is_executable).count();
        format!("//{path}\n\n{} targets ({tests} tests, {bins} binaries)\n", targets.len())
    } else {
        let below =
            index.targets.iter().filter(|t| !t.external && gd_core::paths::is_within(path, t.package())).count();
        format!("{path}/\n\n{below} targets below this directory\n")
    }
}

/// The rule call of the target in its BUILD file (the BUILD tab).
pub fn rule_text(p: &Gleisdreieck, ctx: &Invocation, root: &str, t: &TargetSummary) -> Option<String> {
    let rel = t.build_file.as_deref()?;
    let abs = run::abs_in_root(p, root, rel)?;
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
