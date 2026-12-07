//! Host seams of the daemon client (docs/DESIGN-v3-daemon.md §13.2): the only place that calls `host::ipc_connect`
//! and `host::start` for the daemon. Tests replace them per thread with [`set_net`] (a `ScriptedNet` adapter and a
//! scripted `ensure` child) and the wall clock with [`set_now_ms`].
//!
//! Two clocks are used, never mixed:
//! - [`Transport::now_us`]: the **monotonic** clock of a connection (`std::time::Instant`, the WASI monotonic clock in
//!   the plugin). Every IPC wait is measured with it (§4.5, §6.0 rule 1).
//! - [`now_ms`]: wall-clock milliseconds since the epoch for schedules (backoff, crash-loop windows, notifications);
//!   `crate::hostio::now_ms` in production.

use openidea_plugin::{Error, host};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

/// One host `ipc` connection (§6.0). Implementations must behave like the host: `read` returns what is available up to
/// `max_bytes`, waits at most `timeout_ms`, and returns an empty vector on timeout **and** on EOF.
pub trait Transport {
    /// Host `connection.write` (≤ 1 MiB; the caller keeps writes within the flow-control credit, §4.6).
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error>;
    /// Host `connection.read(max_bytes, timeout_ms)`.
    fn read(&mut self, max_bytes: u32, timeout_ms: u32) -> Result<Vec<u8>, Error>;
    /// Host `connection.close` (errors ignored).
    fn close(&mut self);
    /// Monotonic microseconds of this connection's clock (IPC waits are measured with it).
    fn now_us(&self) -> u64;
}

/// A started `gleisdreieck-daemon ensure` (host `process.start` child, §3.3).
pub trait EnsureChild {
    /// `child.wait(0)`: stdout printed since the last call, and the exit status once it ended.
    fn wait0(&mut self) -> Result<(String, Option<i32>), Error>;
    /// Ends it (the host also ends it when the instance goes away).
    fn kill(&mut self);
}

/// Connects and starts processes (the host, or a test double).
pub trait Net {
    /// Host `ipc.connect(name)`.
    fn connect(&self, name: &str) -> Result<Box<dyn Transport>, Error>;
    /// Host `process.start(gleisdreieck-daemon, argv)` (never blocks; §3.3).
    fn start_ensure(&self, argv: &[String]) -> Result<Box<dyn EnsureChild>, Error>;
    /// Monotonic microseconds (charged for `connect`).
    fn now_us(&self) -> u64;
}

/// Monotonic microseconds since the first call in this instance.
pub fn mono_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// [`Transport`] over an SDK connection.
pub struct HostTransport {
    conn: Option<host::Connection>,
}

impl Transport for HostTransport {
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        match &self.conn {
            Some(c) => c.write(bytes),
            None => Err(Error::NotFound("IPC connection".into())),
        }
    }
    fn read(&mut self, max_bytes: u32, timeout_ms: u32) -> Result<Vec<u8>, Error> {
        match &self.conn {
            Some(c) => c.read(max_bytes, timeout_ms),
            None => Err(Error::NotFound("IPC connection".into())),
        }
    }
    fn close(&mut self) {
        if let Some(c) = self.conn.take() {
            let _ = c.close();
        }
    }
    fn now_us(&self) -> u64 {
        mono_us()
    }
}

/// [`EnsureChild`] over an SDK child.
pub struct HostChild {
    child: host::Child,
}

impl EnsureChild for HostChild {
    fn wait0(&mut self) -> Result<(String, Option<i32>), Error> {
        let c = self.child.wait(0)?;
        Ok((c.stdout, c.status))
    }
    fn kill(&mut self) {
        let _ = self.child.kill();
    }
}

/// The real host.
pub struct HostNet;

impl Net for HostNet {
    fn connect(&self, name: &str) -> Result<Box<dyn Transport>, Error> {
        host::ipc_connect(name).map(|c| Box::new(HostTransport { conn: Some(c) }) as Box<dyn Transport>)
    }
    fn start_ensure(&self, argv: &[String]) -> Result<Box<dyn EnsureChild>, Error> {
        let cmd = host::Command::new(gd_proto::ensure::LAUNCHER).args(argv);
        host::start(&cmd, None).map(|child| Box::new(HostChild { child }) as Box<dyn EnsureChild>)
    }
    fn now_us(&self) -> u64 {
        mono_us()
    }
}

thread_local! {
    static NET: RefCell<Option<Rc<dyn Net>>> = const { RefCell::new(None) };
    static NOW_MS: RefCell<Option<u64>> = const { RefCell::new(None) };
}

/// The seam in use (the host unless a test installed one).
pub fn net() -> Rc<dyn Net> {
    NET.with(|n| n.borrow().clone()).unwrap_or_else(|| Rc::new(HostNet))
}

/// Test seam: replaces the host's `ipc`/`process.start` for this thread (`None` = the host again).
pub fn set_net(n: Option<Rc<dyn Net>>) {
    NET.with(|c| *c.borrow_mut() = n);
}

/// Wall-clock ms since the epoch (schedules only; never IPC waits).
pub fn now_ms() -> u64 {
    NOW_MS.with(|c| *c.borrow()).unwrap_or_else(crate::hostio::now_ms)
}

/// Test seam: pins [`now_ms`] for this thread (`None` = the real clock).
pub fn set_now_ms(ms: Option<u64>) {
    NOW_MS.with(|c| *c.borrow_mut() = ms);
}
