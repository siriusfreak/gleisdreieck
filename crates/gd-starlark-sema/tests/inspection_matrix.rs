//! Acceptance matrix (docs/DESIGN.md §5.2 WP4): every MVP inspection with ≥ 3 positive and ≥ 2 negative cases (in
//! addition to the HG cases of `hg_inspections.rs`), and "unknown World answers produce no diagnostics".
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::string_slice)]

mod common;
use common::*;
use gd_starlark_sema::diagnostics;

/// `(document, markup text, extra files)`; a case is positive when its markup expects a diagnostic of the code.
type Case = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

const NO: &[(&str, &str)] = &[];
const DEFS: &[(&str, &str)] =
    &[("pkg/BUILD", ""), ("pkg/defs.bzl", "def macro(name):\n    pass\nVALUE = 1\n_hidden = 2\n")];
const FILES: &[(&str, &str)] = &[("pkg/a.txt", ""), ("pkg/b.txt", ""), ("pkg/sub/BUILD", ""), ("pkg/sub/c.txt", "")];

fn check(code: &str, cases: &[Case], setup: &dyn Fn(TestWorld) -> TestWorld) {
    let (mut pos, mut neg) = (0, 0);
    let mut failures = Vec::new();
    for (doc, markup, files) in cases {
        let (text, expected, _) = strip_markup(markup);
        let mut w = TestWorld::new(doc, &text);
        for (p, t) in *files {
            w = w.file(p, t);
        }
        let w = setup(w);
        let (p, a) = w.parse();
        let mut actual: Vec<Expected> =
            diagnostics(&p, &a, &w).iter().filter(|d| d.code == code).map(to_expected).collect();
        actual.sort();
        let mut expected: Vec<Expected> =
            expected.into_iter().filter(|e| code_for_message(&e.message) == Some(code)).collect();
        expected.sort();
        if expected.is_empty() {
            neg += 1;
        } else {
            pos += 1;
        }
        if actual != expected {
            failures.push(format!(
                "{doc}:\n{text}\n--- expected ---\n{}\n--- actual ---\n{}",
                render(&expected, &text),
                render(&actual, &text)
            ));
        }
    }
    assert!(failures.is_empty(), "{code}:\n{}", failures.join("\n\n"));
    assert!(pos >= 3 && neg >= 2, "{code}: {pos} positive / {neg} negative cases");
}

fn real(w: TestWorld) -> TestWorld {
    w.real_builtins("9.3.0")
}

fn same(w: TestWorld) -> TestWorld {
    w
}

#[test]
fn syntax_errors_are_reported() {
    for (text, errors) in
        [("x = (", true), ("def f(:\n  pass\n", true), ("if x\n  y\n", true), ("x = 1\n", false), ("", false)]
    {
        let w = TestWorld::new("a.bzl", text);
        let (p, a) = w.parse();
        let n = diagnostics(&p, &a, &w).iter().filter(|d| d.code == "syntax").count();
        assert_eq!(n > 0, errors, "{text:?}");
    }
}

#[test]
fn unterminated_string() {
    check(
        "unterminated-string",
        &[
            ("a.bzl", "x = <error descr=\"Missing closing quote [\\\"]\">\"abc</error>\n", NO),
            ("a.bzl", "x = <error descr=\"Missing closing quote [']\">'a\\'</error>\n", NO),
            ("a.bzl", "x = <error descr=\"Missing closing triple quote\">'''abc\n</error>", NO),
            ("a.bzl", "x = \"a\\\\\" + r\"b\" + b'c'\n", NO),
            ("a.bzl", "x = \"\"\"a\n\"b\"\n\"\"\"\n", NO),
        ],
        &same,
    );
}

#[test]
fn load_placement() {
    check(
        "load-placement",
        &[
            (
                "a.bzl",
                "x = 1\n<error descr=\"Load statements are not allowed after any other statement.\">load(\":b.bzl\", \"y\")</error>\n",
                NO,
            ),
            (
                "MODULE.bazel",
                "<error descr=\"Load statements are not allowed in MODULE.bazel files.\">load(\":b.bzl\", \"y\")</error>\n",
                NO,
            ),
            (
                "a.bzl",
                "def f():\n    <error descr=\"Load statements are allowed only at the top level.\">load(\":b.bzl\", \"y\")</error>\n",
                NO,
            ),
            ("BUILD", "x = 1\nload(\":b.bzl\", \"y\")\n", NO),
            ("a.bzl", "\"\"\"Docs.\"\"\"\n\n# comment\nload(\":b.bzl\", \"y\")\nload(\":c.bzl\", \"z\")\n", NO),
        ],
        &same,
    );
}

