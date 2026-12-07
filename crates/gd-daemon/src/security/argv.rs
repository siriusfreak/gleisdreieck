//! Bazel and git argument policy (§8.3, §8.4, §5.3.6). Defence in depth against confused settings and buggy
//! clients, not against attackers (§8.1). Arguments are always passed as argv (`std::process::Command`), never
//! through a shell. Startup options are composed by the daemon only.

use super::validate::{self, Invalid};
use std::path::Path;

/// Most arguments of a `bazel.command` (§8.4).
pub const MAX_ARGS: usize = 512;
/// Longest single argument.
pub const MAX_ARG: usize = 32 * 1024;
/// Longest `bazel.query` expression (passed via `--query_file`).
pub const MAX_QUERY: usize = 64 * 1024;
/// More patterns than this go to `--target_pattern_file`.
pub const INLINE_PATTERNS: usize = 100;

/// Subcommands `bazel.command` may run (§8.4).
pub const COMMANDS: &[&str] = &[
    "build", "test", "run", "coverage", "query", "cquery", "aquery", "info", "mod", "fetch", "version", "config",
    "clean", "shutdown",
];
/// Subcommands the query output base `qob` may run (§5.3.6: never `build`, it would re-point `bazel-*` symlinks).
pub const QOB_COMMANDS: &[&str] = &["query", "info"];
/// Command options that wipe the analysis graph: only ever for `qob` (§5.3.6, D26).
pub const QOB_ONLY_OPTIONS: &[&str] = &["--notrack_incremental_state", "--nokeep_state_after_build"];

/// Bazel startup options (without `--` and without the `no` prefix of booleans). They are rejected in user flags.
pub const STARTUP_OPTIONS: &[&str] = &[
    "autodetect_server_javabase",
    "batch",
    "batch_cpu_scheduling",
    "bazelrc",
    "block_for_lock",
    "client_debug",
    "command_port",
    "connect_timeout_secs",
    "digest_function",
    "experimental_cgroup_parent",
    "expand_configs_in_place",
    "failure_detail_out",
    "home_rc",
    "host_jvm_args",
    "host_jvm_debug",
    "host_jvm_profile",
    "idle_server_tasks",
    "ignore_all_rc_files",
    "install_base",
    "install_md5",
    "io_nice_level",
    "local_startup_timeout_secs",
    "macos_qos_class",
    "max_idle_secs",
    "output_base",
    "output_user_root",
    "preemptible",
    "server_javabase",
    "server_jvm_out",
    "shutdown_on_low_sys_mem",
    "system_rc",
    "unlimit_coredumps",
    "watchfs",
    "windows_enable_symlinks",
    "workspace_rc",
];
/// Flags whose value is a path (accepted only under the workspace, the output base or the state directory).
pub const PATH_FLAGS: &[&str] = &[
    "run_under",
    "script_path",
    "build_event_json_file",
    "build_event_binary_file",
    "build_event_text_file",
    "execution_log_json_file",
    "execution_log_binary_file",
    "execution_log_compact_file",
    "override_repository",
    "override_module",
    "output_base",
    "output_user_root",
    "install_base",
    "profile",
    "explain",
    "target_pattern_file",
    "query_file",
    "experimental_execution_log_file",
    "local_resources_file",
];

/// Which output base a command runs on (§5.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneKind {
    /// The user's output base.
    Main,
    /// `<state>/qob`.
    Qob,
}

/// Directories path-taking flags may point into.
#[derive(Debug, Clone, Copy)]
pub struct PathRoots<'a> {
    /// Canonical workspace root.
    pub workspace: &'a Path,
    /// Bazel output base, when known.
    pub output_base: Option<&'a Path>,
    /// Daemon state directory.
    pub state_dir: &'a Path,
}

fn bad(msg: impl Into<String>) -> Invalid {
    Invalid(msg.into())
}

/// `--name[=value]` → (`name`, value); `None` for non-flags.
fn split_flag(a: &str) -> Option<(&str, Option<&str>)> {
    let body = a.strip_prefix("--")?;
    Some(match body.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (body, None),
    })
}

fn base_name(name: &str) -> &str {
    if STARTUP_OPTIONS.contains(&name) { name } else { name.strip_prefix("no").unwrap_or(name) }
}

