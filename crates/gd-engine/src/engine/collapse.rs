//! Collapses repeated progress lines in the console copy of a process's stderr. A Bazel command that waits (e.g. for a
//! module registry) prints the same progress line every second, often only the `(hh:mm:ss) ` timestamp changing
//! (`(10:00:01) no actions running`); hundreds of them would bury the useful lines of the sync log. Only the console
//! copy is collapsed: the job's callbacks still receive the raw stderr.
//!
//! A line equal to the previous one after the timestamp is removed is held back; the next different line (or the end
//! of the run) first prints `[gleisdreieck] (previous line repeated N more times)` — or the held lines themselves when
//! there are at most [`KEEP_REPEATS`] — and a long run of repeats prints that summary every [`SUMMARY_EVERY_MS`] so
//! the console still shows the command is alive. Text without a newline is passed through at once (the same text as
//! before when no line repeats more than [`KEEP_REPEATS`] times).

/// While identical lines keep coming, a summary at most this often.
pub(crate) const SUMMARY_EVERY_MS: u64 = 30_000;
/// Up to this many repeats are written as they were (a summary line would not be shorter).
pub(crate) const KEEP_REPEATS: usize = 3;
/// A partial line longer than this is no longer tracked (it is passed through, never compared).
const MAX_CARRY: usize = 64 << 10;

/// The collapse state of one process.
#[derive(Debug, Default)]
pub(crate) struct LineCollapse {
    /// Comparison key of the last line written.
    last: String,
    /// Identical lines held back since the last summary.
    repeats: u64,
    /// The first [`KEEP_REPEATS`] held-back lines, verbatim.
    held: Vec<String>,
    /// When the current run of held-back lines (or the last summary) started.
    since_ms: u64,
    /// The partial line written so far (already passed through).
    carry: String,
    carry_dropped: bool,
}

/// The comparison key: the line without a leading `(hh:mm:ss) ` timestamp, trailing `\r` and surrounding blanks.
fn key(line: &str) -> &str {
    let t = line.trim_end_matches('\r').trim();
    let b = t.as_bytes();
    let stamp = b.len() >= 10
        && b.first() == Some(&b'(')
        && b.get(9) == Some(&b')')
        && b.get(3) == Some(&b':')
        && b.get(6) == Some(&b':')
        && [1, 2, 4, 5, 7, 8].iter().all(|i| b.get(*i).is_some_and(u8::is_ascii_digit));
    if stamp { t.get(10..).unwrap_or_default().trim_start() } else { t }
}

impl LineCollapse {
    fn summary(&mut self, out: &mut String) {
        let held = std::mem::take(&mut self.held);
        if self.repeats > 0 && self.repeats <= KEEP_REPEATS as u64 {
            for l in held {
                out.push_str(&l);
                out.push('\n');
            }
            self.repeats = 0;
        } else if self.repeats > 0 {
            let n = self.repeats;
            out.push_str(&format!(
                "[gleisdreieck] (previous line repeated {n} more {})\n",
                if n == 1 { "time" } else { "times" }
            ));
            self.repeats = 0;
        }
    }

    fn complete_line(&mut self, line: &str, now_ms: u64, out: &mut String) {
        let k = key(line);
        if !k.is_empty() && k == self.last {
            if self.repeats == 0 {
                self.since_ms = now_ms;
            }
            self.repeats += 1;
            if self.held.len() < KEEP_REPEATS {
                self.held.push(line.to_string());
            }
            if now_ms.saturating_sub(self.since_ms) >= SUMMARY_EVERY_MS {
                self.summary(out);
                self.since_ms = now_ms;
            }
            return;
        }
        self.summary(out);
        out.push_str(line);
        out.push('\n');
        self.last = k.to_string();
    }

