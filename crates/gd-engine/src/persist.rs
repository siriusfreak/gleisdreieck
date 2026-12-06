#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! The ONLY place data-dir names and storage keys are spelled (WP11a; Appendix A).

/// Data-dir file names (flat; reused because there is no delete API).
pub mod names {
    /// `snap-<h>-<n>.json`.
    pub fn snap(h: &str, n: u32) -> String {
        todo!()
    }

    /// `index-<h>.json`.
    pub fn index(h: &str) -> String {
        todo!()
    }

    /// `runconfigs-<h>.json`.
    pub fn runconfigs(h: &str) -> String {
        todo!()
    }

    /// `bep-<h>-<slot>.json` (slot 0..3 round-robin).
    pub fn bep(h: &str, slot: u8) -> String {
        todo!()
    }

    /// `bep-probe-<h>.json`.
    pub fn probe_bep(h: &str) -> String {
        todo!()
    }

    /// `targets-<h>.txt`.
    pub fn targets(h: &str) -> String {
        todo!()
    }

    /// `query-<h>.txt`.
    pub fn query(h: &str) -> String {
        todo!()
    }
}

/// `storage` keys.
pub mod keys {
    /// `v1/p/<h>/meta`.
    pub fn meta(h: &str) -> String {
        todo!()
    }

    /// `v1/p/<h>/recent`.
    pub fn recent(h: &str) -> String {
        todo!()
    }

    /// `v1/p/<h>/pv`.
    pub fn pv(h: &str) -> String {
        todo!()
    }
}

/// `hex16(fnv1a64(root))`.
pub fn root_hash(root: &str) -> String {
    todo!()
}
