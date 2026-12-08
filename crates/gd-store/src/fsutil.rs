//! File-system helpers: positioned reads, atomic writes (`tmp` + fsync + rename + fsync(dir)), and failpoints
//! (§5.6.5).

use crate::StoreError;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

pub(crate) fn io_at(path: &Path, e: std::io::Error) -> StoreError {
    StoreError::Io(format!("{}: {e}", path.display()))
}

/// Reads exactly `buf.len()` bytes at `off`.
#[cfg(unix)]
pub(crate) fn read_exact_at(f: &File, buf: &mut [u8], off: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, off)
}

/// Reads exactly `buf.len()` bytes at `off`.
#[cfg(windows)]
pub(crate) fn read_exact_at(f: &File, mut buf: &mut [u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_read(buf, off)?;
        if n == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
        }
        buf = &mut buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Tests that do not exercise durability (the oracle) skip fsync on their thread.
    pub(crate) static NO_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn skip_sync() -> bool {
    #[cfg(test)]
    let skip = NO_SYNC.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let skip = false;
    skip
}

/// `fsync` (all data and metadata).
pub(crate) fn fsync(f: &File) -> std::io::Result<()> {
    if skip_sync() { Ok(()) } else { f.sync_all() }
}

/// `fdatasync`.
pub(crate) fn fdatasync(f: &File) -> std::io::Result<()> {
    if skip_sync() { Ok(()) } else { f.sync_data() }
}

/// fsync of a directory (makes renames durable). Best effort where directories cannot be opened.
pub(crate) fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        if skip_sync() {
            return Ok(());
        }
        let d = File::open(dir).map_err(|e| io_at(dir, e))?;
        d.sync_all().map_err(|e| io_at(dir, e))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Writes `bytes` to `dir/name` atomically: `name.tmp`, fsync, rename, fsync(dir). `fp` prefixes the failpoint
/// names of the steps (`<fp>.tmp`, `<fp>.rename`).
pub(crate) fn write_atomic(dir: &Path, name: &str, bytes: &[u8], fp: &str) -> Result<(), StoreError> {
    let tmp = dir.join(format!("{name}.tmp"));
    {
        let mut f = File::create(&tmp).map_err(|e| io_at(&tmp, e))?;
        f.write_all(bytes).map_err(|e| io_at(&tmp, e))?;
        fsync(&f).map_err(|e| io_at(&tmp, e))?;
    }
    fail(&format!("{fp}.tmp"))?;
    let dst = dir.join(name);
    fs::rename(&tmp, &dst).map_err(|e| io_at(&dst, e))?;
    fail(&format!("{fp}.rename"))?;
    sync_dir(dir)
}

/// A buffered file writer that counts bytes and fsyncs on `finish`.
pub(crate) struct OutFile {
    w: std::io::BufWriter<File>,
    pub(crate) len: u64,
    path: std::path::PathBuf,
}

impl OutFile {
    pub(crate) fn create(path: &Path) -> Result<Self, StoreError> {
        let f = OpenOptions::new().write(true).create(true).truncate(true).open(path).map_err(|e| io_at(path, e))?;
        Ok(OutFile { w: std::io::BufWriter::with_capacity(1 << 20, f), len: 0, path: path.to_path_buf() })
    }

    pub(crate) fn put(&mut self, b: &[u8]) -> Result<(), StoreError> {
        self.len += b.len() as u64;
        self.w.write_all(b).map_err(|e| io_at(&self.path, e))
    }

    pub(crate) fn u32(&mut self, v: u32) -> Result<(), StoreError> {
        self.put(&v.to_le_bytes())
    }

    pub(crate) fn u64(&mut self, v: u64) -> Result<(), StoreError> {
        self.put(&v.to_le_bytes())
    }

    /// Appends the content of another file (streamed).
    pub(crate) fn append_file(&mut self, src: &Path) -> Result<(), StoreError> {
        let mut f = File::open(src).map_err(|e| io_at(src, e))?;
        let n = std::io::copy(&mut f, &mut self.w).map_err(|e| io_at(&self.path, e))?;
        self.len += n;
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<(), StoreError> {
        let path = self.path.clone();
        let f = self.w.into_inner().map_err(|e| io_at(&path, e.into_error()))?;
        fsync(&f).map_err(|e| io_at(&path, e))
    }
}

/// Reads a whole file.
pub(crate) fn read_all(path: &Path) -> Result<Vec<u8>, StoreError> {
    fs::read(path).map_err(|e| io_at(path, e))
}

/// Removes a directory tree, ignoring "not found".
pub(crate) fn remove_dir(path: &Path) -> Result<(), StoreError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_at(path, e)),
    }
}

