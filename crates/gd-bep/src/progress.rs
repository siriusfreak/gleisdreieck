//! Bazel console progress (port of HG `BuildProgressParser`): `[1,234 / 5,678] details` action counters and
//! `Loading:` / `Analyzing:` phase lines, with an optional `(hh:mm:ss) ` timestamp prefix (`--show_timestamps`).

/// One `[done / total] detail` counter line.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub detail: String,
}

/// `"[1,234 / 5,678] ..."` with optional `"(hh:mm:ss) "`.
///
/// Numbers keep only their digits (`1,234` and `1.234` are 1234, HG `getProgressValue`); the line must be a counter
/// line as a whole (HG `matchEntire` after trimming). ANSI sequences are stripped.
pub fn parse_line(line: &str) -> Option<Progress> {
    let line = gd_core::strip_ansi(line);
    let t = strip_timestamp(line.trim());
    let rest = t.strip_prefix('[')?;
    let (inner, after) = rest.split_once(']')?;
    let (done, total) = inner.split_once('/')?;
    let done = counter(done)?;
    let total = counter(total)?;
    Some(Progress { done, total, detail: after.trim_start().to_string() })
}

/// Loading / Analyzing / Building / Testing.
///
/// `Loading:` and `Computing main repo mapping` → Loading, `Analyzing:` → Analyzing, a counter line whose detail
/// runs a test (`Testing //x:y`) or `INFO: Found N test targets` → Testing, other counter lines and
/// `INFO: Found N targets` → Building; anything else `None`.
pub fn phase(line: &str) -> Option<&'static str> {
    let line = gd_core::strip_ansi(line);
    let t = strip_timestamp(line.trim());
    if t.starts_with("Loading:") || t.starts_with("Computing main repo mapping") {
        return Some("Loading");
    }
    if t.starts_with("Analyzing:") {
        return Some("Analyzing");
    }
    if let Some(found) = t.strip_prefix("INFO: Found ") {
        return Some(if found.contains("test target") { "Testing" } else { "Building" });
    }
    let p = parse_line(t)?;
    if p.detail.starts_with("Testing ") || p.detail.contains(" Testing //") || p.detail.contains("; Testing ") {
        Some("Testing")
    } else {
        Some("Building")
    }
}

/// What to show for one chunk of console output: a fraction (only for running actions) and a detail text.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    /// `done / total` in `[0, 1)`; `None` while a phase line is shown.
    pub fraction: Option<f64>,
    pub details: String,
}

/// Chunk-level progress state (HG `BuildProgressParser.parse`): while the `Loading:`/`Analyzing:` phase line keeps
/// changing it is shown; once it is frozen, the moving `[x / y]` counter line is shown instead; during execution
/// (no phase line in the chunk) the counter's fraction and details win.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tracker {
    last_phase: Option<String>,
}

impl Tracker {
    /// A tracker without a remembered phase line.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one chunk of stderr (any number of lines); `None` when the chunk has no progress information.
    pub fn update(&mut self, chunk: &str) -> Option<Update> {
        let chunk = gd_core::strip_ansi(chunk);
        let mut action: Option<(String, String, f64)> = None;
        let mut phase_in_chunk: Option<String> = None;
        for line in chunk.lines().rev() {
            let trimmed = strip_timestamp(line.trim());
            if action.is_none()
                && let Some(p) = parse_line(trimmed)
            {
                let total = p.total.max(1);
                let done = p.done.min(total - 1);
                action = Some((trimmed.to_string(), p.detail, done as f64 / total as f64));
            }
            if phase_in_chunk.is_none() && (trimmed.starts_with("Analyzing:") || trimmed.starts_with("Loading:")) {
                phase_in_chunk = Some(trimmed.to_string());
            }
            if action.is_some() && phase_in_chunk.is_some() {
                break;
            }
        }
        let previous = self.last_phase.clone();
        if let Some(p) = &phase_in_chunk {
            self.last_phase = Some(p.clone());
        }
        match (phase_in_chunk, action) {
            (None, action) => action.map(|(_, details, fraction)| Update { fraction: Some(fraction), details }),
            (Some(phase), Some((line, _, _))) if Some(&phase) == previous.as_ref() => {
                Some(Update { fraction: None, details: line })
            }
            (Some(phase), _) => Some(Update { fraction: None, details: phase }),
        }
    }
}

fn strip_timestamp(t: &str) -> &str {
    let b = t.as_bytes();
    let is_ts = b.len() >= 11
        && b.first() == Some(&b'(')
        && b.get(3) == Some(&b':')
        && b.get(6) == Some(&b':')
        && b.get(9) == Some(&b')')
        && b.get(10) == Some(&b' ')
        && [1, 2, 4, 5, 7, 8].iter().all(|&i| b.get(i).is_some_and(u8::is_ascii_digit));
    if is_ts { t.get(11..).unwrap_or(t) } else { t }
}

