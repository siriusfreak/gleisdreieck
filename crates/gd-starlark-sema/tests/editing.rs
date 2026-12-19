//! Completion (goldens), code actions, rename, index edges, injections, semantic tokens.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::string_slice)]

mod common;
use common::*;
use gd_core::{CompletionCandidate, Edit, TextRange, golden::assert_golden};
use gd_starlark_sema::{
    SemKind, TargetRename, code_actions, completions, index_edges, injections, label_reference_edits, prepare_rename,
    rename, semantic_tokens,
};
use gd_starlark_syntax::{FileKind, parse};

const GOLDEN: &str = "../../fixtures/editor/starlark-sema";

fn render(cands: &[CompletionCandidate], text: &str) -> String {
    let mut out = String::new();
    for c in cands {
        out.push_str(&format!(
            "{} | insert={:?}{} | {:?}",
            c.label,
            c.insert,
            if c.snippet { " (snippet)" } else { "" },
            c.kind
        ));
        if let Some(d) = &c.detail {
            out.push_str(&format!(" | detail={d}"));
        }
        if let Some(s) = &c.sort {
            out.push_str(&format!(" | sort={s}"));
        }
        if let Some(r) = c.replace {
            out.push_str(&format!(" | replace={:?}", range_text(text, r)));
        }
        out.push('\n');
    }
    out
}

fn complete(w: &TestWorld, offset: u32) -> Vec<CompletionCandidate> {
    let (p, a) = w.parse();
    completions(&p, &a, w, offset)
}

fn labels(c: &[CompletionCandidate]) -> Vec<&str> {
    c.iter().map(|c| c.label.as_str()).collect()
}

// --- completion -----------------------------------------------------------------------------------------------------

#[test]
fn completion_golden_named_arguments_of_a_rule() {
    let text = "cc_library(\n    name = \"lib\",\n    sr\n)\n";
    let w = TestWorld::new("pkg/BUILD", text).real_builtins("9.3.0");
    let cands: Vec<CompletionCandidate> = complete(&w, at(text, "sr\n", 2))
        .into_iter()
        .filter(|c| c.sort.as_deref().is_some_and(|s| s.starts_with("0_")))
        .collect();
    assert!(!labels(&cands).contains(&"name"), "already passed");
    assert!(cands.iter().any(|c| c.label == "srcs" && c.insert == "srcs = [$0],"));
    assert_golden(&format!("{GOLDEN}/completion/cc_library_args.txt"), &render(&cands, text));
    // A fresh call offers `name = "$0",` (HG: default `""` puts the caret inside the quotes).
    let text = "java_library(\n    \n)\n";
    let w = TestWorld::new("pkg/BUILD", text).real_builtins("9.3.0");
    let args: Vec<CompletionCandidate> = complete(&w, at(text, "    \n", 4))
        .into_iter()
        .filter(|c| c.sort.as_deref().is_some_and(|s| s.starts_with("0_")))
        .collect();
    let name = args.iter().find(|c| c.label == "name").unwrap();
    assert_eq!(name.insert, "name = \"$0\",");
    assert!(name.snippet);
    assert_golden(&format!("{GOLDEN}/completion/java_library_args.txt"), &render(&args, text));
    // MODULE.bazel `module(name = '…')`: the data default `''` puts the caret inside quotes (HG test).
    let text = "module()\n";
    let w = TestWorld::new("MODULE.bazel", text).real_builtins("9.3.0");
    let args: Vec<CompletionCandidate> =
        complete(&w, 7).into_iter().filter(|c| c.sort.as_deref().is_some_and(|s| s.starts_with("0_"))).collect();
    assert_eq!(args.iter().find(|c| c.label == "name").unwrap().insert, "name = '$0',");
    for n in ["compatibility_level", "repo_name", "bazel_compatibility"] {
        assert!(args.iter().any(|c| c.label == n), "{n}");
    }
    assert_golden(&format!("{GOLDEN}/completion/module_args.txt"), &render(&args, text));
    // `native.<rule>(` in a macro completes the BUILD rule's arguments.
    let text = "def m():
    native.cc_library(
        
    )
";
    let w = TestWorld::new("defs.bzl", text).real_builtins("9.3.0");
    assert!(complete(&w, at(text, "        \n", 8)).iter().any(|c| c.label == "srcs"));
}

