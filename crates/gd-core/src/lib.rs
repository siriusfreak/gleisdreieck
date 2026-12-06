//! Shared primitives of gleisdreieck (docs/DESIGN.md §2.4.1).
//!
//! Every logic crate works with **UTF-8 byte offsets** ([`TextRange`]); conversion to OpenIDEA's 0-based line /
//! UTF-16 column positions ([`Pos16`]) happens only in the plugin crate through [`LineIndex`].
//!
//! Nothing in this crate panics on any input (workspace panic lints, D12), except the test helper
//! [`golden::assert_golden`], whose job is to fail a test.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub mod golden;
pub mod paths;
pub mod testutil;

// ---------------------------------------------------------------------------------------------------------------------
// Text ranges and positions
// ---------------------------------------------------------------------------------------------------------------------

/// A half-open range `start..end` of UTF-8 byte offsets into a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, serde::Serialize, serde::Deserialize)]
pub struct TextRange {
    /// First byte (inclusive).
    pub start: u32,
    /// End byte (exclusive).
    pub end: u32,
}

impl TextRange {
    /// The range between `s` and `e`; the bounds are swapped when `e < s`, so the result is never inverted.
    pub fn new(s: u32, e: u32) -> Self {
        if e < s { Self { start: e, end: s } } else { Self { start: s, end: e } }
    }

    /// An empty range at `offset`.
    pub fn empty(offset: u32) -> Self {
        Self { start: offset, end: offset }
    }

    /// Length in bytes (0 for an inverted range built by hand).
    pub fn len(&self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    /// Whether the range covers no byte.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `start <= off < end`.
    pub fn contains(&self, off: u32) -> bool {
        self.start <= off && off < self.end
    }

    /// `start <= off <= end` (a caret right after the range counts).
    pub fn contains_inclusive(&self, off: u32) -> bool {
        self.start <= off && off <= self.end
    }

    /// The smallest range covering both.
    pub fn cover(self, o: TextRange) -> Self {
        Self { start: self.start.min(o.start), end: self.end.max(o.end) }
    }

    /// Whether `o` lies completely inside `self`.
    pub fn contains_range(&self, o: TextRange) -> bool {
        self.start <= o.start && o.end <= self.end
    }

    /// The range as `usize` bounds, for `str::get`.
    pub fn as_usize(&self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// A position as OpenIDEA expects it: 0-based line and **UTF-16** column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, serde::Serialize, serde::Deserialize)]
pub struct Pos16 {
    /// 0-based line.
    pub line: u32,
    /// 0-based column in UTF-16 code units.
    pub character: u32,
}

/// Line start offsets of a text; converts between UTF-8 byte offsets and [`Pos16`].
///
/// Lines end after `'\n'`; a `"\r\n"` terminator belongs to its line (the `'\r'` is never counted as content by
/// [`LineIndex::from_pos16`]). An empty text has one line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LineIndex {
    starts: Vec<u32>,
    len: u32,
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl LineIndex {
    /// Indexes `text`.
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0u32];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(to_u32(i + 1));
            }
        }
        Self { starts, len: to_u32(text.len()) }
    }

    /// The line containing `offset` (offsets past the end map to the last line).
    pub fn line_of(&self, offset: u32) -> u32 {
        let off = offset.min(self.len);
        match self.starts.binary_search(&off) {
            Ok(i) => to_u32(i),
            Err(i) => to_u32(i.saturating_sub(1)),
        }
    }

    /// Byte offset where `line` starts, `None` past the last line.
    pub fn line_start(&self, line: u32) -> Option<u32> {
        self.starts.get(line as usize).copied()
    }

    /// The UTF-16 position of `offset`, clamped to the text and rounded down to a char boundary.
    pub fn to_pos16(&self, text: &str, offset: u32) -> Pos16 {
        let mut off = (offset as usize).min(text.len());
        while off > 0 && !text.is_char_boundary(off) {
            off -= 1;
        }
        let line = self.line_of(to_u32(off));
        let start = self.line_start(line).unwrap_or(0) as usize;
        let character = text.get(start..off).map(|s| s.encode_utf16().count()).unwrap_or(0);
        Pos16 { line, character: to_u32(character) }
    }

    /// The byte offset of `pos`; `None` when the line does not exist. A column past the line's content clamps to the
    /// end of the content (before `"\n"`/`"\r\n"`); a column inside a surrogate pair rounds down to the char start.
    pub fn from_pos16(&self, text: &str, pos: Pos16) -> Option<u32> {
        let start = self.line_start(pos.line)? as usize;
        let end = match self.line_start(pos.line.saturating_add(1)) {
            Some(next) => next as usize,
            None => text.len(),
        };
        let line_text = text.get(start..end.max(start))?;
        let content = line_text.strip_suffix('\n').unwrap_or(line_text);
        let content = content.strip_suffix('\r').unwrap_or(content);
        let mut units: u32 = 0;
        for (i, c) in content.char_indices() {
            let w = to_u32(c.len_utf16());
            if units >= pos.character || units + w > pos.character {
                return Some(to_u32(start + i));
            }
            units += w;
        }
        Some(to_u32(start + content.len()))
    }

    /// Number of lines (≥ 1).
    pub fn line_count(&self) -> u32 {
        to_u32(self.starts.len())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Diagnostics and edits
// ---------------------------------------------------------------------------------------------------------------------

/// Diagnostic severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

/// Replace `range` by `text`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Edit {
    pub range: TextRange,
    pub text: String,
}

