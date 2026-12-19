//! rules_go's packages driver for gopls (docs/DESIGN.md A22): the generated `.bazelbsp/gopackagesdriver.sh`, the
//! check whether `.openidea/settings.toml` already configures a driver, and the "Configure Go" notification's state
//! machine. Shared by the in-IDE engine and the daemon.
//!
//! gopls asks go/packages for package data; with `GOPACKAGESDRIVER` set (OpenIDEA passes
//! `[languages.go.modules.env]` into gopls `build.env`, verbatim except `GOWORK`/`GOMODCACHE`, so the value must be an
//! absolute path) go/packages runs that program instead of `go list`. rules_go's driver answers from Bazel
//! (`bazel query` + an aspect build), which is what makes cross-package navigation work in a rules_go workspace
//! without `go.mod` files. The script follows rules_go's documented wrapper (`bazel run
//! @<rules_go>//go/tools/gopackagesdriver`), with the plugin's tool tag.
//!
//! The script must be executable. The daemon writes it with mode [`DRIVER_MODE`]; the in-IDE engine cannot set file
//! modes, so the plugin runs [`CHMOD_PROGRAM`] (optional capability `process:chmod`) or shows [`chmod_hint`].

use gd_sync::model::GoDriver;
use toml_edit::{DocumentMut, Item, TableLike};

/// Project-relative path of the driver script (inside the aspect directory, `gd_sync::aspect::DIR_NAME`).
pub const DRIVER_REL: &str = ".bazelbsp/gopackagesdriver.sh";
/// `--tool_tag` of the driver's `bazel run`.
pub const DRIVER_TOOL_TAG: &str = "gleisdreieck:gopackagesdriver";
/// File mode of the script.
pub const DRIVER_MODE: u32 = 0o755;
/// The program the plugin runs to make the script executable (capability `process:chmod`: the host finds it on `PATH`
/// where the project is and pins it when granted). 0.1.5 declared `process:/bin/chmod`, an absolute POSIX path that
/// OpenIDEA 0.1.60 and older reject on Windows, so the package did not install there.
pub const CHMOD_PROGRAM: &str = "chmod";
/// `.gitignore` entry of the project settings once they carry the (absolute, per-machine) driver path.
pub const SETTINGS_GITIGNORE_ENTRY: &str = "/.openidea/settings.toml";
/// Persisted flag (engine `meta.onboarding`, daemon `RootMeta.onboarding`): the "Configure Go" notification was shown
/// for this project; it is not shown again (the command `go-configure` stays available).
pub const FLAG_PROMPTED: &str = "go-driver-prompted";
/// Title of the notification after a sync.
pub const PROMPT_TITLE: &str = "Go navigation needs the rules_go packages driver";
/// Body of the notification after a sync.
pub const PROMPT_BODY: &str = "gopls cannot resolve packages of a rules_go workspace on its own. \"Configure Go\" \
     writes .bazelbsp/gopackagesdriver.sh and sets GOPACKAGESDRIVER in .openidea/settings.toml; then reopen the \
     project.";
/// What to do after "Configure Go": the host reads `.openidea/settings.toml` only when a project opens.
pub const REOPEN_HINT: &str = "Reopen the project (close it and open it again) so that gopls starts with the driver: \
     the IDE reads .openidea/settings.toml only when a project opens.";

/// Absolute path of the driver script of a project root.
pub fn driver_path(project_root: &str) -> String {
    format!("{}/{DRIVER_REL}", project_root.trim_end_matches('/'))
}

/// `chmod` arguments (run with the project root as working directory).
pub fn chmod_args() -> Vec<String> {
    vec!["755".to_string(), DRIVER_REL.to_string()]
}

/// The one-line terminal command that makes the script executable.
pub fn chmod_hint(project_root: &str) -> String {
    format!("chmod 755 {}", sh_quote(&driver_path(project_root)))
}

/// A POSIX shell word for `s` (single quotes; `'` → `'\''`).
fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+:@%,=".contains(&b)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A program path as a shell word; `~/x` keeps the home expansion (`"$HOME"/x`).
fn program_word(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", sh_quote(rest)),
        None => sh_quote(p),
    }
}

