//! Little-endian / LEB128 encoding of the store's records (§5.6.1): a byte writer, a bounds-checked reader, and the
//! binary form of [`PackageRecord`], [`TargetRecord`] and [`DeltaEntry`] used by run files and `overlay.log`.
//! No `unsafe`, no transmute: every row is decoded with `from_le_bytes`.

use crate::{DeltaEntry, PackageDelta, PackageRecord, PkgState, StoreError, TargetRecord};
use gd_index::{EdgeKind, TargetFlags};

/// Byte writer.
#[derive(Debug, Default, Clone)]
pub(crate) struct W(pub Vec<u8>);

impl W {
    pub(crate) fn new() -> Self {
        W(Vec::new())
    }

    pub(crate) fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    /// LEB128.
    pub(crate) fn var(&mut self, mut v: u64) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.0.push(b);
                return;
            }
            self.0.push(b | 0x80);
        }
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) {
        self.var(b.len() as u64);
        self.0.extend_from_slice(b);
    }

    pub(crate) fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    pub(crate) fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(s) => {
                self.u8(1);
                self.str(s);
            }
            None => self.u8(0),
        }
    }

    pub(crate) fn strs(&mut self, v: &[String]) {
        self.var(v.len() as u64);
        for s in v {
            self.str(s);
        }
    }
}

/// Bounds-checked reader; every failure is [`StoreError::Corrupt`].
#[derive(Debug, Clone)]
pub(crate) struct R<'a> {
    b: &'a [u8],
    p: usize,
}

fn short() -> StoreError {
    StoreError::Corrupt("truncated record".to_string())
}

impl<'a> R<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        R { b, p: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.p >= self.b.len()
    }

    /// Bytes read so far.
    pub(crate) fn pos(&self) -> usize {
        self.p
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], StoreError> {
        let end = self.p.checked_add(n).ok_or_else(short)?;
        let s = self.b.get(self.p..end).ok_or_else(short)?;
        self.p = end;
        Ok(s)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, StoreError> {
        let v = *self.b.get(self.p).ok_or_else(short)?;
        self.p += 1;
        Ok(v)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, StoreError> {
        Ok(le_u32(self.take(4)?))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, StoreError> {
        Ok(le_u64(self.take(8)?))
    }

    pub(crate) fn var(&mut self) -> Result<u64, StoreError> {
        let mut v: u64 = 0;
        let mut shift = 0u32;
        loop {
            let b = self.u8()?;
            if shift >= 64 {
                return Err(StoreError::Corrupt("varint too long".to_string()));
            }
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }

    pub(crate) fn var_usize(&mut self) -> Result<usize, StoreError> {
        usize::try_from(self.var()?).map_err(|_| StoreError::Corrupt("length overflow".to_string()))
    }

    pub(crate) fn bytes(&mut self) -> Result<&'a [u8], StoreError> {
        let n = self.var_usize()?;
        self.take(n)
    }

    pub(crate) fn str(&mut self) -> Result<&'a str, StoreError> {
        std::str::from_utf8(self.bytes()?).map_err(|_| StoreError::Corrupt("invalid UTF-8".to_string()))
    }

    pub(crate) fn string(&mut self) -> Result<String, StoreError> {
        self.str().map(str::to_string)
    }

    pub(crate) fn opt_string(&mut self) -> Result<Option<String>, StoreError> {
        match self.u8()? {
            0 => Ok(None),
            _ => self.string().map(Some),
        }
    }

    pub(crate) fn strings(&mut self) -> Result<Vec<String>, StoreError> {
        let n = self.var_usize()?;
        let mut v = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            v.push(self.string()?);
        }
        Ok(v)
    }
}

/// `u32` from the first 4 bytes (missing bytes read as 0).
pub(crate) fn le_u32(s: &[u8]) -> u32 {
    let mut a = [0u8; 4];
    for (d, b) in a.iter_mut().zip(s) {
        *d = *b;
    }
    u32::from_le_bytes(a)
}

/// `u64` from the first 8 bytes (missing bytes read as 0).
pub(crate) fn le_u64(s: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    for (d, b) in a.iter_mut().zip(s) {
        *d = *b;
    }
    u64::from_le_bytes(a)
}

/// `u32` big-endian (sort keys).
pub(crate) fn be_u32(s: &[u8]) -> u32 {
    let mut a = [0u8; 4];
    for (d, b) in a.iter_mut().zip(s) {
        *d = *b;
    }
    u32::from_be_bytes(a)
}