/// A quick fix: a titled set of edits of one document.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Fix {
    pub title: String,
    pub edits: Vec<Edit>,
    pub preferred: bool,
}

/// A diagnostic of one document; `code` is the inspection id.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Diag {
    pub range: TextRange,
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub unnecessary: bool,
    pub deprecated: bool,
    pub fixes: Vec<Fix>,
}

impl Diag {
    /// A diagnostic without tags or fixes.
    pub fn new(range: TextRange, severity: Severity, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            range,
            severity,
            code: code.into(),
            message: message.into(),
            unnecessary: false,
            deprecated: false,
            fixes: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Bazel version
// ---------------------------------------------------------------------------------------------------------------------

/// A Bazel release version. Ordering compares `major.minor.patch` numerically; a pre-release sorts **before** the
/// release with the same numbers (`9.0.0rc2 < 9.0.0`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BazelVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// Suffix after the numbers, without a leading `-` (`"rc2"`, `"pre.20250101.1"`, `"homebrew"`).
    pub pre: Option<String>,
}

impl BazelVersion {
    /// A release version without suffix.
    pub fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self { major, minor, patch, pre: None }
    }

    /// Parses `"8.2.0"`, `"release 8.2.0"`, `"9.0.0rc2"`, `"8.2.0-pre.2025…"`, `"7.4"` (missing parts are 0).
    /// Anything after the first whitespace-separated token is ignored. `None` for `"development version"` etc.
    pub fn parse(s: &str) -> Option<Self> {
        let mut t = s.trim();
        if let Some(rest) = t.strip_prefix("release")
            && rest.starts_with(char::is_whitespace)
        {
            t = rest.trim_start();
        }
        let token = t.split_whitespace().next()?;
        let mut nums: Vec<u32> = Vec::with_capacity(3);
        let mut rest = token;
        loop {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                break;
            }
            let (d, r) = rest.split_at_checked(digits)?;
            nums.push(d.parse().ok()?);
            rest = r;
            if nums.len() == 3 {
                break;
            }
            match rest.strip_prefix('.') {
                Some(after) if after.starts_with(|c: char| c.is_ascii_digit()) => rest = after,
                _ => break,
            }
        }
        let mut it = nums.into_iter();
        let major = it.next()?;
        let minor = it.next().unwrap_or(0);
        let patch = it.next().unwrap_or(0);
        if rest.starts_with('.') {
            return None;
        }
        let pre = rest.strip_prefix('-').unwrap_or(rest);
        let pre = if pre.is_empty() { None } else { Some(pre.to_string()) };
        Some(Self { major, minor, patch, pre })
    }

    /// `major.minor.patch >= (major, minor, patch)`; the pre-release suffix is ignored.
    pub fn at_least(&self, major: u32, minor: u32, patch: u32) -> bool {
        (self.major, self.minor, self.patch) >= (major, minor, patch)
    }
}

