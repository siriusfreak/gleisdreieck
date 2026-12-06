//! Test filters for gutter entries and reruns (hirschgarten-run-ui.md §4.3) with the two corrections of DESIGN.md
//! §4.5.2: Go anchors each level of a subtest path, and googletest uses the instantiation-aware patterns.
//!
//! Sources: HG `BazelJavaRunConfigurationProducer.kt` (`getTestFilter`), `DefaultJvmTestRerunExtension.kt`,
//! `BazelGoRunConfigurationProducer.kt` (`regexifyTestFilter`), `BazelGoTestRerunExtension.kt`,
//! `PythonBazelRunUtils.kt` (test arguments), `PythonBazelTestHandler.kt` (`PYTEST_ADDOPTS`),
//! `BazelGoTestHandler.kt` (`GO_TEST_WRAP_TESTV`), `GoogleTestSupport.kt` (`:`-joined patterns).

use super::detect::{self, EntryKind, GtestKind};
use gd_index::Lang;

/// `--test_filter`, `--test_arg` and `--test_env` values of one selection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct FilterArgs {
    /// `--test_filter=` value.
    pub test_filter: Option<String>,
    /// `--test_arg=` values (pytest node ids, unittest names).
    pub test_args: Vec<String>,
    /// `--test_env=K=V` pairs (language env, [`lang_env`]).
    pub test_env: Vec<(String, String)>,
}

impl FilterArgs {
    /// `--test_filter=…`, `--test_arg=…`…, `--test_env=K=V`… (the `start_run` extra args of §4.4.3).
    pub fn flags(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(f) = &self.test_filter {
            out.push(format!("--test_filter={f}"));
        }
        out.extend(self.test_args.iter().map(|a| format!("--test_arg={a}")));
        out.extend(self.test_env.iter().map(|(k, v)| format!("--test_env={k}={v}")));
        out
    }

    /// No filter, argument or environment.
    pub fn is_empty(&self) -> bool {
        self.test_filter.is_none() && self.test_args.is_empty() && self.test_env.is_empty()
    }
}

/// `PYTEST_ADDOPTS` value HG adds for Python tests (`${XML_OUTPUT_FILE}` is literal; pytest expands it).
pub const PYTEST_JUNITXML: &str = "--junitxml=${XML_OUTPUT_FILE} -o junit_family=xunit1";

/// Go: `GO_TEST_WRAP_TESTV=1`; Python: `PYTEST_ADDOPTS` junitxml (HG).
pub fn lang_env(lang: Lang) -> Vec<(String, String)> {
    match lang {
        Lang::Go => vec![("GO_TEST_WRAP_TESTV".to_string(), "1".to_string())],
        Lang::Python => vec![("PYTEST_ADDOPTS".to_string(), PYTEST_JUNITXML.to_string())],
        _ => Vec::new(),
    }
}

/// Merges user test env into `base` (HG): later keys win, except `PYTEST_ADDOPTS`, where a user value without
/// `junitxml` gets the junitxml options appended and a user value with `junitxml` replaces ours.
pub fn merge_env(base: &[(String, String)], user: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = base.to_vec();
    for (k, v) in user {
        let merged = if k == "PYTEST_ADDOPTS"
            && out.iter().any(|(bk, bv)| bk == k && bv == PYTEST_JUNITXML)
            && !v.contains("junitxml")
        {
            format!("{v} {PYTEST_JUNITXML}")
        } else {
            v.clone()
        };
        match out.iter_mut().find(|(bk, _)| bk == k) {
            Some(slot) => slot.1 = merged,
            None => out.push((k.clone(), merged)),
        }
    }
    out
}

