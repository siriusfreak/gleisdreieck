//! The info pool (S8, docs/DESIGN-v3-daemon.md §5.2, §5.4.3): `clamp(cores/2, 2, 8)` background threads that read,
//! parse (`gd_sync::info::parse_json` / text proto) and reduce (`gd_sync::reduce::reduce`) aspect info files while
//! Bazel still runs; the full `TargetIdeInfo` is dropped before the summary is sent back (D12).

use gd_sync::paths::PathResolver;
use gd_sync::reduce::{self, InfoSummary};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Largest info file read (a single target's info; real ones are a few KiB).
pub const MAX_INFO_BYTES: u64 = 64 << 20;

/// Why one info file could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfoError {
    /// Missing or unreadable.
    Read(String),
    /// Neither IA JSON nor text proto.
    Parse(String),
}

/// Reads, parses and reduces one info file.
pub fn read_summary(path: &str, r: &PathResolver) -> Result<InfoSummary, InfoError> {
    let p = std::path::Path::new(path);
    let len = std::fs::metadata(p).map_err(|e| InfoError::Read(e.to_string()))?.len();
    if len > MAX_INFO_BYTES {
        return Err(InfoError::Read(format!("{len} bytes")));
    }
    let text = std::fs::read_to_string(p).map_err(|e| InfoError::Read(e.to_string()))?;
    let info = if text.trim_start().starts_with('{') {
        gd_sync::info::parse_json(&text)
    } else {
        gd_sync::info::parse_textproto(&text)
    }
    .map_err(InfoError::Parse)?;
    drop(text);
    Ok(reduce::reduce(&info, r))
}

/// One result: (tag, path, summary or error).
pub type Done = (u64, String, Result<InfoSummary, InfoError>);

struct Job {
    tag: u64,
    path: String,
    resolver: Arc<PathResolver>,
}

/// The pool. Dropping it stops the threads (queued files are abandoned).
pub struct InfoPool {
    tx: Option<Sender<Job>>,
    done: Receiver<Done>,
    threads: Vec<JoinHandle<()>>,
    pending: usize,
}

impl InfoPool {
    /// Starts `n` threads (background QoS).
    pub fn new(n: usize) -> std::io::Result<InfoPool> {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let (dtx, done) = std::sync::mpsc::channel::<Done>();
        let rx = Arc::new(Mutex::new(rx));
        let mut threads = Vec::new();
        for i in 0..n.max(1) {
            let rx = rx.clone();
            let dtx = dtx.clone();
            let h = std::thread::Builder::new().name(format!("gd-infos-{i}")).spawn(move || {
                crate::sys::set_background_qos();
                loop {
                    let job = { rx.lock().unwrap_or_else(|e| e.into_inner()).recv() };
                    let Ok(job) = job else { return };
                    let r = read_summary(&job.path, &job.resolver);
                    if dtx.send((job.tag, job.path, r)).is_err() {
                        return;
                    }
                }
            })?;
            threads.push(h);
        }
        Ok(InfoPool { tx: Some(tx), done, threads, pending: 0 })
    }

    /// Queues an info file.
    pub fn submit(&mut self, tag: u64, path: String, resolver: &Arc<PathResolver>) {
        if let Some(tx) = &self.tx
            && tx.send(Job { tag, path, resolver: resolver.clone() }).is_ok()
        {
            self.pending += 1;
        }
    }

    /// Files queued and not yet returned.
    pub fn pending(&self) -> usize {
        self.pending
    }

    /// Results available now.
    pub fn drain(&mut self) -> Vec<Done> {
        let mut out = Vec::new();
        while let Ok(d) = self.done.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            out.push(d);
        }
        out
    }

    /// Waits for every queued file.
    pub fn wait_all(&mut self) -> Vec<Done> {
        let mut out = Vec::new();
        while self.pending > 0 {
            match self.done.recv() {
                Ok(d) => {
                    self.pending -= 1;
                    out.push(d);
                }
                Err(_) => break,
            }
        }
        out
    }
}

impl Drop for InfoPool {
    fn drop(&mut self) {
        self.tx = None;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_in_parallel_and_reports_errors() {
        let d = std::env::temp_dir().join(format!("gd24b-pool-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let r = Arc::new(PathResolver {
            workspace_root: "/w".into(),
            exec_root: "/e".into(),
            output_base: "/o".into(),
            local_repos: Default::default(),
        });
        let mut pool = InfoPool::new(3).unwrap();
        for i in 0..20 {
            let p = d.join(format!("{i}.json"));
            std::fs::write(&p, format!(r#"{{"key":{{"label":"@@//a:t{i}"}},"kind":"genrule"}}"#)).unwrap();
            pool.submit(1, p.to_string_lossy().to_string(), &r);
        }
        std::fs::write(d.join("bad.json"), "{ nope").unwrap();
        pool.submit(2, d.join("bad.json").to_string_lossy().to_string(), &r);
        pool.submit(2, d.join("missing.json").to_string_lossy().to_string(), &r);
        let mut done = pool.drain();
        done.extend(pool.wait_all());
        assert_eq!(done.len(), 22);
        assert_eq!(pool.pending(), 0);
        let ok = done.iter().filter(|d| d.2.is_ok()).count();
        assert_eq!(ok, 20);
        assert!(done.iter().any(|d| matches!(d.2, Err(InfoError::Parse(_)))));
        assert!(done.iter().any(|d| matches!(d.2, Err(InfoError::Read(_)))));
        let _ = std::fs::remove_dir_all(&d);
    }
}
