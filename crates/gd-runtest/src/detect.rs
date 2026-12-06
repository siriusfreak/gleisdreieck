//! Source file → gutter entries → candidate targets (DESIGN.md §4.5.2).
//!
//! Scanners are token/line based (no parser): JVM (`jvm`), Go (`go`), Python (`python`), C/C++ googletest (`cc`).
//! Target matching ports HG `JvmEntryPointMatcher.kt` and `PythonBazelRunUtils.kt:33-81`.

mod cc;
mod derived;
mod go;
mod jvm;
mod lex;
mod python;

pub use gd_index::Lang;

use lex::Flavor;

/// Language of a source path by extension (`Lang::Other` when unknown).
pub fn lang_for_path(path: &str) -> Lang {
    gd_index::lang_of_file(path).unwrap_or(Lang::Other)
}

/// The googletest macro of a [`EntryKind::Gtest`] entry (selects the filter form, §4.5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GtestKind {
    /// `TEST(Suite, Name)`.
    #[default]
    Test,
    /// `TEST_F(Fixture, Name)`, or a fixture class deriving from `testing::Test`.
    TestF,
    /// `TEST_P(Fixture, Name)` (value-parameterised; instantiations prefix the suite: `Inst/Fixture.Name/0`), or a
    /// fixture class deriving from `testing::TestWithParam<…>`.
    TestP,
    /// `TYPED_TEST(Suite, Name)` (`Suite/0.Name`).
    TypedTest,
    /// `TYPED_TEST_P(Suite, Name)` (`Inst/Suite/0.Name`).
    TypedTestP,
}

/// What a gutter entry runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// JVM test class (binary name, `com.x.Outer$Inner`).
    TestClass { fqcn: String },
    /// JVM test method.
    TestMethod { fqcn: String, method: String },
    /// Go `func TestX(t *testing.T)`.
    GoTest { name: String },
    /// Go `t.Run("sub", …)` chain: `["TestX", "sub", "subsub"]` (raw names as written).
    GoSubtest { path: Vec<String> },
    /// pytest test function (`class` = `Outer::Inner` chain of `Test*` classes, `None` at module level).
    PyTestFunc { class: Option<String>, func: String },
    /// pytest `Test*` class.
    PyTestClass { class: String },
    /// googletest test (`name` = `None` for a fixture class).
    Gtest { suite: String, name: Option<String>, kind: GtestKind },
    /// `main` / `if __name__ == "__main__":`.
    Main,
    /// `unittest.TestCase` method (HG passes `Class.method` as a test argument).
    UnittestMethod { class: String, method: String },
    /// `unittest.TestCase` subclass.
    UnittestClass { class: String },
}

impl EntryKind {
    /// A test entry (everything but [`EntryKind::Main`]).
    pub fn is_test(&self) -> bool {
        !matches!(self, EntryKind::Main)
    }

    /// Short display name: `FooTest.testBar`, `TestX/sub`, `Suite.Name`, `test_x`, `main`.
    pub fn display_name(&self) -> String {
        let short = |fqcn: &str| fqcn.rsplit(['.', '$']).next().unwrap_or(fqcn).to_string();
        match self {
            EntryKind::TestClass { fqcn } => short(fqcn),
            EntryKind::TestMethod { fqcn, method } => format!("{}.{method}", short(fqcn)),
            EntryKind::GoTest { name } => name.clone(),
            EntryKind::GoSubtest { path } => path.join("/"),
            EntryKind::PyTestFunc { class: Some(c), func } => format!("{c}::{func}"),
            EntryKind::PyTestFunc { class: None, func } => func.clone(),
            EntryKind::PyTestClass { class } | EntryKind::UnittestClass { class } => class.clone(),
            EntryKind::UnittestMethod { class, method } => format!("{class}.{method}"),
            EntryKind::Gtest { suite, name: Some(n), .. } => format!("{suite}.{n}"),
            EntryKind::Gtest { suite, name: None, .. } => suite.clone(),
            EntryKind::Main => "main".to_string(),
        }
    }
}

/// One gutter entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Entry {
    /// 0-based.
    pub line: u32,
    /// What the gutter runs.
    pub kind: EntryKind,
}

/// Regex/line scanners (§4.5.2); gtest entries record TEST/TEST_F/TEST_P/TYPED_TEST/TYPED_TEST_P.
///
/// Entries are sorted by line. Bounded: at most one entry per token.
pub fn scan(lang: Lang, text: &str) -> Vec<Entry> {
    match lang {
        Lang::Java => jvm::scan(text, Flavor::Java),
        Lang::Kotlin => jvm::scan(text, Flavor::Kotlin),
        Lang::Scala => jvm::scan(text, Flavor::Scala),
        Lang::Go => go::scan(text),
        Lang::Python => python::scan(text),
        Lang::Cc => cc::scan(text),
        Lang::Proto | Lang::Shell | Lang::Other => Vec::new(),
    }
}

