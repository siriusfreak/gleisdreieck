//! A typed daemon session for the e2e scenarios (WP31): one [`FrameClient`] connection (the WP27 bench client, which
//! speaks the frozen §4.1 framing), typed calls through the `gd_proto` method catalogue, event polling with
//! `events.poll{wait_ms: 0}` (the plugin's rule, §4.4), and helpers that wait for jobs and the first full T1.

use crate::bench::{FrameClient, RpcClient};
use gd_proto::methods::{self, Method};
use gd_proto::{Event, EventFrame, JobId, Outcome};
use std::path::Path;
use std::time::{Duration, Instant};

/// One connection with a `hello` done.
pub struct Session {
    client: FrameClient,
    /// The `HelloReply` (JSON).
    pub hello: serde_json::Value,
    /// Next event sequence to poll after.
    pub after: u64,
    /// Every event seen on this session (in order).
    pub events: Vec<EventFrame>,
}

/// The outcome of a finished job.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    /// `JobFinished.ok`.
    pub ok: bool,
    /// `JobFinished.outcome`.
    pub outcome: Outcome,
    /// Wall time from the call to `JobFinished`.
    pub secs: f64,
}

impl Session {
    /// Connects to `socket` and says `hello`.
    pub fn connect(socket: &Path) -> Result<Session, String> {
        let (client, hello) = FrameClient::connect(socket)?;
        Ok(Session { client, hello, after: 0, events: Vec::new() })
    }

    /// A string field of `hello.daemon`.
    pub fn daemon_field(&self, key: &str) -> String {
        self.hello.pointer(&format!("/daemon/{key}")).and_then(|v| v.as_str()).unwrap_or_default().to_string()
    }

