//! `log/daemon.log` (docs/DESIGN-v3-daemon.md §5.11): 0600, rotated at 8 MiB into `daemon.log.1` (2 × 8 MiB). One
//! line per request-class summary per minute, every job, every error with an id; never environment variables or
//! file contents. Before [`init`] (tests, CLI) lines go nowhere unless `GD_LOG_STDERR` is set.

use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Rotation size.
pub const ROTATE_BYTES: u64 = 8 << 20;

struct LogFile {
    path: PathBuf,
    file: std::fs::File,
    size: u64,
}

static LOG: OnceLock<Mutex<Option<LogFile>>> = OnceLock::new();
static LINE_ID: AtomicU64 = AtomicU64::new(1);

fn slot() -> &'static Mutex<Option<LogFile>> {
    LOG.get_or_init(|| Mutex::new(None))
}

fn open(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path)
}

/// Starts logging to `path` (append). `redirect_stderr`: also point fd 2 there (panic messages).
pub fn init(path: &Path, redirect_stderr: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = open(path)?;
    let size = file.metadata().map_or(0, |m| m.len());
    if redirect_stderr {
        let _ = crate::sys::redirect_stderr(&file);
    }
    *slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(LogFile { path: path.to_path_buf(), file, size });
    Ok(())
}

/// `YYYY-MM-DD HH:MM:SS.mmm` (UTC) of `ms` since the epoch.
pub fn timestamp(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}.{:03}", rem / 3600, (rem / 60) % 60, rem % 60, ms % 1000)
}

/// Logs one line; returns its id (quoted in `Internal` errors).
pub fn line(msg: &str) -> u64 {
    let id = LINE_ID.fetch_add(1, Ordering::Relaxed);
    let text = format!("{} [{id}] {}\n", timestamp(crate::config::now_ms()), msg.replace('\n', " | "));
    let mut g = slot().lock().unwrap_or_else(|e| e.into_inner());
    match g.as_mut() {
        Some(l) => {
            if l.size + text.len() as u64 > ROTATE_BYTES {
                let old = l.path.with_extension("log.1");
                let _ = std::fs::rename(&l.path, &old);
                if let Ok(f) = open(&l.path) {
                    let _ = crate::sys::redirect_stderr(&f);
                    l.file = f;
                    l.size = 0;
                }
            }
            if l.file.write_all(text.as_bytes()).is_ok() {
                l.size += text.len() as u64;
            }
        }
        None => {
            if std::env::var_os("GD_LOG_STDERR").is_some() {
                eprint!("{text}");
            }
        }
    }
    id
}

/// A page of the log file starting at byte `offset` (`daemon.log` RPC), at most `max` bytes, cut at a UTF-8
/// boundary. Offsets past the end (the file was rotated) restart at 0.
pub fn read_page(path: &Path, offset: u64, max: usize) -> std::io::Result<gd_proto::TextPage> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = if offset > len { 0 } else { offset };
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; max.min((len - start) as usize)];
    f.read_exact(&mut buf)?;
    // Cut at a character boundary.
    let valid = match std::str::from_utf8(&buf) {
        Ok(_) => buf.len(),
        Err(e) => e.valid_up_to().max(if e.error_len().is_some() { buf.len() } else { 0 }),
    };
    buf.truncate(valid);
    let next = start + buf.len() as u64;
    Ok(gd_proto::TextPage { text: String::from_utf8_lossy(&buf).into_owned(), next, eof: next >= len })
}

/// The last `bytes` of a file (crash diagnostics).
pub fn tail(path: &Path, bytes: u64) -> String {
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(bytes)));
    let mut s = Vec::new();
    let _ = f.read_to_end(&mut s);
    String::from_utf8_lossy(&s).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00.000");
        assert_eq!(timestamp(1_765_065_600_123), "2025-12-07 00:00:00.123");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29 00:00:00.000");
    }

    #[test]
    fn pages() {
        let d = std::env::temp_dir().join(format!("gdd-log-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("daemon.log");
        std::fs::write(&p, "abc\nüx\n").unwrap();
        let a = read_page(&p, 0, 5).unwrap();
        assert_eq!(a.text, "abc\n");
        assert!(!a.eof);
        let b = read_page(&p, a.next, 100).unwrap();
        assert_eq!(b.text, "üx\n");
        assert!(b.eof);
        assert_eq!(read_page(&p, 999, 3).unwrap().text, "abc");
        assert_eq!(tail(&p, 4), "üx\n");
        assert!(read_page(&d.join("missing"), 0, 1).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
