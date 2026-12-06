use super::*;
use crate::info::ArtifactLocation;

fn r() -> PathResolver {
    PathResolver {
        workspace_root: "/ws".into(),
        exec_root: "/ob/execroot/_main".into(),
        output_base: "/ob".into(),
        local_repos: BTreeMap::from([
            ("local_lib+".to_string(), "/ws/third_party/local_lib".to_string()),
            ("outside+".to_string(), "/elsewhere/outside".to_string()),
            ("rel+".to_string(), "vendor/rel".to_string()),
        ]),
    }
}

fn al(root: &str, rel: &str, is_source: bool, is_external: bool) -> ArtifactLocation {
    ArtifactLocation { relative_path: rel.into(), is_source, root_path: root.into(), is_external }
}

fn ext(repo: &str, abs: &str) -> Place {
    Place::External { repo: repo.into(), abs: abs.into() }
}

#[test]
fn resolve_table() {
    let cases: Vec<(ArtifactLocation, Place)> = vec![
        // main-repo source
        (al("", "java/Lib.java", true, false), Place::Workspace("java/Lib.java".into())),
        (al("", "./a/../b/c.py", true, false), Place::Workspace("b/c.py".into())),
        // external source (bzlmod layout)
        (
            al("external/rules_python++pip+pip_312_packaging", "site-packages/packaging/markers.py", true, true),
            ext("rules_python++pip+pip_312_packaging", "/ob/external/rules_python++pip+pip_312_packaging/site-packages/packaging/markers.py"),
        ),
        // external build file
        (al("external/rules_java+", "toolchains/BUILD", true, true), ext("rules_java+", "/ob/external/rules_java+/toolchains/BUILD")),
        // generated in the main repo
        (
            al("bazel-out/darwin_arm64-fastbuild/bin", "java/liblibrary.jar", false, false),
            Place::Output("/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/java/liblibrary.jar".into()),
        ),
        // generated in an external repo (jvm_import processed jar): still below the execution root
        (
            al("bazel-out/darwin_arm64-fastbuild/bin", "external/rules_jvm_external++maven+maven/v1/x.jar", false, true),
            Place::Output(
                "/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin/external/rules_jvm_external++maven+maven/v1/x.jar".into(),
            ),
        ),
        // local repositories: inside the workspace → workspace-relative; outside → absolute; relative path
        (al("external/local_lib+", "src/a.go", true, true), Place::Workspace("third_party/local_lib/src/a.go".into())),
        (al("../local_lib+", "src/b.go", true, true), Place::Workspace("third_party/local_lib/src/b.go".into())),
        (al("external/outside+", "x/y.py", true, true), Place::Absolute("/elsewhere/outside/x/y.py".into())),
        (al("external/rel+", "z.py", true, true), Place::Workspace("vendor/rel/z.py".into())),
        // absolute relative_path
        (al("", "/usr/lib/jvm/rt.jar", true, false), Place::Absolute("/usr/lib/jvm/rt.jar".into())),
        // Bazel 7 style: source of an external repo with the repo in relative_path
        (al("", "external/foo/bar.h", true, true), ext("foo", "/ob/external/foo/bar.h")),
        // sibling repository layout
        (al("../foo", "bar.h", true, true), ext("foo", "/ob/execroot/foo/bar.h")),
        // execroot-relative generated without root (`from_execroot`)
        (al("", "bazel-out/k8-opt/bin/a.srcjar", false, false), Place::Output("/ob/execroot/_main/bazel-out/k8-opt/bin/a.srcjar".into())),
        (al("", "external/x/gen.py", false, true), Place::Output("/ob/external/x/gen.py".into())),
    ];
    let r = r();
    for (a, want) in cases {
        assert_eq!(r.resolve(&a), want, "{a:?}");
    }
}

#[test]
fn abs_joins_workspace() {
    let r = r();
    assert_eq!(r.abs(&al("", "java/Lib.java", true, false)), "/ws/java/Lib.java");
    assert_eq!(r.abs(&al("external/r", "BUILD", true, true)), "/ob/external/r/BUILD");
    assert_eq!(Place::Workspace("a".into()).to_abs("/w/"), "/w/a");
    assert_eq!(Place::Workspace("a".into()).workspace_rel(), Some("a"));
    assert_eq!(Place::Output("/x".into()).workspace_rel(), None);
}

#[test]
fn exec_path_table() {
    let r = r();
    let cases = [
        (
            "external/rules_java++toolchains+remotejdk21_macos_aarch64",
            "/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64",
        ),
        ("/proc/self/cwd/external/jdk", "/ob/external/jdk"),
        ("/proc/self/cwd/bazel-out/k8/bin/x", "/ob/execroot/_main/bazel-out/k8/bin/x"),
        ("/proc/self/cwd", "/ob/execroot/_main"),
        ("/usr/lib/jvm/java-21", "/usr/lib/jvm/java-21"),
        ("bazel-out/k8/bin/py", "/ob/execroot/_main/bazel-out/k8/bin/py"),
        ("tools/python3", "/ob/execroot/_main/tools/python3"),
        ("../foo/bin", "/ob/execroot/foo/bin"),
        ("", "/ob/execroot/_main"),
        ("  external/a/  ", "/ob/external/a"),
    ];
    for (s, want) in cases {
        assert_eq!(r.exec_path(s), want, "{s:?}");
    }
}

#[test]
fn from_info_takes_local_repos_with_paths() {
    let info = gd_bazel_cli::BazelInfo {
        workspace: "/ws".into(),
        execution_root: "/ob/execroot/_main".into(),
        output_base: "/ob".into(),
        ..Default::default()
    };
    let mut m = gd_label::RepoMapping::main_only("/ws");
    m.canonical_to_path.insert("lib+".into(), "third_party/lib".into());
    m.canonical_to_path.insert("abs+".into(), "/abs/x".into());
    m.canonical_to_path.insert("maven+".into(), "/ob/external/maven+".into());
    m.local_repos.extend(["lib+".to_string(), "abs+".to_string(), "missing+".to_string(), String::new()]);
    let r = PathResolver::from_info(&info, &m);
    assert_eq!(r.exec_root, "/ob/execroot/_main");
    assert_eq!(
        r.local_repos,
        BTreeMap::from([
            ("abs+".to_string(), "/abs/x".to_string()),
            ("lib+".to_string(), "/ws/third_party/lib".to_string())
        ])
    );
}

#[test]
fn empty_resolver_never_panics() {
    let r = PathResolver::default();
    for (root, rel) in [("", ""), ("external/", ""), ("../", "x"), ("external", "y"), ("bazel-out", ""), ("/", "/")] {
        for src in [true, false] {
            let _ = r.resolve(&al(root, rel, src, !src));
            let _ = r.abs(&al(root, rel, src, src));
        }
        let _ = r.exec_path(root);
    }
}
