//! A small read-only ZIP reader for source jars (docs/DESIGN-v4-lsp.md §2.1, the gensrc materialiser): the central
//! directory, stored (method 0) and deflated (method 8, RFC 1951) entries, CRC-32 checked. No ZIP64, no encryption,
//! no other methods (an entry using one is reported and skipped). The dependency policy allows no new crates, and
//! srcjars are small, plain archives (`singlejar`, `zipper`, protoc's `--java_out=x.srcjar`).

use std::fmt;

/// An archive error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipError(pub String);

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(msg: impl Into<String>) -> Result<T, ZipError> {
    Err(ZipError(msg.into()))
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, ZipError> {
    match b.get(at..at.saturating_add(2)).and_then(|s| <[u8; 2]>::try_from(s).ok()) {
        Some(s) => Ok(u16::from_le_bytes(s)),
        None => err("truncated archive"),
    }
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, ZipError> {
    match b.get(at..at.saturating_add(4)).and_then(|s| <[u8; 4]>::try_from(s).ok()) {
        Some(s) => Ok(u32::from_le_bytes(s)),
        None => err("truncated archive"),
    }
}

/// One entry of the central directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The name as stored (`/`-separated; directories end with `/`).
    pub name: String,
    method: u16,
    crc: u32,
    compressed: usize,
    size: usize,
    local_offset: usize,
}

impl Entry {
    /// Uncompressed size.
    pub fn size(&self) -> usize {
        self.size
    }

    /// A directory entry.
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// The entries of an archive held in memory.
pub fn entries(b: &[u8]) -> Result<Vec<Entry>, ZipError> {
    // End of central directory: the last `PK\5\6` within the final 64 KiB + 22 bytes.
    let min = b.len().saturating_sub(22 + 0xffff);
    let mut eocd = None;
    let mut i = b.len().saturating_sub(22);
    loop {
        if b.get(i..i + 4) == Some(&[0x50, 0x4b, 0x05, 0x06][..]) {
            eocd = Some(i);
            break;
        }
        if i == min || i == 0 {
            break;
        }
        i -= 1;
    }
    let Some(eocd) = eocd else { return err("not a zip archive (no end of central directory)") };
    let count = usize::from(u16_at(b, eocd + 10)?);
    let cd_offset = u32_at(b, eocd + 16)? as usize;
    if count == 0xffff || cd_offset == 0xffff_ffff {
        return err("ZIP64 archives are not supported");
    }
    let mut out = Vec::with_capacity(count);
    let mut p = cd_offset;
    for _ in 0..count {
        if u32_at(b, p)? != 0x0201_4b50 {
            return err("bad central directory entry");
        }
        let method = u16_at(b, p + 10)?;
        let crc = u32_at(b, p + 16)?;
        let compressed = u32_at(b, p + 20)? as usize;
        let size = u32_at(b, p + 24)? as usize;
        let name_len = usize::from(u16_at(b, p + 28)?);
        let extra_len = usize::from(u16_at(b, p + 30)?);
        let comment_len = usize::from(u16_at(b, p + 32)?);
        let local_offset = u32_at(b, p + 42)? as usize;
        let name = b.get(p + 46..p + 46 + name_len).ok_or_else(|| ZipError("truncated entry name".into()))?;
        out.push(Entry {
            name: String::from_utf8_lossy(name).into_owned(),
            method,
            crc,
            compressed,
            size,
            local_offset,
        });
        p += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

/// The contents of one entry (`max` = the largest size accepted).
pub fn read(b: &[u8], e: &Entry, max: usize) -> Result<Vec<u8>, ZipError> {
    if e.size > max {
        return err(format!("{}: {} bytes (limit {max})", e.name, e.size));
    }
    let lo = e.local_offset;
    if u32_at(b, lo)? != 0x0403_4b50 {
        return err(format!("{}: bad local header", e.name));
    }
    let name_len = usize::from(u16_at(b, lo + 26)?);
    let extra_len = usize::from(u16_at(b, lo + 28)?);
    let start = lo + 30 + name_len + extra_len;
    let data = b.get(start..start + e.compressed).ok_or_else(|| ZipError(format!("{}: truncated data", e.name)))?;
    let out = match e.method {
        0 => data.to_vec(),
        8 => inflate(data, e.size)?,
        m => return err(format!("{}: compression method {m} is not supported", e.name)),
    };
    if out.len() != e.size {
        return err(format!("{}: size {} != {}", e.name, out.len(), e.size));
    }
    if crc32(&out) != e.crc {
        return err(format!("{}: CRC mismatch", e.name));
    }
    Ok(out)
}

/// CRC-32 (IEEE 802.3, reflected).
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &byte in data {
        c ^= u32::from(byte);
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
        }
    }
    !c
}

// ---------------------------------------------------------------------------------------------------------------------
// Inflate (RFC 1951)
// ---------------------------------------------------------------------------------------------------------------------

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u32,
    nbits: u32,
}

impl Bits<'_> {
    fn need(&mut self, n: u32) -> Result<(), ZipError> {
        while self.nbits < n {
            let Some(&byte) = self.data.get(self.pos) else { return err("deflate: unexpected end of data") };
            self.pos += 1;
            self.bit |= u32::from(byte) << self.nbits;
            self.nbits += 8;
        }
        Ok(())
    }

    fn take(&mut self, n: u32) -> Result<u32, ZipError> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let v = self.bit & ((1u32 << n) - 1);
        self.bit >>= n;
        self.nbits -= n;
        Ok(v)
    }

    fn align(&mut self) {
        self.bit = 0;
        self.nbits = 0;
    }
}