/// `u64` big-endian (sort keys).
pub(crate) fn be_u64(s: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    for (d, b) in a.iter_mut().zip(s) {
        *d = *b;
    }
    u64::from_be_bytes(a)
}

pub(crate) fn edge_kind_code(k: EdgeKind) -> u8 {
    match k {
        EdgeKind::Compile => 0,
        EdgeKind::Runtime => 1,
        EdgeKind::Data => 2,
        EdgeKind::Exports => 3,
        EdgeKind::Other => 4,
    }
}

pub(crate) fn edge_kind_of(code: u8) -> EdgeKind {
    match code {
        0 => EdgeKind::Compile,
        1 => EdgeKind::Runtime,
        2 => EdgeKind::Data,
        3 => EdgeKind::Exports,
        _ => EdgeKind::Other,
    }
}

pub(crate) fn state_code(s: PkgState) -> u8 {
    match s {
        PkgState::Ok => 0,
        PkgState::Failed => 1,
        PkgState::Hint => 2,
        PkgState::Stale => 3,
    }
}

pub(crate) fn state_of(code: u8) -> PkgState {
    match code {
        1 => PkgState::Failed,
        2 => PkgState::Hint,
        3 => PkgState::Stale,
        _ => PkgState::Ok,
    }
}

pub(crate) fn put_target(w: &mut W, t: &TargetRecord) {
    w.str(&t.name);
    w.str(&t.kind);
    w.var(u64::from(t.flags.0));
    w.var(u64::from(t.line));
    w.strs(&t.tags);
    w.strs(&t.srcs);
    w.var(t.deps.len() as u64);
    for (l, k) in &t.deps {
        w.str(l);
        w.u8(edge_kind_code(*k));
    }
    w.opt_str(t.main_class.as_deref());
    w.opt_str(t.test_class.as_deref());
    w.opt_str(t.main.as_deref());
    w.opt_str(t.importpath.as_deref());
    match &t.generator {
        Some((n, f)) => {
            w.u8(1);
            w.str(n);
            w.str(f);
        }
        None => w.u8(0),
    }
}

pub(crate) fn get_target(r: &mut R<'_>) -> Result<TargetRecord, StoreError> {
    let name = r.string()?;
    let kind = r.string()?;
    let flags = TargetFlags(u16::try_from(r.var()?).unwrap_or(u16::MAX));
    let line = u32::try_from(r.var()?).unwrap_or(0);
    let tags = r.strings()?;
    let srcs = r.strings()?;
    let n = r.var_usize()?;
    let mut deps = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let l = r.string()?;
        deps.push((l, edge_kind_of(r.u8()?)));
    }
    let main_class = r.opt_string()?;
    let test_class = r.opt_string()?;
    let main = r.opt_string()?;
    let importpath = r.opt_string()?;
    let generator = match r.u8()? {
        0 => None,
        _ => Some((r.string()?, r.string()?)),
    };
    Ok(TargetRecord { name, kind, flags, line, tags, srcs, deps, main_class, test_class, main, importpath, generator })
}

/// fnv1a64 of a target's canonical binary form (the `Patch` diff key, S-6): dependencies in display form, without
/// duplicates and sorted, so a record rebuilt from the CSR hashes like the queried one.
pub(crate) fn target_hash(t: &TargetRecord) -> u64 {
    target_hash_with(t, crate::record::edges_of(t))
}

/// [`target_hash`] with the record's [`crate::record::edges_of`] already computed.
pub(crate) fn target_hash_with(t: &TargetRecord, mut deps: Vec<(String, EdgeKind)>) -> u64 {
    deps.sort();
    let mut w = W::new();
    w.str(&t.name);
    w.str(&t.kind);
    w.var(u64::from(t.flags.0));
    w.var(u64::from(t.line));
    w.strs(&t.tags);
    w.strs(&t.srcs);
    w.var(deps.len() as u64);
    for (l, k) in &deps {
        w.str(l);
        w.u8(edge_kind_code(*k));
    }
    w.opt_str(t.main_class.as_deref());
    w.opt_str(t.test_class.as_deref());
    w.opt_str(t.main.as_deref());
    w.opt_str(t.importpath.as_deref());
    match &t.generator {
        Some((n, f)) => {
            w.u8(1);
            w.str(n);
            w.str(f);
        }
        None => w.u8(0),
    }
    gd_core::fnv1a64(&w.0)
}

