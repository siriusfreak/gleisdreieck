//! `target.search` (§5.6.6): a parallel scan of `names.arena` (`memchr2` on the first query byte, ASCII
//! case-insensitive verify) plus a package-path pass for label-only matches, top-k per chunk with a bounded heap,
//! overlay targets ranked separately and merged. Ranking is the shared `gd_index::query::rank` (E-20), so pages equal
//! `TargetIndex::search` order. Short queries (S-19): 1–2 bytes first collect name prefixes only; when they fill the
//! page, the substring scan is skipped (the result is identical, the total is then unknown).

use crate::base::Base;
use crate::snapshot::{Snapshot, offset_of};
use crate::{CancelToken, ScopeBits, StoreError, TargetId};
use gd_index::query::{ci_find, match_range, normalize_query, rank_class};

use gd_index::{KindFilter, Page, PageReq, SearchFilter, SearchHit, TargetFlags};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Default page size of a search without limit.
const DEFAULT_LIMIT: usize = 50;
/// Packages per work item of the pruned scan.
const SLICE: usize = 512;
/// Bases smaller than this are scanned on one thread.
const PARALLEL_MIN: u32 = 50_000;

/// One ranked candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cand {
    class: u8,
    ext: bool,
    len: u32,
    label: String,
    id: TargetId,
}

impl Ord for Cand {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.class, self.ext, self.len, self.label.as_str()).cmp(&(o.class, o.ext, o.len, o.label.as_str()))
    }
}

impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// A bounded max-heap keeping the `k` best candidates.
struct TopK {
    k: usize,
    heap: BinaryHeap<Cand>,
}

impl TopK {
    fn new(k: usize) -> Self {
        // `k` = offset + limit comes from the client's cursor: reserve a bounded amount and let the heap grow with
        // the matches (at most the number of targets) instead of trusting it.
        TopK { k, heap: BinaryHeap::with_capacity(k.saturating_add(1).min(4096)) }
    }

    /// Whether a candidate with this prefix could enter (labels decide ties).
    fn wants(&self, class: u8, ext: bool, len: u32) -> Ordering {
        if self.heap.len() < self.k {
            return Ordering::Less;
        }
        match self.heap.peek() {
            Some(w) => (class, ext, len).cmp(&(w.class, w.ext, w.len)),
            None => Ordering::Greater,
        }
    }

    /// Whether any candidate of this class/repository could still enter.
    fn could_take(&self, class: u8, ext: bool) -> bool {
        self.heap.len() < self.k || self.heap.peek().is_some_and(|w| (class, ext) <= (w.class, w.ext))
    }

    /// The worst name class (0–2) a candidate with labels of at least `min_len` bytes could still enter with;
    /// `None` = nothing from there can enter.
    fn max_name_class(&self, ext: bool, min_len: u32) -> Option<u8> {
        if self.heap.len() < self.k {
            return Some(2);
        }
        let w = self.heap.peek()?;
        (0..=2u8).rev().find(|&c| (c, ext, min_len) <= (w.class, w.ext, w.len))
    }

    fn offer(&mut self, class: u8, ext: bool, len: u32, id: TargetId, label: impl FnOnce() -> String) {
        if self.k == 0 {
            return;
        }
        match self.wants(class, ext, len) {
            Ordering::Greater => {}
            Ordering::Less => self.push(Cand { class, ext, len, label: label(), id }),
            Ordering::Equal => {
                let c = Cand { class, ext, len, label: label(), id };
                if self.heap.peek().is_none_or(|w| c < *w) {
                    self.push(c);
                }
            }
        }
    }

    /// Like [`TopK::offer`], comparing a tie by label parts before allocating the label.
    fn offer_parts(&mut self, class: u8, ext: bool, len: u32, id: TargetId, parts: &[&[u8]]) {
        if self.k == 0 {
            return;
        }
        let build = || String::from_utf8_lossy(&parts.concat()).into_owned();
        match self.wants(class, ext, len) {
            Ordering::Greater => {}
            Ordering::Less => self.push(Cand { class, ext, len, label: build(), id }),
            Ordering::Equal => {
                if self.heap.peek().is_none_or(|w| cmp_parts(parts, &w.label) == Ordering::Less) {
                    self.push(Cand { class, ext, len, label: build(), id });
                }
            }
        }
    }

    fn push(&mut self, c: Cand) {
        self.heap.push(c);
        if self.heap.len() > self.k {
            self.heap.pop();
        }
    }
}

