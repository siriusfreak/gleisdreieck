//! gd-store tests: unit-level API tests, the `TargetIndex` oracle (§12.1 WP21 acceptance), failpoint crash tests, the
//! build peak regressions (`peak`) and the `perf_*` benchmarks.

pub(crate) mod util;

mod api;
mod crash;
mod oracle;
mod owners_perf;
mod peak;
mod perf;
mod review;
mod round1;
mod round3;

use crate::*;
use std::time::{Duration, Instant};

#[test]
fn cancel_token() {
    let t = CancelToken::new();
    assert_eq!(t.check(), Ok(()));
    t.cancel();
    assert_eq!(t.check(), Err(StoreError::Cancelled));
    let past = Instant::now().checked_sub(Duration::from_millis(1)).unwrap_or_else(Instant::now);
    assert_eq!(CancelToken::with_deadline(past).check(), Err(StoreError::Deadline));
    let future = Instant::now() + Duration::from_secs(60);
    assert_eq!(CancelToken::with_deadline(future).check(), Ok(()));
}

#[test]
fn snapshot_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Snapshot>();
    assert_send_sync::<std::sync::Arc<Snapshot>>();
    assert_send_sync::<CancelToken>();
    assert_send_sync::<Store>();
    assert_send_sync::<BaseBuilder>();
    assert_eq!(CompactionPolicy::default().patch_threshold_targets, 5000);
}
