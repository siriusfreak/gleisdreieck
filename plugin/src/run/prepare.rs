//! The `run.prepare` command (`runConfigTypes.prepareCommand`; JVM debug via `gd_runtest::argv::debug_patch`; 13b).
//!
//! The IDE calls it before every user-initiated Run/Debug of a configuration of type `bazel` and of dynamic `bz-*`
//! configurations (`matchConfigPrefix`), with the `runConfigSnapshot` JSON (`{id, typeId, command, args, params,
//! projectRoot, mode: "run"|"debug", …}`, verify-run-test-ui §3). It is the single source of truth for argv (§4.4.2):
//! - saved `bazel` configurations: `args` from `params` through `gd_runtest::argv::args`, plus `isTest`;
//! - dynamic `bz-*` configurations in run mode: empty reply (no change, [U-18]);
//! - debug: JVM targets only — `debug_patch` (tests: no `--java_debug`, `--test_output=streamed`, …; binaries:
//!   `-- --wrapper_script_flag=--debug=<p>`) and `javaDebug {port, timeoutMs: 60000}`; anything else is refused with
//!   "Debugging <lang> Bazel targets is not supported yet" (B13).

use crate::state::Gleisdreieck;
use gd_index::Lang;
use gd_runtest::argv::{self, Debug, Mode, Request};
use openidea_plugin::{Error, Invocation, NotificationLevel, host};
use serde_json::{Value, json};

/// JDWP attach timeout handed to the IDE (the host accepts 1 000–60 000 ms).
pub const DEBUG_TIMEOUT_MS: u32 = 60_000;

/// `arg == None` → info message (§3.8).
pub fn prepare(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let Some(arg) = arg.filter(|a| !a.trim().is_empty()) else {
        host::notify(
            NotificationLevel::Info,
            "Bazel: Prepare Launch",
            "This command is run by the IDE before a Bazel run configuration starts; there is nothing to do here.",
        );
        return Ok(None);
    };
    let snap: Value = serde_json::from_str(arg).map_err(|e| Error::Invalid(format!("run.prepare: {e}")))?;
    let root = snap
        .get("projectRoot")
        .and_then(Value::as_str)
        .map(super::norm_root)
        .or_else(|| super::ctx_root(ctx))
        .ok_or_else(|| Error::Invalid("run.prepare: no project".into()))?;
    let id = snap.get("id").and_then(Value::as_str).unwrap_or("");
    let debug = snap.get("mode").and_then(Value::as_str) == Some("debug");
    let short = super::short_config_id(id);
    // The host sends `typeId` = the declared type ("bazel") for saved **and** prefix-matched dynamic configurations
    // (OI/src/features/plugins/views/runConfigForm.tsx:368); `kind` tells them apart: `"plugin"` for exported
    // configurations, `plugin:<id>:bazel` for saved ones (whose short ids are `bazel:<uuid8>`, never `bz-…`).
    let kind = snap.get("kind").and_then(Value::as_str).unwrap_or("");
    let dynamic = kind == "plugin" || (kind.is_empty() && short.starts_with(gd_runtest::ids::PREFIX));
    if dynamic {
        if !debug {
            return Ok(None);
        }
        let args = strings(snap.get("args"));
        let port = super::settings(p, &root).java_debug_port;
        let patched = debug_args(p, &root, &args, port).map_err(Error::Failed)?;
        return Ok(Some(json!({"args": patched, "javaDebug": java_debug(port)}).to_string()));
    }
    let params = snap.get("params").cloned().unwrap_or(Value::Null);
    let param = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let req = request_from_params(p, &root, &|k| param(k)).map_err(Error::Failed)?;
    let mut args = argv::args(&req, &super::common(p, &root, true));
    let mut reply = serde_json::Map::new();
    reply.insert("isTest".into(), json!(req.mode == Mode::Test));
    if let Ok(program) = super::program_for(p, &root)
        && snap.get("command").and_then(Value::as_str) != Some(program)
    {
        reply.insert("command".into(), json!(program));
    }
    if debug {
        let port = param("debugPort").trim().parse::<u16>().ok().filter(|p| *p > 0);
        let port = port.unwrap_or_else(|| super::settings(p, &root).java_debug_port);
        args = debug_args(p, &root, &args, port).map_err(Error::Failed)?;
        reply.insert("javaDebug".into(), java_debug(port));
    }
    let env = argv::process_env(&req);
    if !env.is_empty() {
        reply.insert("env".into(), Value::Object(env.into_iter().map(|(k, v)| (k, Value::String(v))).collect()));
    }
    reply.insert("args".into(), json!(args));
    Ok(Some(Value::Object(reply).to_string()))
}

