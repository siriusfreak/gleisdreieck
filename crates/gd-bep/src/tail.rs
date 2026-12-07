//! Streaming BEP JSON tail (docs/DESIGN-v3-daemon.md §5.7, WP24a-3; wasm-safe, no I/O).
//!
//! The daemon reads only the bytes appended to a `--build_event_json_file` since the last call (`read_at` from
//! [`BepTail::offset`]) and feeds them here, instead of re-reading the whole file through
//! [`BepReader::feed_full_text`](crate::BepReader::feed_full_text) (v2.1 §3.4). Line policy (S-11):
//!
//! - events whose id kind is in the skip list (default [`SKIP_KINDS`]; the `pattern` event is one line of ≈ 55 MB at
//!   1 M targets) are skipped **without being buffered**, whatever their size: the id kind is recognised from the
//!   first [`HEAD_BYTES`] bytes of the line, after which only a byte count is kept;
//! - every other line is buffered and decoded up to `max_line` bytes ([`NATIVE_MAX_LINE`] natively, [`WASM_MAX_LINE`]
//!   in wasm); a longer line is dropped as it streams and reported as [`TailItem::TooLarge`], never silently.
//!
//! Lines are decoded with the same typed decoder as [`BepReader`](crate::BepReader) (no `serde_json::Value` tree,
//! D12), so a 3 MiB `namedSetOfFiles` line yields its files as [`Payload::NamedSet`](crate::Payload::NamedSet).

use crate::{BepEvent, decode};

/// Event id kinds skipped without materialising, whatever their size (§5.7, S-11). `pattern` is the id kind of the
/// pattern-expanded event (payload `expanded`); `expanded` is listed as well, as the design does.
pub const SKIP_KINDS: &[&str] =
    &["pattern", "expanded", "progress", "structuredCommandLine", "unstructuredCommandLine", "optionsParsed"];

/// Native per-line limit: 64 MiB (§5.7).
pub const NATIVE_MAX_LINE: usize = 64 << 20;

/// Per-line limit inside the wasm plugin: 1 MiB (§5.7).
pub const WASM_MAX_LINE: usize = 1 << 20;

/// The event id kind is recognised from at most this many leading bytes of a line.
pub const HEAD_BYTES: usize = 256;

/// After a line, a line buffer whose capacity grew beyond this is released (steady memory stays small).
const KEEP_CAPACITY: usize = 1 << 20;

/// One result of [`BepTail::feed`].
#[derive(Debug, Clone, PartialEq)]
pub enum TailItem {
    /// A decoded event (in stream order).
    Event(BepEvent),
    /// A line of a skipped id kind; `bytes` = its length without the newline.
    Skipped {
        /// Event id kind (`"pattern"`, `"progress"`, …).
        id_kind: String,
        /// Line length in bytes.
        bytes: u64,
    },
    /// A line longer than `max_line` (not a skipped kind); the job is `Partial` ("N BEP events exceeded 64 MiB").
    /// `id_kind` is empty when it could not be recognised from the line's head.
    TooLarge {
        /// Event id kind, or `""`.
        id_kind: String,
        /// Line length in bytes.
        bytes: u64,
    },
    /// The event carrying `"lastMessage": true` was seen (emitted right after it): the stream is complete.
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    /// Fewer than [`HEAD_BYTES`] bytes of the current line are buffered; the kind is not known yet.
    Head,
    /// Buffering a line to decode (kind not skipped, length ≤ `max_line` so far).
    Collect { kind: Option<String> },
    /// Dropping the rest of a line; only its length is counted.
    Drop { kind: Option<String>, len: u64, too_large: bool, last: bool },
}

/// Incremental NDJSON tail of a growing BEP JSON file: byte offset, partial-line buffer, skip state.
#[derive(Debug, Clone)]
pub struct BepTail {
    skip: Vec<String>,
    max_line: usize,
    offset: u64,
    line: Vec<u8>,
    mode: Mode,
    invalid: u64,
    finished: bool,
}

impl BepTail {
    /// `skip_kinds`: event id kinds skipped without materialising, whatever their size.
    /// `max_line`: any other line longer than this is reported as `TooLarge` (natively 64 MiB; in wasm 1 MiB).
    pub fn new(skip_kinds: &[&str], max_line: usize) -> Self {
        BepTail {
            skip: skip_kinds.iter().map(|s| s.to_string()).collect(),
            max_line,
            offset: 0,
            line: Vec::new(),
            mode: Mode::Head,
            invalid: 0,
            finished: false,
        }
    }

