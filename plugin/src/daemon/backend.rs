//! The one dispatch point for index reads (docs/DESIGN-v3-daemon.md §6.3): `with_index(p, root, class, f)` hands
//! `f` a `&mut dyn IndexQuery` — a [`RemoteIndex`] for daemon-mode roots (constructed per call with the call's class
//! and IPC budget), else the fallback `TargetIndex` of the local engine (always `Ready`).
//!
//! Every plugin read of `ProjectState.index` is meant to go through here; the lint in `tests.rs`
//! (`index_reads_go_through_the_backend`) fails on new direct `engine.project(…)`/`.index` reads outside this module
//! and the fallback modules (WP25; WP26 extends it to the UI modules).

use super::remote_index::RemoteIndex;
use super::route_for;
use crate::state::Gleisdreieck;
use gd_index::{IndexQuery, TargetIndex};
use gd_proto::CallClass;

/// Runs `f` with the index of `root` for a call of `class`.
pub fn with_index<R>(p: &Gleisdreieck, root: &str, class: CallClass, f: impl FnOnce(&mut dyn IndexQuery) -> R) -> R {
    if super::is_daemon(p, root) {
        return with_remote(root, class, f);
    }
    match p.engine.project(root) {
        Some(s) => {
            let mut idx: &TargetIndex = &s.index;
            f(&mut idx)
        }
        None => {
            let empty = TargetIndex::default();
            let mut idx: &TargetIndex = &empty;
            f(&mut idx)
        }
    }
}

/// Runs `f` with the daemon index of a routed root (`Unavailable` answers when the root has no route).
pub fn with_remote<R>(root: &str, class: CallClass, f: impl FnOnce(&mut dyn IndexQuery) -> R) -> R {
    let Some(route) = route_for(root) else { return f(&mut Disconnected(DOWN)) };
    // A nested read of the same client (`f` reaching `with_index` again) must not panic on the `RefCell` (a panic
    // traps the instance): it answers `Unavailable` instead.
    let Ok(mut core) = route.client.0.try_borrow_mut() else { return f(&mut Disconnected(BUSY)) };
    let mut ri = RemoteIndex::new(&mut core, root, class);
    f(&mut ri)
}

/// `IndexQuery` of a daemon-mode root without a usable connection: everything `Unavailable(reason)`.
struct Disconnected(&'static str);

const DOWN: &str = "not connected to gleisdreieck-daemon";
const BUSY: &str = "the daemon client is in use by this call";

impl IndexQuery for Disconnected {
    fn generation(&self) -> u64 {
        0
    }
    fn get(&mut self, _: &str) -> gd_index::Lookup<Option<gd_index::TargetSummary>> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn targets_for_file(&mut self, _: &str) -> gd_index::Lookup<Vec<gd_index::TargetBrief>> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn executables_for_file(&mut self, _: &str) -> gd_index::Lookup<Vec<gd_index::TargetBrief>> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn package(
        &mut self,
        _: &str,
        _: &gd_index::KindFilter,
        _: &gd_index::PageReq,
    ) -> gd_index::Lookup<gd_index::Page<gd_index::TargetBrief>> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn dir_state(&mut self, _: &str) -> gd_index::Lookup<gd_index::DirState> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn resolve(&mut self, _: &str, _: &str) -> gd_index::Lookup<gd_index::Resolution> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn complete(
        &mut self,
        _: &str,
        _: &str,
        _: gd_index::CompleteMode,
        _: usize,
    ) -> gd_index::Lookup<gd_index::Completions> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn search(
        &mut self,
        _: &str,
        _: &gd_index::SearchFilter,
        _: &gd_index::PageReq,
    ) -> gd_index::Lookup<gd_index::Page<gd_index::SearchHit>> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn deps_of(&mut self, _: &str, _: &gd_index::PageReq) -> gd_index::Lookup<gd_index::Page<gd_index::EdgeRow>> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
    fn tree_children(
        &mut self,
        _: &gd_index::NodeKey,
        _: &gd_index::TreeFilter,
        _: &gd_index::PageReq,
    ) -> gd_index::Lookup<gd_index::Page<gd_index::TreeNode>> {
        gd_index::Lookup::Unavailable(self.0.into())
    }
}

#[cfg(test)]
mod tests;
