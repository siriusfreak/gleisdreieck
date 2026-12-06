//! Completion / hover / signature goldens over the shipped data (`UPDATE_GOLDEN=1 cargo test -p gd-builtins` rewrites).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use gd_builtins::complete::{ActiveArg, argument_candidates, function_candidates, signature};
use gd_builtins::docs::{function_hover, param_hover};
use gd_builtins::{Env, builtins, env_for_file_name, select_version};
use gd_core::CompletionCandidate;

const VERSION: &str = "9.3.0";

fn render(cands: &[CompletionCandidate]) -> String {
    let mut s = String::new();
    for c in cands {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            c.label,
            c.insert.replace('\n', "\\n"),
            c.detail.as_deref().unwrap_or("-"),
            c.sort.as_deref().unwrap_or("-")
        ));
    }
    s
}

fn completion_golden(file_name: &str, golden: &str) {
    let b = builtins(VERSION);
    let env = env_for_file_name(file_name);
    let stmt = function_candidates(b, env, true);
    let expr = function_candidates(b, env, false);
    let out = format!(
        "# {file_name} → {env:?}, Bazel {VERSION}\n## statement position ({} items)\n{}## expression position ({} items)\n{}",
        stmt.len(),
        render(&stmt),
        expr.len(),
        render(&expr)
    );
    gd_core::golden::assert_golden(golden, &out);
    // Every candidate carries the signature as documentation.
    for c in &stmt {
        assert!(c.snippet && c.insert.contains("$0"), "{}", c.label);
        assert!(c.doc_markdown.as_deref().is_some_and(|d| d.starts_with("```starlark\n")), "{}", c.label);
    }
}

#[test]
fn completion_build() {
    completion_golden("BUILD.bazel", "tests/goldens/completion_build.txt");
    let b = builtins(VERSION);
    let c = function_candidates(b, Env::Build, true);
    let glob = c.iter().find(|c| c.label == "glob").unwrap();
    assert_eq!(glob.insert, "glob([\"$0\"])");
    assert!(c.iter().any(|c| c.label == "cc_library" && c.insert == "cc_library($0)"));
    assert!(c.iter().any(|c| c.label == "kt_jvm_library"));
    assert!(!c.iter().any(|c| c.label == "bazel_dep" || c.label == "rule"));
}

#[test]
fn completion_module() {
    completion_golden("MODULE.bazel", "tests/goldens/completion_module.txt");
    let c = function_candidates(builtins(VERSION), Env::Module, true);
    assert!(c.iter().any(|c| c.label == "bazel_dep"));
    assert!(!c.iter().any(|c| c.label == "cc_library" || c.label == "glob" || c.label == "load"));
}

#[test]
fn completion_bzl() {
    completion_golden("defs.bzl", "tests/goldens/completion_bzl.txt");
    let c = function_candidates(builtins(VERSION), Env::Bzl, false);
    assert!(c.iter().any(|c| c.label == "rule" && c.detail.as_deref() == Some("-> callable")));
    assert!(!c.iter().any(|c| c.label == "go_library"), "rules are statement-like");
}

#[test]
fn arguments() {
    let b = builtins(VERSION);
    let mut out = String::new();
    for (name, env, already) in [
        ("cc_library", Env::Build, vec![]),
        ("cc_library", Env::Build, vec!["name", "srcs", "deps"]),
        ("glob", Env::Build, vec![]),
        ("genrule", Env::Build, vec!["name"]),
        ("package", Env::Build, vec!["applicable_licenses"]),
        ("bazel_dep", Env::Module, vec![]),
        ("module", Env::Module, vec!["name"]),
        ("rule", Env::Bzl, vec!["implementation"]),
        ("go_test", Env::Build, vec!["name"]),
    ] {
        let f = b.get(name, env).unwrap_or_else(|| panic!("{name}"));
        let c = argument_candidates(f, &already);
        out.push_str(&format!("## {name} (already: {already:?}): {} items\n{}", c.len(), render(&c)));
    }
    gd_core::golden::assert_golden("tests/goldens/arguments.txt", &out);
}

#[test]
fn hovers_and_signatures() {
    let b = builtins(VERSION);
    let mut out = String::new();
    for (name, env) in [("glob", Env::Build), ("select", Env::Build), ("bazel_dep", Env::Module), ("len", Env::Bzl)] {
        let f = b.get(name, env).unwrap();
        out.push_str(&format!("==== function_hover({name})\n{}\n", function_hover(f)));
    }
    let glob = b.get("glob", Env::Build).unwrap();
    out.push_str(&format!("==== param_hover(glob, exclude)\n{}\n", param_hover(glob, &glob.params[1])));
    for arg in [ActiveArg::Positional(0), ActiveArg::Positional(1), ActiveArg::Named("allow_empty".to_string())] {
        let s = signature(glob, arg.clone());
        out.push_str(&format!(
            "==== signature(glob, {arg:?})\nlabel: {}\nactive: {:?}\nparams: {:?}\ndoc: {:?}\n",
            s.label,
            s.active_param,
            s.params.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(),
            s.doc_markdown
        ));
    }
    gd_core::golden::assert_golden("tests/goldens/hover.md", &out);
    // A long, structured doc (lists, pre, links) as its own golden.
    let genrule = b.get("genrule", Env::Build).unwrap();
    gd_core::golden::assert_golden("tests/goldens/hover_genrule.md", &format!("{}\n", function_hover(genrule)));
    let kt = b.get("kt_jvm_library", Env::Build).unwrap();
    gd_core::golden::assert_golden("tests/goldens/hover_kt_jvm_library.md", &format!("{}\n", function_hover(kt)));
}

#[test]
fn selection_feeds_lookup() {
    let v = gd_core::BazelVersion::parse("8.3.2").unwrap();
    let b = builtins(select_version(Some(&v)));
    assert_eq!(b.version(), "8.3.0");
    // 7.x ships android rules natively, 9.x does not.
    assert!(builtins("7.5.0").get("android_binary", Env::Build).is_some());
    assert!(builtins("9.3.0").get("android_binary", Env::Build).is_none());
    assert!(common::repo_root().join("crates/gd-builtins").is_dir());
}
