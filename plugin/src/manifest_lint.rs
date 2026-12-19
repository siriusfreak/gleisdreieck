//! Manifest and package checks (docs/DESIGN.md §6.3; 13c). `openidea-plugin check` is not available, and one invalid
//! contribution makes the host reject the whole package (`OI/crates/ide-extension/src/registry.rs:265-268`), so this
//! test re-checks what the host validates plus the package's own invariants:
//!
//! - ids (`[a-z0-9][a-z0-9._-]{0,63}`), ≤ 3 known categories, activation events, capability reasons;
//! - every referenced file exists (languages, icons ≤ 64 KiB without scripts, web page, MCP schemas, templates, the
//!   skill with `name: bazel`, the settings schema) and every package file of §3.11 is there;
//! - menus, keymaps and every command the code references (notifications, status menus, gutters, search results,
//!   console links, engine actions) are declared; keymaps pass a verbatim port of `validate_binding`
//!   (`OI/crates/ide-host/src/plugins/ui_points.rs:397-421`); `when` clauses parse (port of
//!   `OI/crates/ide-extension/src/when.rs`) and use only known context keys;
//! - `plugin/LICENSE` / `plugin/NOTICE` are byte-identical to the root copies;
//! - provider kinds ⊆ [`crate::EXPORTED_KINDS`]; language TOMLs use only `LanguageConfig` keys; only Starlark has a `ui-mode` (Python, issue #2);
//! - the settings schema has exactly the §3.9 keys with the `gd_engine::Settings::default()` values.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use toml::Value;

fn plugin_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_dir() -> PathBuf {
    plugin_dir().parent().map(Path::to_path_buf).unwrap_or_default()
}

fn manifest() -> Value {
    let text = std::fs::read_to_string(plugin_dir().join("plugin.toml")).unwrap();
    toml::from_str(&text).unwrap()
}

/// `[[contributes.<point>]]` entries.
fn decls(m: &Value, point: &str) -> Vec<Value> {
    match m.get("contributes").and_then(|c| c.get(point)) {
        Some(Value::Array(a)) => a.clone(),
        Some(t @ Value::Table(_)) => vec![t.clone()],
        _ => Vec::new(),
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_else(|| panic!("missing string `{key}` in {v:?}"))
}

fn is_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
}

fn declared_commands(m: &Value) -> BTreeSet<String> {
    decls(m, "commands").iter().map(|c| str_of(c, "id").to_string()).collect()
}

fn file(rel: &str) -> PathBuf {
    let p = plugin_dir().join(rel);
    assert!(p.is_file(), "referenced file missing: plugin/{rel}");
    p
}

// ---------------------------------------------------------------- ports of host validators

const MODIFIERS: [&str; 4] = ["Meta", "Ctrl", "Alt", "Shift"];
const NAMED_KEYS: [&str; 24] = [
    "Enter",
    "Escape",
    "Tab",
    "Space",
    "Backspace",
    "Delete",
    "Insert",
    "Home",
    "End",
    "PageUp",
    "PageDown",
    "Up",
    "Down",
    "Left",
    "Right",
    "Minus",
    "Equal",
    "Comma",
    "Period",
    "Slash",
    "Semicolon",
    "Quote",
    "Backslash",
    "Backquote",
];

/// Verbatim port of `validate_binding` (`OI/crates/ide-host/src/plugins/ui_points.rs:397-421`).
fn validate_binding(binding: &str) -> Result<(), String> {
    let strokes: Vec<&str> = binding.split(' ').collect();
    if strokes.is_empty() || strokes.len() > 2 {
        return Err(format!("{binding:?}: one stroke, or two for a chord"));
    }
    for stroke in strokes {
        let parts: Vec<&str> = stroke.split('+').collect();
        let (key, mods) = parts.split_last().ok_or_else(|| format!("{binding:?}: empty stroke"))?;
        let mut seen = BTreeSet::new();
        for m in mods {
            if !MODIFIERS.contains(m) || !seen.insert(*m) {
                return Err(format!("{binding:?}: unknown or repeated modifier {m:?}"));
            }
        }
        let function = key.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=24).contains(&n));
        let plain = key.len() == 1 && key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        if !(function || plain || NAMED_KEYS.contains(key)) {
            return Err(format!("{binding:?}: unknown key {key:?}"));
        }
        if !function && seen.iter().all(|m| *m == "Shift") {
            return Err(format!("{binding:?}: needs Ctrl, Alt or Meta (plain keys are for typing)"));
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Tok {
    Id(String),
    Str,
    Op(&'static str),
}

/// Port of the `when` tokenizer (`OI/crates/ide-extension/src/when.rs`, `OI/src/platform/context.ts:34-64`).
fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let two: String = chars[i..chars.len().min(i + 2)].iter().collect();
        if c.is_whitespace() {
            i += 1;
        } else if let Some(op) = ["&&", "||", "==", "!="].into_iter().find(|op| two == *op) {
            out.push(Tok::Op(op));
            i += 2;
        } else if let Some(op) = ["!", "(", ")"].into_iter().find(|op| op.starts_with(c)) {
            out.push(Tok::Op(op));
            i += 1;
        } else if c == '\'' || c == '"' {
            let end = chars[i + 1..].iter().position(|x| *x == c).ok_or(format!("unterminated string: {src}"))?;
            out.push(Tok::Str);
            i += end + 2;
        } else {
            let len = chars[i..]
                .iter()
                .position(|ch| !(ch.is_alphanumeric() || matches!(ch, '_' | '.' | '-' | ':' | '/')))
                .unwrap_or(chars.len() - i);
            if len == 0 {
                return Err(format!("unexpected '{c}' in when clause: {src}"));
            }
            out.push(Tok::Id(chars[i..i + len].iter().collect()));
            i += len;
        }
    }
    Ok(out)
}