fn is_jvm(t: &gd_index::TargetSummary) -> bool {
    t.langs.iter().any(|l| matches!(l, Lang::Java | Lang::Kotlin | Lang::Scala))
        || ["java_", "kt_", "scala_"].iter().any(|p| t.kind.starts_with(p))
}

/// The class a JVM target runs: `test_class`/`main_class`, else the class rules_java / rules_kotlin derive
/// (HG `JvmEntryPointMatcher.entryPointClass`). `None` when it cannot be told.
pub fn entry_point_class(t: &gd_index::TargetSummary) -> Option<String> {
    if t.is_test {
        if let Some(c) = &t.test_class {
            return Some(c.clone());
        }
        match t.kind.as_str() {
            // A java_test with a custom runner in main_class and no test_class: no guess (HG).
            "java_test" if t.main_class.is_none() => derived::rules_java_primary_class(&t.label, &t.srcs),
            "kt_jvm_test" => derived::rules_kotlin_test_class(&t.label, &t.srcs),
            _ => None,
        }
    } else if t.is_executable {
        if let Some(c) = &t.main_class {
            return Some(c.clone());
        }
        match t.kind.as_str() {
            "java_binary" => derived::rules_java_primary_class(&t.label, &t.srcs),
            _ => None,
        }
    } else {
        None
    }
}

/// HG `JvmEntryPointMatcher`: does `fqcn` (binary name) match the target's `test_class`/`main_class`, or — when
/// unset — the class derived the rules_java way (`_java_segments`: java/, javatests/, src/main/java/, …, + target
/// name) or the rules_kotlin way? `None` = cannot tell.
///
/// As in HG the entry point may be the class holding the element or any class it holds: `com.x.Outer` matches
/// `com.x.Outer$Inner` both ways. For a method entry ([`filter_candidates`]) only the classes
/// holding it count.
pub fn entry_class_matches(t: &gd_index::TargetSummary, fqcn: &str) -> Option<bool> {
    class_matches(t, fqcn, true)
}

/// [`entry_class_matches`] for a gutter entry: a [`EntryKind::TestMethod`] matches only its own class and the
/// classes enclosing it (HG `collectClassNames` of a method element), not a class nested in its class — running
/// `Outer$Inner` with the filter `Outer.testA$` finds no test.
fn entry_matches(t: &gd_index::TargetSummary, entry: &EntryKind, fqcn: &str) -> Option<bool> {
    class_matches(t, fqcn, !matches!(entry, EntryKind::TestMethod { .. }))
}

fn class_matches(t: &gd_index::TargetSummary, fqcn: &str, inner_too: bool) -> Option<bool> {
    if !is_jvm(t) {
        return None;
    }
    let entry = entry_point_class(t)?;
    let nested = |outer: &str, inner: &str| inner.strip_prefix(outer).is_some_and(|r| r.starts_with('$'));
    Some(entry == fqcn || nested(&entry, fqcn) || (inner_too && nested(fqcn, &entry)))
}

/// Candidates for one gutter entry: when a target answers `Some(true)`, those answering `Some(false)` are dropped
/// (`None` = cannot tell stays); if none does, all are kept (HG). Python
/// `Main` entries only in a target's `main_file` (HG `PythonBazelRunUtils.kt:33-81`).
pub fn filter_candidates<'a>(
    cands: Vec<&'a gd_index::TargetSummary>,
    entry: &EntryKind,
    ws_rel_path: &str,
) -> Vec<&'a gd_index::TargetSummary> {
    let lang = lang_for_path(ws_rel_path);
    if lang == Lang::Python && *entry == EntryKind::Main {
        return cands.into_iter().filter(|t| is_python_main_file(t, ws_rel_path)).collect();
    }
    let fqcn = match entry {
        EntryKind::TestClass { fqcn } | EntryKind::TestMethod { fqcn, .. } => Some(fqcn.clone()),
        EntryKind::Main if matches!(lang, Lang::Java | Lang::Kotlin | Lang::Scala) => {
            main_class_from_path(ws_rel_path, lang)
        }
        _ => None,
    };
    let Some(fqcn) = fqcn else { return cands };
    let matches: Vec<Option<bool>> = cands.iter().map(|t| entry_matches(t, entry, &fqcn)).collect();
    if !matches.contains(&Some(true)) {
        return cands;
    }
    // HG `BazelContainingTargetsLocationsProvider`: YES and UNSURE stay, only NO is dropped.
    cands.into_iter().zip(matches).filter(|(_, m)| *m != Some(false)).map(|(t, _)| t).collect()
}

