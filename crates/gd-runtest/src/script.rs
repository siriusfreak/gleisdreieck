//! Parser for the script `bazel run --script_path` writes (HG `core/utils/ExecutableInfo.kt`,
//! `fromBazelRunScript`): bash form, and the Windows `cmd` form HG also reads. For a test the environment changes of
//! Bazel's test wrapper (`tools/test/test-setup.sh`) are applied so the binary can be started directly.

/// What to execute.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExecutableInfo {
    /// Working directory (absolute when the script's execution root is).
    pub cwd: String,
    /// Environment to set, in script order (test wrapper additions last).
    pub env: Vec<(String, String)>,
    /// `env -u NAME` names (bash form): to remove from the inherited environment.
    pub unset: Vec<String>,
    /// `[binary, args…]` (the script's trailing `"$@"` is dropped).
    pub argv: Vec<String>,
    /// The script starts a test (its env has `TEST_SRCDIR`).
    pub is_test: bool,
}

const TEST_SRCDIR: &str = "TEST_SRCDIR";
const TEST_WORKSPACE: &str = "TEST_WORKSPACE";
const TEST_TMPDIR: &str = "TEST_TMPDIR";
const XML_OUTPUT_FILE: &str = "XML_OUTPUT_FILE";
const TEST_UNDECLARED_OUTPUTS_DIR: &str = "TEST_UNDECLARED_OUTPUTS_DIR";
const TEST_UNDECLARED_OUTPUTS_ANNOTATIONS_DIR: &str = "TEST_UNDECLARED_OUTPUTS_ANNOTATIONS_DIR";

const RELATIVE_PATH_VARS: &[&str] = &[
    TEST_SRCDIR,
    TEST_TMPDIR,
    XML_OUTPUT_FILE,
    TEST_UNDECLARED_OUTPUTS_DIR,
    TEST_UNDECLARED_OUTPUTS_ANNOTATIONS_DIR,
    "TEST_PREMATURE_EXIT_FILE",
    "TEST_WARNINGS_OUTPUT_FILE",
    "TEST_LOGSPLITTER_OUTPUT_FILE",
    "TEST_INFRASTRUCTURE_FAILURE_FILE",
    "TEST_UNUSED_RUNFILES_LOG_FILE",
    "RUNFILES_DIR",
    "JAVA_RUNFILES",
    "PYTHON_RUNFILES",
    "HOME",
];

const VARS_TO_UNSET: &[&str] =
    &["TEST_UNDECLARED_OUTPUTS_MANIFEST", "TEST_UNDECLARED_OUTPUTS_ZIP", "TEST_UNDECLARED_OUTPUTS_ANNOTATIONS"];

impl ExecutableInfo {
    /// Value of an environment variable.
    pub fn env_var(&self, name: &str) -> Option<&str> {
        self.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// `XML_OUTPUT_FILE` of a test (where the test writes its JUnit XML).
    pub fn test_xml(&self) -> Option<&str> {
        self.env_var(XML_OUTPUT_FILE)
    }

    /// Directories the test wrapper would create before starting a test (HG `directoriesToCreate`).
    pub fn dirs_to_create(&self) -> Vec<String> {
        let mut out: Vec<String> = [TEST_TMPDIR, TEST_UNDECLARED_OUTPUTS_DIR, TEST_UNDECLARED_OUTPUTS_ANNOTATIONS_DIR]
            .iter()
            .filter_map(|n| self.env_var(n).map(str::to_string))
            .collect();
        if let Some(parent) = self.test_xml().and_then(gd_core::paths::parent) {
            out.push(parent.to_string());
        }
        out
    }
}

struct Script {
    exec_root: String,
    env: Vec<(String, String)>,
    unset: Vec<String>,
    command: Vec<String>,
    path_separator: char,
}

/// HG `ExecutableInfo.fromBazelRunScript` (bash form; `@echo off` scripts are read as Windows `cmd`).
///
/// A test whose runfiles are manifest-only (`RUNFILES_MANIFEST_ONLY=1`) needs the runfiles `MANIFEST` to find the
/// binary; this pure function cannot read it and returns an error naming the manifest.
pub fn parse_run_script(text: &str) -> Result<ExecutableInfo, String> {
    // Bazel 9.2 and earlier write no newline after the last line, later versions write one.
    let content = text.strip_suffix('\n').unwrap_or(text);
    let content = content.strip_suffix('\r').unwrap_or(content);
    let script = if content.starts_with("#!") { parse_bash(content)? } else { parse_cmd(content)? };
    if script.env.iter().any(|(k, _)| k == TEST_SRCDIR) { to_test(script) } else { to_binary(script) }
}

fn err(reason: impl std::fmt::Display) -> String {
    format!("Failed to parse Bazel run script. Reason: {reason}")
}

fn parse_env_assignment(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) => Ok((k.to_string(), v.to_string())),
        None => Err(err(format!("Expected <NAME>=<value>, actual: {s}"))),
    }
}

