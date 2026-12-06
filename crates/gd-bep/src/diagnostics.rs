//! Compiler and Bazel message parsers (port of HG `server/diagnostics/*`: `DiagnosticsParserImpl`,
//! `CompilerDiagnosticParser`, `IntelliJRunnerOutputParser`, `Scala3CompilerDiagnosticParser`, `AllCatchParser`,
//! `BazelOutputMessageParser`) plus an incremental [`StreamParser`] for polled Bazel stderr.
//!
//! Parsers are tried in HG order on the current line; the first one that consumes lines wins, `AllCatch` skips a
//! line. Extensions over HG (documented deviations): `note`/`info`/`remark` levels are [`Severity::Info`] and
//! `help`/`hint` [`Severity::Hint`] (HG: everything but `warning` is an error); a level that is not a severity word
//! (Go's `x.go:3:2: undefined: foo`) stays part of the message; `path:line:col: message` without a level (Go) and
//! rustc's `error[E0308]: …` + `--> path:line:col` are recognised; the column is `None` when neither the header nor a
//! caret line gives one (HG: 1).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use gd_core::Severity;
use regex_lite::{Captures, Regex};

/// One compiler/Bazel message located in a file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BuildDiag {
    /// Absolute.
    pub path: String,
    /// 1-based.
    pub line: u32,
    /// 1-based (characters).
    pub column: Option<u32>,
    pub severity: gd_core::Severity,
    pub message: String,
    pub label: Option<String>,
}

/// HG `CompilerDiagnosticParser` (javac, kotlinc, scalac 2, gcc/clang, Go) followed by `IntelliJRunnerOutputParser`,
/// `Scala3CompilerDiagnosticParser` and a rustc parser, over the ANSI-stripped `text` (empty lines removed, as in HG
/// `prepareOutput`). Paths are made absolute (see [`map_path`]); diagnostics whose path is under `bazel-out/` are
/// dropped. Deduplicated.
pub fn parse_compiler_output(text: &str, label: Option<&str>, workspace_root: &str, exec_root: &str) -> Vec<BuildDiag> {
    let lines = batch_lines(text);
    let raws = run_core(&lines, Mode::Compiler);
    let mut out: Vec<BuildDiag> =
        raws.into_iter().filter_map(|r| r.into_diag(label, workspace_root, exec_root)).collect();
    dedup(&mut out);
    out
}

/// Whether [`parse_compiler_output`] finds at least one diagnostic that is not dropped as a generated file
/// (`bazel-out/…`, also below an execroot) — HG's "the action stderr was parsable" test. A failed action whose only
/// diagnostics point into `bazel-out` would otherwise be reported nowhere (HG keeps such diagnostics; we drop them,
/// DESIGN §4.3), so it keeps its failure note.
pub fn has_compiler_diagnostics(text: &str) -> bool {
    run_core(&batch_lines(text), Mode::Compiler).iter().any(|r| !is_generated_path(&r.path))
}

/// A path [`map_path`] drops for every root: relative `bazel-out/…` (also via `/proc/self/cwd/`) or
/// `…/execroot/<ws>/bazel-out/…`.
fn is_generated_path(raw: &str) -> bool {
    if map_path(raw, "", "").is_none() {
        return true;
    }
    let n = gd_core::paths::normalize(raw.trim());
    let segs: Vec<&str> = n.split('/').collect();
    segs.windows(3).any(|w| matches!(w, ["execroot", _, "bazel-out"]))
}

/// HG `BazelOutputMessageParser` (`ERROR:` lines, `File "x", line N`).
///
/// Every `ERROR:` line (optionally prefixed by `(hh:mm:ss) `) takes all following lines up to the next `ERROR:` line
/// (HG semantics, meant for short command output such as `bazel mod`/`query` stderr). A location comes from the last
/// `path:line:col: message` or Starlark `File "path", line N, column M` line. Errors without a location are dropped.
pub fn parse_bazel_messages(text: &str, workspace_root: &str) -> Vec<BuildDiag> {
    let lines = batch_lines(text);
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(l) = lines.get(i) {
        i += 1;
        let Some(first) = bazel_error_content(&l.text) else { continue };
        let mut group = vec![first.to_string()];
        while let Some(next) = lines.get(i) {
            if bazel_error_content(&next.text).is_some() {
                break;
            }
            if !next.text.trim().is_empty() {
                group.push(next.text.clone());
            }
            i += 1;
        }
        if let Some(raw) = bazel_error(&group)
            && let Some(d) = raw.into_diag(None, workspace_root, "")
        {
            out.push(d);
        }
    }
    dedup(&mut out);
    out
}

