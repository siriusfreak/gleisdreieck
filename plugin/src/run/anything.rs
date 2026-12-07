//! Run Anything `bazel …` (timer path and fallback behind [`RA_VIA_TIMER`]) and run-configuration argument completion
//! (docs/DESIGN.md §4.4.6, §4.4.7; 13b).
//!
//! `run()` is a non-interactive call: `start_run` would fail there (verify-run-test-ui C4). The line is therefore
//! stashed and started from an interactive call: the `gd.ra` timer event (U-2, source-verified; the timer keeps the
//! invoking window) or — with `RA_VIA_TIMER = false` — a notification whose "Run" action calls `run-target` with
//! `{"runAnything": <line>}`. `build|test|run|coverage` lines go through the launch rules of §4.4.3 with the user's
//! argv verbatim, `sync` through the 13c `sync` command, `query` as a plugin job on channel "Bazel".
//!
//! Label suggestions read through the `IndexQuery` seam with the Interactive class (docs/DESIGN-v3-daemon.md §4.5,
//! §6.6): in daemon mode one `target.search_quick` (≤ 50 hits, ≤ 150 ms of IPC wait per call).

use crate::daemon::backend::with_index;
use crate::daemon::conn::meter;
use crate::state::Gleisdreieck;
use gd_index::{KindFilter, PageReq, SearchFilter, TargetBrief};
use gd_proto::CallClass;
use gd_runtest::argv::Mode;
use openidea_plugin::{
    Error, Invocation, NotificationAction, NotificationLevel, RunAnythingItem, RunConfigurationCompletionItem, host,
};

/// `true`: `run()` schedules `gd.ra` and starts the run from the timer event [U-2]; `false`: notification-action
/// fallback.
pub const RA_VIA_TIMER: bool = true;

/// First words offered (§4.4.6).
pub const COMMANDS: &[&str] = &["build", "test", "run", "query", "sync", "coverage"];
/// Most suggestions (the host keeps 100).
const MAX_SUGGEST: usize = 100;
/// Most completion items (§4.4.7).
const MAX_COMPLETE: usize = 200;
/// Delay of the deferred start.
const RA_DELAY_MS: u32 = 250;

pub fn suggest(p: &mut Gleisdreieck, project: &str, prefix: &str, text: &str) -> Vec<RunAnythingItem> {
    let root = super::norm_root(project);
    let rest = text.strip_prefix(prefix).unwrap_or(text).trim_start();
    let words: Vec<&str> = rest.split_whitespace().collect();
    let typing_new_word = rest.is_empty() || rest.ends_with(char::is_whitespace);
    let item = |line: String, detail: Option<String>| RunAnythingItem { label: line.clone(), detail, line: Some(line) };
    if words.is_empty() || (words.len() == 1 && !typing_new_word) {
        let typed = words.first().copied().unwrap_or("");
        return COMMANDS
            .iter()
            .filter(|c| c.starts_with(typed))
            .map(|c| item(format!("{prefix} {c}"), Some(command_detail(c).to_string())))
            .collect();
    }
    let cmd = words.first().copied().unwrap_or("");
    if !matches!(cmd, "build" | "test" | "run" | "query" | "coverage") {
        return Vec::new();
    }
    let token = if typing_new_word { "" } else { words.last().copied().unwrap_or("") };
    if token.starts_with('-') {
        return Vec::new();
    }
    let head: String = {
        let keep = if typing_new_word { words.len() } else { words.len().saturating_sub(1) };
        words.iter().take(keep).copied().collect::<Vec<_>>().join(" ")
    };
    let kind = match cmd {
        "test" | "coverage" => KindFilter::Test,
        "run" => KindFilter::Executable,
        _ => KindFilter::Any,
    };
    let query = token.trim_start_matches("@@").trim_start_matches('@');
    let filter = SearchFilter { kind, repo: None, in_scope_only: false };
    search(p, &root, query, &filter, MAX_SUGGEST)
        .into_iter()
        .take(MAX_SUGGEST)
        .map(|t| item(format!("{prefix} {head} {}", t.label), Some(t.kind)))
        .collect()
}

/// Ranked targets for a popup (Interactive class: the daemon answers ≤ 50 per call within 150 ms).
fn search(p: &Gleisdreieck, root: &str, query: &str, filter: &SearchFilter, limit: usize) -> Vec<TargetBrief> {
    let _m = meter::enter("suggest");
    let limit = u32::try_from(limit).unwrap_or(u32::MAX);
    with_index(p, root, CallClass::Interactive, |q| {
        q.search(query, filter, &PageReq::first(limit)).ready().map(|pg| pg.items).unwrap_or_default()
    })
    .into_iter()
    .map(|h| h.target)
    .collect()
}

fn command_detail(c: &str) -> &'static str {
    match c {
        "build" => "Build targets",
        "test" => "Run tests (with a test tree)",
        "run" => "Run a binary",
        "query" => "Run a query (output in the Bazel log)",
        "sync" => "Sync the project",
        _ => "Collect coverage (not supported yet)",
    }
}

pub fn run(p: &mut Gleisdreieck, project: &str, prefix: &str, line: &str) -> bool {
    run_with(p, project, prefix, line, RA_VIA_TIMER)
}

