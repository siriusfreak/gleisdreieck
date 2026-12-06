//! Totality (no panic, ranges inside the text) on mutated and adversarial inputs, on a 1 MiB stack (the wasm
//! default), and the `perf_` budgets (docs/DESIGN.md §5.0: every function < 10 ms on a 2 000-line BUILD, release).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::string_slice)]

mod common;
use common::*;
use gd_core::TextRange;
use gd_starlark_sema as sema;
use std::time::Instant;

const SAMPLE_BUILD: &str = r#"load("@rules_cc//cc:defs.bzl", "cc_library", cc_bin = "cc_binary")
load(":defs.bzl", "my_macro", "VALUE")

package(default_visibility = ["//visibility:public"])

COPTS = ["-Wall"] + select({
    "//conditions:default": [],
    ":opt": ["-O2"],
})

cc_library(
    name = "lib",
    srcs = glob(["*.cc"], exclude = ["main.cc"]),
    hdrs = ["lib.h"],
    copts = COPTS,
    deps = [":dep", "//other:util", "@dep//:x"],
)

cc_bin(name = "app", srcs = ["main.cc"], deps = [":lib"])

my_macro(name = "m", value = VALUE, items = [x for x in ["a", "b"] if x])

genrule(
    name = "gen",
    outs = ["out.txt"],
    cmd = "echo " + "$(SRCS)" + " > $@",
)
"#;

const SAMPLE_BZL: &str = r#""""Rules."""

load("//tools:util.bzl", "helper", _alias = "other")

Info = provider(fields = ["files"])

def _impl(ctx):
    files = [f for f in ctx.files.srcs if f.basename.endswith(".cc")]
    out = ctx.actions.declare_file(ctx.label.name + ".out")
    for f in files:
        if not f:
            continue
        helper(f, out = out)
    return [DefaultInfo(files = depset([out])), Info(files = files)]

my_rule = rule(
    implementation = _impl,
    attrs = {"srcs": attr.label_list(allow_files = True), "deps": attr.label_list()},
)

def my_macro(name, value = None, *args, **kwargs):
    """Wraps my_rule.

    Args:
      name: the name.
    """
    s = struct(a = 1, b = lambda x, y = 2: x + y)
    my_rule(name = name, **kwargs)
    return s.b(value)
"#;

fn world(rel: &str, text: &str) -> TestWorld {
    let mut w = TestWorld::new(rel, text)
        .file("pkg/BUILD", "")
        .file("pkg/defs.bzl", "def my_macro(name, **kwargs):\n    pass\nVALUE = 1\n")
        .file("pkg/a.cc", "")
        .file("pkg/lib.h", "")
        .file("tools/util.bzl", "def helper(x, out = None):\n    pass\nother = 1\n")
        .file("tools/BUILD", "")
        .real_builtins("9.3.0")
        .targets(&[("//other:util", "cc_library"), ("//pkg:lib", "cc_library")]);
    w.scan_loads = false;
    w
}

fn check_range(text: &str, r: TextRange, what: &str) {
    assert!(r.start <= r.end && (r.end as usize) <= text.len(), "{what}: {r:?} outside text of {} bytes", text.len());
    assert!(
        text.is_char_boundary(r.start as usize) && text.is_char_boundary(r.end as usize),
        "{what}: {r:?} not on char boundaries"
    );
}

/// Runs every public function at a few offsets and checks the returned ranges.
fn exercise(rel: &str, text: &str) {
    let w = world(rel, text);
    let (p, a) = w.parse();
    for d in sema::diagnostics(&p, &a, &w) {
        check_range(text, d.range, "diagnostic");
        for f in d.fixes {
            for e in f.edits {
                check_range(text, e.range, "fix");
            }
        }
    }
    for (r, _) in sema::semantic_tokens(&p, &a, gd_starlark_syntax::file_kind(rel)) {
        check_range(text, r, "token");
    }
    for r in sema::injections(&p) {
        check_range(text, r, "injection");
    }
    for (r, _) in sema::document_links(&p, &w) {
        check_range(text, r, "link");
    }
    let e = sema::index_edges(&p, &a, &w);
    for (_, r) in e.definitions.iter().chain(&e.references) {
        check_range(text, *r, "index");
    }
    for f in sema::code_actions(&p, &a, &w, TextRange::new(0, text.len() as u32)) {
        for e in f.edits {
            check_range(text, e.range, "action");
        }
    }
    let len = text.len() as u32;
    let mut offsets: Vec<u32> = vec![0, len / 7, len / 3, len / 2, len * 2 / 3, len.saturating_sub(1), len];
    offsets.retain(|o| text.is_char_boundary(*o as usize));
    for o in offsets {
        for c in sema::completions(&p, &a, &w, o) {
            if let Some(r) = c.replace {
                check_range(text, r, "completion");
            }
        }
        if let Some(h) = sema::hover(&p, &a, &w, o)
            && let Some(r) = h.range
        {
            check_range(text, r, "hover");
        }
        let _ = sema::signature_help(&p, &a, &w, o);
        for d in sema::definition(&p, &a, &w, o) {
            if d.path == w.path
                && let Some(r) = d.range
            {
                check_range(text, r, "definition");
            }
        }
        for (r, _) in sema::document_highlights(&p, &a, o) {
            check_range(text, r, "highlight");
        }
        if let Some((r, _)) = sema::prepare_rename(&p, &a, o) {
            check_range(text, r, "prepare_rename");
        }
        if let Ok(plan) = sema::rename(&p, &a, &w, o, "renamed") {
            for e in plan.in_file {
                check_range(text, e.range, "rename");
            }
        }
    }
}

fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(1 << 20).spawn(f).unwrap().join().unwrap();
}

#[test]
fn mutation_test_no_panic_on_2000_inputs() {
    on_small_stack(|| {
        let mut n = 0;
        for (rel, sample, seed) in [("pkg/BUILD", SAMPLE_BUILD, 7u64), ("pkg/rules.bzl", SAMPLE_BZL, 11u64)] {
            for m in gd_core::testutil::mutate(sample, seed, 1000) {
                exercise(rel, &m);
                n += 1;
            }
        }
        assert!(n >= 2000);
    });
}

#[test]
fn adversarial_nesting_and_chains() {
    on_small_stack(|| {
        let deep = format!("x = {}1{}\n", "[".repeat(3000), "]".repeat(3000));
        let chain = format!("x = {}a\n", "a + ".repeat(5000));
        let calls = format!("x = {}\n", "f(".repeat(2000));
        let dots = format!("x = a{}\ny = a{}()\n", ".b".repeat(5000), ".b".repeat(900));
        let pow = format!("x = {}1\n", "2 ** ".repeat(3000));
        let cond = format!("x = {}0\n", "1 if c else ".repeat(3000));
        let defs = (0..300).map(|i| format!("{}def f{i}():\n", "    ".repeat(i))).collect::<String>();
        let lambdas = format!("x = {}1\n", "lambda: ".repeat(2000));
        let comps = format!("x = {}y{}\n", "[".repeat(500), " for y in z]".repeat(500));
        for text in [
            deep,
            chain,
            calls,
            dots,
            pow,
            cond,
            defs,
            lambdas,
            comps,
            "\u{feff}é = \"😀\n".to_string(),
            "\r\n\t\\\n".to_string(),
        ] {
            exercise("pkg/BUILD", &text);
            exercise("pkg/x.bzl", &text);
        }
    });
}

// --- performance ------------------------------------------------------------------------------------------------------

fn big_build(lines: usize) -> String {
    let mut s = String::from(
        "load(\"@rules_cc//cc:defs.bzl\", \"cc_library\", \"cc_test\")\nload(\":defs.bzl\", \"my_macro\", \"VALUE\")\n\n",
    );
    let mut i: usize = 0;
    while s.lines().count() < lines {
        s.push_str(&format!(
            "cc_library(\n    name = \"lib{i}\",\n    srcs = glob([\"lib{i}/*.cc\"], allow_empty = True),\n    hdrs = [\"lib{i}.h\"],\n    copts = [\"-DX={i}\"],\n    deps = [\":lib{}\", \"//other:util\"],\n    visibility = [\"//visibility:public\"],\n)\n\nmy_macro(name = \"m{i}\", value = VALUE)\n\n",
            i.saturating_sub(1)
        ));
        i += 1;
    }
    s
}

fn time<T>(what: &str, budget_ms: f64, f: impl Fn() -> T) {
    let _ = f();
    let runs = 5;
    let start = Instant::now();
    for _ in 0..runs {
        std::hint::black_box(f());
    }
    let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(runs);
    println!("perf {what}: {ms:.2} ms (budget {budget_ms} ms)");
    assert!(ms < budget_ms * 3.0, "{what}: {ms:.2} ms exceeds 3× the budget of {budget_ms} ms");
}

#[test]
#[ignore]
fn perf_all_functions_on_2000_line_build() {
    let mut text = big_build(1990);
    text.push_str("cc_library(\n    name = \"last\",\n    \n)\n");
    let w = world("pkg/BUILD", &text);
    let (p, a) = w.parse();
    let mid = text.len() as u32 / 2;
    let in_deps = text[..mid as usize].rfind(":lib").unwrap() as u32 + 2;
    let in_args = text.rfind("    \n)").unwrap() as u32 + 4;
    let callee = text[..mid as usize].rfind("cc_library(").unwrap() as u32 + 3;
    let budget = 10.0;
    time("analyze", budget, || sema::analyze(&p, gd_starlark_syntax::FileKind::Build));
    time("diagnostics", budget, || sema::diagnostics(&p, &a, &w));
    time("code_actions", budget, || sema::code_actions(&p, &a, &w, TextRange::empty(mid)));
    time("completions (label)", budget, || sema::completions(&p, &a, &w, in_deps));
    time("completions (argument)", budget, || sema::completions(&p, &a, &w, in_args));
    time("completions (statement)", budget, || sema::completions(&p, &a, &w, text.len() as u32));
    time("hover", budget, || sema::hover(&p, &a, &w, callee));
    time("signature_help", budget, || sema::signature_help(&p, &a, &w, in_deps));
    time("definition", budget, || sema::definition(&p, &a, &w, in_deps));
    time("document_highlights", budget, || sema::document_highlights(&p, &a, at(&text, "VALUE)", 1)));
    time("document_links", budget, || sema::document_links(&p, &w));
    time("semantic_tokens", budget, || sema::semantic_tokens(&p, &a, gd_starlark_syntax::FileKind::Build));
    time("prepare_rename", budget, || sema::prepare_rename(&p, &a, at(&text, "lib7\"", 1)));
    time("rename", budget, || sema::rename(&p, &a, &w, at(&text, "lib7\"", 1), "renamed"));
    time("index_edges", budget, || sema::index_edges(&p, &a, &w));
    time("injections", budget, || sema::injections(&p));
}

