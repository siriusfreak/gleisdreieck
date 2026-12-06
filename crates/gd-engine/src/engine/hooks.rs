//! The few functions of other crates that the engine core calls on every job (program choice, exit-code
//! interpretation, progress lines, index finishing), gathered behind function pointers.
//!
//! Production uses [`Hooks::REAL`] (gd-bazel-cli, gd-bep, gd-index). Engine unit tests use `Hooks::TEST`, small local
//! implementations, so that core orchestration is tested independently of those crates' progress.

use gd_bazel_cli::{BazelStatus, Cmd};
use gd_bep::progress::Progress;
use gd_index::TargetIndex;
use std::fmt;

/// `(setting, has_capability) → program name` (`bazel` / `bazelisk`); `None` = no program granted.
pub(crate) type ProgramFn = fn(&str, &dyn Fn(&str) -> bool) -> Option<&'static str>;

/// Function pointers into dependency crates.
#[derive(Clone, Copy)]
pub(crate) struct Hooks {
    /// Program choice ([`ProgramFn`]).
    pub program: ProgramFn,
    /// Exit code → status (`None` / -1 = killed).
    pub status_of: fn(Option<i32>, Cmd) -> BazelStatus,
    /// `[1,234 / 5,678] …` progress lines.
    pub progress: fn(&str) -> Option<Progress>,
    /// Loading / Analyzing / Building / Testing.
    pub phase: fn(&str) -> Option<&'static str>,
    /// Rebuilds the lookup maps of a deserialised index.
    pub finish_index: fn(&mut TargetIndex),
}

impl fmt::Debug for Hooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hooks")
    }
}

impl Default for Hooks {
    fn default() -> Self {
        Self::REAL
    }
}

fn real_program(setting: &str, has: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    gd_bazel_cli::choose_program(setting, has).map(gd_bazel_cli::Program::name)
}

impl Hooks {
    /// The real implementations.
    pub const REAL: Hooks = Hooks {
        program: real_program,
        status_of: gd_bazel_cli::status_of,
        progress: gd_bep::progress::parse_line,
        phase: gd_bep::progress::phase,
        finish_index: TargetIndex::finish,
    };
}

/// Whether a status counts as success for a plain command job (`gd_bazel_cli::is_usable` semantics).
pub(crate) fn usable(s: BazelStatus) -> bool {
    matches!(s, BazelStatus::Success | BazelStatus::QueryPartial | BazelStatus::NoTests)
}

#[cfg(test)]
pub(crate) mod test_hooks {
    //! Minimal stand-ins with the documented semantics (hirschgarten-sync.md §7.3 exit table, Appendix A progress
    //! regex), used by engine unit tests.
    use super::*;

    fn program(setting: &str, has: &dyn Fn(&str) -> bool) -> Option<&'static str> {
        let bazel = has("process:bazel");
        let bazelisk = has("process:bazelisk");
        match setting {
            "bazel" => bazel.then_some("bazel"),
            "bazelisk" => bazelisk.then_some("bazelisk"),
            _ if bazel => Some("bazel"),
            _ => bazelisk.then_some("bazelisk"),
        }
    }

    fn status_of(code: Option<i32>, cmd: Cmd) -> BazelStatus {
        match code {
            None | Some(-1) => BazelStatus::Killed,
            Some(0) => BazelStatus::Success,
            Some(1) => BazelStatus::BuildError,
            Some(2) => BazelStatus::BadCommandLine,
            Some(3) if matches!(cmd, Cmd::Test | Cmd::Coverage) => BazelStatus::TestsFailed,
            Some(3) => BazelStatus::QueryPartial,
            Some(4) => BazelStatus::NoTests,
            Some(8) => BazelStatus::Cancelled,
            Some(9) => BazelStatus::LockHeld,
            Some(33) => BazelStatus::Oom,
            Some(39) => BazelStatus::RemoteCacheEvicted,
            Some(_) => BazelStatus::Fatal,
        }
    }

    fn progress(line: &str) -> Option<Progress> {
        let start = line.find('[')?;
        let rest = line.get(start + 1..)?;
        let close = rest.find(']')?;
        let inner = rest.get(..close)?;
        let (done, total) = inner.split_once('/')?;
        let num = |s: &str| s.trim().replace(',', "").parse::<u64>().ok();
        let detail = rest.get(close + 1..)?.trim().to_string();
        Some(Progress { done: num(done)?, total: num(total)?, detail })
    }

    fn phase(line: &str) -> Option<&'static str> {
        let l = line.trim_start();
        if l.starts_with("Loading:") {
            Some("Loading")
        } else if l.starts_with("Analyzing:") {
            Some("Analyzing")
        } else if l.starts_with('[') {
            Some("Building")
        } else {
            None
        }
    }

    fn finish_index(_: &mut TargetIndex) {}

    /// The test hooks.
    pub(crate) const TEST: Hooks = Hooks { program, status_of, progress, phase, finish_index };

    #[test]
    fn test_hooks_behave() {
        let all = |_: &str| true;
        let only_isk = |c: &str| c == "process:bazelisk";
        assert_eq!((TEST.program)("auto", &all), Some("bazel"));
        assert_eq!((TEST.program)("auto", &only_isk), Some("bazelisk"));
        assert_eq!((TEST.program)("bazel", &only_isk), None);
        assert_eq!((TEST.status_of)(Some(3), Cmd::Query), BazelStatus::QueryPartial);
        let p = (TEST.progress)("[1,234 / 5,678] Compiling x").unwrap();
        assert_eq!((p.done, p.total, p.detail.as_str()), (1234, 5678, "Compiling x"));
        assert!((TEST.progress)("INFO: nothing").is_none());
        assert_eq!((TEST.phase)("Analyzing: 3 targets"), Some("Analyzing"));
        assert!(usable(BazelStatus::QueryPartial) && !usable(BazelStatus::BuildError));
    }
}