/// `[.,0-9]+` with surrounding whitespace; digits only are kept.
fn counter(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '.') {
        return None;
    }
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return Some(0);
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_lines() {
        assert_eq!(
            parse_line("[1,234 / 5,678] Compiling foo.cc; 3s darwin-sandbox"),
            Some(Progress { done: 1234, total: 5678, detail: "Compiling foo.cc; 3s darwin-sandbox".into() })
        );
        assert_eq!(
            parse_line("(14:26:26) [1 / 4] checking cached actions"),
            Some(Progress { done: 1, total: 4, detail: "checking cached actions".into() })
        );
        assert_eq!(parse_line("[0 / 0]"), Some(Progress { done: 0, total: 0, detail: String::new() }));
        assert_eq!(parse_line("  [12/20] x"), Some(Progress { done: 12, total: 20, detail: "x".into() }));
        assert_eq!(
            parse_line("\u{1b}[32m[3 / 9]\u{1b}[0m Linking"),
            Some(Progress { done: 3, total: 9, detail: "Linking".into() })
        );
        assert_eq!(parse_line("INFO: Analyzed 2 targets"), None);
        assert_eq!(parse_line("[a / 3] x"), None);
        assert_eq!(parse_line("[3] x"), None);
        assert_eq!(parse_line("[99999999999999999999999 / 1] x"), None);
        assert_eq!(parse_line("prefix [1 / 2] x"), None);
    }

    #[test]
    fn phases() {
        assert_eq!(phase("Loading: 0 packages loaded"), Some("Loading"));
        assert_eq!(phase("Computing main repo mapping: "), Some("Loading"));
        assert_eq!(
            phase("(13:01:31) Analyzing: 4 targets (0 packages loaded, 0 targets configured)"),
            Some("Analyzing")
        );
        assert_eq!(phase("[5 / 9] Testing //tests:pass_test; 0s darwin-sandbox"), Some("Testing"));
        assert_eq!(phase("[5 / 9] 2 actions running"), Some("Building"));
        assert_eq!(phase("INFO: Found 4 test targets..."), Some("Testing"));
        assert_eq!(phase("INFO: Found 1 target..."), Some("Building"));
        assert_eq!(phase("INFO: Elapsed time: 0.2s"), None);
        assert_eq!(phase(""), None);
    }

    // HG BuildProgressParserTest, ported.
    #[test]
    fn tracker_parses_progress_when_present() {
        let mut t = Tracker::new();
        let u = t.update("\n\nINFO: Analyzed 2 targets (127 packages loaded, 13908 targets configured).\n[1 / 4] checking cached actions\n");
        assert_eq!(u, Some(Update { fraction: Some(0.25), details: "checking cached actions".into() }));
    }

    #[test]
    fn tracker_progress_with_timestamps() {
        let mut t = Tracker::new();
        let u = t.update("\n\n(14:26:25) INFO: Analyzed 2 targets (127 packages loaded, 13908 targets configured).\n(14:26:26) [1 / 4] checking cached actions\n");
        assert_eq!(u, Some(Update { fraction: Some(0.25), details: "checking cached actions".into() }));
    }

    #[test]
    fn tracker_nothing_without_progress() {
        assert_eq!(Tracker::new().update("Computing main repo mapping: \n"), None);
    }

    #[test]
    fn tracker_prefers_analysis_line_over_idle_counter() {
        let analyzing =
            "Analyzing: 27402 targets (1 packages loaded, 204028 targets configured, 35602 aspect applications)";
        let mut t = Tracker::new();
        assert_eq!(
            t.update(&format!("{analyzing}\n[1 / 1] no actions running")),
            Some(Update { fraction: None, details: analyzing.into() })
        );
    }

    #[test]
    fn tracker_moving_counter_once_phase_frozen() {
        let analyzing =
            "Analyzing: 27402 targets (13987 packages loaded, 822616 targets configured, 35602 aspect applications)";
        let mut t = Tracker::new();
        assert_eq!(
            t.update(&format!("{analyzing}\n[52,207 / 52,663] checking cached actions")),
            Some(Update { fraction: None, details: analyzing.into() })
        );
        assert_eq!(
            t.update(&format!("{analyzing}\n[59,452 / 59,683] checking cached actions")),
            Some(Update { fraction: None, details: "[59,452 / 59,683] checking cached actions".into() })
        );
    }

    #[test]
    fn tracker_keeps_action_progress_while_running() {
        let mut t = Tracker::new();
        t.update("Analyzing: 2 targets (1 packages loaded, 2 targets configured)");
        assert_eq!(
            t.update("[100 / 200] 50 actions running"),
            Some(Update { fraction: Some(0.5), details: "50 actions running".into() })
        );
    }

    #[test]
    fn tracker_clamps_fraction() {
        let mut t = Tracker::new();
        let u = t.update("[10 / 10] done").unwrap();
        assert_eq!(u.fraction, Some(0.9));
        let u = t.update("[0 / 0] none").unwrap();
        assert_eq!(u.fraction, Some(0.0));
    }

    #[test]
    fn timestamp_stripping() {
        assert_eq!(strip_timestamp("(12:34:56) x"), "x");
        assert_eq!(strip_timestamp("(12:34:5x) x"), "(12:34:5x) x");
        assert_eq!(strip_timestamp("(1"), "(1");
    }
}