#[test]
fn completion_statement_vs_expression_position() {
    let w = TestWorld::new("pkg/BUILD", "cc_\n").real_builtins("9.3.0");
    let stmt = complete(&w, 3);
    assert!(labels(&stmt).contains(&"cc_library"), "statement position offers rules");
    let w = TestWorld::new("pkg/BUILD", "x = cc_\n").real_builtins("9.3.0");
    let expr = complete(&w, 7);
    assert!(!labels(&expr).contains(&"cc_library"), "rules return nothing");
    assert!(labels(&expr).contains(&"glob"));
    let glob = expr.iter().find(|c| c.label == "glob").unwrap();
    assert_eq!(glob.insert, "glob([\"$0\"])");
    // No global functions after a dot, in comments or numbers.
    let w = TestWorld::new("pkg/BUILD", "native.cc\n# cc_\nx = 12\n").real_builtins("9.3.0");
    assert!(complete(&w, 9).is_empty());
    assert!(complete(&w, 14).is_empty());
    assert!(complete(&w, 21).is_empty());
}

#[test]
fn completion_of_visible_names_hg_local_variable_test() {
    let text = "top = 1\ndef f(param):\n    local = 1\n    local = 2\n    foo = struct()\n    foo.attr = 3\n    a, (b, c) = 1, (2, 3)\n    for k in []:\n        pass\n    return \n";
    let w = TestWorld::new("defs.bzl", text);
    let names = labels(&complete(&w, at(text, "return ", 7))).into_iter().map(str::to_string).collect::<Vec<_>>();
    for n in ["top", "param", "local", "foo", "a", "b", "c", "k", "f"] {
        assert!(names.contains(&n.to_string()), "{n} in {names:?}");
    }
    assert_eq!(names.iter().filter(|n| *n == "local").count(), 1);
    assert!(!names.contains(&"attr".to_string()));
    let text = "def f():\n    hidden = 1\ndef g():\n    return \n";
    let w = TestWorld::new("defs.bzl", text);
    assert!(!labels(&complete(&w, at(text, "return ", 7))).contains(&"hidden"));
}

#[test]
fn completion_of_user_function_arguments_hg_test_data() {
    let text = std::fs::read_to_string(third_party("testdata/files/completion/ArgumentCompletion.bzl")).unwrap();
    let (text, _, m) = strip_markup(&text);
    let w = TestWorld::new("test.bzl", &text);
    let args: Vec<String> = complete(&w, m["caret"])
        .into_iter()
        .filter(|c| c.kind == gd_core::CompletionKind::Property)
        .map(|c| c.insert)
        .collect();
    assert_eq!(args, vec!["bar = ", "arg = "]);
    let text = std::fs::read_to_string(third_party("testdata/files/completion/PassedArgumentCompletion.bzl")).unwrap();
    let (text, _, m) = strip_markup(&text);
    let w = TestWorld::new("test.bzl", &text);
    let args: Vec<String> = complete(&w, m["caret"])
        .into_iter()
        .filter(|c| c.kind == gd_core::CompletionKind::Property)
        .map(|c| c.insert)
        .collect();
    assert_eq!(args, vec!["arg = ", "dar = "]);
}

#[test]
fn completion_of_loaded_names_hg_test_data() {
    for file in ["LoadCompletionInTopLevel.bzl", "LoadCompletionInFunction.bzl"] {
        let text = std::fs::read_to_string(third_party(&format!("testdata/files/completion/{file}"))).unwrap();
        let (text, _, m) = strip_markup(&text);
        let w = TestWorld::new("test.bzl", &text);
        let names = labels(&complete(&w, m["caret"])).into_iter().map(str::to_string).collect::<Vec<_>>();
        assert!(
            names.contains(&"some_symbol".to_string()) && names.contains(&"another_symbol".to_string()),
            "{file}: {names:?}"
        );
    }
}