struct Scan<'a> {
    snap: &'a Snapshot,
    b: &'a Base,
    bi: usize,
    q: &'a str,
    qb: &'a [u8],
    ascii: bool,
    /// The query may equal or prefix a label (contains `/`, `:` or `@`).
    labelish: bool,
    kind: &'a KindFilter,
    kind_id: Option<Option<u16>>,
    hidden: bool,
    /// `@@repo` (empty for the main repository).
    repo_at: String,
    /// `in_scope_only`: the root's scope bits.
    scope: Option<&'a ScopeBits>,
}

/// ASCII case-insensitive `hay.starts_with(needle)` (`needle` lowercase).
#[inline]
fn ci_starts(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay.iter().zip(needle).all(|(h, n)| h.to_ascii_lowercase() == *n)
}

/// ASCII case-insensitive find (`needle` lowercase, non-empty), anchored with `memchr2` on its first byte.
fn ci_find_fast(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let &c = needle.first()?;
    let (lc, uc) = (c.to_ascii_lowercase(), c.to_ascii_uppercase());
    let mut pos = 0usize;
    while pos + needle.len() <= hay.len() {
        let rest = hay.get(pos..)?;
        let i = if lc == uc { memchr::memchr(lc, rest)? } else { memchr::memchr2(lc, uc, rest)? };
        if ci_starts(rest.get(i..)?, needle) {
            return Some(pos + i);
        }
        pos += i + 1;
    }
    None
}

/// Compares a label given in parts with `label` (no allocation; slice comparisons, not a byte iterator).
fn cmp_parts(parts: &[&[u8]], label: &str) -> Ordering {
    let mut rest = label.as_bytes();
    for p in parts {
        let n = p.len().min(rest.len());
        match p.get(..n).cmp(&rest.get(..n)) {
            Ordering::Equal => {}
            o => return o,
        }
        if p.len() > rest.len() {
            return Ordering::Greater;
        }
        rest = rest.get(n..).unwrap_or(&[]);
    }
    if rest.is_empty() { Ordering::Equal } else { Ordering::Less }
}

