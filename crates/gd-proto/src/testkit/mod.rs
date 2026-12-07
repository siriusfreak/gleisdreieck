//! Test support (feature `testkit`; docs/DESIGN-v3-daemon.md §12 WP20, §13.2): [`ScriptedPeer`], an in-memory
//! duplex that behaves like a daemon behind the host's `ipc` connection (the SDK mock's IPC is an echo buffer and
//! cannot stand in for a daemon, H22), [`ScriptedNet`] for `connect` by name, [`samples`] (one value of every params,
//! reply and event type) and [`goldens`] (loader of `fixtures/proto/<version>/`).

pub mod goldens;
mod peer;
pub mod samples;

pub use peer::{
    Clock, IpcError, PeerConfig, PeerStats, Request, Script, ScriptedNet, ScriptedPeer, default_hello_reply,
};
