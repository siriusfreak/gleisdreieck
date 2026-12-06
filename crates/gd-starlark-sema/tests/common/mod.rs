//! Shared test support: `TestWorld` (a [`World`] over `MemVfs`), IntelliJ highlighting markup, HG case files.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice
)]

use gd_builtins::{Builtins, Env, EnvSet, Function, Origin, Param, ParamKind};
use gd_core::{BazelVersion, Diag, MemVfs, Severity, TextRange, Vfs, paths};
use gd_label::{RepoMapping, Resolved, Resolver};
use gd_starlark_sema::{Analysis, TargetHint, World};
use gd_starlark_syntax::{Parse, file_kind, parse};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

pub const WS: &str = "/ws";

/// Which builtins a [`TestWorld`] answers with.
pub enum Bi {
    /// The real data of a Bazel version.
    Real(&'static Builtins),
    /// A hand-written set.
    Own(Builtins),
}

/// A [`World`] over an in-memory workspace rooted at `/ws`.
pub struct TestWorld {
    pub vfs: MemVfs,
    pub mapping: RepoMapping,
    pub output_base: Option<String>,
    pub path: String,
    pub text: String,
    pub builtins: Bi,
    pub version: Option<BazelVersion>,
    /// `incompatible_disallow_empty_glob` of the starlark semantics (`None` = not reported).
    pub disallow_empty_glob: Option<bool>,
    pub targets: Vec<TargetHint>,
    pub bzl: Vec<String>,
    pub loaded_elsewhere: HashSet<String>,
    /// Paths for which `read_parsed` / `glob` / `resolve_label` answer "unknown".
    pub unknown: bool,
    pub with_text: bool,
    /// Emulate HG's loads index by scanning the workspace (slow; off for bulk tests).
    pub scan_loads: bool,
    cache: RefCell<HashMap<String, Rc<(String, Parse)>>>,
}

pub fn empty_builtins() -> Builtins {
    Builtins::from_functions("", Vec::new())
}

impl TestWorld {
    /// A document at `/ws/<rel>` with `text`; `/ws/MODULE.bazel` marks the repository root.
    pub fn new(rel: &str, text: &str) -> TestWorld {
        let path = paths::join(WS, rel);
        let mut vfs = MemVfs::new();
        vfs.add(&path, text);
        if rel != "MODULE.bazel" {
            vfs.add("/ws/MODULE.bazel", "");
        }
        TestWorld {
            vfs,
            mapping: RepoMapping::main_only(WS),
            output_base: None,
            path,
            text: text.to_string(),
            builtins: Bi::Own(empty_builtins()),
            version: None,
            disallow_empty_glob: None,
            targets: Vec::new(),
            bzl: Vec::new(),
            loaded_elsewhere: HashSet::new(),
            unknown: false,
            with_text: true,
            scan_loads: true,
            cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn file(mut self, rel: &str, text: &str) -> Self {
        self.vfs.add(&paths::join(WS, rel), text);
        self
    }

    pub fn abs_file(mut self, abs: &str, text: &str) -> Self {
        self.vfs.add(abs, text);
        self
    }

    pub fn real_builtins(mut self, version: &str) -> Self {
        self.builtins = Bi::Real(gd_builtins::builtins(version));
        self
    }

    pub fn own_builtins(mut self, b: Builtins) -> Self {
        self.builtins = Bi::Own(b);
        self
    }

    pub fn version(mut self, v: &str) -> Self {
        self.version = BazelVersion::parse(v);
        self
    }

    pub fn targets(mut self, labels: &[(&str, &str)]) -> Self {
        self.targets = labels
            .iter()
            .map(|(l, k)| TargetHint {
                label: (*l).to_string(),
                kind: (*k).to_string(),
                is_test: k.ends_with("_test"),
                is_executable: k.ends_with("_binary") || k.ends_with("_test"),
            })
            .collect();
        self
    }

    pub fn parse(&self) -> (Parse, Analysis) {
        let p = parse(&self.text);
        let a = gd_starlark_sema::analyze(&p, file_kind(&self.path));
        (p, a)
    }

    fn resolver(&self) -> Resolver<'_> {
        Resolver { vfs: &self.vfs, mapping: &self.mapping, output_base: self.output_base.as_deref() }
    }

    fn all_files(&self, dir: &str, out: &mut Vec<String>) {
        for e in self.vfs.list_dir(dir).unwrap_or_default() {
            let child = paths::join(dir, &e.name);
            if e.is_dir {
                self.all_files(&child, out);
            } else {
                out.push(child);
            }
        }
    }

    fn files_below(&self, dir: &str, rel: &str, out: &mut Vec<String>, limit: usize) {
        let Some(entries) = self.vfs.list_dir(dir) else { return };
        for e in entries {
            if out.len() >= limit {
                return;
            }
            let child = paths::join(dir, &e.name);
            let child_rel = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if e.is_dir {
                if gd_label::build_file_in(&self.vfs, &child).is_none() {
                    self.files_below(&child, &child_rel, out, limit);
                }
            } else if !gd_label::BUILD_FILES.contains(&e.name.as_str()) {
                out.push(child_rel);
            }
        }
    }
}

impl World for TestWorld {
    fn file_path(&self) -> &str {
        &self.path
    }
    fn builtins(&self) -> &Builtins {
        match &self.builtins {
            Bi::Real(b) => b,
            Bi::Own(b) => b,
        }
    }
    fn bazel_version(&self) -> Option<&BazelVersion> {
        self.version.as_ref()
    }
    fn disallow_empty_glob(&self) -> Option<bool> {
        self.disallow_empty_glob
    }
    fn resolve_label(&self, label: &str, only_files: bool) -> Resolved {
        if self.unknown {
            return Resolved::Unknown;
        }
        self.resolver().resolve(label, &self.path, only_files)
    }
    fn read_parsed(&self, abs_path: &str) -> Option<Rc<(String, Parse)>> {
        if self.unknown {
            return None;
        }
        if let Some(p) = self.cache.borrow().get(abs_path) {
            return Some(p.clone());
        }
        let text = self.vfs.read(abs_path)?;
        let p = parse(&text);
        let rc = Rc::new((text, p));
        self.cache.borrow_mut().insert(abs_path.to_string(), rc.clone());
        Some(rc)
    }
    fn target_labels(&self, prefix: &str, limit: usize) -> Vec<TargetHint> {
        self.targets.iter().filter(|t| t.label.starts_with(prefix)).take(limit).cloned().collect()
    }
    fn package_files(&self, package_dir: &str, limit: usize) -> Vec<String> {
        let mut out = Vec::new();
        self.files_below(package_dir, "", &mut out, limit);
        out
    }
    fn bzl_labels(&self, prefix: &str, limit: usize) -> Vec<String> {
        self.bzl.iter().filter(|l| l.starts_with(prefix)).take(limit).cloned().collect()
    }
    fn glob(&self, package_dir: &str, spec: &gd_label::glob::GlobSpec) -> Option<Vec<String>> {
        if self.unknown {
            return None;
        }
        gd_label::glob::try_expand(&self.vfs, package_dir, spec)
    }
    fn label_display(&self, canonical: &str) -> String {
        gd_label::parse(canonical).map(|l| l.display_short(&self.mapping)).unwrap_or_else(|_| canonical.to_string())
    }
    /// The explicit set, else a scan of every Starlark file of the workspace (HG `StarlarkLoadsIndex.isLoaded`).
    fn is_loaded_elsewhere(&self, symbol: &str) -> bool {
        if self.loaded_elsewhere.contains(symbol) {
            return true;
        }
        if !self.scan_loads {
            return false;
        }
        let mut files = Vec::new();
        self.all_files(WS, &mut files);
        files.into_iter().filter(|f| *f != self.path).any(|f| {
            let Some(text) = self.vfs.read(&f) else { return false };
            let p = parse(&text);
            p.file.stmts.iter().any(|s| match s {
                gd_starlark_syntax::ast::Stmt::Load(l) => {
                    l.symbols.iter().any(|x| x.name.value == symbol)
                        && l.module.as_ref().is_some_and(|m| {
                            self.resolver().resolve(&m.value, &f, true) == Resolved::File(self.path.clone())
                        })
                }
                _ => false,
            })
        })
    }
    fn document_text(&self) -> Option<&str> {
        self.with_text.then_some(self.text.as_str())
    }
    fn file_label(&self, abs_path: &str) -> Option<String> {
        if self.unknown {
            return None;
        }
        self.resolver().label_for_file(abs_path)
    }
}

// --- markup ---------------------------------------------------------------------------------------------------------

/// An expected highlight of IntelliJ test markup.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Expected {
    pub start: u32,
    pub end: u32,
    pub severity: String,
    pub message: String,
}

/// Strips `<error descr="…">…</error>` (also `warning`, `weak_warning`, `info`, nested), `<caret>`, `<target>` and
/// `<selection>` markup. Returns the text, the expected highlights and the marker offsets by name.
pub fn strip_markup(src: &str) -> (String, Vec<Expected>, BTreeMap<String, u32>) {
    let mut out = String::new();
    let mut expected = Vec::new();
    let mut markers = BTreeMap::new();
    let mut stack: Vec<(String, u32, String)> = Vec::new();
    let mut i = 0;
    let b = src.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            let rest = &src[i..];
            let mut handled = false;
            for m in ["caret", "target", "selection", "/selection"] {
                let tag = format!("<{m}>");
                if rest.starts_with(&tag) {
                    markers.insert(m.to_string(), out.len() as u32);
                    i += tag.len();
                    handled = true;
                    break;
                }
            }
            if handled {
                continue;
            }
            let mut closed = false;
            for kind in ["error", "warning", "weak_warning", "info"] {
                let close = format!("</{kind}>");
                if rest.starts_with(&close) {
                    if let Some(pos) = stack.iter().rposition(|(k, _, _)| k == kind) {
                        let (k, start, descr) = stack.remove(pos);
                        expected.push(Expected { start, end: out.len() as u32, severity: k, message: descr });
                    }
                    i += close.len();
                    closed = true;
                    break;
                }
                let open = format!("<{kind}");
                if rest.starts_with(&open)
                    && rest[open.len()..].starts_with([' ', '>'])
                    && let Some(end) = find_tag_end(rest)
                {
                    let tag = &rest[..end];
                    let descr = attr(tag, "descr").unwrap_or_default();
                    stack.push((kind.to_string(), out.len() as u32, descr));
                    i += end + 1;
                    closed = true;
                    break;
                }
            }
            if closed {
                continue;
            }
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    expected.sort();
    (out, expected, markers)
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut in_q = false;
    let mut prev = ' ';
    for (i, c) in s.char_indices() {
        if c == '"' && prev != '\\' {
            in_q = !in_q;
        }
        if c == '>' && !in_q {
            return Some(i);
        }
        prev = c;
    }
    None
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)? + key.len();
    let mut out = String::new();
    let mut chars = tag[start..].chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            '"' => break,
            c => out.push(c),
        }
    }
    Some(out.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
}

