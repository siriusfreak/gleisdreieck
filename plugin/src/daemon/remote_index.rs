//! `RemoteIndex: gd_index::IndexQuery` (docs/DESIGN-v3-daemon.md §6.3): the daemon-mode implementation of the one
//! seam every plugin index read goes through. It is constructed per plugin call with the call's class:
//!
//! - **Editor** (providers): cache first, at most one blocking RPC within the fixed 8 ms ([`super::cache::lookup`];
//!   sent without waiting under IPC pressure, gate G3-4); a miss answers [`Lookup::Pending`] (*unknown*) and the
//!   reply fills the cache later. Methods without an editor
//!   cache (`package`, `search`, `deps_of`, `tree_children`) answer `Pending` in this class.
//! - **Every other class**: one RPC per question within the class's client wait (§4.5), which all questions of the
//!   call share; a timeout or `Busy`/`NotReady` is `Pending` ("Loading…"), other errors `Unavailable`.

use super::cache::{self, CompleteKey, EditorCall, FillKey, mode_tag};
use super::client::{CallError, Core};
use super::conn::IpcBudget;
use gd_index::{
    CompleteMode, Completions, DirState, EdgeRow, IndexQuery, KindFilter, Lookup, NodeKey, Page, PageReq, Resolution,
    SearchFilter, SearchHit, TargetBrief, TargetFlags, TargetSummary, TreeFilter, TreeNode,
};
use gd_proto::methods::{self as m, Method};
use gd_proto::{CallClass, ErrorCode};

/// `IndexQuery` over a daemon client for one plugin call.
pub struct RemoteIndex<'a> {
    core: &'a mut Core,
    class: CallClass,
    root: String,
    editor: EditorCall,
    budget: IpcBudget,
}

impl<'a> RemoteIndex<'a> {
    /// A view for one call of `class` on project root `root` (the class's §4.5 client wait).
    pub fn new(core: &'a mut Core, root: &str, class: CallClass) -> Self {
        Self::with_budget(core, root, class, IpcBudget::of_class(class))
    }

    /// As [`RemoteIndex::new`] with an explicit budget (an entry point that already spent part of its wait).
    pub fn with_budget(core: &'a mut Core, root: &str, class: CallClass, budget: IpcBudget) -> Self {
        let editor = EditorCall {
            budget: if class == CallClass::Editor { budget } else { IpcBudget::editor() },
            ..EditorCall::new()
        };
        RemoteIndex { core, class, root: root.to_string(), editor, budget }
    }

    /// IPC wait spent so far (µs).
    pub fn spent_us(&self) -> u64 {
        if self.class == CallClass::Editor { self.editor.budget.spent_us() } else { self.budget.spent_us() }
    }

    /// Blocking RPCs of this call.
    pub fn blocking_rpcs(&self) -> u32 {
        self.editor.blocking
    }

    fn editor(&self) -> bool {
        self.class == CallClass::Editor
    }

    /// One RPC of a non-editor class within the shared budget.
    fn call<M: Method>(&mut self, p: &M::Params) -> Lookup<M::Reply> {
        if !self.core.ready() {
            return Lookup::Unavailable("not connected to gleisdreieck-daemon".into());
        }
        if self.budget.exhausted() {
            return Lookup::Pending;
        }
        match self.core.call::<M>(p, &mut self.budget) {
            Ok(r) => Lookup::Ready(r),
            Err(e) => lookup_error(e),
        }
    }
}

/// `Pending` for "retry later" errors, `Unavailable(text)` otherwise.
pub fn lookup_error<T>(e: CallError) -> Lookup<T> {
    match &e {
        CallError::Timeout | CallError::NoCredit | CallError::Full => Lookup::Pending,
        CallError::Rpc(r) if matches!(r.code, ErrorCode::Busy | ErrorCode::NotReady | ErrorCode::Deadline) => {
            Lookup::Pending
        }
        _ => Lookup::Unavailable(e.to_string()),
    }
}

