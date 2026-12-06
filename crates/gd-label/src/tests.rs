use super::glob::{self, GlobSpec};
use super::patterns::{self, TargetPattern};
use super::*;
use gd_core::{BazelVersion, DirEntry, MemVfs};

// ------------------------------------------------------------------------------------------------ helpers

/// Compact description of a parsed label for table tests.
fn describe(l: &Label) -> String {
    let repo = match &l.repo {
        None => "rel".to_string(),
        Some(Repo::Main) => "main".to_string(),
        Some(Repo::Apparent(a)) => format!("app:{a}"),
        Some(Repo::Canonical(c)) => format!("can:{c}"),
    };
    let pkg = match &l.package {
        PackageSpec::Exact(s) => format!("exact[{}]", s.join(",")),
        PackageSpec::Recursive(s) => format!("rec[{}]", s.join(",")),
    };
    let target = match &l.target {
        TargetSpec::Single(n) => format!("single:{n}"),
        TargetSpec::AllRules => "allrules".to_string(),
        TargetSpec::AllTargets => "alltargets".to_string(),
        TargetSpec::Implicit => "implicit".to_string(),
    };
    format!("{repo} {pkg} {target}")
}

/// A `Vfs` that answers "unknown" for everything at or below the given prefixes.
struct PartlyUnknown {
    inner: MemVfs,
    unknown: Vec<&'static str>,
}

impl PartlyUnknown {
    fn hidden(&self, p: &str) -> bool {
        let p = paths::normalize(p);
        self.unknown.iter().any(|u| paths::is_within(u, &p))
    }
}

impl Vfs for PartlyUnknown {
    fn read(&self, path: &str) -> Option<String> {
        if self.hidden(path) { None } else { self.inner.read(path) }
    }
    fn is_file(&self, path: &str) -> Option<bool> {
        if self.hidden(path) { None } else { self.inner.is_file(path) }
    }
    fn is_dir(&self, path: &str) -> Option<bool> {
        if self.hidden(path) { None } else { self.inner.is_dir(path) }
    }
    fn list_dir(&self, path: &str) -> Option<Vec<DirEntry>> {
        if self.hidden(path) { None } else { self.inner.list_dir(path) }
    }
}

/// Main workspace `/ws`, an external module repo under the output base `/ob`, a local_path_override repo inside
/// the workspace.
fn workspace() -> MemVfs {
    let mut v = MemVfs::new();
    for f in [
        "/ws/MODULE.bazel",
        "/ws/BUILD.bazel",
        "/ws/pkg/BUILD.bazel",
        "/ws/pkg/file.bzl",
        "/ws/pkg/data.txt",
        "/ws/pkg/subdir/nested.bzl",
        "/ws/pkg/sub/BUILD",
        "/ws/pkg/sub/x.txt",
        "/ws/both/BUILD",
        "/ws/both/BUILD.bazel",
        "/ws/nobuild/readme.md",
        "/ws/third_party/mylib/MODULE.bazel",
        "/ws/third_party/mylib/BUILD.bazel",
        "/ws/third_party/mylib/src/a.c",
        "/ob/external/rules_java+/REPO.bazel",
        "/ob/external/rules_java+/java/BUILD.bazel",
        "/ob/external/rules_java+/java/defs.bzl",
        "/ob/external/rules_java+/java/private/BUILD",
        "/ob/external/rules_java+/java/private/impl.bzl",
    ] {
        v.add(f, "");
    }
    v
}

fn mapping() -> RepoMapping {
    RepoMapping {
        mode: RepoMode::Bzlmod,
        apparent_to_canonical: BTreeMap::from([
            (String::new(), String::new()),
            ("ws".to_string(), String::new()),
            ("rules_java".to_string(), "rules_java+".to_string()),
            ("mylib".to_string(), "mylib+".to_string()),
        ]),
        canonical_to_path: BTreeMap::from([
            (String::new(), "/ws".to_string()),
            ("mylib+".to_string(), "/ws/third_party/mylib".to_string()),
        ]),
        local_repos: BTreeSet::from(["mylib+".to_string()]),
    }
}

fn target(build_file: &str, name: &str) -> Resolved {
    Resolved::Target { build_file: build_file.to_string(), name: name.to_string() }
}

fn file(p: &str) -> Resolved {
    Resolved::File(p.to_string())
}

fn is_unresolved(r: &Resolved) -> bool {
    matches!(r, Resolved::Unresolved(_))
}

// ------------------------------------------------------------------------------------------------ parse