#[test]
#[ignore]
fn perf_all_functions_on_2000_line_bzl() {
    let mut text = String::new();
    let mut i = 0;
    while text.lines().count() < 2000 {
        text.push_str(
            &SAMPLE_BZL
                .replace("_impl", &format!("_impl{i}"))
                .replace("my_rule", &format!("my_rule{i}"))
                .replace("my_macro", &format!("my_macro{i}")),
        );
        i += 1;
    }
    let w = world("pkg/rules.bzl", &text);
    let (p, a) = w.parse();
    let mid = text[..text.len() / 2].rfind("return [DefaultInfo").unwrap() as u32 + 7;
    let use_of_impl = text[..text.len() / 2].rfind("implementation = _impl").unwrap() as u32 + 19;
    let budget = 10.0;
    time("bzl analyze", budget, || sema::analyze(&p, gd_starlark_syntax::FileKind::Extension));
    time("bzl diagnostics", budget, || sema::diagnostics(&p, &a, &w));
    time("bzl completions", budget, || sema::completions(&p, &a, &w, mid));
    time("bzl definition", budget, || sema::definition(&p, &a, &w, use_of_impl));
    time("bzl hover", budget, || sema::hover(&p, &a, &w, use_of_impl));
    time("bzl highlights", budget, || sema::document_highlights(&p, &a, use_of_impl));
    time("bzl rename", budget, || sema::rename(&p, &a, &w, use_of_impl, "renamed"));
    time("bzl index_edges", budget, || sema::index_edges(&p, &a, &w));
    time("bzl semantic_tokens", budget, || sema::semantic_tokens(&p, &a, gd_starlark_syntax::FileKind::Extension));
}

#[test]
#[ignore]
fn perf_build_calling_macros_of_a_large_bzl() {
    // ~150 calls of a macro loaded from a 2 000-line .bzl: the loaded file is analysed once per world parse.
    let mut bzl = String::from("def my_macro(name, value = None, **kwargs):\n    pass\nVALUE = 1\n");
    let mut i = 0;
    while bzl.lines().count() < 2000 {
        bzl.push_str(
            &SAMPLE_BZL.replace("my_macro", &format!("other_macro{i}")).replace("_impl", &format!("_impl{i}")),
        );
        i += 1;
    }
    let text = big_build(2000);
    let mut w = world("pkg/BUILD", &text);
    w = w.file("pkg/defs.bzl", &bzl);
    let (p, a) = w.parse();
    time("diagnostics (macros of a large .bzl)", 10.0, || sema::diagnostics(&p, &a, &w));
    time("signature_help (macro of a large .bzl)", 10.0, || {
        sema::signature_help(&p, &a, &w, at(&text, "value = VALUE", 0))
    });
}

#[test]
#[ignore]
fn perf_native_rule_calls_without_load() {
    // Native rules called without `load()` are validated against the builtins' signatures (review:editor finding):
    // 2 000 calls must not convert each builtin's HTML doc to Markdown per call.
    let mut text = String::new();
    for i in 0..1000 {
        text.push_str(&format!(
            "genrule(name = \"g{i}\", srcs = [\"in{i}\"], outs = [\"out{i}\"], cmd = \"cp $< $@\")\n\
             config_setting(name = \"c{i}\", values = {{\"cpu\": \"k8\"}})\n"
        ));
    }
    for (rel, version) in [("pkg/BUILD", "9.3.0"), ("pkg/BUILD", "8.2.0")] {
        let mut w = world(rel, &text);
        w.builtins = Bi::Real(gd_builtins::builtins(version));
        let (p, a) = w.parse();
        let d = sema::diagnostics(&p, &a, &w);
        assert!(d.is_empty(), "{d:?}");
        time(&format!("diagnostics (2 000 native rule calls, {version})"), 10.0, || sema::diagnostics(&p, &a, &w));
        time(&format!("code_actions (2 000 native rule calls, {version})"), 10.0, || {
            sema::code_actions(&p, &a, &w, TextRange::empty(text.len() as u32 / 2))
        });
    }
}