/// File name of the global shim (`packaging/shim/gopackagesdriver`): what go/packages looks up on `PATH` when
/// `GOPACKAGESDRIVER` is unset.
pub const SHIM_NAME: &str = "gopackagesdriver";
/// The shim's marker line prefix (followed by its version).
pub const SHIM_MARKER: &str = "# gleisdreieck-gopackagesdriver-shim v";
/// The shim's text (installed byte-identical by install.sh, Homebrew and the daemon).
pub const SHIM_TEXT: &str = include_str!("../../../packaging/shim/gopackagesdriver");

/// Whether a program's text is a shim of ours (any version).
pub fn is_our_shim(text: &str) -> bool {
    text.lines().take(3).any(|l| l.starts_with(SHIM_MARKER))
}

/// `grep -E` pattern (shell-quoted) of Bazel errors that mean "interrupted, not failed": the driver retries once.
const RETRY_PATTERN: &str = "'exit status (255|37)|Server terminated abruptly|server crashed|was interrupted|Another command \
                             \\(pid=?[0-9]+\\) is running|Bazel server died|connect to the server'";

/// Project-relative path of the driver's log (bounded: rotated to `.1` above [`LOG_MAX_BYTES`]).
pub const LOG_REL: &str = ".bazelbsp/gopackagesdriver.log";
/// Project-relative path of the driver's last-run state ([`DriverState`]).
pub const STATE_REL: &str = ".bazelbsp/gopackagesdriver.state";
/// Project-relative path of the synced Go packages (one project-relative Bazel package per line), which gopls'
/// initial `./...` load is translated to ([`go_packages_text`]).
pub const PACKAGES_REL: &str = ".bazelbsp/go-packages";
/// Above this many packages the initial load asks for `builtin` only (files load lazily when opened).
pub const IWL_MAX_PACKAGES: usize = 3000;
/// Size above which the log is rotated.
pub const LOG_MAX_BYTES: u64 = 1 << 20;

