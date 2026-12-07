//! The two lanes `main | qob` (docs/DESIGN-v3-daemon.md §5.3.1, §5.3.6): composing a job's invocation for its lane
//! (via `gd_bazel_cli::startup::for_lane`) and the defence-in-depth re-check of §8.4 (`security::argv::check_lane`)
//! right before every spawn, so no code path can send the `qob` options to the main output base or a `build` to `qob`.

use crate::security::argv::{self, LaneKind};
use gd_bazel_cli::Invocation;
use gd_bazel_cli::startup::{self, Lane, LaneOptions, QobStartup};
use std::path::{Path, PathBuf};

/// `<state>/qob`.
pub fn qob_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("qob")
}

/// The pure crate's lane.
pub fn cli_lane(l: LaneKind) -> Lane {
    match l {
        LaneKind::Main => Lane::Main,
        LaneKind::Qob => Lane::Qob,
    }
}

/// `"main"` / `"qob"`.
pub fn name(l: LaneKind) -> &'static str {
    cli_lane(l).name()
}

/// Composes `inv` for `lane` and re-checks it: the `gd_bazel_cli` assertions, then the daemon's argv policy
/// (`check_lane`; `shutdown` on `qob` is the one command beyond `query`/`info` the lane itself issues, §5.3.5).
pub fn compose(lane: LaneKind, inv: Invocation, noblock: bool, qob: &QobStartup) -> Result<Invocation, String> {
    let opts = LaneOptions { lane: cli_lane(lane), qob: Some(qob.clone()), noblock };
    let inv = startup::for_lane(inv, &opts).map_err(|e| e.to_string())?;
    let cmd = inv.args.first().map(String::as_str).unwrap_or_default();
    let rest = inv.args.get(1..).unwrap_or_default();
    if !(lane == LaneKind::Qob && cmd == "shutdown") {
        argv::check_lane(lane, &inv.startup, cmd, rest).map_err(|e| e.0)?;
    }
    Ok(inv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn q() -> QobStartup {
        QobStartup::new("/st/qob", 2048)
    }

    #[test]
    fn compose_and_recheck() {
        let query = Invocation { args: s(&["query", "--query_file=/st/q.txt"]), ..Default::default() };
        let main = compose(LaneKind::Main, query.clone(), true, &q()).unwrap();
        assert_eq!(main.startup, s(&["--noblock_for_lock"]));
        let qob = compose(LaneKind::Qob, query, false, &q()).unwrap();
        assert!(qob.args.contains(&"--nokeep_state_after_build".to_string()));
        assert!(qob.startup.contains(&"--output_base=/st/qob".to_string()));
        let build = Invocation { args: s(&["build", "//x"]), ..Default::default() };
        assert!(compose(LaneKind::Qob, build.clone(), false, &q()).unwrap_err().contains("never"));
        assert!(compose(LaneKind::Main, build, false, &q()).is_ok());
        let mut bad = Invocation { args: s(&["query", "//x", "--nokeep_state_after_build"]), ..Default::default() };
        assert!(compose(LaneKind::Main, bad.clone(), true, &q()).unwrap_err().contains("main output base"));
        bad.args.truncate(2);
        assert!(compose(LaneKind::Qob, startup::shutdown(), false, &q()).is_ok());
        assert!(compose(LaneKind::Main, startup::shutdown(), true, &q()).is_ok());
        assert_eq!(qob_dir(Path::new("/st")), PathBuf::from("/st/qob"));
        assert_eq!(name(LaneKind::Qob), "qob");
    }
}