/// The flag is a Bazel startup option (`--output_base=…`, `--nobatch`, …).
pub fn is_startup_option(arg: &str) -> bool {
    split_flag(arg).is_some_and(|(n, _)| STARTUP_OPTIONS.contains(&base_name(n)))
}

fn check_arg(a: &str) -> Result<(), Invalid> {
    if a.len() > MAX_ARG {
        return Err(bad("argument longer than 32 KiB"));
    }
    if a.contains(['\0', '\n', '\r']) {
        return Err(bad(format!("invalid character in argument {a:?}")));
    }
    Ok(())
}

fn under_roots(p: &str, roots: &PathRoots<'_>) -> bool {
    let ws = roots.workspace.to_string_lossy();
    let abs = if let Some(rest) = p.strip_prefix("%workspace%") {
        format!("{ws}/{}", rest.trim_start_matches('/'))
    } else if p.starts_with('/') {
        p.to_string()
    } else {
        format!("{ws}/{p}")
    };
    let norm = gd_core::paths::normalize(&abs);
    let mut allowed = vec![roots.workspace, roots.state_dir];
    allowed.extend(roots.output_base);
    let lexical = allowed.iter().any(|r| gd_core::paths::is_within(&r.to_string_lossy(), &norm));
    // When the path exists, its canonical form must also stay inside (symlinks).
    let canonical = match std::fs::canonicalize(&norm) {
        Ok(c) => allowed.iter().any(|r| std::fs::canonicalize(r).is_ok_and(|r| c.starts_with(r))),
        Err(_) => true,
    };
    lexical && canonical
}

/// Checks the value of a path-taking flag.
fn check_path_flag(name: &str, value: &str, roots: &PathRoots<'_>) -> Result<(), Invalid> {
    let path = match name {
        // `--override_repository=name=path`, `--override_module=name=path`
        "override_repository" | "override_module" => value.split_once('=').map_or("", |(_, p)| p),
        // `--run_under=<label or command prefix>`: labels are in the workspace; a command must be a path inside.
        "run_under" => {
            let first = value.split_whitespace().next().unwrap_or("");
            if first.starts_with("//") || first.starts_with('@') || first.starts_with(':') {
                return Ok(());
            }
            if !first.contains('/') {
                return Err(bad(format!("--run_under={value}: use a label or a path inside the workspace")));
            }
            first
        }
        _ => value,
    };
    if path.is_empty() || !under_roots(path, roots) {
        return Err(bad(format!(
            "--{name}={value}: the path must lie under the workspace, the output base or the daemon state directory"
        )));
    }
    Ok(())
}

/// Checks the path-taking flags among `args` (`--flag=value` and `--flag value`).
fn check_path_flags(args: &[String], roots: &PathRoots<'_>) -> Result<(), Invalid> {
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        let Some((name, value)) = split_flag(a) else { continue };
        if !PATH_FLAGS.contains(&name) {
            continue;
        }
        let value = match value {
            Some(v) => v.to_string(),
            None => it.next().cloned().unwrap_or_default(),
        };
        check_path_flag(name, &value, roots)?;
    }
    Ok(())
}

/// `extraBazelFlags` / `sync_flags` entries (§8.4): each starts with `--`, no NUL/newline, not a startup option, path
/// flags only into the allowed roots.
pub fn check_user_flags(flags: &[String], roots: &PathRoots<'_>) -> Result<(), Invalid> {
    for f in flags {
        check_arg(f)?;
        if !f.starts_with("--") {
            return Err(bad(format!("{f:?}: Bazel flags must start with --")));
        }
        if is_startup_option(f) {
            return Err(bad(format!("{f:?} is a Bazel startup option; set it in .bazelrc (startup …) instead")));
        }
        if let Some((name, Some(value))) = split_flag(f)
            && PATH_FLAGS.contains(&name)
        {
            check_path_flag(name, value, roots)?;
        } else if split_flag(f).is_some_and(|(n, v)| v.is_none() && PATH_FLAGS.contains(&n)) {
            return Err(bad(format!("{f:?}: write path flags as --flag=value")));
        }
    }
    Ok(())
}