pub(crate) fn put_package(w: &mut W, p: &PackageRecord) {
    put_package_head(w, p);
    w.var(p.targets.len() as u64);
    for t in &p.targets {
        put_target(w, t);
    }
}

/// The fields of [`put_package`] before the target count (a caller writes the count and targets itself).
pub(crate) fn put_package_head(w: &mut W, p: &PackageRecord) {
    w.str(&p.repo);
    w.str(&p.pkg);
    w.str(&p.build_file);
    w.u64(p.build_hash);
    w.u8(state_code(p.state));
    w.strs(&p.loads);
}

pub(crate) fn get_package(r: &mut R<'_>) -> Result<PackageRecord, StoreError> {
    let mut p = get_package_head(r)?;
    let n = r.var_usize()?;
    p.targets.reserve(n.min(1 << 16));
    for _ in 0..n {
        p.targets.push(get_target(r)?);
    }
    Ok(p)
}

/// The fields of [`put_package_head`] (no targets; the reader stops before the target count).
pub(crate) fn get_package_head(r: &mut R<'_>) -> Result<PackageRecord, StoreError> {
    let repo = r.string()?;
    let pkg = r.string()?;
    let build_file = r.string()?;
    let build_hash = r.u64()?;
    let state = state_of(r.u8()?);
    let loads = r.strings()?;
    Ok(PackageRecord { repo, pkg, build_file, build_hash, state, loads, targets: Vec::new() })
}

/// Package-level fields carried by an internal patch (a `Replace` of a large package turned into a diff, S-6).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PkgMeta {
    pub build_file: String,
    pub build_hash: u64,
    pub state: PkgState,
    pub loads: Vec<String>,
}

impl PkgMeta {
    pub(crate) fn of(p: &PackageRecord) -> Self {
        PkgMeta { build_file: p.build_file.clone(), build_hash: p.build_hash, state: p.state, loads: p.loads.clone() }
    }
}

/// One overlay operation as stored in `overlay.log` (the public [`PackageDelta`] plus the internal meta patch).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LogOp {
    Replace(PackageRecord),
    Patch { repo: String, pkg: String, meta: Option<PkgMeta>, upserts: Vec<TargetRecord>, removes: Vec<String> },
    Delete { repo: String, pkg: String },
}

impl LogOp {
    pub(crate) fn of(d: PackageDelta) -> Self {
        match d {
            PackageDelta::Replace(p) => LogOp::Replace(p),
            PackageDelta::Patch { repo, pkg, upserts, removes } => {
                LogOp::Patch { repo, pkg, meta: None, upserts, removes }
            }
            PackageDelta::Delete { repo, pkg } => LogOp::Delete { repo, pkg },
        }
    }

    pub(crate) fn key(&self) -> (&str, &str) {
        match self {
            LogOp::Replace(p) => (&p.repo, &p.pkg),
            LogOp::Patch { repo, pkg, .. } | LogOp::Delete { repo, pkg } => (repo, pkg),
        }
    }
}

/// One overlay entry: the `query_seq` of the query that produced it and the operation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LogEntry {
    pub query_seq: u64,
    pub op: LogOp,
}

impl From<DeltaEntry> for LogEntry {
    fn from(d: DeltaEntry) -> Self {
        LogEntry { query_seq: d.query_seq, op: LogOp::of(d.delta) }
    }
}

pub(crate) fn put_entry(w: &mut W, e: &LogEntry) {
    w.var(e.query_seq);
    match &e.op {
        LogOp::Replace(p) => {
            w.u8(0);
            put_package(w, p);
        }
        LogOp::Patch { repo, pkg, meta, upserts, removes } => {
            w.u8(1);
            w.str(repo);
            w.str(pkg);
            match meta {
                Some(m) => {
                    w.u8(1);
                    w.str(&m.build_file);
                    w.u64(m.build_hash);
                    w.u8(state_code(m.state));
                    w.strs(&m.loads);
                }
                None => w.u8(0),
            }
            w.var(upserts.len() as u64);
            for t in upserts {
                put_target(w, t);
            }
            w.strs(removes);
        }
        LogOp::Delete { repo, pkg } => {
            w.u8(2);
            w.str(repo);
            w.str(pkg);
        }
    }
}