fn java_debug(port: u16) -> Value {
    json!({"port": port, "timeoutMs": DEBUG_TIMEOUT_MS})
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The `gd_runtest::argv::Request` of a saved `bazel` configuration's `params` (`mode`, `targets`, `bazelFlags`,
/// `programArgs`, `testFilter`, `env` as `KEY=VALUE` lines).
pub fn request_from_params(p: &Gleisdreieck, root: &str, param: &dyn Fn(&str) -> String) -> Result<Request, String> {
    let mode_text = param("mode");
    let mode = if mode_text.trim().is_empty() {
        Mode::Test
    } else {
        Mode::parse(&mode_text).ok_or_else(|| format!("unknown mode '{mode_text}' (build, test or run)"))?
    };
    let labels = argv::parse_target_list(&param("targets"));
    if labels.is_empty() {
        return Err("no Bazel targets: enter one or more labels, e.g. //app:main".into());
    }
    let words = |k: &str| gd_core::split_shell_words(&param(k)).map_err(|e| format!("{k}: {e}"));
    let mut req = Request::new(mode, labels);
    req.bazel_flags = words("bazelFlags")?;
    req.program_args = words("programArgs")?;
    let filter = param("testFilter");
    if !filter.trim().is_empty() {
        req.filter.test_filter = Some(filter.trim().to_string());
    }
    req.env = parse_env(&param("env"))?;
    let s = super::settings(p, root);
    req.test_output = argv::TestOutput::parse(&s.test_output).unwrap_or_default();
    req.version = super::bazel_version(p, root);
    if mode == Mode::Test
        && let [label] = req.labels.as_slice()
        && let Some(lang) = super::target(p, root, label).and_then(|t| t.langs.first().copied())
    {
        req.filter.test_env = gd_runtest::filter::lang_env(lang);
    }
    Ok(req)
}

/// `KEY=VALUE` lines (blank lines and `#` comments skipped).
pub fn parse_env(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (k, v) = line.split_once('=').ok_or_else(|| format!("env: '{line}' is not KEY=VALUE"))?;
        let k = k.trim();
        if k.is_empty() || k.contains(char::is_whitespace) {
            return Err(format!("env: invalid variable name '{k}'"));
        }
        out.push((k.to_string(), v.to_string()));
    }
    Ok(out)
}

/// Labels of an argv `[cmd, labels…, flags…]` (stops at the first flag or `--`).
pub fn labels_of_args(args: &[String]) -> Vec<String> {
    args.iter().skip(1).take_while(|a| !a.starts_with('-')).cloned().collect()
}

/// The JVM debug argv (§4.4.2), or the reason why the targets cannot be debugged.
pub fn debug_args(p: &Gleisdreieck, root: &str, args: &[String], port: u16) -> Result<Vec<String>, String> {
    let mode = args.first().and_then(|c| Mode::parse(c));
    let labels = labels_of_args(args);
    if labels.is_empty() {
        return Err("Debug needs at least one Bazel target".into());
    }
    for label in &labels {
        match jvm_or_lang(p, root, label) {
            Ok(()) => {}
            Err(Some(lang)) => return Err(format!("Debugging {lang} Bazel targets is not supported yet")),
            Err(None) => {
                return Err(format!(
                    "Cannot tell the language of {label}; sync the project (Bazel: Sync Project) and try again"
                ));
            }
        }
    }
    let d = match mode {
        Some(Mode::Test) => Debug::JavaTest { port },
        Some(Mode::Run) => Debug::JavaBinary { port },
        _ => return Err("Debug works for Bazel test and run configurations only".into()),
    };
    Ok(argv::debug_patch(args, &d))
}

/// `Ok` for JVM targets; `Err(Some(language name))` for others; `Err(None)` when the index does not know it.
fn jvm_or_lang(p: &Gleisdreieck, root: &str, label: &str) -> Result<(), Option<&'static str>> {
    let t = super::target(p, root, label).ok_or(None)?;
    let is_jvm = |l: &Lang| matches!(l, Lang::Java | Lang::Kotlin | Lang::Scala);
    if t.langs.iter().any(is_jvm) || ["java_", "kt_", "scala_"].iter().any(|k| t.kind.starts_with(k)) {
        return Ok(());
    }
    Err(Some(match t.langs.first() {
        Some(Lang::Python) => "Python",
        Some(Lang::Go) => "Go",
        Some(Lang::Cc) => "C/C++",
        Some(Lang::Shell) => "shell",
        Some(Lang::Proto) => "protobuf",
        _ => "these",
    }))
}

#[cfg(test)]
mod tests;