fn brief_summary(b: TargetBrief) -> TargetSummary {
    let mut t = TargetSummary::new(&b.label, &b.kind, gd_index::IndexSource::Query);
    t.is_test = b.flags.has(TargetFlags::TEST);
    t.is_executable = b.flags.has(TargetFlags::EXECUTABLE);
    t.external = b.flags.has(TargetFlags::EXTERNAL);
    t.build_file = b.build_file;
    t.build_line = b.line;
    t
}

fn page_of<T, U: From<T>>(p: gd_proto::Page<T>) -> Page<U> {
    p.into()
}

impl IndexQuery for RemoteIndex<'_> {
    fn generation(&self) -> u64 {
        self.core.meta.g
    }

    fn get(&mut self, label: &str) -> Lookup<Option<TargetSummary>> {
        if self.editor() {
            let key = label.to_string();
            return cache::lookup(self.core, &mut self.editor, FillKey::Briefs(vec![key.clone()]), |c| {
                c.briefs.get(&key).cloned()
            })
            .map(|b| b.map(brief_summary));
        }
        self.call::<m::TargetInfo>(&m::LabelsParams { labels: vec![label.to_string()] })
            .map(|v| v.into_iter().next().flatten().map(|t| t.summary.into()))
    }

    fn targets_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>> {
        if self.editor() {
            let key = ws_rel.to_string();
            let fill = FillKey::Owners { paths: vec![key.clone()], executables: true };
            return cache::lookup(self.core, &mut self.editor, fill, |c| c.owners.get(&key).map(|o| o.direct.clone()));
        }
        self.call::<m::FileOwners>(&m::OwnersParams { paths: vec![ws_rel.to_string()], executables: false })
            .map(|v| v.into_iter().next().map(|o| o.direct.into_iter().map(Into::into).collect()).unwrap_or_default())
    }

    fn executables_for_file(&mut self, ws_rel: &str) -> Lookup<Vec<TargetBrief>> {
        if self.editor() {
            let key = ws_rel.to_string();
            let fill = FillKey::Owners { paths: vec![key.clone()], executables: true };
            return cache::lookup(self.core, &mut self.editor, fill, |c| {
                c.owners.get(&key).map(|o| o.executables.clone())
            });
        }
        self.call::<m::FileExecutables>(&m::ExecutablesParams { path: ws_rel.to_string(), limit: 5 })
            .map(|v| v.into_iter().map(Into::into).collect())
    }

    fn package(&mut self, pkg: &str, filter: &KindFilter, page: &PageReq) -> Lookup<Page<TargetBrief>> {
        if self.editor() {
            return Lookup::Pending;
        }
        self.call::<m::PackageTargets>(&m::PackageTargetsParams {
            pkg: pkg.to_string(),
            filter: filter.clone().into(),
            page: page.clone().into(),
        })
        .map(page_of)
    }

    fn dir_state(&mut self, dir: &str) -> Lookup<DirState> {
        if self.editor() {
            let key = dir.to_string();
            return cache::lookup(self.core, &mut self.editor, FillKey::Dirs(vec![key.clone()]), |c| {
                c.dirs.get(&key).cloned()
            });
        }
        self.call::<m::PackageLookup>(&m::DirsParams { dirs: vec![dir.to_string()] })
            .map(|v| v.into_iter().next().map_or(DirState::Unknown, Into::into))
    }

    fn resolve(&mut self, from_pkg: &str, label: &str) -> Lookup<Resolution> {
        if self.editor() {
            let key = cache::res_key(from_pkg, label);
            let fill = FillKey::Resolve { from_pkg: from_pkg.to_string(), labels: vec![label.to_string()] };
            return cache::lookup(self.core, &mut self.editor, fill, |c| c.resolutions.get(&key).cloned());
        }
        self.call::<m::LabelResolve>(&m::ResolveParams {
            from_pkg: from_pkg.to_string(),
            labels: vec![label.to_string()],
        })
        .map(|v| v.into_iter().next().map_or(Resolution::Unknown, Into::into))
    }

    fn complete(&mut self, prefix: &str, from_pkg: &str, mode: CompleteMode, limit: usize) -> Lookup<Completions> {
        if self.editor() {
            let key = CompleteKey { prefix: prefix.to_string(), from_pkg: from_pkg.to_string(), mode: mode_tag(mode) };
            return cache::lookup(self.core, &mut self.editor, FillKey::Complete(key.clone()), |c| {
                c.completions.get(&key).cloned()
            })
            .map(|mut c| {
                c.items.truncate(limit);
                c
            });
        }
        self.call::<m::LabelCompleteUi>(&m::CompleteParams {
            prefix: prefix.to_string(),
            from_pkg: from_pkg.to_string(),
            mode: mode.into(),
            kinds: gd_proto::KindFilterWire::Any,
            limit: u32::try_from(limit.min(cache::COMPLETION_ITEMS)).unwrap_or(100),
        })
        .map(Into::into)
    }

    fn search(&mut self, q: &str, f: &SearchFilter, page: &PageReq) -> Lookup<Page<SearchHit>> {
        let params = m::SearchParams { query: q.to_string(), filter: f.clone().into(), page: page.clone().into() };
        match self.class {
            CallClass::Editor => Lookup::Pending,
            CallClass::Interactive => {
                let mut params = params;
                params.page.limit = params.page.limit.clamp(1, 50);
                self.call::<m::TargetSearchQuick>(&params).map(page_of)
            }
            _ => {
                // One search at a time per client: the previous one is cancelled (§4.6, S-19).
                if let Some(prev) = self.core.last_search.take() {
                    self.core.abandon(prev);
                    let _ = self.core.send::<m::Cancel>(
                        &m::CancelParams { ids: vec![prev] },
                        super::client::Purpose::Discard,
                        &mut self.budget,
                    );
                }
                let mut params = params;
                params.page.limit = params.page.limit.clamp(1, 200);
                if !self.core.ready() {
                    return Lookup::Unavailable("not connected to gleisdreieck-daemon".into());
                }
                let id =
                    match self.core.send::<m::TargetSearch>(&params, super::client::Purpose::Wait, &mut self.budget) {
                        Ok(id) => id,
                        Err(e) => return lookup_error(e),
                    };
                self.core.last_search = Some(id);
                self.core.collect(&mut self.budget, Some(id));
                match self.core.take::<m::TargetSearch>(id) {
                    Some(r) => {
                        self.core.last_search = None;
                        match r {
                            Ok(p) => Lookup::Ready(page_of(p)),
                            Err(e) => lookup_error(e),
                        }
                    }
                    None => {
                        // The reply is skipped by id; the next search cancels it on the daemon.
                        self.core.abandon(id);
                        Lookup::Pending
                    }
                }
            }
        }
    }

    fn deps_of(&mut self, label: &str, page: &PageReq) -> Lookup<Page<EdgeRow>> {
        if self.editor() {
            return Lookup::Pending;
        }
        self.call::<m::GraphEdges>(&m::GraphEdgesParams {
            label: label.to_string(),
            dir: gd_proto::GraphDir::Deps,
            kinds: 0,
            depth: 1,
            page: page.clone().into(),
        })
        .map(page_of)
    }

    fn tree_children(&mut self, node: &NodeKey, f: &TreeFilter, page: &PageReq) -> Lookup<Page<TreeNode>> {
        if self.editor() {
            return Lookup::Pending;
        }
        self.call::<m::TreeChildren>(&m::TreeChildrenParams {
            root: self.root.clone(),
            node: node.0.clone(),
            filter: f.clone().into(),
            page: page.clone().into(),
        })
        .map(page_of)
    }
}

#[cfg(test)]
mod tests;
