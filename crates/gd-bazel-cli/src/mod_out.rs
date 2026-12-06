//! `bazel mod` output: `dump_repo_mapping` (NDJSON), `show_repo` (text stanzas before Bazel 9, `streamed_jsonproto`
//! from 9 on) and `graph --output=json` (ports of HG `ModuleResolver.getRepoMappings`, `ModuleOutputParser`,
//! `BazelBzlModExternalRulesetsQueryImpl`).

use super::CliError;
use crate::query_out::RawAttr;
use std::collections::BTreeMap;

/// Parses `mod dump_repo_mapping <r1> <r2> …`: one JSON object (apparent → canonical name) per requested repository,
/// in request order. Blank lines are skipped; a line that is not a string→string object, or a line count different
/// from `requested`, is an error.
pub fn parse_dump_repo_mapping(stdout: &str, requested: usize) -> Result<Vec<BTreeMap<String, String>>, CliError> {
    let maps = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<BTreeMap<String, String>>(l)
                .map_err(|e| CliError::Parse(format!("repo mapping line is not a JSON object of strings: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if maps.len() != requested {
        return Err(CliError::Parse(format!(
            "`mod dump_repo_mapping` printed {} mappings for {requested} repositories",
            maps.len()
        )));
    }
    Ok(maps)
}

/// One repository definition from `mod show_repo`. `canonical` has no `@@`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ShowRepo {
    /// `local_repository` / `new_local_repository` (e.g. `local_path_override`), or Bazel 9's builtin
    /// `Builtin or overridden repo located at: <path>`. `path` as printed (may be workspace-relative).
    Local {
        /// Canonical repository name.
        canonical: String,
        /// Repository directory.
        path: String,
    },
    /// `http_archive`: `urls` (plus a non-empty `url`), `strip_prefix` (`None` when empty).
    Http {
        /// Canonical repository name.
        canonical: String,
        /// Download URLs.
        urls: Vec<String>,
        /// `strip_prefix`.
        strip_prefix: Option<String>,
    },
    /// Any other repository rule (`rule` = its name, `""` when not printed).
    Other {
        /// Canonical repository name.
        canonical: String,
        /// Repository rule name.
        rule: String,
    },
}

impl ShowRepo {
    /// The canonical repository name (without `@@`).
    pub fn canonical(&self) -> &str {
        match self {
            Self::Local { canonical, .. } | Self::Http { canonical, .. } | Self::Other { canonical, .. } => canonical,
        }
    }
}

const BUILTIN_PREFIX: &str = "Builtin or overridden repo located at: ";

/// `## @@name:` stanzas (HG `splitInfoGroups`): `(header name without "## " and ':', lines after the header)`.
fn stanzas(stdout: &str) -> Vec<(&str, Vec<&str>)> {
    let mut out: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in stdout.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(h) = line.strip_prefix("## ") {
            let h = h.trim();
            out.push((h.strip_suffix(':').unwrap_or(h).trim(), Vec::new()));
        } else if let Some((_, body)) = out.last_mut() {
            body.push(line);
        }
    }
    out
}

/// A Starlark string literal at the start of `s` (`"…"` or `'…'` with backslash escapes) and the rest.
fn string_literal(s: &str) -> Option<(String, &str)> {
    let mut chars = s.char_indices();
    let (_, quote) = chars.next().filter(|(_, c)| *c == '"' || *c == '\'')?;
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Some((out, s.get(i + c.len_utf8()..)?));
        }
        if c == '\\' {
            let (_, e) = chars.next()?;
            out.push(match e {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            });
        } else {
            out.push(c);
        }
    }
    None
}

/// `"x"` → `x`.
fn unquote(v: &str) -> Option<String> {
    let (s, rest) = string_literal(v.trim())?;
    rest.trim().is_empty().then_some(s)
}

/// `["a", "b"]` → `[a, b]` (strings only; anything else ends the list).
fn string_list(v: &str) -> Option<Vec<String>> {
    let mut rest = v.trim().strip_prefix('[')?;
    let mut out = Vec::new();
    loop {
        rest = rest.trim_start().trim_start_matches(',').trim_start();
        if rest.starts_with(']') {
            return Some(out);
        }
        let (s, r) = string_literal(rest)?;
        out.push(s);
        rest = r;
    }
}

