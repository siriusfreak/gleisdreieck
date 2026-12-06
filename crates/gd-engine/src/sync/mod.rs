//! Sync state machines (docs/DESIGN.md §4.1–§4.2, §4.10; WP11b): the quick sync (§4.2.1), the full sync S0–S11
//! (§4.2.2), the partial sync with snapshot merge (§4.2.4), info-source selection (§4.2.3) and the re-open
//! `syncOnOpen = ifNeeded` check (§4.1).
//!
//! Every sync is one [`SyncJob`] (an engine [`Job`](crate::engine::job::Job)): a linear state machine whose Bazel
//! steps are single processes run by the engine core and whose CPU steps (S8 info reads, S8b package reads, S9 shards)
//! are sliced across ticks. Mapping of hirschgarten's sync (hirschgarten-sync.md §7–§10, `ProjectSyncTask.kt`):
//!
//! | Step | Here |
//! |---|---|
//! | S1 project view | [`view`] (`gd_projectview::{locate, load, derived_patterns}`) |
//! | S2 `bazel info`, version, prefix, `.bazelignore` | `job.rs` + [`view::package_prefix`] |
//! | S2b options probe | `job.rs` (`gd_bazel_cli::options_probe`, BEP `optionsParsed`) |
//! | S3 gazelle, S4 quick-sync query | `job.rs`, [`query`] |
//! | S5 repo mapping / rule-set inputs, S8a local repositories | [`repos`] (HG `RepoMapping.kt`) |
//! | S6 aspect, S7 sync build | `job.rs` (`gd_sync::{rulesets, aspect}`, `gd_bazel_cli::sync_build`) |
//! | S8 infos, S8b index and model | [`infos`] |
//! | S9 commit, runconfigs, S11 diagnostics, onboarding | [`commit`], [`diags`] |
//!
//! Per-root session data shared between sync jobs (options probe, last quick-sync query, last aspect configuration,
//! "a full sync is between S3 and S9") lives in [`SyncSession`]; the engine keeps one per project and hands it to
//! every sync job it creates ([`job_for`]).

pub(crate) mod commit;
mod diags;
mod infos;
mod job;
mod query;
mod repos;
mod session;
mod view;

#[cfg(test)]
mod tests;

/// S10 seam: `crate::model_write::SYNC_WRITER` (WP11c) is passed to every sync job.
pub(crate) use job::ModelWriter;
pub(crate) use job::{Mode, SyncJob};
pub(crate) use session::SessionRef;

use crate::Request;
use crate::engine::job::Job;

/// Capability name that makes the engine use a small stand-in for `gd_sync::model` (only compiled with the `fake`
/// feature or in unit tests; never granted by a real host). `gd_sync::model` is a WP0 stub until WP8c lands.
#[cfg(any(test, feature = "fake"))]
pub const FAKE_MODEL_CAPABILITY: &str = "gd-test:fake-model";

/// The sync job for a sync [`Request`] (`QuickSync`, `Sync`, `SyncPatterns`); `None` for any other request.
/// `Err` = invalid request (e.g. an empty or unparsable pattern list).
pub(crate) fn job_for(r: &Request, session: &SessionRef) -> Option<Result<Box<dyn Job>, String>> {
    let mode = match r {
        Request::QuickSync => Mode::Quick,
        Request::Sync { build } => Mode::Full { build: *build },
        Request::SyncPatterns { patterns, build } => match validate_patterns(patterns) {
            Ok(patterns) => Mode::Partial { patterns, build: *build },
            Err(e) => return Some(Err(e)),
        },
        _ => return None,
    };
    Some(Ok(Box::new(SyncJob::new(mode, session.clone(), Some(crate::model_write::SYNC_WRITER)))))
}

/// The job queued by `syncOnOpen = ifNeeded` when the last committed sync was complete (§4.1 re-open): runs
/// `bazel info` and continues as a full sync only when `execution_root` or `release` changed.
pub(crate) fn if_needed_job(build: bool, session: &SessionRef) -> Box<dyn Job> {
    Box::new(SyncJob::new(Mode::IfNeeded { build }, session.clone(), Some(crate::model_write::SYNC_WRITER)))
}

/// Trims the patterns of a partial sync and checks them (`gd_label::patterns::parse_pattern`); at least one include.
fn validate_patterns(patterns: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for p in patterns {
        let t = p.trim();
        if t.is_empty() {
            continue;
        }
        gd_label::patterns::parse_pattern(t).map_err(|e| format!("invalid target pattern '{t}': {e:?}"))?;
        if !out.iter().any(|o: &String| o == t) {
            out.push(t.to_string());
        }
    }
    if !out.iter().any(|p| !p.starts_with('-')) {
        return Err("no target pattern to sync".into());
    }
    Ok(out)
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn patterns_are_validated() {
        let v = |a: &[&str]| validate_patterns(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(v(&[" //a/... ", "//a/...", "", "-//a/b/..."]).unwrap(), vec!["//a/...", "-//a/b/..."]);
        assert!(v(&[]).is_err());
        assert!(v(&["-//a/..."]).is_err());
        assert!(v(&["@"]).is_err());
    }

    #[test]
    fn job_for_maps_sync_requests_only() {
        let s = SessionRef::default();
        assert!(job_for(&Request::QuickSync, &s).is_some_and(|j| j.is_ok()));
        assert!(job_for(&Request::Sync { build: true }, &s).is_some_and(|j| j.is_ok()));
        let bad = Request::SyncPatterns { patterns: vec![], build: false };
        assert!(job_for(&bad, &s).is_some_and(|j| j.is_err()));
        assert!(job_for(&Request::WriteModel, &s).is_none());
    }
}