#[test]
fn load_params() {
    check(
        "load-params",
        &[
            (
                "a.bzl",
                "<error descr=\"Load statement should specify a filename and at least one symbol to load.\">load()</error>\n",
                NO,
            ),
            (
                "a.bzl",
                "<error descr=\"Load statement should specify at least one symbol to load.\">load(\":b.bzl\")</error>\n",
                NO,
            ),
            (
                "a.bzl",
                "load(\":b.bzl\", \"x\", <error descr=\"Load statement should not define the same name more than once.\">\"x\"</error>)\n",
                NO,
            ),
            ("a.bzl", "load(\":b.bzl\", \"x\", y = \"x\")\n", NO),
            ("a.bzl", "load(\":b.bzl\", \"x\")\nload(\":c.bzl\", \"y\")\n", NO),
        ],
        &same,
    );
}

#[test]
fn load_private_symbol() {
    check(
        "load-private-symbol",
        &[
            ("a.bzl", "load(\":b.bzl\", <error descr=\"Private symbols cannot be loaded.\">\"_x\"</error>)\n", NO),
            ("a.bzl", "load(\":b.bzl\", <error descr=\"Private symbols cannot be loaded.\">y = \"_x\"</error>)\n", NO),
            (
                "a.bzl",
                "load(\":b.bzl\", \"a\", <error descr=\"Private symbols cannot be loaded.\">\"_b\"</error>)\n",
                NO,
            ),
            ("a.bzl", "load(\":b.bzl\", _y = \"x\")\n", NO),
            ("a.bzl", "load(\":b.bzl\", \"x\")\n", NO),
        ],
        &same,
    );
}

#[test]
fn unresolved_load_symbol() {
    check(
        "unresolved-load-symbol",
        &[
            (
                "pkg/BUILD",
                "load(\":defs.bzl\", <error descr=\"Unresolved reference: \\\"missing\\\"\">\"missing\"</error>)\n",
                DEFS,
            ),
            (
                "pkg/BUILD",
                "load(\":defs.bzl\", \"macro\", x = <error descr=\"Unresolved reference: 'nope'\">'nope'</error>)\n",
                DEFS,
            ),
            (
                "pkg/x.bzl",
                "load(\"//pkg:defs.bzl\", \"VALUE\", <error descr=\"Unresolved reference: \\\"VALUES\\\"\">\"VALUES\"</error>)\n",
                DEFS,
            ),
            ("pkg/BUILD", "load(\":defs.bzl\", \"macro\", \"VALUE\", \"_hidden\")\n", DEFS),
            // The loaded file does not exist: the load string is the problem, not the symbol.
            ("pkg/BUILD", "load(\":nope.bzl\", \"macro\")\n", DEFS),
        ],
        &same,
    );
}

#[test]
fn def_in_build() {
    check(
        "def-in-build",
        &[
            (
                "BUILD",
                "<error descr=\"Function declaration is not allowed in BUILD files. It can be defined in a .bzl file and then loaded.\">def f():\n    pass</error>\n",
                NO,
            ),
            (
                "WORKSPACE",
                "<error descr=\"Function declaration is not allowed in WORKSPACE files. It can be defined in a .bzl file and then loaded.\">def f():\n    pass</error>\n",
                NO,
            ),
            (
                "MODULE.bazel",
                "<error descr=\"Function declaration is not allowed in module files.\">def f():\n    pass</error>\n",
                NO,
            ),
            ("a.bzl", "def f():\n    pass\n", NO),
            ("BUILD", "f = 1\n", NO),
        ],
        &same,
    );
}

