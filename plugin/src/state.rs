//! Plugin state (docs/DESIGN.md §3.3). The `Gleisdreieck` and `ProjectUi` structs are FROZEN (WP0; changes through
//! the integrator); each field's type is owned by its module's package. `CapSet` and `Warmup` belong to 13c.

use std::collections::{BTreeMap, BTreeSet, HashMap};

#[allow(dead_code)] // WP0: fields are read by the 13a/13b/13c handlers; removed by 13c once they are
#[derive(Default)]
pub struct Gleisdreieck {
    /// Per-project sync/index/jobs.
    pub(crate) engine: gd_engine::Engine,
    /// Per root, see [`ProjectUi`].
    pub(crate) roots: BTreeMap<String, ProjectUi>,
    /// Client-less fallback (§3.9 defaults).
    pub(crate) global_settings: gd_engine::Settings,
    /// From `Context::capabilities` at activate.
    pub(crate) caps: CapSet,
    /// Remaining warm-up steps (roots to preload, builtins).
    pub(crate) warm: Warmup,
    /// Parsed open documents (13a).
    pub(crate) docs: crate::doccache::DocCache,
    /// Parsed BUILD/.bzl files (LRU 256, invalidated by files-changed) (13a).
    pub(crate) world_cache: crate::world::WorldCache,
    /// Per root: package dirs + BUILD file paths (13a).
    pub(crate) build_index: crate::buildindex::BuildIndex,
    pub(crate) builtins_version: Option<&'static str>,
    /// Expanded keys, filter (All|Runnable|Testable), per view (13b).
    pub(crate) ui: crate::ui::targets::TreeState,
    /// Key = config id (13b).
    pub(crate) tests: HashMap<String, gd_runtest::testtree::TestStreamParser>,
    /// (config id, label, shard, run) → abs test.xml from the run's BEP (13b).
    pub(crate) test_xml: crate::run::tests::XmlMap,
    /// op-id ↔ (root, labels, filter, bep path), Run Anything line (13b).
    pub(crate) pending: crate::run::launch::Pending,
    /// Ids last returned by the export, per root (13b).
    pub(crate) exported: crate::run::configs::Exported,
    /// (root, DiagSet) → paths we published (to clear).
    pub(crate) published: BTreeMap<(String, u8), Vec<String>>,
}

#[allow(dead_code)] // WP0: read by 13c; removed by 13c
#[derive(Default)]
pub struct ProjectUi {
    /// Read with settings.get in a call invoked from this root's window (project over global resolves from the
    /// call's workspace_root, wit_host.rs:2742-2744).
    pub(crate) settings: gd_engine::Settings,
    /// A call from this root's window has been seen (§3.6).
    pub(crate) adopted: bool,
    /// `gd.tick.<h>` pending.
    pub(crate) tick_armed: bool,
    /// Last Status effect not yet shown (applied at the next window-bound call).
    pub(crate) status: Option<(String, String)>,
}

/// Granted capabilities (13c).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CapSet(pub(crate) BTreeSet<String>);

impl CapSet {
    pub fn from_capabilities(caps: &[String]) -> Self {
        Self(caps.iter().cloned().collect())
    }

    pub fn has(&self, cap: &str) -> bool {
        self.0.contains(cap)
    }
}

/// Remaining warm-up steps (13c).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Warmup {
    pub(crate) roots: Vec<String>,
    pub(crate) builtins_done: bool,
}