pub fn severity_name(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
        Severity::Hint => "weak_warning",
    }
}

pub fn to_expected(d: &Diag) -> Expected {
    Expected {
        start: d.range.start,
        end: d.range.end,
        severity: severity_name(d.severity).to_string(),
        message: d.message.clone(),
    }
}

/// The diagnostic code an HG message belongs to (`None` for messages of inspections not ported in MVP).
pub fn code_for_message(m: &str) -> Option<&'static str> {
    let table: &[(&str, &str)] = &[
        ("Cannot unpack ", "assignment-arity"),
        ("Cannot assign to ", "invalid-assignment-target"),
        ("Cannot perform an augmented assignment", "invalid-assignment-target"),
        ("Conflicting ", "binding-conflict"),
        ("redeclared at top level", "binding-conflict"),
        ("Break statement must be", "control-flow"),
        ("Continue statement must be", "control-flow"),
        ("Return statements must be", "control-flow"),
        ("No arguments are allowed after **kwargs", "call-validation"),
        ("Duplicate named argument", "call-validation"),
        ("Missing required argument", "call-validation"),
        ("Only one **kwargs", "call-validation"),
        ("Multiple values for parameter", "call-validation"),
        ("Cannot find a parameter with name", "call-validation"),
        ("is not available in", "call-validation"),
        ("Missing bazel_dep to be overridden", "call-validation"),
        ("Positional argument cannot appear", "call-validation"),
        ("*args unpacking must appear", "call-validation"),
        ("Too many positional arguments", "call-validation"),
        ("This parameter is positional only", "call-validation"),
        ("Duplicate dictionary key", "dict-key"),
        ("Dictionary key must be hashable", "dict-key"),
        ("'for' statement is not allowed", "statement-placement"),
        ("`if` statements are not allowed", "statement-placement"),
        ("'if' statement is not allowed", "statement-placement"),
        ("Function declaration is not allowed", "def-in-build"),
        ("Load statements are not allowed after", "load-placement"),
        ("Load statements are not allowed in MODULE", "load-placement"),
        ("Load statements are allowed only at the top", "load-placement"),
        ("Load statement should", "load-params"),
        ("Private symbols cannot be loaded", "load-private-symbol"),
        ("Function can have at most", "param-validation"),
        ("Bare * must be followed", "param-validation"),
        ("Duplicate parameter name", "param-validation"),
        ("Mandatory parameter cannot follow", "param-validation"),
        ("is not supported in Starlark", "unsupported-python-syntax"),
        ("Chained comparisons", "unsupported-python-syntax"),
        ("Generator expressions", "unsupported-python-syntax"),
        ("Unpacking expressions", "unsupported-python-syntax"),
        ("Unsupported keyword", "reserved-keyword"),
        ("is not defined", "undefined-variable"),
        ("Unresolved reference", "unresolved-load-symbol"),
        ("is never used", "unused-declaration"),
        ("Missing closing", "unterminated-string"),
        ("Glob expression resolves", "glob-empty"),
        ("Pattern matches no file", "glob-empty"),
    ];
    table.iter().find(|(p, _)| m.contains(p)).map(|(_, c)| *c)
}