/// Parses a `when` clause (`or := and ("||" and)*; and := unary ("&&" unary)*; unary := "!" unary | "(" or ")" |
/// key (("=="|"!=") value)?`) and returns the context keys it reads.
fn when_keys(src: &str) -> Result<Vec<String>, String> {
    fn unary(t: &[Tok], p: &mut usize, keys: &mut Vec<String>) -> Result<(), String> {
        match t.get(*p) {
            Some(Tok::Op("!")) => {
                *p += 1;
                unary(t, p, keys)
            }
            Some(Tok::Op("(")) => {
                *p += 1;
                or(t, p, keys)?;
                if t.get(*p) != Some(&Tok::Op(")")) {
                    return Err("missing ')'".into());
                }
                *p += 1;
                Ok(())
            }
            Some(Tok::Id(k)) => {
                keys.push(k.clone());
                *p += 1;
                if matches!(t.get(*p), Some(Tok::Op("==" | "!="))) {
                    *p += 1;
                    match t.get(*p) {
                        Some(Tok::Id(_) | Tok::Str) => *p += 1,
                        _ => return Err("expected a value".into()),
                    }
                }
                Ok(())
            }
            other => Err(format!("expected a key, found {other:?}")),
        }
    }
    fn and(t: &[Tok], p: &mut usize, keys: &mut Vec<String>) -> Result<(), String> {
        unary(t, p, keys)?;
        while t.get(*p) == Some(&Tok::Op("&&")) {
            *p += 1;
            unary(t, p, keys)?;
        }
        Ok(())
    }
    fn or(t: &[Tok], p: &mut usize, keys: &mut Vec<String>) -> Result<(), String> {
        and(t, p, keys)?;
        while t.get(*p) == Some(&Tok::Op("||")) {
            *p += 1;
            and(t, p, keys)?;
        }
        Ok(())
    }
    if src.len() > 512 {
        return Err("when clause longer than 512 bytes".into());
    }
    let toks = tokenize(src)?;
    let mut keys = Vec::new();
    if toks.is_empty() {
        return Ok(keys);
    }
    let mut p = 0;
    or(&toks, &mut p, &mut keys)?;
    if p != toks.len() {
        return Err(format!("unexpected token in when clause: {src}"));
    }
    Ok(keys)
}

/// Context keys the client sets for menus and views (`OI/src/features/plugins/uiPoints.tsx:177-196, 244`) and the
/// `workspaceContains:` family (`OI/src/features/plugins/workspaceContains.ts`).
fn known_when_key(menu: &str, key: &str) -> bool {
    const RESOURCE: [&str; 6] = [
        "resourcePath",
        "resourceFilename",
        "resourceExtname",
        "resourceDir",
        "resourceIsDir",
        "resourceSelectionCount",
    ];
    match menu {
        "projectView.context" | "editorTab.context" => {
            RESOURCE.contains(&key) || matches!(key, "projectViewId" | "projectViewNodeKind")
        }
        "viewItem.context" => matches!(key, "viewItem" | "viewItemKind"),
        _ => key.starts_with("workspaceContains:") && key.len() > "workspaceContains:".len(),
    }
}

// ---------------------------------------------------------------- command references in the code

/// The `n`-th (0-based) top-level argument of the call starting right after `open` (the `(`), if it is a plain
/// string literal.
fn literal_arg(text: &str, n: usize) -> Option<String> {
    let mut depth = 0i32;
    let mut arg = 0usize;
    let mut cur = String::new();
    let mut in_str = false;
    let mut prev = ' ';
    for c in text.chars() {
        if in_str {
            cur.push(c);
            if c == '"' && prev != '\\' {
                in_str = false;
            }
            prev = c;
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                cur.push(c);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' if depth == 0 => break,
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                if arg == n {
                    break;
                }
                arg += 1;
                cur.clear();
            }
            _ => cur.push(c),
        }
        prev = c;
    }
    if arg != n {
        return None;
    }
    let t = cur.trim();
    let t = t.strip_suffix(".to_string()").or_else(|| t.strip_suffix(".into()")).unwrap_or(t);
    let inner = t.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.contains('"') && !inner.contains('{')).then(|| inner.to_string())
}

/// Command ids referenced by literal in `text`: notification actions, status-menu entries, search results, gutter
/// and console-link commands, `commands::route` calls and engine `UiAction`s.
fn referenced_commands(text: &str) -> Vec<String> {
    const CALLS: [(&str, usize); 5] = [
        ("UiAction::new(", 1),
        ("StatusMenuEntry::action(", 1),
        ("NotificationAction::new(", 1),
        ("ConsoleLinkRule::new(", 1),
        ("commands::route(", 1),
    ];
    let mut out = Vec::new();
    for (call, n) in CALLS {
        for after in text.split(call).skip(1) {
            if let Some(cmd) = literal_arg(after, n) {
                out.push(cmd);
            }
        }
    }
    for field in ["command: \"", "SearchTarget::Command { id: \""] {
        for after in text.split(field).skip(1) {
            if let Some((cmd, _)) = after.split_once('"') {
                out.push(cmd.to_string());
            }
        }
    }
    out
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if p.is_dir() {
            if name != "tests" {
                rust_sources(&p, out);
            }
        } else if name.ends_with(".rs")
            && !name.ends_with("tests.rs")
            && !matches!(name.as_str(), "testutil.rs" | "testkit.rs" | "fake.rs" | "manifest_lint.rs")
        {
            out.push(p);
        }
    }
}

