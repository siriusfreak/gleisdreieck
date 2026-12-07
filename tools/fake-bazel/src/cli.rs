//! Bazel command-line shape: startup options, command, command options, residue; startup options from `.bazelrc`.

use std::path::{Path, PathBuf};

/// Startup options that take a value in the `--name value` form too.
const STARTUP_VALUES: &[&str] = &[
    "output_base",
    "output_user_root",
    "host_jvm_args",
    "max_idle_secs",
    "bazelrc",
    "install_base",
    "server_javabase",
    "io_nice_level",
    "digest_function",
    "connect_timeout_secs",
    "local_startup_timeout_secs",
];

/// Command options that take a value in the `--name value` form (all others without `=` are booleans).
const COMMAND_VALUES: &[&str] = &[
    "query_file",
    "output",
    "build_event_json_file",
    "build_event_binary_file",
    "build_event_json_file_upload_mode",
    "target_pattern_file",
    "aspects",
    "output_groups",
    "proto:output_rule_attrs",
    "build_tag_filters",
    "test_tag_filters",
    "test_output",
    "tool_tag",
    "define",
    "config",
    "script_path",
    "test_timeout",
    "runs_per_test",
    "remote_download_regex",
    "curses",
    "color",
    "order_output",
    "copt",
    "cxxopt",
    "javacopt",
    "compilation_mode",
    "platforms",
    "action_env",
    "test_env",
    "jobs",
    "keep_going_limit",
    "show_progress_rate_limit",
    "ui_event_filters",
    "experimental_ui_max_stdouterr_bytes",
];

/// One parsed invocation (`bazel <startup…> <command> <options…|residue…>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Invocation {
    /// Every argument after the program.
    pub argv: Vec<String>,
    /// Startup options given on the command line (normalised to `--name=value` where a value was split off).
    pub startup: Vec<String>,
    /// Command word (`""` when none).
    pub command: String,
    /// Command options (normalised to `--name=value` where a value was split off).
    pub options: Vec<String>,
    /// Residue: target patterns, query expression words, info keys, `run` program arguments (after `--`).
    pub residue: Vec<String>,
    /// Index into `residue` where the arguments after `--` start.
    pub after_dashdash: Option<usize>,
}

fn takes_value(list: &[&str], name: &str) -> bool {
    list.contains(&name)
}

impl Invocation {
    /// Parses `argv` (after the program).
    pub fn parse(argv: &[String]) -> Self {
        let mut inv = Self { argv: argv.to_vec(), ..Self::default() };
        let mut it = argv.iter().peekable();
        while let Some(a) = it.peek() {
            if !a.starts_with("--") {
                break;
            }
            let a = it.next().cloned().unwrap_or_default();
            let name = a.trim_start_matches("--");
            if !name.contains('=')
                && takes_value(STARTUP_VALUES, name)
                && let Some(v) = it.next()
            {
                inv.startup.push(format!("--{name}={v}"));
            } else {
                inv.startup.push(a);
            }
        }
        inv.command = it.next().cloned().unwrap_or_default();
        let mut dashdash = false;
        while let Some(a) = it.next() {
            if dashdash {
                inv.residue.push(a.clone());
                continue;
            }
            if a == "--" {
                dashdash = true;
                inv.after_dashdash = Some(inv.residue.len());
                continue;
            }
            if let Some(name) = a.strip_prefix("--") {
                if !name.contains('=')
                    && takes_value(COMMAND_VALUES, name)
                    && let Some(v) = it.next()
                {
                    inv.options.push(format!("--{name}={v}"));
                } else {
                    inv.options.push(a.clone());
                }
            } else if a.starts_with('-')
                && a.len() > 1
                && !a.starts_with("-/")
                && !a.starts_with("-@")
                && !a.starts_with("-:")
            {
                // Short options (`-c opt`, `-k`): keep as options; `-//x` is a negative target pattern.
                inv.options.push(a.clone());
            } else {
                inv.residue.push(a.clone());
            }
        }
        inv
    }

    /// The last value of command option `--name=` (or `None`).
    pub fn opt(&self, name: &str) -> Option<&str> {
        let prefix = format!("--{name}=");
        self.options.iter().rev().find_map(|o| o.strip_prefix(prefix.as_str()))
    }

    /// Every value of a repeatable command option.
    pub fn opts(&self, name: &str) -> Vec<&str> {
        let prefix = format!("--{name}=");
        self.options.iter().filter_map(|o| o.strip_prefix(prefix.as_str())).collect()
    }

    /// Boolean command option: `--name` / `--name=true|1|yes` → true, `--noname` / `--name=false|0|no` → false;
    /// the last occurrence wins; `None` when absent.
    pub fn flag(&self, name: &str) -> Option<bool> {
        let neg = format!("--no{name}");
        let pos = format!("--{name}");
        let mut out = None;
        for o in &self.options {
            if *o == pos {
                out = Some(true);
            } else if *o == neg {
                out = Some(false);
            } else if let Some(v) = o.strip_prefix(&format!("{pos}=")) {
                out = Some(matches!(v, "true" | "1" | "yes"));
            }
        }
        out
    }

    /// The command-line arguments without startup options (`<command> <options…> <residue…>` in the original order).
    pub fn command_argv(&self) -> &[String] {
        let n = self.argv.iter().position(|a| *a == self.command).unwrap_or(self.argv.len());
        self.argv.get(n..).unwrap_or_default()
    }
}

/// Value of startup option `--name=` in `opts` (the last one wins).
pub fn startup_value<'a>(opts: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("--{name}=");
    opts.iter().rev().find_map(|o| o.strip_prefix(prefix.as_str()))
}

