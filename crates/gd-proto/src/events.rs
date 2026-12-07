//! Events (docs/DESIGN-v3-daemon.md §4.4): appended to a per-session outbox, polled by the plugin with
//! `events.poll{wait_ms: 0}` ([`EventsPoll`]). [`EventsPage::events`] holds raw items, decoded one by one so unknown
//! kinds are skipped (§4.11). WP19 shape; WP20 owns.

use crate::types::{Channel, DiagSet, FileDiags, JobId, JobKind, Level, Outcome, Phase, UiAction, WrittenFile};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// One outbox entry.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(default)]
pub struct EventFrame {
    /// Session-wide sequence number.
    pub seq: u64,
    /// Root the event belongs to (`None` = workspace-level).
    pub root: Option<String>,
    /// The event.
    pub ev: Event,
}

/// Server events. The daemon converts every `gd_engine::Effect` 1:1; the plugin converts back and drops `Unknown`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(tag = "t")]
pub enum Event {
    /// Status item (newest kept per root).
    Status {
        /// Text.
        #[serde(default)]
        text: String,
        /// Tooltip.
        #[serde(default)]
        tooltip: String,
        /// Phase.
        #[serde(default)]
        phase: Phase,
        /// Work in progress.
        #[serde(default)]
        busy: bool,
    },
    /// Notification.
    Notify {
        /// Level.
        #[serde(default)]
        level: Level,
        /// Title.
        #[serde(default)]
        title: String,
        /// Body.
        #[serde(default)]
        body: String,
        /// Buttons.
        #[serde(default)]
        actions: Vec<UiAction>,
        /// Dedupe key.
        #[serde(default)]
        key: Option<String>,
    },
    /// Output channel text (≤ 64 KiB pending per job, then `truncated`).
    Output {
        /// Channel.
        #[serde(default)]
        channel: Channel,
        /// Job that produced it.
        #[serde(default)]
        job: Option<JobId>,
        /// Text.
        #[serde(default)]
        text: String,
        /// Earlier text was dropped (full text in `job.output`).
        #[serde(default)]
        truncated: bool,
    },
    /// Diagnostics, split into parts of ≤ 500 files / ≤ 256 KiB.
    Diagnostics {
        /// Set.
        #[serde(default)]
        set: DiagSet,
        /// Files.
        #[serde(default)]
        files: Vec<FileDiags>,
        /// Replace the set.
        #[serde(default)]
        replace: bool,
        /// Part number.
        #[serde(default)]
        part: u16,
        /// Parts in total.
        #[serde(default)]
        parts: u16,
    },
    /// Index changed (merged in the outbox; > 1000 packages → `All`).
    IndexChanged {
        /// New generation.
        #[serde(rename = "gen")]
        #[serde(default)]
        generation: u64,
        /// What changed.
        #[serde(default)]
        scope: ChangeScope,
    },
    /// Run configurations changed.
    RunConfigsChanged {
        /// Generation.
        #[serde(rename = "gen")]
        #[serde(default)]
        generation: u64,
    },
    /// Open files the last sync did not cover.
    FileNotes {
        /// Absolute paths.
        #[serde(default)]
        unsynced: Vec<String>,
    },
    /// A job started.
    JobStarted {
        /// Id.
        #[serde(default)]
        job: JobId,
        /// Kind.
        #[serde(default)]
        kind: JobKind,
        /// Title.
        #[serde(default)]
        title: String,
        /// Owning session.
        #[serde(default)]
        owner_session: u64,
    },
    /// Job progress (newest kept per job).
    JobProgress {
        /// Id.
        #[serde(default)]
        job: JobId,
        /// Phase text.
        #[serde(default)]
        phase: String,
        /// Done units.
        #[serde(default)]
        done: u64,
        /// Total units.
        #[serde(default)]
        total: Option<u64>,
    },
    /// A job ended.
    JobFinished {
        /// Id.
        #[serde(default)]
        job: JobId,
        /// Kind.
        #[serde(default)]
        kind: JobKind,
        /// Success.
        #[serde(default)]
        ok: bool,
        /// Outcome.
        #[serde(default)]
        outcome: Outcome,
    },
    /// Aspect data for files is available.
    AnalysisReady {
        /// Aspect generation.
        #[serde(default)]
        aspect_gen: u64,
        /// Workspace-relative files.
        #[serde(default)]
        files: Vec<String>,
    },
    /// Model files written (the plugin updates `meta.written`, E-15).
    ModelWritten {
        /// Files and hashes.
        #[serde(default)]
        files: Vec<WrittenFile>,
    },
    /// The daemon restarts (upgrade); reconnect on the next tick.
    Restarting {
        /// Why.
        #[serde(default)]
        reason: String,
    },
    /// The outbox overflowed; re-fetch `status` and `diagnostics.get`.
    Overflow {
        /// Dropped events.
        #[serde(default)]
        dropped: u64,
    },
    /// A newer event kind (skipped).
    #[default]
    #[serde(other)]
    Unknown,
}

