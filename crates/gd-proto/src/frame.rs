//! Frames (docs/DESIGN-v3-daemon.md §4.1) — part of the frozen bootstrap subset (§4.11): `b"GD"`, kind, flags,
//! `u32` LE payload length, `u64` LE id (request id for kinds 1/2, event seq for 3, total bytes consumed for 4).
//!
//! [`FrameDecoder`] is the incremental reader of both sides: the plugin pushes whatever one host `read` returned and
//! asks for complete frames; [`FrameDecoder::need`] tells it how many bytes the frame being received still needs (the
//! host zero-allocates `min(max_bytes, 1 MiB)` per read, so the plugin never asks for more). The editor path uses
//! [`FrameDecoder::take_id`]: it returns the response it waits for and moves every other complete frame, by header
//! only and without JSON decoding, to a bounded stash ([`STASH_MAX`]) that [`FrameDecoder::next_frame`] drains first.
//! `Ack` frames carry a cumulative byte count, so the decoder records the newest one ([`FrameDecoder::last_ack`]) and
//! keeps at most one `Ack` in the stash.

use std::collections::VecDeque;

/// Frame magic.
pub const MAGIC: [u8; 2] = *b"GD";
/// Header length in bytes.
pub const HEADER_LEN: usize = 16;
/// Maximum frame size (header + payload) = the host's per-`write` cap.
pub const MAX_FRAME: usize = 1 << 20;
/// Maximum payload of a [`MAX_FRAME`] frame.
pub const MAX_PAYLOAD: usize = MAX_FRAME - HEADER_LEN;
/// Credit (§4.6): unacknowledged bytes a client may have on the wire (a write blocks after 7–8 KiB unread, so 4 KiB
/// is safe; docs/reports/v3-spike.md).
pub const MAX_UNACKED: u32 = 4096;
/// The daemon acks a partial frame at least every this many bytes (§4.6); a credit below it could stall.
pub const ACK_EVERY: u32 = 2048;
/// Flag bit 0: reserved for compression (not in v1; the receiver passes it through).
pub const FLAG_COMPRESSED: u8 = 1;
/// Flag bit 1: editor-class reply (the daemon sends these first at frame boundaries).
pub const FLAG_EDITOR: u8 = 2;
/// Upper bound of the bytes [`FrameDecoder::take_id`] moves into the stash (1.25 MiB, §4.1).
pub const STASH_MAX: usize = (1 << 20) + (1 << 18);

/// Frame kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    /// Request (id = request id).
    Request = 1,
    /// Response (id = request id).
    Response = 2,
    /// Event push, only for sessions with `push` (CLI/tests; id = event seq).
    Event = 3,
    /// Flow-control credit, no payload (id = total bytes consumed on this connection, §4.6).
    Ack = 4,
}

impl FrameKind {
    /// The kind of a header byte.
    pub fn from_u8(b: u8) -> Option<Self> {
        match b {
            1 => Some(FrameKind::Request),
            2 => Some(FrameKind::Response),
            3 => Some(FrameKind::Event),
            4 => Some(FrameKind::Ack),
            _ => None,
        }
    }
}

/// A decoded header.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    /// Kind.
    pub kind: FrameKind,
    /// Flags ([`FLAG_EDITOR`]; bit 0 reserved).
    pub flags: u8,
    /// Payload length (`≤ MAX_FRAME − HEADER_LEN`).
    pub len: u32,
    /// Request id / event seq / bytes consumed.
    pub id: u64,
}

impl Header {
    /// The 16 header bytes.
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        let bytes = MAGIC
            .into_iter()
            .chain([self.kind as u8, self.flags])
            .chain(self.len.to_le_bytes())
            .chain(self.id.to_le_bytes());
        for (d, s) in h.iter_mut().zip(bytes) {
            *d = s;
        }
        h
    }

    /// Parses the header at the start of `bytes`, checking the magic, the kind and `len ≤ max_payload`. `Ok(None)`
    /// when fewer than [`HEADER_LEN`] bytes are present and the ones present are valid so far (bad magic or kind is
    /// reported as soon as the byte arrives).
    pub fn parse(bytes: &[u8], max_payload: usize) -> Result<Option<Header>, FrameError> {
        if let Some(&b) = bytes.first()
            && b != MAGIC[0]
        {
            return Err(FrameError::BadMagic);
        }
        if let Some(&b) = bytes.get(1)
            && b != MAGIC[1]
        {
            return Err(FrameError::BadMagic);
        }
        let kind = match bytes.get(2) {
            None => return Ok(None),
            Some(&k) => FrameKind::from_u8(k).ok_or(FrameError::BadKind(k))?,
        };
        let Some(h) = bytes.get(..HEADER_LEN) else { return Ok(None) };
        let mut len = [0u8; 4];
        len.copy_from_slice(h.get(4..8).unwrap_or(&[0; 4]));
        let mut id = [0u8; 8];
        id.copy_from_slice(h.get(8..16).unwrap_or(&[0; 8]));
        let len = u32::from_le_bytes(len);
        if len as usize > max_payload {
            return Err(FrameError::TooLarge(len));
        }
        Ok(Some(Header { kind, flags: h.get(3).copied().unwrap_or(0), len, id: u64::from_le_bytes(id) }))
    }
}