#[test]
fn completion_golden_load_symbols_and_paths() {
    let defs = "def public_macro():\n    pass\nCONSTANT = 1\n_private = 2\nload(\":other.bzl\", \"reexported\")\n";
    let text = "load(\":defs.bzl\", \"CONSTANT\", \"\")\nload(\"//\", \"x\")\n";
    let mut w = TestWorld::new("pkg/BUILD", text).file("pkg/defs.bzl", defs);
    w.bzl = vec!["//pkg:defs.bzl".to_string(), "//tools:rules.bzl".to_string(), "@rules_cc//cc:defs.bzl".to_string()];
    let syms = complete(&w, at(text, "\"\")", 1));
    let paths = complete(&w, at(text, "\"//\"", 3));
    let golden = format!("# symbols\n{}# paths\n{}", render(&syms, text), render(&paths, text));
    assert_golden(&format!("{GOLDEN}/completion/load.txt"), &golden);
    assert_eq!(labels(&syms), vec!["public_macro"]);
    assert_eq!(labels(&paths), vec!["//pkg:defs.bzl", "//tools:rules.bzl"]);
}

#[test]
fn completion_golden_srcs_files_and_targets() {
    let text = "cc_library(name = \"lib\", srcs = [\"\"], deps = [\":\"])\ncc_binary(name = \"app\")\n";
    let w = TestWorld::new("pkg/BUILD", text)
        .file("pkg/a.cc", "")
        .file("pkg/a.h", "")
        .file("pkg/internal/b.cc", "")
        .file("pkg/sub/BUILD", "")
        .file("pkg/sub/c.cc", "")
        .targets(&[("//other:util", "cc_library"), ("//pkg:lib", "cc_library")]);
    let srcs = complete(&w, at(text, "[\"\"]", 2));
    let deps = complete(&w, at(text, "[\":\"]", 3));
    let golden = format!("# srcs\n{}# deps\n{}", render(&srcs, text), render(&deps, text));
    assert_golden(&format!("{GOLDEN}/completion/srcs_and_deps.txt"), &golden);
    let srcs_labels = labels(&srcs);
    assert!(srcs_labels.contains(&"a.cc") && srcs_labels.contains(&"internal/b.cc"));
    assert!(!srcs_labels.iter().any(|l| l.starts_with("sub/")), "sub-packages are not entered");
    assert_eq!(labels(&deps), vec![":app"], "local targets first, the own target excluded, prefix ':'");
}

/// Runtime finding: after a sync the index answers the enclosing target too (`:test`, `//pkg:test`); a target is
/// never offered as a dependency of itself.
#[test]
fn label_completion_excludes_the_enclosing_target_from_the_index() {
    let text = "py_library(name = \"library\")\npy_test(name = \"test\", deps = [\":\", \"\"])\n";
    let w = TestWorld::new("pkg/BUILD", text).targets(&[
        (":library", "py_library"),
        (":test", "py_test"),
        ("//pkg:library", "py_library"),
        ("//pkg:test", "py_test"),
        ("@//pkg:test", "py_test"),
        ("@@//pkg:test", "py_test"),
        ("//other:test", "py_test"),
    ]);
    assert_eq!(labels(&complete(&w, at(text, "[\":\"", 3))), vec![":library"]);
    let all = complete(&w, at(text, ", \"\"]", 3));
    let l = labels(&all);
    assert!(l.contains(&":library") && l.contains(&"//pkg:library") && l.contains(&"//other:test"), "{l:?}");
    for own in [":test", "//pkg:test", "@//pkg:test", "@@//pkg:test"] {
        assert!(!l.contains(&own), "{own} offered: {l:?}");
    }
}