    /// [`SKIP_KINDS`] and [`NATIVE_MAX_LINE`].
    pub fn native() -> Self {
        Self::new(SKIP_KINDS, NATIVE_MAX_LINE)
    }

    /// Feed bytes appended to the file since the last call (the daemon reads with read_at from `offset()`).
    ///
    /// Complete lines produce items in order; a trailing partial line is kept (head bytes or the line being
    /// collected) or only counted (a line being dropped). Whitespace-only lines are ignored; lines that are not
    /// valid BEP JSON objects are counted ([`BepTail::invalid_lines`]).
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<TailItem>) {
        self.offset = self.offset.saturating_add(bytes.len() as u64);
        let mut rest = bytes;
        while !rest.is_empty() {
            let Some(nl) = rest.iter().position(|&b| b == b'\n') else {
                self.absorb(rest);
                return;
            };
            let (part, after) = rest.split_at_checked(nl).unwrap_or((rest, &[]));
            self.end_line(part, out);
            rest = after.get(1..).unwrap_or(&[]);
        }
    }

    /// End of stream (Bazel exited): a trailing line without `'\n'` is processed like a complete line.
    pub fn end_of_stream(&mut self, out: &mut Vec<TailItem>) {
        if self.mode != Mode::Head || !self.line.is_empty() {
            self.end_line(&[], out);
        }
    }

    /// Bytes fed so far = the file offset of the next read.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Number of complete lines that were not valid BEP JSON objects.
    pub fn invalid_lines(&self) -> u64 {
        self.invalid
    }

    /// Whether [`TailItem::Finished`] was emitted.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Bytes currently held by the partial-line buffer (its capacity): it does not grow while a skipped or too-large
    /// line streams by, never exceeds `max_line` (or `HEAD_BYTES` rounded up, if larger) while a line is collected,
    /// and is ≤ 1 MiB between lines (a larger buffer is released after its line).
    pub fn buffer_capacity(&self) -> usize {
        self.line.capacity()
    }

    fn is_skipped(&self, kind: Option<&str>) -> bool {
        kind.is_some_and(|k| self.skip.iter().any(|s| s == k))
    }

    /// Takes a piece of the current (unterminated) line.
    fn absorb(&mut self, mut chunk: &[u8]) {
        loop {
            match &mut self.mode {
                Mode::Drop { len, .. } => {
                    *len = len.saturating_add(chunk.len() as u64);
                    return;
                }
                Mode::Collect { kind } => {
                    if self.line.len().saturating_add(chunk.len()) > self.max_line {
                        let len = (self.line.len() + chunk.len()) as u64;
                        let last = has_last_message(self.line.get(..HEAD_BYTES).unwrap_or(&self.line));
                        self.mode = Mode::Drop { kind: kind.take(), len, too_large: true, last };
                        self.line = Vec::new();
                    } else {
                        // Grow geometrically but never beyond `max_line`: `Vec`'s own doubling could reserve up to
                        // twice the limit (e.g. 96 MiB for a 48 MiB buffer plus a 15 MiB piece).
                        let need = self.line.len().saturating_add(chunk.len());
                        if need > self.line.capacity() {
                            let target = need.max(self.line.capacity().saturating_mul(2)).min(self.max_line);
                            self.line.reserve_exact(target.saturating_sub(self.line.len()));
                        }
                        self.line.extend_from_slice(chunk);
                    }
                    return;
                }
                Mode::Head => {
                    let take = HEAD_BYTES.saturating_sub(self.line.len()).min(chunk.len());
                    let (head, after) = chunk.split_at_checked(take).unwrap_or((chunk, &[]));
                    self.line.extend_from_slice(head);
                    chunk = after;
                    if self.line.len() < HEAD_BYTES {
                        return;
                    }
                    let kind = id_kind(&self.line);
                    if self.is_skipped(kind.as_deref()) {
                        let last = has_last_message(&self.line);
                        self.mode = Mode::Drop { kind, len: self.line.len() as u64, too_large: false, last };
                        self.line.clear();
                    } else {
                        self.mode = Mode::Collect { kind };
                    }
                    if chunk.is_empty() {
                        return;
                    }
                }
            }
        }
    }

    /// Ends the current line with its last piece `part` (the bytes before a `'\n'`).
    fn end_line(&mut self, part: &[u8], out: &mut Vec<TailItem>) {
        if self.mode == Mode::Head && self.line.is_empty() {
            // The whole line is in this piece: no copy.
            let kind = id_kind(part.get(..HEAD_BYTES).unwrap_or(part));
            self.emit(part, kind, out);
            return;
        }
        self.absorb(part);
        match std::mem::replace(&mut self.mode, Mode::Head) {
            Mode::Drop { kind, len, too_large, last } => {
                let id_kind = kind.unwrap_or_default();
                out.push(if too_large {
                    TailItem::TooLarge { id_kind, bytes: len }
                } else {
                    TailItem::Skipped { id_kind, bytes: len }
                });
                if last {
                    self.mark_finished(out);
                }
            }
            Mode::Collect { kind } => {
                let line = std::mem::take(&mut self.line);
                self.emit(&line, kind, out);
                self.line = line;
            }
            Mode::Head => {
                let line = std::mem::take(&mut self.line);
                let kind = id_kind(&line);
                self.emit(&line, kind, out);
                self.line = line;
            }
        }
        self.line.clear();
        if self.line.capacity() > KEEP_CAPACITY {
            self.line = Vec::new();
        }
    }

    /// One complete line (without its newline).
    fn emit(&mut self, line: &[u8], kind: Option<String>, out: &mut Vec<TailItem>) {
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            return;
        }
        if self.is_skipped(kind.as_deref()) {
            let last = has_last_message(line.get(..HEAD_BYTES).unwrap_or(line));
            out.push(TailItem::Skipped { id_kind: kind.unwrap_or_default(), bytes: line.len() as u64 });
            if last {
                self.mark_finished(out);
            }
            return;
        }
        if line.len() > self.max_line {
            let last = has_last_message(line.get(..HEAD_BYTES).unwrap_or(line));
            out.push(TailItem::TooLarge { id_kind: kind.unwrap_or_default(), bytes: line.len() as u64 });
            if last {
                self.mark_finished(out);
            }
            return;
        }
        match std::str::from_utf8(trimmed).ok().and_then(decode::decode_line) {
            Some(e) => {
                let last = e.last;
                out.push(TailItem::Event(e));
                if last {
                    self.mark_finished(out);
                }
            }
            None => self.invalid += 1,
        }
    }

    fn mark_finished(&mut self, out: &mut Vec<TailItem>) {
        self.finished = true;
        out.push(TailItem::Finished);
    }
}