impl Ord for BazelVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            }
        })
    }
}

impl PartialOrd for BazelVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BazelVersion {
    /// `8.2.0`, `9.0.0-rc2` (parses back to the same value).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Editor feature results (SDK-free mirrors)
// ---------------------------------------------------------------------------------------------------------------------

/// Completion item kind (mapped to the SDK kind in the plugin crate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CompletionKind {
    Function,
    Keyword,
    Variable,
    Field,
    Module,
    File,
    Folder,
    Value,
    Property,
    Snippet,
    #[default]
    Text,
}

/// A completion candidate. `insert` is a snippet (`$0`, `${1:x}`) when `snippet` is true.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompletionCandidate {
    pub label: String,
    pub insert: String,
    pub snippet: bool,
    pub kind: CompletionKind,
    pub detail: Option<String>,
    pub doc_markdown: Option<String>,
    pub sort: Option<String>,
    /// Range replaced by `insert` (default: the word at the caret).
    pub replace: Option<TextRange>,
    pub filter: Option<String>,
}

/// Hover text (Markdown) and the range it describes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HoverContent {
    pub markdown: String,
    pub range: Option<TextRange>,
}

/// Signature help for one call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignatureInfo {
    pub label: String,
    pub doc_markdown: Option<String>,
    /// `(label, doc)` per parameter.
    pub params: Vec<(String, Option<String>)>,
    pub active_param: Option<u32>,
}

// ---------------------------------------------------------------------------------------------------------------------
// Read-only file system view
// ---------------------------------------------------------------------------------------------------------------------

/// Read-only file-system view used by logic crates. Paths are absolute, '/'-separated.
/// `None` = **unknown** (the plugin's budget-limited cache could not answer). Callers must never turn an unknown into
/// a negative claim: `gd_label::Resolver` returns `Resolved::Unknown` and sema suppresses diagnostics on it.
pub trait Vfs {
    /// File contents; `None` = absent or unknown.
    fn read(&self, path: &str) -> Option<String>;
    /// `Some(true)` = regular file, `Some(false)` = not a file, `None` = unknown.
    fn is_file(&self, path: &str) -> Option<bool>;
    /// `Some(true)` = directory, `Some(false)` = not a directory, `None` = unknown.
    fn is_dir(&self, path: &str) -> Option<bool>;
    /// Entries sorted by name; `None` = absent or unknown.
    fn list_dir(&self, path: &str) -> Option<Vec<DirEntry>>;
}

/// One directory entry of [`Vfs::list_dir`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

/// In-memory [`Vfs`] for tests: files plus implicit parent directories. It knows everything, so it never answers
/// "unknown" (absent paths are `Some(false)` / `None` for `read`/`list_dir`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemVfs {
    files: BTreeMap<String, String>,
    dirs: BTreeSet<String>,
}

impl MemVfs {
    /// An empty file system.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder form of [`MemVfs::add`].
    pub fn with(mut self, path: &str, text: &str) -> Self {
        self.add(path, text);
        self
    }

    /// Adds (or replaces) a file; its ancestors become directories. The path is normalised.
    pub fn add(&mut self, path: &str, text: &str) {
        let p = paths::normalize(path);
        self.add_ancestors(&p);
        self.files.insert(p, text.to_string());
    }

    /// Adds an (empty) directory and its ancestors.
    pub fn add_dir(&mut self, path: &str) {
        let p = paths::normalize(path);
        self.add_ancestors(&p);
        self.dirs.insert(p);
    }