    /// The daemon's pid.
    pub fn daemon_pid(&self) -> u32 {
        self.hello.pointer("/daemon/pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32
    }

    /// One typed call; an error reply becomes `Err("<method>: <code>: <msg>")`.
    pub fn call<M: Method>(&mut self, p: &M::Params) -> Result<M::Reply, String> {
        let params = serde_json::to_value(p).map_err(|e| format!("{}: params: {e}", M::NAME))?;
        let r = self.client.call(M::NAME, &params, 0)?;
        if let Some((code, msg)) = r.error {
            return Err(format!("{}: {code}: {msg}", M::NAME));
        }
        let v = r.result.unwrap_or(serde_json::Value::Null);
        serde_json::from_value(v).map_err(|e| format!("{}: reply: {e}", M::NAME))
    }

    /// One untyped call (the WP27 bench suite runs on this connection).
    pub fn raw(&mut self, method: &str, params: &serde_json::Value, d: u32) -> Result<crate::bench::Reply, String> {
        self.client.call(method, params, d)
    }

    /// Polls every pending event (several pages if needed); returns the new ones.
    pub fn poll(&mut self) -> Result<Vec<EventFrame>, String> {
        let mut out = Vec::new();
        loop {
            let p = gd_proto::EventsPoll { after: self.after, wait_ms: 0, max_bytes: 200 * 1024 };
            let page = self.call::<methods::EventsPollM>(&p)?;
            let d = gd_proto::decode_events(&page);
            self.after = page.next.max(self.after);
            let more = page.more;
            out.extend(d.frames);
            if !more {
                break;
            }
        }
        self.events.extend(out.iter().cloned());
        Ok(out)
    }

    /// Skips every event queued so far (the next [`Session::poll`] starts after them).
    pub fn drain(&mut self) -> Result<(), String> {
        self.poll().map(|_| ())
    }

    /// Waits for `JobFinished` of `job` (polling every 200 ms).
    pub fn wait_job(&mut self, job: JobId, timeout: Duration) -> Result<Finished, String> {
        let t = Instant::now();
        // The job may already have finished before this call: look at what was seen first.
        loop {
            let seen = self.events.iter().find_map(|f| match &f.ev {
                Event::JobFinished { job: j, ok, outcome, .. } if *j == job => Some((*ok, outcome.clone())),
                _ => None,
            });
            if let Some((ok, outcome)) = seen {
                return Ok(Finished { ok, outcome, secs: t.elapsed().as_secs_f64() });
            }
            if t.elapsed() > timeout {
                return Err(format!("job {job} did not finish within {} s", timeout.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(200));
            self.poll()?;
        }
    }

    /// Waits until `index.stats.t1_complete` and the daemon is not busy indexing; returns the stats.
    pub fn wait_t1(&mut self, root: &str, timeout: Duration) -> Result<gd_proto::IndexStats, String> {
        let t = Instant::now();
        loop {
            let st = self.call::<methods::Status>(&methods::RootRef { root: root.into() })?;
            if st.index.t1_complete
                && st.index.stale_packages == 0
                && !matches!(st.phase, gd_proto::Phase::Indexing { .. })
            {
                return Ok(st.index);
            }
            if t.elapsed() > timeout {
                return Err(format!(
                    "the first full T1 did not complete within {} s ({:?})",
                    timeout.as_secs(),
                    st.phase
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
            self.poll()?;
        }
    }

    /// Every page of a paged method (`page` is set per call by `with_cursor`).
    pub fn all_pages<M, T>(
        &mut self,
        mut with_cursor: impl FnMut(Option<String>) -> M::Params,
        max_pages: usize,
    ) -> Result<Vec<T>, String>
    where
        M: Method<Reply = gd_proto::Page<T>>,
    {
        let mut out = Vec::new();
        let mut cursor = None;
        for _ in 0..max_pages {
            let page = self.call::<M>(&with_cursor(cursor.take()))?;
            if page.restarted && !out.is_empty() {
                return Err(format!("{}: cursor restarted while paging", M::NAME));
            }
            out.extend(page.items);
            match page.next {
                Some(c) => cursor = Some(c),
                None => return Ok(out),
            }
        }
        Err(format!("{}: more than {max_pages} pages", M::NAME))
    }
}

/// The `root.open` of a plugin with the v2.1 default settings (DESIGN.md §3.9, `gd_engine::Settings::default`) and the
/// v3 defaults of §9.3 as the plugin sends them (`plugin/src/daemon/bootstrap.rs`), every grant, trusted. `queryServer`
/// is `main` (§16.6 item 4).
pub fn plugin_root_open(root: &str) -> gd_proto::RootOpen {
    gd_proto::RootOpen {
        root: root.into(),
        trusted: true,
        grants: gd_proto::Grants { bazel: true, bazelisk: true, project_write: true, run_output: true },
        settings: v21_default_settings(),
        pv_override: None,
        written: Default::default(),
    }
}

/// See [`plugin_root_open`].
pub fn v21_default_settings() -> gd_proto::WireSettings {
    gd_proto::WireSettings {
        bazel_program: "auto".into(),
        sync_on_open: "ifNeeded".into(),
        info_source: "auto".into(),
        build_on_sync: false,
        auto_sync: "notify".into(),
        write_eclipse: true,
        write_pyright: true,
        test_output: "all".into(),
        extra_flags: Vec::new(),
        sync_flags: Vec::new(),
        java_debug_port: 5005,
        max_run_configs: 300,
        project_view_file: String::new(),
        file_notes: true,
        engine: "daemon".into(),
        idle_exit_min: 30,
        large_repo_targets: 100_000,
        target_shard_size: 1_000,
        analysis_on_open: "ask".into(),
        allow_bazel_shutdown: "ask".into(),
        index_external_repos: true,
        query_server: "main".into(),
        recent: Vec::new(),
        generated_sources: "auto".into(),
        library_jars: "auto".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{encode_frame, read_frame};
    use serde_json::{Value, json};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    /// A scripted daemon: answers each request with `reply(method, params, n)` (`n` = calls of that method so far);
    /// `Err(code)` becomes an error envelope.
    fn fake(
        sock: &Path,
        reply: impl Fn(&str, &Value, usize) -> Result<Value, String> + Send + 'static,
    ) -> Arc<Mutex<Vec<String>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let l = UnixListener::bind(sock).unwrap();
        let s2 = seen.clone();
        std::thread::spawn(move || {
            let Ok((mut c, _)) = l.accept() else { return };
            let mut counts: std::collections::HashMap<String, usize> = Default::default();
            while let Ok((_, _, id, body)) = read_frame(&mut c) {
                let v: Value = serde_json::from_slice(&body).unwrap();
                let m = v["m"].as_str().unwrap().to_string();
                s2.lock().unwrap().push(m.clone());
                let n = counts.entry(m.clone()).or_default();
                let env = match reply(&m, &v["p"], *n) {
                    Ok(r) => json!({"g": 1, "ag": 0, "e": 0, "r": r}),
                    Err(code) => json!({"g": 1, "ag": 0, "e": 0, "err": {"code": code, "msg": "scripted"}}),
                };
                *n += 1;
                let mut buf = Vec::new();
                encode_frame(4, 0, &[], &mut buf).unwrap(); // an Ack first: the client skips it
                encode_frame(2, id, env.to_string().as_bytes(), &mut buf).unwrap();
                if std::io::Write::write_all(&mut c, &buf).is_err() {
                    return;
                }
            }
        });
        seen
    }

    fn ev(seq: u64, ev: Value) -> Value {
        json!({"seq": seq, "root": null, "ev": ev})
    }

    #[test]
    fn session_calls_polls_waits_and_pages() {
        let dir = std::env::temp_dir().join(format!("gd-wp31-rpc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("d.sock");
        let seen = fake(&sock, |m, p, n| match m {
            "hello" => Ok(json!({"session": 3, "daemon": {"pid": 77, "workspace": "/ws", "runs_dir": "/s/runs"}})),
            "index.stats" => Ok(json!({"targets": 5, "t1_complete": true})),
            "status" => Ok(json!({"phase": {"t": if n == 0 { "Indexing" } else { "Ready" }},
                "index": {"t1_complete": n > 0, "targets": 9}})),
            "sync.start" => Ok(json!(42)),
            "job.cancel" => Err("not_found".into()),
            "events.poll" => match p["after"].as_u64().unwrap() {
                0 => {
                    Ok(json!({"events": [ev(1, json!({"t": "JobStarted", "job": 42})), ev(2, json!({"t": "Mystery"}))],
                    "next": 2, "more": true}))
                }
                2 => Ok(json!({"events": [ev(3, json!({"t": "JobFinished", "job": 42, "ok": true,
                    "outcome": {"t": "Complete"}}))], "next": 3, "more": false})),
                _ => Ok(json!({"events": [], "next": p["after"], "more": false})),
            },
            "target.search" => match p["page"]["cursor"].as_str() {
                None => Ok(json!({"items": [{"target": {"label": "//a:1"}}], "next": "c1"})),
                Some("c1") => Ok(json!({"items": [{"target": {"label": "//a:2"}}], "next": null})),
                _ => Err("bad_params".into()),
            },
            "tree.children" => Ok(json!({"items": [], "next": "again", "restarted": n > 0})),
            _ => Err("unknown_method".into()),
        });
        let mut s = Session::connect(&sock).unwrap();
        assert_eq!(s.daemon_pid(), 77);
        assert_eq!(s.daemon_field("runs_dir"), "/s/runs");
        assert_eq!(s.call::<methods::IndexStatsM>(&methods::NoParams {}).unwrap().targets, 5);
        let e = s.call::<methods::JobCancel>(&methods::JobRef { job: 1 }).unwrap_err();
        assert!(e.contains("job.cancel: not_found"), "{e}");
        let stats = s.wait_t1("/ws", Duration::from_secs(5)).unwrap();
        assert_eq!(stats.targets, 9);
        let job = s.call::<methods::SyncStart>(&Default::default()).unwrap();
        let fin = s.wait_job(job, Duration::from_secs(5)).unwrap();
        assert!(fin.ok && fin.outcome == Outcome::Complete);
        assert_eq!(s.after, 3);
        assert_eq!(s.events.len(), 2, "the unknown event kind is skipped, the others kept");
        assert!(s.wait_job(99, Duration::from_millis(300)).is_err());
        let labels = s
            .all_pages::<methods::TargetSearch, _>(
                |cursor| methods::SearchParams { page: gd_proto::PageReq { cursor, limit: 1 }, ..Default::default() },
                10,
            )
            .unwrap();
        assert_eq!(labels.iter().map(|h| h.target.label.as_str()).collect::<Vec<_>>(), ["//a:1", "//a:2"]);
        let e = s.all_pages::<methods::TreeChildren, _>(|_| Default::default(), 10).unwrap_err();
        assert!(e.contains("restarted") || e.contains("pages"), "{e}");
        let raw = s.raw("index.stats", &json!({}), 0).unwrap();
        assert_eq!(raw.result.unwrap()["targets"], 5);
        assert_eq!(seen.lock().unwrap().first().map(String::as_str), Some("hello"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn plugin_settings_are_the_v21_defaults() {
        let o = plugin_root_open("/w");
        assert!(o.trusted && o.grants.bazel && o.grants.project_write && o.grants.run_output);
        assert_eq!(o.settings.sync_on_open, "ifNeeded");
        assert!(o.settings.write_eclipse && o.settings.write_pyright && o.settings.file_notes);
        assert_eq!((o.settings.java_debug_port, o.settings.max_run_configs), (5005, 300));
        assert_eq!(o.settings.query_server, "main", "§16.6 item 4");
    }
}