#[test]
fn statement_placement() {
    check(
        "statement-placement",
        &[
            (
                "BUILD",
                "<error descr=\"'for' statement is not allowed in BUILD files. You may inline the loop, move it to a function definition (in a .bzl file), or use a list comprehension.\">for x in []:\n    pass</error>\n",
                NO,
            ),
            (
                "a.bzl",
                "<error descr=\"'if' statement is not allowed at the top-level. You may move it inside a function or use an `if` expression.\">if True:\n    pass</error>\n",
                NO,
            ),
            (
                "WORKSPACE",
                "<error descr=\"`if` statements are not allowed in WORKSPACE files. You may move conditional logic to a function definition (in a .bzl file) or use an `if` expression.\">if True:\n    pass</error>\n",
                NO,
            ),
            ("a.bzl", "def f():\n    if True:\n        pass\n    for x in []:\n        pass\n", NO),
            ("BUILD", "x = [y for y in []]\nz = 1 if True else 2\n", NO),
        ],
        &same,
    );
}

#[test]
fn control_flow() {
    check(
        "control-flow",
        &[
            ("a.bzl", "<error descr=\"Break statement must be inside a for loop.\">break</error>\n", NO),
            (
                "a.bzl",
                "def f():\n    <error descr=\"Continue statement must be inside a for loop.\">continue</error>\n",
                NO,
            ),
            ("a.bzl", "<error descr=\"Return statements must be inside a function.\">return 1</error>\n", NO),
            (
                "a.bzl",
                "def f():\n    for x in []:\n        if x:\n            break\n        continue\n    return 1\n",
                NO,
            ),
            ("a.bzl", "x = lambda: 1\n", NO),
        ],
        &same,
    );
}

#[test]
fn param_validation() {
    check(
        "param-validation",
        &[
            ("a.bzl", "def f(a, <error descr=\"Duplicate parameter name 'a'.\">a</error>):\n    pass\n", NO),
            (
                "a.bzl",
                "def f(a = 1, <error descr=\"Mandatory parameter cannot follow an optional parameter.\">b</error>):\n    pass\n",
                NO,
            ),
            (
                "a.bzl",
                "def f(<error descr=\"Bare * must be followed by keyword-only parameters.\">*</error>, **kw):\n    pass\n",
                NO,
            ),
            ("a.bzl", "def f(a, b = 1, *args, c, d = 2, **kwargs):\n    pass\n", NO),
            ("a.bzl", "g = lambda a, *, b: a + b\n", NO),
        ],
        &same,
    );
}

#[test]
fn call_validation() {
    check(
        "call-validation",
        &[
            (
                "BUILD",
                "cc_library(name = \"x\", <error descr=\"Cannot find a parameter with name: 'bogus'.\">bogus</error> = 1)\n",
                NO,
            ),
            ("BUILD", "<error descr=\"Missing required argument: 'name'.\">cc_library</error>(srcs = [])\n", NO),
            (
                "BUILD",
                "<error descr=\"Function 'bazel_dep' is not available in BUILD. Available in: MODULE.\">bazel_dep</error>(name = \"x\")\n",
                NO,
            ),
            ("a.bzl", "def f(a):\n    pass\nf(1, <error descr=\"Too many positional arguments.\">2</error>)\n", NO),
            (
                "MODULE.bazel",
                "<error descr=\"Missing bazel_dep to be overridden.\">git_override</error>(module_name = \"m\", remote = \"r\", commit = \"c\")\n",
                NO,
            ),
            ("BUILD", "cc_library(name = \"x\", srcs = [\"a.cc\"], deps = [])\n", NO),
            // A loaded name shadows the builtin; it is validated against the loaded macro instead.
            (
                "pkg/BUILD",
                "load(\":m.bzl\", \"cc_library\")\ncc_library(anything = 1)\n",
                &[("pkg/m.bzl", "def cc_library(**kwargs):\n    pass\n")],
            ),
            (
                "MODULE.bazel",
                "bazel_dep(name = \"m\", version = \"1\")\ngit_override(module_name = \"m\", remote = \"r\", commit = \"c\")\n",
                NO,
            ),
        ],
        &real,
    );
}