/// Incremental use over polled stderr: line buffer + pending multi-line diagnostic.
///
/// Applies, per complete line: Bazel `ERROR:` messages (continuation ends at a blank line, another Bazel message,
/// a progress line or a compiler header — Bazel's console interleaves action output) and the compiler parsers of
/// [`parse_compiler_output`]. A diagnostic whose continuation is not yet known waits for more input (at most
/// [`MAX_LOOKAHEAD`] lines); [`StreamParser::finish`] flushes. Each distinct diagnostic is returned once.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamParser {
    workspace_root: String,
    exec_root: String,
    line_buf: String,
    lines: Vec<Line>,
    pending_blank: bool,
    emitted: BTreeSet<u64>,
}

/// Maximum number of lines a parser looks ahead (IntelliJ runner location, Bazel continuation, details).
pub const MAX_LOOKAHEAD: usize = 1000;
/// Longer lines are truncated (bounded memory for pathological output).
const MAX_LINE: usize = 16 * 1024;
/// A partial line longer than this is flushed as a line.
const MAX_PARTIAL: usize = 1024 * 1024;

impl StreamParser {
    /// A parser resolving paths against the workspace root `ws` and the execution root (may be empty).
    pub fn new(ws: &str, exec_root: &str) -> Self {
        Self { workspace_root: ws.to_string(), exec_root: exec_root.to_string(), ..Self::default() }
    }

    /// Feeds polled stderr text; returns the diagnostics completed by it.
    pub fn feed(&mut self, chunk: &str) -> Vec<BuildDiag> {
        self.line_buf.push_str(chunk);
        if let Some(last) = self.line_buf.rfind('\n') {
            let buf = std::mem::take(&mut self.line_buf);
            let (complete, rest) = buf.split_at_checked(last + 1).unwrap_or((buf.as_str(), ""));
            for line in complete.split_inclusive('\n') {
                self.push_line(line);
            }
            self.line_buf = rest.to_string();
        }
        if self.line_buf.len() > MAX_PARTIAL {
            let line = std::mem::take(&mut self.line_buf);
            self.push_line(&line);
        }
        self.drain(false)
    }

    /// End of output (process exited): flushes the partial line and pending diagnostics.
    pub fn finish(&mut self) -> Vec<BuildDiag> {
        if !self.line_buf.is_empty() {
            let line = std::mem::take(&mut self.line_buf);
            self.push_line(&line);
        }
        let out = self.drain(true);
        self.lines.clear();
        self.pending_blank = false;
        out
    }

    fn push_line(&mut self, raw: &str) {
        let raw = raw.trim_end_matches(['\n', '\r']);
        let text = gd_core::strip_ansi(raw);
        // Carriage returns inside a line (progress overwrites): keep what was printed last.
        let text = text.rsplit('\r').next().unwrap_or("");
        if text.trim().is_empty() {
            self.pending_blank = true;
            return;
        }
        self.lines.push(Line { text: truncate(text, MAX_LINE), after_blank: self.pending_blank });
        self.pending_blank = false;
    }

    fn drain(&mut self, eof: bool) -> Vec<BuildDiag> {
        let mut pos = 0;
        let mut raws = Vec::new();
        while let Some(rest) = self.lines.get(pos..) {
            if rest.is_empty() {
                break;
            }
            match step(rest, eof, Mode::Stream) {
                Step::Parsed(d, n) => {
                    raws.extend(d);
                    pos += n.max(1);
                }
                Step::NeedMore => break,
            }
        }
        self.lines.drain(..pos.min(self.lines.len()));
        let mut out = Vec::new();
        for raw in raws {
            if let Some(d) = raw.into_diag(None, &self.workspace_root, &self.exec_root)
                && self.emitted.insert(key_hash(&d))
            {
                out.push(d);
            }
        }
        out
    }
}

/// Removes later duplicates with the same (path, line, column, message) (HG `deduplicate`); order is kept.
pub fn dedup(d: &mut Vec<BuildDiag>) {
    let mut seen = BTreeSet::new();
    d.retain(|x| seen.insert(key_hash(x)));
}