    /// Removes a file.
    pub fn remove(&mut self, path: &str) {
        self.files.remove(&paths::normalize(path));
    }

    fn add_ancestors(&mut self, p: &str) {
        let mut cur = paths::parent(p);
        while let Some(dir) = cur {
            if !self.dirs.insert(dir.to_string()) {
                break;
            }
            cur = paths::parent(dir);
        }
    }

    fn child_name<'a>(dir: &str, candidate: &'a str) -> Option<&'a str> {
        let rest = paths::strip_root(dir, candidate)?;
        if rest.is_empty() || rest.contains('/') { None } else { Some(rest) }
    }
}

impl Vfs for MemVfs {
    fn read(&self, path: &str) -> Option<String> {
        self.files.get(&paths::normalize(path)).cloned()
    }

    fn is_file(&self, path: &str) -> Option<bool> {
        Some(self.files.contains_key(&paths::normalize(path)))
    }

    fn is_dir(&self, path: &str) -> Option<bool> {
        Some(self.dirs.contains(&paths::normalize(path)))
    }

    fn list_dir(&self, path: &str) -> Option<Vec<DirEntry>> {
        let dir = paths::normalize(path);
        if !self.dirs.contains(&dir) {
            return None;
        }
        let mut out: Vec<DirEntry> = Vec::new();
        for f in self.files.keys() {
            if let Some(name) = Self::child_name(&dir, f) {
                out.push(DirEntry { name: name.to_string(), is_dir: false });
            }
        }
        for d in &self.dirs {
            if let Some(name) = Self::child_name(&dir, d) {
                out.push(DirEntry { name: name.to_string(), is_dir: true });
            }
        }
        out.sort();
        out.dedup_by(|a, b| a.name == b.name);
        Some(out)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------------------------------------------------

/// 64-bit FNV-1a hash (stable across platforms and releases; used for root hashes and ownership checks).
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 16 lowercase hex digits.
pub fn hex16(v: u64) -> String {
    format!("{v:016x}")
}

/// Removes ANSI escape sequences (CSI `ESC [ … final`, OSC `ESC ] … BEL|ESC \`, charset `ESC ( x`, and other
/// two-byte `ESC x` sequences). Borrows when there is nothing to strip.
pub fn strip_ansi(s: &str) -> Cow<'_, str> {
    if !s.contains('\u{1b}') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                while let Some(&n) = chars.peek() {
                    if ('\u{20}'..='\u{3f}').contains(&n) {
                        chars.next();
                    } else {
                        if ('\u{40}'..='\u{7e}').contains(&n) {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(n) = chars.next() {
                    if n == '\u{7}' {
                        break;
                    }
                    if n == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            Some('(' | ')' | '*' | '+') => {
                chars.next();
                chars.next();
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    Cow::Owned(out)
}

/// Splits a command line the way a POSIX shell splits words (run-configuration flags): whitespace separates words,
/// `'…'` is literal, `"…"` honours `\"`, `\\`, `\$`, `` \` `` and backslash-newline, an unquoted backslash escapes the
/// next character, and backslash-newline outside quotes continues the line. `""` yields an empty word.
/// Errors: unterminated quote, trailing backslash.
pub fn split_shell_words(s: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => cur.push(ch),
                        None => return Err("unterminated single quote".to_string()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('"' | '\\' | '$' | '`')) => cur.push(e),
                            Some('\n') => {}
                            Some(o) => {
                                cur.push('\\');
                                cur.push(o);
                            }
                            None => return Err("unterminated double quote".to_string()),
                        },
                        Some(ch) => cur.push(ch),
                        None => return Err("unterminated double quote".to_string()),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(e) => {
                    in_word = true;
                    cur.push(e);
                }
                None => return Err("trailing backslash".to_string()),
            },
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

#[cfg(test)]
mod tests;
