//! Unit tests of the indexer: T0 walk rules, T0 state and its load graph, the startup diff, git output parsing,
//! seeding copies, `query_seq`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use super::changes::{diff_walk, fsmonitor_is_hook, is_index_file, parse_names_z, parse_status_z};
use super::t0_walk::{
    self, PkgIx, T0Graph, T0State, WalkConfig, glob_match, parse_bazelignore, parse_ignore_directories,
};
use super::*;
use gd_sync::affected::{Affected, Change, ChangeKind, Context, LoadGraph, affected_packages};
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "gd23-unit-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

fn write(root: &std::path::Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A small workspace exercising every T0 rule.
fn workspace() -> PathBuf {
    let ws = tmp("ws");
    write(&ws, "MODULE.bazel", "module(name = \"t\")\n");
    write(&ws, "BUILD.bazel", "");
    write(&ws, "a/BUILD", "load(\"//tools:defs.bzl\", \"lib\")\nlib(name = \"a\")\n");
    write(&ws, "a/BUILD.bazel", "load(\":local.bzl\", \"x\")\nlib(name = \"a2\", srcs = [\"a.go\"])\n");
    write(&ws, "a/local.bzl", "load(\"//tools:defs.bzl\", \"lib\")\nx = 1\n");
    write(&ws, "a/b/c/BUILD", "lib(name = \"c\")\n");
    write(&ws, "tools/BUILD.bazel", "exports_files([\"defs.bzl\"])\n");
    write(&ws, "tools/defs.bzl", "load(\"//tools/private:common.bzl\", \"c\")\nlib = 1\n");
    write(&ws, "tools/private/common.bzl", "c = 1\n");
    write(&ws, "ignored/BUILD", "lib(name = \"i\")\n");
    write(&ws, ".bazelignore", "# comment\nignored\n./also/\n");
    write(&ws, "also/BUILD", "");
    write(&ws, "deep/x/node_modules/BUILD", "");
    write(&ws, "REPO.bazel", "ignore_directories([\"**/node_modules\", \"gen/*\"])\n");
    write(&ws, "gen/out/BUILD", "");
    write(&ws, "gen/BUILD", "lib(name = \"gen\")\n");
    write(&ws, "nested/MODULE.bazel", "");
    write(&ws, "nested/BUILD", "");
    write(&ws, "nested/sub/BUILD", "");
    write(&ws, "old/BUILD", "lib(name = \"old\")\n");
    write(&ws, "old/sub/BUILD", "lib(name = \"kept\")\n");
    write(&ws, ".bazelrc", "build --deleted_packages=//old\ntry-import %workspace%/user.bazelrc\n");
    write(&ws, "user.bazelrc", "query --deleted_packages=nothing/here\n");
    write(&ws, ".git/HEAD", "ref: refs/heads/main\n");
    write(&ws, ".git/x/BUILD", "");
    write(&ws, "dir.bazelbsp/BUILD", "");
    write(&ws, ".bazelbsp/BUILD", "");
    write(&ws, "bazel-out/BUILD", "");
    write(&ws, "state/index/BUILD", "");
    std::os::unix::fs::symlink(ws.join("a"), ws.join("link")).unwrap();
    ws
}

fn walk_of(ws: &std::path::Path) -> t0_walk::WalkResult {
    t0_walk::walk(&WalkConfig {
        workspace: ws.to_path_buf(),
        skip_abs: vec![ws.join("state")],
        threads: 3,
        background: false,
        hints: true,
    })
}

#[test]
fn t0_walk_rules() {
    let ws = workspace();
    let w = walk_of(&ws);
    let pkgs: Vec<&str> = w.packages.iter().map(|p| p.pkg.as_str()).collect();
    assert_eq!(pkgs, vec!["", "a", "a/b/c", "dir.bazelbsp", "gen", "old/sub", "tools"]);
    // BUILD.bazel wins over BUILD; its loads, relative ones resolved against the package.
    let a = &w.packages[1];
    assert_eq!(a.build_name, "BUILD.bazel");
    assert_eq!(a.loads, vec!["//a:local.bzl".to_string()]);
    assert_eq!(a.hints.iter().map(|h| (h.name.as_str(), h.kind.as_str())).collect::<Vec<_>>(), vec![("a2", "lib")]);
    assert_eq!(w.deleted_packages, vec!["old".to_string()]);
    assert_eq!(w.nested_repos, vec!["nested".to_string()]);
    assert_eq!(
        w.bzls.iter().map(|b| b.path.as_str()).collect::<Vec<_>>(),
        vec!["a/local.bzl", "tools/defs.bzl", "tools/private/common.bzl"]
    );
    assert!(w.root_files.contains(&"MODULE.bazel".to_string()) && w.root_files.contains(&"REPO.bazel".to_string()));
    assert!(w.errors.is_empty(), "{:?}", w.errors);
    // Deterministic whatever the thread count.
    let w1 = t0_walk::walk(&WalkConfig {
        workspace: ws.clone(),
        skip_abs: vec![ws.join("state")],
        threads: 1,
        background: false,
        hints: true,
    });
    assert_eq!(w1.packages, w.packages);
    assert_eq!(w1.bzls, w.bzls);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn t0_walk_reports_unreadable_directories() {
    use std::os::unix::fs::PermissionsExt;
    let ws = workspace();
    let locked = ws.join("locked");
    std::fs::create_dir_all(locked.join("in")).unwrap();
    std::fs::write(locked.join("in/BUILD"), "").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let w = walk_of(&ws);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if crate::sys::getuid() != 0 {
        assert!(w.errors.iter().any(|e| e.starts_with("Cannot read locked")), "{:?}", w.errors);
    }
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn ignore_parsers_and_globs() {
    assert_eq!(parse_bazelignore("# x\n\nfoo/\n./bar\n  baz/qux  \n.\n"), vec!["foo", "bar", "baz/qux"]);
    assert_eq!(
        parse_ignore_directories("# c\nignore_directories([\"a\", '**/b', # x\n \"c/*\"])\nother([\"no\"])\n"),
        vec!["a", "**/b", "c/*"]
    );
    assert!(parse_ignore_directories("nothing here").is_empty());
    assert!(glob_match("**/node_modules", "node_modules"));
    assert!(glob_match("**/node_modules", "a/b/node_modules"));
    assert!(!glob_match("**/node_modules", "a/node_modules/x"));
    assert!(glob_match("gen/*", "gen/out"));
    assert!(!glob_match("gen/*", "gen"));
    assert!(glob_match("a?c", "abc"));
    assert!(glob_match("x/**", "x/y/z"));
    assert!(!glob_match("", "a"));
}

#[test]
fn bazelrc_chain_follows_imports_inside_the_workspace() {
    let ws = workspace();
    write(&ws, "tools/ci.bazelrc", "import %workspace%/tools/more.bazelrc\nbuild --jobs=1\n");
    write(&ws, "tools/more.bazelrc", "import ci.bazelrc\n");
    write(&ws, ".bazelrc", "import %workspace%/tools/ci.bazelrc\ntry-import /etc/outside.bazelrc\n");
    let files: Vec<String> = t0_walk::read_bazelrc_chain(&ws).into_iter().map(|(p, _)| p).collect();
    assert_eq!(files, vec![".bazelrc", "tools/ci.bazelrc", "tools/more.bazelrc"]);
    let _ = std::fs::remove_dir_all(&ws);
}

fn state_of(ws: &std::path::Path) -> T0State {
    let mut s = T0State::default();
    s.apply_walk(&walk_of(ws));
    s
}

#[test]
fn t0_state_load_graph() {
    let ws = workspace();
    let mut s = state_of(&ws);
    assert_eq!(s.bzls["a/local.bzl"].label, "//a:local.bzl");
    assert_eq!(s.bzls["tools/private/common.bzl"].label, "//tools:private/common.bzl");
    let snap: Option<&gd_store::Snapshot> = None;
    let g = T0Graph { t0: std::cell::RefCell::new(&mut s), snap };
    assert_eq!(g.package_of_build_file("a/BUILD.bazel").as_deref(), Some("a"));
    assert_eq!(g.package_of_build_file("a/BUILD"), None, "shadowed by BUILD.bazel");
    assert_eq!(g.parent_package("a/b/c").as_deref(), Some("a"));
    assert_eq!(g.package_count(), 7);
    // tools/private/common.bzl ← tools/defs.bzl ← a/local.bzl ← //a (the BUILD file's own load of defs.bzl is
    // shadowed; the closure still reaches //a through local.bzl).
    assert_eq!(g.packages_loading("tools/private/common.bzl", 10), Ok(vec!["a".to_string()]));
    assert_eq!(g.packages_loading("//tools:defs.bzl", 10), Ok(vec!["a".to_string()]));
    assert!(g.packages_loading("//tools:defs.bzl", 0).is_err());
    // A .bzl edit through the rules.
    let a = affected_packages(
        &[Change { path: "tools/defs.bzl".into(), kind: ChangeKind::Modified }],
        &g,
        &Context::default(),
    );
    assert_eq!(
        a,
        Affected::Packages {
            modified: ["a".to_string()].into(),
            added: Default::default(),
            deleted: Default::default()
        }
    );
    let t0 = s.t0_data();
    assert_eq!(t0.packages.len(), 7);
    assert!(
        t0.loads.iter().any(|(l, v)| l == "//tools:defs.bzl" && v == &vec!["//tools:private/common.bzl".to_string()])
    );
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn t0_state_round_trip_and_version() {
    let ws = workspace();
    let mut s = state_of(&ws);
    s.packages.get_mut("a").unwrap().ix = PkgIx::Ok;
    s.src_exts.insert("go".into(), 3);
    s.src_exts.insert("py".into(), 9);
    let p = ws.join("state/t0/state.json");
    s.save(&p).unwrap();
    let back = T0State::load(&p).unwrap();
    assert_eq!(back.packages, s.packages);
    assert_eq!(back.bzls, s.bzls);
    assert_eq!(back.top_src_exts(), vec!["py".to_string(), "go".to_string()]);
    std::fs::write(&p, b"{\"version\": 999}").unwrap();
    assert!(T0State::load(&p).is_none());
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn startup_diff_against_the_persisted_state() {
    let ws = workspace();
    let mut prev = state_of(&ws);
    for p in prev.packages.values_mut() {
        p.ix = PkgIx::Ok;
        p.indexed_hash = p.hash;
    }
    // No change → nothing.
    assert!(diff_walk(&prev, &walk_of(&ws)).is_empty());
    write(&ws, "a/BUILD.bazel", "lib(name = \"changed\")\n");
    write(&ws, "new/BUILD", "");
    std::fs::remove_file(ws.join("a/b/c/BUILD")).unwrap();
    write(&ws, "tools/defs.bzl", "lib = 2\n");
    let mut d = diff_walk(&prev, &walk_of(&ws));
    d.sort();
    let want = vec![
        Change { path: "a/BUILD.bazel".into(), kind: ChangeKind::Modified },
        Change { path: "a/b/c/BUILD".into(), kind: ChangeKind::Deleted },
        Change { path: "new/BUILD".into(), kind: ChangeKind::Created },
        Change { path: "tools/defs.bzl".into(), kind: ChangeKind::Modified },
    ];
    assert_eq!(d, want);
    // A hint package (never queried) with new content needs no re-query.
    prev.packages.get_mut("a").unwrap().ix = PkgIx::Hint;
    assert!(!diff_walk(&prev, &walk_of(&ws)).iter().any(|c| c.path == "a/BUILD.bazel"));
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn git_outputs() {
    assert_eq!(parse_names_z(b"a/BUILD\0b.bzl\0"), vec!["a/BUILD", "b.bzl"]);
    assert_eq!(
        parse_status_z(b" M a/BUILD\0R  new/BUILD\0old/BUILD\0?? x.bzl\0D  gone/BUILD.bazel\0"),
        vec!["a/BUILD", "new/BUILD", "old/BUILD", "x.bzl", "gone/BUILD.bazel"]
    );
    assert!(parse_status_z(b"").is_empty());
    assert!(!fsmonitor_is_hook("[core]\n\tfsmonitor = true\n"));
    assert!(!fsmonitor_is_hook("[core]\nbare = false\n"));
    assert!(fsmonitor_is_hook("[core]\n\tfsmonitor = .git/hooks/query-watchman\n"));
    assert!(!fsmonitor_is_hook("[other]\nfsmonitor = /x\n"));
    assert!(super::changes::fsmonitor_builtin("[core]\n\tfsmonitor = true\n"));
    assert!(!super::changes::fsmonitor_builtin("[core]\n\tfsmonitor = /hook\n"));
    assert!(!super::changes::fsmonitor_builtin("[user]\nname = x\n"));
    for p in [
        "a/BUILD",
        "BUILD.bazel",
        "x/y.bzl",
        "MODULE.bazel",
        "x.MODULE.bazel",
        ".bazelrc",
        "tools/ci.bazelrc",
        ".bazelversion",
        "MODULE.bazel.lock",
        "WORKSPACE",
    ] {
        assert!(is_index_file(p), "{p}");
    }
    for p in ["a/x.go", "sub/.bazelversion", "sub/MODULE.bazel.lock", "README"] {
        assert!(!is_index_file(p), "{p}");
    }
}

#[test]
fn seeding_copies_and_hard_links_bases() {
    let d = tmp("seed");
    let src = d.join("s1/index");
    write(&src, "MANIFEST", "{}");
    write(&src, "overlay.log", "x");
    write(&src, "base-1/targets.hot", "t");
    write(&src, "build-2/run", "r");
    write(&src, "tmp-3/x", "t");
    let dst = d.join("s2/index");
    let n = seed::copy_index(&src, &dst).unwrap();
    assert_eq!(n, 3);
    assert!(dst.join("MANIFEST").is_file() && dst.join("overlay.log").is_file());
    assert!(!dst.join("build-2").exists() && !dst.join("tmp-3").exists());
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(dst.join("base-1/targets.hot")).unwrap().nlink(), 2);
    assert_eq!(std::fs::metadata(dst.join("overlay.log")).unwrap().nlink(), 1, "mutable files are copied");
    // find_source: same git common dir only.
    let mut t0 = T0State::default();
    t0.git_common_dir = Some("/repo/.git".into());
    t0.save(&d.join("s1/t0/state.json")).unwrap();
    std::fs::create_dir_all(d.join("s3")).unwrap();
    assert_eq!(seed::find_source(&d.join("s3"), "/repo/.git"), Some(d.join("s1")));
    assert_eq!(seed::find_source(&d.join("s3"), "/other/.git"), None);
    t0.git_common_dir = None;
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn query_seq_is_strictly_increasing() {
    let s = SeqGen::default();
    let mut last = 0;
    for _ in 0..10_000 {
        let v = s.next();
        assert!(v > last);
        last = v;
    }
    assert!(last > 1_600_000_000_000_000, "micros since the epoch as a floor");
}

#[test]
fn lazy_window_coalesces() {
    let mut l = t1_delta::Lazy::default();
    let t = std::time::Instant::now();
    l.add("a".into(), t, Duration::from_millis(100));
    l.add("b".into(), t + Duration::from_millis(50), Duration::from_millis(100));
    l.add("a".into(), t + Duration::from_millis(60), Duration::from_millis(100));
    assert!(!l.due(t + Duration::from_millis(99)));
    assert!(l.due(t + Duration::from_millis(100)));
    assert_eq!(l.take(), vec!["a".to_string(), "b".to_string()]);
    assert!(l.deadline().is_none());
}

#[test]
fn attrs_hash_names_the_attribute_list() {
    assert_ne!(attrs_hash(), 0);
    assert_eq!(attrs_hash(), attrs_hash());
}