fn key_hash(d: &BuildDiag) -> u64 {
    let col = d.column.map_or(String::new(), |c| c.to_string());
    let key = format!("{}\u{0}{}\u{0}{col}\u{0}{}", d.path, d.line, d.message);
    gd_core::fnv1a64(key.as_bytes())
}

/// Maps a path printed by a compiler or Bazel to an absolute path (`None` = drop the diagnostic):
/// absolute paths stay (execroot / sandbox-execroot paths are mapped back like relative ones), `/proc/self/cwd/`
/// is the execroot, `external/…` resolves against the output base (else the execroot), `bazel-out/…` (generated
/// files) is dropped, other
/// relative paths are workspace-relative (HG `DiagnosticsService.mapDiagnostics`).
pub fn map_path(raw: &str, workspace_root: &str, exec_root: &str) -> Option<String> {
    let p = raw.trim();
    if p.is_empty() {
        return None;
    }
    if let Some(rel) = p.strip_prefix("/proc/self/cwd/") {
        return map_rel(rel, workspace_root, exec_root);
    }
    if is_windows_abs(p) {
        return Some(p.to_string());
    }
    if p.starts_with('/') {
        let n = gd_core::paths::normalize(p);
        if !exec_root.is_empty() {
            let er = gd_core::paths::normalize(exec_root);
            if let Some(rel) = gd_core::paths::strip_root(&er, &n) {
                return map_rel(rel, workspace_root, exec_root);
            }
            // <output_base>/sandbox/<strategy>/<n>/execroot/<ws>/<rel>
            if let Some(ob) = gd_core::paths::parent(&er).and_then(gd_core::paths::parent)
                && let Some(below) = gd_core::paths::strip_root(ob, &n)
                && below.starts_with("sandbox/")
                && let Some(i) = below.find("/execroot/")
                && let Some(after) = below.get(i + "/execroot/".len()..)
                && let Some(j) = after.find('/')
                && let Some(rel) = after.get(j + 1..)
            {
                return map_rel(rel, workspace_root, exec_root);
            }
        }
        return Some(n);
    }
    map_rel(p, workspace_root, exec_root)
}

fn map_rel(rel: &str, workspace_root: &str, exec_root: &str) -> Option<String> {
    let r = gd_core::paths::normalize(rel);
    if r == "." || r.is_empty() || r == "bazel-out" || r.starts_with("bazel-out/") {
        return None;
    }
    if r == "external" || r.starts_with("external/") {
        // Like `crate::file_path`: the output base holds the repositories (the execroot only has symlinks), and
        // the project model resolves external repos there too (`gd_label` `repo_path` fallback).
        let base =
            if exec_root.is_empty() { workspace_root } else { crate::output_base_of(exec_root).unwrap_or(exec_root) };
        return Some(gd_core::paths::join(base, &r));
    }
    if workspace_root.is_empty() {
        return Some(r);
    }
    Some(gd_core::paths::join(workspace_root, &r))
}

fn is_windows_abs(p: &str) -> bool {
    let b = p.as_bytes();
    b.first().is_some_and(u8::is_ascii_alphabetic)
        && b.get(1) == Some(&b':')
        && matches!(b.get(2), Some(b'/') | Some(b'\\'))
}

// ---------------------------------------------------------------------------------------------------------------
// Core

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    text: String,
    /// One or more blank lines preceded this line (stream mode only).
    after_blank: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Action stderr (HG `Parsers`).
    Compiler,
    /// Whole Bazel stderr: Bazel `ERROR:` messages + compiler parsers, stream-safe continuation rules.
    Stream,
}

#[derive(Debug, Clone, PartialEq)]
struct RawDiag {
    path: String,
    line: u32,
    column: Option<u32>,
    severity: Severity,
    message: String,
}

impl RawDiag {
    fn into_diag(self, label: Option<&str>, workspace_root: &str, exec_root: &str) -> Option<BuildDiag> {
        Some(BuildDiag {
            path: map_path(&self.path, workspace_root, exec_root)?,
            line: self.line,
            column: self.column,
            severity: self.severity,
            message: self.message,
            label: label.map(str::to_string),
        })
    }
}

enum Step {
    /// Diagnostics and the number of lines consumed (≥ 1).
    Parsed(Vec<RawDiag>, usize),
    /// The decision depends on lines that have not arrived yet.
    NeedMore,
}

/// A parser's answer: `None` = not mine (nothing consumed).
type Attempt = Option<Step>;