// --- HG case files ----------------------------------------------------------------------------------------------------

/// One extracted HG test case.
#[derive(Debug, Clone)]
pub struct Case {
    pub name: String,
    pub unsupported: Option<String>,
    pub version: Option<String>,
    /// Extra files `(rel path, text)`.
    pub files: Vec<(String, String)>,
    /// The document `(rel path, text with markup)`.
    pub main: (String, String),
}

pub fn third_party(rel: &str) -> String {
    format!("{}/../../third_party/hirschgarten/starlark-sema/{rel}", env!("CARGO_MANIFEST_DIR"))
}

fn testdata_file(group: &str, name: &str) -> String {
    std::fs::read_to_string(third_party(&format!("testdata/files/{group}/{name}")))
        .unwrap_or_else(|e| panic!("testdata {group}/{name}: {e}"))
}

/// Reads `testdata/<group>/<class>.cases`.
pub fn load_cases(group: &str, class: &str) -> Vec<Case> {
    let path = third_party(&format!("testdata/{group}/{class}.cases"));
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut cases = Vec::new();
    let mut cur: Option<Case> = None;
    let mut target: Option<(bool, String, Vec<String>)> = None; // (is_main, path, lines)
    let flush = |cur: &mut Option<Case>, target: &mut Option<(bool, String, Vec<String>)>| {
        if let (Some(c), Some((is_main, p, lines))) = (cur.as_mut(), target.take()) {
            let text = lines.join("\n");
            if is_main {
                c.main = (p, text);
            } else {
                c.files.push((p, text));
            }
        }
    };
    for line in src.lines() {
        if let Some(rest) = line.strip_prefix("#@@ ") {
            flush(&mut cur, &mut target);
            let (kw, arg) = rest.split_once(' ').unwrap_or((rest, ""));
            match kw {
                "case" | "end" => {
                    if let Some(c) = cur.take() {
                        cases.push(c);
                    }
                    if kw == "case" {
                        cur = Some(Case {
                            name: arg.to_string(),
                            unsupported: None,
                            version: None,
                            files: Vec::new(),
                            main: (String::new(), String::new()),
                        });
                    }
                }
                "unsupported" => cur.as_mut().unwrap().unsupported = Some(arg.to_string()),
                "version" => cur.as_mut().unwrap().version = Some(arg.to_string()),
                "file" | "main" => {
                    let is_main = kw == "main";
                    if let Some((p, src_name)) = arg.split_once(" <- ") {
                        let text = testdata_file(group, src_name);
                        let c = cur.as_mut().unwrap();
                        if is_main {
                            c.main = (p.to_string(), text);
                        } else {
                            c.files.push((p.to_string(), text));
                        }
                    } else {
                        target = Some((is_main, arg.to_string(), Vec::new()));
                    }
                }
                other => panic!("{path}: unknown directive {other}"),
            }
        } else if let Some((_, _, lines)) = target.as_mut() {
            lines.push(line.to_string());
        }
    }
    flush(&mut cur, &mut target);
    if let Some(c) = cur.take() {
        cases.push(c);
    }
    cases
}

