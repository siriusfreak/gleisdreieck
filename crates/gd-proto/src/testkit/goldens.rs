//! Protocol goldens (docs/DESIGN-v3-daemon.md §4.11): `fixtures/proto/<version>/` keeps the request, reply, error and
//! event payloads of every released version forever. The current version's files are generated from [`super::samples`]
//! ([`current`]; written with `GD_PROTO_BLESS=1 cargo test -p gd-proto goldens`); every version's files are checked
//! against the current types by the compatibility harness ([`crate::compat`]).
//!
//! Layout of `<version>/`: `requests/<name>.json` (request payload `{"m","d","x","p"}`), `replies/<name>.json`
//! (response payload `{"g","ag","e","r"}`; `<name>` = `<method>` or `<method>~<variant>`), `errors/<code>.json`
//! (error response), `events/<seq>-<Kind>.json` (one `EventFrame`), `bootstrap.json` (the frozen bootstrap frames, hex,
//! byte-exact) and `ensure.json` (the frozen `ensure` argv and lines).

use super::samples;
use crate::frame::{FrameKind, encode, encode_ack};
use crate::methods::{self as m, Method};
use crate::{PROTO, ReplyMeta};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Meta fields stamped on the reply goldens.
pub const META: ReplyMeta = ReplyMeta { g: 42, ag: 7, e: 118 };

/// What a golden file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A request payload (plugin → daemon).
    Request,
    /// A response payload with `r` (daemon → plugin).
    Reply,
    /// A response payload with `err`.
    Error,
    /// One event frame (an `EventsPage.events` item).
    Event,
}

/// One golden.
#[derive(Debug, Clone, PartialEq)]
pub struct Golden {
    /// Protocol version directory (`0.1`).
    pub version: String,
    /// Kind.
    pub kind: Kind,
    /// File stem.
    pub name: String,
    /// Method (requests: `m`; replies: the name before `~`).
    pub method: Option<String>,
    /// The JSON.
    pub json: Value,
}

impl Golden {
    /// The payload as it goes on the wire (compact JSON).
    pub fn payload(&self) -> Vec<u8> {
        serde_json::to_vec(&self.json).unwrap_or_default()
    }
}

/// `fixtures/proto` of this repository.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/proto")
}

/// The current version's directory name (`0.1`).
pub fn current_version() -> String {
    format!("{}.{}", PROTO.major, PROTO.minor)
}

/// Every version directory under `root`, sorted by (major, minor).
pub fn versions(root: &Path) -> Result<Vec<String>, String> {
    let mut v: Vec<(u32, u32, String)> = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter_map(|n| {
            let (a, b) = n.split_once('.')?;
            Some((a.parse().ok()?, b.parse().ok()?, n.clone()))
        })
        .collect();
    v.sort();
    Ok(v.into_iter().map(|(_, _, n)| n).collect())
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn json_files(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| Some((p.file_stem()?.to_str()?.to_string(), p.clone())))
        .collect();
    out.sort();
    Ok(out)
}

/// Every request/reply/error/event golden of `version` under `root`.
pub fn load(root: &Path, version: &str) -> Result<Vec<Golden>, String> {
    let dir = root.join(version);
    let mut out = Vec::new();
    for (sub, kind) in
        [("requests", Kind::Request), ("replies", Kind::Reply), ("errors", Kind::Error), ("events", Kind::Event)]
    {
        for (name, path) in json_files(&dir.join(sub))? {
            let json = read_json(&path)?;
            let method = match kind {
                Kind::Request => json.get("m").and_then(Value::as_str).map(str::to_string),
                Kind::Reply => Some(name.split('~').next().unwrap_or_default().to_string()),
                Kind::Error | Kind::Event => None,
            };
            out.push(Golden { version: version.to_string(), kind, name, method, json });
        }
    }
    Ok(out)
}

/// `bootstrap.json` / `ensure.json` of `version`, if present.
pub fn load_extra(root: &Path, version: &str, file: &str) -> Result<Option<Value>, String> {
    let p = root.join(version).join(file);
    if p.is_file() { read_json(&p).map(Some) } else { Ok(None) }
}

/// The request payload JSON of a params sample (`d` = the class deadline, `x` = 0 = class default).
pub fn request_json(method: &str, params: &Value) -> Value {
    let d = crate::compat::method_info(method).map_or(0, |m| m.class.budget().server_deadline_ms);
    json!({"m": method, "d": d, "x": 0, "p": params})
}