/// A parser: `(lines starting at the current one, end of input reached, mode)`.
type Parser = fn(&[Line], bool, Mode) -> Attempt;

fn batch_lines(text: &str) -> Vec<Line> {
    let text = gd_core::strip_ansi(text);
    text.lines().filter(|l| !l.is_empty()).map(|l| Line { text: truncate(l, MAX_LINE), after_blank: false }).collect()
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("").to_string()
}

fn run_core(lines: &[Line], mode: Mode) -> Vec<RawDiag> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rest) = lines.get(pos..) {
        if rest.is_empty() {
            break;
        }
        match step(rest, true, mode) {
            Step::Parsed(d, n) => {
                out.extend(d);
                pos += n.max(1);
            }
            Step::NeedMore => break, // unreachable with eof = true
        }
    }
    out
}

/// One parsing step at `lines[0]`.
fn step(lines: &[Line], eof: bool, mode: Mode) -> Step {
    if mode == Mode::Stream
        && let Some(s) = stream_bazel_error(lines, eof)
    {
        return s;
    }
    let parsers: [Parser; 4] = [compiler, intellij_runner, scala3, rustc];
    for p in parsers {
        if let Some(s) = p(lines, eof, mode) {
            return s;
        }
    }
    // AllCatchParser
    Step::Parsed(Vec::new(), 1)
}

// ---------------------------------------------------------------------------------------------------------------
// Regexes

const PATH_PART: &str = r"(?:[a-zA-z]:[/\\])?[^:\r\n]+";

fn cached(cell: &'static OnceLock<Option<Regex>>, pattern: fn() -> String) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(&pattern()).ok()).as_ref()
}

#[cfg(test)]
/// HG `CompilerDiagnosticParser.DiagnosticHeader`, with an optional `[code]` after the level (rustc short format).
fn re_header() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || format!(r"^({PATH_PART}):(\d+)(?::(\d+))?: ([a-zA-Z ]+(?:\[[A-Za-z0-9_-]+\])?): (.*)$"))
}

#[cfg(test)]
/// `path:line:col: message` without a level (Go).
fn re_header_nolevel() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || format!(r"^({PATH_PART}):(\d+):(\d+): (.+)$"))
}

fn re_runner_headline() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || r"^\s*([A-Za-z0-9\s._-]+[Rr][Uu][Nn][Nn][Ee][Rr]):\s*(\S+):\s*(.*)$".to_string())
}

fn re_runner_location() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || r"^\s*(\S(?:.*\S)?):(\d+):(\d+)\s*$".to_string())
}

fn re_scala3_header() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || format!(r"^-- (?:\[E\d+\])?([^:]+):({PATH_PART}):(\d+):(\d+)[\s-]*$"))
}

fn re_rustc_header() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || r"^(error|warning)(?:\[([A-Za-z0-9_-]+)\])?: (.+)$".to_string())
}

fn re_rustc_location() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || format!(r"^\s*--> ({PATH_PART}):(\d+):(\d+)\s*$"))
}

/// HG `BazelOutputMessageParser.ErrorInOutput`.
fn re_bazel_error() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || r"^(?:\(\d\d:\d\d:\d\d\)\s)?ERROR:\s*(.*)$".to_string())
}

/// HG `BazelOutputMessageParser.FileBasedError`.
fn re_file_based_error() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || format!(r"^(?P<file>{PATH_PART}):(?P<line>\d+):(?P<char>\d+):\s*(?P<message>.+?)\s*$"))
}

/// HG `BazelOutputMessageParser.FileInOutput` (Starlark stack frames).
fn re_file_in_output() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || r#"^\s*File\s*"(?P<file>[^"]*)",\s*line\s*(?P<line>\d+),\s*column\s*(?P<char>\d+).*$"#.to_string())
}

#[cfg(test)]
/// Other Bazel console records that end a stream continuation.
fn re_bazel_record() -> Option<&'static Regex> {
    static R: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&R, || {
        r"^(?:\(\d\d:\d\d:\d\d\)\s)?(?:(?:INFO|WARNING|ERROR|DEBUG|FATAL|FAILED|SUBCOMMAND):|\[[\d,.]+\s*/\s*[\d,.]+\])"
            .to_string()
    })
}

fn group<'a>(c: &'a Captures<'_>, i: usize) -> &'a str {
    c.get(i).map_or("", |m| m.as_str())
}