/// Builds the world of a case (markup stripped from the document and from extra files).
pub fn case_world(c: &Case) -> (TestWorld, Vec<Expected>, BTreeMap<String, u32>) {
    let (text, expected, markers) = strip_markup(&c.main.1);
    let mut w = TestWorld::new(&c.main.0, &text);
    for (p, t) in &c.files {
        let (t, _, _) = strip_markup(t);
        w = w.file(p, &t);
    }
    if let Some(v) = &c.version {
        w = w.version(v);
    }
    (w, expected, markers)
}

/// Runs every supported case of a class and compares the diagnostics with `codes` against the markup. Returns the
/// failures as text.
pub fn run_highlighting_cases(
    group: &str,
    class: &str,
    codes: &[&str],
    skip: &[(&str, &str)],
    setup: &dyn Fn(TestWorld) -> TestWorld,
) -> (usize, Vec<String>) {
    let mut failures = Vec::new();
    let mut ran = 0;
    for c in load_cases(group, class) {
        if c.unsupported.is_some() || skip.iter().any(|(n, _)| *n == c.name) {
            continue;
        }
        ran += 1;
        let (w, expected, _) = case_world(&c);
        let w = setup(w);
        let (p, a) = w.parse();
        let actual: Vec<Expected> = {
            let mut v: Vec<Expected> = gd_starlark_sema::diagnostics(&p, &a, &w)
                .iter()
                .filter(|d| codes.contains(&d.code.as_str()))
                .map(to_expected)
                .collect();
            v.sort();
            v.dedup();
            v
        };
        let mut expected: Vec<Expected> = expected
            .into_iter()
            .filter(|e| code_for_message(&e.message).is_some_and(|code| codes.contains(&code)))
            .collect();
        expected.sort();
        if actual != expected {
            failures.push(format!(
                "[{class}] {}\n--- text ---\n{}\n--- expected ---\n{}\n--- actual ---\n{}\n",
                c.name,
                w.text,
                render(&expected, &w.text),
                render(&actual, &w.text)
            ));
        }
    }
    (ran, failures)
}