/// The text of `.bazelbsp/gopackagesdriver.sh` (byte-stable). It reads the sync's Bazel flags from
/// `.bazelbsp/flags` ([`gd_sync::config::FLAGS_REL`]) each time it runs (docs/DESIGN-v4-lsp.md §2.4): the driver's
/// `bazel run`, its build and (starlark flags only: `bazel query` rejects build options) its query then use the
/// configuration of the sync, so build tags, cgo and `select()` match and Bazel keeps its analysis cache. The text
/// does not depend on the flags: a flag change rewrites `.bazelbsp/flags`, never this script. Plain bash 3.2
/// (macOS `/bin/bash`): no `mapfile`.
///
/// rules_go's driver exits 0 with an **empty** stdout on any error (so that go/packages does not fall back to
/// `go list`), which gopls shows only as "packages.Load error: unexpected end of JSON input". The script therefore
/// does not `exec` Bazel: it keeps the driver's stdout in a temp file, appends Bazel's and the driver's stderr to
/// [`LOG_REL`], records the run in [`STATE_REL`] (start, end, exit, the error), and on an empty answer exits 1 with
/// the driver's own error line on stderr, which gopls then shows. gopls' initial `./...` load is narrowed to the
/// project view's directories ([`GoDriver::dirs`]).
pub fn driver_script(d: &GoDriver) -> String {
    let repo = d.rules_go.trim().trim_start_matches('@');
    let repo = if repo.is_empty() { "rules_go" } else { repo };
    let mut s = String::from(
        "#!/usr/bin/env bash\n\
         # rules_go packages driver for gopls, generated by the Bazel plugin (gleisdreieck). gopls runs it through\n\
         # the global `gopackagesdriver` shim of gleisdreieck-daemon (found on PATH) or GOPACKAGESDRIVER. Bazel sync\n\
         # regenerates it when rules_go's repository name, bazel_binary or the project view's directories change, so\n\
         # edits are lost.\n\
         #\n\
         # Bazel runs with the flags of the last sync (.bazelbsp/flags, one per line, rewritten by every sync), so\n\
         # gopls sees the configuration of the sync (build tags, cgo, select()) and Bazel keeps its analysis cache.\n\
         # Every run is logged to .bazelbsp/gopackagesdriver.log; .bazelbsp/gopackagesdriver.state holds the last one.\n\
         #\n\
         # rules_go's driver reads these optional variables; set them in [languages.go.modules.env] (or in the\n\
         # environment the IDE starts with). A variable you set wins:\n\
         #   GOPACKAGESDRIVER_BAZEL              Bazel program of the driver's own query and build (default: bazel)\n\
         #   GOPACKAGESDRIVER_BAZEL_FLAGS        Bazel startup flags\n\
         #   GOPACKAGESDRIVER_BAZEL_QUERY_FLAGS  flags of its bazel query (default: the starlark flags of the sync)\n\
         #   GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS  flags of its bazel build (default: the flags of the sync)\n\
         #   GOTAGS                              build tags the driver filters files with (default: those of\n\
         #                                       --@rules_go//go/config:tags= / --define=gotags= in the flags)\n\
         root=\"$(cd \"$(dirname \"${BASH_SOURCE[0]}\")/..\" && pwd -P)\"\n\
         bsp=\"$root/.bazelbsp\"\n\
         log=\"$bsp/gopackagesdriver.log\"\n\
         state=\"$bsp/gopackagesdriver.state\"\n\
         tmp=\"$bsp/driver-tmp\"\n\
         mkdir -p \"$tmp\" 2>/dev/null\n\
         find \"$tmp\" -type f -mmin +60 -exec rm -f {} + 2>/dev/null\n\
         if [ -f \"$log\" ] && [ \"$(wc -c < \"$log\" 2>/dev/null || echo 0)\" -gt 1048576 ]; then mv -f \"$log\" \"$log.1\"; fi\n\
         start=\"$(date +%s)\"\n\
         req=\"$*\"\n\
         printf 'pid=%s\\nstart=%s\\nargs=%s\\nrunning=1\\n' \"$$\" \"$start\" \"$req\" > \"$state.$$\" && mv -f \"$state.$$\" \"$state\"\n\
         finish() { # exit-code error-text\n\
         \x20 printf 'pid=%s\\nstart=%s\\nend=%s\\nexit=%s\\nargs=%s\\nerror=%s\\n' \"$$\" \"$start\" \"$(date +%s)\" \"$1\" \"$req\" \"$2\" \\\n\
         \x20   > \"$state.$$\" && mv -f \"$state.$$\" \"$state\"\n\
         }\n\
         fail() { # message\n\
         \x20 printf '%s gleisdreieck: %s\\n' \"$(date '+%Y-%m-%d %H:%M:%S')\" \"$1\" >> \"$log\"\n\
         \x20 finish 1 \"$1\"\n\
         \x20 printf 'gleisdreieck gopackagesdriver: %s (log: %s)\\n' \"$1\" \"$log\" >&2\n\
         \x20 exit 1\n\
         }\n\
         flags=()\n\
         build_flags=\"\"\n\
         query_flags=\"\"\n\
         tags=\"\"\n\
         if [ -f \"$bsp/flags\" ]; then\n\
         \x20 while IFS= read -r f || [ -n \"$f\" ]; do\n\
         \x20   case \"$f\" in ''|'#'*) continue ;; esac\n\
         \x20   flags+=(\"$f\")\n\
         \x20   # rules_go splits these variables on white space: a flag that holds a space only goes to `bazel run`.\n\
         \x20   case \"$f\" in *[[:space:]]*) printf 'gleisdreieck: flag with a space not passed to the driver: %s\\n' \"$f\" >> \"$log\"; continue ;; esac\n\
         \x20   build_flags=\"$build_flags $f\"\n\
         \x20   case \"$f\" in --//*|--@*|--no//*|--no@*) query_flags=\"$query_flags $f\" ;; esac\n\
         \x20   case \"$f\" in --@*//go/config:tags=*|--define=gotags=*) tags=\"${f#*tags=}\" ;; esac\n\
         \x20 done < \"$bsp/flags\"\n\
         fi\n\
         [ -n \"${GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS+x}\" ] || export GOPACKAGESDRIVER_BAZEL_BUILD_FLAGS=\"${build_flags# }\"\n\
         [ -n \"${GOPACKAGESDRIVER_BAZEL_QUERY_FLAGS+x}\" ] || export GOPACKAGESDRIVER_BAZEL_QUERY_FLAGS=\"${query_flags# }\"\n\
         [ -n \"${GOTAGS+x}\" ] || [ -z \"$tags\" ] || export GOTAGS=\"$tags\"\n\
         # A query scope turns `./...` and `builtin` into import-path queries that match nothing (empty answer).\n\
         unset GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE\n",
    );
    match d.bazel.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
        // bazel_binary of the project view: also the driver's own Bazel unless the user chose another one.
        Some(b) => s.push_str(&format!("bazel={}\n", program_word(b))),
        None => s.push_str("bazel=\"$(command -v bazel || command -v bazelisk)\"\n"),
    }
    s.push_str(
        "[ -n \"$bazel\" ] && [ -x \"$bazel\" ] || fail \"bazel (or bazelisk) is not on the PATH of the language server: $PATH\"\n\
         export GOPACKAGESDRIVER_BAZEL=\"${GOPACKAGESDRIVER_BAZEL:-$bazel}\"\n",
    );
    let dirs: Vec<&str> = d.dirs.iter().map(|x| x.as_str()).filter(|x| !x.contains(['\'', '\n'])).collect();
    s.push_str("dirs=(");
    s.push_str(&dirs.iter().map(|x| format!("'{x}'")).collect::<Vec<_>>().join(" "));
    s.push_str(")\n");
    s.push_str(&format!("max_packages={IWL_MAX_PACKAGES}\n"));
    s.push_str(
        "# gopls' initial load (./... in the project root) asks for the Go packages of the last sync\n\
         # (.bazelbsp/go-packages, one project-relative Bazel package per line) instead of querying every package\n\
         # below the root, which fails as a whole on one broken package; above $max_packages packages it loads\n\
         # only builtin and gopls loads each file's package when the file is opened. Without the list: the project\n\
         # view's directories.\n\
         args=()\n\
         for a in \"$@\"; do\n\
         \x20 if [ \"$a\" != ./... ] || [ \"$(pwd -P)\" != \"$root\" ]; then\n\
         \x20   args+=(\"$a\")\n\
         \x20 elif [ -f \"$bsp/go-packages\" ]; then\n\
         \x20   if [ \"$(grep -c . \"$bsp/go-packages\")\" -gt \"$max_packages\" ]; then\n\
         \x20     args+=(builtin)\n\
         \x20   else\n\
         \x20     while IFS= read -r x || [ -n \"$x\" ]; do [ -n \"$x\" ] && args+=(\"$root/$x\"); done < \"$bsp/go-packages\"\n\
         \x20     [ ${#args[@]} -gt 0 ] || args+=(builtin)\n\
         \x20   fi\n\
         \x20 elif [ ${#dirs[@]} -gt 0 ]; then\n\
         \x20   for x in \"${dirs[@]}\"; do args+=(\"$root/$x/...\"); done\n\
         \x20 else\n\
         \x20   args+=(\"$a\")\n\
         \x20 fi\n\
         done\n\
         out=\"$tmp/out.$$\"\n\
         err=\"$tmp/err.$$\"\n\
         printf '=== %s pid %s: %s\\n' \"$(date '+%Y-%m-%d %H:%M:%S')\" \"$$\" \"$req\" >> \"$log\"\n",
    );
    // 0.2.1: one retry when Bazel was interrupted rather than failed (the user's gopls run: "bazel build failed: exit
    // status 255" while a sync or the self-check ran Bazel on the same output base; 255/37 or a server that
    // restarted or terminated). Bazel's own reason (its ERROR lines) goes to the log either way.
    s.push_str(&format!(
        "attempt=1\n\
         while :; do\n\
         \x20 \"$bazel\" run \"${{flags[@]}}\" --tool_tag={DRIVER_TOOL_TAG} -- @{repo}//go/tools/gopackagesdriver \"${{args[@]}}\" \
         > \"$out\" 2> \"$err\"\n\
         \x20 rc=$?\n\
         \x20 cat \"$err\" >> \"$log\"\n\
         \x20 if [ \"$attempt\" -eq 1 ] && ! {{ [ \"$rc\" -eq 0 ] && [ -s \"$out\" ]; }} && \\\n\
         \x20    {{ [ \"$rc\" -eq 255 ] || [ \"$rc\" -eq 37 ] || grep -qE {RETRY_PATTERN} \"$err\"; }}; then\n\
         \x20   printf '\\n=== exit %s: Bazel was interrupted (%s); retrying once\\n' \"$rc\" \\\n\
         \x20     \"$(grep -E {RETRY_PATTERN} \"$err\" | tail -n 1 | cut -c1-300)\" >> \"$log\"\n\
         \x20   attempt=2\n\
         \x20   sleep \"${{GLEISDREIECK_DRIVER_RETRY_S:-5}}\"\n\
         \x20   continue\n\
         \x20 fi\n\
         \x20 break\n\
         done\n"
    ));
    s.push_str(
        "printf '\\n=== exit %s, %s bytes, %ss\\n' \"$rc\" \"$(wc -c < \"$out\" | tr -d ' ')\" \"$(( $(date +%s) - start ))\" >> \"$log\"\n\
         if [ \"$rc\" -eq 0 ] && [ -s \"$out\" ]; then\n\
         \x20 cat \"$out\"\n\
         \x20 rm -f \"$out\" \"$err\"\n\
         \x20 finish 0 \"\"\n\
         \x20 exit 0\n\
         fi\n\
         msg=\"$(grep -E '^(error: |ERROR: )' \"$err\" | tail -n 3 | tr '\\n' ' ' | cut -c1-600)\"\n\
         [ -n \"$msg\" ] || msg=\"$(tail -n 3 \"$err\" | tr '\\n' ' ' | cut -c1-600)\"\n\
         rm -f \"$out\" \"$err\"\n\
         fail \"rules_go's packages driver returned no packages (exit $rc): ${msg:-no output}\"\n",
    );
    s
}

