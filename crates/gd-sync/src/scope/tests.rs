use super::*;

fn v(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|s| s.to_string()).collect()
}

/// `packages` fake: the owning package is the directory, except below `nopkg/` (no BUILD file anywhere).
fn pkg_of(path: &str) -> Option<String> {
    if path.starts_with("nopkg/") {
        return None;
    }
    Some(gd_core::paths::parent(path).unwrap_or_default().to_string())
}

#[test]
fn file_kinds() {
    let cases = [
        ("MODULE.bazel", FileKind::Config),
        ("MODULE.bazel.lock", FileKind::Config),
        ("deps/go.MODULE.bazel", FileKind::Config),
        ("REPO.bazel", FileKind::Config),
        ("WORKSPACE", FileKind::Config),
        ("WORKSPACE.bazel", FileKind::Config),
        ("WORKSPACE.bzlmod", FileKind::Config),
        (".bazelrc", FileKind::Config),
        ("tools/ci.bazelrc", FileKind::Config),
        (".bazelignore", FileKind::Config),
        (".bazelversion", FileKind::Config),
        (".bazeliskrc", FileKind::Config),
        ("projectview.bazelproject", FileKind::ProjectView),
        ("tools/defs.bzl", FileKind::Starlark),
        ("a/b/BUILD", FileKind::Build),
        ("a/b/BUILD.bazel", FileKind::Build),
        ("BUILD.bazel", FileKind::Build),
        ("a/b/", FileKind::Directory),
        ("a/BUILD.bazel.orig", FileKind::Source),
        ("a/b/Main.java", FileKind::Source),
        ("a/MODULE.bazel.txt", FileKind::Source),
        (".bazelbsp/config/aspect.bzl", FileKind::Ignored),
        ("sub/.bazelbsp/intellij/BUILD", FileKind::Ignored),
        ("bazel-out/k8/bin/x.jar", FileKind::Ignored),
        ("bazel-myws/BUILD", FileKind::Ignored),
        ("../outside/BUILD", FileKind::Ignored),
        ("", FileKind::Ignored),
        ("/", FileKind::Directory),
        ("/a/BUILD", FileKind::Build),
    ];
    for (p, want) in cases {
        assert_eq!(file_kind(p), want, "{p:?}");
    }
    assert!(FileKind::Config.needs_full() && FileKind::ProjectView.needs_full() && FileKind::Starlark.needs_full());
    assert!(!FileKind::Build.needs_full() && !FileKind::Source.needs_full() && !FileKind::Ignored.needs_full());
}

#[test]
fn classify_needs_full() {
    for p in ["MODULE.bazel", "x.MODULE.bazel", ".bazeliskrc", "WORKSPACE", ".bazelproject", "a/defs.bzl", "REPO.bazel"]
    {
        assert_eq!(classify(&v(&["a/BUILD", p]), &pkg_of), ChangeClass::NeedsFull, "{p}");
    }
}

#[test]
fn classify_patterns() {
    let c = classify(
        &v(&[
            "java/BUILD.bazel",
            "BUILD",
            "go/",
            "python/lib/x.py",
            "java/Lib.java",
            "./java/BUILD.bazel",
            "nopkg/a.txt",
        ]),
        &pkg_of,
    );
    assert_eq!(c, ChangeClass::Patterns(v(&["//:all", "//go/...", "//java:all", "//python/lib:all"])));
    // the root directory
    assert_eq!(classify(&v(&["./"]), &pkg_of), ChangeClass::Patterns(v(&["//..."])));
    // `packages` may answer in label form
    assert_eq!(classify(&v(&["a/b.txt"]), &|_| Some("//a/".to_string())), ChangeClass::Patterns(v(&["//a:all"])));
}

#[test]
fn classify_ignore() {
    assert_eq!(classify(&[], &pkg_of), ChangeClass::Ignore);
    assert_eq!(classify(&v(&[".bazelbsp/config/BUILD", "bazel-bin/x", "nopkg/y.py"]), &pkg_of), ChangeClass::Ignore);
}

fn pats(v: &[&str]) -> Vec<TargetPattern> {
    v.iter().map(|s| gd_label::patterns::parse_pattern(s).unwrap()).collect()
}

fn texts(shards: &[Vec<TargetPattern>]) -> Vec<Vec<String>> {
    shards
        .iter()
        .map(|s| s.iter().map(|p| if p.exclude { format!("-{}", p.text) } else { p.text.clone() }).collect())
        .collect()
}

#[test]
fn shard_groups_packages_and_repos() {
    let p = pats(&["//b:x", "//a:y", "//a:z", "@@r+//c:d", "//b:w", "-//b:w", "-//x/...", "//a:y"]);
    // the exact exclude removes //b:w; packages stay together; repositories never mix; excludes go to every shard
    assert_eq!(
        texts(&shard(&p, 2)),
        vec![
            vec!["//a:y", "//a:z", "-//b:w", "-//x/..."],
            vec!["//b:x", "-//b:w", "-//x/..."],
            vec!["@@r+//c:d", "-//b:w", "-//x/..."]
        ]
    );
    assert_eq!(
        texts(&shard(&p, 100)),
        vec![vec!["//a:y", "//a:z", "//b:x", "-//b:w", "-//x/..."], vec!["@@r+//c:d", "-//b:w", "-//x/..."]]
    );
    // a package larger than the goal still forms one batch
    assert_eq!(
        texts(&shard(&pats(&["//a:1", "//a:2", "//a:3", "//b:1"]), 2)),
        vec![vec!["//a:1", "//a:2", "//a:3"], vec!["//b:1"]]
    );
    // size 0 is clamped to 1
    assert_eq!(shard(&pats(&["//a:1", "//b:1"]), 0).len(), 2);
    // wildcard includes are patterns like any other
    assert_eq!(texts(&shard(&pats(&["//a/...", "//b:all"]), 10)), vec![vec!["//a/...", "//b:all"]]);
    // no includes → no shards
    assert!(shard(&pats(&["-//a/..."]), 10).is_empty());
    assert!(shard(&[], 10).is_empty());
}

#[test]
fn shard_splits_huge_packages() {
    let p: Vec<TargetPattern> = (0..(MAX_TARGET_SHARD_SIZE + 5))
        .map(|i| TargetPattern { exclude: false, text: format!("//big:t{i:05}") })
        .chain(std::iter::once(TargetPattern { exclude: false, text: "//a:x".into() }))
        .collect();
    let s = shard(&p, 50_000);
    let sizes: Vec<usize> = s.iter().map(Vec::len).collect();
    assert_eq!(sizes, vec![1, MAX_TARGET_SHARD_SIZE, 5]);
    assert_eq!(s[0][0].text, "//a:x");
}
