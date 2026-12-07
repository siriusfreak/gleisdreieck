//! Analysis-neutral flags (docs/DESIGN-v3-daemon.md §5.3.5, S-4, R-8; WP22b).
//!
//! A `sync_flags` entry that changes Bazel's build configuration makes every T2/T3 command alternate the analysis
//! configuration with the user's builds, and Bazel then discards its analysis cache in both directions (measured,
//! scale review R-8). [`analysis_neutral`] is the allowlist of flags that do not; if a root's `sync_flags` contain
//! anything else ([`non_neutral`]), T3 is never automatic (`analysisOnOpen` acts as `ask`). The process runner also
//! scans stderr with [`discarding_analysis_cache`] and notifies once per root and session.
//!
//! The list is deliberately conservative: anything not listed counts as configuration-affecting (`--config=…`
//! included, because a config can expand to anything).

/// Flag names (without `--`, without a `no` prefix) that never affect the build configuration.
const NEUTRAL: &[&str] = &[
    // §5.3.5
    "keep_going",
    "build_tag_filters",
    "output_groups",
    "aspects",
    "run_validations",
    "skip_incompatible_explicit_targets",
    "tool_tag",
    // test/target filtering of the sync build (not part of the configuration)
    "build_manual_tests",
    "build_tests_only",
    "target_pattern_file",
    // UI / progress
    "color",
    "curses",
    "progress_in_terminal_title",
    "show_progress",
    "show_progress_rate_limit",
    "progress_report_interval",
    "show_timestamps",
    "show_result",
    "terminal_columns",
    "ui_actions_shown",
    "ui_event_filters",
    "announce_rc",
    "verbose_failures",
    "quiet",
    "experimental_ui_max_stdouterr_bytes",
    // execution-only (not part of BuildOptions)
    "jobs",
];

/// Name prefixes of neutral flag families: BEP / BES output, remote download policy.
const NEUTRAL_PREFIXES: &[&str] = &["build_event_", "bes_", "remote_download_", "experimental_remote_download_"];

/// `--name[=value]` → `name`.
fn name_of(flag: &str) -> Option<&str> {
    let body = flag.strip_prefix("--")?;
    let name = body.split_once('=').map_or(body, |(n, _)| n);
    (!name.is_empty()).then_some(name)
}

fn neutral_name(name: &str) -> bool {
    let listed = |n: &str| NEUTRAL.contains(&n) || NEUTRAL_PREFIXES.iter().any(|p| n.starts_with(p));
    listed(name) || name.strip_prefix("no").is_some_and(listed)
}

/// Whether `flag` (`--name`, `--name=value`, `--noname`) leaves the analysis configuration unchanged (the allowlist of
/// §5.3.5). Non-flags (no leading `--`) are not neutral.
pub fn analysis_neutral(flag: &str) -> bool {
    name_of(flag.trim()).is_some_and(neutral_name)
}

/// The configuration-affecting entries of `flags` (in order; empty = every flag is neutral).
pub fn non_neutral(flags: &[String]) -> Vec<String> {
    flags.iter().filter(|f| !analysis_neutral(f)).cloned().collect()
}

/// Bazel's "discarding analysis cache" warning (`WARNING: Build option --define has changed, discarding analysis
/// cache …`, or `Build options --a, --b and 3 more have changed, …`): the flags it names (`["--define"]`; empty when
/// the line names none). `None` for any other line.
pub fn discarding_analysis_cache(line: &str) -> Option<Vec<String>> {
    let line = gd_core::strip_ansi(line);
    let (before, _) = line.split_once("discarding analysis cache")?;
    let before = match before.rfind("changed") {
        Some(i) => before.get(..i).unwrap_or(before),
        None => before,
    };
    let flags = before
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| t.starts_with("--") && t.len() > 2)
        .map(|t| t.trim_end_matches(['.', ':', ';']).to_string())
        .collect();
    Some(flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist() {
        for f in [
            "--keep_going",
            "--nokeep_going",
            "--build_tag_filters=-no-ide",
            "--output_groups=intellij-info",
            "--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect",
            "--norun_validations",
            "--skip_incompatible_explicit_targets",
            "--tool_tag=gleisdreieck:0.1.0",
            "--color=no",
            "--curses=no",
            "--noprogress_in_terminal_title",
            "--show_progress_rate_limit=5",
            "--build_event_json_file=/st/bep/t2-1.json",
            "--build_event_json_file_upload_mode=wait_for_upload_complete",
            "--bes_backend=grpcs://bes",
            "--remote_download_regex=.*\\.intellij-info\\.txt$",
            "--remote_download_outputs=toplevel",
            "--remote_download_minimal",
            "--noremote_download_toplevel",
            "--build_manual_tests",
            "--jobs=8",
            " --verbose_failures ",
        ] {
            assert!(analysis_neutral(f), "{f}");
        }
        for f in [
            "--define=x=1",
            "--config=ci",
            "--copt=-O2",
            "--compilation_mode=opt",
            "-c",
            "opt",
            "--platforms=//p:arm",
            "--//my:flag=1",
            "--@rules_go//go/config:race",
            "--action_env=FOO",
            "--features=thin_lto",
            "--java_runtime_version=21",
            "--",
            "--=x",
            "--no",
            "--nodefine",
            "keep_going",
        ] {
            assert!(!analysis_neutral(f), "{f}");
        }
    }

    #[test]
    fn non_neutral_flags() {
        let flags: Vec<String> =
            ["--keep_going", "--define=a=b", "--color=no", "--config=x"].iter().map(|s| s.to_string()).collect();
        assert_eq!(non_neutral(&flags), vec!["--define=a=b".to_string(), "--config=x".to_string()]);
        assert!(non_neutral(&flags[..1]).is_empty());
        assert!(non_neutral(&[]).is_empty());
    }

    #[test]
    fn discard_warning() {
        // Bazel 8.2.0 text (reproduced by fake-bazel, scenario analysis-cache).
        assert_eq!(
            discarding_analysis_cache(
                "WARNING: Build option --define has changed, discarding analysis cache (this can be expensive, see \
                 https://bazel.build/advanced/performance/iteration-speed)."
            ),
            Some(vec!["--define".to_string()])
        );
        assert_eq!(
            discarding_analysis_cache(
                "\u{1b}[35mWARNING: \u{1b}[0mBuild options --copt, --define, and 2 more have changed, discarding \
                 analysis cache (this can be expensive)."
            ),
            Some(vec!["--copt".to_string(), "--define".to_string()])
        );
        assert_eq!(
            discarding_analysis_cache(
                "WARNING: Build options --cpu and --host_cpu have changed, discarding analysis cache."
            ),
            Some(vec!["--cpu".to_string(), "--host_cpu".to_string()])
        );
        assert_eq!(discarding_analysis_cache("INFO: discarding analysis cache"), Some(vec![]));
        assert_eq!(discarding_analysis_cache("INFO: Analyzed 3 targets"), None);
        assert_eq!(discarding_analysis_cache(""), None);
    }
}
