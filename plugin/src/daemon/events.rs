//! Event drain (docs/DESIGN-v3-daemon.md §4.4, §6.5): `events.poll{after, wait_ms: 0}` from ticks, item-by-item
//! decoding (unknown kinds skipped, §4.11), conversion of each [`gd_proto::Event`] back into a
//! [`gd_engine::Effect`] (applied by `effects::apply` unchanged), cache eviction on `IndexChanged`, busy bookkeeping
//! for the tick cadence and `ModelWritten` → `meta.written` (E-15).

use super::cache::Caches;
use gd_engine::Effect;
use gd_proto::{ChangeScope, Event, EventFrame};

/// Bytes asked per `events.poll` page.
pub const POLL_MAX_BYTES: u32 = 256 * 1024;

/// What one decoded page means for the client and its roots.
#[derive(Debug, Default)]
pub struct Drained {
    /// Effects per root (`root` of the event, or every root of the client for workspace events).
    pub effects: Vec<(String, Effect)>,
    /// Newest `Status.busy` per root.
    pub busy: Vec<(String, bool)>,
    /// `ModelWritten` files per root: (root-relative path, fnv1a64).
    pub written: Vec<(String, Vec<(String, u64)>)>,
    /// The daemon announced a restart (the connection will drop; reconnect on the next ticks).
    pub restarting: bool,
    /// The outbox overflowed or the session was reset: re-fetch `status` (§4.4).
    pub refetch: bool,
    /// Items skipped (unknown kinds or malformed).
    pub skipped: usize,
}

/// `Channel` → the v2.1 output channel names.
pub fn channel_name(c: &gd_proto::Channel) -> &'static str {
    match c {
        gd_proto::Channel::BazelBuild => "Bazel Build",
        _ => "Bazel",
    }
}

fn level(l: &gd_proto::Level) -> gd_engine::Level {
    match l {
        gd_proto::Level::Warning => gd_engine::Level::Warning,
        gd_proto::Level::Error => gd_engine::Level::Error,
        _ => gd_engine::Level::Info,
    }
}

fn job_kind(k: &gd_proto::JobKind) -> gd_engine::JobKind {
    use gd_engine::JobKind as J;
    match k {
        gd_proto::JobKind::QuickSync => J::QuickSync,
        gd_proto::JobKind::Sync | gd_proto::JobKind::Index | gd_proto::JobKind::Analysis => J::Sync,
        gd_proto::JobKind::PartialSync => J::PartialSync,
        gd_proto::JobKind::Build => J::Build,
        gd_proto::JobKind::Gazelle => J::Gazelle,
        gd_proto::JobKind::ModelWrite => J::ModelWrite,
        _ => J::Command,
    }
}

fn diag_set(s: &gd_proto::DiagSet) -> Option<gd_engine::DiagSet> {
    match s {
        gd_proto::DiagSet::Sync => Some(gd_engine::DiagSet::Sync),
        gd_proto::DiagSet::Build => Some(gd_engine::DiagSet::Build),
        _ => None,
    }
}