/// A canonical Huffman code: counts per length and the symbols in code order.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Huffman, ZipError> {
        let mut counts = [0u16; 16];
        for &l in lengths.iter().filter(|l| **l != 0) {
            let slot = counts.get_mut(usize::from(l)).ok_or_else(|| ZipError("deflate: bad code length".into()))?;
            *slot += 1;
        }
        // offs[len] = the first index of the symbols of length `len` in code order.
        let mut offs = [0u16; 16];
        let mut acc = 0u16;
        for (o, c) in offs.iter_mut().zip(counts.iter()) {
            *o = acc;
            acc = acc.saturating_add(*c);
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0
                && let Some(o) = offs.get_mut(usize::from(l))
            {
                if let Some(slot) = symbols.get_mut(usize::from(*o)) {
                    *slot = sym as u16;
                }
                *o += 1;
            }
        }
        Ok(Huffman { counts, symbols })
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, ZipError> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for &c in self.counts.iter().skip(1) {
            code |= bits.take(1)? as i32;
            let count = i32::from(c);
            if code - count < first {
                return self
                    .symbols
                    .get((index + (code - first)) as usize)
                    .copied()
                    .ok_or_else(|| ZipError("deflate: bad code".into()));
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        err("deflate: invalid Huffman code")
    }
}

const LEN_BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// Decompresses raw deflate data (`size_hint` = the expected output size; the output never grows beyond it by more
/// than one block's worth of slack, so a corrupt stream cannot exhaust memory).
pub fn inflate(data: &[u8], size_hint: usize) -> Result<Vec<u8>, ZipError> {
    let limit = size_hint.saturating_add(1 << 16);
    let mut out: Vec<u8> = Vec::with_capacity(size_hint.min(64 << 20));
    let mut bits = Bits { data, pos: 0, bit: 0, nbits: 0 };
    loop {
        let last = bits.take(1)? == 1;
        match bits.take(2)? {
            0 => {
                bits.align();
                let len = usize::from(u16_at(data, bits.pos)?);
                let nlen = usize::from(u16_at(data, bits.pos + 2)?);
                if len != (!nlen & 0xffff) {
                    return err("deflate: bad stored block length");
                }
                bits.pos += 4;
                let chunk = data.get(bits.pos..bits.pos + len).ok_or_else(|| ZipError("deflate: truncated".into()))?;
                out.extend_from_slice(chunk);
                bits.pos += len;
            }
            1 => {
                let l: Vec<u8> = (0..288usize)
                    .map(|i| match i {
                        0..=143 => 8,
                        144..=255 => 9,
                        256..=279 => 7,
                        _ => 8,
                    })
                    .collect();
                let lit = Huffman::new(&l)?;
                let dist = Huffman::new(&[5u8; 30])?;
                codes(&mut bits, &mut out, &lit, &dist, limit)?;
            }
            2 => {
                let nlen = bits.take(5)? as usize + 257;
                let ndist = bits.take(5)? as usize + 1;
                let ncode = bits.take(4)? as usize + 4;
                const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                let mut cl = [0u8; 19];
                for &o in ORDER.iter().take(ncode) {
                    let v = bits.take(3)? as u8;
                    if let Some(slot) = cl.get_mut(o) {
                        *slot = v;
                    }
                }
                let clh = Huffman::new(&cl)?;
                let mut lengths: Vec<u8> = Vec::with_capacity(nlen + ndist);
                while lengths.len() < nlen + ndist {
                    let sym = clh.decode(&mut bits)?;
                    match sym {
                        0..=15 => lengths.push(sym as u8),
                        16 => {
                            let prev =
                                *lengths.last().ok_or_else(|| ZipError("deflate: repeat without length".into()))?;
                            let n = 3 + bits.take(2)? as usize;
                            lengths.extend(std::iter::repeat_n(prev, n));
                        }
                        17 => {
                            let n = 3 + bits.take(3)? as usize;
                            lengths.extend(std::iter::repeat_n(0, n));
                        }
                        _ => {
                            let n = 11 + bits.take(7)? as usize;
                            lengths.extend(std::iter::repeat_n(0, n));
                        }
                    }
                }
                if lengths.len() > nlen + ndist {
                    return err("deflate: too many code lengths");
                }
                let (lit_lengths, dist_lengths) = lengths.split_at(nlen);
                let lit = Huffman::new(lit_lengths)?;
                let dist = Huffman::new(dist_lengths)?;
                codes(&mut bits, &mut out, &lit, &dist, limit)?;
            }
            _ => return err("deflate: invalid block type"),
        }
        if out.len() > limit {
            return err("deflate: output larger than announced");
        }
        if last {
            return Ok(out);
        }
    }
}

