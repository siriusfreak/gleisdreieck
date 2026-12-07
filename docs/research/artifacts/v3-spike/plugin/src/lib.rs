//! WP19 day-1 host spike plugin (docs/reports/v3-spike.md). Commands:
//! - `ipc {op, …}`: one IPC probe, timed with `std::time::Instant` (WASI monotonic clock); returns JSON.
//! - `launch {sock}`: arms timer `spike.launch` (250 ms); the timer `process.start`s `gd-spike-launcher` and polls the
//!   child with `wait(0)` from timer `spike.poll` every 250 ms; results go to host storage (`spike.launch`).
//! - `status`: activation counter and stored results (survive instance rebuilds).

use openidea_plugin::host::{self, Child, Command, Connection};
use openidea_plugin::{Context, Error, Event, Invocation, LogLevel, Plugin, register_plugin};
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Default)]
struct Spike {
    child: Option<Child>,
    launch_started: Option<Instant>,
    polls: Vec<Value>,
    sock: String,
}

fn log(msg: &str) {
    host::log(LogLevel::Info, &format!("gdspike: {msg}"));
}

fn us(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn err(e: Error) -> Value {
    json!(format!("{e}"))
}

fn store(key: &str, v: &Value) {
    let _ = host::storage::set(key, &v.to_string());
}

impl Spike {
    fn ipc(&mut self, arg: &Value) -> Value {
        let op = arg["op"].as_str().unwrap_or("");
        let path = arg["path"].as_str().unwrap_or("~/.cache/gleisdreieck/run/spike-echo.sock").to_string();
        let t = Instant::now();
        let conn = match host::ipc_connect(&path) {
            Ok(c) => c,
            Err(e) => return json!({"op": op, "connect_ok": false, "connect_err": err(e), "connect_us": us(t)}),
        };
        let connect_us = us(t);
        let mut out = match op {
            "echo" => echo(&conn, arg["bytes"].as_u64().unwrap_or(200) as usize, arg["rounds"].as_u64().unwrap_or(100)),
            "empty-read" => empty_read(&conn, arg),
            "write-block" => write_block(&conn, arg),
            "sink" => {
                // One large write to a peer that reads continuously (no echo): how long a 256 KiB/1 MiB write takes.
                let _ = conn.write(b"MODE sink\n");
                let n = arg["bytes"].as_u64().unwrap_or(1 << 20) as usize;
                let data = vec![b'z'; n];
                let mut rows = Vec::new();
                for _ in 0..arg["rounds"].as_u64().unwrap_or(5) {
                    let t = Instant::now();
                    let r = conn.write(&data);
                    rows.push(json!({"us": us(t), "err": r.err().map(err)}));
                }
                json!({"bytes": n, "writes": rows})
            }
            "read-past-deadline" => {
                // A read whose timeout exceeds the call budget: the host clamps it to remaining() and the instance
                // traps at the deadline (no unwind grace for IPC).
                let _ = conn.write(b"MODE silent\n");
                let t = Instant::now();
                let r = conn.read(1024, arg["timeout_ms"].as_u64().unwrap_or(60_000) as u32);
                json!({"read_len": r.as_ref().map(|v| v.len()).ok(), "read_err": r.err().map(err), "read_us": us(t)})
            }
            _ => json!({"error": "unknown op"}),
        };
        out["op"] = json!(op);
        out["path"] = json!(path);
        out["connect_us"] = json!(connect_us);
        let _ = conn.close();
        out
    }
}

fn read_exact(conn: &Connection, n: usize, timeout_ms: u32) -> (usize, u32) {
    let mut got = 0usize;
    let mut reads = 0u32;
    while got < n {
        match conn.read((n - got).min(1 << 20) as u32, timeout_ms) {
            Ok(v) if !v.is_empty() => {
                got += v.len();
                reads += 1;
            }
            _ => break,
        }
    }
    (got, reads)
}

fn echo(conn: &Connection, bytes: usize, rounds: u64) -> Value {
    let _ = conn.write(b"MODE echo\n");
    let payload = vec![b'x'; bytes];
    let mut samples: Vec<u64> = Vec::new();
    let mut reads_total = 0u32;
    let mut short = 0u32;
    for _ in 0..rounds {
        let t = Instant::now();
        if conn.write(&payload).is_err() {
            break;
        }
        let (got, reads) = read_exact(conn, bytes, 50);
        reads_total += reads;
        if got < bytes {
            short += 1;
        }
        samples.push(us(t));
    }
    samples.sort_unstable();
    let pct = |p: f64| samples.get(((samples.len() as f64 - 1.0) * p).round() as usize).copied().unwrap_or(0);
    json!({"rounds": samples.len(), "bytes": bytes, "rtt_us_p50": pct(0.5), "rtt_us_p99": pct(0.99),
           "rtt_us_max": samples.last().copied().unwrap_or(0), "reads_per_round": f64::from(reads_total) / samples.len().max(1) as f64,
           "short_rounds": short})
}

/// Empty-read semantics: a read with no data returns empty after the timeout; after the server closes the
/// connection, reads return empty immediately (EOF looks like a timeout of 0 ms).
fn empty_read(conn: &Connection, arg: &Value) -> Value {
    let close_after = arg["close_after_ms"].as_u64().unwrap_or(150);
    let _ = conn.write(format!("MODE close-after {close_after}\n").as_bytes());
    let mut rows = Vec::new();
    for timeout in [20u32, 20, 300, 20, 20, 5, 5] {
        let t = Instant::now();
        let r = conn.read(1024, timeout);
        rows.push(json!({"timeout_ms": timeout, "len": r.as_ref().map(|v| v.len()).ok(), "err": r.err().map(err), "us": us(t)}));
    }
    let t = Instant::now();
    let w = conn.write(b"after-close\n");
    json!({"reads": rows, "write_after_close_err": w.err().map(err), "write_after_close_us": us(t)})
}

/// Writes `chunk` bytes repeatedly to a server that never reads, logging every write: the write that no longer
/// fits the socket buffer blocks until the call deadline (H19).
fn write_block(conn: &Connection, arg: &Value) -> Value {
    let _ = conn.write(b"MODE silent\n");
    let chunk = arg["chunk"].as_u64().unwrap_or(4096) as usize;
    let max = arg["max_bytes"].as_u64().unwrap_or(64 << 20) as usize;
    let data = vec![b'y'; chunk];
    let mut total = 0usize;
    let t0 = Instant::now();
    while total < max {
        let t = Instant::now();
        let r = conn.write(&data);
        let dt = us(t);
        if dt > 2_000 || total < 64 * 1024 || total % (64 * 1024) == 0 {
            log(&format!("write-block: total={total} write_us={dt} ok={}", r.is_ok()));
        }
        match r {
            Ok(()) => total += chunk,
            Err(e) => return json!({"written": total, "write_err": err(e), "elapsed_us": us(t0)}),
        }
    }
    json!({"written": total, "elapsed_us": us(t0)})
}

impl Plugin for Spike {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        let n = host::storage::get("spike.activations").ok().flatten().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let _ = host::storage::set("spike.activations", &(n + 1).to_string());
        log(&format!("activate #{}", n + 1));
        Ok(())
    }

    fn run_command(&mut self, id: &str, _ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        let arg: Value = arg.and_then(|a| serde_json::from_str(a).ok()).unwrap_or(json!({}));
        match id {
            "ipc" => {
                let t = Instant::now();
                let mut v = self.ipc(&arg);
                v["command_us"] = json!(us(t));
                log(&format!("ipc result {v}"));
                Ok(Some(v.to_string()))
            }
            "launch" => {
                self.sock = arg["sock"].as_str().unwrap_or("").to_string();
                self.polls.clear();
                host::schedule("spike.launch", 250)?;
                Ok(Some("{\"scheduled\":true}".into()))
            }
            "status" => {
                let get = |k: &str| host::storage::get(k).ok().flatten();
                let v = json!({
                    "activations": get("spike.activations"),
                    "launch": get("spike.launch").and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                    "child_live": self.child.is_some(),
                });
                Ok(Some(v.to_string()))
            }
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        for e in events {
            match e {
                Event::Timer(id) if id == "spike.launch" => {
                    let cmd = Command::new("gd-spike-launcher").args(["ensure", "--sock", &self.sock, "--deadline-ms", "3000"]);
                    let t = Instant::now();
                    let r = host::start(&cmd, None);
                    let start_us = us(t);
                    log(&format!("launch: process.start took {start_us} us ok={}", r.is_ok()));
                    match r {
                        Ok(c) => {
                            self.child = Some(c);
                            self.launch_started = Some(Instant::now());
                            let _ = host::schedule("spike.poll", 250);
                        }
                        Err(e) => store("spike.launch", &json!({"start_err": err(e), "start_us": start_us})),
                    }
                    self.polls.push(json!({"start_us": start_us}));
                }
                Event::Timer(id) if id == "spike.poll" => {
                    let Some(child) = self.child.as_ref() else { continue };
                    let t = Instant::now();
                    let r = child.wait(0);
                    let wait_us = us(t);
                    let since_ms = self.launch_started.map_or(0, |s| s.elapsed().as_millis() as u64);
                    match r {
                        Ok(chunk) => {
                            self.polls.push(json!({"since_ms": since_ms, "wait0_us": wait_us, "status": chunk.status,
                                                    "stdout": chunk.stdout, "stderr": chunk.stderr}));
                            if chunk.status.is_some() {
                                store("spike.launch", &json!({"polls": self.polls}));
                                log(&format!("launch done: {}", json!(self.polls)));
                                self.child = None;
                            } else {
                                let _ = host::schedule("spike.poll", 250);
                            }
                        }
                        Err(e) => {
                            self.polls.push(json!({"since_ms": since_ms, "wait0_us": wait_us, "err": err(e)}));
                            store("spike.launch", &json!({"polls": self.polls}));
                            self.child = None;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

register_plugin!(Spike);