fn named<'a>(c: &'a Captures<'_>, n: &str) -> &'a str {
    c.name(n).map_or("", |m| m.as_str())
}

fn num(s: &str) -> u32 {
    s.parse::<u64>().map_or(u32::MAX, |v| u32::try_from(v).unwrap_or(u32::MAX))
}

/// A cheap pre-filter for the compiler headers: some `:` followed by a digit.
fn has_colon_digit(s: &str) -> bool {
    s.as_bytes().windows(2).any(|w| w.first() == Some(&b':') && w.get(1).is_some_and(u8::is_ascii_digit))
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    haystack.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Java `\s`.
fn is_java_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r')
}

/// HG `IssuePositionMarker`: `^\s*\^+\s*$`.
fn is_marker(s: &str) -> bool {
    let t = s.trim_matches(is_java_space);
    !t.is_empty() && t.chars().all(|c| c == '^')
}

/// HG `IssueDetails`: an indented line or a marker line.
fn is_detail(s: &str) -> bool {
    s.starts_with(is_java_space) || is_marker(s)
}

struct Header {
    path: String,
    line: u32,
    column: Option<u32>,
    severity: Severity,
    message: String,
}

fn parse_header(text: &str) -> Option<Header> {
    if !has_colon_digit(text) {
        return None;
    }
    if let Some((path, line, column, level, msg)) = match_header(text) {
        let (severity, message) = level_severity(level, msg);
        return Some(Header { path: path.to_string(), line: num(line), column: column.map(num), severity, message });
    }
    let (path, line, column, msg) = match_header_nolevel(text)?;
    Some(Header {
        path: path.to_string(),
        line: num(line),
        column: Some(num(column)),
        severity: Severity::Error,
        message: msg.to_string(),
    })
}

// Hand-written equivalents of the header regexes (hot path: every console line; regex-lite has no DFA). The
// regexes are kept in the tests, which check both agree.

/// `PATH:` with `PATH` = `(?:[a-zA-z]:[/\\])?[^:\r\n]+` → (path, rest after the ':').
fn split_path(t: &str) -> Option<(&str, &str)> {
    let b = t.as_bytes();
    let drive = b.first().is_some_and(|c| (b'A'..=b'z').contains(c))
        && b.get(1) == Some(&b':')
        && matches!(b.get(2), Some(b'/') | Some(b'\\'));
    let start = if drive { 3 } else { 0 };
    let rel = t.get(start..)?;
    let colon = rel.find(':')?;
    let body = rel.get(..colon)?;
    if body.is_empty() || body.contains(['\r', '\n']) {
        return None;
    }
    Some((t.get(..start + colon)?, rel.get(colon + 1..)?))
}

/// `\d+` at the start → (digits, rest).
fn leading_digits(t: &str) -> Option<(&str, &str)> {
    let n = t.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 { None } else { Some((t.get(..n)?, t.get(n..)?)) }
}

/// `([a-zA-Z ]+(?:\[[A-Za-z0-9_-]+\])?): (.*)$` → (level, message).
fn level_and_message(t: &str) -> Option<(&str, &str)> {
    let colon = t.find(':')?;
    let level = t.get(..colon)?;
    let msg = t.get(colon + 1..)?.strip_prefix(' ')?;
    let (word, code) = match level.split_once('[') {
        Some((w, c)) => (w, Some(c.strip_suffix(']')?)),
        None => (level, None),
    };
    let word_ok = !word.is_empty() && word.bytes().all(|c| c.is_ascii_alphabetic() || c == b' ');
    let code_ok =
        code.is_none_or(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
    if word_ok && code_ok && !msg.contains('\n') { Some((level, msg)) } else { None }
}

type HeaderMatch<'a> = (&'a str, &'a str, Option<&'a str>, &'a str, &'a str);

/// HG `DiagnosticHeader` (+ optional `[code]`): (path, line, column, level, message).
fn match_header(t: &str) -> Option<HeaderMatch<'_>> {
    let (path, rest) = split_path(t)?;
    let (line, rest) = leading_digits(rest)?;
    // The optional `:col` group is greedy: try it first.
    if let Some(r) = rest.strip_prefix(':')
        && let Some((col, r)) = leading_digits(r)
        && let Some(r) = r.strip_prefix(": ")
        && let Some((level, msg)) = level_and_message(r)
    {
        return Some((path, line, Some(col), level, msg));
    }
    let (level, msg) = level_and_message(rest.strip_prefix(": ")?)?;
    Some((path, line, None, level, msg))
}

