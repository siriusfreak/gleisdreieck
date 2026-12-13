//! A minimal stdio LSP client for the self-check ([`super::selfcheck`]): starts a language server the IDE installed,
//! headless, against the generated model, and asks it what a user would (diagnostics of a file, a definition).
//! Content-Length framing, one reader thread; server requests (`workspace/configuration`,
//! `client/registerCapability`, `window/workDoneProgress/create`) are answered with neutral replies.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// One running server.
pub struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next: u64,
    /// `publishDiagnostics` per URI (latest).
    pub diags: std::collections::HashMap<String, Vec<Value>>,
    /// When diagnostics last arrived per URI.
    pub diag_at: std::collections::HashMap<String, Instant>,
    /// `window/showMessage` / `logMessage` texts of type Error/Warning (bounded).
    pub messages: Vec<(u64, String)>,
}

fn uri_of(path: &str) -> String {
    let mut s = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// `file://` URI of an absolute path (percent-encoded).
pub fn file_uri(path: &str) -> String {
    uri_of(path)
}

/// The path of a `file://` URI (`None` for other schemes).
pub fn uri_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        let hex =
            b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (c, hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

impl Client {
    /// Starts `cmd` in `root` and sends `initialize` (+ `initialized`). `init` = initializationOptions.
    pub fn start(mut cmd: Command, root: &str, init: Value, timeout: Duration) -> Result<Client, String> {
        cmd.current_dir(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| format!("cannot start: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("gd-selfcheck-lsp".into())
            .spawn(move || {
                let mut r = BufReader::new(stdout);
                loop {
                    let mut len = 0usize;
                    loop {
                        let mut line = String::new();
                        match r.read_line(&mut line) {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                        let t = line.trim();
                        if t.is_empty() {
                            break;
                        }
                        if let Some(v) = t.strip_prefix("Content-Length:") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut buf = vec![0u8; len];
                    if r.read_exact(&mut buf).is_err() {
                        return;
                    }
                    if let Ok(v) = serde_json::from_slice::<Value>(&buf)
                        && tx.send(v).is_err()
                    {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let mut c = Client {
            child,
            stdin,
            rx,
            next: 1,
            diags: Default::default(),
            diag_at: Default::default(),
            messages: Vec::new(),
        };
        let uri = uri_of(root);
        let name = gd_core::paths::file_name(root).to_string();
        let caps = json!({
            "workspace": {"configuration": true, "workspaceFolders": true,
                          "didChangeWatchedFiles": {"dynamicRegistration": true}},
            "textDocument": {"synchronization": {"didSave": true}, "definition": {"linkSupport": true},
                             "publishDiagnostics": {"relatedInformation": true}},
            "window": {"workDoneProgress": true}
        });
        c.request(
            "initialize",
            json!({"processId": std::process::id(), "rootUri": uri, "rootPath": root,
                   "workspaceFolders": [{"uri": uri, "name": name}], "capabilities": caps,
                   "initializationOptions": init, "locale": "en"}),
            timeout,
        )?;
        c.notify("initialized", json!({}));
        Ok(c)
    }

    fn send(&mut self, v: &Value) {
        let body = v.to_string();
        let _ = write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len());
        let _ = self.stdin.flush();
    }

    /// A notification.
    pub fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn handle(&mut self, v: &Value) {
        let method = v.get("method").and_then(Value::as_str).unwrap_or("");
        if let Some(id) = v.get("id").filter(|_| !method.is_empty()) {
            // A server request: neutral answers.
            let result = match method {
                "workspace/configuration" => {
                    let n = v.pointer("/params/items").and_then(Value::as_array).map_or(1, Vec::len);
                    Value::Array(vec![Value::Null; n])
                }
                _ => Value::Null,
            };
            let id = id.clone();
            self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
            return;
        }
        match method {
            "textDocument/publishDiagnostics" => {
                if let Some(uri) = v.pointer("/params/uri").and_then(Value::as_str) {
                    let d = v.pointer("/params/diagnostics").and_then(Value::as_array).cloned().unwrap_or_default();
                    self.diags.insert(uri.to_string(), d);
                    self.diag_at.insert(uri.to_string(), Instant::now());
                }
            }
            "window/showMessage" | "window/logMessage" => {
                let ty = v.pointer("/params/type").and_then(Value::as_u64).unwrap_or(4);
                if ty <= 2 && self.messages.len() < 50 {
                    let m = v.pointer("/params/message").and_then(Value::as_str).unwrap_or("");
                    self.messages.push((ty, m.chars().take(400).collect()));
                }
            }
            _ => {}
        }
    }

    /// Processes incoming messages for up to `d`.
    pub fn pump(&mut self, d: Duration) {
        let end = Instant::now() + d;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(v) => self.handle(&v),
                Err(_) => return,
            }
        }
    }

    /// A request; the result (`Err` with the server's error message or a timeout).
    pub fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let end = Instant::now() + timeout;
        loop {
            let left = end.checked_duration_since(Instant::now()).ok_or_else(|| format!("{method}: timed out"))?;
            match self.rx.recv_timeout(left) {
                Ok(v) => {
                    if v.get("id").and_then(Value::as_u64) == Some(id) && v.get("method").is_none() {
                        if let Some(e) = v.get("error") {
                            return Err(e.get("message").and_then(Value::as_str).unwrap_or("error").to_string());
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                    self.handle(&v);
                }
                Err(RecvTimeoutError::Timeout) => return Err(format!("{method}: timed out")),
                Err(RecvTimeoutError::Disconnected) => return Err(format!("{method}: the server exited")),
            }
        }
    }

    /// Opens a document.
    pub fn open(&mut self, path: &str, language: &str, text: &str) -> String {
        let uri = uri_of(path);
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": language, "version": 1, "text": text}}),
        );
        uri
    }

    /// Waits until `uri` got diagnostics and none came for `settle`, or `max` passed; the errors (severity 1).
    pub fn settled_errors(&mut self, uri: &str, settle: Duration, max: Duration) -> Option<Vec<Value>> {
        let end = Instant::now() + max;
        while Instant::now() < end {
            self.pump(Duration::from_millis(500));
            if let Some(at) = self.diag_at.get(uri)
                && at.elapsed() >= settle
            {
                break;
            }
        }
        let d = self.diags.get(uri)?;
        Some(d.iter().filter(|x| x.get("severity").and_then(Value::as_u64).unwrap_or(1) == 1).cloned().collect())
    }

    /// `shutdown` + `exit`, then kills the process.
    pub fn stop(mut self) {
        let _ = self.request("shutdown", Value::Null, Duration::from_secs(5));
        self.notify("exit", Value::Null);
        std::thread::sleep(Duration::from_millis(200));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The definition target URIs of a `textDocument/definition` result.
pub fn locations(v: &Value) -> Vec<String> {
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Null => Vec::new(),
        o => vec![o],
    };
    items
        .into_iter()
        .filter_map(|x| x.get("targetUri").or_else(|| x.get("uri")).and_then(Value::as_str).map(str::to_string))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_round_trip() {
        let p = "/a b/c%d/é.java";
        assert_eq!(uri_path(&file_uri(p)).as_deref(), Some(p));
        assert_eq!(uri_path("jar:file:///x"), None);
        assert_eq!(locations(&json!([{"uri": "file:///a"}, {"targetUri": "file:///b"}])), ["file:///a", "file:///b"]);
        assert_eq!(locations(&json!({"uri": "file:///a"})), ["file:///a"]);
        assert!(locations(&Value::Null).is_empty());
    }
}