/// Bracket depth change of a value line, ignoring brackets inside string literals.
fn depth_delta(s: &str) -> i64 {
    let mut d = 0i64;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in s.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '[' | '{' | '(' => d += 1,
            ']' | '}' | ')' => d -= 1,
            _ => {}
        }
    }
    d
}

/// The rule call and its `key = value` attributes of a text stanza (values may span lines while brackets are open).
fn rule_and_attrs(lines: &[&str]) -> (Option<String>, BTreeMap<String, String>) {
    let mut rule = None;
    let mut attrs = BTreeMap::new();
    let mut open: Option<(String, String, i64)> = None;
    for line in lines {
        let t = line.trim();
        if let Some((key, mut value, depth)) = open.take() {
            value.push(' ');
            value.push_str(t);
            let depth = depth + depth_delta(t);
            if depth > 0 {
                open = Some((key, value, depth));
            } else {
                attrs.insert(key, value.trim_end_matches(',').to_string());
            }
            continue;
        }
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if rule.is_none()
            && let Some(name) = t.strip_suffix('(')
            && !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            rule = Some(name.to_string());
            continue;
        }
        if let Some((key, value)) = t.split_once(" = ")
            && !key.is_empty()
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            let depth = depth_delta(value);
            if depth > 0 {
                open = Some((key.to_string(), value.to_string(), depth));
            } else {
                attrs.insert(key.to_string(), value.trim_end_matches(',').to_string());
            }
        }
    }
    (rule, attrs)
}

fn header_canonical(header: &str) -> String {
    header.trim_start_matches('@').to_string()
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

fn http(canonical: String, mut urls: Vec<String>, url: Option<String>, strip_prefix: Option<String>) -> ShowRepo {
    if let Some(u) = non_empty(url)
        && !urls.contains(&u)
    {
        urls.push(u);
    }
    ShowRepo::Http { canonical, urls, strip_prefix: non_empty(strip_prefix) }
}

/// Parses `mod show_repo` text output (Bazel < 9 and the builtin stanzas of 9): `## @@name:` stanzas with a
/// `rule(name = "…", …)` call (HG `ModuleOutputParser.parseShowRepoStanza`). The canonical name comes from the `name`
/// attribute, else from the header. Stanzas without a rule call or name (e.g. error text) are skipped.
pub fn parse_show_repo_text(stdout: &str) -> Vec<ShowRepo> {
    let mut out = Vec::new();
    for (header, lines) in stanzas(stdout) {
        if let Some(path) = lines.iter().find_map(|l| l.trim().strip_prefix(BUILTIN_PREFIX)) {
            if !header.is_empty() {
                out.push(ShowRepo::Local { canonical: header_canonical(header), path: path.trim().to_string() });
            }
            continue;
        }
        let (rule, attrs) = rule_and_attrs(&lines);
        let name = attrs.get("name").and_then(|v| unquote(v));
        let canonical = match (&name, &rule) {
            (Some(n), _) if !n.is_empty() => n.clone(),
            (_, Some(_)) if !header.is_empty() => header_canonical(header),
            _ => continue,
        };
        let rule = rule.unwrap_or_default();
        let attr_str = |k: &str| attrs.get(k).and_then(|v| unquote(v));
        let repo = if rule.ends_with("local_repository") {
            match non_empty(attr_str("path")) {
                Some(path) => ShowRepo::Local { canonical, path },
                None => ShowRepo::Other { canonical, rule },
            }
        } else if rule == "http_archive" {
            let urls = attrs.get("urls").and_then(|v| string_list(v)).unwrap_or_default();
            http(canonical, urls, attr_str("url"), attr_str("strip_prefix"))
        } else {
            ShowRepo::Other { canonical, rule }
        };
        out.push(repo);
    }
    out
}

#[derive(serde::Deserialize)]
struct RawRepo {
    #[serde(rename = "canonicalName")]
    canonical_name: Option<String>,
    #[serde(rename = "repoRuleName")]
    repo_rule_name: Option<String>,
    #[serde(default)]
    attribute: Vec<RawAttr>,
}

/// `stringValue`s of the attributes called `name`.
fn attr_strings<'a>(attrs: &'a [RawAttr], name: &'a str) -> impl Iterator<Item = String> + 'a {
    attrs.iter().filter(move |a| a.name.as_deref() == Some(name)).filter_map(|a| a.string_value.clone())
}

/// Parses `mod show_repo --output=streamed_jsonproto` (Bazel ≥ 9; HG `parseJsonRepoDescription`): one repository per
/// line with `canonicalName`, `repoRuleName` and `attribute[]`. Blank, unparsable and nameless lines are skipped
/// (Bazel 9 prints nothing for the builtin `@@bazel_tools`).
pub fn parse_show_repo_json(stdout: &str) -> Vec<ShowRepo> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_str::<RawRepo>(l).ok())
        .filter_map(|r| {
            let canonical = non_empty(r.canonical_name)?;
            let rule = r.repo_rule_name.unwrap_or_default();
            let string = |name: &'static str| attr_strings(&r.attribute, name);
            Some(if rule.ends_with("local_repository") {
                match non_empty(string("path").last()) {
                    Some(path) => ShowRepo::Local { canonical, path },
                    None => ShowRepo::Other { canonical, rule },
                }
            } else if rule == "http_archive" {
                let urls = r
                    .attribute
                    .iter()
                    .filter(|a| a.name.as_deref() == Some("urls"))
                    .flat_map(|a| a.string_list_value.clone().unwrap_or_default())
                    .collect();
                http(canonical, urls, string("url").find(|u| !u.is_empty()), string("strip_prefix").next())
            } else {
                ShowRepo::Other { canonical, rule }
            })
        })
        .collect()
}