/// `PATH:line:col: message` (Go): (path, line, column, message).
fn match_header_nolevel(t: &str) -> Option<(&str, &str, &str, &str)> {
    let (path, rest) = split_path(t)?;
    let (line, rest) = leading_digits(rest)?;
    let (col, rest) = leading_digits(rest.strip_prefix(':')?)?;
    let msg = rest.strip_prefix(": ")?;
    if msg.is_empty() || msg.contains('\n') { None } else { Some((path, line, col, msg)) }
}

/// `^(?:\(\d\d:\d\d:\d\d\)\s)?(?:(?:INFO|WARNING|ERROR|DEBUG|FATAL|FAILED|SUBCOMMAND):|\[[\d,.]+\s*/\s*[\d,.]+\])`.
fn is_bazel_record(t: &str) -> bool {
    let b = t.as_bytes();
    let ts = b.len() >= 11
        && b.first() == Some(&b'(')
        && b.get(3) == Some(&b':')
        && b.get(6) == Some(&b':')
        && b.get(9) == Some(&b')')
        && b.get(10).is_some_and(|c| c.is_ascii_whitespace() || *c == 0x0b)
        && [1, 2, 4, 5, 7, 8].iter().all(|&i| b.get(i).is_some_and(u8::is_ascii_digit));
    let t = if ts { t.get(11..).unwrap_or("") } else { t };
    const LEVELS: &[&str] = &["INFO:", "WARNING:", "ERROR:", "DEBUG:", "FATAL:", "FAILED:", "SUBCOMMAND:"];
    if LEVELS.iter().any(|l| t.starts_with(l)) {
        return true;
    }
    let Some(inner) = t.strip_prefix('[') else { return false };
    let Some((inner, _)) = inner.split_once(']') else { return false };
    let Some((a, b)) = inner.split_once('/') else { return false };
    let num_ok = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit() || c == b',' || c == b'.');
    num_ok(a.trim_end_matches(|c: char| c.is_ascii_whitespace() || c == '\u{0B}'))
        && num_ok(b.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{0B}'))
}

/// Severity of a compiler level and the message to show (unknown levels stay in the message).
fn level_severity(level: &str, msg: &str) -> (Severity, String) {
    let lower = level.trim().to_ascii_lowercase();
    let (base, code) = match lower.split_once('[') {
        Some((b, c)) => (b.trim().to_string(), c.strip_suffix(']').map(str::to_string)),
        None => (lower.clone(), None),
    };
    let known = match base.as_str() {
        "warning" => Some(Severity::Warning),
        "error" | "fatal error" | "fatal" => Some(Severity::Error),
        "note" | "info" | "remark" => Some(Severity::Info),
        "help" | "hint" => Some(Severity::Hint),
        _ => None,
    };
    match known {
        Some(s) => {
            let message = match code {
                Some(c) => {
                    // Keep the original case of the code.
                    let orig = level.split_once('[').map_or(c.as_str(), |(_, r)| r.trim_end_matches(']'));
                    format!("{msg} [{orig}]")
                }
                None => msg.to_string(),
            };
            (s, message)
        }
        None => {
            let sev = if lower.contains("warning") { Severity::Warning } else { Severity::Error };
            (sev, format!("{level}: {msg}"))
        }
    }
}

fn is_compiler_header_like(l: &Line) -> bool {
    parse_header(&l.text).is_some()
}

/// Lines that start a new record in Bazel's console (stream mode).
fn is_record_start(l: &Line) -> bool {
    let t = l.text.as_str();
    const PREFIXES: &[&str] = &[
        "Loading:",
        "Analyzing:",
        "Target ",
        "Use --",
        "Executed ",
        "There were tests",
        "Computing main repo mapping",
        "Analysis failed",
        "Starting local Bazel server",
        "Another command",
        "====",
    ];
    PREFIXES.iter().any(|p| t.starts_with(p))
        || is_bazel_record(t)
        || is_compiler_header_like(l)
        || (contains_ci(t, "runner:") && re_runner_headline().is_some_and(|r| r.is_match(t)))
        || (t.starts_with("-- ") && re_scala3_header().is_some_and(|r| r.is_match(t)))
}

// ---------------------------------------------------------------------------------------------------------------
// Parsers