fn set(env: &mut Vec<(String, String)>, k: &str, v: String) {
    match env.iter_mut().find(|(n, _)| n == k) {
        Some(slot) => slot.1 = v,
        None => env.push((k.to_string(), v)),
    }
}

/// ```text
/// #!/bin/bash
/// cd <dir> && \
///   exec env \
///     -u <NAME> \
///     <NAME>=<value> \
///   <command> "$@"
/// ```
fn parse_bash(content: &str) -> Result<Script, String> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() < 4 {
        return Err(err(format!("Expected at least 4 lines, actual: {}", lines.len())));
    }
    let line = |i: usize| lines.get(i).copied().unwrap_or("");
    let cd = bash_words(line(1).strip_suffix('\\').unwrap_or(line(1)))?;
    let exec_root = match cd.as_slice() {
        [cd, dir, ..] if cd == "cd" => dir.clone(),
        _ => return Err(err("Unable to read execution root from script.")),
    };
    let mut env = Vec::new();
    let mut unset = Vec::new();
    let last = lines.len() - 1;
    for l in lines.iter().take(last).skip(3) {
        let words = bash_words(l.strip_suffix('\\').unwrap_or(l))?;
        match words.as_slice() {
            [u, name, ..] if u == "-u" => unset.push(name.clone()),
            [u] if u == "-u" => {}
            [assignment] => {
                let (k, v) = parse_env_assignment(assignment)?;
                set(&mut env, &k, v);
            }
            other => return Err(err(format!("Expected one env var per line, actual: {other:?}"))),
        }
    }
    let mut command = bash_words(line(last))?;
    command.pop();
    Ok(Script { exec_root, env, unset, command, path_separator: ':' })
}

/// ```text
/// @echo off
///   cd /d <dir>
///   SET <NAME>=
///   SET <NAME>=<value>
///   <command> %*
/// ```
fn parse_cmd(content: &str) -> Result<Script, String> {
    let lines: Vec<&str> = content.lines().map(str::trim_start).collect();
    if lines.len() < 3 {
        return Err(err(format!("Expected at least 3 lines, actual: {}", lines.len())));
    }
    let exec_root = match lines.get(1).and_then(|l| l.strip_prefix("cd /d ")) {
        Some(d) => d.to_string(),
        None => return Err(err("Unable to read execution root from script.")),
    };
    let last = lines.len() - 1;
    let mut env: Vec<(String, String)> = Vec::new();
    let mut unset = Vec::new();
    for l in lines.iter().take(last).skip(2) {
        let Some(assignment) = l.strip_prefix("SET ") else { continue };
        let (k, v) = parse_env_assignment(assignment)?;
        if v.is_empty() {
            env.retain(|(n, _)| *n != k);
            unset.push(k);
        } else {
            set(&mut env, &k, v);
        }
    }
    let mut command = cmd_words(lines.get(last).copied().unwrap_or(""))?;
    command.pop();
    Ok(Script { exec_root, env, unset, command, path_separator: ';' })
}

fn to_binary(s: Script) -> Result<ExecutableInfo, String> {
    if s.command.is_empty() {
        return Err(err("Expected an executable for regular binary."));
    }
    Ok(ExecutableInfo { cwd: s.exec_root, env: s.env, unset: s.unset, argv: s.command, is_test: false })
}

fn resolve(base: &str, p: &str) -> String {
    gd_core::paths::join(base, p)
}