/// The class of a `main` in a JVM file, by path (`Foo.kt` → `FooKt`, the Kotlin file facade).
fn main_class_from_path(ws_rel_path: &str, lang: Lang) -> Option<String> {
    let class = derived::class_from_path(ws_rel_path)?;
    Some(if lang == Lang::Kotlin { format!("{class}Kt") } else { class })
}

/// HG `isMainFileInTarget`: binaries and tests only; `main_file` (the `main` attribute, else `<name>.py`).
fn is_python_main_file(t: &gd_index::TargetSummary, ws_rel_path: &str) -> bool {
    if !t.is_runnable() {
        return false;
    }
    match &t.main_file {
        Some(m) => m == ws_rel_path,
        None => gd_core::paths::file_name(ws_rel_path) == format!("{}.py", t.name()),
    }
}

/// The whole §4.5.2 candidate rule for one entry: test entries → owning test targets (else the test targets among
/// `executables_for_file`); `Main` → owning binaries (else `executables_for_file` binaries); then
/// [`filter_candidates`]. Sorted by label, external targets excluded.
pub fn candidates<'a>(
    index: &'a gd_index::TargetIndex,
    entry: &EntryKind,
    ws_rel_path: &str,
) -> Vec<&'a gd_index::TargetSummary> {
    let want = |t: &&gd_index::TargetSummary| {
        !t.external
            && if entry.is_test() {
                t.is_test
            } else {
                t.is_executable || (lang_for_path(ws_rel_path) == Lang::Python && t.is_test)
            }
    };
    let mut c: Vec<&gd_index::TargetSummary> = index.targets_for_file(ws_rel_path).into_iter().filter(want).collect();
    if c.is_empty() {
        c = index.executables_for_file(ws_rel_path).into_iter().filter(want).collect();
    }
    c.sort_by(|a, b| a.label.cmp(&b.label));
    c.dedup_by(|a, b| a.label == b.label);
    filter_candidates(c, entry, ws_rel_path)
}

/// The 0-based line of the entry for a test-tree node (`suite`, `case` as named by [`crate::testtree`]), from a
/// [`scan`] of the source file. Used for test-tree locations (§4.4.4 step 3).
pub fn locate(entries: &[Entry], suite: &str, case: Option<&str>) -> Option<u32> {
    let strip_inst = |s: &str| -> String {
        // `Inst/Fixture` → `Fixture`, `TypedAdd/0` → `TypedAdd`, `Inst/Typed/0` → `Typed`
        let parts: Vec<&str> = s.split('/').collect();
        match parts.as_slice() {
            [a] => (*a).to_string(),
            [a, b] if b.chars().all(|c| c.is_ascii_digit()) => (*a).to_string(),
            [_, b] => (*b).to_string(),
            [_, b, ..] => (*b).to_string(),
            [] => String::new(),
        }
    };
    let gtest_case = |c: &str| c.split('/').next().unwrap_or(c).to_string();
    let go_norm = |s: &str| s.replace(' ', "_");
    let py_suite = |s: &str| s.split_once(".py::").map(|(_, c)| c.to_string());
    let found = entries.iter().find(|e| match (&e.kind, case) {
        (EntryKind::TestMethod { fqcn, method }, Some(c)) => {
            (fqcn == suite || fqcn.replace('$', ".") == suite) && method == c
        }
        (EntryKind::TestClass { fqcn }, None) => fqcn == suite || fqcn.replace('$', ".") == suite,
        (EntryKind::GoTest { name }, None) => name == suite,
        (EntryKind::GoTest { name }, Some(c)) => suite.is_empty() && name == c,
        (EntryKind::GoSubtest { path }, Some(c)) => {
            let mut want: Vec<String> = vec![suite.to_string()];
            want.extend(c.split('/').map(str::to_string));
            path.len() == want.len() && path.iter().zip(&want).all(|(a, b)| go_norm(a) == *b)
        }
        (EntryKind::PyTestFunc { class, func }, Some(c)) => {
            func == c.split('[').next().unwrap_or(c) && *class == py_suite(suite)
        }
        (EntryKind::PyTestClass { class }, None) => py_suite(suite).as_deref() == Some(class.as_str()),
        (EntryKind::UnittestMethod { class, method }, Some(c)) => class == suite && method == c,
        (EntryKind::UnittestClass { class }, None) => class == suite,
        (EntryKind::Gtest { suite: s, name: Some(n), .. }, Some(c)) => *s == strip_inst(suite) && *n == gtest_case(c),
        (EntryKind::Gtest { suite: s, name: None, .. }, None) => *s == strip_inst(suite),
        _ => false,
    });
    found.map(|e| e.line)
}