/// HG `CompilerDiagnosticParser`.
fn compiler(lines: &[Line], eof: bool, mode: Mode) -> Attempt {
    let first = lines.first()?;
    let h = parse_header(&first.text)?;
    let mut msg: Vec<&str> = vec![h.message.as_str()];
    // tryCollectLinesMatchingIssueDetails: indented or caret lines.
    let mut i = 1;
    loop {
        match lines.get(i) {
            None if !eof && i <= MAX_LOOKAHEAD => return Some(Step::NeedMore),
            Some(l) if i <= MAX_LOOKAHEAD && is_detail(&l.text) => {
                msg.push(&l.text);
                i += 1;
            }
            _ => break,
        }
    }
    if i == 1 {
        // tryCollectLinesTillErrorMarker: within the next 30 lines, up to a caret line unless a header comes first.
        let mut marker = None;
        let mut next_header = None;
        for j in 1..=30 {
            let Some(l) = lines.get(j) else {
                if !eof {
                    return Some(Step::NeedMore);
                }
                break;
            };
            if next_header.is_none() && (is_compiler_header_like(l) || (mode == Mode::Stream && is_record_start(l))) {
                if mode == Mode::Stream {
                    // Stream mode decides at the next record instead of waiting for 30 lines: header only.
                    break;
                }
                next_header = Some(j);
            }
            if is_marker(&l.text) {
                marker = Some(j);
                break;
            }
        }
        if let Some(m) = marker {
            let end = next_header.map_or(m + 1, |h| h.min(m + 1));
            for l in lines.get(1..end).unwrap_or(&[]) {
                msg.push(&l.text);
            }
            i = end;
        }
    }
    // tryFindColumnNumber: position of the first caret (1-based, in characters).
    let column = h.column.or_else(|| {
        let marker = msg.iter().find(|l| is_marker(l))?;
        let byte = marker.find('^')?;
        Some(u32::try_from(chars_before(marker, byte) + 1).unwrap_or(u32::MAX))
    });
    let diag = RawDiag { path: h.path, line: h.line, column, severity: h.severity, message: msg.join("\n") };
    Some(Step::Parsed(vec![diag], i))
}

fn chars_before(s: &str, byte: usize) -> usize {
    s.get(..byte).map_or(0, |p| p.chars().count())
}

/// HG `IntelliJRunnerOutputParser` (`Kotlinc Runner: Error: …` … `  /abs/path:line:col`).
fn intellij_runner(lines: &[Line], eof: bool, _mode: Mode) -> Attempt {
    let first = lines.first()?;
    if !contains_ci(&first.text, "runner:") {
        return None;
    }
    let c = re_runner_headline()?.captures(&first.text)?;
    let severity = match group(&c, 2) {
        "Error" => Severity::Error,
        "Warning" => Severity::Warning,
        _ => return None,
    };
    let mut message = group(&c, 3).to_string();
    let loc = re_runner_location()?;
    for i in 1..=MAX_LOOKAHEAD {
        let Some(l) = lines.get(i) else {
            return if eof { None } else { Some(Step::NeedMore) };
        };
        if let Some(m) = loc.captures(&l.text) {
            let diag = RawDiag {
                path: group(&m, 1).to_string(),
                line: num(group(&m, 2)),
                column: Some(num(group(&m, 3))),
                severity,
                message,
            };
            return Some(Step::Parsed(vec![diag], i + 1));
        }
        message.push('\n');
        message.push_str(&l.text);
    }
    None
}

/// HG `Scala3CompilerDiagnosticParser` (input already ANSI-stripped).
fn scala3(lines: &[Line], eof: bool, _mode: Mode) -> Attempt {
    let first = lines.first()?;
    if !first.text.starts_with("-- ") {
        return None;
    }
    let c = re_scala3_header()?.captures(&first.text)?;
    let kind = group(&c, 1);
    let severity = if kind.contains("Error") { Severity::Error } else { Severity::Warning };
    let mut msg = vec![kind.trim().to_string()];
    let mut i = 1;
    // Skip the source line and the caret line unless the next line already is a `|` line.
    match lines.get(1) {
        None if !eof => return Some(Step::NeedMore),
        Some(l) if !l.text.trim().starts_with('|') => {
            if lines.get(2).is_none() && !eof {
                return Some(Step::NeedMore);
            }
            i = (i + 2).min(lines.len());
        }
        _ => {}
    }
    loop {
        match lines.get(i) {
            None if !eof && i <= MAX_LOOKAHEAD => return Some(Step::NeedMore),
            Some(l) if i <= MAX_LOOKAHEAD && l.text.trim().starts_with('|') => {
                let t = l.text.trim();
                msg.push(t.strip_prefix('|').unwrap_or(t).trim().to_string());
                i += 1;
            }
            _ => break,
        }
    }
    let diag = RawDiag {
        path: group(&c, 2).trim().to_string(),
        line: num(group(&c, 3)),
        column: Some(num(group(&c, 4))),
        severity,
        message: msg.join("\n"),
    };
    Some(Step::Parsed(vec![diag], i))
}