#[test]
fn completion_golden_visibility() {
    let text = "cc_library(name = \"lib\", visibility = [\"\"])\n";
    let w = TestWorld::new("pkg/BUILD", text).targets(&[
        ("//a/b:x", "cc_library"),
        ("//a/b:y", "cc_library"),
        ("//c:z", "java_library"),
    ]);
    let c = complete(&w, at(text, "[\"\"]", 2));
    assert_golden(&format!("{GOLDEN}/completion/visibility.txt"), &render(&c, text));
    let l = labels(&c);
    assert_eq!(&l[..2], &["//visibility:public", "//visibility:private"]);
    assert!(l.contains(&"//a/b:__pkg__") && l.contains(&"//a/b:__subpackages__") && l.contains(&"//c:__pkg__"));
    assert!(!l.contains(&"//a/b:x:__pkg__"), "built from packages, not target labels (HG quirk fixed)");
}

#[test]
fn completion_of_struct_fields_and_star_params() {
    let text = "s = struct(alpha = 1, beta = 2)\ns.\ndef f(*\n";
    let w = TestWorld::new("defs.bzl", text);
    assert_eq!(labels(&complete(&w, at(text, "s.\n", 2))), vec!["alpha", "beta"]);
    let text = "def f(*a, **k):\n    pass\n";
    let w = TestWorld::new("defs.bzl", text);
    assert_eq!(labels(&complete(&w, at(text, "*a", 2))), vec!["args"]);
    assert_eq!(labels(&complete(&w, at(text, "**k", 3))), vec!["kwargs"]);
}

// --- code actions ----------------------------------------------------------------------------------------------------

fn apply(text: &str, edits: &[Edit]) -> String {
    let mut edits = edits.to_vec();
    edits.sort_by_key(|e| std::cmp::Reverse(e.range.start));
    let mut s = text.to_string();
    for e in edits {
        s.replace_range(e.range.start as usize..e.range.end as usize, &e.text);
    }
    s
}

#[test]
fn glob_allow_empty_quick_fix_matches_hg_goldens() {
    for name in ["EmptyGlob", "EmptyGlobNotAllowed", "NoArgsGlob", "UnresolvedGlob"] {
        let before = std::fs::read_to_string(third_party(&format!("testdata/files/quickFixes/{name}.bzl"))).unwrap();
        let after =
            std::fs::read_to_string(third_party(&format!("testdata/files/quickFixes/{name}.bzl.after"))).unwrap();
        let (text, _, m) = strip_markup(&before);
        // Deviation: glob checks run in BUILD files only (the HG test files are `.bzl`).
        let w = TestWorld::new("BUILD", &text).file("example1.java", "").file("example2.java", "");
        let (p, a) = w.parse();
        let fixes = code_actions(&p, &a, &w, TextRange::empty(m["caret"]));
        let fix =
            fixes.iter().find(|f| f.title == "Set allow_empty = True").unwrap_or_else(|| panic!("{name}: {fixes:?}"));
        assert_eq!(apply(&text, &fix.edits), after, "{name}");
    }
}