/// The response payload JSON of a reply sample.
pub fn reply_json(r: &Value) -> Value {
    json!({"g": META.g, "ag": META.ag, "e": META.e, "r": r})
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The frozen bootstrap frames (hex of header + payload), byte-exact.
pub fn bootstrap() -> Result<Value, String> {
    let e = |x: crate::ProtoError| x.to_string();
    let reqs = samples::requests();
    let reps = samples::replies();
    let find = |list: &[samples::Sample], n: &str| list.iter().find(|s| s.0 == n).map(|s| s.2.clone());
    let hello: crate::Hello =
        serde_json::from_value(find(&reqs, m::HelloM::NAME).unwrap_or_default()).map_err(|x| x.to_string())?;
    let hello_reply: crate::HelloReply =
        serde_json::from_value(find(&reps, m::HelloM::NAME).unwrap_or_default()).map_err(|x| x.to_string())?;
    let mut hello_req = Vec::new();
    crate::encode_request::<m::HelloM>(1, &hello, 800, 0, &mut hello_req).map_err(e)?;
    let mut hello_rep = Vec::new();
    crate::encode_reply::<m::HelloM>(1, META, 0, &hello_reply, &mut hello_rep).map_err(e)?;
    let mut ping_req = Vec::new();
    crate::encode_request::<m::Ping>(2, &m::NoParams {}, 0, 0, &mut ping_req).map_err(e)?;
    let mut ping_rep = Vec::new();
    crate::encode_reply::<m::Ping>(2, META, 0, &m::Pong { now_ms: 1_765_000_000_123 }, &mut ping_rep).map_err(e)?;
    let mut shut_req = Vec::new();
    let shut = m::ShutdownParams { reason: crate::ShutdownReason::User, force: true };
    crate::encode_request::<m::DaemonShutdown>(3, &shut, 0, 0, &mut shut_req).map_err(e)?;
    let mut shut_rep = Vec::new();
    crate::encode_reply::<m::DaemonShutdown>(3, META, 0, &(), &mut shut_rep).map_err(e)?;
    let mut ack = Vec::new();
    encode_ack(4096, &mut ack);
    let mut ev = Vec::new();
    let first = samples::events().into_iter().next().unwrap_or_default();
    crate::encode_event(&first, &mut ev).map_err(e)?;
    let mut editor = Vec::new();
    encode(FrameKind::Response, crate::frame::FLAG_EDITOR, 0x0102_0304_0506_0708, b"{}", &mut editor)
        .map_err(|x| x.to_string())?;
    Ok(json!({
        "hello_request": hex(&hello_req),
        "hello_reply": hex(&hello_rep),
        "ping_request": hex(&ping_req),
        "ping_reply": hex(&ping_rep),
        "shutdown_request": hex(&shut_req),
        "shutdown_reply": hex(&shut_rep),
        "ack_4096": hex(&ack),
        "event_push": hex(&ev),
        "editor_reply_flags": hex(&editor),
    }))
}

/// The frozen `ensure` argv and lines.
pub fn ensure() -> Value {
    use crate::ensure::{EnsureCode, EnsureLine, argv};
    let ok = EnsureLine {
        ok: true,
        socket: Some("/Users/u/.cache/gleisdreieck/run/1a2b3c4d5e6f.sock".into()),
        alias: Some("/Users/u/.cache/gleisdreieck/run/9f8e7d6c5b4a.sock".into()),
        workspace: Some("/src/mono".into()),
        pid: Some(4242),
        version: Some("3.0.0".into()),
        proto: Some(crate::ProtoVersion { major: 1, minor: 0 }),
        started: Some(true),
        upgrade_pending: Some(false),
        ..Default::default()
    };
    let starting = EnsureLine { retry_ms: Some(250), ..EnsureLine::error(EnsureCode::Starting, "starting") };
    let other = EnsureLine { host: Some("host-b".into()), ..EnsureLine::error(EnsureCode::OtherHost, "other host") };
    let running = EnsureLine {
        pid: Some(77),
        state_dir: Some("/x/state".into()),
        ..EnsureLine::error(EnsureCode::AlreadyRunning, "already running")
    };
    let long = EnsureLine { limit: Some(54), ..EnsureLine::error(EnsureCode::PathTooLong, "HOME too long") };
    json!({
        "argv": argv("/src/mono/app", 0, "openidea/0.3.0", 3000),
        "lines": [ok.to_line(), starting.to_line(), other.to_line(), running.to_line(), long.to_line()],
    })
}

/// The current version's golden files: relative path → JSON.
pub fn current() -> Result<Vec<(String, Value)>, String> {
    let mut out = Vec::new();
    for (name, method, p) in samples::requests() {
        out.push((format!("requests/{name}.json"), request_json(method, &p)));
    }
    for (name, _, r) in samples::replies() {
        out.push((format!("replies/{name}.json"), reply_json(&r)));
    }
    for (code, err) in samples::errors() {
        let e = serde_json::to_value(&err).map_err(|x| x.to_string())?;
        out.push((format!("errors/{code}.json"), json!({"g": META.g, "ag": META.ag, "e": META.e, "err": e})));
    }
    for ev in samples::events() {
        let v = serde_json::to_value(&ev).map_err(|x| x.to_string())?;
        out.push((format!("events/{}-{}.json", ev.seq, ev.ev.tag()), v));
    }
    out.push(("bootstrap.json".into(), bootstrap()?));
    out.push(("ensure.json".into(), ensure()));
    Ok(out)
}

/// Pretty JSON + newline (the on-disk form).
pub fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).map(|s| s + "\n").unwrap_or_default()
}

/// Writes [`current`] to `root/<current version>/` (replacing the directory's files of the four kinds).
pub fn bless(root: &Path) -> Result<(), String> {
    let dir = root.join(current_version());
    for sub in ["requests", "replies", "errors", "events"] {
        let d = dir.join(sub);
        if d.is_dir() {
            std::fs::remove_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    for (rel, v) in current()? {
        let p = dir.join(&rel);
        std::fs::write(&p, pretty(&v)).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}