/// Removes a file, ignoring "not found".
pub(crate) fn remove_file(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_at(path, e)),
    }
}

// ------------------------------------------------------------------------------------------------ failpoints

#[cfg(any(test, feature = "failpoints"))]
pub(crate) mod fp {
    use std::cell::RefCell;

    thread_local! {
        /// (armed name or `"*"` = the n-th failpoint of any name, remaining hits before it fires).
        static ARMED: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
        static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn arm(name: &str, nth: u64) {
        ARMED.with(|a| *a.borrow_mut() = Some((name.to_string(), nth)));
    }

    pub(crate) fn disarm() {
        ARMED.with(|a| *a.borrow_mut() = None);
    }

    pub(crate) fn take_seen() -> Vec<String> {
        SEEN.with(|s| std::mem::take(&mut *s.borrow_mut()))
    }

    pub(crate) fn hit(name: &str) -> bool {
        SEEN.with(|s| s.borrow_mut().push(name.to_string()));
        ARMED.with(|a| {
            let mut a = a.borrow_mut();
            let fire = match a.as_mut() {
                Some((n, left)) if n == name || n == "*" => {
                    if *left == 0 {
                        true
                    } else {
                        *left -= 1;
                        false
                    }
                }
                _ => false,
            };
            if fire {
                *a = None;
            }
            fire
        })
    }
}

/// A failpoint: under `cfg(test)` or feature `failpoints`, an armed name makes the step fail with
/// `StoreError::Io("failpoint <name>")`, leaving the disk exactly as a crash at that point would.
#[inline]
pub(crate) fn fail(name: &str) -> Result<(), StoreError> {
    #[cfg(any(test, feature = "failpoints"))]
    if fp::hit(name) {
        return Err(StoreError::Io(format!("failpoint {name}")));
    }
    let _ = name;
    Ok(())
}

/// A test's observer of [`trace`] phases.
#[cfg(test)]
pub(crate) type TraceHook = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    /// Called with every [`trace`] phase on this thread (tests observe what exists on disk at each build phase).
    pub(crate) static TRACE_HOOK: std::cell::RefCell<Option<TraceHook>> = const { std::cell::RefCell::new(None) };
}

/// Trace of build phases: the [`TRACE_HOOK`] of tests; with `GD_STORE_TRACE` set, the process RSS and, on macOS, the
/// physical footprint (`GD_STORE_TRACE_DIR`: also the bytes below that directory; `GD_STORE_TRACE=3`: by file name,
/// `=2`: the `footprint` categories, `=t`: the time since the previous phase only).
#[inline]
pub(crate) fn trace(phase: &str) {
    #[cfg(test)]
    TRACE_HOOK.with(|h| {
        if let Some(f) = h.borrow_mut().as_mut() {
            f(phase);
        }
    });
    #[cfg(test)]
    if std::env::var_os("GD_STORE_TRACE").is_some() {
        // Time since the previous trace line, excluding the time taken by the memory probes below.
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let dt = LAST.lock().ok().and_then(|l| *l).map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3);
        // `GD_STORE_TRACE=t`: times only (no `ps`/`footprint` processes).
        let (rss, fp) = if std::env::var("GD_STORE_TRACE").is_ok_and(|v| v == "t") {
            (0.0, 0.0)
        } else {
            crate::tests::util::mem_mib()
        };
        let dir = std::env::var_os("GD_STORE_TRACE_DIR").map(std::path::PathBuf::from);
        let disk = dir
            .as_deref()
            .map(|d| format!(", disk {:.0} MB", crate::tests::util::tree_bytes(d) as f64 / 1e6))
            .unwrap_or_default();
        println!("TRACE {phase}: +{dt:.0} ms, rss {rss:.0} MiB, footprint {fp:.0} MiB{disk}");
        if std::env::var("GD_STORE_TRACE").is_ok_and(|v| v == "3")
            && let Some(d) = dir.as_deref()
        {
            for (k, v) in crate::tests::util::tree_breakdown(d) {
                println!("    {k}: {:.0} MB", v as f64 / 1e6);
            }
        }
        if std::env::var("GD_STORE_TRACE").is_ok_and(|v| v == "2")
            && let Ok(o) =
                std::process::Command::new("footprint").args(["-p", &std::process::id().to_string()]).output()
        {
            for l in String::from_utf8_lossy(&o.stdout).lines().skip(5).take(6) {
                println!("    {l}");
            }
        }
        if let Ok(mut l) = LAST.lock() {
            *l = Some(std::time::Instant::now());
        }
    }
    let _ = phase;
}