#[test]
fn quick_fixes_for_loads_and_unknown_arguments() {
    let text = "load(\":defs.bzl\", \"a\", \"b\", \"a\")\nload(\":defs.bzl\", \"c\")\na()\n";
    let w = TestWorld::new("pkg/BUILD", text).file("pkg/defs.bzl", "def a():\n    pass\nb = 1\nc = 2\n");
    let (p, a) = w.parse();
    let dup = code_actions(&p, &a, &w, TextRange::empty(at(text, "\"a\")", 1)));
    let fix = dup.iter().find(|f| f.title.starts_with("Remove duplicate")).unwrap();
    assert_eq!(apply(text, &fix.edits), "load(\":defs.bzl\", \"a\", \"b\")\nload(\":defs.bzl\", \"c\")\na()\n");
    let unused = code_actions(&p, &a, &w, TextRange::empty(at(text, "\"b\"", 1)));
    let fix = unused.iter().find(|f| f.title == "Remove unused load symbol 'b'").unwrap();
    assert_eq!(apply(text, &fix.edits), "load(\":defs.bzl\", \"a\", \"a\")\nload(\":defs.bzl\", \"c\")\na()\n");
    let only = code_actions(&p, &a, &w, TextRange::empty(at(text, "\"c\"", 1)));
    let fix = only.iter().find(|f| f.title == "Remove unused load symbol 'c'").unwrap();
    assert_eq!(apply(text, &fix.edits), "load(\":defs.bzl\", \"a\", \"b\", \"a\")\na()\n");

    let text = "def f(a):\n    pass\nf(1, bogus = 2)\nf(bogus = 3)\n";
    let w = TestWorld::new("a.bzl", text);
    let (p, a) = w.parse();
    let fix = code_actions(&p, &a, &w, TextRange::empty(at(text, "bogus = 2", 1)))
        .into_iter()
        .find(|f| f.title == "Remove argument")
        .unwrap();
    assert_eq!(apply(text, &fix.edits), "def f(a):\n    pass\nf(1)\nf(bogus = 3)\n");
    let fix = code_actions(&p, &a, &w, TextRange::empty(at(text, "bogus = 3", 1)))
        .into_iter()
        .find(|f| f.title == "Remove argument")
        .unwrap();
    assert_eq!(apply(text, &fix.edits), "def f(a):\n    pass\nf(1, bogus = 2)\nf()\n");
}

// --- rename ----------------------------------------------------------------------------------------------------------

#[test]
fn rename_locals_and_top_level_symbols() {
    let text = "x = 1\ndef f(y):\n    z = y + x\n    return z\nprint(x)\n";
    let w = TestWorld::new("a.bzl", text);
    let (p, a) = w.parse();
    assert_eq!(prepare_rename(&p, &a, at(text, "y)", 0)), Some((TextRange::new(12, 13), "y".to_string())));
    assert_eq!(prepare_rename(&p, &a, at(text, "1\n", 0)), None);
    let plan = rename(&p, &a, &w, at(text, "y + x", 0), "w").unwrap();
    assert_eq!(apply(text, &plan.in_file), "x = 1\ndef f(w):\n    z = w + x\n    return z\nprint(x)\n");
    let plan = rename(&p, &a, &w, 0, "top").unwrap();
    assert_eq!(apply(text, &plan.in_file), "top = 1\ndef f(y):\n    z = y + top\n    return z\nprint(top)\n");
    assert!(plan.target_rename.is_none());
    // Conflicts and invalid names.
    assert_eq!(rename(&p, &a, &w, at(text, "z = y", 0), "y"), Err("'y' already exists in 'f'".to_string()));
    assert_eq!(rename(&p, &a, &w, at(text, "z = y", 0), "x"), Err("'x' already exists in 'f'".to_string()));
    assert!(rename(&p, &a, &w, 0, "not valid").is_err());
    assert!(rename(&p, &a, &w, 0, "def").is_err());
}

#[test]
fn rename_load_alias_and_loaded_name() {
    let text = "load(\":defs.bzl\", \"foo\", b = \"bar\")\nfoo()\nb()\n";
    let w = TestWorld::new("pkg/BUILD", text).file("pkg/defs.bzl", "def foo():\n    pass\ndef bar():\n    pass\n");
    let (p, a) = w.parse();
    let plan = rename(&p, &a, &w, at(text, "b()", 0), "baz").unwrap();
    assert_eq!(apply(text, &plan.in_file), "load(\":defs.bzl\", \"foo\", baz = \"bar\")\nfoo()\nbaz()\n");
    // The string of a plain load names the exported symbol; renaming a use turns it into an alias.
    assert_eq!(prepare_rename(&p, &a, at(text, "\"foo\"", 2)), None);
    let plan = rename(&p, &a, &w, at(text, "foo()", 0), "my_foo").unwrap();
    assert_eq!(apply(text, &plan.in_file), "load(\":defs.bzl\", my_foo = \"foo\", b = \"bar\")\nmy_foo()\nb()\n");
}