#[test]
fn unused_declaration() {
    check(
        "unused-declaration",
        &[
            (
                "a.bzl",
                "def f():\n    <weak_warning descr=\"Variable \\\"x\\\" is never used\">x</weak_warning> = 1\n\nf()\n",
                NO,
            ),
            (
                "a.bzl",
                "def f(<weak_warning descr=\"Parameter \\\"p\\\" is never used\">p</weak_warning>):\n    pass\n\nf(1)\n",
                NO,
            ),
            (
                "pkg/BUILD",
                "load(\":defs.bzl\", <weak_warning descr=\"Load value \\\"m\\\" is never used\">m</weak_warning> = \"macro\")\n",
                DEFS,
            ),
            (
                "pkg/BUILD",
                "load(\":defs.bzl\", \"<weak_warning descr=\"Load value \\\"VALUE\\\" is never used\">VALUE</weak_warning>\")\n",
                DEFS,
            ),
            ("a.bzl", "def f(x):\n    _unused = 1\n    return x\n\nf(1)\n", NO),
            ("pkg/BUILD", "load(\":defs.bzl\", \"macro\")\nmacro(name = \"a\")\n", DEFS),
        ],
        &same,
    );
}

#[test]
fn unused_declaration_respects_loads_elsewhere() {
    let text = "def public_macro():\n    pass\n";
    let mut w = TestWorld::new("pkg/defs.bzl", text);
    let (p, a) = w.parse();
    assert_eq!(diagnostics(&p, &a, &w).iter().filter(|d| d.code == "unused-declaration").count(), 1);
    w.loaded_elsewhere.insert("public_macro".to_string());
    let d = diagnostics(&p, &a, &w);
    assert!(d.iter().all(|d| d.code != "unused-declaration"), "{d:?}");
    let unused = TestWorld::new("pkg/defs.bzl", "def f():\n    x = 1\n\nf()\n");
    let (p, a) = unused.parse();
    let d = diagnostics(&p, &a, &unused).into_iter().find(|d| d.code == "unused-declaration").unwrap();
    assert!(d.unnecessary);
}

#[test]
fn glob_empty() {
    check(
        "glob-empty",
        &[
            (
                "pkg/BUILD",
                "filegroup(name = \"x\", srcs = <error descr=\"Glob expression resolves to an empty set of files\">glob</error>([<warning descr=\"Pattern matches no file. If 'allow_empty' is 'False' (default), each pattern should match at least one file\">\"*.none\"</warning>]))\n",
                FILES,
            ),
            (
                "pkg/BUILD",
                "filegroup(name = \"x\", srcs = <error descr=\"Glob expression resolves to an empty set of files\">glob</error>([], allow_empty = False))\n",
                FILES,
            ),
            (
                "pkg/BUILD",
                "filegroup(name = \"x\", srcs = glob([\"*.txt\", <warning descr=\"Pattern matches no file. If 'allow_empty' is 'False' (default), each pattern should match at least one file\">\"c.txt\"</warning>]))\n",
                FILES,
            ),
            // Sub-packages are not entered (deviation: also not by the per-pattern check, which HG runs unfiltered).
            (
                "pkg/BUILD",
                "filegroup(name = \"x\", srcs = <error descr=\"Glob expression resolves to an empty set of files\">glob</error>([<warning descr=\"Pattern matches no file. If 'allow_empty' is 'False' (default), each pattern should match at least one file\">\"sub/*.txt\"</warning>]))\n",
                FILES,
            ),
            ("pkg/BUILD", "filegroup(name = \"x\", srcs = glob([\"*.txt\"]))\n", FILES),
            ("pkg/BUILD", "filegroup(name = \"x\", srcs = glob([\"*.none\"], allow_empty = True))\n", FILES),
            ("pkg/BUILD", "filegroup(name = \"x\", srcs = glob(SRCS))\n", FILES),
            ("pkg/x.bzl", "def m():\n    native.glob([\"*.none\"])\n    glob([\"*.none\"])\n", FILES),
        ],
        &same,
    );
}

#[test]
fn glob_empty_follows_bazel_version_default() {
    let text = "filegroup(name = \"x\", srcs = glob([\"*.none\"]))\n";
    for (version, reported) in [(Some("7.6.0"), false), (Some("8.2.0"), true), (None, true)] {
        let mut w = TestWorld::new("pkg/BUILD", text);
        if let Some(v) = version {
            w = w.version(v);
        }
        let (p, a) = w.parse();
        assert_eq!(diagnostics(&p, &a, &w).iter().any(|d| d.code == "glob-empty"), reported, "{version:?}");
    }
}