/// Whether boolean startup option `--name` is set (last of `--name` / `--noname` wins).
pub fn startup_flag(opts: &[String], name: &str) -> bool {
    let pos = format!("--{name}");
    let neg = format!("--no{name}");
    let mut out = false;
    for o in opts {
        if *o == pos {
            out = true;
        } else if *o == neg {
            out = false;
        }
    }
    out
}

/// Startup options from the rc files Bazel reads for `workspace`: `<ws>/.bazelrc` (unless `--noworkspace_rc`) and
/// every `--bazelrc=<file>` (`/dev/null` stops the list), following `import` / `try-import` (`%workspace%`). Only
/// `startup` lines are used; command lines (`common`, `build`, …) are ignored by the fake. The user's home rc is not
/// read (a test double must not depend on the developer's `~/.bazelrc`).
pub fn rc_startup(workspace: &Path, cli_startup: &[String]) -> Vec<String> {
    let mut files: Vec<PathBuf> = Vec::new();
    if !startup_flag(cli_startup, "noworkspace_rc") && !cli_startup.iter().any(|o| o == "--noworkspace_rc") {
        files.push(workspace.join(".bazelrc"));
    }
    for o in cli_startup {
        if let Some(f) = o.strip_prefix("--bazelrc=") {
            if f == "/dev/null" {
                break;
            }
            files.push(PathBuf::from(f));
        }
    }
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for f in files {
        read_rc(&f, workspace, &mut out, &mut seen, 0);
    }
    out
}

fn read_rc(file: &Path, workspace: &Path, out: &mut Vec<String>, seen: &mut Vec<PathBuf>, depth: usize) {
    if depth > 16 || seen.iter().any(|s| s == file) {
        return;
    }
    seen.push(file.to_path_buf());
    let Ok(text) = std::fs::read_to_string(file) else { return };
    let mut joined = String::new();
    for raw in text.lines() {
        if let Some(stripped) = raw.strip_suffix('\\') {
            joined.push_str(stripped);
            joined.push(' ');
            continue;
        }
        joined.push_str(raw);
        let line = std::mem::take(&mut joined);
        let line = line.split('#').next().unwrap_or_default().trim().to_string();
        if line.is_empty() {
            continue;
        }
        let words = split_words(&line);
        let Some((first, rest)) = words.split_first() else { continue };
        match first.as_str() {
            "import" | "try-import" => {
                if let Some(p) = rest.first() {
                    let p = p.replace("%workspace%", &workspace.to_string_lossy());
                    read_rc(Path::new(&p), workspace, out, seen, depth + 1);
                }
            }
            "startup" => {
                let mut it = rest.iter().peekable();
                while let Some(a) = it.next() {
                    let name = a.trim_start_matches("--");
                    if a.starts_with("--")
                        && !name.contains('=')
                        && takes_value(STARTUP_VALUES, name)
                        && let Some(v) = it.next()
                    {
                        out.push(format!("--{name}={v}"));
                    } else {
                        out.push(a.clone());
                    }
                }
            }
            _ => {}
        }
    }
}

/// Splits on whitespace with `'…'` / `"…"` quoting.
pub fn split_words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                any = true;
            }
            None if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            None => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn startup_command_options_residue() {
        let inv = Invocation::parse(&v(&[
            "--output_base",
            "/ob",
            "--noblock_for_lock",
            "query",
            "--output",
            "package",
            "--keep_going",
            "//...",
            "-//x/...",
        ]));
        assert_eq!(inv.startup, v(&["--output_base=/ob", "--noblock_for_lock"]));
        assert_eq!(inv.command, "query");
        assert_eq!(inv.options, v(&["--output=package", "--keep_going"]));
        assert_eq!(inv.residue, v(&["//...", "-//x/..."]));
        assert_eq!(inv.opt("output"), Some("package"));
        assert_eq!(inv.flag("keep_going"), Some(true));
        assert_eq!(inv.flag("nothing"), None);
        assert_eq!(inv.command_argv().first().map(String::as_str), Some("query"));
    }

    #[test]
    fn dashdash_and_flags() {
        let inv = Invocation::parse(&v(&["run", "--nokeep_going", "//a:b", "--", "--x", "y"]));
        assert_eq!(inv.residue, v(&["//a:b", "--x", "y"]));
        assert_eq!(inv.after_dashdash, Some(1));
        assert_eq!(inv.flag("keep_going"), Some(false));
        let inv = Invocation::parse(&v(&["build", "--keep_going=false", "--define=a=1", "--define", "b=2"]));
        assert_eq!(inv.flag("keep_going"), Some(false));
        assert_eq!(inv.opts("define"), vec!["a=1", "b=2"]);
    }

    #[test]
    fn words() {
        assert_eq!(split_words("startup  --a='x y' \"\" b"), v(&["startup", "--a=x y", "", "b"]));
    }

    #[test]
    fn rc_files() {
        let d = std::env::temp_dir().join(format!("fake-bazel-rc-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".bazelrc"), "# c\nbuild --x\ntry-import %workspace%/.e2e.bazelrc\ntry-import /nope\n")
            .unwrap();
        std::fs::write(d.join(".e2e.bazelrc"), "startup --output_user_root=/our \\\n  --host_jvm_args -Xmx1g\n")
            .unwrap();
        assert_eq!(rc_startup(&d, &[]), v(&["--output_user_root=/our", "--host_jvm_args=-Xmx1g"]));
        assert!(rc_startup(&d, &v(&["--noworkspace_rc"])).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