// ---------------------------------------------------------------- the checks

#[test]
fn package_identity_ids_categories_and_activation() {
    let m = manifest();
    assert_eq!(str_of(&m, "id"), crate::run::PLUGIN_ID);
    assert!(is_id(str_of(&m, "id")));
    assert_eq!(str_of(&m, "name"), "Bazel (gleisdreieck)");
    assert_eq!(str_of(&m, "license"), "Apache-2.0");
    assert_eq!(m["engines"]["openidea"].as_str(), Some("^1.24"));
    assert_eq!(str_of(&m, "wasm"), "dist/plugin.wasm");
    assert_eq!(str_of(&m, "version"), env!("CARGO_PKG_VERSION"), "manifest and crate versions agree (tool tag)");
    let cats = m["categories"].as_array().unwrap();
    assert!(!cats.is_empty() && cats.len() <= 3);
    const CATEGORIES: [&str; 9] =
        ["languages", "themes", "icon-themes", "linters", "vcs", "ai", "frameworks", "tools", "other"];
    for c in cats {
        assert!(CATEGORIES.contains(&c.as_str().unwrap()), "{c}");
    }
    let views: BTreeSet<String> = decls(&m, "views").iter().map(|v| str_of(v, "id").to_string()).collect();
    let languages: BTreeSet<String> = decls(&m, "languages")
        .iter()
        .map(|l| {
            let t: Value = toml::from_str(&std::fs::read_to_string(file(str_of(l, "path"))).unwrap()).unwrap();
            str_of(&t, "id").to_string()
        })
        .collect();
    let commands = declared_commands(&m);
    let mut seen = BTreeSet::new();
    for a in m["activation"].as_array().unwrap() {
        let a = a.as_str().unwrap();
        assert!(seen.insert(a), "duplicate activation event {a}");
        match a.split_once(':') {
            None => assert_eq!(a, "on-startup-finished"),
            Some(("on-view", v)) => assert!(views.contains(v), "{a}"),
            Some(("on-language", l)) => assert!(languages.contains(l), "{a}"),
            Some(("on-command", c)) => assert!(commands.contains(c), "{a}"),
            _ => panic!("unexpected activation event {a}"),
        }
    }
    for point in ["commands", "views", "runConfigTypes", "searchCategories", "markerIcons", "fileTemplates"] {
        let mut ids = BTreeSet::new();
        for d in decls(&m, point) {
            let id = str_of(&d, "id");
            assert!(is_id(id), "{point}: invalid id {id:?}");
            assert!(ids.insert(id.to_string()), "{point}: duplicate id {id}");
        }
    }
}