/// `bazel.command` (Run Anything; §8.4): `args[0]` is the subcommand from [`COMMANDS`] (`clean` without
/// `--expunge*`), ≤ 512 arguments of ≤ 32 KiB without NUL/newline, no startup options, path rule.
pub fn check_command(args: &[String], roots: &PathRoots<'_>) -> Result<(), Invalid> {
    if args.is_empty() {
        return Err(bad("empty command"));
    }
    if args.len() > MAX_ARGS {
        return Err(bad(format!("{} arguments (at most {MAX_ARGS})", args.len())));
    }
    for a in args {
        check_arg(a)?;
    }
    let cmd = args.first().map(String::as_str).unwrap_or_default();
    if !COMMANDS.contains(&cmd) {
        return Err(bad(format!("bazel {cmd} is not allowed from the IDE (allowed: {})", COMMANDS.join(", "))));
    }
    if cmd == "clean" && args.iter().any(|a| a.starts_with("--expunge")) {
        return Err(bad("bazel clean --expunge is not allowed from the IDE; run it in a terminal"));
    }
    if let Some(s) = args.iter().skip(1).find(|a| is_startup_option(a)) {
        return Err(bad(format!("{s:?} is a Bazel startup option")));
    }
    check_path_flags(args.get(1..).unwrap_or_default(), roots)
}

/// Lane assertions (§5.3.6, D26): `qob` runs only `query`/`info`; the options that wipe the analysis graph are never
/// sent to the main output base. `startup` + `command` + `args` are the full argv after the program.
pub fn check_lane(lane: LaneKind, startup: &[String], command: &str, args: &[String]) -> Result<(), Invalid> {
    match lane {
        LaneKind::Qob => {
            if !QOB_COMMANDS.contains(&command) {
                return Err(bad(format!("the query output base runs only query and info, not {command}")));
            }
            if !startup.iter().any(|s| s.starts_with("--output_base=")) {
                return Err(bad("qob commands need --output_base"));
            }
        }
        LaneKind::Main => {
            if let Some(o) = args.iter().chain(startup).find(|a| QOB_ONLY_OPTIONS.contains(&a.as_str())) {
                return Err(bad(format!("{o} must never be sent to the main output base")));
            }
        }
    }
    Ok(())
}

/// `bazel.query` expression (§8.4): ≤ 64 KiB, no NUL; written to a `--query_file`.
pub fn check_query_expression(expr: &str) -> Result<(), Invalid> {
    if expr.is_empty() || expr.len() > MAX_QUERY || expr.contains('\0') {
        return Err(bad("invalid query expression (empty, NUL or longer than 64 KiB)"));
    }
    Ok(())
}

/// Validated target patterns, inline or as `--target_pattern_file` contents (> 100 patterns, §8.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternArgs {
    /// Pass after `--`.
    Inline(Vec<String>),
    /// Write to a file and pass `--target_pattern_file=<file>`.
    File(String),
}

/// Validates patterns and chooses the form.
pub fn pattern_args<S: AsRef<str>>(patterns: &[S]) -> Result<PatternArgs, Invalid> {
    let parsed = validate::patterns(patterns)?;
    if parsed.len() > INLINE_PATTERNS {
        return Ok(PatternArgs::File(gd_label::patterns::to_pattern_file(&parsed)));
    }
    Ok(PatternArgs::Inline(
        parsed.iter().map(|p| if p.exclude { format!("-{}", p.text) } else { p.text.clone() }).collect(),
    ))
}

// ------------------------------------------------------------------------------------------------ git (§8.3)

/// The only git commands the daemon runs (read-only, §8.3, E-31).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitCmd {
    /// `rev-parse HEAD`.
    RevParseHead,
    /// `rev-parse --git-common-dir`.
    GitCommonDir,
    /// `diff --name-only -z --no-ext-diff --no-textconv <commit> HEAD -- <pathspecs>`.
    DiffNames {
        /// 40–64 lowercase hex digits.
        commit: String,
        /// Workspace-relative pathspecs.
        pathspecs: Vec<String>,
    },
    /// `status --porcelain=v1 -z --untracked-files=normal -- <pathspecs>`.
    Status {
        /// Workspace-relative pathspecs.
        pathspecs: Vec<String>,
    },
}

/// Environment for every git child (§8.3).
pub const GIT_ENV: &[(&str, &str)] = &[("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")];