/// `--incompatible_disallow_empty_glob` from the starlark semantics wins over the version default (DESIGN §2.4.3):
/// Bazel 8 with `--noincompatible_disallow_empty_glob` accepts empty globs, Bazel 7 with the flag rejects them.
#[test]
fn glob_empty_follows_disallow_empty_glob_semantics() {
    let text = "filegroup(name = \"x\", srcs = glob([\"*.none\"]))\n";
    for (version, flag, reported) in [
        (Some("8.2.0"), Some(false), false),
        (Some("7.6.0"), Some(true), true),
        (None, Some(false), false),
        (None, Some(true), true),
        (Some("8.2.0"), None, true),
        (Some("7.6.0"), None, false),
    ] {
        let mut w = TestWorld::new("pkg/BUILD", text);
        if let Some(v) = version {
            w = w.version(v);
        }
        w.disallow_empty_glob = flag;
        let (p, a) = w.parse();
        let d = diagnostics(&p, &a, &w);
        assert_eq!(d.iter().any(|d| d.code == "glob-empty"), reported, "{version:?} {flag:?}: {d:?}");
    }
    // An explicit `allow_empty` still wins over the semantics.
    let mut w =
        TestWorld::new("pkg/BUILD", "filegroup(name = \"x\", srcs = glob([\"*.none\"], allow_empty = False))\n")
            .version("8.2.0");
    w.disallow_empty_glob = Some(false);
    let (p, a) = w.parse();
    assert!(diagnostics(&p, &a, &w).iter().any(|d| d.code == "glob-empty"));
}

#[test]
fn undefined_variable() {
    check(
        "undefined-variable",
        &[
            ("a.bzl", "print(<error descr=\"Variable 'nope' is not defined.\">nope</error>)\n", NO),
            ("a.bzl", "x = <error descr=\"Variable 'y' is not defined.\">y</error> + 1\n", NO),
            ("a.bzl", "def f():\n    return <error descr=\"Variable 'z' is not defined.\">z</error>\n", NO),
            ("a.bzl", "[<error descr=\"Variable 'w' is not defined.\">w</error> for v in []]\n", NO),
            (
                "pkg/BUILD",
                "load(\":defs.bzl\", \"macro\")\nmacro(name = \"a\", srcs = glob([\"*\"]), x = len([]), y = select({}))\n",
                DEFS,
            ),
            ("a.bzl", "def f(a):\n    b = [c for c in a]\n    return native.glob(b) + later\nlater = 1\n", NO),
        ],
        &real,
    );
}

#[test]
fn binding_conflict() {
    check(
        "binding-conflict",
        &[
            (
                "a.bzl",
                "<error descr=\"Conflicting declaration.\">x = 1</error>\n<error descr=\"'x' redeclared at top level.\">x = 2</error>\n",
                NO,
            ),
            (
                "a.bzl",
                "def <error descr=\"Conflicting declaration.\">f</error>():\n    pass\n<error descr=\"'f' redeclared at top level.\">f = 1</error>\n",
                NO,
            ),
            (
                "a.bzl",
                "load(\":b.bzl\", <error descr=\"Conflicting file-local declaration of 'g'.\">\"g\"</error>)\ndef <error descr=\"Conflicting global declaration of 'g'.\">g</error>():\n    pass\n",
                NO,
            ),
            ("BUILD", "x = 1\nx = 2\n", NO),
            ("a.bzl", "x = 1\ny = 2\ndef f():\n    x = 3\n", NO),
        ],
        &same,
    );
}

#[test]
fn invalid_assignment_target() {
    check(
        "invalid-assignment-target",
        &[
            ("a.bzl", "<error descr=\"Cannot assign to 'f()'.\">f()</error> = 1\n", NO),
            ("a.bzl", "a, <error descr=\"Cannot assign to '1'.\">1</error> = x\n", NO),
            (
                "a.bzl",
                "<error descr=\"Cannot perform an augmented assignment on a list or tuple expression.\">(a, b)</error> += x\n",
                NO,
            ),
            ("a.bzl", "a.b = 1\na[0] = 1\n(c, [d, e]) = x\n", NO),
            ("a.bzl", "for k, v in x:\n    pass\n", NO),
        ],
        &same,
    );
}

