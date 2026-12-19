//! The recorded Bazel configuration of a sync (docs/DESIGN-v4-lsp.md §1.2, D29): [`EffectiveConfig`], its
//! [`options key`](EffectiveConfig::options_key), the `.bazelbsp/flags` file every Bazel-invoking helper reads
//! ([`flags_file`]) and the per-channel language-server state ([`LspState`]).
//!
//! Every file a language server consumes is derived from the snapshot taken under one options key. When the key the
//! options probe computes now differs from the snapshot's, the model is `stale(options)` and [`changed_flags`] names
//! what changed.

use std::collections::BTreeSet;

/// Project-relative path of the flags file (inside the aspect directory, [`crate::aspect::DIR_NAME`]).
pub const FLAGS_REL: &str = ".bazelbsp/flags";

/// The effective Bazel configuration of one sync (persisted in the snapshot header and the daemon's model).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EffectiveConfig {
    /// The options probe's `optionsParsed.cmdLine`: rc-expanded, every `--config` applied (S2b). Empty when the probe
    /// was skipped or failed.
    pub cmd_line: Vec<String>,
    /// Project view `sync_flags` plus the `syncFlags` setting.
    pub sync_flags: Vec<String>,
    /// Project view `build_flags`.
    pub build_flags: Vec<String>,
    /// Startup options the sync passed (none today: `startup` lines of the rc files are covered by the cheap key).
    pub startup: Vec<String>,
    /// The Bazel program (`bazel_binary` of the project view, or the program the daemon resolved).
    pub bazel_binary: Option<String>,
    /// `bazel info release` (`"8.2.0"`).
    pub bazel_release: Option<String>,
    /// `fnv1a64` of `MODULE.bazel.lock`, else of `MODULE.bazel`; `None` when neither exists.
    pub lock_hash: Option<u64>,
}

/// The configuration-relevant part of a probe command line: the analysis-neutral flags (`--tool_tag`, BEP and UI
/// flags, `--keep_going`, …; [`gd_bazel_cli::flags::analysis_neutral`]) and `--nobuild` are dropped, so the key does
/// not change with the plugin version or the probe's own BEP path.
pub fn config_flags(cmd_line: &[String]) -> Vec<String> {
    cmd_line
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty() && *f != "--nobuild" && *f != "--build" && !gd_bazel_cli::flags::analysis_neutral(f))
        .map(str::to_string)
        .collect()
}

impl EffectiveConfig {
    /// The options key: `fnv1a64` of a canonical encoding of every field (the command line through
    /// [`config_flags`]).
    pub fn options_key(&self) -> u64 {
        let mut b: Vec<u8> = Vec::new();
        let mut list = |name: &str, items: &[String]| {
            b.extend_from_slice(name.as_bytes());
            b.push(0x1d);
            for i in items {
                b.extend_from_slice(i.as_bytes());
                b.push(0x1f);
            }
            b.push(0x1e);
        };
        list("cmd_line", &config_flags(&self.cmd_line));
        list("sync_flags", &self.sync_flags);
        list("build_flags", &self.build_flags);
        list("startup", &self.startup);
        list("bazel", self.bazel_binary.as_slice());
        list("release", self.bazel_release.as_slice());
        list("lock", &self.lock_hash.map(gd_core::hex16).into_iter().collect::<Vec<_>>());
        gd_core::fnv1a64(&b)
    }

    /// Human-readable differences to an older configuration (empty when the keys are equal): changed command-line
    /// flags first (`+--config=ci`, `-…`), then the other fields by name.
    pub fn changes_since(&self, old: &EffectiveConfig) -> Vec<String> {
        let mut out = changed_flags(&config_flags(&old.cmd_line), &config_flags(&self.cmd_line));
        fn field(out: &mut Vec<String>, name: &str, a: &dyn std::fmt::Debug, b: &dyn std::fmt::Debug, same: bool) {
            if !same {
                out.push(format!("{name}: {a:?} → {b:?}"));
            }
        }
        // The project-view flags are part of the probe's command line; compared separately only without both probes.
        if old.cmd_line.is_empty() || self.cmd_line.is_empty() {
            out.extend(changed_flags(&old.sync_flags, &self.sync_flags));
            out.extend(changed_flags(&old.build_flags, &self.build_flags));
        }
        field(&mut out, "startup", &old.startup, &self.startup, old.startup == self.startup);
        field(&mut out, "bazel", &old.bazel_binary, &self.bazel_binary, old.bazel_binary == self.bazel_binary);
        let same_release = old.bazel_release == self.bazel_release;
        field(&mut out, "Bazel release", &old.bazel_release, &self.bazel_release, same_release);
        if old.lock_hash != self.lock_hash {
            out.push("MODULE.bazel.lock changed".to_string());
        }
        out.dedup();
        out
    }
}