/// A complete frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// Header.
    pub header: Header,
    /// Payload (UTF-8 JSON; empty for `Ack`).
    pub payload: Vec<u8>,
}

impl Frame {
    /// Bytes this frame occupies on the wire.
    pub fn wire_len(&self) -> usize {
        HEADER_LEN + self.payload.len()
    }
}

/// Fatal framing errors (the connection is closed).
#[derive(Debug, Clone, PartialEq)]
pub enum FrameError {
    /// Bytes 0–1 are not `b"GD"`.
    BadMagic,
    /// Unknown kind byte.
    BadKind(u8),
    /// Payload length above `MAX_FRAME − HEADER_LEN` (or the decoder's limit).
    TooLarge(u32),
    /// Not enough bytes.
    Truncated,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::BadMagic => write!(f, "bad frame magic"),
            FrameError::BadKind(k) => write!(f, "unknown frame kind {k}"),
            FrameError::TooLarge(n) => write!(f, "frame payload of {n} bytes exceeds the limit"),
            FrameError::Truncated => write!(f, "truncated frame"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Appends one frame (header + payload) to `out`. `TooLarge` when the payload exceeds [`MAX_PAYLOAD`] (`out` is left
/// unchanged).
pub fn encode(kind: FrameKind, flags: u8, id: u64, payload: &[u8], out: &mut Vec<u8>) -> Result<(), FrameError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(FrameError::TooLarge(u32::try_from(payload.len()).unwrap_or(u32::MAX)));
    }
    let header = Header { kind, flags, len: payload.len() as u32, id };
    out.reserve(HEADER_LEN + payload.len());
    out.extend_from_slice(&header.to_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

/// Appends an `Ack` frame (`id` = total bytes consumed on the connection, §4.6).
pub fn encode_ack(consumed: u64, out: &mut Vec<u8>) {
    out.extend_from_slice(&Header { kind: FrameKind::Ack, flags: 0, len: 0, id: consumed }.to_bytes());
}

/// Writes a frame whose payload is produced by `body` directly into `out` (no intermediate buffer): reserves the
/// header, runs `body`, then patches the length. On error or oversize payload `out` is truncated back.
pub(crate) fn encode_with<E>(
    kind: FrameKind,
    flags: u8,
    id: u64,
    out: &mut Vec<u8>,
    body: impl FnOnce(&mut Vec<u8>) -> Result<(), E>,
) -> Result<(), EncodeError<E>> {
    let start = out.len();
    out.extend_from_slice(&[0u8; HEADER_LEN]);
    if let Err(e) = body(out) {
        out.truncate(start);
        return Err(EncodeError::Body(e));
    }
    let len = out.len() - start - HEADER_LEN;
    if len > MAX_PAYLOAD {
        out.truncate(start);
        return Err(EncodeError::Frame(FrameError::TooLarge(u32::try_from(len).unwrap_or(u32::MAX))));
    }
    let header = Header { kind, flags, len: len as u32, id }.to_bytes();
    if let Some(h) = out.get_mut(start..start + HEADER_LEN) {
        h.copy_from_slice(&header);
    }
    Ok(())
}

/// Error of [`encode_with`].
pub(crate) enum EncodeError<E> {
    Frame(FrameError),
    Body(E),
}

/// Incremental frame decoder with a stash for frames skipped by [`FrameDecoder::take_id`].
#[derive(Debug)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    /// Consumed prefix of `buf` (compacted lazily).
    start: usize,
    /// Maximum payload length accepted.
    max: usize,
    stash: VecDeque<Frame>,
    /// Wire bytes of the stashed frames.
    stash_bytes: usize,
    /// Newest `Ack` id seen by [`FrameDecoder::next_frame`] / [`FrameDecoder::take_id`].
    last_ack: Option<u64>,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        FrameDecoder::new(MAX_FRAME)
    }
}

impl FrameDecoder {
    /// A decoder accepting frames up to `max_frame` bytes (header included).
    pub fn new(max_frame: usize) -> Self {
        FrameDecoder {
            buf: Vec::new(),
            start: 0,
            max: max_frame.saturating_sub(HEADER_LEN),
            stash: VecDeque::new(),
            stash_bytes: 0,
            last_ack: None,
        }
    }