#[test]
fn rename_build_target_and_cross_file_label_edits() {
    let text = "cc_library(name = \"lib\")\ncc_binary(name = \"app\", deps = [\":lib\", \"//pkg:lib\", \"lib\"])\n";
    let w = TestWorld::new("pkg/BUILD", text);
    let (p, a) = w.parse();
    let (r, name) = prepare_rename(&p, &a, at(text, "lib\")", 0)).unwrap();
    assert_eq!((range_text(text, r), name.as_str()), ("lib", "lib"));
    let (r, _) = prepare_rename(&p, &a, at(text, "\":lib\"", 3)).unwrap();
    assert_eq!(range_text(text, r), "lib");
    let plan = rename(&p, &a, &w, at(text, "lib\")", 0), "core").unwrap();
    assert_eq!(
        apply(text, &plan.in_file),
        "cc_library(name = \"core\")\ncc_binary(name = \"app\", deps = [\":core\", \"//pkg:core\", \"core\"])\n"
    );
    assert_eq!(
        plan.target_rename,
        Some(TargetRename { canonical_label: "@@//pkg:lib".into(), old_name: "lib".into(), new_name: "core".into() })
    );
    assert_eq!(
        rename(&p, &a, &w, at(text, "lib\")", 0), "app"),
        Err("Target 'app' already exists in file 'BUILD'".into())
    );
    assert!(rename(&p, &a, &w, at(text, "lib\")", 0), "").is_err());

    // Another BUILD file referencing the target.
    let other = "cc_test(name = \"t\", deps = [\"//pkg:lib\", \"//pkg:lib2\", \":lib\", \"//other:lib\"])\n";
    let ow = TestWorld::new("other/BUILD", other).file("pkg/BUILD", text);
    let op = parse(other);
    let edits = label_reference_edits(other, &op, &ow, plan.target_rename.as_ref().unwrap());
    assert_eq!(
        apply(other, &edits),
        "cc_test(name = \"t\", deps = [\"//pkg:core\", \"//pkg:lib2\", \":lib\", \"//other:lib\"])\n"
    );
}

// --- index edges ----------------------------------------------------------------------------------------------------

#[test]
fn index_edges_of_build_and_bzl_files() {
    let text = "load(\":defs.bzl\", \"my_rule\", alias = \"other\")\nmy_rule(name = \"a\", deps = [\":b\", \"//x/y:z\", \"@dep//:lib\", \"src.cc\"])\nalias()\n";
    let w = TestWorld::new("pkg/BUILD.bazel", text).file("pkg/defs.bzl", "");
    let (p, a) = w.parse();
    let e = index_edges(&p, &a, &w);
    let render = |v: &[(String, TextRange)]| {
        v.iter().map(|(k, r)| format!("{k} @ {:?}", range_text(text, *r))).collect::<Vec<_>>()
    };
    assert_eq!(render(&e.definitions), vec!["@@//pkg:a @ \"a\""]);
    assert_eq!(
        render(&e.references),
        vec![
            "@@//pkg:defs.bzl @ \"defs.bzl\"",
            "@@//pkg:defs.bzl#my_rule @ \"my_rule\"",
            "@@//pkg:defs.bzl#other @ \"other\"",
            "@@//pkg:defs.bzl#my_rule @ \"my_rule\"",
            "@@//pkg:b @ \"b\"",
            "@@//x/y:z @ \"z\"",
            "@dep//:lib @ \"lib\"",
            "@@//pkg:defs.bzl#other @ \"alias\"",
        ]
    );
    let bzl = "load(\"//tools:x.bzl\", \"helper\")\ndef macro(name):\n    helper(name)\nCONST = 1\n_private = 2\n";
    let w = TestWorld::new("pkg/defs.bzl", bzl).file("pkg/BUILD", "");
    let (p, a) = w.parse();
    let e = index_edges(&p, &a, &w);
    let defs: Vec<String> = e.definitions.iter().map(|(k, r)| format!("{k} @ {:?}", range_text(bzl, *r))).collect();
    assert_eq!(
        defs,
        vec![
            "@@//pkg:defs.bzl @ \"\"",
            "@@//pkg:defs.bzl#macro @ \"macro\"",
            "@@//pkg:defs.bzl#CONST @ \"CONST\"",
            "@@//pkg:defs.bzl#_private @ \"_private\""
        ]
    );
    assert!(e.references.iter().any(|(k, _)| k == "@@//tools:x.bzl#helper"));
    // Unknown file label: no edges.
    let mut w = TestWorld::new("pkg/BUILD", "x(name = \"a\")");
    w.unknown = true;
    let (p, a) = w.parse();
    assert_eq!(index_edges(&p, &a, &w), Default::default());
}

