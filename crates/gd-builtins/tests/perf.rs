//! Timing test (`scripts/perf.sh gd-builtins`): the first `builtins()` call ≤ 150 ms in native release (DESIGN §2.4.4);
//! asserts 3× the budget and prints the measured value. Its own test binary, so no other test warms the cache.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Instant;

#[test]
#[ignore = "timing test, run by scripts/perf.sh"]
fn perf_first_builtins_call() {
    let t = Instant::now();
    let b = gd_builtins::builtins("9.3.0");
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "perf_first_builtins_call: builtins(\"9.3.0\") first call {ms:.1} ms ({} functions; budget 150 ms)",
        b.len()
    );
    assert!(b.len() > 150);
    assert!(ms <= 450.0, "{ms} ms > 3 × 150 ms");

    // Completion over the warm cache (an editor call): far below the 500 ms editor limit.
    let t = Instant::now();
    let c = gd_builtins::complete::function_candidates(b, gd_builtins::Env::Build, true);
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    println!("perf_first_builtins_call: BUILD statement completion {ms:.1} ms ({} items)", c.len());
    assert!(ms <= 150.0, "{ms} ms");
}
