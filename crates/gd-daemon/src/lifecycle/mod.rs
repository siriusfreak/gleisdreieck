//! `ensure`, lock, idle exit, upgrade re-exec, journal, crash loop, registry (docs/DESIGN-v3-daemon.md §3.3–§3.7).
//! Owner: WP22.

pub mod aliases;
pub mod cli;
pub mod crashloop;
pub mod ensure;
pub mod idle;
pub mod journal;
pub mod lock;
pub mod log;
pub mod memory;
pub mod registry;
pub mod selfupdate;
pub mod serve;
pub mod upgrade;

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};

/// splitmix64 finaliser.
pub fn mix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// `n` random bytes from `/dev/urandom` (fallback: time, pid and a counter through splitmix64).
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_ok();
    if !ok {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        let mut s = t ^ (u64::from(std::process::id()) << 32) ^ COUNTER.fetch_add(1, Ordering::Relaxed);
        for chunk in buf.chunks_mut(8) {
            s = mix64(s);
            for (b, v) in chunk.iter_mut().zip(s.to_le_bytes()) {
                *b = v;
            }
        }
    }
    buf
}

/// `n` random bytes as lowercase hex (resume tokens: 16 bytes = 128 bits, E-36).
pub fn random_hex(n: usize) -> String {
    random_bytes(n).iter().map(|b| format!("{b:02x}")).collect()
}

/// A random `u64`.
pub fn random_u64() -> u64 {
    let b = random_bytes(8);
    let mut a = [0u8; 8];
    for (d, s) in a.iter_mut().zip(b) {
        *d = s;
    }
    u64::from_le_bytes(a)
}

/// Writes `bytes` to `path` atomically (temp file + rename) with mode 0600.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_data()?;
    drop(f);
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn randomness_and_atomic_writes() {
        let a = random_hex(16);
        assert_eq!(a.len(), 32);
        assert_ne!(a, random_hex(16));
        assert_ne!(random_u64(), random_u64());
        assert_ne!(mix64(1), mix64(2));
        let d = std::env::temp_dir().join(format!("gdd-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("x.json");
        write_atomic(&p, b"1").unwrap();
        write_atomic(&p, b"22").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"22");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temp files left");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