#[test]
fn parse_table() {
    let ok: &[(&str, &str)] = &[
        ("//a/b:c", "main exact[a,b] single:c"),
        ("//a/b", "main exact[a,b] implicit"),
        ("//:c", "main exact[] single:c"),
        ("//...", "main rec[] allrules"),
        ("//a/...", "main rec[a] allrules"),
        ("//a/...:all", "main rec[a] allrules"),
        ("//a/...:*", "main rec[a] alltargets"),
        ("//a/...:all-targets", "main rec[a] alltargets"),
        ("//a:all", "main exact[a] allrules"),
        ("//a:*", "main exact[a] alltargets"),
        ("//a:...", "main exact[a] allrules"),
        ("//:all-targets", "main exact[] alltargets"),
        ("@@repo//...:all", "can:repo rec[] allrules"),
        ("@@rules_java+//...", "can:rules_java+ rec[] allrules"),
        ("@@rules_java+//java:x", "can:rules_java+ exact[java] single:x"),
        ("@@rules_go~0.50.1~go_sdk//:bin", "can:rules_go~0.50.1~go_sdk exact[] single:bin"),
        ("@@@x//a", "can:x exact[a] implicit"),
        ("@@//a:b", "main exact[a] single:b"),
        ("@//a:b", "main exact[a] single:b"),
        ("@foo//a:b", "app:foo exact[a] single:b"),
        ("@foo//:b", "app:foo exact[] single:b"),
        ("@foo//a", "app:foo exact[a] implicit"),
        ("@foo//...:*", "app:foo rec[] alltargets"),
        (":foo", "rel exact[] single:foo"),
        ("foo", "rel exact[foo] implicit"),
        ("foo.cc", "rel exact[foo.cc] implicit"),
        ("sub/x.txt", "rel exact[sub,x.txt] implicit"),
        ("sub:x", "rel exact[sub] single:x"),
        ("...", "rel rec[] allrules"),
        ("sub/...", "rel rec[sub] allrules"),
        // HG quirk: no `//` → relative, the repo is dropped.
        ("@foo", "rel exact[foo] implicit"),
        // HG quirk: text before `//` is a repo even without `@`.
        ("foo//bar", "app:foo exact[bar] implicit"),
        // HG quirk: an implicit target named `all` is the wildcard.
        ("//pkg/all", "main exact[pkg,all] allrules"),
        ("  //a:b  ", "main exact[a] single:b"),
        ("\t//a:b\n", "main exact[a] single:b"),
        ("//a//b:c", "main exact[a,b] single:c"),
        ("//a:b/c.txt", "main exact[a] single:b/c.txt"),
        ("//a:b:c", "main exact[a] single:b:c"),
        ("//a b:c", "main exact[a b] single:c"),
        ("//a/b/c:d.e-f_g", "main exact[a,b,c] single:d.e-f_g"),
        ("//a:b+c", "main exact[a] single:b+c"),
    ];
    for (input, expected) in ok {
        let l = parse(input).unwrap_or_else(|e| panic!("{input:?}: {e}"));
        assert_eq!(&describe(&l), expected, "input {input:?}");
        assert_eq!(input.parse::<Label>().as_ref(), Ok(&l));
    }
    let err: &[(&str, LabelError)] = &[
        ("", LabelError::Empty),
        ("   ", LabelError::Empty),
        ("//a:b c", LabelError::SpaceInTarget),
        ("b c", LabelError::SpaceInTarget),
        ("//a/...:b", LabelError::WildcardWithTarget),
        ("...:x", LabelError::WildcardWithTarget),
    ];
    for (input, expected) in err {
        assert_eq!(parse(input).as_ref(), Err(expected), "input {input:?}");
    }
    assert!(matches!(parse("//a:"), Err(LabelError::Invalid(_))));
    assert!(matches!(parse("//a:x[synthetic]"), Err(LabelError::Invalid(_))));
    assert!(matches!(parse("@"), Err(LabelError::Invalid(_))));
    assert!(matches!(parse(" @@ "), Err(LabelError::Invalid(_))));
    assert!(ok.len() + err.len() + 2 >= 40);
}

#[test]
fn label_accessors() {
    let l = parse("//a/b").unwrap();
    assert_eq!(l.target_name(), Some("b"));
    assert_eq!(l.package_path(), "a/b");
    assert!(!l.is_relative() && !l.is_wildcard());
    assert_eq!(parse(":x").unwrap().target_name(), Some("x"));
    assert!(parse(":x").unwrap().is_relative());
    assert_eq!(parse("//a/...").unwrap().target_name(), None);
    assert_eq!(parse("//a/...").unwrap().package_path(), "a");
    assert!(parse("//a/...").unwrap().is_wildcard());
    assert_eq!(parse("//a:all").unwrap().target_name(), None);
    assert_eq!(parse("//:x").unwrap().package_path(), "");
    assert_eq!(parse("@r//").unwrap().target_name(), None);
}

#[test]
fn display_round_trips() {
    for s in
        ["//a/b:c", "//a/b", "//...:all", "//a/...:all", "//a:*", "@foo//a:b", "@@rules_java+//java:x", ":foo", "sub:x"]
    {
        assert_eq!(parse(s).unwrap().to_string(), s);
    }
    assert_eq!(parse("@@//a:b").unwrap().to_string(), "//a:b");
    assert_eq!(parse("//...").unwrap().to_string(), "//...:all", "HG toString of a recursive pattern");
    assert_eq!(parse("//a/...:all-targets").unwrap().to_string(), "//a/...:*");
}

#[test]
fn display_short_table() {
    let m = mapping();
    let cases = [
        ("@@rules_java+//java:x", "@rules_java//java:x"),
        ("@@rules_java+//java:java", "@rules_java//java"),
        ("@@//a/b:b", "//a/b"),
        ("//a/b:c", "//a/b:c"),
        ("//a/b", "//a/b"),
        ("//:foo", "//:foo"),
        ("@@unknown+//x:y", "@@unknown+//x:y"),
        ("@foo//a", "@foo//a"),
        ("//a/...", "//a/...:all"),
        (":foo", ":foo"),
        ("sub/x.txt", "sub/x.txt"),
    ];
    for (input, expected) in cases {
        assert_eq!(parse(input).unwrap().display_short(&m), expected, "input {input:?}");
    }
    // WORKSPACE mode / no mapping: canonical names stay canonical.
    assert_eq!(
        parse("@@rules_java+//java:x").unwrap().display_short(&RepoMapping::main_only("/ws")),
        "@@rules_java+//java:x"
    );
}

#[test]
fn canonical_string_table() {
    let m = mapping();
    let cases: &[(&str, &str, Option<&str>)] = &[
        ("//a:b", "", Some("@@//a:b")),
        ("//a:b", "rules_x+", Some("@@rules_x+//a:b")),
        ("//a/b", "", Some("@@//a/b:b")),
        ("@rules_java//java", "", Some("@@rules_java+//java:java")),
        ("@ws//a:b", "rules_x+", Some("@@//a:b")),
        ("@@c//x:*", "", Some("@@c//x:*")),
        ("//a/...", "", Some("@@//a/...:all")),
        ("@unknown//x", "", None),
        (":foo", "", None),
        ("//", "", None),
    ];
    for (input, from, expected) in cases {
        assert_eq!(
            parse(input).unwrap().to_canonical_string(&m, from).as_deref(),
            *expected,
            "{input:?} from {from:?}"
        );
    }
    let mut ws = RepoMapping::main_only("/ws");
    ws.mode = RepoMode::Workspace;
    assert_eq!(parse("@unknown//x").unwrap().to_canonical_string(&ws, "").as_deref(), Some("@@unknown//x:x"));
}

