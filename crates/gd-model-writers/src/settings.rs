//! The one-time `.openidea/settings.toml` patch (DESIGN.md §4.2.6 `apply-ide-settings`; verify-project-model §a).
//!
//! Hazards this module guards against (verify-project-model §a.3): the host ignores the **whole** project layer when it
//! fails to parse or deserialize, and project-layer arrays replace the lower layers. So the patch
//! - parses with `toml_edit` and keeps every user key, comment and the layout;
//! - refuses (returns an error, writes nothing) when the existing file is not valid TOML or a key it would touch has a
//!   type the host would reject (`excluded = "x"`, `languages = 1`, …);
//! - merges arrays (appends missing entries, deduplicated) instead of replacing them;
//! - never touches `files.exclude` (writing it would drop the host defaults `**/.git`, `**/node_modules`,
//!   `**/target`; `projectStructure.excluded` covers tree, search, index and jdtls import exclusions).
//!
//! Keys written (all verified in `OI/crates/ide-core/src/settings.rs`, none restricted for the project layer):
//! `projectStructure.excluded` (`Vec<String>`), `languages.java.jdk` (`String`), `languages.python.interpreter`
//! (`String`; `interpreterPaths` is project-restricted and never written), `languages.go.modules.env.GOPACKAGESDRIVER`
//! (`BTreeMap<String, String>`), `languageServers.gopls.settings.directoryFilters` (free JSON),
//! `languages.go.modules.env.GOROOT` (the Bazel Go SDK, with our driver only, never over a GOROOT of the user's own),
//! `languages.pluginFormatters.<lang>` (`BTreeMap<String, String>`, read by `ide-host/src/formatter.rs`; [U-11]
//! verified by reading). `GOPACKAGESDRIVER` is only written when no driver of the user's own is configured
//! (`languages.go.modules.env` or `languageServers.gopls.env`); `directoryFilters` is merged like the other arrays:
//! the host merges `languageServers.gopls.settings` over its derived gopls settings key by key, but an array replaces
//! the lower value as a whole (`OI/crates/ide-sdk/src/apply.rs` `merge`), so the user's entries must stay in it.

use gd_sync::model::ProjectModel;
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value};

/// What `apply-ide-settings` writes; empty/`None` fields are left alone.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecommendedSettings {
    /// Project-relative directories for `[projectStructure] excluded`.
    pub excluded: Vec<String>,
    /// `[languages.java] jdk`.
    pub java_jdk: Option<String>,
    /// `[languages.python] interpreter`.
    pub python_interpreter: Option<String>,
    /// `[languages.go.modules.env] GOPACKAGESDRIVER` (A22): absolute path of `.bazelbsp/gopackagesdriver.sh`.
    pub go_packages_driver: Option<String>,
    /// `[languages.go.modules.env] GOROOT`: the Bazel Go SDK of the sync (`GoModel.goroot`; docs/DESIGN-v4-lsp.md
    /// §2.4 item 3). Written together with our driver only.
    pub go_root: Option<String>,
    /// `[languageServers.gopls.settings] directoryFilters` (`"-bazel-bin"`, …).
    pub gopls_directory_filters: Vec<String>,
    /// `(language, formatter id)` for `[languages.pluginFormatters]`.
    pub plugin_formatter: Option<(String, String)>,
}

/// The settings DESIGN.md §4.2.6 recommends for a model: `excluded` = the Bazel convenience symlinks `bazel-bin`,
/// `bazel-out`, `bazel-testlogs`, `bazel-<workspace name>` (only when the project root is the workspace root: they
/// live there), `.bazelbsp` and the project view's excluded directories; the toolchain JDK; the interpreter; when the
/// model has Go, rules_go's packages driver (A22: `<project_root>/.bazelbsp/gopackagesdriver.sh`, absolute because
/// the host passes the value to gopls verbatim) and gopls `directoryFilters` for the same directories (`-bazel-bin`,
/// …, `-.bazelbsp`); Starlark formatting by this plugin. `workspace_name` names the execroot convenience symlink,
/// which Bazel derives from the base name of the workspace directory (not the module/repository name, which is
/// `_main` under bzlmod).
pub fn recommended_settings(
    m: &ProjectModel,
    workspace_name: &str,
    package_prefix: &str,
    project_root: &str,
) -> RecommendedSettings {
    let at_root = package_prefix.trim_matches('/').is_empty();
    let mut dirs: Vec<String> = Vec::new();
    if at_root {
        dirs.extend(["bazel-bin", "bazel-out", "bazel-testlogs"].iter().map(|s| s.to_string()));
        let ws = workspace_name.trim();
        if !ws.is_empty() && !ws.contains('/') {
            dirs.push(format!("bazel-{ws}"));
        }
    }
    let mut excluded = dirs;
    excluded.push(gd_sync::aspect::DIR_NAME.to_string());
    let rebased = crate::rebase_model(m, package_prefix);
    for d in &rebased.excluded_dirs {
        if !excluded.contains(d) {
            excluded.push(d.clone());
        }
    }
    let go = m.go.is_some() || m.go_driver.is_some();
    RecommendedSettings {
        java_jdk: m.java.as_ref().and_then(|j| j.jdk_home.clone()),
        python_interpreter: m.python.as_ref().and_then(|p| p.interpreter.clone()),
        go_packages_driver: m
            .go_driver
            .as_ref()
            .filter(|_| !project_root.trim().is_empty())
            .map(|_| crate::go::driver_path(project_root)),
        go_root: m.go_driver.as_ref().and(m.go.as_ref()).and_then(|g| g.goroot.clone()),
        gopls_directory_filters: if go { excluded.iter().map(|d| format!("-{d}")).collect() } else { Vec::new() },
        excluded,
        plugin_formatter: Some(("starlark".to_string(), "gleisdreieck.bazel".to_string())),
    }
}