/// See <https://github.com/bazelbuild/bazel/blob/master/tools/test/test-setup.sh>.
fn to_test(s: Script) -> Result<ExecutableInfo, String> {
    let (wrapper_binary, args) = match s.command.as_slice() {
        [_, bin, rest @ ..] => (bin.clone(), rest.to_vec()),
        other => return Err(err(format!("Expected at least 2 arguments for test binary, actual: {other:?}"))),
    };
    let workspace = match s.env.iter().find(|(k, _)| k == TEST_WORKSPACE) {
        Some((_, v)) => v.clone(),
        None => return Err(err("Unable to read workspace name from script.")),
    };
    let mut env = s.env.clone();
    set(&mut env, "BAZEL_TEST", "1".to_string());
    for (k, v) in env.iter_mut() {
        if RELATIVE_PATH_VARS.contains(&k.as_str()) {
            *v = resolve(&s.exec_root, v);
        }
    }
    env.retain(|(k, _)| !VARS_TO_UNSET.contains(&k.as_str()));
    if let Some(tmp) = env.iter().find(|(k, _)| k == TEST_TMPDIR).map(|(_, v)| v.clone()) {
        set(&mut env, "GTEST_TMP_DIR", tmp);
    }
    if let Some(path) = env.iter_mut().find(|(k, _)| k == "PATH") {
        path.1 = format!(".{}{}", s.path_separator, path.1);
    }
    let src_dir = env.iter().find(|(k, _)| k == TEST_SRCDIR).map(|(_, v)| v.clone()).unwrap_or_default();
    // A test in an external repository is ../<repo>/<path>.
    let runfile = match wrapper_binary.strip_prefix("../") {
        Some(r) => r.to_string(),
        None => format!("{workspace}/{wrapper_binary}"),
    };
    if env.iter().any(|(k, v)| k == "RUNFILES_MANIFEST_ONLY" && v == "1") {
        let manifest = resolve(&src_dir, "MANIFEST");
        return Err(err(format!("Runfiles are manifest-only: find {runfile} in {manifest}.")));
    }
    let preserve_cwd = env.iter().any(|(k, v)| k == "RUNTEST_PRESERVE_CWD" && !v.is_empty());
    let cwd = if preserve_cwd { s.exec_root.clone() } else { resolve(&src_dir, &workspace) };
    let mut argv = vec![resolve(&src_dir, &runfile)];
    argv.extend(args);
    Ok(ExecutableInfo { cwd, env, unset: s.unset, argv, is_test: true })
}

/// HG `parseBashWords`: single quotes and backslash escapes; words split on spaces.
fn bash_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut in_word, mut in_quotes, mut escaped) = (false, false, false);
    for c in line.chars() {
        if escaped {
            word.push(c);
            escaped = false;
        } else if in_quotes {
            if c == '\'' {
                in_quotes = false;
            } else {
                word.push(c);
            }
        } else if c == '\'' {
            in_quotes = true;
            in_word = true;
        } else if c == '\\' {
            escaped = true;
            in_word = true;
        } else if c == ' ' {
            if in_word {
                words.push(std::mem::take(&mut word));
            }
            in_word = false;
        } else {
            word.push(c);
            in_word = true;
        }
    }
    if in_quotes {
        return Err(err(format!("Unterminated quote: {line}")));
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// HG `parseCmdWords` (MSVCRT rules: `2n` backslashes + `"` → `n` backslashes and a quote toggle).
fn cmd_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut in_word, mut in_quotes) = (false, false);
    let mut backslashes = 0usize;
    for c in line.chars() {
        if c == '\\' {
            backslashes += 1;
            in_word = true;
            continue;
        }
        if c == '"' {
            word.push_str(&"\\".repeat(backslashes / 2));
            if backslashes % 2 == 1 {
                word.push('"');
            } else {
                in_quotes = !in_quotes;
            }
            in_word = true;
        } else {
            word.push_str(&"\\".repeat(backslashes));
            if c == ' ' && !in_quotes {
                if in_word {
                    words.push(std::mem::take(&mut word));
                }
                in_word = false;
            } else {
                word.push(c);
                in_word = true;
            }
        }
        backslashes = 0;
    }
    word.push_str(&"\\".repeat(backslashes));
    if in_quotes {
        return Err(err(format!("Unterminated quote: {line}")));
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}