impl Scan<'_> {
    fn keep(&self, t: u32) -> bool {
        let row = self.b.trow(t);
        let ok = match (self.kind, self.kind_id) {
            (KindFilter::Kind(_), Some(id)) => id == Some(row.kind),
            (k, _) => k.keeps("", TargetFlags(row.flags)),
        };
        ok && (!self.hidden || self.snap.base_visible(self.b, self.bi, t))
            && self.scope.is_none_or(|s| s.contains(self.id(t)))
    }

    fn all_kept(&self) -> bool {
        !self.hidden && *self.kind == KindFilter::Any && self.scope.is_none()
    }

    fn id(&self, t: u32) -> TargetId {
        TargetId(self.snap.bases.global(self.bi, t))
    }

    /// Byte length of `//pkg:` / `@@repo//pkg:`.
    fn plen(&self, p: u32) -> usize {
        self.repo_at.len() + 3 + self.b.pkg_bytes(p).len()
    }

    fn prefix_into(&self, p: u32, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(self.repo_at.as_bytes());
        out.extend_from_slice(b"//");
        out.extend_from_slice(self.b.pkg_bytes(p));
        out.push(b':');
        if !self.ascii {
            let l = String::from_utf8_lossy(out).to_lowercase();
            out.clear();
            out.extend_from_slice(l.as_bytes());
        }
    }

    fn len_of(&self, plen: usize, t: u32) -> u32 {
        u32::try_from(plen + self.b.name_bytes(t).len()).unwrap_or(u32::MAX)
    }

    /// Names containing the query in targets `[lo, hi)`: ascending `(target, name class 0/1/2)`.
    fn name_hits(&self, lo: u32, hi: u32, prefix_only: bool, tok: &CancelToken) -> Result<Vec<(u32, u8)>, StoreError> {
        let mut out = Vec::new();
        let qb = self.qb;
        if lo >= hi {
            return Ok(out);
        }
        if !self.ascii {
            for t in lo..hi {
                if (t - lo).is_multiple_of(1 << 16) {
                    tok.check()?;
                }
                if let Some(c) = rank_class(self.q, "", self.b.name(t))
                    && (!prefix_only || c <= 1)
                {
                    out.push((t, c));
                }
            }
            return Ok(out);
        }
        if prefix_only {
            for t in lo..hi {
                if (t - lo).is_multiple_of(1 << 16) {
                    tok.check()?;
                }
                let n = self.b.name_bytes(t);
                if ci_starts(n, qb) {
                    out.push((t, u8::from(n.len() != qb.len())));
                }
            }
            return Ok(out);
        }
        let arena = self.b.names_lower();
        let start = self.b.trow(lo).name_off as usize;
        let end = if hi < self.b.n() { self.b.trow(hi).name_off as usize } else { arena.len() };
        let hay = arena.get(start..end).unwrap_or(&[]);
        let mut t = lo;
        let mut last = u32::MAX;
        for (steps, cand) in memchr::memmem::find_iter(hay, qb).enumerate() {
            let abs = start + cand;
            while t + 1 < hi && self.b.trow(t + 1).name_off as usize <= abs {
                t += 1;
            }
            if t != last {
                last = t;
                let class = if self.b.trow(t).name_off as usize == abs {
                    u8::from(self.b.name_bytes(t).len() != qb.len())
                } else {
                    2
                };
                out.push((t, class));
            }
            if steps.is_multiple_of(1 << 14) {
                tok.check()?;
            }
        }
        Ok(out)
    }

    /// Scans packages `[p0, p1)`: name hits and label-only hits into `top`; returns the match count.
    fn run(&self, p0: u32, p1: u32, prefix_only: bool, top: &mut TopK, tok: &CancelToken) -> Result<u64, StoreError> {
        if p0 >= p1 {
            return Ok(0);
        }
        let lo = self.b.row(p0).first_target;
        let last = self.b.row(p1 - 1);
        let hi = last.first_target + last.n_targets;
        let ext = !self.repo_at.is_empty();
        let mut count = 0u64;
        let hits = self.name_hits(lo, hi, prefix_only, tok)?;
        let mut cur_pkg = u32::MAX;
        let mut plen = 0usize;
        for &(t, nclass) in &hits {
            if !self.keep(t) {
                continue;
            }
            let row = self.b.trow(t);
            if row.pkg != cur_pkg {
                cur_pkg = row.pkg;
                plen = self.plen(cur_pkg);
            }
            count += 1;
            if !self.labelish && !top.could_take(nclass, ext) {
                continue;
            }
            let len = self.len_of(plen, t);
            if self.labelish {
                let label = self.b.label(t);
                let Some(class) = rank_class(self.q, &label, self.b.name(t)) else { continue };
                top.offer(class, ext, len, self.id(t), || label);
            } else {
                // No `/`, `:` or `@`: the label cannot equal or start with the query; the name decides.
                let pkg = self.b.pkg_bytes(row.pkg);
                let parts: [&[u8]; 5] = [self.repo_at.as_bytes(), b"//", pkg, b":", self.b.name_bytes(t)];
                top.offer_parts(nclass, ext, len, self.id(t), &parts);
            }
        }
        if prefix_only {
            return Ok(count);
        }
        // Label-only matches: the query inside the package prefix, or (with `:`) spanning prefix and name.
        let qb = self.qb;
        let mut pbuf: Vec<u8> = Vec::with_capacity(128);
        let spanning_possible = self.q.contains(':');
        for p in p0..p1 {
            if (p - p0).is_multiple_of(4096) {
                tok.check()?;
            }
            let row = self.b.row(p);
            if row.n_targets == 0 {
                continue;
            }
            self.prefix_into(p, &mut pbuf);
            let inside = if self.ascii { ci_find_fast(&pbuf, qb) } else { ci_find(&pbuf, qb) };
            let range = row.targets();
            let a = hits.partition_point(|h| h.0 < range.start);
            let b = hits.partition_point(|h| h.0 < range.end);
            let in_hits = |t: u32| hits.get(a..b).unwrap_or(&[]).binary_search_by_key(&t, |h| h.0).is_ok();
            let plen = self.plen(p);
            if let Some(at) = inside {
                let class = if at == 0 { 3 } else { 4 };
                if self.all_kept() {
                    count += u64::from(row.n_targets) - (b - a) as u64;
                } else {
                    count += range.clone().filter(|&t| !in_hits(t) && self.keep(t)).count() as u64;
                }
                if !top.could_take(class, ext) {
                    continue;
                }
                let pkg = self.b.pkg_bytes(p);
                for t in range {
                    if in_hits(t) || !self.keep(t) {
                        continue;
                    }
                    let parts: [&[u8]; 5] = [self.repo_at.as_bytes(), b"//", pkg, b":", self.b.name_bytes(t)];
                    top.offer_parts(class, ext, self.len_of(plen, t), self.id(t), &parts);
                }
                continue;
            }
            if !spanning_possible {
                continue;
            }
            let spans: Vec<usize> = (1..qb.len().min(pbuf.len() + 1))
                .filter(|&k| {
                    pbuf.len() >= k && ci_starts(pbuf.get(pbuf.len() - k..).unwrap_or(&[]), qb.get(..k).unwrap_or(&[]))
                })
                .collect();
            if spans.is_empty() {
                continue;
            }
            for t in range {
                if in_hits(t) || !self.keep(t) {
                    continue;
                }
                let nb = self.b.name_bytes(t);
                let nl;
                let nb = if self.ascii {
                    nb
                } else {
                    nl = String::from_utf8_lossy(nb).to_lowercase();
                    nl.as_bytes()
                };
                let Some(&k) = spans.iter().find(|&&k| ci_starts(nb, qb.get(k..).unwrap_or(&[]))) else { continue };
                count += 1;
                let len = self.len_of(plen, t);
                if self.ascii {
                    // The query contains `:`, so the name cannot contain it: the label decides. It starts at the
                    // label's first byte iff it covers the whole prefix; it equals the label iff it also ends there.
                    let starts = spans.contains(&pbuf.len()) && ci_starts(nb, qb.get(pbuf.len()..).unwrap_or(&[]));
                    let class = if starts && nb.len() + pbuf.len() == qb.len() {
                        0
                    } else if starts {
                        3
                    } else {
                        4
                    };
                    let _ = k;
                    if top.could_take(class, ext) {
                        let pkg = self.b.pkg_bytes(p);
                        let parts: [&[u8]; 5] = [self.repo_at.as_bytes(), b"//", pkg, b":", self.b.name_bytes(t)];
                        top.offer_parts(class, ext, len, self.id(t), &parts);
                    }
                } else {
                    let label = self.b.label(t);
                    let Some(class) = rank_class(self.q, &label, self.b.name(t)) else { continue };
                    top.offer(class, ext, len, self.id(t), || label);
                }
            }
        }
        Ok(count)
    }

    /// The common case (ASCII query without `/`, `:`, `@`). Packages come shortest-possible-label first (`order`
    /// slices pulled by the workers) and share a bound (`bound` = the best k-th key any worker has seen), so the
    /// heaps fill with the best candidates early; a package whose shortest possible label cannot beat the bound is
    /// only checked for name prefixes (or exact names, or not at all), and the total becomes unknown.
    /// Returns (matches counted, exact).
    fn run_pruned(
        &self,
        slice: &[u32],
        top: &mut TopK,
        bound: &std::sync::atomic::AtomicU64,
        seed: Option<&(u64, String)>,
        tok: &CancelToken,
    ) -> Result<(u64, bool), StoreError> {
        use std::sync::atomic::Ordering as AO;
        let ext = !self.repo_at.is_empty();
        let qb = self.qb;
        let qlen = qb.len();
        let mut count = 0u64;
        let mut exact = true;
        let mut pbuf: Vec<u8> = Vec::with_capacity(128);
        let mut hits: Vec<u32> = Vec::new();
        let arena = self.b.names_lower();
        let all_kept = self.all_kept();
        let finder = memchr::memmem::Finder::new(qb);
        let key = |class: u8, ext: bool, len: u32| (u64::from(class) << 40) | (u64::from(ext) << 39) | u64::from(len);
        for (i, &p) in slice.iter().enumerate() {
            if i.is_multiple_of(256) {
                tok.check()?;
            }
            let row = self.b.row(p);
            let range = row.targets();
            let plen = self.plen(p);
            let pkg = self.b.pkg_bytes(p);
            let shortest = usize::from(self.b.min_name_len.get(p as usize).copied().unwrap_or(0));
            let min_len = u32::try_from(plen + qlen.max(shortest)).unwrap_or(u32::MAX);
            // The worst class that can still enter: local heap and the shared bound.
            let shared = bound.load(AO::Relaxed);
            let local = top.max_name_class(ext, min_len);
            let mut maxc = (0..=2u8).rev().find(|&c| key(c, ext, min_len) <= shared && local.is_some_and(|m| c <= m));
            // A tie on (class, repository, length) with the local worst entry is decided by the label: every label of
            // this package starts with its prefix, so a prefix above the worst label's cannot win.
            // The seed (the k-th best of the first slice, computed before the workers start) bounds every worker.
            if let Some((sk, _)) = seed {
                maxc = maxc.and_then(|m| (0..=m).rev().find(|&c| key(c, ext, min_len) <= *sk));
            }
            let parts: [&[u8]; 4] = [self.repo_at.as_bytes(), b"//", pkg, b":"];
            let above = |label: &str| {
                let wl = label.as_bytes();
                let n = plen.min(wl.len());
                cmp_parts(&parts, std::str::from_utf8(wl.get(..n).unwrap_or(&[])).unwrap_or("")) == Ordering::Greater
            };
            if maxc == Some(2) {
                let local_tie = top.heap.len() >= top.k
                    && top.heap.peek().is_some_and(|w| (w.class, w.ext, w.len) == (2, ext, min_len) && above(&w.label));
                let seed_tie = seed.is_some_and(|(sk, sl)| *sk == key(2, ext, min_len) && above(sl));
                if local_tie || seed_tie {
                    maxc = Some(1);
                }
            }
            let full = maxc == Some(2);
            hits.clear();
            let inside_at = if full || bound_class(shared) >= 3 {
                self.prefix_into(p, &mut pbuf);
                ci_find_fast(&pbuf, qb)
            } else {
                exact = false;
                None
            };
            if full {
                let start = self.b.trow(range.start).name_off as usize;
                let end = if range.end < self.b.n() { self.b.trow(range.end).name_off as usize } else { arena.len() };
                let hay = arena.get(start..end).unwrap_or(&[]);
                let mut t = range.start;
                let mut last = u32::MAX;
                for cand in finder.find_iter(hay) {
                    let abs = start + cand;
                    while t + 1 < range.end && self.b.trow(t + 1).name_off as usize <= abs {
                        t += 1;
                    }
                    if t == last {
                        continue;
                    }
                    last = t;
                    if inside_at.is_some() {
                        hits.push(t);
                    }
                    if !all_kept && !self.keep(t) {
                        continue;
                    }
                    count += 1;
                    let n = self.b.name_bytes(t);
                    let class = if self.b.trow(t).name_off as usize == abs { u8::from(n.len() != qlen) } else { 2 };
                    let len = self.len_of(plen, t);
                    if top.max_name_class(ext, len).is_some_and(|m| class <= m) {
                        let parts: [&[u8]; 5] = [self.repo_at.as_bytes(), b"//", pkg, b":", n];
                        top.offer_parts(class, ext, len, self.id(t), &parts);
                    }
                }
            } else {
                exact = false;
                if let Some(maxc) = maxc {
                    // Prefix candidates only: check the lowercased arena at each name start (one row load per name).
                    let q0 = qb.first().copied().unwrap_or(0);
                    for t in range.clone() {
                        let off = self.b.trow(t).name_off as usize;
                        if arena.get(off) != Some(&q0) || !arena.get(off..).is_some_and(|r| r.starts_with(qb)) {
                            continue;
                        }
                        let n = self.b.name_bytes(t);
                        if (maxc == 1 || n.len() == qlen) && self.keep(t) {
                            let class = u8::from(n.len() != qlen);
                            let parts: [&[u8]; 5] = [self.repo_at.as_bytes(), b"//", pkg, b":", n];
                            top.offer_parts(class, ext, self.len_of(plen, t), self.id(t), &parts);
                        }
                    }
                }
            }
            // Label-only matches: the query inside the package path.
            if let Some(at) = inside_at {
                let class = if at == 0 { 3 } else { 4 };
                if full {
                    count += range.clone().filter(|t| hits.binary_search(t).is_err() && self.keep(*t)).count() as u64;
                }
                // The same bounds as for names, with this class: shortest label, shared/seed key, label ties.
                // Label-only names need not contain the query: the shortest name bounds them.
                let k_in = key(class, ext, u32::try_from(plen + shortest).unwrap_or(u32::MAX));
                let local_ok = top.heap.len() < top.k
                    || top.heap.peek().is_some_and(|w| {
                        let wk = key(w.class, w.ext, w.len);
                        k_in < wk || (k_in == wk && !above(&w.label))
                    });
                let seed_ok = seed.is_none_or(|(sk, sl)| k_in < *sk || (k_in == *sk && !above(sl)));
                if local_ok && seed_ok && k_in <= shared {
                    for t in range {
                        if hits.binary_search(&t).is_ok() || !self.keep(t) {
                            continue;
                        }
                        if !full && ci_find_fast(self.b.name_bytes(t), qb).is_some() {
                            continue; // a name match: ranked better, handled above
                        }
                        let parts: [&[u8]; 5] = [self.repo_at.as_bytes(), b"//", pkg, b":", self.b.name_bytes(t)];
                        top.offer_parts(class, ext, self.len_of(plen, t), self.id(t), &parts);
                    }
                }
            }
            if top.heap.len() >= top.k
                && let Some(w) = top.heap.peek()
            {
                bound.fetch_min(key(w.class, w.ext, w.len), AO::Relaxed);
            }
        }
        Ok((count, exact))
    }

    /// The empty query: label order, first `k` passing targets (all class 0, no length tie-break).
    fn run_empty(&self, top: &mut TopK) -> u64 {
        let ext = !self.repo_at.is_empty();
        let mut count = 0u64;
        for &p in self.b.pkgs_in_label_order() {
            let range = self.b.row(p).targets();
            if self.all_kept() && top.heap.len() >= top.k {
                count += range.len() as u64;
                continue;
            }
            for t in range {
                if self.keep(t) {
                    count += 1;
                    if top.heap.len() < top.k {
                        top.offer(0, ext, 0, self.id(t), || self.b.label(t));
                    }
                }
            }
        }
        count
    }
}