/// A direct dependency of the root module in `mod graph --output=json`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModuleDep {
    /// Module name (`rules_java`).
    pub name: String,
    /// `apparentName`; absent on Bazel ≤ 7.4.1 (derive it from the repo mapping, HG `BzlmodDependency.toApparentName`).
    pub apparent_name: Option<String>,
    /// Module version (`""` for overrides without one).
    pub version: String,
}

#[derive(serde::Deserialize)]
struct RawRoot {
    name: Option<String>,
    #[serde(default)]
    dependencies: Vec<RawDep>,
}

/// A direct dependency; its own `dependencies` are skipped, not built.
#[derive(serde::Deserialize)]
struct RawDep {
    key: Option<String>,
    name: Option<String>,
    version: Option<String>,
    #[serde(rename = "apparentName")]
    apparent_name: Option<String>,
}

/// Parses `mod graph --output=json` → `(root module name, direct dependencies)` in output order. A dependency without
/// `name` takes it from its `key` (`name@version`). Invalid JSON is an error (Bazel prints the graph even when the
/// command reports errors, so callers parse stdout regardless of the exit code, as HG does).
pub fn parse_mod_graph_direct_deps(json: &str) -> Result<(String, Vec<ModuleDep>), CliError> {
    let root: RawRoot =
        serde_json::from_str(json).map_err(|e| CliError::Parse(format!("`mod graph` output is not JSON: {e}")))?;
    let deps = root
        .dependencies
        .into_iter()
        .filter_map(|d| {
            let (key_name, key_version) = match d.key.as_deref() {
                Some(k) => k.split_once('@').map_or((k, ""), |(n, v)| (n, v)),
                None => ("", ""),
            };
            let name = non_empty(d.name).or_else(|| non_empty(Some(key_name.to_string())))?;
            let version = d.version.unwrap_or_else(|| key_version.to_string());
            Some(ModuleDep { name, apparent_name: non_empty(d.apparent_name), version })
        })
        .collect();
    Ok((root.name.unwrap_or_default(), deps))
}

/// The repository a failed `mod show_repo` complained about (port of HG `ModuleResolver.extractBadRepoFromError`,
/// <https://github.com/bazelbuild/bazel/issues/28601>): the batch can be retried without it. `None` for other errors.
pub fn bad_repo_from_stderr(stderr: &str) -> Option<String> {
    const PATTERNS: [&str; 3] = [
        r"In repo argument ([^\s:]+): no such repo\.",
        r"In repo argument ([^\s:]+): No repo visible as .* from @.* repository .*",
        r"In repo argument ([^\s:]+): Module .* does not exist in the dependency graph\..*",
    ];
    let regexes: Vec<regex_lite::Regex> = PATTERNS.iter().filter_map(|p| regex_lite::Regex::new(p).ok()).collect();
    stderr.lines().find_map(|line| {
        regexes.iter().find_map(|re| re.captures(line).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
    })
}