#[test]
fn target_name_validation() {
    for ok in ["foo", "a/b.c", "x-y_z", "a+b", "a@b", "A!%^\"#$&'()*+,;<=>?[]{}|~", "0"] {
        assert!(validate_target_name(ok), "{ok:?}");
    }
    for bad in ["", "a b", "a\tb", "é", "a\\b", "a:b", "a`b"] {
        assert!(!validate_target_name(bad), "{bad:?}");
    }
}

// ------------------------------------------------------------------------------------------------ repo mapping

#[test]
fn repo_mapping_basics() {
    let m = RepoMapping::main_only("/ws/");
    assert_eq!(m.canonical_to_path.get(""), Some(&"/ws".to_string()));
    assert_eq!(m.mode, RepoMode::Unknown);
    assert_eq!(m.canonical_of(""), Some(""));
    assert_eq!(m.apparent_of(""), Some(""));
    assert_eq!(m.repo_path("", None).as_deref(), Some("/ws"));
    assert_eq!(m.repo_path("x", None), None);
    assert_eq!(m.repo_path("x", Some("/ob/")).as_deref(), Some("/ob/external/x"));

    let m = mapping();
    assert_eq!(m.canonical_of("rules_java"), Some("rules_java+"));
    assert_eq!(m.canonical_of("ws"), Some(""));
    assert_eq!(m.canonical_of("nope"), None);
    assert_eq!(m.apparent_of("rules_java+"), Some("rules_java"));
    assert_eq!(m.apparent_of(""), Some(""), "shortest apparent name wins");
    assert_eq!(m.apparent_of("nope"), None);
    assert_eq!(m.repo_path("mylib+", Some("/ob")).as_deref(), Some("/ws/third_party/mylib"));
    assert_eq!(m.repo_path("rules_java+", Some("/ob")).as_deref(), Some("/ob/external/rules_java+"));
    assert_eq!(m.repo_of_path("/ws/third_party/mylib/src/a.c"), Some("mylib+"), "deepest repo wins");
    assert_eq!(m.repo_of_path("/ws/pkg"), Some(""));
    assert_eq!(m.repo_of_path("/elsewhere"), None);
    assert_eq!(m.repo_at("/ws", None).as_deref(), Some(""));
    assert_eq!(m.repo_at("/ob/external/rules_java+", Some("/ob")).as_deref(), Some("rules_java+"));
    assert_eq!(m.repo_at("/ob/external/a/b", Some("/ob")), None);

    let mut two = mapping();
    two.apparent_to_canonical.insert("bb".to_string(), "x+".to_string());
    two.apparent_to_canonical.insert("a".to_string(), "x+".to_string());
    assert_eq!(two.apparent_of("x+"), Some("a"));

    let json = serde_json::to_string(&m).unwrap();
    assert_eq!(serde_json::from_str::<RepoMapping>(&json).unwrap(), m);
}

#[test]
fn repo_root_and_package_discovery() {
    let v = workspace();
    assert_eq!(find_repo_root(&v, "/ws/pkg/file.bzl").as_deref(), Some("/ws"));
    assert_eq!(find_repo_root(&v, "/ws").as_deref(), Some("/ws"));
    assert_eq!(find_repo_root(&v, "/ws/third_party/mylib/src/a.c").as_deref(), Some("/ws/third_party/mylib"));
    assert_eq!(
        find_repo_root(&v, "/ob/external/rules_java+/java/defs.bzl").as_deref(),
        Some("/ob/external/rules_java+")
    );
    assert_eq!(find_repo_root(&v, "/elsewhere/x"), None);

    let p = find_package(&v, "/ws/pkg/subdir/nested.bzl").unwrap();
    assert_eq!(
        p,
        PackageInfo { repo_root: "/ws".into(), package: "pkg".into(), build_file: "/ws/pkg/BUILD.bazel".into() }
    );
    assert_eq!(find_package(&v, "/ws/pkg/sub").unwrap().package, "pkg/sub");
    assert_eq!(find_package(&v, "/ws/nobuild/readme.md").unwrap().package, "");
    let lib = find_package(&v, "/ws/third_party/mylib/src/a.c").unwrap();
    assert_eq!((lib.repo_root.as_str(), lib.package.as_str()), ("/ws/third_party/mylib", ""));
    // The search stops at the repository root: no BUILD file inside the repo → none.
    let mut bare = workspace();
    bare.add("/ws/ext/MODULE.bazel", "");
    bare.add("/ws/ext/src/x.c", "");
    assert_eq!(find_package(&bare, "/ws/ext/src/x.c"), None);

    assert_eq!(build_file_in(&v, "/ws/both").as_deref(), Some("/ws/both/BUILD.bazel"), "BUILD.bazel wins");
    assert_eq!(build_file_in(&v, "/ws/pkg/sub").as_deref(), Some("/ws/pkg/sub/BUILD"));
    assert_eq!(build_file_in(&v, "/ws/nobuild"), None);

    let unknown = PartlyUnknown { inner: workspace(), unknown: vec!["/ws/pkg/sub"] };
    assert_eq!(find_repo_root(&unknown, "/ws/pkg/sub/x.txt"), None);
    assert_eq!(find_package(&unknown, "/ws/pkg/sub/x.txt"), None);
    assert_eq!(build_file_in(&unknown, "/ws/pkg/sub"), None);
}

// ------------------------------------------------------------------------------------------------ resolution

