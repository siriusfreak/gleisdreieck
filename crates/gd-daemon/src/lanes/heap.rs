//! Heap policy helpers (docs/DESIGN-v3-daemon.md §5.3.5, §5.3.6): the `qob` heap default and the probe's output
//! buffer. The policy itself (when to probe, > 70 % → shut `qob` down / ask or restart main per
//! `allowBazelShutdown`) lives in the state machine (`sched.rs`).

use super::runner::Sink;
use std::sync::Mutex;

/// Upper bound of the `qob` heap (§5.3.6: `min(25 % RAM, 8 GiB)`).
pub const QOB_HEAP_CAP_MIB: u64 = 8 * 1024;
/// `qob` heap when the machine's memory is unknown (macOS: the daemon may not run `sysctl`, §8.3, and reading
/// `hw.memsize` needs a `sys` call; see docs/reports/wp22b-lanes.md).
pub const QOB_HEAP_FALLBACK_MIB: u64 = 4 * 1024;

/// `MemTotal` of `/proc/meminfo` in bytes (Linux); `None` elsewhere.
pub fn total_ram_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_meminfo(&text)
}

fn parse_meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib.saturating_mul(1024))
}

/// The `qob` heap: `daemon.toml qob_heap_mib`, else `min(25 % RAM, 8 GiB)`, else [`QOB_HEAP_FALLBACK_MIB`].
pub fn qob_heap_mib(configured: Option<u64>, total_ram: Option<u64>) -> u64 {
    if let Some(m) = configured.filter(|m| *m > 0) {
        return m;
    }
    match total_ram {
        Some(b) => (b / 4 / (1024 * 1024)).clamp(512, QOB_HEAP_CAP_MIB),
        None => QOB_HEAP_FALLBACK_MIB,
    }
}

/// Collects a small stdout (heap probes; capped at 64 KiB).
#[derive(Debug, Default)]
pub struct Buffer {
    bytes: Mutex<Vec<u8>>,
}

impl Buffer {
    /// The collected text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes.lock().unwrap_or_else(|e| e.into_inner())).to_string()
    }
}

impl Sink for Buffer {
    fn stdout(&self, chunk: &[u8]) {
        let mut b = self.bytes.lock().unwrap_or_else(|e| e.into_inner());
        let room = (64 * 1024usize).saturating_sub(b.len());
        b.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
    }

    fn stderr_line(&self, _line: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_defaults() {
        assert_eq!(qob_heap_mib(Some(3000), Some(64 << 30)), 3000);
        assert_eq!(qob_heap_mib(Some(0), None), QOB_HEAP_FALLBACK_MIB);
        assert_eq!(qob_heap_mib(None, Some(64 << 30)), 8192, "capped at 8 GiB");
        assert_eq!(qob_heap_mib(None, Some(16 << 30)), 4096, "25 %");
        assert_eq!(qob_heap_mib(None, Some(1 << 30)), 512, "floor");
        assert_eq!(parse_meminfo("MemTotal:       16314284 kB\nMemFree: 1 kB\n"), Some(16314284 * 1024));
        assert_eq!(parse_meminfo("nothing"), None);
        let _ = total_ram_bytes();
        let b = Buffer::default();
        b.stdout(b"used-heap-size-after-gc: 1MB\n");
        b.stdout(&vec![b'x'; 70 * 1024]);
        assert!(b.text().starts_with("used-heap"));
        assert_eq!(b.text().len(), 64 * 1024);
    }
}
