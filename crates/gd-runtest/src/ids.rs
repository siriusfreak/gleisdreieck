//! Run-configuration ids (DESIGN.md §4.4.1): host ids must match `[a-z0-9][a-z0-9._-]{0,63}` (verify-run-test-ui C6),
//! so labels are hashed; one BEP file per configuration.

/// = `runConfigTypes.matchConfigPrefix`.
pub const PREFIX: &str = "bz-";
/// Ad-hoc test configuration (argv passed in `start_run` extra args).
pub const ADHOC_TEST: &str = "bz-adhoc-test";
/// Ad-hoc run configuration.
pub const ADHOC_RUN: &str = "bz-adhoc-run";
/// Ad-hoc build configuration.
pub const ADHOC_BUILD: &str = "bz-adhoc-build";
/// Longest valid id (host `validate_item_id`).
pub const MAX_ID_LEN: usize = 64;

/// Kind of a per-target configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigKind {
    /// `bazel test` (`bz-t-…`).
    Test,
    /// `bazel run` (`bz-r-…`).
    Run,
}

/// `"bz-t-<hex16>"` / `"bz-r-<hex16>"`; matches `[a-z0-9][a-z0-9._-]{0,63}`.
///
/// The hash is taken over the display form of the label (`gd_index::display_label`), so `@@//a:b`, `@//a:b` and
/// `//a:b` share one id.
pub fn config_id(kind: ConfigKind, label: &str) -> String {
    let tag = match kind {
        ConfigKind::Test => 't',
        ConfigKind::Run => 'r',
    };
    let label = gd_index::display_label(label);
    format!("{PREFIX}{tag}-{}", gd_core::hex16(gd_core::fnv1a64(label.as_bytes())))
}

/// Host id rule: `[a-z0-9][a-z0-9._-]*`, at most 64 bytes.
pub fn is_valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    match b.first() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    b.len() <= MAX_ID_LEN
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
}

/// `"bep-run-<hex16 of id>.json"`: one BEP file per config (= `gd_engine::persist::names::bep_run`).
pub fn bep_file_for(config_id: &str) -> String {
    format!("bep-run-{}.json", gd_core::hex16(gd_core::fnv1a64(config_id.as_bytes())))
}

/// The kind of a per-target id (`bz-t-…` / `bz-r-…`); `None` for ad-hoc and foreign ids.
pub fn kind_of(id: &str) -> Option<ConfigKind> {
    let rest = id.strip_prefix(PREFIX)?;
    let (tag, hash) = rest.split_once('-')?;
    if hash.len() != 16 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match tag {
        "t" => Some(ConfigKind::Test),
        "r" => Some(ConfigKind::Run),
        _ => None,
    }
}