/// The flags of `new` that are not in `old` (`+flag`) and those of `old` that are not in `new` (`-flag`), in order.
pub fn changed_flags(old: &[String], new: &[String]) -> Vec<String> {
    let o: BTreeSet<&str> = old.iter().map(String::as_str).collect();
    let n: BTreeSet<&str> = new.iter().map(String::as_str).collect();
    let mut out: Vec<String> = new.iter().filter(|f| !o.contains(f.as_str())).map(|f| format!("+{f}")).collect();
    out.extend(old.iter().filter(|f| !n.contains(f.as_str())).map(|f| format!("-{f}")));
    out.dedup();
    out
}

/// Flag names (without `--` and a `no` prefix) left out of `.bazelbsp/flags`: they do not change the configuration
/// or are the sync's own (§1.2).
const NOT_IN_FLAGS_FILE: [&str; 5] =
    ["build_tag_filters", "output_groups", "aspects", "keep_going", "target_pattern_file"];
/// Name prefixes left out of `.bazelbsp/flags` (BEP/BES, remote download policy).
const NOT_IN_FLAGS_FILE_PREFIXES: [&str; 4] =
    ["build_event_", "bes_", "remote_download_", "experimental_remote_download_"];

fn flag_name(f: &str) -> Option<&str> {
    let body = f.strip_prefix("--")?;
    Some(body.split_once('=').map_or(body, |(n, _)| n))
}

fn excluded_from_flags_file(f: &str) -> bool {
    let Some(name) = flag_name(f) else { return false };
    let hit = |n: &str| NOT_IN_FLAGS_FILE.contains(&n) || NOT_IN_FLAGS_FILE_PREFIXES.iter().any(|p| n.starts_with(p));
    hit(name) || name.strip_prefix("no").is_some_and(hit)
}

/// The text of `.bazelbsp/flags` ([`FLAGS_REL`]): `sync_flags` then `build_flags`, one argument per line, without
/// the flags that do not change the configuration (`--build_tag_filters`, `--output_groups`, `--aspects`, BEP flags,
/// `--remote_download_*`, `--keep_going`). `.bazelrc` is not expanded into it: every helper runs Bazel in the same
/// workspace, so the rc applies anyway. A flag whose value is the next argument (`--define x=1`) keeps its value on
/// the following line. Byte-stable; empty text when there is nothing to pass.
pub fn flags_file(sync_flags: &[String], build_flags: &[String]) -> String {
    let mut out = String::new();
    let mut skip_value = false;
    for f in sync_flags.iter().chain(build_flags).map(|f| f.trim()).filter(|f| !f.is_empty()) {
        if skip_value {
            skip_value = false;
            if !f.starts_with('-') {
                continue;
            }
        }
        if excluded_from_flags_file(f) {
            // `--output_groups x`: the value is a separate argument.
            skip_value = !f.contains('=');
            continue;
        }
        if f.contains('\n') {
            continue;
        }
        out.push_str(f);
        out.push('\n');
    }
    out
}

/// The flags of a `.bazelbsp/flags` text (one per line; blank lines and `#` comments ignored).
pub fn parse_flags_file(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string).collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// Language-server state (§1.4)
// ---------------------------------------------------------------------------------------------------------------------

/// The state of one channel (or of the model as a whole).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "t", rename_all = "kebab-case")]
pub enum ChannelState {
    /// Derived from the current configuration.
    #[default]
    Fresh,
    /// The options key changed since the sync (`reason` names the changed flags).
    StaleOptions,
    /// BUILD/.bzl edits touched targets in scope since the sync.
    StaleBuild,
    /// Generated sources are missing for some targets.
    IncompleteGensrc,
    /// A launch-time setting changed: the server needs the project reopened.
    NeedsReopen,
    /// The in-IDE engine cannot produce it (generated sources, D33).
    DaemonRequired,
    /// Written, but the server does not read it for part of the project (`reason` says where and why; for example a
    /// nested Gradle/Maven build that roots kotlin-lsp elsewhere).
    Blocked,
}

impl ChannelState {
    /// The short form shown in the status (`fresh`, `stale(options)`, …).
    pub fn label(&self) -> &'static str {
        match self {
            ChannelState::Fresh => "fresh",
            ChannelState::StaleOptions => "stale(options)",
            ChannelState::StaleBuild => "stale(build)",
            ChannelState::IncompleteGensrc => "incomplete(gensrc)",
            ChannelState::NeedsReopen => "needs-reopen",
            ChannelState::DaemonRequired => "daemon-required",
            ChannelState::Blocked => "blocked",
        }
    }
}