/// [`run`] with an explicit path (both are tested; the constant selects the shipped one).
pub fn run_with(p: &mut Gleisdreieck, project: &str, prefix: &str, line: &str, via_timer: bool) -> bool {
    let rest = line.strip_prefix(prefix).unwrap_or(line).trim();
    let first = rest.split_whitespace().next().unwrap_or("");
    if !COMMANDS.contains(&first) {
        return false;
    }
    let root = super::norm_root(project);
    if via_timer {
        p.pending.run_anything = Some(super::launch::RaLine { root, line: rest.to_string() });
        if host::schedule(crate::events::RA_TIMER, RA_DELAY_MS).is_err() {
            p.pending.run_anything = None;
            return false;
        }
        return true;
    }
    let arg = serde_json::json!({"runAnything": rest, "root": root}).to_string();
    host::notify_with_actions(
        NotificationLevel::Info,
        "Bazel",
        &format!("Run `bazel {rest}`?"),
        &[NotificationAction::new("Run", "run-target").argument(arg)],
    )
    .is_ok()
}

/// `Timer("gd.ra")` (an interactive event call).
pub fn on_timer(p: &mut Gleisdreieck, ctx: &Invocation) {
    let Some(ra) = p.pending.run_anything.take() else { return };
    if let Err(e) = run_line(p, ctx, &ra.root, &ra.line) {
        let msg = e.to_string();
        host::log(openidea_plugin::LogLevel::Warn, &format!("Run Anything `bazel {}`: {msg}", ra.line));
        host::notify(NotificationLevel::Error, &format!("bazel {} failed", ra.line), &msg);
    }
}

/// Starts one Run Anything line (without the `bazel` prefix) from an interactive call.
pub fn run_line(p: &mut Gleisdreieck, ctx: &Invocation, root: &str, line: &str) -> Result<(), Error> {
    let words = gd_core::split_shell_words(line).map_err(|e| Error::Invalid(format!("bazel {line}: {e}")))?;
    let Some(cmd) = words.first().map(String::as_str) else { return Ok(()) };
    match cmd {
        "sync" => crate::commands::route(p, "sync", ctx, None).map(|_| ()),
        "query" => {
            let req = gd_engine::Request::Command {
                args: words.clone(),
                title: format!("bazel {line}"),
                channel: "Bazel".to_string(),
                diagnostics: false,
            };
            super::launch::submit(p, ctx, root, req)?;
            let _ = host::output_reveal("Bazel");
            Ok(())
        }
        "coverage" => Err(Error::Failed("bazel coverage is not supported yet".into())),
        _ => {
            let mode = Mode::parse(cmd).ok_or_else(|| Error::Invalid(format!("unknown Bazel command {cmd}")))?;
            let labels = super::prepare::labels_of_args(&words);
            let mut l = super::launch::Launch::new(root, mode, labels);
            l.raw = Some(words);
            super::launch::launch(p, ctx, l).map(|_| ())
        }
    }
}

/// Run-configuration argument completion (§4.4.7): labels for `//`, `:`, `@` tokens, flags for `--` tokens.
pub fn complete(
    p: &mut Gleisdreieck,
    project: &str,
    config: &str,
    field: &str,
    text: &str,
    caret: u32,
) -> Vec<RunConfigurationCompletionItem> {
    if field != "arguments" {
        return Vec::new();
    }
    let root = super::norm_root(project);
    let units: Vec<u16> = text.encode_utf16().collect();
    let caret = (caret as usize).min(units.len());
    let is_space = |u: u16| u == u16::from(b' ') || u == u16::from(b'\t');
    let before = units.get(..caret).unwrap_or(&[]);
    let after = units.get(caret..).unwrap_or(&[]);
    let start = before.iter().rposition(|&u| is_space(u)).map_or(0, |i| i + 1);
    let end = after.iter().position(|&u| is_space(u)).map_or(units.len(), |i| caret + i);
    let typed = String::from_utf16_lossy(units.get(start..caret).unwrap_or(&[]));
    let preceding = String::from_utf16_lossy(units.get(..start).unwrap_or(&[]));
    if preceding.split_whitespace().any(|w| w == "--") {
        return Vec::new();
    }
    let span = |label: String, detail: Option<String>| RunConfigurationCompletionItem {
        label,
        detail,
        insert: None,
        replace_start: u32::try_from(start).unwrap_or(0),
        replace_end: u32::try_from(end).unwrap_or(0),
    };
    let first_word = preceding.split_whitespace().next().unwrap_or("");
    let mode = if Mode::parse(first_word).is_some() {
        first_word.to_string()
    } else {
        match gd_runtest::ids::kind_of(super::short_config_id(config)) {
            Some(gd_runtest::ids::ConfigKind::Test) => "test".into(),
            Some(gd_runtest::ids::ConfigKind::Run) => "run".into(),
            None => "build".into(),
        }
    };
    if let Some(flag) = typed.strip_prefix("--") {
        let (flag, _) = flag.split_once('=').unwrap_or((flag, ""));
        let mut out: Vec<RunConfigurationCompletionItem> = gd_bazelrc::flags::for_command(&mode)
            .filter(|f| !f.is_hidden() && f.name.starts_with(flag))
            .take(MAX_COMPLETE)
            .map(|f| span(format!("--{}", f.name), Some(gd_bazelrc::flags::short_help(f))))
            .collect();
        out.sort_by(|a, b| a.label.cmp(&b.label));
        return out;
    }
    if typed.starts_with("//") || typed.starts_with(':') || typed.starts_with('@') {
        let q = typed.trim_start_matches('@').trim_start_matches('@');
        return search(p, &root, q, &SearchFilter::default(), MAX_COMPLETE)
            .into_iter()
            .filter(|t| !t.flags.has(gd_index::TargetFlags::EXTERNAL) || typed.starts_with('@'))
            .map(|t| span(t.label, Some(t.kind)))
            .collect();
    }
    if preceding.trim().is_empty() {
        return COMMANDS
            .iter()
            .filter(|c| c.starts_with(typed.as_str()) && !matches!(**c, "sync" | "query"))
            .map(|c| span((*c).to_string(), Some(command_detail(c).to_string())))
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests;