/// The text of [`PACKAGES_REL`]: the main-repository Bazel packages of `labels` (synced `go_*` targets) below the
/// project root (`prefix` = `""` or `"sub/"`), relative to it, sorted; the root package itself is left out (rules_go
/// cannot express it as a pattern). Byte-stable.
pub fn go_packages_text<'a>(labels: impl IntoIterator<Item = &'a str>, prefix: &str) -> String {
    let prefix = prefix.trim_matches('/');
    let mut pkgs: Vec<String> = Vec::new();
    for l in labels {
        let Some(rest) = l.strip_prefix("@@//").or_else(|| l.strip_prefix("@//")).or_else(|| l.strip_prefix("//"))
        else {
            continue;
        };
        let pkg = rest.split(':').next().unwrap_or("").trim_matches('/');
        let rel = if prefix.is_empty() {
            pkg
        } else if let Some(r) = pkg.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')) {
            r
        } else {
            continue;
        };
        if rel.is_empty() || rel.contains(['\n', '\'']) {
            continue;
        }
        pkgs.push(rel.to_string());
    }
    pkgs.sort();
    pkgs.dedup();
    let mut out = pkgs.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// The last run of the driver script ([`STATE_REL`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverState {
    /// Process id of the script (a run is in progress while it lives and `running`).
    pub pid: u32,
    /// Start (epoch seconds).
    pub start: u64,
    /// End (epoch seconds); `None` while running or when the run was killed.
    pub end: Option<u64>,
    /// Exit code of the script.
    pub exit: Option<i32>,
    /// The request's patterns.
    pub args: String,
    /// The error gopls was given (empty after a successful run).
    pub error: String,
}

