//! The `sync_flags` rule (docs/DESIGN-v3-daemon.md §5.3.5, §5.4.4, S-4): configuration-affecting sync flags make
//! every analysis discard the user's analysis cache (measured R-8), so automatic T3 is downgraded to `ask` while the
//! root's sync flags (project view `sync_flags` + setting `syncFlags`) contain anything outside
//! `gd_bazel_cli::flags::analysis_neutral`.

/// Effective `analysisOnOpen` (§5.4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisOnOpen {
    /// Never analyse opened files outside the scope.
    Off,
    /// Offer it (`Notify` with [Enable analysis]).
    Ask,
    /// Analyse automatically.
    Auto,
}

/// The status/notification text of the downgrade.
pub const FLAGS_TEXT: &str =
    "Your sync flags differ from your build flags; each analysis discards Bazel's analysis cache.";

/// The setting as sent (`off | ask | auto`; the older wire names `never`/`always` are accepted; default `ask`).
pub fn setting(wire: &str) -> AnalysisOnOpen {
    match wire.trim().to_ascii_lowercase().as_str() {
        "off" | "never" => AnalysisOnOpen::Off,
        "auto" | "always" => AnalysisOnOpen::Auto,
        _ => AnalysisOnOpen::Ask,
    }
}

/// The configuration-affecting flags among `view_flags` + `setting_flags`.
pub fn non_neutral(view_flags: &[String], setting_flags: &[String]) -> Vec<String> {
    let mut all: Vec<String> = view_flags.to_vec();
    all.extend(setting_flags.iter().cloned());
    gd_bazel_cli::flags::non_neutral(&all)
}

/// The effective mode and the flags that caused a downgrade (`auto` → `ask`).
pub fn effective(wire: &str, view_flags: &[String], setting_flags: &[String]) -> (AnalysisOnOpen, Vec<String>) {
    let s = setting(wire);
    let bad = non_neutral(view_flags, setting_flags);
    match s {
        AnalysisOnOpen::Auto if !bad.is_empty() => (AnalysisOnOpen::Ask, bad),
        other => (other, bad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn configuration_flags_downgrade_auto() {
        assert_eq!(setting(""), AnalysisOnOpen::Ask);
        assert_eq!(setting("off"), AnalysisOnOpen::Off);
        assert_eq!(setting("AUTO"), AnalysisOnOpen::Auto);
        assert_eq!(effective("auto", &v(&["--keep_going"]), &[]).0, AnalysisOnOpen::Auto);
        let (m, bad) = effective("auto", &v(&["--keep_going"]), &v(&["--define=x=1"]));
        assert_eq!(m, AnalysisOnOpen::Ask);
        assert_eq!(bad, v(&["--define=x=1"]));
        assert_eq!(effective("off", &v(&["--copt=-O3"]), &[]).0, AnalysisOnOpen::Off);
        assert_eq!(effective("auto", &v(&["--config=ci"]), &[]).0, AnalysisOnOpen::Ask, "--config is never neutral");
    }
}