/// Go `regexp` metacharacters (HG `isRegexCharNeedingEscaping`).
fn go_escape(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `^TestX$/^sub$`: each level anchored and escaped, spaces → `_` (Go's subtest name rewriting).
pub fn go_filter(levels: &[String]) -> String {
    levels.iter().map(|l| format!("^{}$", go_escape(&l.replace(' ', "_")))).collect::<Vec<_>>().join("/")
}

/// HG `getTestFilter`: `com.x.Outer.Inner` / `com.x.FooTest.testBar$` (`$` of nested classes → `.`).
pub fn jvm_filter(class: &str, method: Option<&str>) -> String {
    let class = class.replace('$', ".");
    match method {
        Some(m) => format!("{class}.{m}$"),
        None => class,
    }
}

/// googletest pattern for a scanned entry (`name` = `None` → the whole suite).
pub fn gtest_pattern(suite: &str, name: Option<&str>, kind: GtestKind) -> String {
    let n = name.unwrap_or("*");
    match kind {
        GtestKind::Test | GtestKind::TestF => format!("{suite}.{n}"),
        GtestKind::TestP => format!("*/{suite}.{n}/*"),
        GtestKind::TypedTest => format!("{suite}/*.{n}"),
        GtestKind::TypedTestP => format!("*/{suite}/*.{n}"),
    }
}

fn args(test_args: Vec<String>, lang: Lang) -> FilterArgs {
    FilterArgs { test_filter: None, test_args, test_env: lang_env(lang) }
}

fn filtered(filter: String, lang: Lang) -> FilterArgs {
    FilterArgs { test_filter: Some(filter), test_args: Vec::new(), test_env: lang_env(lang) }
}

/// hirschgarten-run-ui.md §4.3 with two corrections: Go anchors **each level** (`^TestX$/^sub$`, regex-escaped,
/// spaces → `_`); gtest uses `*/Suite.Name/*` for TEST_P, `Suite/*.Name` for TYPED_TEST, `*/Suite/*.Name` for
/// TYPED_TEST_P (CIDR patterns, joined with `:`).
///
/// Test entries also carry [`lang_env`] in `test_env`; `Main` gives empty args.
pub fn for_entry(lang: Lang, e: &detect::EntryKind, ws_rel_path: &str) -> FilterArgs {
    match e {
        EntryKind::Main => FilterArgs::default(),
        EntryKind::TestClass { fqcn } => filtered(jvm_filter(fqcn, None), lang),
        EntryKind::TestMethod { fqcn, method } => filtered(jvm_filter(fqcn, Some(method)), lang),
        EntryKind::GoTest { name } => filtered(go_filter(std::slice::from_ref(name)), lang),
        EntryKind::GoSubtest { path } => filtered(go_filter(path), lang),
        EntryKind::PyTestFunc { class, func } => {
            let id = match class {
                Some(c) => format!("{ws_rel_path}::{c}::{func}"),
                None => format!("{ws_rel_path}::{func}"),
            };
            args(vec![id], lang)
        }
        EntryKind::PyTestClass { class } => args(vec![format!("{ws_rel_path}::{class}")], lang),
        EntryKind::UnittestMethod { class, method } => args(vec![format!("{class}.{method}")], lang),
        EntryKind::UnittestClass { class } => args(vec![class.clone()], lang),
        EntryKind::Gtest { suite, name, kind } => filtered(gtest_pattern(suite, name.as_deref(), *kind), lang),
    }
}

/// A pytest suite name of the test tree (`path/to/x.py` or `path/to/x.py::Class`).
fn is_pytest_suite(suite: &str) -> bool {
    suite.ends_with(".py") || suite.contains(".py::")
}

/// Rerun filter for `failed` test paths **below** the target node (`[suite, case]`, `[suite]`; Go also `[test]` for a
/// top-level test without subtests; `[]` = the whole target → no filter):
/// `A.b$|C.d$` (JVM), `^A$|^B$` / `^A$/^s$` (Go), `Suite.T:Suite.U` (gtest), pytest node ids / unittest names as
/// test arguments (Python).
///
/// Go joins top-level names (HG `BazelGoTestRerunExtension`) unless all paths are subtests of one test at the same
/// depth below one parent, which is expressed exactly (`^T$/^p$/^s1$|^s2$`).
pub fn for_rerun(lang: Lang, failed: &[Vec<String>]) -> FilterArgs {
    if failed.is_empty() || failed.iter().any(|p| p.is_empty()) {
        return FilterArgs { test_env: lang_env(lang), ..FilterArgs::default() };
    }
    let mut parts: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !parts.contains(&s) {
            parts.push(s);
        }
    };
    match lang {
        Lang::Java | Lang::Kotlin | Lang::Scala => {
            for p in failed {
                let (class, method) = match p.as_slice() {
                    [c] => (c.as_str(), None),
                    [c, .., m] => (c.as_str(), Some(m.as_str())),
                    [] => continue,
                };
                push(jvm_filter(class, method));
            }
            filtered(parts.join("|"), lang)
        }
        Lang::Go => filtered(go_rerun(failed), lang),
        Lang::Cc => {
            for p in failed {
                match p.as_slice() {
                    [s] => push(format!("{s}.*")),
                    [s, .., c] => push(format!("{s}.{c}")),
                    [] => {}
                }
            }
            filtered(parts.join(":"), lang)
        }
        Lang::Python => {
            for p in failed {
                match p.as_slice() {
                    [s] => push(s.clone()),
                    [s, .., c] if is_pytest_suite(s) => push(format!("{s}::{c}")),
                    [s, .., c] => push(format!("{s}.{c}")),
                    [] => {}
                }
            }
            args(parts, lang)
        }
        Lang::Proto | Lang::Shell | Lang::Other => FilterArgs::default(),
    }
}

fn go_rerun(failed: &[Vec<String>]) -> String {
    // Full Go names: [top, sub/sub] or [top] → "top/sub/sub".
    let names: Vec<Vec<String>> = failed
        .iter()
        .map(|p| {
            let mut levels: Vec<String> = Vec::new();
            for part in p.iter().filter(|s| !s.is_empty()) {
                levels.extend(part.split('/').map(str::to_string));
            }
            levels
        })
        .filter(|l| !l.is_empty())
        .collect();
    let mut tops: Vec<&str> = Vec::new();
    for n in &names {
        if let Some(t) = n.first()
            && !tops.contains(&t.as_str())
        {
            tops.push(t);
        }
    }
    if let ([top], Some(first)) = (tops.as_slice(), names.first()) {
        let depth = first.len();
        let parent: Vec<&String> = first.iter().take(depth.saturating_sub(1)).collect();
        let same_shape = depth >= 2
            && names.iter().all(|n| n.len() == depth && n.iter().take(depth - 1).collect::<Vec<_>>() == parent);
        if same_shape {
            let mut leaves: Vec<String> = Vec::new();
            for n in &names {
                if let Some(l) = n.last()
                    && !leaves.contains(l)
                {
                    leaves.push(l.clone());
                }
            }
            let prefix: Vec<String> = parent.iter().map(|s| (*s).clone()).collect();
            let leaf = leaves.iter().map(|l| go_filter(std::slice::from_ref(l))).collect::<Vec<_>>().join("|");
            return format!("{}/{leaf}", go_filter(&prefix));
        }
        return go_filter(&[(*top).to_string()]);
    }
    tops.iter().map(|t| go_filter(&[(*t).to_string()])).collect::<Vec<_>>().join("|")
}