impl DriverState {
    /// Parses the state file; `None` when it has no start.
    pub fn parse(text: &str) -> Option<DriverState> {
        let mut s = DriverState::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "pid" => s.pid = v.trim().parse().unwrap_or(0),
                "start" => s.start = v.trim().parse().ok()?,
                "end" => s.end = v.trim().parse().ok(),
                "exit" => s.exit = v.trim().parse().ok(),
                "args" => s.args = v.to_string(),
                "error" => s.error = v.to_string(),
                _ => {}
            }
        }
        (s.start > 0).then_some(s)
    }

    /// Whether the last run failed (gopls got an error).
    pub fn failed(&self) -> bool {
        self.exit.is_some_and(|e| e != 0)
    }

    /// Duration in seconds of a finished run.
    pub fn duration(&self) -> Option<u64> {
        self.end.map(|e| e.saturating_sub(self.start))
    }
}

/// The value at a dotted path of a TOML document (tables and inline tables).
fn lookup<'a>(doc: &'a DocumentMut, path: &[&str]) -> Option<&'a Item> {
    let (last, tables) = path.split_last()?;
    let mut cur: &dyn TableLike = doc.as_table();
    for seg in tables {
        cur = cur.get(seg)?.as_table_like()?;
    }
    cur.get(last)
}