pub(crate) fn get_entry(r: &mut R<'_>) -> Result<LogEntry, StoreError> {
    let query_seq = r.var()?;
    let op = match r.u8()? {
        0 => LogOp::Replace(get_package(r)?),
        1 => {
            let repo = r.string()?;
            let pkg = r.string()?;
            let meta = match r.u8()? {
                0 => None,
                _ => Some(PkgMeta {
                    build_file: r.string()?,
                    build_hash: r.u64()?,
                    state: state_of(r.u8()?),
                    loads: r.strings()?,
                }),
            };
            let n = r.var_usize()?;
            let mut upserts = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                upserts.push(get_target(r)?);
            }
            let removes = r.strings()?;
            LogOp::Patch { repo, pkg, meta, upserts, removes }
        }
        2 => LogOp::Delete { repo: r.string()?, pkg: r.string()? },
        t => return Err(StoreError::Corrupt(format!("unknown overlay op {t}"))),
    };
    Ok(LogEntry { query_seq, op })
}

/// Frames a checksummed record: `len u32 | fnv1a64 u64 | payload`.
pub(crate) fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 12);
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&gd_core::fnv1a64(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Splits checksummed frames; stops at the first truncated or corrupt frame. Returns the payloads and the byte length
/// of the valid prefix.
pub(crate) fn unframe(bytes: &[u8]) -> (Vec<&[u8]>, usize) {
    let mut out = Vec::new();
    let mut p = 0usize;
    while let Some(head) = bytes.get(p..p + 12) {
        let len = le_u32(head) as usize;
        let sum = le_u64(head.get(4..).unwrap_or(&[]));
        let Some(payload) = bytes.get(p + 12..p + 12 + len) else { break };
        if gd_core::fnv1a64(payload) != sum {
            break;
        }
        out.push(payload);
        p += 12 + len;
    }
    (out, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> TargetRecord {
        TargetRecord {
            name: "x".into(),
            kind: "java_library".into(),
            flags: TargetFlags(TargetFlags::TEST | TargetFlags::MANUAL),
            line: 12,
            tags: vec!["manual".into()],
            srcs: vec!["a/X.java".into()],
            deps: vec![("//b:y".into(), EdgeKind::Runtime), ("@@m//:z".into(), EdgeKind::Other)],
            main_class: Some("a.X".into()),
            test_class: None,
            main: None,
            importpath: Some("example.com/a".into()),
            generator: Some(("g".into(), "macro".into())),
        }
    }

    #[test]
    fn varint_round_trip() {
        for v in [0u64, 1, 127, 128, 300, u64::from(u32::MAX), u64::MAX] {
            let mut w = W::new();
            w.var(v);
            assert_eq!(R::new(&w.0).var().unwrap(), v);
        }
        assert!(R::new(&[0x80]).var().is_err());
    }

    #[test]
    fn records_round_trip() {
        let p = PackageRecord {
            repo: String::new(),
            pkg: "a".into(),
            build_file: "a/BUILD.bazel".into(),
            build_hash: 7,
            state: PkgState::Failed,
            loads: vec!["//tools:defs.bzl".into()],
            targets: vec![rec()],
        };
        let mut w = W::new();
        put_package(&mut w, &p);
        assert_eq!(get_package(&mut R::new(&w.0)).unwrap(), p);
        for op in [
            LogOp::Replace(p.clone()),
            LogOp::Patch {
                repo: "r".into(),
                pkg: "a".into(),
                meta: Some(PkgMeta::of(&p)),
                upserts: vec![rec()],
                removes: vec!["y".into()],
            },
            LogOp::Delete { repo: String::new(), pkg: "a".into() },
        ] {
            let e = LogEntry { query_seq: 99, op };
            let mut w = W::new();
            put_entry(&mut w, &e);
            assert_eq!(get_entry(&mut R::new(&w.0)).unwrap(), e);
        }
    }

    #[test]
    fn frames_stop_at_damage() {
        let mut b = frame(b"one");
        b.extend(frame(b"two"));
        let (v, n) = unframe(&b);
        assert_eq!(v, vec![&b"one"[..], &b"two"[..]]);
        assert_eq!(n, b.len());
        let (v, n) = unframe(&b[..b.len() - 1]);
        assert_eq!(v.len(), 1);
        assert_eq!(n, 15);
        let mut bad = b.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert_eq!(unframe(&bad).0.len(), 1);
    }
}
