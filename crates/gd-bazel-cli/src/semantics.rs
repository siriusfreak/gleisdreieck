//! `bazel info starlark-semantics` (port of HG `BazelInfoResolver.parseStarlarkSemantics`, idea from
//! <https://github.com/bazelbuild/bazel/issues/21303#issuecomment-2007628330>).

use crate::StarlarkSemantics;
use crate::bazel_info::FALLBACK_VERSION;
use gd_core::BazelVersion;

/// Bazel 8 autoloads these rule sets by default (`--incompatible_autoload_externally`); 7 bundles them, 9+ has none.
const BAZEL8_DEFAULT_AUTOLOADS: [&str; 3] = ["rules_python", "rules_java", "rules_android"];

fn major(v: Option<&BazelVersion>) -> u32 {
    v.map_or(FALLBACK_VERSION.major, |v| v.major)
}

impl StarlarkSemantics {
    /// Parses the `starlark-semantics` value (`StarlarkSemantics{enable_bzlmod=false, …, name=[a, b]}`). Unknown and
    /// malformed entries are ignored; the result never fails.
    pub fn parse(s: &str) -> Self {
        Self {
            enable_bzlmod: find_bool(s, "enable_bzlmod"),
            enable_workspace: find_bool(s, "enable_workspace"),
            autoload_externally: find_list(s, "incompatible_autoload_externally"),
            disable_autoloads_in_main_repo: find_bool(s, "incompatible_disable_autoloads_in_main_repo"),
            type_syntax: find_bool(s, "experimental_starlark_type_syntax"),
            types_allowed_paths: find_list(s, "experimental_starlark_types"),
            disallow_empty_glob: find_bool(s, "incompatible_disallow_empty_glob"),
            raw: s.trim().to_string(),
        }
    }

    /// Bzlmod enabled: `enable_bzlmod`, default `major >= 7` (unknown release: [`FALLBACK_VERSION`]).
    pub fn bzlmod(&self, v: Option<&BazelVersion>) -> bool {
        self.enable_bzlmod.unwrap_or(major(v) >= 7)
    }

    /// WORKSPACE enabled: `enable_workspace`, default `major <= 7`.
    pub fn workspace(&self, v: Option<&BazelVersion>) -> bool {
        self.enable_workspace.unwrap_or(major(v) <= 7)
    }

    /// Rule sets / symbols autoloaded in the main repository: empty when
    /// `incompatible_disable_autoloads_in_main_repo` (default on 9+); else the `incompatible_autoload_externally`
    /// items with a leading `+` and then `@` removed; else the Bazel 8 default (`rules_python, rules_java,
    /// rules_android`) or nothing.
    pub fn external_autoloads(&self, v: Option<&BazelVersion>) -> Vec<String> {
        let major = major(v);
        if self.disable_autoloads_in_main_repo.unwrap_or(major >= 9) {
            return Vec::new();
        }
        match &self.autoload_externally {
            Some(items) => items
                .iter()
                .map(|it| {
                    let it = it.trim();
                    let it = it.strip_prefix('+').unwrap_or(it);
                    it.strip_prefix('@').unwrap_or(it).to_string()
                })
                .filter(|it| !it.is_empty())
                .collect(),
            None if major == 8 => BAZEL8_DEFAULT_AUTOLOADS.iter().map(|s| (*s).to_string()).collect(),
            None => Vec::new(),
        }
    }
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Every position where `name=` starts and is not preceded by `[\w+-]` (HG `(?<![\w+-])NAME=`); yields the text after
/// the `=`.
fn values_of<'a>(s: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    s.match_indices(name).filter_map(move |(idx, _)| {
        let before = s.get(..idx).and_then(|p| p.chars().next_back());
        if before.is_some_and(|c| is_word_char(c) || c == '+' || c == '-') {
            return None;
        }
        s.get(idx + name.len()..)?.strip_prefix('=')
    })
}

/// `NAME=(true|false)\b`, first match.
fn find_bool(s: &str, name: &str) -> Option<bool> {
    values_of(s, name).find_map(|rest| {
        let (value, after) = if let Some(after) = rest.strip_prefix("true") {
            (true, after)
        } else {
            (false, rest.strip_prefix("false")?)
        };
        (!after.starts_with(is_word_char)).then_some(value)
    })
}

/// `NAME=\[([^]]*)]`, first match; items split on `,`, trimmed, empty ones dropped.
fn find_list(s: &str, name: &str) -> Option<Vec<String>> {
    values_of(s, name).find_map(|rest| {
        let inner = rest.strip_prefix('[')?;
        let end = inner.find(']')?;
        let inner = inner.get(..end)?;
        Some(inner.split(',').map(str::trim).filter(|it| !it.is_empty()).map(str::to_string).collect())
    })
}