/// All cases of HG `ResolveFileTargetToVirtualFileTest` (same workspace layout, `resolve_file` = HG
/// `resolveFileTargetToVirtualFile`), plus the same inputs through `resolve(.., only_files = true)` (load()).
#[test]
fn hg_resolve_file_target_to_virtual_file() {
    let base = || {
        MemVfs::new()
            .with("/p/MODULE.bazel", "module(name = \"test\")")
            .with("/p/pkg/BUILD.bazel", "java_library(name = \"target\")")
            .with("/p/pkg/file.bzl", "")
            .with("/p/pkg/subdir/nested.bzl", "")
    };
    let v = base();
    let m = RepoMapping::main_only("/p");
    let r = Resolver { vfs: &v, mapping: &m, output_base: None };
    let build = "/p/pkg/BUILD.bazel";
    let cases: &[(&str, Option<&str>)] = &[
        ("//pkg:file.bzl", Some("/p/pkg/file.bzl")), // testSingleTargetFileReturnsFile
        ("//pkg:subdir", None),                      // testDirectoryTargetReturnsNull
        ("//pkg:nonexistent", None),                 // testNonExistentFileReturnsNull
        ("//pkg:subdir/nested.bzl", Some("/p/pkg/subdir/nested.bzl")), // testNestedPathInSingleTargetReturnsFile
        ("//pkg/file.bzl", None),                    // testAmbiguousEmptyTargetForFilePathReturnsNull
        (":file.bzl", Some("/p/pkg/file.bzl")),      // testRelativeSingleTargetFileReturnsFile
        (":subdir", None),                           // testRelativeDirectoryTargetReturnsNull
        ("subdir", None),                            // testRelativeAmbiguousEmptyTargetForDirectoryReturnsNull
        ("subdir/nested.bzl", Some("/p/pkg/subdir/nested.bzl")), // testRelativeAmbiguousEmptyTargetReturnsFile
        ("//...", None),                             // testAllTargetsLabelReturnNull
        ("//pkg:target", None),                      // testRuleTargetWithNoFileReturnsNull
    ];
    for (label, expected) in cases {
        for got in [r.resolve_file(label, build), r.resolve(label, build, true)] {
            match expected {
                Some(p) => assert_eq!(got, file(p), "{label}"),
                None => assert!(is_unresolved(&got), "{label}: {got:?}"),
            }
        }
    }
    // testRuleTargetWithCollidingFileReturnsFile
    let v = base().with("/p/pkg/target", "");
    let r = Resolver { vfs: &v, mapping: &m, output_base: None };
    assert_eq!(r.resolve_file("//pkg:target", build), file("/p/pkg/target"));
    assert_eq!(r.resolve("//pkg:target", build, true), file("/p/pkg/target"));
}

#[test]
fn resolve_main_repo_branches() {
    let v = workspace();
    let m = mapping();
    let r = Resolver { vfs: &v, mapping: &m, output_base: Some("/ob") };
    let build = "/ws/pkg/BUILD.bazel";
    let sub_build = "/ws/pkg/sub/BUILD";
    let cases: Vec<(&str, Resolved)> = vec![
        ("//pkg:lib", target(build, "lib")),
        ("//pkg", target(build, "pkg")),
        ("@@//pkg:lib", target(build, "lib")),
        ("@ws//pkg:lib", target(build, "lib")),
        ("//pkg:data.txt", file("/ws/pkg/data.txt")),
        ("//pkg:subdir/nested.bzl", file("/ws/pkg/subdir/nested.bzl")),
        ("//pkg/...", Resolved::Package { build_file: build.into() }),
        ("//pkg:all", Resolved::Package { build_file: build.into() }),
        ("//pkg:*", Resolved::Package { build_file: build.into() }),
        ("//...", Resolved::Package { build_file: "/ws/BUILD.bazel".into() }),
        ("//:x", target("/ws/BUILD.bazel", "x")),
        ("//pkg/sub:x.txt", file("/ws/pkg/sub/x.txt")),
        // relative forms
        (":lib", target(build, "lib")),
        (":data.txt", file("/ws/pkg/data.txt")),
        ("data.txt", file("/ws/pkg/data.txt")),
        ("subdir/nested.bzl", file("/ws/pkg/subdir/nested.bzl")),
        ("sub:x", target(sub_build, "x")),
        ("sub:x.txt", file("/ws/pkg/sub/x.txt")),
        ("sub", target(sub_build, "sub")),
        ("../pkg/data.txt", file("/ws/pkg/data.txt")),
        // extension: Bazel reads `"lib"` as `":lib"`
        ("lib", target(build, "lib")),
    ];
    for (label, expected) in cases {
        assert_eq!(r.resolve(label, build, false), expected, "{label}");
    }
    for label in ["//nobuild:x", "//missing:x", "//", "//a:b c", "subdir", "a/b", "@unknown//x:y", "x.txt:y"] {
        let got = r.resolve(label, build, false);
        assert!(is_unresolved(&got), "{label}: {got:?}");
    }
    // Relative labels from a file in a sub-directory resolve against the containing package.
    assert_eq!(r.resolve(":data.txt", "/ws/pkg/subdir/nested.bzl", false), file("/ws/pkg/data.txt"));
    // No containing file: the main repository comes from the mapping.
    assert_eq!(r.resolve("//pkg:data.txt", "", false), file("/ws/pkg/data.txt"));
    assert!(is_unresolved(&r.resolve(":x", "", false)));
}

#[test]
fn resolve_only_files() {
    let v = workspace();
    let m = mapping();
    let r = Resolver { vfs: &v, mapping: &m, output_base: Some("/ob") };
    let build = "/ws/pkg/BUILD.bazel";
    assert_eq!(r.resolve("//pkg:file.bzl", build, true), file("/ws/pkg/file.bzl"));
    assert_eq!(r.resolve(":file.bzl", build, true), file("/ws/pkg/file.bzl"));
    for label in ["//pkg:lib", "//pkg/...", "//pkg:all", "lib", "sub"] {
        let got = r.resolve(label, build, true);
        assert!(is_unresolved(&got), "{label}: {got:?}");
    }
}

