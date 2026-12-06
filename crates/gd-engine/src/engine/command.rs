//! The basic `Request::Command` job: one Bazel invocation with argv verbatim after the program, all output to the
//! requested channel, a failure notification, and `JobFinished`. WP11c extends commands with stream diagnostics
//! (`diagnostics: true` → `DiagSet::Build`); until then that flag is recorded but has no effect.

use super::hooks::usable;
use super::job::{BazelRun, Job, JobCx, JobEnd, RunExit, Step, channel_of};
use crate::{Exit, JobKind, Level, UiAction};
use gd_bazel_cli::Cmd;

/// Classifies the Bazel command of an argv (first argument that is not a startup option).
pub(crate) fn cmd_of(args: &[String]) -> Cmd {
    let command = args.iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or_default();
    match command {
        "build" => Cmd::Build,
        "test" => Cmd::Test,
        "coverage" => Cmd::Coverage,
        "run" => Cmd::Run,
        "query" | "cquery" => Cmd::Query,
        "aquery" => Cmd::Aquery,
        "mod" => Cmd::Mod,
        "info" => Cmd::Info,
        _ => Cmd::Other,
    }
}

#[derive(Debug)]
enum Phase {
    Start,
    Running,
    Exited(RunExit),
}

/// `Request::Command`.
#[derive(Debug)]
pub(crate) struct CommandJob {
    args: Vec<String>,
    title: String,
    channel: &'static str,
    #[allow(dead_code, reason = "stream diagnostics for commands are added by WP11c")]
    diagnostics: bool,
    phase: Phase,
}

impl CommandJob {
    pub(crate) fn new(args: Vec<String>, title: String, channel: &str, diagnostics: bool) -> Self {
        Self { args, title, channel: channel_of(channel), diagnostics, phase: Phase::Start }
    }
}

impl Job for CommandJob {
    fn kind(&self) -> JobKind {
        JobKind::Command
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn step(&mut self, cx: &mut JobCx<'_>) -> Step {
        match &self.phase {
            Phase::Start => {
                self.phase = Phase::Running;
                let mut run = BazelRun::new(self.args.clone(), cmd_of(&self.args));
                run.channel = self.channel;
                Step::Run(run)
            }
            // Not reachable: the runner calls `on_exit` before stepping again.
            Phase::Running => Step::Done(JobEnd::new(false)),
            Phase::Exited(e) => {
                let ok = usable(e.status);
                if !ok {
                    let how = match e.exit {
                        Exit::Code(c) => format!("exit {c} ({:?})", e.status),
                        Exit::Killed => "killed".to_string(),
                    };
                    cx.notify(
                        Level::Error,
                        &format!("{} failed", self.title),
                        &format!("Bazel ended with {how}; see the \"{}\" output.", self.channel),
                        vec![UiAction::new("Show log", "show-log")],
                    );
                }
                Step::Done(JobEnd::new(ok))
            }
        }
    }

    fn on_exit(&mut self, _cx: &mut JobCx<'_>, exit: &RunExit) {
        self.phase = Phase::Exited(exit.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cmd_of_skips_startup_options() {
        assert_eq!(cmd_of(&v(&["--noblock_for_lock", "query", "//..."])), Cmd::Query);
        assert_eq!(cmd_of(&v(&["build", "//a"])), Cmd::Build);
        assert_eq!(cmd_of(&v(&["test"])), Cmd::Test);
        assert_eq!(cmd_of(&v(&["cquery", "x"])), Cmd::Query);
        assert_eq!(cmd_of(&v(&["mod", "graph"])), Cmd::Mod);
        assert_eq!(cmd_of(&v(&["version"])), Cmd::Other);
        assert_eq!(cmd_of(&[]), Cmd::Other);
    }
}