/// Whether a line head carries `"lastMessage":true` (Bazel writes it right after `id`/`children`). Only consulted for
/// lines that are not decoded.
fn has_last_message(head: &[u8]) -> bool {
    let needle = b"\"lastMessage\"";
    let Some(i) = head.windows(needle.len()).position(|w| w == needle) else { return false };
    let rest = head.get(i + needle.len()..).unwrap_or(&[]).trim_ascii_start();
    rest.strip_prefix(b":").is_some_and(|r| r.trim_ascii_start().starts_with(b"true"))
}

/// The event id kind of a BEP JSON line from its head: the first key of the top-level `"id"` object
/// (`{"id":{"pattern":{…}},…}` → `"pattern"`). Bazel writes `id` first; otherwise the first `"id":{"` in the head is
/// used. `None` when the head does not show it.
pub fn id_kind(head: &[u8]) -> Option<String> {
    let mut s = head.trim_ascii_start().strip_prefix(b"{")?;
    s = s.trim_ascii_start();
    let after_id = match s.strip_prefix(b"\"id\"") {
        Some(r) => r,
        None => {
            let needle = b"\"id\"";
            let i = head.windows(needle.len()).position(|w| w == needle)?;
            head.get(i + needle.len()..)?
        }
    };
    let r = after_id.trim_ascii_start().strip_prefix(b":")?.trim_ascii_start().strip_prefix(b"{")?;
    let r = r.trim_ascii_start().strip_prefix(b"\"")?;
    let end = r.iter().position(|&b| b == b'"' || b == b'\\')?;
    if r.get(end) != Some(&b'"') {
        return None;
    }
    let key = r.get(..end)?;
    std::str::from_utf8(key).ok().filter(|k| !k.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests;