#[test]
fn resolve_external_repos() {
    let v = workspace();
    let m = mapping();
    let r = Resolver { vfs: &v, mapping: &m, output_base: Some("/ob") };
    let build = "/ws/pkg/BUILD.bazel";
    let java_build = "/ob/external/rules_java+/java/BUILD.bazel";
    assert_eq!(r.resolve("@rules_java//java:defs.bzl", build, true), file("/ob/external/rules_java+/java/defs.bzl"));
    assert_eq!(r.resolve("@@rules_java+//java:defs.bzl", build, true), file("/ob/external/rules_java+/java/defs.bzl"));
    assert_eq!(r.resolve("@rules_java//java:java_library", build, false), target(java_build, "java_library"));
    assert_eq!(r.resolve("@rules_java//java", build, false), target(java_build, "java"));
    // `//x` written inside an external repository stays in that repository.
    assert_eq!(
        r.resolve("//java/private:impl.bzl", "/ob/external/rules_java+/java/defs.bzl", true),
        file("/ob/external/rules_java+/java/private/impl.bzl")
    );
    // Relative labels resolve against the containing package (java/private has no defs.bzl).
    assert!(is_unresolved(&r.resolve(":defs.bzl", "/ob/external/rules_java+/java/private/impl.bzl", true)));
    assert_eq!(
        r.resolve(":impl.bzl", "/ob/external/rules_java+/java/private/BUILD", true),
        file("/ob/external/rules_java+/java/private/impl.bzl")
    );
    // An apparent name of the main module goes to the main repository even from an external file.
    assert_eq!(
        r.resolve("@ws//pkg:data.txt", "/ob/external/rules_java+/java/defs.bzl", false),
        file("/ws/pkg/data.txt")
    );
    // local_path_override: canonical_to_path wins over the output base.
    assert_eq!(r.resolve("@mylib//:lib", build, false), target("/ws/third_party/mylib/BUILD.bazel", "lib"));
    assert!(is_unresolved(&r.resolve("@unknown//x:y", build, false)));
    // Without an output base only mapped repositories resolve; the others are unknown, not unresolved.
    let no_ob = Resolver { vfs: &v, mapping: &m, output_base: None };
    assert_eq!(no_ob.resolve("@rules_java//java:defs.bzl", build, true), Resolved::Unknown);
    assert_eq!(no_ob.resolve_file("@@rules_java+//java:defs.bzl", build), Resolved::Unknown);
    assert_eq!(no_ob.resolve("@mylib//:lib", build, false), target("/ws/third_party/mylib/BUILD.bazel", "lib"));
    assert!(is_unresolved(&no_ob.resolve("@unknown//x:y", build, false)), "bzlmod mapping is complete");
    // Before the repository mapping is known, apparent names are unknown.
    let early = RepoMapping::main_only("/ws");
    let r0 = Resolver { vfs: &v, mapping: &early, output_base: None };
    assert_eq!(r0.resolve("@rules_java//java:defs.bzl", build, true), Resolved::Unknown);
    assert_eq!(r0.resolve("//pkg:data.txt", build, true), file("/ws/pkg/data.txt"));
    // Explicit `@//` / `@@//` always means the main repository, also inside an external repository.
    let ext = "/ob/external/rules_java+/java/defs.bzl";
    assert_eq!(r.resolve("@//pkg:data.txt", ext, false), file("/ws/pkg/data.txt"));
    assert_eq!(r.resolve("@@//pkg:data.txt", ext, true), file("/ws/pkg/data.txt"));
    assert_eq!(r.resolve_file("@//pkg:data.txt", ext), file("/ws/pkg/data.txt"));
    assert!(is_unresolved(&r.resolve("//pkg:data.txt", ext, false)), "`//` stays in rules_java+");
    // Up-level references are not target names.
    assert!(is_unresolved(&r.resolve("//pkg:../BUILD.bazel", build, true)));
    assert!(is_unresolved(&r.resolve(":sub/../data.txt", build, false)));
    assert!(is_unresolved(&r.resolve_file("//pkg:./data.txt", build)));
    // WORKSPACE mode: apparent names are canonical.
    let mut ws_mode = RepoMapping::main_only("/ws");
    ws_mode.mode = RepoMode::Workspace;
    let r = Resolver { vfs: &v, mapping: &ws_mode, output_base: Some("/ob") };
    assert_eq!(r.resolve("@rules_java+//java:defs.bzl", build, true), file("/ob/external/rules_java+/java/defs.bzl"));
}

#[test]
fn resolve_unknown_vfs_answers() {
    let m = mapping();
    let build = "/ws/pkg/BUILD.bazel";
    let check = |unknown: Vec<&'static str>, label: &str, containing: &str, only_files: bool| {
        let v = PartlyUnknown { inner: workspace(), unknown };
        let r = Resolver { vfs: &v, mapping: &m, output_base: Some("/ob") };
        r.resolve(label, containing, only_files)
    };
    // External repository not cached by the plugin.
    assert_eq!(check(vec!["/ob"], "@rules_java//java:defs.bzl", build, true), Resolved::Unknown);
    assert_eq!(check(vec!["/ob"], "@rules_java//java:java_library", build, false), Resolved::Unknown);
    // Sub-package unknown.
    assert_eq!(check(vec!["/ws/pkg/sub"], "sub:x", build, false), Resolved::Unknown);
    assert_eq!(check(vec!["/ws/pkg/sub"], "//pkg/sub:x", build, false), Resolved::Unknown);
    // Containing package unknown.
    assert_eq!(check(vec!["/ws/pkg"], ":x", build, false), Resolved::Unknown);
    // Repository root of the containing file unknown.
    assert_eq!(check(vec!["/ws"], "//pkg:x", "/ws/pkg/BUILD.bazel", false), Resolved::Unknown);
    // The target file itself unknown: a target is not a negative claim, a load() is.
    assert_eq!(check(vec!["/ws/pkg/data.txt"], "//pkg:data.txt", build, false), target(build, "data.txt"));
    assert_eq!(check(vec!["/ws/pkg/data.txt"], "//pkg:data.txt", build, true), Resolved::Unknown);
    assert_eq!(check(vec!["/ws/pkg/data.txt"], "data.txt", build, false), Resolved::Unknown);
    // Unknowns elsewhere do not matter.
    assert_eq!(check(vec!["/ob"], "//pkg:data.txt", build, true), file("/ws/pkg/data.txt"));
    let v = PartlyUnknown { inner: workspace(), unknown: vec!["/ws/pkg/sub"] };
    let r = Resolver { vfs: &v, mapping: &m, output_base: None };
    assert_eq!(r.resolve_file("sub:x.txt", build), Resolved::Unknown);
}