#[test]
fn assignment_arity() {
    check(
        "assignment-arity",
        &[
            ("a.bzl", "<error descr=\"Cannot unpack 3 values into 2 targets.\">a, b</error> = 1, 2, 3\n", NO),
            (
                "a.bzl",
                "def f():\n    for <error descr=\"Cannot unpack 3 values into 2 targets.\">a, b</error> in [(1, 2, 3)]:\n        pass\n",
                NO,
            ),
            (
                "a.bzl",
                "x = [a for <error descr=\"Cannot unpack 1 values into 2 targets.\">a, b</error> in [(1,)]]\n",
                NO,
            ),
            ("a.bzl", "a, b = 1, 2\n", NO),
            ("a.bzl", "a, b = f()\nc, d = x\n", NO),
        ],
        &same,
    );
}

#[test]
fn dict_key() {
    check(
        "dict-key",
        &[
            ("a.bzl", "d = {\"a\": 1, <error descr=\"Duplicate dictionary key.\">\"a\"</error>: 2}\n", NO),
            ("a.bzl", "d = {<error descr=\"Dictionary key must be hashable.\">[1]</error>: 2}\n", NO),
            (
                "a.bzl",
                "d = {1: 1, <error descr=\"Duplicate dictionary key.\">1.0</error>: 2, <error descr=\"Duplicate dictionary key.\">0x1</error>: 3}\n",
                NO,
            ),
            ("a.bzl", "d = {\"a\": 1, \"b\": 2, (1, 2): 3, (1, 3): 4}\n", NO),
            ("a.bzl", "d = {x: 1, x: 2}\n", NO),
            // Canonical keys (hash-based detection): -0.0 == 0, 2.5 == 2.5, (1, 2.0) == (1, 2), 1e40 != 1e41.
            (
                "a.bzl",
                "d = {0: 1, <error descr=\"Duplicate dictionary key.\">-0.0</error>: 2, 2.5: 3, <error descr=\"Duplicate dictionary key.\">2.5</error>: 4, (1, 2.0): 5, <error descr=\"Duplicate dictionary key.\">(1, 2)</error>: 6, 1e40: 7, 1e41: 8, -1: 9, 1: 10}\n",
                NO,
            ),
        ],
        &same,
    );
}

#[test]
fn dict_key_duplicates_are_linear_in_the_number_of_entries() {
    // 20 000 entries: the former pairwise comparison took ~0.7 s (release); budget-free sanity check in debug.
    let mut text = String::from("DEPS = {\n");
    for i in 0..20_000 {
        text.push_str(&format!("    \"group{i}:artifact\": \"{i}\",\n"));
    }
    text.push_str("    \"group7:artifact\": \"dup\",\n}\n");
    let w = TestWorld::new("pkg/deps.bzl", &text);
    let (p, a) = w.parse();
    let start = std::time::Instant::now();
    let d: Vec<_> = diagnostics(&p, &a, &w).into_iter().filter(|d| d.code == "dict-key").collect();
    assert_eq!(d.len(), 1);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}

#[test]
fn unsupported_python_syntax() {
    check(
        "unsupported-python-syntax",
        &[
            ("a.bzl", "x = 2 <error descr=\"Operator '**' is not supported in Starlark.\">**</error> 3\n", NO),
            (
                "a.bzl",
                "x = a < b <error descr=\"Chained comparisons are not supported in Starlark.\"><</error> c\n",
                NO,
            ),
            (
                "a.bzl",
                "x = any(<error descr=\"Generator expressions are not supported in Starlark.\">(y for y in z)</error>)\n",
                NO,
            ),
            ("a.bzl", "x = {<error descr=\"Unpacking expressions are not supported in Starlark.\">**d</error>}\n", NO),
            ("a.bzl", "x = a < b\ny = [v for v in w]\nf(*args, **kwargs)\n", NO),
            ("a.bzl", "x = (a < b) == (c < d)\n", NO),
        ],
        &same,
    );
}

#[test]
fn reserved_keyword() {
    check(
        "reserved-keyword",
        &[
            ("a.bzl", "<error descr=\"Unsupported keyword: 'class'.\">class</error> A:\n    pass\n", NO),
            (
                "a.bzl",
                "def f():\n    <error descr=\"Unsupported keyword: 'while'.\">while</error> True:\n        pass\n",
                NO,
            ),
            ("a.bzl", "<error descr=\"Unsupported keyword: 'import'.\">import</error> os\n", NO),
            ("a.bzl", "type = 1\nclassy = 2\n", NO),
            ("a.bzl", "# class while import\ns = \"class\"\n", NO),
        ],
        &same,
    );
}

