//! Test doubles of the daemon client (docs/DESIGN-v3-daemon.md §13.2): `gd_proto::testkit::ScriptedPeer` /
//! `ScriptedNet` behind the [`Transport`]/[`Net`] seams, a scripted `ensure` child, and helpers to drive hooks with
//! a `MockHost`.

use super::sys::{EnsureChild, Net, Transport};
use gd_proto::testkit::{IpcError, ScriptedNet, ScriptedPeer};
use openidea_plugin::Error;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// Host `Error` of a scripted IPC error.
pub fn host_error(e: IpcError) -> Error {
    match e {
        IpcError::Denied(m) => Error::Denied(m),
        IpcError::NotFound(m) => Error::NotFound(m),
        IpcError::Invalid(m) => Error::Invalid(m),
        IpcError::Cancelled => Error::Cancelled,
        IpcError::Failed(m) => Error::Failed(m),
    }
}

/// A [`Transport`] over a scripted peer. On the virtual clock, time is the peer's (waits advance it).
pub struct PeerTransport {
    /// The peer.
    pub peer: ScriptedPeer,
    /// The peer runs on the virtual clock.
    pub virtual_clock: bool,
    /// Extra virtual time every `read` takes (the host's wake-up latency under CPU load, gate G3-4).
    pub overshoot_ms: Rc<Cell<u64>>,
}

impl Transport for PeerTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.peer.write(bytes).map_err(host_error)
    }
    fn read(&mut self, max_bytes: u32, timeout_ms: u32) -> Result<Vec<u8>, Error> {
        let before = self.peer.now_ms();
        let r = self.peer.read(max_bytes, timeout_ms).map_err(host_error);
        // A read that had to wait (for bytes or its timeout) is woken late; one that found bytes returns at once.
        let waited = self.peer.now_ms() > before || r.as_ref().is_ok_and(Vec::is_empty);
        let extra = self.overshoot_ms.get();
        if extra > 0 && self.virtual_clock && waited {
            self.peer.advance(extra);
        }
        r
    }
    fn close(&mut self) {
        let _ = self.peer.close();
    }
    fn now_us(&self) -> u64 {
        if self.virtual_clock { self.peer.now_ms() * 1000 } else { super::sys::mono_us() }
    }
}

/// What a scripted `ensure` does.
#[derive(Debug, Clone, PartialEq)]
pub enum EnsureScript {
    /// `process.start` fails with this error.
    StartError(Error),
    /// Runs for `polls` `wait(0)` calls, then prints `stdout` and exits with `status`. `on_exit` is applied to the
    /// net (e.g. a daemon starts listening).
    Exit {
        /// `wait(0)` calls before the exit.
        polls: u32,
        /// Printed stdout.
        stdout: String,
        /// Exit status.
        status: i32,
        /// The socket name that starts listening at the exit (a default daemon).
        listen: Option<String>,
    },
    /// The host kills it (window closed): `wait` fails.
    Killed,
}

#[derive(Default)]
struct NetState {
    starts: Vec<Vec<String>>,
    scripts: VecDeque<EnsureScript>,
    connects: Vec<String>,
    factory: Option<Rc<dyn Fn() -> ScriptedPeer>>,
}

/// A [`Net`] over a [`ScriptedNet`] with scripted `ensure` runs.
#[derive(Clone)]
pub struct TestNet {
    /// Socket names → daemons.
    pub net: ScriptedNet,
    /// Peers run on the virtual clock.
    pub virtual_clock: bool,
    /// Extra virtual time of every `read` on its connections ([`PeerTransport::overshoot_ms`]).
    pub overshoot_ms: Rc<Cell<u64>>,
    state: Rc<RefCell<NetState>>,
}

impl TestNet {
    /// A net on the virtual clock, installed as the thread's seam.
    pub fn install() -> Self {
        let t =
            TestNet { net: ScriptedNet::new(), virtual_clock: true, overshoot_ms: Rc::default(), state: Rc::default() };
        super::sys::set_net(Some(Rc::new(t.clone())));
        t
    }

    /// Queues what the next `ensure` start does.
    pub fn script_ensure(&self, s: EnsureScript) {
        self.state.borrow_mut().scripts.push_back(s);
    }