#[test]
fn labels_for_files_and_targets() {
    let v = workspace();
    let m = mapping();
    let r = Resolver { vfs: &v, mapping: &m, output_base: Some("/ob") };
    let cases: &[(&str, Option<&str>)] = &[
        ("/ws/pkg/file.bzl", Some("@@//pkg:file.bzl")),
        ("/ws/pkg/subdir/nested.bzl", Some("@@//pkg:subdir/nested.bzl")),
        ("/ws/pkg/sub/x.txt", Some("@@//pkg/sub:x.txt")),
        ("/ws/nobuild/readme.md", Some("@@//:nobuild/readme.md")),
        ("/ws/third_party/mylib/src/a.c", Some("@@mylib+//:src/a.c")),
        ("/ob/external/rules_java+/java/defs.bzl", Some("@@rules_java+//java:defs.bzl")),
        ("/ob/external/rules_java+/java/private/impl.bzl", Some("@@rules_java+//java/private:impl.bzl")),
        ("/elsewhere/x", None),
    ];
    for (path, expected) in cases {
        assert_eq!(r.label_for_file(path).as_deref(), *expected, "{path}");
    }
    let short = parse(&r.label_for_file("/ob/external/rules_java+/java/defs.bzl").unwrap()).unwrap().display_short(&m);
    assert_eq!(short, "@rules_java//java:defs.bzl");
    let short = parse(&r.label_for_file("/ws/pkg/file.bzl").unwrap()).unwrap().display_short(&m);
    assert_eq!(short, "//pkg:file.bzl");

    assert_eq!(r.label_for_target("/ws/pkg/BUILD.bazel", "lib").as_deref(), Some("@@//pkg:lib"));
    assert_eq!(r.label_for_target("/ws/BUILD.bazel", "x").as_deref(), Some("@@//:x"));
    assert_eq!(
        r.label_for_target("/ob/external/rules_java+/java/BUILD.bazel", "java_library").as_deref(),
        Some("@@rules_java+//java:java_library")
    );
    // External repository unknown to the mapping and no output base: no canonical name.
    let no_ob = Resolver { vfs: &v, mapping: &m, output_base: None };
    assert_eq!(no_ob.label_for_file("/ob/external/rules_java+/java/defs.bzl"), None);
    let unknown = PartlyUnknown { inner: workspace(), unknown: vec!["/ws/pkg"] };
    let r = Resolver { vfs: &unknown, mapping: &m, output_base: None };
    assert_eq!(r.label_for_file("/ws/pkg/file.bzl"), None);
}

// ------------------------------------------------------------------------------------------------ glob

#[test]
fn glob_part_matches_hg() {
    // HG StarlarkGlobMatchingTest
    assert!(glob::part_matches("*", "foo"));
    assert!(glob::part_matches("*", "foo.bar"));
    assert!(!glob::part_matches("*", ""));
    assert!(glob::part_matches("f?o", "foo"));
    assert!(glob::part_matches("?oo", "foo"));
    assert!(!glob::part_matches("f?o", "fo"));
    assert!(!glob::part_matches("f?o", "fxxo"));
    assert!(glob::part_matches("*.java", "Foo.java"));
    assert!(!glob::part_matches("*.java", "Foo.kt"));
    assert!(glob::part_matches("Foo*", "Foo"));
    assert!(glob::part_matches("Foo*", "FooBar"));
    assert!(!glob::part_matches("Foo*", "BarFoo"));
    assert!(glob::part_matches("**", "anything"));
    assert!(!glob::part_matches("**", ""));
    // extra
    assert!(glob::part_matches("a*b*c", "aXXbYc"));
    assert!(!glob::part_matches("a*b*c", "aXXbYcd"));
    assert!(glob::part_matches("*", ".hidden"));
    assert!(!glob::part_matches("*.txt", ".x.txt"));
    assert!(glob::part_matches(".*", ".x"));
    assert!(glob::part_matches("a.b", "a.b"));
    assert!(!glob::part_matches("a.b", "aXb"), "'.' is literal");
    assert!(glob::part_matches("ü?", "üß"));
}

#[test]
fn glob_matches_paths() {
    let cases: &[(&str, &str, bool)] = &[
        ("*.java", "A.java", true),
        ("*.java", "a/A.java", false),
        ("**/*.java", "a/b/A.java", true),
        ("**/*.java", "A.java", true),
        ("**", "a/b/c", true),
        ("a/**", "a", true),
        ("a/**", "a/b/c", true),
        ("a/**/b", "a/b", true),
        ("a/**/b", "a/x/y/b", true),
        ("a/**/b", "a/x/y/c", false),
        ("?.txt", "ab.txt", false),
        ("a", "a/b", false),
        ("a/*/c", "a/b/c", true),
        ("a/*/c", "a/c", false),
        ("[ab]", "a", false),
        ("a/**b", "a/xb", false),
        ("../x", "x", false),
        ("", "x", false),
        ("x", "", false),
    ];
    for (pattern, path, expected) in cases {
        assert_eq!(glob::matches(pattern, path), *expected, "{pattern} vs {path}");
    }
    let (deep_pattern, deep_path) = ("**/".repeat(30), "d/".repeat(40));
    assert!(glob::matches(deep_pattern.trim_end_matches('/'), deep_path.trim_end_matches('/')));
}