/// Whether the query occurs in more than 4 % of the names (sampled: 4 × 256 KiB of the lowercased arena).
fn dense(b: &Base, q: &[u8]) -> bool {
    let arena = b.names_lower();
    const PART: usize = 256 << 10;
    if arena.len() <= 4 * PART {
        return memchr::memmem::find_iter(arena, q).count() * 25 > b.n() as usize;
    }
    let f = memchr::memmem::Finder::new(q);
    let step = arena.len() / 4;
    let hits: usize = (0..4).map(|i| f.find_iter(arena.get(i * step..i * step + PART).unwrap_or(&[])).count()).sum();
    let est = hits as f64 * arena.len() as f64 / (4 * PART) as f64;
    est * 25.0 > f64::from(b.n())
}

/// The class part of a shared bound key.
fn bound_class(k: u64) -> u8 {
    u8::try_from((k >> 40).min(255)).unwrap_or(u8::MAX)
}

/// Splits packages `[0, n)` into `parts` ranges of similar target counts.
fn chunks(b: &Base, parts: usize) -> Vec<(u32, u32)> {
    let n = b.n_pkgs();
    let total = u64::from(b.n()).max(1);
    let per = total / parts.max(1) as u64 + 1;
    let mut out = Vec::new();
    let mut start = 0u32;
    let mut acc = 0u64;
    for p in 0..n {
        acc += u64::from(b.row(p).n_targets);
        if acc >= per {
            out.push((start, p + 1));
            start = p + 1;
            acc = 0;
        }
    }
    if start < n {
        out.push((start, n));
    }
    out
}

