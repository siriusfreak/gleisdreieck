//! `MANIFEST` (§5.6.1): JSON, written to `MANIFEST.tmp`, fsync, rename, fsync(dir) = the commit point.

use crate::fsutil::{read_all, write_atomic};
use crate::{FORMAT, ManifestMeta, StoreError};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// One indexed external repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub(crate) struct RepoEntry {
    /// Canonical name.
    pub name: String,
    /// `MODULE.bazel.lock` spec hash.
    pub spec_hash: u64,
    /// `repos/<name>/base-<g>` directory name (`base-<g>`).
    pub base: String,
    /// Generation of that base.
    #[serde(rename = "gen")]
    pub generation: u64,
    /// Smallest `query_seq` of the base (commit rule for packages absent from it, S-5).
    pub base_query_seq: u64,
}

/// Aspect state (§5.6.1 `aspect`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub(crate) struct AspectEntry {
    /// Segment file names (`aspect/ai-<n>.seg`).
    pub segments: Vec<String>,
    /// Index file name (`aspect/aspect-<n>.idx`), empty = none.
    pub idx: String,
    /// Aspect generation at the last aspect compaction (the live value is replayed from the segments).
    pub aspect_gen: u64,
}

/// The MANIFEST.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Manifest {
    pub format: u32,
    #[serde(rename = "gen")]
    pub generation: u64,
    pub created_ms: u64,
    /// Informational only (D24).
    pub workspace: String,
    pub bazel_release: Option<String>,
    pub attrs_hash: u64,
    pub query_flags_hash: u64,
    pub commit: Option<String>,
    pub git_common_dir: Option<String>,
    /// Main-repository base directory (`base-<g>`), `None` = empty index.
    pub base: Option<String>,
    pub base_query_seq: u64,
    pub repos: Vec<RepoEntry>,
    /// Overlay log file name (`overlay.log` or `overlay.log.<g>` after a rewrite).
    pub overlay: String,
    /// Bytes of the overlay log at the last MANIFEST commit (informational; the log is replayed to its valid end).
    pub overlay_len: u64,
    pub aspect: AspectEntry,
    pub t1_complete: bool,
    pub all_stale: bool,
    /// Generation at which `all_stale` was set (packages applied later are fresh).
    pub stale_gen: u64,
    pub t0_walk_ms: u64,
    /// Highest directory number used (`base-<n>`, `build-<n>`, `overlay.log.<n>`).
    pub dir_seq: u64,
}

impl Default for Manifest {
    fn default() -> Self {
        Manifest {
            format: FORMAT,
            generation: 0,
            created_ms: now_ms(),
            workspace: String::new(),
            bazel_release: None,
            attrs_hash: 0,
            query_flags_hash: 0,
            commit: None,
            git_common_dir: None,
            base: None,
            base_query_seq: 0,
            repos: Vec::new(),
            overlay: "overlay.log".to_string(),
            overlay_len: 0,
            aspect: AspectEntry::default(),
            t1_complete: false,
            all_stale: false,
            stale_gen: 0,
            t0_walk_ms: 0,
            dir_seq: 0,
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Deserialize)]
struct FormatOnly {
    #[serde(default)]
    format: u32,
}

impl Manifest {
    /// `None` when there is no MANIFEST.
    pub(crate) fn load(dir: &Path) -> Result<Option<Manifest>, StoreError> {
        let path = dir.join("MANIFEST");
        if !path.exists() {
            return Ok(None);
        }
        let bytes = read_all(&path)?;
        let f: FormatOnly =
            serde_json::from_slice(&bytes).map_err(|e| StoreError::Corrupt(format!("MANIFEST: {e}")))?;
        if f.format != FORMAT {
            return Err(StoreError::Format { found: f.format, expected: FORMAT });
        }
        serde_json::from_slice(&bytes).map(Some).map_err(|e| StoreError::Corrupt(format!("MANIFEST: {e}")))
    }

    /// The commit point.
    pub(crate) fn commit(&self, dir: &Path) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| StoreError::Io(e.to_string()))?;
        write_atomic(dir, "MANIFEST", &bytes, "manifest")
    }

    pub(crate) fn meta(&self) -> ManifestMeta {
        ManifestMeta {
            bazel_release: self.bazel_release.clone(),
            attrs_hash: self.attrs_hash,
            query_flags_hash: self.query_flags_hash,
            commit: self.commit.clone(),
            git_common_dir: self.git_common_dir.clone(),
            t1_complete: self.t1_complete,
            t0_walk_ms: self.t0_walk_ms,
        }
    }

    pub(crate) fn set_meta(&mut self, m: ManifestMeta) {
        self.bazel_release = m.bazel_release;
        self.attrs_hash = m.attrs_hash;
        self.query_flags_hash = m.query_flags_hash;
        self.commit = m.commit;
        self.git_common_dir = m.git_common_dir;
        self.t1_complete = m.t1_complete;
        self.t0_walk_ms = m.t0_walk_ms;
    }
}