#[test]
fn glob_validate_pattern() {
    assert_eq!(glob::validate_pattern("*.java"), None);
    assert_eq!(glob::validate_pattern("**/x"), None);
    let msg = |p: &str| glob::validate_pattern(p).unwrap();
    assert_eq!(msg(""), "Invalid glob pattern: pattern cannot be empty");
    assert_eq!(msg("/a"), "Invalid glob pattern: pattern cannot be absolute");
    assert_eq!(msg("a[b]"), "Invalid glob pattern: illegal character '['");
    assert_eq!(msg("a//b"), "Invalid glob pattern: empty segment not permitted");
    assert_eq!(msg("a/../b"), "Invalid glob pattern: segment '..' not permitted");
    assert_eq!(msg("a**"), "Invalid glob pattern: recursive wildcard must be its own segment");
}

fn spec(include: &[&str], exclude: &[&str]) -> GlobSpec {
    GlobSpec {
        include: include.iter().map(|s| s.to_string()).collect(),
        exclude: exclude.iter().map(|s| s.to_string()).collect(),
        exclude_directories: true,
        allow_empty: None,
    }
}

fn mem(files: &[&str]) -> MemVfs {
    let mut v = MemVfs::new();
    for f in files {
        v.add(&format!("/b/{f}"), "");
    }
    v
}

/// HG StarlarkGlobGlobbingTest, over `MemVfs`.
#[test]
fn glob_expand_hg_cases() {
    let v = mem(&["include1.java", "include2.java", "other.kt"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["*.java"], &[])), ["include1.java", "include2.java"]);

    let v = mem(&["include.java", "exclude.java"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["*.java"], &["exclude.java"])), ["include.java"]);

    let v = mem(&["include.kt", "exclude.java"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["*"], &["*.java"])), ["include.kt"]);

    let v = mem(&["root.kt", "dir1/file1.kt", "dir2/subdir/file2.kt"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["**/*.kt"], &[])), ["dir1/file1.kt", "dir2/subdir/file2.kt", "root.kt"]);

    let mut v = mem(&["file.kt"]);
    v.add_dir("/b/subdir");
    assert_eq!(glob::expand(&v, "/b", &spec(&["**"], &[])), ["file.kt"]);
    let mut with_dirs = spec(&["**"], &[]);
    with_dirs.exclude_directories = false;
    assert_eq!(glob::expand(&v, "/b", &with_dirs), ["file.kt", "subdir"]);

    let v = mem(&["file1.kt", "subdir/file2.kt"]);
    assert!(glob::expand(&v, "/b", &spec(&[], &[])).is_empty());

    let v = mem(&["x/y.kt", "x/dir/y.kt", "x/dir/sub/y.kt", "other.kt"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["x/**/y.kt"], &[])), ["x/dir/sub/y.kt", "x/dir/y.kt", "x/y.kt"]);

    let v = mem(&["dir/include1.kt", "dir/sub/include2.kt", "dir/exclude/file2.kt", "dir/exclude/sub/file2.kt"]);
    assert_eq!(
        glob::expand(&v, "/b", &spec(&["**/*.kt"], &["dir/exclude/**"])),
        ["dir/include1.kt", "dir/sub/include2.kt"]
    );
}

#[test]
fn glob_stops_at_sub_packages() {
    let v = mem(&["BUILD", "a.kt", "lib/b.kt", "sub/BUILD.bazel", "sub/c.kt", "sub/deep/d.kt"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["**/*.kt"], &[])), ["a.kt", "lib/b.kt"]);
    assert!(glob::expand(&v, "/b", &spec(&["sub/c.kt"], &[])).is_empty(), "literal path into a sub-package");
    assert_eq!(glob::expand(&v, "/b", &spec(&["lib/b.kt"], &[])), ["lib/b.kt"]);
    let mut dirs = spec(&["*"], &[]);
    dirs.exclude_directories = false;
    assert_eq!(glob::expand(&v, "/b", &dirs), ["BUILD", "a.kt", "lib"], "sub-package directories are not results");
    // Hidden files need an explicit dot, except for `*`.
    let v = mem(&[".a.txt", "b.txt"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["*.txt"], &[])), ["b.txt"]);
    assert_eq!(glob::expand(&v, "/b", &spec(&["*"], &[])), [".a.txt", "b.txt"]);
    // Invalid patterns are ignored; a missing base matches nothing.
    assert_eq!(glob::expand(&v, "/b", &spec(&["../x", "[ab]", "b.txt"], &[])), ["b.txt"]);
    assert!(glob::expand(&v, "/missing", &spec(&["*"], &[])).is_empty());
    assert_eq!(glob::try_expand(&v, "/missing", &spec(&["*"], &[])), Some(vec![]));
}

#[test]
fn glob_unknown_answers() {
    let v = PartlyUnknown { inner: mem(&["a.kt", "lib/b.kt", "lib/c.kt"]), unknown: vec!["/b/lib"] };
    assert_eq!(glob::try_expand(&v, "/b", &spec(&["*.kt"], &[])), Some(vec!["a.kt".to_string()]));
    assert_eq!(glob::try_expand(&v, "/b", &spec(&["**/*.kt"], &[])), None);
    assert_eq!(glob::expand(&v, "/b", &spec(&["**/*.kt"], &[])), ["a.kt"], "best effort");
    assert_eq!(glob::try_expand(&v, "/b", &spec(&["lib/b.kt"], &[])), None);
    let all_unknown = PartlyUnknown { inner: mem(&["a.kt"]), unknown: vec!["/b"] };
    assert_eq!(glob::try_expand(&all_unknown, "/b", &spec(&["*"], &[])), None);
}

#[test]
fn glob_default_allow_empty() {
    let v7 = BazelVersion::new(7, 5, 0);
    let v8 = BazelVersion::new(8, 2, 0);
    assert!(glob::default_allow_empty(Some(&v7), None));
    assert!(!glob::default_allow_empty(Some(&v8), None));
    assert!(!glob::default_allow_empty(None, None));
    assert!(glob::default_allow_empty(Some(&v8), Some(false)), "explicit flag wins");
    assert!(!glob::default_allow_empty(Some(&v7), Some(true)));
    assert!(glob::default_allow_empty(None, Some(false)));
}