/// Carries the caller's scheduling class to the store's worker threads (§17.3 S-18): the search workers, and the
/// external sort, merge and base-build threads of the store writer. A worker thread does not inherit the QoS class of
/// the thread that spawns it (macOS gives it `QOS_CLASS_DEFAULT`), so the scan of an interactive request competed with
/// Bazel's default-QoS threads and its p99 grew while Bazel ran (release gate round 2: 14.2 ms at R1M), and the sort
/// threads of the background-QoS indexer ran above it, next to the editor's request threads (gate round 5, G4-2).
/// The store has no `unsafe`; the daemon installs this hook with [`set_worker_hook`].
#[derive(Debug, Clone, Copy)]
pub struct WorkerHook {
    /// Runs on the calling thread before the workers start; returns the state to hand to them (e.g. its QoS class).
    pub capture: fn() -> u64,
    /// Runs first on every worker thread with the captured state.
    pub apply: fn(u64),
}

static WORKER_HOOK: std::sync::OnceLock<WorkerHook> = std::sync::OnceLock::new();

/// Installs the process-wide [`WorkerHook`] (once; later calls return `false` and change nothing).
pub fn set_worker_hook(h: WorkerHook) -> bool {
    WORKER_HOOK.set(h).is_ok()
}

/// The calling thread's class for the threads it spawns ([`WorkerHook::capture`]; `None` without a hook).
pub(crate) type WorkerClass = Option<(fn(u64), u64)>;