impl RecommendedSettings {
    /// Only the Go part (`GOPACKAGESDRIVER` and gopls `directoryFilters`): what "Configure Go" writes.
    pub fn go_only(&self) -> RecommendedSettings {
        RecommendedSettings {
            go_packages_driver: self.go_packages_driver.clone(),
            go_root: self.go_root.clone(),
            gopls_directory_filters: self.gopls_directory_filters.clone(),
            ..RecommendedSettings::default()
        }
    }
}

fn dotted(path: &[&str], key: &str) -> String {
    let mut v: Vec<&str> = path.to_vec();
    v.push(key);
    v.join(".")
}

/// The table at `path`, created when missing (intermediate tables implicit, so `[languages.java]` gets no empty
/// `[languages]` header); an error when some segment is not a table.
fn table_at<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Result<&'a mut dyn TableLike, String> {
    let mut cur: &mut dyn TableLike = doc.as_table_mut();
    for (i, seg) in path.iter().enumerate() {
        if cur.get(seg).is_none() {
            let mut t = Table::new();
            t.set_implicit(i + 1 < path.len());
            cur.insert(seg, Item::Table(t));
        }
        let here = path.get(..=i).unwrap_or_default().join(".");
        cur = cur
            .get_mut(seg)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| format!("`{here}` in .openidea/settings.toml is not a table; the file was not changed"))?;
    }
    Ok(cur)
}

/// Sets the string `path.key`, keeping the decoration (comments) of an existing string value.
fn set_string(doc: &mut DocumentMut, path: &[&str], key: &str, value: &str) -> Result<(), String> {
    let name = dotted(path, key);
    let t = table_at(doc, path)?;
    match t.get_mut(key) {
        Some(Item::Value(v @ Value::String(_))) => {
            let decor = v.decor().clone();
            *v = Value::from(value);
            *v.decor_mut() = decor;
            Ok(())
        }
        Some(_) => Err(format!("`{name}` in .openidea/settings.toml is not a string; the file was not changed")),
        None => {
            t.insert(key, Item::Value(Value::from(value)));
            Ok(())
        }
    }
}

/// Comparison key of directory-like entries: `bazel-bin/`, `./bazel-bin` and `bazel-bin` are the same entry.
fn entry_key(s: &str) -> &str {
    let t = s.trim();
    let t = t.strip_prefix("./").unwrap_or(t);
    t.trim_end_matches('/')
}

/// Appends the missing `items` to the string array `path.key` (created when absent); new elements copy the
/// formatting of the last existing one, so multi-line arrays stay multi-line.
fn merge_array(doc: &mut DocumentMut, path: &[&str], key: &str, items: &[String]) -> Result<(), String> {
    let name = dotted(path, key);
    let not_strings =
        || format!("`{name}` in .openidea/settings.toml is not an array of strings; the file was not changed");
    let t = table_at(doc, path)?;
    if t.get(key).is_none() {
        t.insert(key, Item::Value(Value::Array(Array::new())));
    }
    let arr = match t.get_mut(key) {
        Some(Item::Value(Value::Array(a))) => a,
        _ => return Err(not_strings()),
    };
    if arr.iter().any(|v| !v.is_str()) {
        return Err(not_strings());
    }
    // A comment after the last element (`"a",  # note`) is the array's trailing decoration; it moves into the prefix
    // of the first appended element so that it stays on the line of the element it belongs to.
    let mut carried: Option<String> = arr
        .trailing()
        .as_str()
        .filter(|t| t.contains('#'))
        .and_then(|t| t.rfind('\n').and_then(|i| t.get(..=i)))
        .map(str::to_string);
    let base = arr.iter().last().map(|l| l.decor().clone());
    for item in items.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if arr.iter().any(|v| v.as_str().is_some_and(|s| entry_key(s) == entry_key(item))) {
            continue;
        }
        match base.clone() {
            Some(mut decor) => {
                if let Some(comment) = carried.take() {
                    let prefix = decor.prefix().and_then(|p| p.as_str()).unwrap_or_default();
                    let indent = prefix.rsplit_once('\n').map_or(prefix, |(_, i)| i);
                    decor.set_prefix(format!("{comment}{indent}"));
                    let tail = arr.trailing().as_str().and_then(|t| t.rsplit_once('\n')).map_or("", |(_, i)| i);
                    arr.set_trailing(format!("\n{tail}"));
                }
                let mut v = Value::from(item);
                *v.decor_mut() = decor;
                arr.push_formatted(v);
            }
            None => arr.push(item),
        }
    }
    Ok(())
}