// ------------------------------------------------------------------------------------------------ patterns

fn pat(s: &str) -> TargetPattern {
    patterns::parse_pattern(s).unwrap()
}

#[test]
fn target_patterns() {
    assert_eq!(pat("-//x/..."), TargetPattern { exclude: true, text: "//x/...".into() });
    assert_eq!(pat(" //a:b "), TargetPattern { exclude: false, text: "//a:b".into() });
    assert_eq!(pat("- //a:b"), TargetPattern { exclude: true, text: "//a:b".into() });
    assert_eq!(pat("@@rules_java+//..."), TargetPattern { exclude: false, text: "@@rules_java+//...".into() });
    assert_eq!(patterns::parse_pattern("-"), Err(LabelError::Empty));
    assert_eq!(patterns::parse_pattern(""), Err(LabelError::Empty));
    assert_eq!(patterns::parse_pattern("//a/...:b"), Err(LabelError::WildcardWithTarget));
    assert_eq!(patterns::parse_pattern("//a:b c"), Err(LabelError::SpaceInTarget));

    let ps = [pat("-//x/..."), pat("//..."), pat("@@rules_java+//..."), pat("-//y:z")];
    assert_eq!(patterns::to_pattern_file(&ps), "//...\n@@rules_java+//...\n-//x/...\n-//y:z\n");
    assert_eq!(patterns::to_pattern_file(&[]), "");
}

#[test]
fn query_expression_goldens() {
    let q = |ps: &[&str]| patterns::query_expression(&ps.iter().map(|s| pat(s)).collect::<Vec<_>>());
    assert_eq!(q(&["//..."]).unwrap(), r#""//...""#);
    assert_eq!(
        q(&["-//x/...", "@@rules_java+//...", "//a:b+c"]).unwrap(),
        r#""@@rules_java+//..." + "//a:b+c" - "//x/...""#
    );
    assert_eq!(
        q(&["//a/...", "-//a/x/...", "//b:all", "-//b:c"]).unwrap(),
        r#""//a/..." + "//b:all" - "//a/x/..." - "//b:c""#
    );
    assert_eq!(q(&[r#"//a:b"c"#, r"//a:b\c"]).unwrap(), r#""//a:b\"c" + "//a:b\\c""#);
    assert!(matches!(q(&["-//x/..."]), Err(LabelError::Invalid(_))));
    assert!(q(&[]).is_err());
}

#[test]
fn directory_patterns() {
    let cases = [
        ("", ".", "//..."),
        ("", "", "//..."),
        ("", "d", "//d/..."),
        ("", "d/e/", "//d/e/..."),
        ("", "./d", "//d/..."),
        ("sub/", ".", "//sub/..."),
        ("sub/", "d/e", "//sub/d/e/..."),
        ("sub", "./d/", "//sub/d/..."),
        ("a/b/", "c", "//a/b/c/..."),
    ];
    for (prefix, dir, expected) in cases {
        assert_eq!(patterns::directory_pattern(prefix, dir), expected, "{prefix:?} {dir:?}");
    }
}

#[test]
fn parse_never_panics_on_mutations() {
    let corpus = "//a/b:c @@rules_java+//java/...:all @foo//:bar sub/x.txt :t -//x/... //pkg:é ü @//pkg:../x **/*.bzl";
    let v = workspace();
    let m = mapping();
    let r = Resolver { vfs: &v, mapping: &m, output_base: Some("/ob") };
    for m in gd_core::testutil::mutate(corpus, 7, 2000) {
        for piece in m.split(' ') {
            for containing in ["/ws/pkg/BUILD.bazel", "/ob/external/rules_java+/java/defs.bzl", ""] {
                let _ = r.resolve(piece, containing, false);
                let _ = r.resolve(piece, containing, true);
                let _ = r.resolve_file(piece, containing);
            }
            let _ = glob::try_expand(&v, "/ws/pkg", &spec(&[piece], &[piece]));
            if let Ok(l) = parse(piece) {
                let _ = l.to_string();
                let _ = l.display_short(&mapping());
                let _ = l.to_canonical_string(&mapping(), "");
            }
            let _ = patterns::parse_pattern(piece);
            let _ = glob::matches(piece, "a/b/c.txt");
        }
    }
}

/// Counts `list_dir` calls (each `**` state must be expanded once, not once per path that reaches it).
struct CountingVfs {
    inner: MemVfs,
    list_calls: std::cell::Cell<usize>,
}

impl Vfs for CountingVfs {
    fn read(&self, path: &str) -> Option<String> {
        self.inner.read(path)
    }
    fn is_file(&self, path: &str) -> Option<bool> {
        self.inner.is_file(path)
    }
    fn is_dir(&self, path: &str) -> Option<bool> {
        self.inner.is_dir(path)
    }
    fn list_dir(&self, path: &str) -> Option<Vec<DirEntry>> {
        self.list_calls.set(self.list_calls.get() + 1);
        self.inner.list_dir(path)
    }
}

#[test]
fn glob_repeated_double_star_expands_each_state_once() {
    let deep = (0..14).map(|i| format!("d{i}")).collect::<Vec<_>>().join("/");
    let v = CountingVfs { inner: mem(&[&format!("{deep}/x.kt"), "y.kt"]), list_calls: std::cell::Cell::new(0) };
    let got = glob::expand(&v, "/b", &spec(&["**/**/**/*.kt"], &[]));
    assert_eq!(got, [format!("{deep}/x.kt"), "y.kt".to_string()]);
    // 15 directories × 4 pattern positions at most (without the memo this is several thousand calls).
    assert!(v.list_calls.get() <= 15 * 4, "list_dir calls: {}", v.list_calls.get());
}
