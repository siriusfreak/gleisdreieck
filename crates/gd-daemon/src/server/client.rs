//! A blocking client over the daemon socket: used by the CLI subcommands (`ensure`, `stop`, `status`, `index`) and by
//! tests and benchmarks. It answers nothing itself; `Ack` frames are recorded, pushed events queued, replies to other
//! ids stashed until asked for.

use gd_proto::frame::{self, Frame, FrameDecoder, FrameKind};
use gd_proto::methods::{self, Method};
use gd_proto::{ClientInfo, ClientKind, EventFrame, Hello, HelloReply, PROTO, ProtoError, ReplyMeta, RpcError};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// Default wait for a reply.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// A client-side failure.
#[derive(Debug)]
pub enum ClientError {
    /// Socket error.
    Io(std::io::Error),
    /// Undecodable frame or reply.
    Proto(String),
    /// The daemon answered with an error.
    Rpc(RpcError),
    /// No reply in time.
    Timeout,
    /// The daemon closed the connection.
    Closed,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Io(e) => write!(f, "{e}"),
            ClientError::Proto(e) => write!(f, "protocol: {e}"),
            ClientError::Rpc(e) => write!(f, "{:?}: {}", e.code, e.msg),
            ClientError::Timeout => write!(f, "timed out"),
            ClientError::Closed => write!(f, "connection closed by the daemon"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        ClientError::Io(e)
    }
}

impl From<ProtoError> for ClientError {
    fn from(e: ProtoError) -> Self {
        match e {
            ProtoError::Rpc(r) => ClientError::Rpc(r),
            other => ClientError::Proto(other.to_string()),
        }
    }
}

/// A connection to a daemon.
pub struct Client {
    stream: UnixStream,
    dec: FrameDecoder,
    next_id: u64,
    pending: HashMap<u64, Frame>,
    /// Pushed events (sessions with `push`).
    pub events: VecDeque<EventFrame>,
    /// Newest `Ack` value.
    pub last_ack: u64,
    /// Bytes written.
    pub written: u64,
    closed: bool,
}

impl Client {
    /// Connects to the socket at `path`.
    pub fn connect(path: &Path) -> std::io::Result<Client> {
        let stream = UnixStream::connect(path)?;
        Ok(Client::from_stream(stream))
    }

    /// Wraps a connected stream.
    pub fn from_stream(stream: UnixStream) -> Client {
        Client {
            stream,
            dec: FrameDecoder::new(frame::MAX_FRAME),
            next_id: 1,
            pending: HashMap::new(),
            events: VecDeque::new(),
            last_ack: 0,
            written: 0,
            closed: false,
        }
    }

    /// The underlying stream.
    pub fn stream(&self) -> &UnixStream {
        &self.stream
    }

    /// `hello` with the current protocol.
    pub fn hello(&mut self, kind: ClientKind, client: &str, push: bool) -> Result<HelloReply, ClientError> {
        let h = Hello {
            proto: PROTO,
            client: ClientInfo {
                kind,
                version: client.to_string(),
                build_id: crate::config::BUILD_ID.to_string(),
                api: String::new(),
                instance: format!("{}-{}", std::process::id(), crate::lifecycle::random_hex(4)),
            },
            resume: None,
            idle_exit_min: 0,
            push,
        };
        self.call::<methods::HelloM>(&h)
    }

    /// Sends a request of `M`; returns its id.
    pub fn send<M: Method>(&mut self, p: &M::Params) -> Result<u64, ClientError> {
        self.send_with::<M>(p, 0, 0)
    }

    /// Sends with an explicit deadline `d` and reply limit `x`.
    pub fn send_with<M: Method>(&mut self, p: &M::Params, d: u32, x: u32) -> Result<u64, ClientError> {
        self.send_named(M::NAME, p, d, x)
    }

    /// Sends a request by method name (unknown-method probes, tests).
    pub fn send_named<P: Serialize + ?Sized>(&mut self, name: &str, p: &P, d: u32, x: u32) -> Result<u64, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut out = Vec::new();
        gd_proto::encode_request_named(name, id, p, d, x, &mut out)?;
        self.write_raw(&out)?;
        Ok(id)
    }

    /// Writes raw bytes (fault injection).
    pub fn write_raw(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    /// Reads until the response to `id` arrives.
    pub fn wait_reply(&mut self, id: u64, timeout: Duration) -> Result<Frame, ClientError> {
        let end = Instant::now() + timeout;
        loop {
            if let Some(f) = self.pending.remove(&id) {
                return Ok(f);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ClientError::Timeout);
            }
            self.pump(left)?;
        }
    }

    /// Decodes a response frame as the reply of `M`.
    pub fn decode<M: Method>(f: &Frame) -> Result<(ReplyMeta, M::Reply), ClientError> {
        let (meta, r) = gd_proto::decode_reply_payload::<M>(&f.payload)?;
        Ok((meta, r?))
    }

    /// Sends and waits (default timeout).
    pub fn call<M: Method>(&mut self, p: &M::Params) -> Result<M::Reply, ClientError> {
        self.call_meta::<M>(p, DEFAULT_TIMEOUT).map(|(_, r)| r)
    }

    /// Sends and waits; returns the reply meta too.
    pub fn call_meta<M: Method>(
        &mut self,
        p: &M::Params,
        timeout: Duration,
    ) -> Result<(ReplyMeta, M::Reply), ClientError> {
        let id = self.send::<M>(p)?;
        let f = self.wait_reply(id, timeout)?;
        Self::decode::<M>(&f)
    }

    /// Waits for a pushed event.
    pub fn next_event(&mut self, timeout: Duration) -> Result<EventFrame, ClientError> {
        let end = Instant::now() + timeout;
        loop {
            if let Some(e) = self.events.pop_front() {
                return Ok(e);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ClientError::Timeout);
            }
            self.pump(left)?;
        }
    }

    /// Reads whatever arrives within `timeout` (at least one read); `Closed` on EOF.
    pub fn pump(&mut self, timeout: Duration) -> Result<(), ClientError> {
        if self.closed {
            return Err(ClientError::Closed);
        }
        self.stream.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
        let mut buf = [0u8; 64 * 1024];
        match self.stream.read(&mut buf) {
            Ok(0) => {
                self.closed = true;
                return Err(ClientError::Closed);
            }
            Ok(n) => self.dec.push(buf.get(..n).unwrap_or_default()),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                self.closed = true;
                return Err(ClientError::Closed);
            }
            Err(e) => return Err(e.into()),
        }
        while let Some(f) = self.dec.next_frame().map_err(|e| ClientError::Proto(e.to_string()))? {
            match f.header.kind {
                FrameKind::Ack => self.last_ack = self.last_ack.max(f.header.id),
                FrameKind::Event => {
                    if let Ok(e) = serde_json::from_slice::<EventFrame>(&f.payload) {
                        self.events.push_back(e);
                    }
                }
                _ => {
                    self.pending.insert(f.header.id, f);
                }
            }
        }
        Ok(())
    }

    /// Reads until the daemon closes the connection (or `timeout`); `true` on EOF.
    pub fn wait_closed(&mut self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            match self.pump(end.saturating_duration_since(Instant::now())) {
                Err(ClientError::Closed) | Err(ClientError::Io(_)) => return true,
                _ => {}
            }
        }
        false
    }
}