// --- unknown World answers -----------------------------------------------------------------------------------------

#[test]
fn unknown_world_answers_produce_no_world_dependent_diagnostics() {
    let text = "load(\":defs.bzl\", \"missing\", \"macro\")\nmacro(name = \"a\", srcs = glob([\"*.none\"]))\ncc_library(bogus = 1)\nprint(undefined_name)\n";
    // Unknown labels, files and globs.
    let mut w = TestWorld::new("pkg/BUILD", text)
        .file("pkg/defs.bzl", "def macro(name, srcs = []):\n    pass\n")
        .real_builtins("9.3.0");
    w.unknown = true;
    let (p, a) = w.parse();
    let codes: Vec<String> = diagnostics(&p, &a, &w).into_iter().map(|d| d.code).collect();
    for c in ["unresolved-load-symbol", "glob-empty"] {
        assert!(!codes.contains(&c.to_string()), "{c} in {codes:?}");
    }
    // Builtins not loaded yet (empty set): no builtin-dependent diagnostics.
    let w = TestWorld::new("pkg/BUILD", text).file("pkg/defs.bzl", "def macro(name, srcs = []):\n    pass\n");
    let (p, a) = w.parse();
    let codes: Vec<String> = diagnostics(&p, &a, &w).into_iter().map(|d| d.code).collect();
    for c in ["undefined-variable", "call-validation"] {
        assert!(!codes.contains(&c.to_string()), "{c} in {codes:?}");
    }
    // With everything known the same file reports all of them.
    let w = TestWorld::new("pkg/BUILD", text)
        .file("pkg/defs.bzl", "def macro(name, srcs = []):\n    pass\n")
        .real_builtins("9.3.0");
    let (p, a) = w.parse();
    let codes: Vec<String> = diagnostics(&p, &a, &w).into_iter().map(|d| d.code).collect();
    for c in ["unresolved-load-symbol", "glob-empty", "undefined-variable", "call-validation"] {
        assert!(codes.contains(&c.to_string()), "{c} not in {codes:?}");
    }
}

#[test]
fn common_starlark_globals_are_never_undefined() {
    let names = [
        "DefaultInfo",
        "OutputGroupInfo",
        "RunEnvironmentInfo",
        "InstrumentedFilesInfo",
        "CcInfo",
        "JavaInfo",
        "PyInfo",
        "ProtoInfo",
        "aspect",
        "rule",
        "provider",
        "depset",
        "select",
        "struct",
        "Label",
        "fail",
        "print",
        "getattr",
        "hasattr",
        "dir",
        "type",
        "str",
        "int",
        "bool",
        "list",
        "dict",
        "tuple",
        "range",
        "enumerate",
        "zip",
        "sorted",
        "reversed",
        "len",
        "min",
        "max",
        "any",
        "all",
        "abs",
        "hash",
        "repr",
        "native",
        "attr",
        "config",
        "config_common",
        "platform_common",
        "cc_common",
        "java_common",
        "coverage_common",
        "testing",
        "json",
        "proto",
        "module_extension",
        "repository_rule",
        "tag_class",
        "use_extension",
        "use_repo",
        "bazel_dep",
        "exec_group",
        "transition",
        "analysis_test_transition",
        "visibility",
        "toolchain_type",
        "configuration_field",
        "PACKAGE_NAME",
        "REPOSITORY_NAME",
        "package",
        "glob",
        "exports_files",
        "package_name",
        "repository_name",
        "existing_rules",
        "workspace",
        "register_toolchains",
        "register_execution_platforms",
        "module",
        "local_path_override",
    ];
    for version in ["7.5.0", "9.3.0"] {
        let text: String = names.iter().map(|n| format!("x_{n} = {n}\n")).collect();
        for doc in ["a.bzl", "BUILD", "MODULE.bazel"] {
            let w = TestWorld::new(doc, &text).real_builtins(version);
            let (p, a) = w.parse();
            let undefined: Vec<String> = diagnostics(&p, &a, &w)
                .into_iter()
                .filter(|d| d.code == "undefined-variable")
                .map(|d| d.message)
                .collect();
            assert!(undefined.is_empty(), "{version} {doc}: {undefined:?}");
        }
    }
}