/// Converts one event for `root` into effects (`Unknown` and plugin-internal kinds give none).
pub fn to_effects(root: &str, ev: &Event) -> Vec<Effect> {
    match ev {
        Event::Status { text, tooltip, .. } => {
            vec![Effect::Status { root: root.to_string(), text: text.clone(), tooltip: tooltip.clone() }]
        }
        Event::Notify { level: l, title, body, actions, .. } => vec![Effect::Notify {
            root: Some(root.to_string()),
            level: level(l),
            title: title.clone(),
            body: body.clone(),
            actions: actions
                .iter()
                .map(|a| gd_engine::UiAction { label: a.label.clone(), command: a.command.clone(), arg: a.arg.clone() })
                .collect(),
        }],
        Event::Output { channel, text, truncated, .. } => {
            let mut text = text.clone();
            if *truncated {
                text.push_str("\n[gleisdreieck] output truncated; the full log is in the daemon's job log\n");
            }
            vec![Effect::Output { channel: channel_name(channel), text }]
        }
        Event::Diagnostics { set, files, replace, part, .. } => {
            let Some(set) = diag_set(set) else { return Vec::new() };
            vec![Effect::Diagnostics {
                root: root.to_string(),
                set,
                files: files
                    .iter()
                    .map(|f| gd_engine::FileDiags {
                        path: f.path.clone(),
                        diags: f.diags.iter().cloned().map(Into::into).collect(),
                    })
                    .collect(),
                // Later parts of one publication add to the first (§4.4: split into parts of ≤ 500 files).
                replace: *replace && *part == 0,
            }]
        }
        Event::IndexChanged { .. } => vec![Effect::IndexChanged { root: root.to_string() }],
        Event::RunConfigsChanged { .. } => vec![Effect::RunConfigsChanged { root: root.to_string() }],
        Event::FileNotes { unsynced } => vec![Effect::FileNotes { root: root.to_string(), unsynced: unsynced.clone() }],
        Event::JobFinished { job, kind, ok, .. } => {
            vec![Effect::JobFinished { root: root.to_string(), job: *job, kind: job_kind(kind), ok: *ok }]
        }
        _ => Vec::new(),
    }
}

/// Applies a decoded page: cache evictions now, effects and the rest returned for the plugin state. `roots` are the
/// roots this client serves (workspace-level events, `root: None`, go to all of them; events of other roots are
/// dropped).
pub fn apply_page(caches: &mut Caches, frames: &[EventFrame], roots: &[String]) -> Drained {
    let mut out = Drained::default();
    for f in frames {
        let targets: Vec<&String> = match &f.root {
            Some(r) => roots.iter().filter(|x| *x == r).collect(),
            None => roots.iter().collect(),
        };
        match &f.ev {
            Event::IndexChanged { generation, scope } => match scope {
                ChangeScope::Packages { packages } => caches.evict_packages(packages, *generation),
                _ => caches.evict_all(*generation),
            },
            Event::Overflow { .. } => {
                caches.evict_all(0);
                out.refetch = true;
            }
            Event::Restarting { .. } => out.restarting = true,
            Event::Unknown => out.skipped += 1,
            _ => {}
        }
        for root in targets {
            match &f.ev {
                Event::Status { busy, .. } => out.busy.push((root.clone(), *busy)),
                Event::ModelWritten { files } => {
                    out.written.push((root.clone(), files.iter().map(|w| (w.path.clone(), w.hash)).collect()));
                }
                Event::Restarting { reason } => out.effects.push((
                    root.clone(),
                    Effect::Status {
                        root: root.clone(),
                        text: "Bazel: daemon restarting…".into(),
                        tooltip: format!("gleisdreieck-daemon restarts ({reason}); reconnecting"),
                    },
                )),
                _ => {}
            }
            for e in to_effects(root, &f.ev) {
                out.effects.push((root.clone(), e));
            }
        }
    }
    out
}

/// `meta.written` update of `ModelWritten` (E-15): path → `hex16(fnv1a64)`.
pub fn record_written(io: &mut dyn gd_engine::HostIo, root: &str, files: &[(String, u64)]) {
    if files.is_empty() {
        return;
    }
    let mut meta = gd_engine::persist::Meta::load(io, root).unwrap_or_else(|| gd_engine::persist::Meta::new(root));
    for (path, hash) in files {
        meta.written.insert(path.clone(), format!("{hash:016x}"));
    }
    let _ = meta.save(io);
}

/// `meta.written` of a root as `RootOpen.written` (path → fnv1a64), so files written in fallback mode stay ours.
pub fn written_of(io: &mut dyn gd_engine::HostIo, root: &str) -> std::collections::BTreeMap<String, u64> {
    gd_engine::persist::Meta::load(io, root)
        .map(|m| {
            m.written.iter().filter_map(|(p, h)| u64::from_str_radix(h, 16).ok().map(|h| (p.clone(), h))).collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
