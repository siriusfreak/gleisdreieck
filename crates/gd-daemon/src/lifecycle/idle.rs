//! Idle exit (docs/DESIGN-v3-daemon.md §3.5): idle = no connected sessions **and** no running or queued job **and**
//! no session disconnected within the last `idle_exit` (default 30 min; the maximum any session asked for in
//! `hello`; `daemon.toml idle_exit_min`; `serve --idle-exit 0` disables). With more than 3 live daemons the least
//! recently active one uses 5 min (S-10).

use crate::config::{DEFAULT_IDLE_EXIT_MIN, LRU_IDLE_EXIT_MIN};
use std::time::Duration;

/// Inputs of the idle decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IdleInput {
    /// Sessions with a connection.
    pub attached: usize,
    /// Jobs running or queued.
    pub busy: bool,
    /// Since the last session lost its connection (`None` = never).
    pub since_last_detach: Option<Duration>,
    /// Since the daemon started (or since the last activity when nothing ever connected).
    pub since_start: Duration,
}

/// Where the idle period comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IdlePolicy {
    /// `serve --idle-exit <min>` (`Some(0)` disables).
    pub cli_min: Option<u32>,
    /// `$GLEISDREIECK_IDLE_EXIT_MS` (tests).
    pub test_ms: Option<u64>,
    /// `daemon.toml idle_exit_min`.
    pub toml_min: Option<u32>,
}

impl IdlePolicy {
    /// The idle period in effect (`None` = never exit). `sessions_max` = the largest `idle_exit_min` sent in
    /// `hello`; `lru_victim` = this is the least recently active of more than 3 daemons.
    pub fn period(&self, sessions_max: Option<u32>, lru_victim: bool) -> Option<Duration> {
        if self.cli_min == Some(0) {
            return None;
        }
        let mut p = match self.test_ms {
            Some(0) => return None,
            Some(ms) => Duration::from_millis(ms),
            None => {
                let base = self.cli_min.or(self.toml_min).unwrap_or(DEFAULT_IDLE_EXIT_MIN);
                Duration::from_secs(60 * u64::from(sessions_max.map_or(base, |s| s.max(base))))
            }
        };
        if lru_victim {
            p = p.min(Duration::from_secs(60 * u64::from(LRU_IDLE_EXIT_MIN)));
        }
        Some(p)
    }
}

/// The daemon should exit now.
pub fn idle_due(i: &IdleInput, period: Option<Duration>) -> bool {
    let Some(p) = period else { return false };
    i.attached == 0 && !i.busy && i.since_last_detach.unwrap_or(i.since_start) >= p
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn periods() {
        let p = IdlePolicy::default();
        assert_eq!(p.period(None, false), Some(30 * MIN));
        assert_eq!(p.period(Some(45), false), Some(45 * MIN));
        assert_eq!(p.period(Some(10), false), Some(30 * MIN), "sessions can only raise it");
        assert_eq!(p.period(Some(45), true), Some(5 * MIN));
        assert_eq!(IdlePolicy { cli_min: Some(0), ..p }.period(Some(45), false), None);
        assert_eq!(IdlePolicy { toml_min: Some(60), ..p }.period(None, false), Some(60 * MIN));
        assert_eq!(IdlePolicy { test_ms: Some(300), ..p }.period(Some(45), false), Some(Duration::from_millis(300)));
        assert_eq!(IdlePolicy { test_ms: Some(0), ..p }.period(None, false), None);
    }

    #[test]
    fn decisions() {
        let p = Some(MIN);
        let idle = IdleInput { since_start: 2 * MIN, ..Default::default() };
        assert!(idle_due(&idle, p));
        assert!(!idle_due(&idle, None));
        assert!(!idle_due(&IdleInput { attached: 1, ..idle }, p));
        assert!(!idle_due(&IdleInput { busy: true, ..idle }, p));
        assert!(!idle_due(&IdleInput { since_last_detach: Some(MIN / 2), ..idle }, p));
        assert!(idle_due(&IdleInput { since_last_detach: Some(MIN), ..idle }, p));
        assert!(!idle_due(&IdleInput { since_start: MIN / 2, ..Default::default() }, p));
    }
}