/// A commit id as accepted by [`GitCmd::DiffNames`].
pub fn is_commit(s: &str) -> bool {
    (40..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The argv after `git` (cwd = workspace). `fsmonitor_is_hook`: the repository's `core.fsmonitor` names a hook
/// command, which is then disabled (a boolean `true` = git's builtin daemon stays on, S-8).
pub fn git_argv(cmd: &GitCmd, fsmonitor_is_hook: bool) -> Result<Vec<String>, Invalid> {
    let mut v: Vec<String> = vec!["-c".into(), "core.hooksPath=/dev/null".into()];
    if fsmonitor_is_hook {
        v.extend(["-c".into(), "core.fsmonitor=false".into()]);
    }
    let specs = |p: &[String]| -> Result<Vec<String>, Invalid> {
        p.iter().map(|s| validate::ws_rel(s).map(|n| if n.is_empty() { ".".to_string() } else { n })).collect()
    };
    match cmd {
        GitCmd::RevParseHead => v.extend(["rev-parse".into(), "HEAD".into()]),
        GitCmd::GitCommonDir => v.extend(["rev-parse".into(), "--git-common-dir".into()]),
        GitCmd::DiffNames { commit, pathspecs } => {
            if !is_commit(commit) {
                return Err(bad(format!("not a commit id: {commit:?}")));
            }
            v.extend(
                ["diff", "--name-only", "-z", "--no-ext-diff", "--no-textconv", commit.as_str(), "HEAD", "--"]
                    .map(String::from),
            );
            v.extend(specs(pathspecs)?);
        }
        GitCmd::Status { pathspecs } => {
            v.extend(["status", "--porcelain=v1", "-z", "--untracked-files=normal", "--"].map(String::from));
            v.extend(specs(pathspecs)?);
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn roots() -> (PathBuf, PathBuf, PathBuf) {
        (
            PathBuf::from("/nonexistent-ws/mono"),
            PathBuf::from("/nonexistent-ob/ob"),
            PathBuf::from("/nonexistent-st/st"),
        )
    }

    #[test]
    fn startup_options() {
        assert!(is_startup_option("--output_base=/x"));
        assert!(is_startup_option("--nobatch"));
        assert!(is_startup_option("--noblock_for_lock"));
        assert!(is_startup_option("--host_jvm_args=-Xmx1g"));
        assert!(!is_startup_option("--config=ci"));
        assert!(!is_startup_option("--nokeep_going"));
        assert!(!is_startup_option("//x"));
    }

    #[test]
    fn user_flags() {
        let (ws, ob, st) = roots();
        let r = PathRoots { workspace: &ws, output_base: Some(&ob), state_dir: &st };
        assert!(check_user_flags(&s(&["--config=ci", "--keep_going"]), &r).is_ok());
        assert!(check_user_flags(&s(&["config=ci"]), &r).unwrap_err().0.contains("must start with --"));
        assert!(check_user_flags(&s(&["--output_user_root=/x"]), &r).unwrap_err().0.contains("startup option"));
        assert!(check_user_flags(&s(&["--a\nb"]), &r).is_err());
        assert!(check_user_flags(&s(&["--build_event_json_file=/tmp/x.json"]), &r).is_err());
        assert!(check_user_flags(&s(&["--build_event_json_file=/nonexistent-st/st/bep/x.json"]), &r).is_ok());
        assert!(check_user_flags(&s(&["--build_event_json_file=rel/x.json"]), &r).is_ok());
        assert!(check_user_flags(&s(&["--build_event_json_file=../x.json"]), &r).is_err());
        assert!(check_user_flags(&s(&["--override_repository=foo=%workspace%/third_party/foo"]), &r).is_ok());
        assert!(check_user_flags(&s(&["--override_repository=foo=/opt/foo"]), &r).is_err());
        assert!(check_user_flags(&s(&["--run_under=//tools:wrap"]), &r).is_ok());
        assert!(check_user_flags(&s(&["--run_under=valgrind --leak-check"]), &r).is_err());
        assert!(check_user_flags(&s(&["--run_under=/nonexistent-ws/mono/tools/w.sh -v"]), &r).is_ok());
        assert!(check_user_flags(&s(&["--run_under"]), &r).is_err());
    }

    #[test]
    fn commands() {
        let (ws, _, st) = roots();
        let r = PathRoots { workspace: &ws, output_base: None, state_dir: &st };
        assert!(check_command(&s(&["build", "//...", "--config=x"]), &r).is_ok());
        assert!(check_command(&s(&["clean"]), &r).is_ok());
        assert!(check_command(&s(&["clean", "--expunge"]), &r).is_err());
        assert!(check_command(&s(&["clean", "--expunge_async"]), &r).is_err());
        assert!(check_command(&s(&["dump"]), &r).is_err());
        assert!(check_command(&s(&["--batch", "build"]), &r).is_err());
        assert!(check_command(&s(&["build", "--output_base=/x"]), &r).is_err());
        assert!(check_command(&s(&["run", "//x", "--run_under", "/bin/sh"]), &r).is_err());
        assert!(check_command(&s(&["run", "//x", "--run_under", "//tools:w"]), &r).is_ok());
        assert!(check_command(&[], &r).is_err());
        let many = vec!["build".to_string(); MAX_ARGS + 1];
        assert!(check_command(&many, &r).is_err());
        assert!(check_command(&s(&["build", &"x".repeat(MAX_ARG + 1)]), &r).is_err());
        assert!(check_command(&s(&["build", "a\0"]), &r).is_err());
    }

    #[test]
    fn lanes() {
        let qob = s(&["--output_base=/st/qob"]);
        assert!(check_lane(LaneKind::Qob, &qob, "query", &s(&["--notrack_incremental_state"])).is_ok());
        assert!(check_lane(LaneKind::Qob, &qob, "info", &[]).is_ok());
        assert!(check_lane(LaneKind::Qob, &qob, "build", &[]).is_err());
        assert!(check_lane(LaneKind::Qob, &[], "query", &[]).is_err());
        assert!(check_lane(LaneKind::Main, &[], "query", &s(&["--notrack_incremental_state"])).is_err());
        assert!(check_lane(LaneKind::Main, &[], "build", &s(&["--nokeep_state_after_build"])).is_err());
        assert!(check_lane(LaneKind::Main, &[], "build", &s(&["--keep_going"])).is_ok());
    }

    #[test]
    fn patterns_and_queries() {
        assert_eq!(
            pattern_args(&["//a/...", "-//a/b/..."]).unwrap(),
            PatternArgs::Inline(s(&["//a/...", "-//a/b/..."]))
        );
        let many: Vec<String> = (0..101).map(|i| format!("//p{i}:t")).collect();
        match pattern_args(&many).unwrap() {
            PatternArgs::File(f) => assert_eq!(f.lines().count(), 101),
            other => panic!("{other:?}"),
        }
        assert!(pattern_args(&["--x"]).is_err());
        assert!(check_query_expression("deps(//x)").is_ok());
        assert!(check_query_expression("").is_err());
        assert!(check_query_expression(&"x".repeat(MAX_QUERY + 1)).is_err());
    }

    #[test]
    fn git() {
        let c = "0123456789abcdef0123456789abcdef01234567";
        assert!(is_commit(c));
        assert!(!is_commit("HEAD"));
        assert!(!is_commit(&c.to_uppercase()));
        assert!(!is_commit("--output=/x"));
        assert_eq!(
            git_argv(&GitCmd::RevParseHead, false).unwrap(),
            s(&["-c", "core.hooksPath=/dev/null", "rev-parse", "HEAD"])
        );
        let d = git_argv(&GitCmd::DiffNames { commit: c.into(), pathspecs: s(&["a/b", ""]) }, true).unwrap();
        assert_eq!(&d[..4], &s(&["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])[..]);
        assert_eq!(d.last().unwrap(), ".");
        assert!(d.contains(&"--no-ext-diff".to_string()));
        assert!(git_argv(&GitCmd::DiffNames { commit: "HEAD~1".into(), pathspecs: vec![] }, false).is_err());
        assert!(git_argv(&GitCmd::Status { pathspecs: s(&["../x"]) }, false).is_err());
        let st = git_argv(&GitCmd::Status { pathspecs: s(&["src"]) }, false).unwrap();
        assert!(st.ends_with(&s(&["--", "src"])));
        assert!(git_argv(&GitCmd::GitCommonDir, false).unwrap().contains(&"--git-common-dir".to_string()));
    }
}