/// Scope of an `IndexChanged` event.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(tag = "t")]
pub enum ChangeScope {
    /// Everything.
    #[default]
    All,
    /// These packages (≤ 1000).
    Packages {
        /// Package keys.
        #[serde(default)]
        packages: Vec<String>,
    },
    /// A newer scope (the client treats it as `All`).
    #[serde(other)]
    Unknown,
}

/// `events.poll` parameters. `wait_ms` must be 0 for `ClientKind::Plugin` (else `BadParams`); CLI/tests ≤ 2000.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct EventsPoll {
    /// Acknowledge everything ≤ `after`, return events after it.
    pub after: u64,
    /// Long-poll wait (plugin: 0).
    pub wait_ms: u32,
    /// Maximum reply bytes.
    pub max_bytes: u32,
}

/// `events.poll` reply.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct EventsPage {
    /// Raw [`EventFrame`]s, decoded item by item (unknown kinds skipped).
    pub events: Vec<Box<RawValue>>,
    /// Seq to pass as `after` next.
    pub next: u64,
    /// More events are queued.
    pub more: bool,
    /// The session's outbox was lost (new session or overflow): re-fetch `status` and `diagnostics.get`.
    pub reset: bool,
}

impl EventFrame {
    /// The frame as one raw outbox item (what [`EventsPage::events`] holds).
    pub fn to_raw(&self) -> Result<Box<RawValue>, serde_json::Error> {
        serde_json::value::to_raw_value(self)
    }
}

impl Event {
    /// Wire tag of the event (`"Status"`, …; `"Unknown"` for kinds this build does not know).
    pub fn tag(&self) -> &'static str {
        match self {
            Event::Status { .. } => "Status",
            Event::Notify { .. } => "Notify",
            Event::Output { .. } => "Output",
            Event::Diagnostics { .. } => "Diagnostics",
            Event::IndexChanged { .. } => "IndexChanged",
            Event::RunConfigsChanged { .. } => "RunConfigsChanged",
            Event::FileNotes { .. } => "FileNotes",
            Event::JobStarted { .. } => "JobStarted",
            Event::JobProgress { .. } => "JobProgress",
            Event::JobFinished { .. } => "JobFinished",
            Event::AnalysisReady { .. } => "AnalysisReady",
            Event::ModelWritten { .. } => "ModelWritten",
            Event::Restarting { .. } => "Restarting",
            Event::Overflow { .. } => "Overflow",
            Event::Unknown => "Unknown",
        }
    }
}

/// Result of [`decode_events`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DecodedEvents {
    /// Events this build understands, in order.
    pub frames: Vec<EventFrame>,
    /// Items of a kind this build does not know ([`Event::Unknown`]): skipped (§4.11).
    pub unknown: usize,
    /// Items that did not decode at all (a known kind with a malformed body): skipped.
    pub malformed: usize,
    /// Highest `seq` among all items, including skipped ones (so the client still acknowledges them).
    pub max_seq: u64,
}

/// Decodes the items of an `events.poll` page one by one (§4.4, §4.11): unknown kinds and malformed items are
/// skipped and counted, never fatal. An item whose `ev` does not decode still contributes its `seq` when it has one.
pub fn decode_events(page: &EventsPage) -> DecodedEvents {
    /// The seq of an item whose event did not decode.
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct SeqOnly {
        seq: u64,
    }
    let mut out = DecodedEvents::default();
    for item in &page.events {
        match serde_json::from_str::<EventFrame>(item.get()) {
            Ok(f) => {
                out.max_seq = out.max_seq.max(f.seq);
                if matches!(f.ev, Event::Unknown) {
                    out.unknown += 1;
                } else {
                    out.frames.push(f);
                }
            }
            Err(_) => {
                out.malformed += 1;
                if let Ok(s) = serde_json::from_str::<SeqOnly>(item.get()) {
                    out.max_seq = out.max_seq.max(s.seq);
                }
            }
        }
    }
    out
}