    /// Appends bytes read from the connection.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes still needed to complete the frame being received: the first frame in the buffer that is not complete
    /// yet (complete frames waiting for [`FrameDecoder::next_frame`] are skipped). Without a full header this is the
    /// rest of the header; at a frame boundary it is [`HEADER_LEN`]. Never 0, so it can always be passed as a
    /// `read(max_bytes)`. A malformed header yields [`HEADER_LEN`] (the next `next_frame` reports the error).
    pub fn need(&self) -> usize {
        let mut off = self.start;
        loop {
            let rest = self.buf.get(off..).unwrap_or(&[]);
            match Header::parse(rest, self.max) {
                Ok(Some(h)) => {
                    let total = HEADER_LEN + h.len as usize;
                    if rest.len() < total {
                        return total - rest.len();
                    }
                    off += total;
                }
                Ok(None) => return HEADER_LEN - rest.len(),
                Err(_) => return HEADER_LEN,
            }
        }
    }

    /// Parses the frame at the head of the buffer without consuming it: `(header, wire length)`.
    fn peek(&self) -> Result<Option<(Header, usize)>, FrameError> {
        let rest = self.buf.get(self.start..).unwrap_or(&[]);
        match Header::parse(rest, self.max)? {
            Some(h) => {
                let total = HEADER_LEN + h.len as usize;
                Ok(if rest.len() >= total { Some((h, total)) } else { None })
            }
            None => Ok(None),
        }
    }

    /// Removes the complete head frame described by `(h, total)` from the buffer.
    fn consume(&mut self, h: Header, total: usize) -> Frame {
        let payload = self.buf.get(self.start + HEADER_LEN..self.start + total).map(<[u8]>::to_vec).unwrap_or_default();
        self.start += total;
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        } else if self.start >= 64 * 1024 && self.start * 2 >= self.buf.len() {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        if h.kind == FrameKind::Ack {
            self.last_ack = Some(self.last_ack.map_or(h.id, |a| a.max(h.id)));
        }
        Frame { header: h, payload }
    }

    /// Next complete frame (stashed frames first, so arrival order is kept), if any. Errors are fatal for the
    /// connection.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, FrameError> {
        if let Some(f) = self.stash.pop_front() {
            self.stash_bytes -= f.wire_len();
            return Ok(Some(f));
        }
        match self.peek()? {
            Some((h, total)) => Ok(Some(self.consume(h, total))),
            None => Ok(None),
        }
    }

    /// Editor path: the `Response` frame with this id if complete; other complete frames are moved to the stash (by
    /// header only, never JSON-decoded here) for the next tick. At most [`STASH_MAX`] bytes are stashed: past that,
    /// the remaining frames stay in the buffer and the call answers `Ok(None)` (the caller treats it as a miss). The
    /// stash holds at most one `Ack` (the newest; acks are cumulative).
    pub fn take_id(&mut self, id: u64) -> Result<Option<Frame>, FrameError> {
        if let Some(pos) = self.stash.iter().position(|f| f.header.kind == FrameKind::Response && f.header.id == id)
            && let Some(f) = self.stash.remove(pos)
        {
            self.stash_bytes -= f.wire_len();
            return Ok(Some(f));
        }
        while let Some((h, total)) = self.peek()? {
            if h.kind == FrameKind::Response && h.id == id {
                return Ok(Some(self.consume(h, total)));
            }
            if h.kind == FrameKind::Ack {
                if let Some(pos) = self.stash.iter().position(|f| f.header.kind == FrameKind::Ack)
                    && let Some(old) = self.stash.remove(pos)
                {
                    self.stash_bytes -= old.wire_len();
                }
            } else if self.stash_bytes + total > STASH_MAX {
                return Ok(None);
            }
            let f = self.consume(h, total);
            self.stash_bytes += f.wire_len();
            self.stash.push_back(f);
        }
        Ok(None)
    }

    /// Buffered bytes (partial frame + complete frames not yet returned + stash).
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.start + self.stash_bytes
    }

    /// Bytes held in the stash.
    pub fn stashed(&self) -> usize {
        self.stash_bytes
    }

    /// The newest `Ack` id (total bytes the peer consumed) seen so far, if any.
    pub fn last_ack(&self) -> Option<u64> {
        self.last_ack
    }

    /// Drops everything (after a reconnect the decoder starts empty).
    pub fn clear(&mut self) {
        self.buf.clear();
        self.start = 0;
        self.stash.clear();
        self.stash_bytes = 0;
        self.last_ack = None;
    }
}