fn codes(bits: &mut Bits<'_>, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman, limit: usize) -> Result<(), ZipError> {
    loop {
        let sym = lit.decode(bits)?;
        match sym {
            0..=255 => out.push(sym as u8),
            256 => return Ok(()),
            _ => {
                let i = usize::from(sym - 257);
                let (Some(&base), Some(&extra)) = (LEN_BASE.get(i), LEN_EXTRA.get(i)) else {
                    return err("deflate: bad length symbol");
                };
                let len = usize::from(base) + bits.take(u32::from(extra))? as usize;
                let d = usize::from(dist.decode(bits)?);
                let (Some(&dbase), Some(&dextra)) = (DIST_BASE.get(d), DIST_EXTRA.get(d)) else {
                    return err("deflate: bad distance symbol");
                };
                let back = usize::from(dbase) + bits.take(u32::from(dextra))? as usize;
                if back > out.len() {
                    return err("deflate: distance too far back");
                }
                let start = out.len() - back;
                for k in 0..len {
                    let b = out.get(start + k).copied().ok_or_else(|| ZipError("deflate: bad copy".into()))?;
                    out.push(b);
                }
                if out.len() > limit {
                    return err("deflate: output larger than announced");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zip made by Python's `zipfile` (deflated `a/B.java` with repeated text, stored `META-INF/MANIFEST.MF`, a
    /// directory entry).
    fn sample() -> Vec<u8> {
        let hex = include_str!("zip_sample.hex");
        let digits: Vec<u8> = hex.bytes().filter(u8::is_ascii_hexdigit).collect();
        digits.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()).collect()
    }

    #[test]
    fn reads_stored_and_deflated_entries() {
        let b = sample();
        let es = entries(&b).unwrap();
        let names: Vec<&str> = es.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["META-INF/MANIFEST.MF", "a/", "a/B.java", "a/C.kt"]);
        let java = read(&b, &es[2], 1 << 20).unwrap();
        let text = String::from_utf8(java).unwrap();
        assert!(text.starts_with("package a;\n"), "{text}");
        assert_eq!(text.matches("hello world").count(), 200);
        assert_eq!(read(&b, &es[0], 1 << 20).unwrap(), b"Manifest-Version: 1.0\r\n\r\n");
        assert_eq!(String::from_utf8(read(&b, &es[3], 1 << 20).unwrap()).unwrap(), "package a\n\nclass C\n");
        assert!(es[1].is_dir());
        assert!(read(&b, &es[2], 10).is_err(), "size limit");
    }

    #[test]
    fn rejects_garbage() {
        assert!(entries(b"not a zip").is_err());
        assert!(entries(&[]).is_err());
        let mut b = sample();
        let es = entries(&b).unwrap();
        // Corrupt the deflated data: CRC or decode error, never a panic.
        let at = es[2].local_offset + 30 + es[2].name.len() + 5;
        b[at] ^= 0xff;
        assert!(read(&b, &es[2], 1 << 20).is_err());
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert!(inflate(&[0xff, 0xff], 10).is_err());
    }
}