/// OpenIDEA 0.1.61 rejects a whole document with more than 4 096 definitions + references or a key longer than
/// 1 024 bytes ("invalid navigation anchors", seen on a third-party `.bzl` listing thousands of archives): the indexer
/// stays within [`MAX_ANCHORS`] in total, never emits plain strings that are no label (checksums, URLs, file names)
/// and drops over-long keys.
#[test]
fn index_edges_stay_within_the_host_limits() {
    use gd_starlark_sema::{MAX_ANCHORS, MAX_KEY_BYTES};
    // A mellanox-like .bzl: many symbols, each an archive with a checksum, URLs and labels.
    let mut bzl = String::from("load(\"@bazel_tools//tools/build_defs/repo:http.bzl\", \"http_archive\")\n");
    for i in 0..3000 {
        bzl.push_str(&format!(
            "PKG_{i} = \"pkg{i}\"\ndef repo_{i}():\n    http_archive(name = \"r{i}\", sha256 = \"{:064x}\", \
             urls = [\"https://example.com/{i}.tgz\"], build_file = \"@//third_party:r{i}.BUILD\")\n",
            i
        ));
    }
    let w = TestWorld::new("third_party/mellanox/mellanox.bzl", &bzl).file("third_party/mellanox/BUILD", "");
    let (p, a) = w.parse();
    let e = index_edges(&p, &a, &w);
    assert!(e.definitions.len() + e.references.len() <= MAX_ANCHORS, "{}", e.definitions.len() + e.references.len());
    assert!(e.definitions.len() >= MAX_ANCHORS / 2, "definitions come first");
    assert!(e.references.iter().all(|(k, _)| !k.contains("example.com") && !k.ends_with(&format!("{:064x}", 7))));
    // The load statement wins over the label strings when the cap bites.
    assert!(e.references.iter().any(|(k, _)| k.ends_with("http.bzl#http_archive")));

    // Plain strings in a BUILD file: only names of targets defined here.
    let text = "x(name = \"a\", srcs = [\"a.go\", \"b\"], deps = [\"a\", \"sub:t\", \"https://x/y\"])\n";
    let w = TestWorld::new("pkg/BUILD", text);
    let (p, a) = w.parse();
    let keys: Vec<String> = index_edges(&p, &a, &w).references.into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, ["@@//pkg:a", "@@//pkg/sub:t"]);

    // An over-long label is dropped, the rest of the file is kept; duplicates collapse.
    let long = format!("//{}:t", "p/".repeat(MAX_KEY_BYTES));
    let text = format!("x(name = \"a\", deps = [\"{long}\", \":a\"])\nx(name = \"a\")\n");
    let w = TestWorld::new("pkg/BUILD", &text);
    let (p, a) = w.parse();
    let e = index_edges(&p, &a, &w);
    assert!(e.definitions.iter().chain(&e.references).all(|(k, _)| k.len() <= MAX_KEY_BYTES));
    assert_eq!(e.references.len(), 1);
    assert_eq!(e.definitions.len(), 2, "two calls, two ranges");
}