/// rustc human format: `error[E0308]: mismatched types` followed by ` --> src/main.rs:2:18` (extension).
fn rustc(lines: &[Line], eof: bool, _mode: Mode) -> Attempt {
    let first = lines.first()?;
    if !(first.text.starts_with("error") || first.text.starts_with("warning")) {
        return None;
    }
    let c = re_rustc_header()?.captures(&first.text)?;
    let Some(next) = lines.get(1) else {
        return if eof { None } else { Some(Step::NeedMore) };
    };
    let l = re_rustc_location()?.captures(&next.text)?;
    let severity = if group(&c, 1) == "warning" { Severity::Warning } else { Severity::Error };
    let message = match c.get(2) {
        Some(code) => format!("{} [{}]", group(&c, 3), code.as_str()),
        None => group(&c, 3).to_string(),
    };
    // The snippet below the location (`  |`, `2 |     …`, `  = note: …`) belongs to this diagnostic.
    let mut i = 2;
    while let Some(l) = lines.get(i) {
        let t = l.text.trim_start();
        let snippet = l.text.starts_with(is_java_space)
            || t.starts_with('|')
            || t.split_once('|')
                .is_some_and(|(n, _)| !n.trim().is_empty() && n.trim().chars().all(|c| c.is_ascii_digit()));
        if !snippet || i > MAX_LOOKAHEAD {
            break;
        }
        i += 1;
    }
    if lines.get(i).is_none() && !eof && i <= MAX_LOOKAHEAD {
        return Some(Step::NeedMore);
    }
    let diag = RawDiag {
        path: group(&l, 1).to_string(),
        line: num(group(&l, 2)),
        column: Some(num(group(&l, 3))),
        severity,
        message,
    };
    Some(Step::Parsed(vec![diag], i))
}

/// The message part of a Bazel `ERROR:` line.
fn bazel_error_content(text: &str) -> Option<&str> {
    if !text.contains("ERROR:") {
        return None;
    }
    re_bazel_error()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str())
}

/// Stream variant of the Bazel message parser: continuation stops at a blank line or the next console record.
fn stream_bazel_error(lines: &[Line], eof: bool) -> Attempt {
    let first = lines.first()?;
    let content = bazel_error_content(&first.text)?;
    let mut group_lines = vec![content.to_string()];
    let mut i = 1;
    loop {
        match lines.get(i) {
            None if !eof && i <= MAX_LOOKAHEAD => return Some(Step::NeedMore),
            Some(l) if i <= MAX_LOOKAHEAD && !l.after_blank && !is_record_start(l) => {
                group_lines.push(l.text.clone());
                i += 1;
            }
            _ => break,
        }
    }
    Some(Step::Parsed(bazel_error(&group_lines).into_iter().collect(), i))
}

/// HG `BazelOutputMessageParser.createError`; `None` without a location.
fn bazel_error(lines: &[String]) -> Option<RawDiag> {
    let file_based = re_file_based_error()?;
    let file_in_output = re_file_in_output()?;
    let mut location: Option<(String, u32, u32)> = None;
    let mut message: Vec<&str> = Vec::new();
    for line in lines {
        if let Some(c) = has_colon_digit(line).then(|| file_based.captures(line)).flatten() {
            location = Some((named(&c, "file").to_string(), num(named(&c, "line")), num(named(&c, "char"))));
            message.push(c.name("message").map_or("", |m| m.as_str()));
        } else {
            message.push(line);
            if line.contains("File")
                && let Some(c) = file_in_output.captures(line)
            {
                location = Some((named(&c, "file").to_string(), num(named(&c, "line")), num(named(&c, "char"))));
            }
        }
    }
    let (path, line, col) = location?;
    Some(RawDiag {
        path,
        line,
        column: Some(col),
        severity: Severity::Error,
        message: message.join("\n").trim().to_string(),
    })
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod tests;