    /// The console text for a stderr chunk.
    pub(crate) fn feed(&mut self, text: &str, now_ms: u64) -> String {
        let mut out = String::new();
        let mut rest = text;
        if !self.carry.is_empty() || self.carry_dropped {
            // The start of this line was passed through already: write the rest, remember the whole line.
            match rest.split_once('\n') {
                Some((head, tail)) => {
                    out.push_str(head);
                    out.push('\n');
                    self.carry.push_str(head);
                    let whole = std::mem::take(&mut self.carry);
                    self.last = if self.carry_dropped { String::new() } else { key(&whole).to_string() };
                    self.carry_dropped = false;
                    rest = tail;
                }
                None => {
                    out.push_str(rest);
                    self.push_carry(rest);
                    return out;
                }
            }
        }
        while let Some((line, tail)) = rest.split_once('\n') {
            self.complete_line(line, now_ms, &mut out);
            rest = tail;
        }
        if !rest.is_empty() {
            self.summary(&mut out);
            out.push_str(rest);
            self.push_carry(rest);
        }
        out
    }

    fn push_carry(&mut self, s: &str) {
        if self.carry_dropped || self.carry.len().saturating_add(s.len()) > MAX_CARRY {
            self.carry.clear();
            self.carry_dropped = true;
        } else {
            self.carry.push_str(s);
        }
    }

    /// The pending summary at the end of the run (empty when nothing is held back).
    pub(crate) fn finish(&mut self) -> String {
        let mut out = String::new();
        self.summary(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamped_repeats_collapse() {
        let mut c = LineCollapse::default();
        let mut out = c.feed("Computing main repo mapping:\n(10:00:01) no actions running\n", 0);
        for s in 2..=9 {
            out.push_str(&c.feed(&format!("(10:00:0{s}) no actions running\n"), s * 1000));
        }
        out.push_str(&c.feed("INFO: done\n", 10_000));
        out.push_str(&c.finish());
        assert_eq!(
            out,
            "Computing main repo mapping:\n(10:00:01) no actions running\n[gleisdreieck] (previous line repeated 8 more \
             times)\nINFO: done\n"
        );
    }

    #[test]
    fn periodic_summary_and_finish() {
        let mut c = LineCollapse::default();
        let mut out = String::new();
        for s in 0..70u64 {
            out.push_str(&c.feed(" no actions running\n", s * 1000));
        }
        out.push_str(&c.finish());
        // First line, a summary after 30 s of repeats, another after 30 more, the rest at the end.
        assert_eq!(out.matches("no actions running").count(), 1, "{out}");
        assert_eq!(out.matches("repeated").count(), 3, "{out}");
        let total: u64 =
            out.lines().filter_map(|l| l.split("repeated ").nth(1)?.split(' ').next()?.parse::<u64>().ok()).sum();
        assert_eq!(total, 69);
    }

    #[test]
    fn distinct_lines_and_partial_lines_pass_through() {
        let mut c = LineCollapse::default();
        let chunks = ["INFO: a\nINF", "O: b\n", "INFO: b\n", "", "tail without newline"];
        let out: String = chunks.iter().map(|s| c.feed(s, 0)).collect();
        // `INFO: b` repeated once (completed across chunks, then again): written as it was, before the next text.
        assert_eq!(out, "INFO: a\nINFO: b\nINFO: b\ntail without newline");
        assert_eq!(c.finish(), "");
        let mut few = LineCollapse::default();
        let text = "x\n(10:00:01) y\n(10:00:02) y\n(10:00:03) y\n(10:00:04) y\n";
        let out = few.feed(text, 0) + &few.finish();
        assert_eq!(out, text, "three repeats are kept");
        let mut one = LineCollapse::default();
        assert_eq!(one.feed("a\na\na\na\na\nb\n", 0), "a\n[gleisdreieck] (previous line repeated 4 more times)\nb\n");
        let mut d = LineCollapse::default();
        let text = "ERROR: x\nERROR: y\n\n\nERROR: y2\n";
        assert_eq!(d.feed(text, 0), text, "blank lines and different lines are kept");
    }

    #[test]
    fn keys() {
        assert_eq!(key("(12:34:56) no actions running\r"), "no actions running");
        assert_eq!(key("  no actions running "), "no actions running");
        assert_eq!(key("(1:2:3) x"), "(1:2:3) x");
    }
}