#[test]
fn capabilities_and_reasons() {
    let m = manifest();
    let caps = &m["capabilities"];
    let required: Vec<&str> = caps["required"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let optional: Vec<&str> = caps["optional"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(required, ["project.read", "events", "storage"]);
    for cap in ["process:bazel", "process:bazelisk", "process:buildifier", "project.write", "run.output", "lsp:jdtls"] {
        assert!(optional.contains(&cap), "{cap}");
    }
    let reasons = caps["reasons"].as_table().unwrap();
    for (cap, reason) in reasons {
        assert!(optional.contains(&cap.as_str()) || required.contains(&cap.as_str()), "reason for undeclared {cap}");
        let r = reason.as_str().unwrap();
        assert!(!r.trim().is_empty() && r.chars().count() <= 500, "{cap}");
    }
    for cap in &optional {
        assert!(reasons.contains_key(*cap), "optional capability {cap} needs a reason");
    }
}

/// The OS whose rules validate the manifest. In a remote (WSL, SSH) project the desktop validates the package on its
/// own OS first, then `openidea-server` validates it again where the plugin runs, so every OS must accept it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Os {
    Unix,
    Windows,
}

/// `std::path::Path::is_absolute` with `os`' semantics: `/x` on Unix; `C:\x`, `C:/x` or `\\server\share` on Windows
/// (`/x` has a root but no prefix there, so it is NOT absolute).
fn is_absolute_on(os: Os, path: &str) -> bool {
    let b = path.as_bytes();
    match os {
        Os::Unix => path.starts_with('/'),
        Os::Windows => {
            (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
                || path.starts_with(r"\\")
        }
    }
}

/// A replica of `Capability::from_str` (`OI/crates/ide-extension/src/capability.rs`) for the kinds of value
/// capabilities this plugin declares, with `os`' path rules. `any_platform` is OpenIDEA 0.1.61+ (an absolute path of
/// any OS parses everywhere, `is_absolute_on_any_platform`); 0.1.58–0.1.60 use the validating OS' own
/// `Path::is_absolute`, so `fs.read:/private/var/tmp` and `process:/bin/chmod` made the whole package invalid on
/// Windows (issue #4: `capabilities.reasons: "fs.read:/private/var/tmp": use an absolute path (or ~/…)`).
fn parse_capability(os: Os, any_platform: bool, s: &str) -> Result<(), String> {
    let abs = |p: &str| {
        if any_platform { is_absolute_on(Os::Unix, p) || is_absolute_on(Os::Windows, p) } else { is_absolute_on(os, p) }
    };
    let Some((kind, arg)) = s.trim().split_once(':') else {
        // `project.structure` exists since API 1.24 (OpenIDEA 0.1.61), the minimum host of 0.2.0.
        const PLAIN: [&str; 10] = [
            "project.structure",
            "project.read",
            "project.write",
            "editor.read",
            "events",
            "storage",
            "clipboard",
            "run.output",
            "code.semantics",
            "build.read",
        ];
        return if PLAIN.contains(&s) { Ok(()) } else { Err(format!("unknown capability {s:?}")) };
    };
    let arg = arg.trim();
    if arg.is_empty() {
        return Err(format!("capability {s:?} needs a value after ':'"));
    }
    match kind {
        "process" if arg.contains(['/', '\\']) && !abs(arg) => {
            Err(format!("{s:?}: use a program name or an absolute path"))
        }
        "process" => Ok(()),
        "fs.read" | "fs.write" if !abs(arg) && !arg.starts_with('~') => {
            Err(format!("{s:?}: use an absolute path (or ~/…)"))
        }
        "fs.read" | "fs.write" => Ok(()),
        "lsp" if arg.len() > 128 || arg.chars().any(|c| c.is_whitespace() || c.is_control() || c == ':') => {
            Err(format!("{s:?}: use the server's name in its language definition"))
        }
        "lsp" => Ok(()),
        // `validate_ipc_name`: the same string rules on every OS.
        "ipc" => {
            let pipe = arg.starts_with(r"\\.\pipe\");
            let unix = arg.starts_with('/')
                || arg.starts_with("~/")
                || arg.starts_with("$TMPDIR/")
                || arg.starts_with("$XDG_RUNTIME_DIR/");
            let parts: Vec<&str> =
                arg.strip_prefix(r"\\.\pipe\").unwrap_or(arg).split(if pipe { '\\' } else { '/' }).collect();
            let bad = !(pipe || unix)
                || arg.contains(['\0', '?'])
                || parts.last().is_none_or(|p| p.is_empty())
                || parts.iter().any(|p| matches!(*p, "." | ".."))
                || parts[..parts.len().saturating_sub(1)].iter().any(|p| p.contains('*'));
            if bad { Err(format!("{s:?}: invalid socket path")) } else { Ok(()) }
        }
        _ => Err(format!("capability kind {kind:?} is not covered by this replica")),
    }
}

/// Issue #4: the same package must install on Windows, macOS and Linux. OpenIDEA 0.1.58–0.1.60 validate a path with
/// the validating OS' own `Path::is_absolute` (`/private/var/tmp` is not absolute on Windows, which rejected 0.1.5);
/// 0.1.61 (API 1.24, `is_absolute_on_any_platform`) accepts an absolute path of any OS everywhere. 0.2.0 requires API
/// 1.24, so only 0.1.61's rules apply, and the macOS output base grant `fs.read:/private/var/tmp` is back (it grants
/// nothing on Windows or Linux). The host parses `[capabilities.reasons]` keys first, then `required` and
/// `optional`; one invalid entry rejects the package.
#[test]
fn every_capability_parses_on_every_os_and_host_version() {
    let m = manifest();
    // Only hosts with 0.1.61's path rules install this package: `^1.24` (OpenIDEA 0.1.61 = API 1.24).
    let engines = m["engines"]["openidea"].as_str().unwrap();
    let (major, minor) = engines.strip_prefix('^').and_then(|v| v.split_once('.')).unwrap();
    assert!(
        major == "1" && minor.parse::<u32>().unwrap() >= 24,
        "engines.openidea = {engines:?} allows a host < 0.1.61"
    );
    let caps = &m["capabilities"];
    let mut all: Vec<String> = caps["reasons"].as_table().unwrap().keys().cloned().collect();
    for list in ["required", "optional"] {
        all.extend(caps[list].as_array().unwrap().iter().filter_map(Value::as_str).map(str::to_string));
    }
    for os in [Os::Unix, Os::Windows] {
        for cap in &all {
            if let Err(e) = parse_capability(os, true, cap) {
                panic!("{os:?} (OpenIDEA 0.1.61 rules) rejects the manifest: {e}");
            }
        }
    }
    // The only absolute path is macOS' default output base, optional; everything else is `~`-relative (the home
    // directory where the plugin runs: the Linux side of a WSL or SSH project) or a program name.
    let optional: Vec<&str> = caps["optional"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for cap in &all {
        let arg = cap.split_once(':').map_or("", |(_, a)| a);
        if is_absolute_on(Os::Unix, arg) || is_absolute_on(Os::Windows, arg) {
            assert_eq!(cap, "fs.read:/private/var/tmp", "{cap}: unexpected absolute path");
            assert!(optional.contains(&cap.as_str()), "{cap} must stay optional");
        }
    }
    assert!(optional.contains(&"fs.read:/private/var/tmp") && optional.contains(&"process:chmod"));
    // The replica rejects what the hosts reject: the 0.1.5 manifest on Windows ≤ 0.1.60 (the issue's exact message),
    // and accepts it on 0.1.61.
    let old = parse_capability(Os::Windows, false, "fs.read:/private/var/tmp").unwrap_err();
    assert!(old.contains("use an absolute path (or ~/…)"), "{old}");
    assert!(parse_capability(Os::Windows, false, "process:/bin/chmod").is_err());
    assert!(parse_capability(Os::Windows, true, "fs.read:/private/var/tmp").is_ok());
    assert!(parse_capability(Os::Windows, true, "process:/bin/chmod").is_ok());
    assert!(parse_capability(Os::Unix, false, r"fs.read:C:\x").is_err());
    assert!(parse_capability(Os::Unix, true, r"fs.read:C:\x").is_ok());
    assert!(parse_capability(Os::Windows, true, "fs.read:relative/dir").is_err());
    assert!(parse_capability(Os::Windows, true, "fs.read:~/.cache/bazel").is_ok());
    assert!(parse_capability(Os::Windows, true, "ipc:$XDG_RUNTIME_DIR/gleisdreieck/*").is_ok());
}

#[test]
fn referenced_files_exist_and_are_well_formed() {
    let m = manifest();
    // Icons: the package icon, views, run-config types, marker icons; plus every icon of §3.11.
    let mut icons: BTreeSet<String> = [str_of(&m, "icon").to_string()].into();
    for point in ["views", "runConfigTypes", "markerIcons"] {
        for d in decls(&m, point) {
            icons.insert(str_of(&d, "icon").to_string());
        }
    }
    for i in ["icons/bazel.svg", "icons/build.svg", "icons/test.svg", "icons/package.svg"] {
        icons.insert(i.to_string());
    }
    for icon in &icons {
        let bytes = std::fs::read(file(icon)).unwrap();
        assert!(bytes.len() <= 64 << 10, "{icon} is larger than 64 KiB");
        let text = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
        assert!(text.contains("<svg"), "{icon}");
        for bad in ["<script", "javascript:", "onload=", "onclick=", "<foreignobject"] {
            assert!(!text.contains(bad), "{icon} contains {bad}");
        }
    }
    // Run-configuration type: web page, prepare command, defaults.
    let commands = declared_commands(&m);
    for t in decls(&m, "runConfigTypes") {
        let web = std::fs::read_to_string(file(str_of(&t, "web"))).unwrap();
        assert!(web.to_ascii_lowercase().contains("<html"));
        assert!(!web.contains("http://") && !web.contains("https://cdn"), "the page uses relative URLs only");
        assert!(commands.contains(str_of(&t, "prepareCommand")));
        assert_eq!(str_of(&t, "matchConfigPrefix"), "bz-");
        assert_eq!(t["defaults"]["debugPort"].as_str(), Some("5005"));
    }
    // Templates.
    for t in decls(&m, "fileTemplates") {
        let text = std::fs::read_to_string(file(str_of(&t, "path"))).unwrap();
        assert!(!text.trim().is_empty());
        for v in t.get("variables").and_then(Value::as_array).into_iter().flatten() {
            let name = str_of(v, "name");
            assert!(text.contains(&format!("${{{name}}}")), "template variable {name} unused");
        }
    }
    // MCP tools: names, self-contained object schemas.
    for t in decls(&m, "mcpTools") {
        let name = str_of(&t, "name");
        assert!(
            !name.is_empty()
                && name.len() <= 40
                && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "{name}"
        );
        assert!(format!("gleisdreieck_bazel__{name}").len() <= 64);
        assert!(!str_of(&t, "description").trim().is_empty());
        // Tools that start Bazel run project code (.bazelrc, repository rules): the host must gate them on trust,
        // which it does only for tools that are not read-only (`OI/crates/ide-host/src/mcp/mod.rs` `allowed`,
        // `Found::writes`). The index-only tools stay read-only so Restricted Mode keeps them.
        let starts_bazel = name == "bazel_query";
        assert_eq!(t["readOnly"].as_bool(), Some(!starts_bazel), "{name}: readOnly");
        assert_eq!(t["destructive"].as_bool(), Some(false));
        let path = file(str_of(&t, "inputSchema"));
        assert!(std::fs::metadata(&path).unwrap().len() <= 256 << 10);
        let schema: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(schema["type"], "object", "{name}");
        assert!(!schema.to_string().contains("\"$ref\""), "{name}: self-contained");
    }
    // Skill: folder name = front-matter name, non-empty description.
    for s in decls(&m, "skills") {
        let path = str_of(&s, "path");
        let text = std::fs::read_to_string(file(path)).unwrap();
        let front = text.strip_prefix("---\n").and_then(|t| t.split_once("\n---")).map(|(f, _)| f).unwrap();
        assert!(front.lines().any(|l| l.trim() == "name: bazel"), "{path}");
        assert!(front.lines().any(|l| l.strip_prefix("description:").is_some_and(|d| !d.trim().is_empty())));
        assert_eq!(Path::new(path).parent().and_then(|d| d.file_name()).and_then(|n| n.to_str()), Some("bazel"));
    }
    file(str_of(&m["contributes"]["settings"], "schema"));
}

#[test]
fn bazel_query_is_not_read_only_so_the_host_requires_trust() {
    // The host lists and runs a plugin MCP tool in Restricted Mode iff it is read-only, and calls
    // `require_trust` only for tools that are not (`OI/crates/ide-host/src/mcp/mod.rs` `allowed`, `writes`).
    // `bazel_query` starts Bazel in the project (its `.bazelrc`, repository rules, bazelisk downloads): §4.11
    // "requires trust".
    let m = manifest();
    let tools = decls(&m, "mcpTools");
    let query = tools.iter().find(|t| str_of(t, "name") == "bazel_query").expect("bazel_query is declared");
    assert_eq!(query["readOnly"].as_bool(), Some(false));
    assert_eq!(query["destructive"].as_bool(), Some(false));
    for t in tools.iter().filter(|t| str_of(t, "name") != "bazel_query") {
        assert_eq!(t["readOnly"].as_bool(), Some(true), "{}: answers from the index only", str_of(t, "name"));
    }
}

#[test]
fn every_package_file_of_the_layout_is_present() {
    for f in [
        "plugin.toml",
        "settings.schema.json",
        "LICENSE",
        "NOTICE",
        "languages/starlark.toml",
        "languages/bazelrc.toml",
        "languages/bazelproject.toml",
        "languages/bazelversion.toml",
        "icons/bazel.svg",
        "icons/build.svg",
        "icons/test.svg",
        "icons/package.svg",
        "web/run-config.html",
        "templates/BUILD.bazel.txt",
        "templates/MODULE.bazel.txt",
        "templates/bazelproject.txt",
        "mcp/bazel_targets.schema.json",
        "mcp/bazel_target_info.schema.json",
        "mcp/bazel_owners.schema.json",
        "mcp/bazel_query.schema.json",
        "mcp/bazel_rdeps.schema.json",
        "skills/bazel/SKILL.md",
    ] {
        file(f);
    }
}

/// The `.oiplugin` holds only the files the manifest declares (OpenIDEA `market.rs` `package_files_in`): every
/// plugin-relative file the code uses (icons, MCP schemas) must be referenced by the manifest, or the installed
/// package lacks it (0.1.3 shipped without icons/test.svg, icons/package.svg and mcp/bazel_rdeps.schema.json).
#[test]
fn every_file_the_code_uses_is_declared_so_it_is_packaged() {
    let text = std::fs::read_to_string(plugin_dir().join("plugin.toml")).unwrap();
    let mut srcs = Vec::new();
    rust_sources(&plugin_dir().join("src"), &mut srcs);
    let mut used: BTreeSet<String> = BTreeSet::new();
    for f in srcs {
        let code = std::fs::read_to_string(&f).unwrap_or_default();
        for prefix in ["icons/", "mcp/"] {
            let mut rest = code.as_str();
            while let Some(i) = rest.find(&format!("\"{prefix}")) {
                let tail = rest.get(i + 1..).unwrap_or_default();
                let end = tail.find('"').unwrap_or(0);
                let path = tail.get(..end).unwrap_or_default();
                if path.ends_with(".svg") || path.ends_with(".json") {
                    used.insert(path.to_string());
                }
                rest = tail.get(end..).unwrap_or_default();
            }
        }
    }
    for t in decls(&manifest(), "mcpTools") {
        used.insert(format!("mcp/{}.schema.json", str_of(&t, "name")));
    }
    assert!(used.contains("icons/test.svg") && used.contains("mcp/bazel_rdeps.schema.json"), "{used:?}");
    for path in used {
        assert!(text.contains(&format!("\"{path}\"")), "{path} is used but not declared in plugin.toml (not packaged)");
        file(&path);
    }
}

#[test]
fn license_and_notice_are_the_root_copies() {
    for f in ["LICENSE", "NOTICE"] {
        let root = std::fs::read(repo_dir().join(f)).unwrap();
        let ours = std::fs::read(plugin_dir().join(f)).unwrap();
        assert!(root == ours, "plugin/{f} differs from the root {f}");
    }
    let license = std::fs::read_to_string(plugin_dir().join("LICENSE")).unwrap();
    assert!(license.contains("Apache License") && license.contains("Version 2.0"));
    let notice = std::fs::read_to_string(plugin_dir().join("NOTICE")).unwrap();
    for needle in ["intellij-aspect", "7a2dc9bdd3f75f135b1a79695fb8685f2fdb6362", "hirschgarten", "Bazel Authors"] {
        assert!(notice.contains(needle), "NOTICE lacks {needle}");
    }
}

#[test]
fn menus_keymaps_and_when_clauses() {
    let m = manifest();
    let commands = declared_commands(&m);
    let views: BTreeSet<String> = decls(&m, "views").iter().map(|v| str_of(v, "id").to_string()).collect();
    for menu in decls(&m, "menus") {
        let name = str_of(&menu, "menu");
        let cmd = str_of(&menu, "command");
        assert!(commands.contains(cmd), "menu {name}: undeclared command {cmd}");
        assert!(
            matches!(
                name,
                "mainToolbar"
                    | "tools"
                    | "editor.context"
                    | "editorTab.context"
                    | "projectView.context"
                    | "viewItem.context"
            ),
            "{name}"
        );
        if name == "viewItem.context" {
            assert!(views.contains(str_of(&menu, "view")));
        }
        if let Some(w) = menu.get("when").and_then(Value::as_str) {
            let keys = when_keys(w).unwrap_or_else(|e| panic!("{name}/{cmd}: {e}"));
            for k in keys {
                assert!(known_when_key(name, &k), "{name}/{cmd}: unknown context key {k}");
            }
            // `resourceExtname` is "" for dotfiles: a `.bazelproject` check needs `resourceFilename` too.
            if w.contains("resourceExtname == .bazelproject") {
                assert!(w.contains("resourceFilename == .bazelproject"), "{w}");
            }
        }
    }
    for v in decls(&m, "views") {
        if let Some(w) = v.get("when").and_then(Value::as_str) {
            for k in when_keys(w).unwrap() {
                assert!(known_when_key("view", &k), "view when: unknown key {k}");
            }
        }
    }
    let keymaps = decls(&m, "keymaps");
    assert!(!keymaps.is_empty());
    for k in keymaps {
        assert!(commands.contains(str_of(&k, "command")));
        validate_binding(str_of(&k, "key")).unwrap();
        if let Some(mac) = k.get("mac").and_then(Value::as_str) {
            validate_binding(mac).unwrap();
        }
    }
    // The validator ports reject what the host rejects.
    assert!(validate_binding("G").is_err());
    assert!(validate_binding("Shift+G").is_err());
    assert!(validate_binding("Ctrl+Ctrl+G").is_err());
    assert!(validate_binding("Ctrl+A Ctrl+B Ctrl+C").is_err());
    assert!(validate_binding("Ctrl+g").is_err());
    assert!(validate_binding("F5").is_ok());
    assert!(when_keys("a == ").is_err());
    assert!(when_keys("(a").is_err());
    assert_eq!(when_keys("!(a || b == 'x') && c != d").unwrap(), ["a", "b", "c"]);
}

#[test]
fn every_command_the_code_references_is_declared() {
    let m = manifest();
    let commands = declared_commands(&m);
    let mut files = Vec::new();
    rust_sources(&plugin_dir().join("src"), &mut files);
    rust_sources(&repo_dir().join("crates/gd-engine/src"), &mut files);
    let mut found = BTreeSet::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        for cmd in referenced_commands(&text) {
            assert!(commands.contains(&cmd), "{}: command {cmd:?} is not declared in plugin.toml", f.display());
            found.insert(cmd);
        }
    }
    for c in [crate::run::gutter::COMMAND, crate::editor::format::GRANT_COMMAND, "open-label", "sync", "build-target"] {
        assert!(commands.contains(c), "{c}");
    }
    // The scanner sees the main sources of command references.
    for c in ["open-permissions", "open-project-view", "sync", "sync-cancel", "show-log", "jump-to-build", "open-label"]
    {
        assert!(found.contains(c), "scanner missed {c}");
    }
    // ... and only literal arguments.
    assert_eq!(literal_arg(r#""a", "b".into())"#, 1).as_deref(), Some("b"));
    assert_eq!(literal_arg(r#"format!("{x}", y), cmd)"#, 1), None);
    assert_eq!(literal_arg(r#"f(a, b), "c")"#, 1).as_deref(), Some("c"));
}

#[test]
fn providers_and_languages() {
    let m = manifest();
    for p in decls(&m, "providers") {
        for k in p["kinds"].as_array().unwrap() {
            assert!(crate::EXPORTED_KINDS.contains(&k.as_str().unwrap()), "kind {k} not exported");
        }
    }
    const KEYS: [&str; 10] = [
        "id",
        "ui-mode",
        "name",
        "extensions",
        "filenames",
        "first-line",
        "line-comment",
        "block-comment",
        "indent",
        "scratch-template",
    ];
    let mut ids = BTreeSet::new();
    for l in decls(&m, "languages") {
        let text = std::fs::read_to_string(file(str_of(&l, "path"))).unwrap();
        let t: Value = toml::from_str(&text).unwrap();
        for key in t.as_table().unwrap().keys() {
            assert!(KEYS.contains(&key.as_str()), "{}: key {key} is not a LanguageConfig key", str_of(&l, "path"));
        }
        // Starlark only: CodeMirror's Python mode colours it in the window (no provider round trip, issue #2).
        let mode = t.get("ui-mode").and_then(Value::as_str);
        let expected_mode = (str_of(&t, "id") == crate::lang::STARLARK).then_some("Python");
        assert_eq!(mode, expected_mode, "{}: ui-mode", str_of(&l, "path"));
        if let Some(indent) = t.get("indent") {
            assert!(indent.get("tab-size").is_some() && indent.get("insert-spaces").is_some());
        }
        ids.insert(str_of(&t, "id").to_string());
    }
    let expected: BTreeSet<String> =
        [crate::lang::STARLARK, crate::lang::BAZELPROJECT, crate::lang::BAZELRC, crate::lang::BAZELVERSION]
            .iter()
            .map(|s| s.to_string())
            .collect();
    assert_eq!(ids, expected);
    for p in decls(&m, "providers") {
        for l in p["languages"].as_array().unwrap() {
            let l = l.as_str().unwrap();
            let source = ["java", "kotlin", "python", "go", "cpp", "c", "scala"].contains(&l);
            assert!(ids.contains(l) || source, "provider for unknown language {l}");
        }
    }
}

#[test]
fn settings_schema_matches_the_engine_settings() {
    let text = std::fs::read_to_string(plugin_dir().join("settings.schema.json")).unwrap();
    let schema: serde_json::Value = serde_json::from_str(&text).unwrap();
    let props = schema["properties"].as_object().unwrap();
    let keys: BTreeSet<&str> = props.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = [
        "bazelProgram",
        "syncOnOpen",
        "infoSource",
        "buildOnSync",
        "autoSync",
        "writeEclipseFiles",
        "writePyrightConfig",
        "testOutput",
        "extraBazelFlags",
        "javaDebugPort",
        "maxRunConfigurations",
        "projectViewFile",
        "unsyncedFileNotes",
        "generatedSources",
        "libraryJars",
        // v3 daemon keys (docs/DESIGN-v3-daemon.md §9.3; WP25 settings delta, checked in `daemon::tests`).
        "engine",
        "daemonIdleExitMinutes",
        "largeRepoTargets",
        "targetShardSize",
        "analysisOnOpen",
        "allowBazelShutdown",
        "indexExternalRepos",
        "queryServer",
        "daemonUpdate",
    ]
    .into();
    assert_eq!(keys, expected);
    let s = gd_engine::Settings::default();
    let d = |k: &str| props[k]["default"].clone();
    assert_eq!(d("bazelProgram"), s.program.as_str());
    assert_eq!(d("syncOnOpen"), s.sync_on_open.as_str());
    assert_eq!(d("infoSource"), s.info_source.as_str());
    assert_eq!(d("buildOnSync"), s.build_on_sync);
    assert_eq!(d("autoSync"), s.auto_sync.as_str());
    assert_eq!(d("writeEclipseFiles"), s.write_eclipse);
    assert_eq!(d("writePyrightConfig"), s.write_pyright);
    assert_eq!(d("testOutput"), s.test_output.as_str());
    assert_eq!(d("extraBazelFlags"), serde_json::json!([]));
    assert_eq!(d("javaDebugPort"), s.java_debug_port);
    assert_eq!(d("maxRunConfigurations"), s.max_run_configs as u64);
    assert_eq!(d("projectViewFile"), s.project_view_file.as_str());
    assert_eq!(d("unsyncedFileNotes"), s.file_notes);
    assert_eq!(d("generatedSources"), s.generated_sources.as_str());
    assert_eq!(d("libraryJars"), s.library_jars.as_str());
    assert_eq!(
        (props["maxRunConfigurations"]["minimum"].as_u64(), props["maxRunConfigurations"]["maximum"].as_u64()),
        (Some(10), Some(990))
    );
    // Every enum value is one `events::read_settings` accepts.
    for (k, allowed) in [
        ("bazelProgram", &["auto", "bazel", "bazelisk"][..]),
        ("syncOnOpen", &["ifNeeded", "always", "never"][..]),
        ("infoSource", &["auto", "outputBase", "query"][..]),
        ("autoSync", &["off", "notify", "partial"][..]),
        ("testOutput", &["all", "errors", "streamed", "summary"][..]),
    ] {
        let values: Vec<&str> = props[k]["enum"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(values, allowed, "{k}");
    }
}

#[test]
fn watched_globs_are_valid_subscription_filters() {
    for g in crate::events::WATCHED_GLOBS {
        assert!(
            !g.is_empty() && !g.starts_with('/') && !g.contains('\\') && !g.contains(':') && !g.contains(".."),
            "{g}"
        );
    }
    assert!(crate::events::WATCHED_GLOBS.len() <= 64);
    // The view's `workspaceContains` keys and the detection markers agree.
    let m = manifest();
    let when = str_of(&decls(&m, "views")[0], "when").to_string();
    for marker in crate::events::WORKSPACE_MARKERS {
        assert!(when.contains(&format!("workspaceContains:{marker}")), "{marker}");
    }
}

#[test]
fn document_indexer_files_match_what_the_indexer_accepts() {
    // `[[contributes.documentIndexers]]`: the host sends files whose extension or name (API 1.24 `filenames`,
    // `*`/`?` allowed) matches; the plugin's indexer must answer for exactly those, and every name must be a valid
    // host pattern (≤ 32 names, no paths).
    let m = manifest();
    assert_eq!(m["engines"]["openidea"].as_str(), Some("^1.24"), "`filenames` needs API 1.24");
    let idx = decls(&m, "documentIndexers");
    assert_eq!(idx.len(), 1);
    let list = |k: &str| -> Vec<String> {
        idx[0]
            .get(k)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let (extensions, filenames) = (list("extensions"), list("filenames"));
    assert!(!extensions.is_empty() && extensions.len() <= 32 && filenames.len() <= 32);
    let accepted = |path: &str| crate::editor::starlark::indexable(path) || crate::editor::bazelrc::indexable(path);
    for ext in &extensions {
        assert!(accepted(&format!("/p/x.{ext}")), "extension {ext}");
    }
    for name in &filenames {
        assert!(!name.contains(['/', '\\', '*', '?']) && !name.is_empty(), "{name}");
        assert!(accepted(&format!("/p/{name}")), "file name {name}");
    }
    for name in [
        "BUILD",
        "BUILD.bazel",
        "WORKSPACE",
        "WORKSPACE.bazel",
        "WORKSPACE.bzlmod",
        "MODULE.bazel",
        "x.bzl",
        ".bazelrc",
        "user.bazelrc",
    ] {
        let ext_ok = std::path::Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.iter().any(|x| x == e));
        assert!(ext_ok || filenames.iter().any(|f| f == name), "{name} is not declared");
        assert!(accepted(&format!("/p/{name}")), "{name} is not indexed");
    }
    assert!(!accepted("/p/BUILD.md") && !accepted("/p/README"));
}