/// Captures the calling thread's class for [`inherit_class`] on its worker threads.
pub(crate) fn worker_class() -> WorkerClass {
    WORKER_HOOK.get().map(|h| (h.apply, (h.capture)()))
}

/// Applies a class captured with [`worker_class`] to the calling (worker) thread.
pub(crate) fn inherit_class(c: WorkerClass) {
    if let Some((apply, state)) = c {
        apply(state);
    }
}

pub(crate) fn threads() -> usize {
    #[cfg(test)]
    if let Some(n) = std::env::var("GD_STORE_SEARCH_THREADS").ok().and_then(|v| v.parse::<usize>().ok()) {
        return n.max(1);
    }
    std::thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(2).max(1)
}

impl Snapshot {
    /// Ranked search (shared `gd_index::query::rank`; pages equal `TargetIndex::search` order). `cursor` = decimal
    /// offset of the previous page's `next`; `limit = 0` → 50. The store knows no project view: `in_scope_only` needs
    /// the root's scope bits, see [`Snapshot::search_scoped`] (here it is ignored).
    pub fn search(
        &self,
        q: &str,
        f: &SearchFilter,
        limit: usize,
        cursor: Option<&str>,
        t: &CancelToken,
    ) -> Result<Page<SearchHit>, StoreError> {
        self.search_scoped(q, f, None, limit, cursor, t)
    }