    /// `ensure` argv of every start.
    pub fn starts(&self) -> Vec<Vec<String>> {
        self.state.borrow().starts.clone()
    }

    /// Socket names connected to (successfully or not).
    pub fn connects(&self) -> Vec<String> {
        self.state.borrow().connects.clone()
    }

    /// Daemons created for `listen` scripts use this factory (default: a default peer).
    pub fn set_factory(&self, f: impl Fn() -> ScriptedPeer + 'static) {
        self.state.borrow_mut().factory = Some(Rc::new(f));
    }

    /// The newest connection's peer.
    pub fn last_peer(&self) -> Option<ScriptedPeer> {
        self.net.connections().last().map(|(_, p)| p.clone())
    }
}

struct ScriptedChild {
    script: EnsureScript,
    polls: u32,
    net: TestNet,
    done: bool,
}

impl EnsureChild for ScriptedChild {
    fn wait0(&mut self) -> Result<(String, Option<i32>), Error> {
        if self.done {
            return Ok((String::new(), Some(0)));
        }
        match &self.script {
            EnsureScript::Killed => Err(Error::Failed("process ended".into())),
            EnsureScript::StartError(_) => Ok((String::new(), Some(1))),
            EnsureScript::Exit { polls, stdout, status, listen } => {
                if self.polls < *polls {
                    self.polls += 1;
                    return Ok((String::new(), None));
                }
                self.done = true;
                if let Some(name) = listen {
                    let f = self.net.state.borrow().factory.clone();
                    match f {
                        Some(f) => {
                            let peer = f();
                            self.net.net.listen(name, move || peer.clone());
                        }
                        None => self.net.net.listen(name, ScriptedPeer::default),
                    }
                }
                Ok((stdout.clone(), Some(*status)))
            }
        }
    }
    fn kill(&mut self) {
        self.done = true;
    }
}

impl Net for TestNet {
    fn connect(&self, name: &str) -> Result<Box<dyn Transport>, Error> {
        self.state.borrow_mut().connects.push(name.to_string());
        let peer = self.net.connect(name).map_err(host_error)?;
        Ok(Box::new(PeerTransport { peer, virtual_clock: self.virtual_clock, overshoot_ms: self.overshoot_ms.clone() }))
    }
    fn start_ensure(&self, argv: &[String]) -> Result<Box<dyn EnsureChild>, Error> {
        let script = {
            let mut s = self.state.borrow_mut();
            s.starts.push(argv.to_vec());
            s.scripts.pop_front().unwrap_or(EnsureScript::Exit {
                polls: 0,
                stdout: r#"{"ok":false,"code":"starting","retry_ms":250}"#.into(),
                status: 3,
                listen: None,
            })
        };
        if let EnsureScript::StartError(e) = &script {
            return Err(e.clone());
        }
        Ok(Box::new(ScriptedChild { script, polls: 0, net: self.clone(), done: false }))
    }
    fn now_us(&self) -> u64 {
        super::sys::mono_us()
    }
}

/// A connection over `peer` (virtual clock).
pub fn conn_with(peer: ScriptedPeer) -> (super::conn::DaemonConn, ScriptedPeer) {
    let t = PeerTransport { peer: peer.clone(), virtual_clock: true, overshoot_ms: Rc::default() };
    (super::conn::DaemonConn::new(Box::new(t)), peer)
}

/// A client after a completed handshake over `peer` (virtual clock): `hello` sent and its reply applied.
pub fn ready_client(peer: ScriptedPeer) -> super::client::Client {
    let (conn, _) = conn_with(peer);
    let client = super::client::Client::new(conn);
    let mut b = super::conn::IpcBudget::command();
    client.with(|c| {
        let hello = super::bootstrap::hello_params(None, 30);
        let id = c.send::<gd_proto::methods::HelloM>(&hello, super::client::Purpose::Wait, &mut b).unwrap();
        c.collect(&mut b, Some(id));
        let reply = c.take::<gd_proto::methods::HelloM>(id).unwrap().unwrap();
        if let Some(conn) = c.conn.as_mut() {
            conn.set_max_unacked(reply.limits.max_unacked);
        }
        c.key = gd_proto::paths::hash12(&reply.daemon.workspace);
        c.hello = Some(reply);
    });
    client
}