/// Checks that `path` (where present) consists of tables, without creating anything.
fn check_tables(doc: &DocumentMut, path: &[&str]) -> Result<(), String> {
    let mut cur: &dyn TableLike = doc.as_table();
    for (i, seg) in path.iter().enumerate() {
        let Some(item) = cur.get(seg) else { return Ok(()) };
        let here = path.get(..=i).unwrap_or_default().join(".");
        cur = item
            .as_table_like()
            .ok_or_else(|| format!("`{here}` in .openidea/settings.toml is not a table; the file was not changed"))?;
    }
    Ok(())
}

/// `toml_edit` patch of `.openidea/settings.toml` with the [`RecommendedSettings`]: preserves user keys and comments;
/// merges arrays (dedup) instead of replacing; validates the types of every key it touches (and of its tables) and
/// refuses — `Err`, nothing written — when the existing text does not parse or has a conflicting type
/// (verify-project-model §a.3). Scalars are set to the recommended value (the user confirmed the diff). Absent,
/// empty or blank `existing` → a new file. The result always parses again.
pub fn settings_toml_patch(existing: Option<&str>, r: &RecommendedSettings) -> Result<String, String> {
    let text = existing.filter(|t| !t.trim().is_empty()).unwrap_or("");
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| format!(".openidea/settings.toml is not valid TOML; the file was not changed: {e}"))?;
    // Fail before changing anything: every table on a path we touch must be a table.
    for path in [
        &["projectStructure"][..],
        &["languages", "java"],
        &["languages", "python"],
        &["languages", "go", "modules", "env"],
        &["languageServers", "gopls", "settings"],
        &["languages", "pluginFormatters"],
    ] {
        check_tables(&doc, path)?;
    }
    let started_empty = doc.as_table().is_empty();
    if !r.excluded.is_empty() {
        merge_array(&mut doc, &["projectStructure"], "excluded", &r.excluded)?;
    }
    if let Some(jdk) = r.java_jdk.as_deref().filter(|s| !s.trim().is_empty()) {
        set_string(&mut doc, &["languages", "java"], "jdk", jdk)?;
    }
    if let Some(i) = r.python_interpreter.as_deref().filter(|s| !s.trim().is_empty()) {
        set_string(&mut doc, &["languages", "python"], "interpreter", i)?;
    }
    // A driver the user configured (their own script, in either place gopls reads it from) is kept; ours (of an
    // earlier project location) is updated.
    let users_driver = crate::go::configured_in(&doc).is_some_and(|v| !crate::go::is_our_driver(&v));
    if let Some(d) = r.go_packages_driver.as_deref().filter(|s| !s.trim().is_empty())
        && !users_driver
    {
        set_string(&mut doc, &["languages", "go", "modules", "env"], "GOPACKAGESDRIVER", d)?;
        // The user's own GOROOT is kept, too; ours (a Bazel Go SDK of an earlier sync) is updated.
        if let Some(goroot) = r.go_root.as_deref().filter(|s| !s.trim().is_empty())
            && crate::go::users_goroot(&doc).is_none()
        {
            set_string(&mut doc, &["languages", "go", "modules", "env"], "GOROOT", goroot)?;
        }
    }
    if !r.gopls_directory_filters.is_empty() {
        merge_array(
            &mut doc,
            &["languageServers", "gopls", "settings"],
            "directoryFilters",
            &r.gopls_directory_filters,
        )?;
    }
    if let Some((lang, id)) = &r.plugin_formatter
        && !lang.trim().is_empty()
        && !id.trim().is_empty()
    {
        set_string(&mut doc, &["languages", "pluginFormatters"], lang.trim(), id.trim())?;
    }
    space_new_tables(&mut doc, started_empty);
    let out = doc.to_string();
    // Paranoia: the host ignores a layer that does not parse.
    out.parse::<DocumentMut>().map_err(|e| format!("internal error: the patched settings do not parse: {e}"))?;
    Ok(out)
}

/// A blank line before every table header the patch created (tables without decoration), except at the very start
/// of a new file.
fn space_new_tables(doc: &mut DocumentMut, started_empty: bool) {
    fn walk(t: &mut Table, first: &mut bool) {
        for (_, item) in t.iter_mut() {
            if let Item::Table(child) = item {
                if !child.is_implicit() && child.decor().prefix().is_none() {
                    if *first {
                        *first = false;
                    } else {
                        child.decor_mut().set_prefix("\n");
                    }
                } else if !child.is_implicit() {
                    *first = false;
                }
                walk(child, first);
            }
        }
    }
    let mut first = started_empty && doc.as_table().iter().all(|(_, i)| !i.is_value());
    walk(doc.as_table_mut(), &mut first);
}