pub fn render(v: &[Expected], text: &str) -> String {
    v.iter()
        .map(|e| {
            format!(
                "  {}..{} {} {:?} {:?}",
                e.start,
                e.end,
                e.severity,
                text.get(e.start as usize..e.end as usize).unwrap_or("?"),
                e.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Asserts a class run: at least `min` cases ran and none failed.
pub fn assert_cases(class: &str, (ran, failures): (usize, Vec<String>), min: usize) {
    assert!(failures.is_empty(), "{} of {ran} {class} cases failed:\n{}", failures.len(), failures.join("\n"));
    assert!(ran >= min, "{class}: only {ran} cases ran (expected ≥ {min})");
}

// --- builtins -------------------------------------------------------------------------------------------------------

pub fn param(name: &str, positional: bool, named: bool, required: bool, default: Option<&str>) -> Param {
    let kind = if name.starts_with("**") {
        ParamKind::KwArgs
    } else if name.starts_with('*') {
        ParamKind::VarArgs
    } else {
        ParamKind::Normal
    };
    Param {
        name: name.to_string(),
        doc_html: Some(format!("<p>Doc of <code>{name}</code>.</p>")),
        default: default.map(str::to_string),
        named,
        positional,
        required,
        aliases: Vec::new(),
        kind,
    }
}

pub fn function(name: &str, envs: &[Env], params: Vec<Param>, ret: Option<&str>) -> Function {
    Function {
        name: name.to_string(),
        doc_html: Some(format!("<p>Doc of <code>{name}</code>.</p>")),
        env: envs.iter().copied().collect::<EnvSet>(),
        params,
        return_type: ret.map(str::to_string),
        origin: Origin::Bazel,
    }
}

/// HG `TestStarlarkGlobalFunctionProvider` of `StarlarkFunctionCallValidationInspectionTest`.
pub fn call_validation_builtins() -> Builtins {
    let all = Env::ALL;
    let mut with_alias = param("argOne", true, true, true, None);
    with_alias.aliases = vec!["argOneAlias".to_string()];
    Builtins::from_functions(
        "test",
        vec![
            function("glob", &[Env::Build], vec![param("include", true, true, false, Some("[]"))], Some("list")),
            function(
                "simple",
                &[Env::Module],
                vec![
                    param("argOne", true, false, true, None),
                    param("argTwo", true, true, true, None),
                    param("*args", true, false, false, None),
                    param("**kwargs", false, true, false, None),
                ],
                None,
            ),
            function(
                "simpleWithoutKwArgs",
                &all,
                vec![param("argOne", true, false, true, None), param("argTwo", true, true, true, None)],
                None,
            ),
            function(
                "positionalNotFirst",
                &all,
                vec![param("argOne", false, true, true, None), param("argTwo", true, false, true, None)],
                None,
            ),
            function(
                "optionalAndVarArgs",
                &all,
                vec![
                    param("argOne", false, true, false, Some("default")),
                    param("*args", true, true, false, None),
                    param("argTwo", false, true, false, Some("default")),
                    param("**kwargs", false, true, false, None),
                ],
                None,
            ),
            function("withAlias", &all, vec![with_alias, param("**kwargs", false, true, false, None)], None),
        ],
    )
}

/// Offset of the first occurrence of `needle` (plus `delta`).
pub fn at(text: &str, needle: &str, delta: u32) -> u32 {
    text.find(needle).unwrap_or_else(|| panic!("{needle:?} not in text")) as u32 + delta
}

pub fn range_text(text: &str, r: TextRange) -> &str {
    &text[r.start as usize..r.end as usize]
}