    /// [`Snapshot::search`] honouring `f.in_scope_only` with the root's scope bits ([`Snapshot::scope_bits`]):
    /// out-of-scope targets are filtered inside the scan, so pages are full and `total` counts in-scope hits only.
    /// `scope` is ignored when `in_scope_only` is false; `in_scope_only` without `scope` filters nothing.
    pub fn search_scoped(
        &self,
        q: &str,
        f: &SearchFilter,
        scope: Option<&ScopeBits>,
        limit: usize,
        cursor: Option<&str>,
        t: &CancelToken,
    ) -> Result<Page<SearchHit>, StoreError> {
        t.check()?;
        let scope = if f.in_scope_only { scope } else { None };
        let qn = normalize_query(q);
        let limit = if limit == 0 { DEFAULT_LIMIT } else { limit };
        let offset = offset_of(&PageReq { cursor: cursor.map(str::to_string), limit: 0 });
        let k = offset.saturating_add(limit);
        let labelish = qn.contains(['/', ':', '@']);
        let repo_ok = |r: &str| f.repo.as_deref().is_none_or(|w| w == r);
        // Short queries (S-19): when the names starting with the query fill the page (exact counts from the
        // per-base first-two-bytes table), the prefix pass alone gives the page.
        let short = !qn.is_empty() && qn.len() <= 2 && !labelish && qn.is_ascii() && {
            let qb = qn.as_bytes();
            let n: u64 = self
                .bases
                .list
                .iter()
                .filter(|b| repo_ok(b.repo()))
                .map(|b| {
                    let c0 = usize::from(qb.first().copied().unwrap_or(0));
                    match qb.get(1) {
                        Some(&c1) => u64::from(b.first2.get(c0 * 256 + usize::from(c1)).copied().unwrap_or(0)),
                        None => {
                            b.first2.get(c0 * 256..c0 * 256 + 256).map_or(0, |r| r.iter().map(|&x| u64::from(x)).sum())
                        }
                    }
                })
                .sum();
            n >= k as u64
        };
        let mut passes: Vec<bool> = if short { vec![true, false] } else { vec![false] };
        let mut result: Option<(Vec<Cand>, Option<u64>)> = None;
        while let Some(prefix_only) = passes.first().copied() {
            passes.remove(0);
            let mut all: Vec<Cand> = Vec::new();
            let mut total = 0u64;
            let inexact = std::sync::atomic::AtomicBool::new(false);
            for (bi, b) in self.bases.list.iter().enumerate() {
                if !repo_ok(b.repo()) {
                    continue;
                }
                let kind_id = match &f.kind {
                    KindFilter::Kind(k) => Some(b.kind_id(k)),
                    _ => None,
                };
                let scan = Scan {
                    snap: self,
                    b,
                    bi,
                    q: &qn,
                    qb: qn.as_bytes(),
                    ascii: qn.is_ascii(),
                    labelish,
                    kind: &f.kind,
                    kind_id,
                    hidden: self.ov.base_override.keys().any(|(x, _)| *x == bi),
                    repo_at: if b.repo().is_empty() { String::new() } else { format!("@@{}", b.repo()) },
                    scope,
                };
                if qn.is_empty() {
                    let mut top = TopK::new(k);
                    total += scan.run_empty(&mut top);
                    all.extend(top.heap.into_vec());
                    continue;
                }
                let workers = if b.n() < PARALLEL_MIN { 1 } else { threads() };
                let ranges = chunks(b, workers * 4);
                let next = std::sync::atomic::AtomicUsize::new(0);
                // Dense queries (many name occurrences) take the pruned, shortest-label-first scan; selective ones
                // the plain chunk scan (cheaper per package, exact totals).
                let pruned = !prefix_only && !labelish && qn.is_ascii() && dense(b, qn.as_bytes());
                let order: &[u32] = if pruned { b.pkgs_by_min_label() } else { &[] };
                let bound = std::sync::atomic::AtomicU64::new(u64::MAX);
                // Pruned scan: the first (shortest-label) slice runs here first; its k-th best seeds every worker.
                let mut seed: Option<(u64, String)> = None;
                let mut start_slice = 0usize;
                if pruned && workers > 1 && order.len() > SLICE {
                    let mut top0 = TopK::new(k);
                    let (n, ex) = scan.run_pruned(order.get(..SLICE).unwrap_or(&[]), &mut top0, &bound, None, t)?;
                    total += n;
                    if !ex {
                        inexact.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    if top0.heap.len() >= k
                        && let Some(w) = top0.heap.peek()
                    {
                        let key = (u64::from(w.class) << 40) | (u64::from(w.ext) << 39) | u64::from(w.len);
                        seed = Some((key, w.label.clone()));
                    }
                    all.extend(top0.heap.into_vec());
                    start_slice = 1;
                }
                let seed = seed.as_ref();
                let work = |scan: &Scan<'_>| -> Result<(Vec<Cand>, u64), StoreError> {
                    let mut top = TopK::new(k);
                    let mut c = 0u64;
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if pruned {
                            let j = i + start_slice;
                            let Some(slice) = order.get(j * SLICE..((j + 1) * SLICE).min(order.len())) else { break };
                            if slice.is_empty() {
                                break;
                            }
                            let (n, ex) = scan.run_pruned(slice, &mut top, &bound, seed, t)?;
                            c += n;
                            if !ex {
                                inexact.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                        } else {
                            let Some(&(p0, p1)) = ranges.get(i) else { break };
                            c += scan.run(p0, p1, prefix_only, &mut top, t)?;
                        }
                    }
                    Ok((top.heap.into_vec(), c))
                };
                let results: Vec<Result<(Vec<Cand>, u64), StoreError>> = if workers <= 1 {
                    vec![work(&scan)]
                } else {
                    // `workers − 1` helpers plus the calling thread: the caller keeps its own priority and pulls work
                    // items until none are left, so a helper the scheduler holds back delays at most its current item.
                    let class = worker_class();
                    std::thread::scope(|s| {
                        let hs: Vec<_> = (1..workers)
                            .map(|_| {
                                let (scan, work) = (&scan, &work);
                                s.spawn(move || {
                                    inherit_class(class);
                                    work(scan)
                                })
                            })
                            .collect();
                        let mine = work(&scan);
                        std::iter::once(mine)
                            .chain(hs.into_iter().map(|h| {
                                h.join().unwrap_or_else(|_| Err(StoreError::Io("search thread panicked".into())))
                            }))
                            .collect()
                    })
                };
                for r in results {
                    let (v, c) = r?;
                    all.extend(v);
                    total += c;
                }
            }
            // Overlay targets.
            for p in self.ov.pkgs.values() {
                if !repo_ok(&p.repo) {
                    continue;
                }
                for (i, ot) in p.targets().iter().enumerate() {
                    let id = TargetId(p.id_of(i));
                    if scope.is_some_and(|s| !s.contains(id)) {
                        continue;
                    }
                    let Some((kind, flags)) = self.kind_flags(id) else { continue };
                    if !f.kind.keeps(&kind, flags) {
                        continue;
                    }
                    let label = crate::record::display(&p.repo, &p.pkg, &ot.rec.name);
                    let class = if prefix_only {
                        match rank_class(&qn, "", &ot.rec.name) {
                            Some(c) if c <= 1 => c,
                            _ => continue,
                        }
                    } else {
                        match rank_class(&qn, &label, &ot.rec.name) {
                            Some(c) => c,
                            None => continue,
                        }
                    };
                    total += 1;
                    let len = if qn.is_empty() { 0 } else { u32::try_from(label.len()).unwrap_or(u32::MAX) };
                    all.push(Cand { class, ext: !p.repo.is_empty(), len, label, id });
                }
            }
            if prefix_only && (total as usize) < k {
                continue; // not enough prefixes: run the full scan
            }
            all.sort();
            let unknown = prefix_only || inexact.load(std::sync::atomic::Ordering::Relaxed);
            result = Some((all, if unknown { None } else { Some(total) }));
            break;
        }
        let (all, total) = result.unwrap_or_default();
        let more = match total {
            Some(n) => (k as u64) < n,
            None => all.len() > k || all.len() == k,
        };
        let mut items = Vec::new();
        for c in all.into_iter().skip(offset).take(limit) {
            let target = self.brief(c.id)?;
            let name = target.name().to_string();
            let matched = match_range(&qn, &target.label, &name, c.class)
                .map(|(a, b)| vec![(u16::try_from(a).unwrap_or(u16::MAX), u16::try_from(b).unwrap_or(u16::MAX))])
                .unwrap_or_default();
            items.push(SearchHit { target, score: u32::from(c.class), matched });
        }
        Ok(Page {
            items,
            next: more.then(|| k.to_string()),
            total,
            generation: self.generation,
            restarted: false,
            truncated: false,
        })
    }
}