/// The non-blank string at `path`.
fn string_at(doc: &DocumentMut, path: &[&str]) -> Option<String> {
    lookup(doc, path).and_then(Item::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
}

/// The `GOPACKAGESDRIVER` a parsed settings document configures: `[languages.go.modules.env]` (gopls `build.env`),
/// else `[languageServers.gopls.env]` (the process environment). Blank values do not count (the host drops them).
pub(crate) fn configured_in(doc: &DocumentMut) -> Option<String> {
    string_at(doc, &["languages", "go", "modules", "env", "GOPACKAGESDRIVER"])
        .or_else(|| string_at(doc, &["languageServers", "gopls", "env", "GOPACKAGESDRIVER"]))
}

/// The `GOPACKAGESDRIVER` that `.openidea/settings.toml` (`settings`) configures; `None` when the file is absent,
/// unparsable or does not set it.
pub fn configured_driver(settings: Option<&str>) -> Option<String> {
    let doc: DocumentMut = settings?.parse().ok()?;
    configured_in(&doc)
}

/// The `GOROOT` the user set themselves (`[languages.go.modules.env]` or `[languageServers.gopls.env]`): any value
/// outside a Bazel output base. A Bazel Go SDK path (`…/external/…`) is what a sync writes, so it may be updated.
pub(crate) fn users_goroot(doc: &DocumentMut) -> Option<String> {
    string_at(doc, &["languages", "go", "modules", "env", "GOROOT"])
        .or_else(|| string_at(doc, &["languageServers", "gopls", "env", "GOROOT"]))
        .filter(|v| !v.contains("/external/"))
}

/// Whether a `GOPACKAGESDRIVER` value is this plugin's script (of any project root).
pub fn is_our_driver(value: &str) -> bool {
    value.trim().ends_with(&format!("/{DRIVER_REL}"))
}

/// Whether `.gitignore` should list [`SETTINGS_GITIGNORE_ENTRY`]: the settings carry our driver's absolute path,
/// which is specific to this machine (a tracked file stays tracked; git ignores untracked files only).
pub fn settings_need_gitignore(settings: Option<&str>) -> bool {
    configured_driver(settings).is_some_and(|v| is_our_driver(&v))
}

/// What a sync does about Go (the notification state machine; inputs read after the sync).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoSetup {
    /// The workspace does not use Go.
    NoGo,
    /// `GOPACKAGESDRIVER` is set (ours or the user's own driver): nothing to ask.
    Configured,
    /// The notification was shown before (persisted [`FLAG_PROMPTED`]) and closed or ignored: never again; the
    /// command `go-configure` stays available.
    Dismissed,
    /// Show the notification once now and persist [`FLAG_PROMPTED`].
    Prompt,
}

/// The [`GoSetup`] after a sync: `go` = the model has a [`GoDriver`], `configured` = [`configured_driver`],
/// `prompted` = [`FLAG_PROMPTED`].
pub fn go_setup(go: bool, configured: Option<&str>, prompted: bool) -> GoSetup {
    if !go {
        GoSetup::NoGo
    } else if configured.is_some_and(|v| !v.trim().is_empty()) {
        GoSetup::Configured
    } else if prompted {
        GoSetup::Dismissed
    } else {
        GoSetup::Prompt
    }
}

/// The script text a sync writes, if any: when the workspace uses Go and the script exists with other content
/// (rules_go's repository name or `bazel_binary` changed), or is missing while the settings point at our script
/// (e.g. `.bazelbsp/` was deleted). A script the user never configured is not created by a sync.
pub fn script_update(d: Option<&GoDriver>, configured: Option<&str>, current: Option<&str>) -> Option<String> {
    let d = d?;
    let text = driver_script(d);
    match current {
        Some(c) if c == text => None,
        Some(_) => Some(text),
        None if configured.is_some_and(is_our_driver) => Some(text),
        None => None,
    }
}
