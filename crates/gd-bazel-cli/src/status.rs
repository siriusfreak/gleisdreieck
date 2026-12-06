//! Exit codes (port of HG `commons/BazelStatus.kt`, refined per command; hirschgarten-sync.md §7.3,
//! <https://bazel.build/run/scripts#exit-codes>).

use crate::{BazelStatus, Cmd};

/// Maps a process exit code to a [`BazelStatus`]. `None` (signal) and negative codes (the host reports `-1` for a
/// killed child) → `Killed`. Exit 3 means "tests failed" for `test`/`coverage` and "partial result with
/// `--keep_going`" for everything else (HG treats it as success). Where a BEP `Finished.exit_code` exists it takes
/// precedence over the process code (callers pass that one).
pub fn status_of(code: Option<i32>, cmd: Cmd) -> BazelStatus {
    let Some(code) = code else {
        return BazelStatus::Killed;
    };
    match code {
        c if c < 0 => BazelStatus::Killed,
        0 => BazelStatus::Success,
        1 => BazelStatus::BuildError,
        2 => BazelStatus::BadCommandLine,
        3 if matches!(cmd, Cmd::Test | Cmd::Coverage) => BazelStatus::TestsFailed,
        3 => BazelStatus::QueryPartial,
        4 => BazelStatus::NoTests,
        8 => BazelStatus::Cancelled,
        9 => BazelStatus::LockHeld,
        33 => BazelStatus::Oom,
        39 => BazelStatus::RemoteCacheEvicted,
        _ => BazelStatus::Fatal,
    }
}

/// `Success | QueryPartial | NoTests`: the output is complete enough for sync and query consumers (HG maps 0, 3, 4 to
/// `SUCCESS`).
pub fn is_usable(s: BazelStatus) -> bool {
    matches!(s, BazelStatus::Success | BazelStatus::QueryPartial | BazelStatus::NoTests)
}