/// One channel (`.classpath`, `workspace.json`, `.bazelbsp/flags`, generated sources, …).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ChannelStatus {
    /// Project-relative file (or a short channel name such as `gensrc`).
    pub file: String,
    /// `fnv1a64` of the file as last written (0 = not a single file).
    pub hash: u64,
    /// State.
    pub state: ChannelState,
    /// Why, for anything but [`ChannelState::Fresh`].
    pub reason: String,
}

/// The language-server state of a project root (§1.4).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LspState {
    /// The options key of the model's sync.
    pub options_key: u64,
    /// The cheap key (no Bazel) of that sync's inputs.
    pub cheap_key: u64,
    /// Sync generation (bumped by every committed sync).
    pub generation: u64,
    /// State of the model as a whole.
    pub state: ChannelState,
    /// Why (`state` ≠ fresh).
    pub reason: String,
    /// Channels.
    pub channels: Vec<ChannelStatus>,
}

impl LspState {
    /// The status line: `Language servers: up to date`, or `Language servers: stale(options): +--config=ci`.
    pub fn status_line(&self) -> String {
        if self.generation == 0 && self.channels.is_empty() {
            // 0.2.1: a state without any sync is not "up to date" (a self-check printed SYNC_NEVER_RAN next to it).
            return "Language servers: no sync yet".to_string();
        }
        let mut worst: Option<(&ChannelState, &str, &str)> = None;
        if self.state != ChannelState::Fresh {
            worst = Some((&self.state, self.reason.as_str(), ""));
        }
        for c in self.channels.iter().filter(|c| c.state != ChannelState::Fresh) {
            if worst.is_none() {
                worst = Some((&c.state, c.reason.as_str(), c.file.as_str()));
            }
        }
        match worst {
            None => "Language servers: up to date".to_string(),
            Some((s, reason, file)) => {
                let file = if file.is_empty() { String::new() } else { format!(" ({file})") };
                if reason.is_empty() {
                    format!("Language servers: {}{file}", s.label())
                } else {
                    format!("Language servers: {}{file}: {reason}", s.label())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn key_ignores_neutral_flags_and_tracks_config() {
        let a = EffectiveConfig {
            cmd_line: v(&["--java_language_version=21", "--nobuild", "--tool_tag=gleisdreieck:0.1.2", "--color=no"]),
            build_flags: v(&["--@rules_go//go/config:tags=fixture"]),
            bazel_release: Some("8.2.0".into()),
            lock_hash: Some(7),
            ..Default::default()
        };
        let mut b = a.clone();
        b.cmd_line = v(&["--java_language_version=21", "--nobuild", "--tool_tag=gleisdreieck:0.2.0", "--color=yes"]);
        assert_eq!(a.options_key(), b.options_key(), "neutral flags and the tool tag do not count");
        b.cmd_line.push("--config=x".into());
        assert_ne!(a.options_key(), b.options_key());
        assert_eq!(b.changes_since(&a), vec!["+--config=x".to_string()]);
        let mut c = a.clone();
        c.lock_hash = Some(8);
        assert_eq!(c.changes_since(&a), vec!["MODULE.bazel.lock changed".to_string()]);
        assert!(a.changes_since(&a).is_empty());
    }

    #[test]
    fn flags_file_drops_sync_only_flags() {
        let text = flags_file(
            &v(&["--keep_going", "--define=a=b", "--output_groups", "x", "--build_event_json_file=/x"]),
            &v(&["--config=ci", "--build_tag_filters=-slow", "--remote_download_minimal", "--define", "c=d", " "]),
        );
        assert_eq!(text, "--define=a=b\n--config=ci\n--define\nc=d\n");
        assert_eq!(parse_flags_file(&text), v(&["--define=a=b", "--config=ci", "--define", "c=d"]));
        assert_eq!(flags_file(&[], &[]), "");
    }

    #[test]
    fn status_lines() {
        let mut s = LspState::default();
        assert_eq!(s.status_line(), "Language servers: no sync yet");
        s.generation = 1;
        assert_eq!(s.status_line(), "Language servers: up to date");
        s.channels.push(ChannelStatus {
            file: "gensrc".into(),
            state: ChannelState::IncompleteGensrc,
            reason: "2 targets over the cap".into(),
            ..Default::default()
        });
        assert_eq!(s.status_line(), "Language servers: incomplete(gensrc) (gensrc): 2 targets over the cap");
        s.state = ChannelState::StaleOptions;
        s.reason = "+--config=ci".into();
        assert_eq!(s.status_line(), "Language servers: stale(options): +--config=ci");
    }
}