// --- injections -------------------------------------------------------------------------------------------------------

#[test]
fn genrule_shell_injections_hg_cases() {
    let text = r#"genrule(name = "a", cmd = """echo $(SRCS) > $@""")
genrule(name = "b", cmd_bash = "cat " + "$<" + VAR + "x")
native.genrule(name = "c", cmd = ("a" + ("b")))
genrule(name = "d", cmd = " && ".join(["x", y, "z"]))
genrule(name = "e", cmd = VAR + OTHER)
genrule(name = "f", cmd_ps = "dir", outs = ["o"])
other_rule(cmd = "echo")
genrule(name = "g", cmd = sep.join(["n"]))
"#;
    let p = parse(text);
    let got: Vec<&str> = injections(&p).into_iter().map(|r| range_text(text, r)).collect();
    assert_eq!(got, vec!["echo $(SRCS) > $@", "cat ", "$<", "x", "a", "b", "x", "z"]);
}

// --- semantic tokens ----------------------------------------------------------------------------------------------

#[test]
fn semantic_tokens_of_build_and_bzl_files() {
    let text = "load(\":d.bzl\", \"r\")\nr(name = \"a\", x = [1])\n";
    let p = parse(text);
    let a = gd_starlark_sema::analyze(&p, FileKind::Build);
    let toks: Vec<(&str, SemKind)> =
        semantic_tokens(&p, &a, FileKind::Build).into_iter().map(|(r, k)| (range_text(text, r), k)).collect();
    assert_eq!(
        toks,
        vec![
            ("r", SemKind::LoadedSymbol),
            ("r", SemKind::BuildCallee),
            ("name", SemKind::NamedArgument),
            ("=", SemKind::NamedArgument),
            ("x", SemKind::NamedArgument),
            ("=", SemKind::NamedArgument),
        ]
    );
    let text = "type Pair[T] = tuple[T, T]\ndef f[U](x: U, y = 1) -> U:\n    return x\n";
    let p = parse(text);
    let a = gd_starlark_sema::analyze(&p, FileKind::Extension);
    let toks: Vec<(&str, SemKind)> =
        semantic_tokens(&p, &a, FileKind::Extension).into_iter().map(|(r, k)| (range_text(text, r), k)).collect();
    assert_eq!(
        toks,
        vec![
            ("type", SemKind::TypeKeyword),
            ("T", SemKind::TypeParameter),
            ("T", SemKind::TypeParameter),
            ("T", SemKind::TypeParameter),
            ("f", SemKind::FunctionDeclaration),
            ("U", SemKind::TypeParameter),
            ("x", SemKind::Parameter),
            ("U", SemKind::TypeParameter),
            ("y", SemKind::Parameter),
            ("U", SemKind::TypeParameter),
            ("x", SemKind::Parameter),
        ]
    );
}

// --- environment consistency ------------------------------------------------------------------------------------------

#[test]
fn env_for_file_name_is_consistent_with_file_kind() {
    use gd_builtins::{Env, env_for_file_name};
    // Every file name HG distinguishes (BazelFileType + Environment.from), plus extension and segment forms.
    let names = [
        "BUILD",
        "BUILD.bazel",
        "MODULE.bazel",
        "foo.MODULE.bazel",
        "WORKSPACE",
        "WORKSPACE.bazel",
        "WORKSPACE.bzlmod",
        "REPO.bazel",
        "VENDOR.bazel",
        "defs.bzl",
        "x.star",
        "tmpl.bzl.template",
        "BUILD.tmpl",
        "build",
    ];
    for n in names {
        let expected = match gd_starlark_syntax::file_kind(n) {
            FileKind::Build => Env::Build,
            FileKind::Module | FileKind::Workspace => Env::Module,
            FileKind::Repo => Env::Repo,
            FileKind::Vendor => Env::Vendor,
            FileKind::Extension => Env::Bzl,
        };
        assert_eq!(env_for_file_name(n), expected, "{n}");
    }
}
