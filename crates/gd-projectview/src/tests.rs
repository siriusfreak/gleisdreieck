//! Tests; hirschgarten test names are cited where a case is ported.
#![allow(clippy::string_slice)] // test helpers slice at token boundaries

use std::collections::BTreeMap;

use gd_core::{Severity, TextRange};

use super::*;

const TESTDATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/hirschgarten/projectview/testdata");

fn read_testdata(rel: &str) -> String {
    std::fs::read_to_string(format!("{TESTDATA}/{rel}")).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// A project of in-memory files.
#[derive(Default, Clone)]
struct Fs(BTreeMap<String, String>);

impl Fs {
    fn with(mut self, path: &str, text: &str) -> Self {
        self.0.insert(path.to_string(), text.to_string());
        self
    }

    fn load(&self, main: &str) -> LoadedView {
        let files = self.0.clone();
        load(main, &mut |p| files.get(p).cloned())
    }
}

fn view(text: &str) -> ProjectView {
    Fs::default().with(".bazelproject", text).load(".bazelproject").view
}

fn inc(v: &str) -> Excludable<String> {
    Excludable { value: v.to_string(), excluded: false }
}

fn exc(v: &str) -> Excludable<String> {
    Excludable { value: v.to_string(), excluded: true }
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

#[allow(clippy::type_complexity)]
fn no_ctx() -> (impl Fn(&str) -> bool, impl Fn(&str) -> bool, impl Fn(&str) -> Vec<String>) {
    (|_: &str| true, |_: &str| true, |_: &str| Vec::new())
}

fn problem_codes(text: &str) -> Vec<String> {
    let (e, d, t) = no_ctx();
    let ctx = PvContext { exists: &|p| e(p) && !p.contains("missing"), is_dir: &d, target_labels: &t };
    diagnostics(text, &ctx).into_iter().map(|d| d.code).collect()
}

fn diags_with(text: &str, existing: &[&str]) -> Vec<Diag> {
    let ex: Vec<String> = strs(existing);
    let exists = move |p: &str| ex.iter().any(|e| e == p);
    let (_, d, t) = no_ctx();
    diagnostics(text, &PvContext { exists: &exists, is_dir: &d, target_labels: &t })
}

fn apply(text: &str, edits: &[Edit]) -> String {
    let mut edits = edits.to_vec();
    edits.sort_by_key(|e| std::cmp::Reverse(e.range.start));
    let mut s = text.to_string();
    for e in edits {
        s.replace_range(e.range.start as usize..e.range.end as usize, &e.text);
    }
    s
}

fn kotlin_trim_indent(s: &str) -> String {
    let mut lines: Vec<&str> = s.split('\n').collect();
    if lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let indent =
        lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    lines.iter().map(|l| if l.trim().is_empty() { "" } else { &l[indent..] }).collect::<Vec<_>>().join("\n")
}

// ---------------------------------------------------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------------------------------------------------

/// hirschgarten `ProjectViewParsingAllSectionsTest` (`testData/projectview/parser/sections/*`).
#[test]
fn hirschgarten_parser_goldens() {
    for name in [
        "Directories",
        "Targets",
        "Import",
        "Minimal",
        "Index",
        "ShardSync",
        "TargetShardSize",
        "ListValueInTheSameLine",
        "SingleListValueInTheSameLine",
        "WrongSyntax",
    ] {
        let input = read_testdata(&format!("parser/sections/{name}.bazelproject"));
        let expected = read_testdata(&format!("parser/sections/{name}.txt"));
        assert_eq!(debug_tree(input.trim()), expected.trim_end(), "parser/sections/{name}");
    }
}

#[test]
fn parse_items_comments_and_errors() {
    let text = "# c\ntargets: //a\n  //b # not a comment\n  # comment\n\n  -//c\n  import x\nimport a/b.bazelproject\n\
                try_import  c\n  indented: x\n  more\n: still the indented block\nfoo bar\nshard_sync: true\n: colon";
    let f = parse(text);
    let names: Vec<&str> = f.sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["targets", "shard_sync"]);
    let items: Vec<&str> = f.sections[0].items.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(items, ["//a", "//b # not a comment", "-//c", "import x"]);
    assert_eq!(f.imports.len(), 2);
    assert_eq!((f.imports[0].0, f.imports[0].1.as_str()), (false, "a/b.bazelproject"));
    assert_eq!((f.imports[1].0, f.imports[1].1.as_str()), (true, "c"));
    let msgs: Vec<&str> = f.errors.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(
        msgs,
        [
            "Indented lines must be items of a list section.",
            "Unrecognized keyword: foo",
            "A line cannot begin with a colon.",
        ]
    );
    assert!(f.errors.iter().all(|e| e.code == codes::SYNTAX && e.severity == Severity::Error));
    let (_, r) = &f.sections[0].items[1];
    assert_eq!(&text[r.start as usize..r.end as usize], "//b # not a comment");
    assert_eq!(outline(text).iter().map(|o| o.0.as_str()).collect::<Vec<_>>(), ["targets", "shard_sync"]);
}

#[test]
fn byte_order_mark_and_crlf() {
    // hirschgarten `ProjectViewTest.test the byte order mark does not swallow the first section`
    let v = view("\u{feff}import_depth: 7\r\ntargets:\r\n  //a\r\n");
    assert_eq!(v.import_depth, 7);
    assert_eq!(v.targets, vec![inc("//a")]);
}

// ---------------------------------------------------------------------------------------------------------------------
// hirschgarten testData/projectview/*.bazelproject with hand-written expectations
// ---------------------------------------------------------------------------------------------------------------------

/// Every top-level test file, keyed by name and by `projectview/<name>` (for root-relative imports).
fn testdata_fs(relative_imports: bool) -> Fs {
    let mut fs = Fs::default();
    for entry in std::fs::read_dir(TESTDATA).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "bazelproject") {
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            let mut text = std::fs::read_to_string(&path).unwrap();
            if relative_imports {
                text = text.replace("import /projectview/", "import projectview/");
            }
            fs = fs.with(&name, &text).with(&format!("projectview/{name}"), &text);
        }
    }
    for entry in std::fs::read_dir(format!("{TESTDATA}/without")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        fs = fs.with(&format!("without/{name}"), &std::fs::read_to_string(&path).unwrap());
    }
    fs
}

#[derive(Default)]
struct Want {
    targets: Vec<Excludable<String>>,
    directories: Vec<Excludable<String>>,
    build_flags: Vec<String>,
    sync_flags: Vec<String>,
    bazel_binary: Option<&'static str>,
    allow_manual: bool,
    derive: bool,
    import_depth: Option<i32>,
}

fn check_view(name: &str, v: &ProjectView, w: Want) {
    assert_eq!(v.targets, w.targets, "{name}: targets");
    assert_eq!(v.directories, w.directories, "{name}: directories");
    assert_eq!(v.build_flags, w.build_flags, "{name}: build_flags");
    assert_eq!(v.sync_flags, w.sync_flags, "{name}: sync_flags");
    assert_eq!(v.bazel_binary.as_deref(), w.bazel_binary, "{name}: bazel_binary");
    assert_eq!(v.allow_manual_targets_sync, w.allow_manual, "{name}: allow_manual_targets_sync");
    assert_eq!(v.derive_targets_from_directories, w.derive, "{name}: derive");
    assert_eq!(v.import_depth, w.import_depth.unwrap_or(-1), "{name}: import_depth");
}

fn flags(prefix: &str, n: &[&str]) -> Vec<String> {
    n.iter().map(|i| format!("--{prefix}_flag{i}=value{i}")).collect()
}

fn f1() -> Want {
    Want {
        // `//included_target1.1    # some comment` has a space in the target name: not a label, dropped.
        targets: vec![inc("//included_target1.2"), exc("//excluded_target1.1")],
        directories: vec![inc("included_dir1.1"), inc("included_dir1.2"), exc("excluded_dir1.1")],
        build_flags: flags("build", &["1.1", "1.2"]),
        sync_flags: flags("sync", &["1.1", "1.2"]),
        bazel_binary: Some("path1/to/bazel # another comment"),
        allow_manual: false,
        derive: true,
        import_depth: Some(1),
    }
}

fn f2() -> Want {
    Want {
        targets: vec![inc("//included_target2.1"), exc("//excluded_target2.1")],
        directories: vec![inc("included_dir2.1"), exc("excluded_dir2.1")],
        build_flags: flags("build", &["2.1", "2.2"]),
        sync_flags: flags("sync", &["2.1", "2.2"]),
        ..Want::default()
    }
}

fn f3() -> Want {
    Want {
        targets: vec![inc("//included_target3.1")],
        directories: vec![inc("included_dir3.1"), exc("excluded_dir3.1")],
        build_flags: flags("build", &["3.1"]),
        sync_flags: flags("sync", &["3.1"]),
        bazel_binary: Some("path3/to/bazel"),
        derive: false,
        import_depth: Some(3),
        ..Want::default()
    }
}

fn f4_local() -> Want {
    Want {
        targets: vec![inc("//included_target4.1"), exc("//excluded_target4.1"), exc("//excluded_target4.2")],
        directories: vec![inc("included_dir4.1"), inc("included_dir4.2"), exc("excluded_dir4.1")],
        build_flags: flags("build", &["4.1", "4.2", "4.3"]),
        sync_flags: flags("sync", &["4.1", "4.2", "4.3"]),
        ..Want::default()
    }
}

/// `a` then `b` merged (lists appended, scalars of `b` win when set).
fn merged(a: Want, b: Want) -> Want {
    let cat = |mut x: Vec<Excludable<String>>, y: Vec<Excludable<String>>| {
        x.extend(y);
        x
    };
    let cats = |mut x: Vec<String>, y: Vec<String>| {
        x.extend(y);
        x
    };
    Want {
        targets: cat(a.targets, b.targets),
        directories: cat(a.directories, b.directories),
        build_flags: cats(a.build_flags, b.build_flags),
        sync_flags: cats(a.sync_flags, b.sync_flags),
        bazel_binary: b.bazel_binary.or(a.bazel_binary),
        allow_manual: b.allow_manual || a.allow_manual,
        derive: b.derive || a.derive,
        import_depth: b.import_depth.or(a.import_depth),
    }
}

#[test]
fn hirschgarten_testdata_files_with_absolute_imports() {
    // Current hirschgarten resolves `import /projectview/…` against the project root as an absolute path: outside
    // the root, so the import is ignored (and reported).
    let fs = testdata_fs(false);
    let ld = |n: &str| fs.load(n);
    check_view("file1", &ld("file1.bazelproject").view, f1());
    check_view("file2", &ld("file2.bazelproject").view, f2());
    check_view("file3", &ld("file3.bazelproject").view, f3());
    let l4 = ld("file4ImportsFile1.bazelproject");
    check_view("file4", &l4.view, f4_local());
    assert_eq!(l4.files, ["file4ImportsFile1.bazelproject"]);
    assert!(l4.problems.iter().any(|(_, d)| d.code == codes::UNRESOLVED_IMPORT && d.message.contains("outside")));
    check_view(
        "file5",
        &ld("file5ImportsFile1File2File3.bazelproject").view,
        Want {
            targets: vec![exc("//excluded_target5.1"), exc("//excluded_target5.2")],
            build_flags: flags("build", &["5.1", "5.2"]),
            sync_flags: flags("sync", &["5.1", "5.2"]),
            ..Want::default()
        },
    );
    check_view("file6", &ld("file6ImportsFile2File3File4.bazelproject").view, Want::default());
    let f7 = Want {
        targets: vec![inc("//included_target7.1"), exc("//excluded_target7.1"), exc("//excluded_target7.2")],
        build_flags: flags("build", &["7.1", "7.2", "7.3"]),
        sync_flags: flags("sync", &["7.1", "7.2", "7.3"]),
        bazel_binary: Some("path7/to/bazel"),
        allow_manual: true,
        derive: false,
        import_depth: Some(7),
        ..Want::default()
    };
    check_view("file7", &ld("file7ImportsFile1.bazelproject").view, f7);
    let f8 = || Want {
        targets: vec![inc("//included_target8.1"), exc("//excluded_target8.1"), exc("//excluded_target8.2")],
        directories: vec![inc("included_dir8.1"), inc("included_dir8.2"), exc("excluded_dir8.1")],
        build_flags: flags("build", &["8.1", "8.2", "8.3"]),
        sync_flags: flags("sync", &["8.1", "8.2", "8.3"]),
        bazel_binary: Some("path8/to/bazel"),
        allow_manual: true,
        derive: true,
        import_depth: Some(8),
    };
    check_view("file8", &ld("file8ImportsEmpty.bazelproject").view, f8());
    let f9 = Want {
        targets: vec![inc("//included_target9.1"), exc("//excluded_target9.1"), exc("//excluded_target9.2")],
        bazel_binary: Some("path9/to/bazel"),
        ..Want::default()
    };
    check_view("file9", &ld("file9ImportsNotExisting.bazelproject").view, f9);
    // `import projectview/empty.bazelproject` is root-relative: resolved; the empty file has no supported section.
    let l10 = ld("file10ImportsEmptyWithRelativePath.bazelproject");
    check_view("file10", &l10.view, Want::default());
    assert_eq!(l10.files, ["file10ImportsEmptyWithRelativePath.bazelproject", "projectview/empty.bazelproject"]);
    let unsupported: Vec<&str> = l10
        .problems
        .iter()
        .map(|(f, d)| (f.as_str(), d.code.as_str()))
        .filter(|(_, c)| *c == codes::UNSUPPORTED_SECTION)
        .map(|(f, _)| f)
        .collect();
    assert_eq!(unsupported, ["projectview/empty.bazelproject"; 2]);
    let l11 = ld("file11TryImportsNotExisting.bazelproject");
    check_view(
        "file11",
        &l11.view,
        Want {
            targets: vec![inc("//included_target11.1"), exc("//excluded_target11.1"), exc("//excluded_target11.2")],
            bazel_binary: Some("path11/to/bazel"),
            ..Want::default()
        },
    );
    // An absolute try_import is outside the root: reported even though it is optional.
    assert_eq!(l11.problems.iter().filter(|(_, d)| d.code == codes::UNRESOLVED_IMPORT).count(), 1);
    check_view("file12", &ld("file12TryImportsFile2File3File4.bazelproject").view, Want::default());
    check_view("empty", &ld("empty.bazelproject").view, Want::default());
    check_view(
        "externalTargets",
        &ld("externalTargets.bazelproject").view,
        Want {
            targets: vec![
                inc("@ext//something/..."),
                exc("@ext//something/a"),
                inc("@ext//some/other:target"),
                inc("int"),
            ],
            ..Want::default()
        },
    );
    let gh = ld("github_bazel_scripts_ij.bazelproject");
    check_view(
        "github",
        &gh.view,
        Want {
            targets: [
                "//src:bazel",
                "//src/java_tools/buildjar:JavaBuilder",
                "//src/java_tools/buildjar:VanillaJavaBuilder",
                "//src/java_tools/buildjar/javatests/...",
                "//src/java_tools/junitrunner/java/com/google/testing/junit/runner:Runner",
                "//src/java_tools/junitrunner/javatests/...",
                "//src/test/...",
                "//src/tools/remote/...",
                "//src/tools/starlark/...",
            ]
            .iter()
            .map(|t| inc(t))
            .chain([exc("//src/test/shell/bazel/android/..."), exc("//src/test/shell/bazel:all_tests")])
            .collect(),
            directories: vec![inc(".")],
            ..Want::default()
        },
    );
    assert_eq!(
        gh.view.test_sources,
        strs(&[
            "src/java_tools/buildjar/javatests/*",
            "src/java_tools/junitrunner/javatests/*",
            "src/java_tools/singlejar/javatests/*",
            "src/test/*"
        ])
    );
    let gh_problems: Vec<&str> = gh.problems.iter().map(|(_, d)| d.code.as_str()).collect();
    assert_eq!(gh_problems, [codes::DEPRECATION, codes::UNSUPPORTED_SECTION, codes::UNSUPPORTED_SECTION]);
}

#[test]
fn hirschgarten_testdata_files_with_root_relative_imports() {
    let fs = testdata_fs(true);
    let ld = |n: &str| fs.load(n).view;
    let f4 = || merged(f1(), f4_local());
    check_view("file4", &ld("file4ImportsFile1.bazelproject"), f4());
    let f5_local = Want {
        targets: vec![exc("//excluded_target5.1"), exc("//excluded_target5.2")],
        build_flags: flags("build", &["5.1", "5.2"]),
        sync_flags: flags("sync", &["5.1", "5.2"]),
        ..Want::default()
    };
    let mut want5 = merged(merged(merged(f1(), f2()), f3()), f5_local);
    want5.derive = false; // file3 sets it to false after file1's true
    check_view("file5", &ld("file5ImportsFile1File2File3.bazelproject"), want5);
    let want6 = || {
        let mut w = merged(merged(f2(), f3()), f4());
        w.derive = true; // file4 brings file1's `true` after file3's `false`
        w.import_depth = Some(1);
        w.bazel_binary = Some("path1/to/bazel # another comment");
        w
    };
    check_view("file6", &ld("file6ImportsFile2File3File4.bazelproject"), want6());
    check_view("file12", &ld("file12TryImportsFile2File3File4.bazelproject"), want6());
    let f7_local = Want {
        targets: vec![inc("//included_target7.1"), exc("//excluded_target7.1"), exc("//excluded_target7.2")],
        build_flags: flags("build", &["7.1", "7.2", "7.3"]),
        sync_flags: flags("sync", &["7.1", "7.2", "7.3"]),
        bazel_binary: Some("path7/to/bazel"),
        allow_manual: true,
        derive: false,
        import_depth: Some(7),
        ..Want::default()
    };
    let mut want7 = merged(f1(), f7_local);
    want7.derive = false;
    check_view("file7", &ld("file7ImportsFile1.bazelproject"), want7);
}

#[test]
fn hirschgarten_testdata_without_files() {
    let fs = testdata_fs(false);
    let ld = |n: &str| fs.load(&format!("without/{n}.bazelproject")).view;
    let targets = || vec![inc("//included_target1.1"), inc("//included_target1.2"), exc("//excluded_target1.1")];
    let build = || flags("build", &["1.1", "1.2"]);
    // ` not_parsed_section2: …` (indented after a blank line) is an item of `not_parsed_section1`.
    check_view(
        "allow_manual_targets_sync",
        &ld("allow_manual_targets_sync"),
        Want { targets: targets(), build_flags: build(), bazel_binary: Some("path/to/bazel"), ..Want::default() },
    );
    check_view(
        "bazelbinary",
        &ld("bazelbinary"),
        Want { targets: targets(), build_flags: build(), import_depth: Some(0), ..Want::default() },
    );
    check_view(
        "buildflags",
        &ld("buildflags"),
        Want { targets: targets(), bazel_binary: Some("path/to/bazel"), import_depth: Some(0), ..Want::default() },
    );
    let dv = ld("derive_targets_from_directories");
    check_view(
        "derive_targets_from_directories",
        &dv,
        Want {
            directories: vec![inc("included_dir1"), exc("excluded_dir1")],
            build_flags: build(),
            bazel_binary: Some("path/to/bazel"),
            ..Want::default()
        },
    );
    let dirs = ld("directories");
    check_view(
        "directories",
        &dirs,
        Want { build_flags: build(), bazel_binary: Some("path/to/bazel"), derive: true, ..Want::default() },
    );
    // No `directories` with derive → `//...`.
    let pats = derived_patterns(&dirs, "", &|_| Some(true)).unwrap();
    assert_eq!(pats.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["//..."]);
    check_view(
        "importdepth",
        &ld("importdepth"),
        Want { build_flags: build(), bazel_binary: Some("path/to/bazel"), ..Want::default() },
    );
    check_view(
        "targets",
        &ld("targets"),
        Want { build_flags: build(), bazel_binary: Some("path/to/bazel"), import_depth: Some(0), ..Want::default() },
    );
}

/// `testData/projectview/commenter/*` (hirschgarten `ProjectViewCommenterTest` inputs/results; the `#` line comment
/// itself is the host's `lineComment`): commented lines are comments, uncommented ones items.
#[test]
fn hirschgarten_commenter_testdata() {
    let dev = "//java/com/google/android/myproject:MyProjectDevTarget";
    let expensive = "//java/com/google/android/myproject:MyExpensiveTarget";
    for (name, want) in [
        ("Comment", vec![inc(dev), exc(expensive)]),
        ("CommentResult", vec![exc(expensive)]),
        ("Uncomment", vec![exc(expensive)]),
        ("UncommentNoSpace", vec![exc(expensive)]),
        ("UncommentNoSpaceResult", vec![inc(dev), exc(expensive)]),
        ("UncommentResult", vec![inc(dev), exc(expensive)]),
    ] {
        let text = read_testdata(&format!("commenter/{name}.bazelproject")).replace("<caret>", "");
        assert_eq!(view(&text).targets, want, "{name}");
        assert!(parse(&text).errors.is_empty(), "{name}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Model (hirschgarten ProjectViewTest / ProjectViewContentTest)
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn typed_reading() {
    let v = view("targets:\n  target1\n  -target2\nshard_sync: true");
    assert_eq!(v.targets, vec![inc("target1"), exc("target2")]);
    assert!(v.shard_sync);
    assert_eq!(view("directories:\n  dirA\n  -dirB\n  dirC").directories, vec![inc("dirA"), exc("dirB"), inc("dirC")]);
    assert_eq!(view("directories: dirA").directories, vec![inc("dirA")]);
    let v = view("shard_sync: true\nimport_depth: 42\ndot_idea_directory_location: custom/.idea");
    assert!(v.shard_sync);
    assert_eq!(v.import_depth, 42);
    assert_eq!(view("sharding_approach: expand_and_shard").sharding_approach, Some(ShardingApproach::ExpandAndShard));
    assert_eq!(view("sharding_approach: QUERY_and_SHARD").sharding_approach, Some(ShardingApproach::QueryAndShard));
    // scalar section with more than one value is discarded
    let v = view("import_depth:\n  1\n  2\nshard_sync: true");
    assert_eq!(v.import_depth, -1);
    assert!(v.shard_sync);
    let v = view(
        "sync_flags:\n  --announce_rc\nbuild_flags:\n  --define=ij_product=intellij-latest\ndebug_flags:\n  --java_debug",
    );
    assert_eq!(v.sync_flags, strs(&["--announce_rc"]));
    assert_eq!(v.build_flags, strs(&["--define=ij_product=intellij-latest"]));
    assert_eq!(v.debug_flags, strs(&["--java_debug"]));
    // invalid target label is ignored and does not crash
    assert_eq!(
        view("targets:\n  targetA\n  //...:invalidTarget\n  targetB").targets,
        vec![inc("targetA"), inc("targetB")]
    );
    // defaults
    let d = view("");
    assert_eq!(d, ProjectView::default());
    assert_eq!((d.import_depth, d.target_shard_size), (-1, 1000));
    // the rest of the fields
    let v = view(
        "bazel_binary: /usr/bin/bazel\nallow_manual_targets_sync: true\nenabled_rules:\n  rules_java\naspects_attrs:\n  deps\n\
         drop_no_ide: true\ntarget_shard_size: 250\ngazelle_target: //:gazelle\nimport_run_configurations:\n  a.xml\n\
         run_config_run_with_bazel: false\nindex:\n  *.md\npython_debug_flags:\n  --x\ndebug_flags: --y\n\
         derive_targets_from_directories: true",
    );
    assert_eq!(v.bazel_binary.as_deref(), Some("/usr/bin/bazel"));
    assert!(v.allow_manual_targets_sync && v.drop_no_ide && v.derive_targets_from_directories);
    assert_eq!(v.enabled_rules, strs(&["rules_java"]));
    assert_eq!(v.aspects_attrs, Some(strs(&["deps"])));
    assert_eq!(v.target_shard_size, 250);
    assert_eq!(v.gazelle_target.as_deref(), Some("//:gazelle"));
    assert_eq!(v.import_run_configurations, strs(&["a.xml"]));
    assert_eq!(v.run_config_run_with_bazel, Some(false));
    assert_eq!(v.index, strs(&["*.md"]));
    assert_eq!(v.debug_flags, strs(&["--y", "--x"]), "python_debug_flags come after debug_flags");
    assert_eq!(view("aspects_attrs:\n").aspects_attrs, Some(vec![]));
    assert_eq!(view("gazelle_target: //...:x").gazelle_target, None);
    assert_eq!(view("target_shard_size: -5").target_shard_size, 1000);
    // index fallbacks (hirschgarten `ProjectView.index`)
    assert_eq!(
        view("index_all_files_in_directories: true\nindex_additional_files_in_directories: a").index,
        strs(&["*"])
    );
    assert_eq!(view("index_additional_files_in_directories:\n  *.xml").index, strs(&["*.xml"]));
    assert_eq!(view("index: x\nindex_all_files_in_directories: true").index, strs(&["x"]));
    // later scalar wins, lists append
    let v = view("import_depth: 1\ntargets: //a\nimport_depth: 2\ntargets: //b");
    assert_eq!(v.import_depth, 2);
    assert_eq!(v.targets, vec![inc("//a"), inc("//b")]);
    // serde round trip
    let json = serde_json::to_string(&v).unwrap();
    assert_eq!(serde_json::from_str::<ProjectView>(&json).unwrap(), v);
}

// ---------------------------------------------------------------------------------------------------------------------
// Imports (hirschgarten ProjectViewImportTest / ProjectViewTryImportTest / ProjectViewTest)
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn imports_merge_in_place() {
    // the last import of a file wins
    let fs = Fs::default()
        .with("shared.bazelproject", "shard_sync: false")
        .with("other.bazelproject", "import shared.bazelproject")
        .with("main.bazelproject", "import shared.bazelproject\nshard_sync: true\nimport other.bazelproject");
    assert!(!fs.load("main.bazelproject").view.shard_sync);
    // no overlap
    let fs = Fs::default()
        .with("A.bazelproject", "import_depth: 123\ntargets:\n  targetA\n  targetB")
        .with("B.bazelproject", "shard_sync: false\ndirectories:\n  dirA\n  dirB\n\nimport A.bazelproject");
    let v = fs.load("B.bazelproject").view;
    assert_eq!(v.import_depth, 123);
    assert!(!v.shard_sync);
    assert_eq!(v.targets, vec![inc("targetA"), inc("targetB")]);
    assert_eq!(v.directories, vec![inc("dirA"), inc("dirB")]);
    // full overlap, import last / first
    let a = "import_depth: 123\ntargets:\n  targetA\n  targetB";
    let fs = Fs::default()
        .with("A.bazelproject", a)
        .with("B.bazelproject", "import_depth: 321\ntargets:\n  targetC\n  targetD\n\nimport A.bazelproject");
    let v = fs.load("B.bazelproject").view;
    assert_eq!(v.import_depth, 123);
    assert_eq!(v.targets, vec![inc("targetC"), inc("targetD"), inc("targetA"), inc("targetB")]);
    let fs = Fs::default()
        .with("A.bazelproject", a)
        .with("B.bazelproject", "import A.bazelproject\n\nimport_depth: 321\ntargets:\n  targetC\n  targetD");
    let v = fs.load("B.bazelproject").view;
    assert_eq!(v.import_depth, 321);
    assert_eq!(v.targets, vec![inc("targetA"), inc("targetB"), inc("targetC"), inc("targetD")]);
    // subdirectories, unsaved-style content, unresolved imports keep the rest
    let fs = Fs::default()
        .with("subdirectory/imported.bazelproject", "directories:\n  dirA")
        .with("main.bazelproject", "import subdirectory/imported.bazelproject")
        .with("m2.bazelproject", "import_depth: 42\ndirectories:\n  dirA\n  dirB\n\nimport missing.bazelproject");
    assert_eq!(fs.load("main.bazelproject").view.directories, vec![inc("dirA")]);
    let l = fs.load("m2.bazelproject");
    assert_eq!(l.view.import_depth, 42);
    assert_eq!(l.view.directories, vec![inc("dirA"), inc("dirB")]);
    assert_eq!(l.problems.len(), 1);
    assert_eq!(l.problems[0].0, "m2.bazelproject");
    assert_eq!(l.problems[0].1.code, codes::UNRESOLVED_IMPORT);
}

#[test]
fn import_cycles_and_outside_root() {
    // self import does not recurse nor duplicate
    let fs = Fs::default().with("A.bazelproject", "targets:\n  targetA\n\nimport A.bazelproject");
    let l = fs.load("A.bazelproject");
    assert_eq!(l.view.targets, vec![inc("targetA")]);
    assert!(l.problems.is_empty());
    // cycle back to the root
    let fs = Fs::default()
        .with("B.bazelproject", "targets:\n  targetB\n\nimport A.bazelproject")
        .with("A.bazelproject", "targets:\n  targetA\n\nimport B.bazelproject");
    let l = fs.load("A.bazelproject");
    assert_eq!(l.view.targets, vec![inc("targetA"), inc("targetB")]);
    assert_eq!(l.files, ["A.bazelproject", "B.bazelproject"]);
    // try_import variants
    let fs = Fs::default()
        .with("Imported.bazelproject", "directories:\n  dirB\n\ntry_import Main.bazelproject")
        .with("Main.bazelproject", "directories:\n  dirA\n\ntry_import Imported.bazelproject")
        .with("Self.bazelproject", "directories:\n  dirA\n\ntry_import Self.bazelproject")
        .with("Missing.bazelproject", "directories:\n  dirB\n\ntry_import Nope.bazelproject")
        .with("First.bazelproject", "try_import Imported2.bazelproject\n\ndirectories:\n  dirB")
        .with("Imported2.bazelproject", "directories:\n  dirA");
    assert_eq!(fs.load("Main.bazelproject").view.directories, vec![inc("dirA"), inc("dirB")]);
    assert_eq!(fs.load("Self.bazelproject").view.directories, vec![inc("dirA")]);
    let l = fs.load("Missing.bazelproject");
    assert_eq!(l.view.directories, vec![inc("dirB")]);
    assert!(l.problems.is_empty(), "a missing try_import is silent");
    assert_eq!(fs.load("First.bazelproject").view.directories, vec![inc("dirA"), inc("dirB")]);
    // outside the project root: not read (relative `..` and absolute)
    for import in ["../outside.bazelproject", "/tmp/outside.bazelproject", "a/../../x.bazelproject"] {
        let mut asked: Vec<String> = Vec::new();
        let main = format!("import {import}");
        let l = load("main.bazelproject", &mut |p| {
            asked.push(p.to_string());
            (p == "main.bazelproject").then(|| main.clone()).or_else(|| Some("shard_sync: true".to_string()))
        });
        assert!(!l.view.shard_sync, "{import}");
        assert_eq!(asked, ["main.bazelproject"], "{import}: the file system is not touched");
        assert!(l.problems[0].1.message.contains("outside of the project root"), "{import}");
    }
    // a directory (unreadable) cannot be imported
    let fs = Fs::default().with("main.bazelproject", "dot_idea_directory_location: x\n\nimport importeddir");
    assert_eq!(fs.load("main.bazelproject").problems[0].1.code, codes::UNRESOLVED_IMPORT);
}

#[test]
fn import_problems_are_reported_once_per_file() {
    // reports problems of imported files
    let fs = Fs::default()
        .with("imported.bazelproject", "shard_sync: not_a_boolean")
        .with("main.bazelproject", "import imported.bazelproject");
    let l = fs.load("main.bazelproject");
    assert_eq!(l.problems.len(), 1);
    assert_eq!(l.problems[0].0, "imported.bazelproject");
    assert_eq!(l.problems[0].1.code, codes::INVALID_VALUE);
    // a file imported two times is reported once
    let fs = Fs::default()
        .with("shared.bazelproject", "not_supported_section: someValue")
        .with("a.bazelproject", "import shared.bazelproject")
        .with("b.bazelproject", "import shared.bazelproject")
        .with("main.bazelproject", "import a.bazelproject\nimport b.bazelproject")
        .with("twice.bazelproject", "import shared.bazelproject\nimport ./shared.bazelproject");
    let files: Vec<String> = fs.load("main.bazelproject").problems.into_iter().map(|(f, _)| f).collect();
    assert_eq!(files, ["shared.bazelproject"]);
    let files: Vec<String> = fs.load("twice.bazelproject").problems.into_iter().map(|(f, _)| f).collect();
    assert_eq!(files, ["shared.bazelproject"]);
    // problem reporting stops at an import cycle
    let fs = Fs::default()
        .with("a.bazelproject", "import main.bazelproject")
        .with("main.bazelproject", "import a.bazelproject");
    assert!(fs.load("main.bazelproject").problems.is_empty());
    // suppression in an imported file
    let fs = Fs::default()
        .with("imported.bazelproject", "# suppress: unsupported_section\nnot_supported_section: someValue")
        .with("main.bazelproject", "import imported.bazelproject");
    assert!(fs.load("main.bazelproject").problems.is_empty());
    // the main file cannot be read
    let l = Fs::default().load("nope.bazelproject");
    assert_eq!(l.view, ProjectView::default());
    assert_eq!(l.problems.len(), 1);
}

#[test]
fn repeated_imports_are_bounded() {
    // a small repeated import still merges twice (hirschgarten parity)
    let fs = Fs::default()
        .with("a.bazelproject", "directories:\n  dirA")
        .with("main.bazelproject", "import a.bazelproject\nimport a.bazelproject");
    let l = fs.load("main.bazelproject");
    assert_eq!(l.view.directories, vec![inc("dirA"), inc("dirA")]);
    assert!(l.problems.is_empty());
    // v_i imports v_{i+1} twice: 2^depth entries without a bound
    let depth = 24;
    let mut fs = Fs::default();
    for i in 0..depth {
        let n = i + 1;
        fs = fs.with(
            &format!("v{i}.bazelproject"),
            &format!("directories:\n  d{i}\nimport v{n}.bazelproject\nimport v{n}.bazelproject"),
        );
    }
    fs = fs.with(&format!("v{depth}.bazelproject"), "directories:\n  last");
    let l = fs.load("v0.bazelproject");
    assert!(l.view.directories.len() <= model::MAX_EXPANDED, "{}", l.view.directories.len());
    assert_eq!(l.view.directories[..3], [inc("d0"), inc("d1"), inc("d2")]);
    assert_eq!(l.files.len(), depth + 1);
    let budget: Vec<_> = l.problems.iter().filter(|(_, d)| d.message.contains("entries")).collect();
    assert_eq!(budget.len(), 1, "{:?}", l.problems);
    assert_eq!(budget[0].0, "v0.bazelproject");
    assert_eq!(budget[0].1.code, codes::UNRESOLVED_IMPORT);
    // the same with files holding only imports (no entries to count)
    let mut fs = Fs::default();
    for i in 0..30 {
        let n = i + 1;
        fs = fs.with(&format!("e{i}.bazelproject"), &format!("import e{n}.bazelproject\nimport e{n}.bazelproject"));
    }
    fs = fs.with("e30.bazelproject", "shard_sync: true");
    let l = fs.load("e0.bazelproject");
    assert!(l.view.shard_sync);
    assert_eq!(l.problems.iter().filter(|(_, d)| d.message.contains("entries")).count(), 1, "{:?}", l.problems);
}

#[test]
fn imported_file_count_is_bounded() {
    let n = model::MAX_FILES + 50;
    let mut fs = Fs::default();
    let mut main = String::new();
    for i in 0..n {
        fs = fs.with(&format!("f{i}.bazelproject"), &format!("directories:\n  d{i}"));
        main.push_str(&format!("import f{i}.bazelproject\n"));
    }
    let l = fs.with("main.bazelproject", &main).load("main.bazelproject");
    assert_eq!(l.files.len(), model::MAX_FILES);
    assert_eq!(l.view.directories.len(), model::MAX_FILES - 1);
    assert_eq!(l.problems.len(), n - (model::MAX_FILES - 1), "one problem per skipped import");
    assert!(l.problems.iter().all(|(f, d)| f == "main.bazelproject" && d.message.contains("more than")));
}

/// `n` files, `c{i}` importing `c{i+1}`.
fn import_chain(n: usize) -> Fs {
    let mut fs = Fs::default();
    for i in 0..n {
        fs = fs.with(&format!("c{i}.bazelproject"), &format!("directories:\n  d{i}\nimport c{}.bazelproject", i + 1));
    }
    fs.with(&format!("c{n}.bazelproject"), &format!("directories:\n  d{n}"))
}

#[test]
fn deep_import_chains_are_cut() {
    // within the limit everything is merged
    let max = model::MAX_IMPORT_DEPTH;
    let l = import_chain(max).load("c0.bazelproject");
    assert_eq!(l.view.directories.len(), max + 1);
    assert!(l.problems.is_empty(), "{:?}", l.problems);
    // beyond it the import of the file one level too deep is reported and skipped
    let l = import_chain(max + 1).load("c0.bazelproject");
    assert_eq!(l.view.directories.len(), max + 1);
    assert_eq!(l.problems.len(), 1, "{:?}", l.problems);
    let (file, d) = &l.problems[0];
    assert_eq!(file, &format!("c{max}.bazelproject"));
    assert_eq!(d.code, codes::UNRESOLVED_IMPORT);
    assert!(d.message.contains("nested"), "{}", d.message);
    // a very long chain neither overflows a 1 MiB (wasm default) stack nor reads every file
    let fs = import_chain(5000);
    let l = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || fs.load("c0.bazelproject"))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(l.view.directories.len(), max + 1);
    assert_eq!(l.files.len(), max + 1);
}

#[test]
fn reused_imports_cannot_nest_beyond_the_limit() {
    // w{k} = a chain of 20 files ending in an import of w{k-1} (already loaded): the merged nesting grows by 20 per
    // step although no single parse goes deeper than 21 levels
    let mut fs = Fs::default();
    let mut main = String::new();
    for k in 0..10 {
        for j in 0..20 {
            let next = if j == 19 {
                if k == 0 { String::new() } else { format!("import w{}_0.bazelproject", k - 1) }
            } else {
                format!("import w{k}_{}.bazelproject", j + 1)
            };
            fs = fs.with(&format!("w{k}_{j}.bazelproject"), &format!("directories:\n  w{k}_{j}\n{next}"));
        }
        main.push_str(&format!("import w{k}_0.bazelproject\n"));
    }
    let fs = fs.with("main.bazelproject", &main);
    let l = fs.load("main.bazelproject");
    // w0 nests 20 levels; w{k} (k >= 1) nests 20 + 12 levels of w{k-1} before the limit (32) cuts it
    assert_eq!(l.view.directories.len(), 20 + 9 * 32);
    assert!(l.view.directories.contains(&inc("w0_11")));
    let nested: Vec<&str> =
        l.problems.iter().filter(|(_, d)| d.message.contains("nested")).map(|(f, _)| f.as_str()).collect();
    let expected: Vec<String> = (0..9).map(|k| format!("w{k}_11.bazelproject")).collect();
    assert_eq!(nested, expected, "{:?}", l.problems);
}

// ---------------------------------------------------------------------------------------------------------------------
// locate / template
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn locate_order_and_template() {
    let loc = |existing: &[&str], over: Option<&str>, managed: Option<&str>| {
        let ex = strs(existing);
        let managed = managed.map(str::to_string);
        locate(over, &|p| ex.iter().any(|e| e == p), &mut |p| {
            (p == "tools/intellij/.managed.bazelproject").then(|| managed.clone()).flatten()
        })
    };
    let all = [".bazelproject", "projectview.bazelproject", ".bazelbsp/.bazelproject", "my.bazelproject"];
    assert_eq!(loc(&all, Some("./my.bazelproject"), None), Located::Existing("my.bazelproject".into()));
    assert_eq!(loc(&all, Some("missing.bazelproject"), None), Located::Existing(".bazelproject".into()));
    assert_eq!(loc(&all[1..], None, None), Located::Existing("projectview.bazelproject".into()));
    assert_eq!(loc(&all[2..], None, None), Located::Existing(DEFAULT_PATH.into()));
    assert_eq!(
        loc(&[], None, None),
        Located::CreateDefault { path: DEFAULT_PATH.into(), contents: default_template() }
    );
    assert_eq!(
        loc(&[], None, Some("import_depth: 7\ndirectories: %s\n")),
        Located::CreateDefault { path: DEFAULT_PATH.into(), contents: "import_depth: 7\ndirectories: .\n".into() }
    );
    let t = default_template();
    assert!(t.starts_with("# This project view file may be overwritten"));
    assert!(t.ends_with("\n\nderive_targets_from_directories: true\ndirectories: .\n"));
    // the default template has no problems (ProjectViewContentTest)
    assert!(problem_codes(&t).is_empty());
    let v = view(&t);
    assert!(v.derive_targets_from_directories);
    assert_eq!(v.directories, vec![inc(".")]);
    assert_eq!(v.import_depth, -1);
}

// ---------------------------------------------------------------------------------------------------------------------
// derived_patterns (hirschgarten-sync.md §4.3)
// ---------------------------------------------------------------------------------------------------------------------

fn pats(v: &ProjectView, prefix: &str, no_build: &[&str]) -> Result<Vec<String>, String> {
    let nb = strs(no_build);
    derived_patterns(v, prefix, &|d| Some(!nb.iter().any(|n| n == d)))
        .map(|ps| ps.into_iter().map(|p| if p.exclude { format!("-{}", p.text) } else { p.text }).collect())
}

#[test]
fn derived_patterns_table() {
    // targets only, includes first
    let v = view("targets:\n  -//a/x/...\n  //a/...\n  -//b:c\n  //d:e");
    assert_eq!(pats(&v, "", &[]).unwrap(), ["//a/...", "//d:e", "-//a/x/...", "-//b:c"]);
    // derive: included dirs → //dir/..., excluded → -//dir/..., targets first
    let v =
        view("targets: //t:t\nderive_targets_from_directories: true\ndirectories:\n  .\n  -foo\n  bar/baz/\n  -./qux");
    assert_eq!(pats(&v, "", &[]).unwrap(), ["//t:t", "//...", "//bar/baz/...", "-//foo/...", "-//qux/..."]);
    // without derive, directories do not produce patterns
    let v = view("targets: //t:t\ndirectories:\n  foo");
    assert_eq!(pats(&v, "", &[]).unwrap(), ["//t:t"]);
    // prefix "sub/": `.` → //sub/..., dirs prefixed, explicit labels kept
    let v = view("targets: //other:x\nderive_targets_from_directories: true\ndirectories:\n  .\n  -gen");
    assert_eq!(pats(&v, "sub/", &[]).unwrap(), ["//other:x", "//sub/...", "-//sub/gen/..."]);
    assert_eq!(pats(&v, "sub", &[]).unwrap(), ["//other:x", "//sub/...", "-//sub/gen/..."]);
    // only excluded directories → error (ProjectViewTargets)
    let v = view("derive_targets_from_directories: true\ndirectories:\n  -foo");
    assert_eq!(pats(&v, "", &[]).unwrap_err(), "'directories' section has no included targets.");
    // only excluded targets → error
    let v = view("targets:\n  -//foo/...");
    assert!(pats(&v, "", &[]).is_err());
    // nothing at all → no patterns
    assert_eq!(pats(&view(""), "", &[]).unwrap(), Vec::<String>::new());
    // excluded recursive main-repo patterns without BUILD files beneath are dropped (TargetCollection)
    let v = view(
        "targets:\n  //...\n  -//empty/...\n  -//full/...\n  -//x:y\n  -@ext//empty/...\nderive_targets_from_directories: true\ndirectories:\n  .\n  -nobuild",
    );
    assert_eq!(
        pats(&v, "", &["empty", "nobuild"]).unwrap(),
        ["//...", "//...", "-//full/...", "-//x:y", "-@ext//empty/..."]
    );
    // with a prefix, has_build_file gets project-relative dirs; unknown (None) keeps the pattern
    let v = view("targets:\n  //sub/...\n  -//sub/gen/...\n  -//elsewhere/...");
    let asked = std::cell::RefCell::new(Vec::new());
    let r = derived_patterns(&v, "sub/", &|d| {
        asked.borrow_mut().push(d.to_string());
        None
    })
    .unwrap();
    assert_eq!(r.len(), 3);
    assert_eq!(*asked.borrow(), ["gen"]);
    // unparsable targets are dropped; absolute directories are skipped
    let v = view("targets:\n  //a:b c\n  //ok\nderive_targets_from_directories: true\ndirectories:\n  /abs\n  rel");
    assert_eq!(pats(&v, "", &[]).unwrap(), ["//ok", "//rel/..."]);
    // the pattern file / query expression helpers accept the result
    let v = view("derive_targets_from_directories: true\ndirectories:\n  .\n  -foo");
    let p = derived_patterns(&v, "", &|_| Some(true)).unwrap();
    assert_eq!(gd_label::patterns::to_pattern_file(&p), "//...\n-//foo/...\n");
    assert_eq!(gd_label::patterns::query_expression(&p).unwrap(), "\"//...\" - \"//foo/...\"");
}

// ---------------------------------------------------------------------------------------------------------------------
// Diagnostics (hirschgarten ProjectViewProblemsAnnotatorTest / ProjectViewContentTest)
// ---------------------------------------------------------------------------------------------------------------------

fn messages(text: &str) -> Vec<(String, Severity, String)> {
    diags_with(text, &[])
        .into_iter()
        .map(|d| (text[d.range.start as usize..d.range.end as usize].to_string(), d.severity, d.message))
        .collect()
}

#[test]
fn annotator_messages() {
    assert_eq!(
        messages("directories:\n  java/x\n  -javatests/y\nnot_supported_section: someValue"),
        [(
            "not_supported_section".into(),
            Severity::Warning,
            "Section 'not_supported_section' is not supported and will be ignored".into()
        )]
    );
    assert_eq!(
        messages("shard_sync: not_a_boolean"),
        [(
            "not_a_boolean".into(),
            Severity::Error,
            "'not_a_boolean' is not one of the accepted variants: true, false".into()
        )]
    );
    assert!(messages("sharding_approach: EXPAND_AND_SHARD").is_empty());
    assert_eq!(
        messages("sharding_approach: not_an_approach"),
        [(
            "not_an_approach".into(),
            Severity::Error,
            "'not_an_approach' is not one of the accepted variants: expand_and_shard, query_and_shard, shard_only"
                .into()
        )]
    );
    assert_eq!(
        messages("targets:\n  //valid/target\n  //...:invalidTarget"),
        [("//...:invalidTarget".into(), Severity::Error, "Value '//...:invalidTarget' cannot be parsed".into())]
    );
    assert_eq!(
        messages("build_flags: not_a_flag"),
        [("not_a_flag".into(), Severity::Warning, "Unknown flag 'not_a_flag'".into())]
    );
    assert_eq!(
        messages("build_flags: --dump_all"),
        [("--dump_all".into(), Severity::Warning, "Flag '--dump_all' is not applicable to 'build'".into())]
    );
    assert!(messages("sync_flags: --define=foo=bar").is_empty());
    assert!(messages("build_flags:\n  --//my:setting=1\n  --@r//:x").is_empty(), "Starlark flags are not reported");
    let py = messages("python_debug_flags:\n  --run_under=valgrind");
    assert_eq!(
        py,
        [(
            "python_debug_flags".into(),
            Severity::Info,
            "Section 'python_debug_flags' is deprecated. Use section 'debug_flags' instead.".into()
        )]
    );
    assert!(messages("dot_idea_directory_location: custom/.idea").is_empty());
    for outside in ["../outside/.idea", "/abs/outside/.idea"] {
        let m = messages(&format!("dot_idea_directory_location: {outside}"));
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].1, Severity::Error);
        assert!(m[0].2.contains("is outside of the project root"), "{m:?}");
    }
    assert_eq!(
        messages("import missing.bazelproject"),
        [(
            "missing.bazelproject".into(),
            Severity::Error,
            "Imported project view 'missing.bazelproject' does not exist. Provide the file or use 'try_import' for an \
             optional import."
                .into()
        )]
    );
    assert!(diags_with("import existing.bazelproject", &["existing.bazelproject"]).is_empty());
    assert!(diags_with("import ./sub/../existing.bazelproject", &["existing.bazelproject"]).is_empty());
    assert!(messages("import ../outside.bazelproject")[0].2.contains("outside of the project root"));
    assert!(messages("try_import /abs/outside.bazelproject")[0].2.contains("outside of the project root"));
    assert!(messages("try_import missing.bazelproject").is_empty());
    let ts = messages("test_sources:\n  **/test/**");
    assert_eq!(ts.len(), 1);
    assert!(ts[0].2.starts_with("Section 'test_sources' is deprecated."));
    for (name, value) in
        [("index_additional_files_in_directories", ":\n  *.xml"), ("index_all_files_in_directories", ": true")]
    {
        let m = messages(&format!("{name}{value}"));
        assert_eq!(
            m,
            [(name.into(), Severity::Info, format!("Section '{name}' is deprecated. Use section 'index' instead."))]
        );
    }
    // missing paths (bazel_binary / import_run_configurations must exist)
    let d = diags_with("bazel_binary: tools/bazel\nimport_run_configurations:\n  a.xml\n  b.xml", &["b.xml"]);
    let got: Vec<(&str, &str)> = d.iter().map(|d| (d.code.as_str(), d.message.as_str())).collect();
    assert_eq!(
        got,
        [
            (codes::MISSING_PATH, "Path 'tools/bazel' does not exist"),
            (codes::MISSING_PATH, "Path 'a.xml' does not exist")
        ]
    );
    assert!(diags_with("bazel_binary: /usr/bin/bazel", &["/usr/bin/bazel"]).is_empty());
    // the deprecation carries its fix
    let d = diags_with("python_debug_flags:\n  --run_under=valgrind", &[]);
    assert!(d[0].deprecated && d[0].fixes.len() == 1 && d[0].fixes[0].title == "Replace with debug_flags");
}

#[test]
fn content_problems_and_suppressions() {
    assert_eq!(
        problem_codes(
            "shard_sync: not_a_boolean\nnot_supported_section: someValue\nimport missing.bazelproject\ntry_import optional.bazelproject"
        ),
        [codes::INVALID_VALUE, codes::UNSUPPORTED_SECTION, codes::UNRESOLVED_IMPORT]
    );
    let none: [&str; 0] = [];
    assert_eq!(problem_codes("# suppress: unsupported_section\nnot_supported_section: someValue"), none);
    assert_eq!(problem_codes("# suppress: unknown_flag\nbuild_flags:\n  not_a_flag"), none);
    let d = diags_with("build_flags:\n  not_a_flag_a\n  # suppress: unknown_flag\n  not_a_flag_b\n  not_a_flag_c", &[]);
    let texts: Vec<&str> = d.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(texts, ["Unknown flag 'not_a_flag_a'", "Unknown flag 'not_a_flag_c'"]);
    assert_eq!(
        problem_codes("directories:\n  dirA\n# suppress: unsupported_section\nnot_supported_section: someValue"),
        none
    );
    assert_eq!(
        problem_codes(
            "#suppress:unknown_flag , unsupported_section the CI image needs it, deprecation\nnot_supported_section: someValue"
        ),
        none
    );
    assert_eq!(
        problem_codes("# suppress: unknown_flag - unsupported_section\nnot_supported_section: someValue"),
        [codes::UNSUPPORTED_SECTION]
    );
    assert_eq!(
        problem_codes("# suppress: unsupported_section\n\nnot_supported_section: someValue"),
        [codes::UNSUPPORTED_SECTION]
    );
    assert_eq!(
        problem_codes("# suppress: unknown_flag\nnot_supported_section: someValue"),
        [codes::UNSUPPORTED_SECTION]
    );
    assert_eq!(problem_codes("# suppress: invalid_value\nshard_sync: not_a_boolean"), [codes::INVALID_VALUE]);
    assert_eq!(
        problem_codes("targets:\n  //a\n  # suppress: unsupported_section\nnot_supported_section: someValue"),
        [codes::UNSUPPORTED_SECTION]
    );
    // two stacked comments
    assert_eq!(problem_codes("# suppress: deprecation\n# suppress: unknown_flag\npython_debug_flags:\n  nope"), none);
    // syntax errors are reported
    assert_eq!(problem_codes("  indented\n"), [codes::SYNTAX]);
}

// ---------------------------------------------------------------------------------------------------------------------
// Quick fixes (hirschgarten MergeIntoSectionQuickFixTest / ReplaceWithIndexQuickFixTest / annotator suppress tests)
// ---------------------------------------------------------------------------------------------------------------------

/// `before` contains `<caret>`; applies the single fix titled `title`.
fn run_fix(before: &str, title: &str, ends_with_newline: bool) -> String {
    let marked = kotlin_trim_indent(before) + if ends_with_newline { "\n" } else { "" };
    let caret = marked.find("<caret>").unwrap() as u32;
    let text = marked.replace("<caret>", "");
    let fixes = code_actions(&text, TextRange::new(caret, caret));
    let matching: Vec<&Fix> = fixes.iter().filter(|f| f.title == title).collect();
    assert_eq!(matching.len(), 1, "{title}: {fixes:?}");
    apply(&text, &matching[0].edits)
}

fn check_fix(before: &str, after: &str, title: &str) {
    assert_eq!(run_fix(before, title, true), kotlin_trim_indent(after) + "\n", "{before}");
}

#[test]
fn merge_into_section_fix() {
    let t = "Replace with debug_flags";
    check_fix("python_debug<caret>_flags:\n  --run_under=valgrind", "debug_flags:\n  --run_under=valgrind", t);
    check_fix(
        "debug_flags:\n  --run_under=valgrind\npython_debug<caret>_flags:\n  --run_under=strace",
        "debug_flags:\n  --run_under=valgrind\n  --run_under=strace",
        t,
    );
    check_fix(
        "python_debug<caret>_flags:\n  --run_under=strace\nbuild_flags:\n  --keep_going\ndebug_flags:\n  --run_under=valgrind",
        "build_flags:\n  --keep_going\ndebug_flags:\n  --run_under=valgrind\n  --run_under=strace",
        t,
    );
    check_fix(
        "debug_flags:\n  --run_under=valgrind\npython_debug<caret>_flags: --run_under=strace",
        "debug_flags:\n  --run_under=valgrind\n  --run_under=strace",
        t,
    );
    check_fix(
        "debug_flags:\n  # run it under valgrind\n  --run_under=valgrind\npython_debug<caret>_flags:\n  # and under strace\n  --run_under=strace",
        "debug_flags:\n  # run it under valgrind\n  --run_under=valgrind\n  # and under strace\n  --run_under=strace",
        t,
    );
    check_fix(
        "debug_flags:\n  # bb\n  --android_sdk\n# sdsd\npython_debug<caret>_flags:\n  # aa\n  --experimental_allow_runtime_deps_on_neverlink",
        "debug_flags:\n  # bb\n  --android_sdk\n  # aa\n  --experimental_allow_runtime_deps_on_neverlink\n# sdsd",
        t,
    );
    check_fix(
        "debug_flags:\n  --run_under=valgrind\npython_debug<caret>_flags:\n  --run_under=strace\n# the build flags\nbuild_flags:\n  --keep_going",
        "debug_flags:\n  --run_under=valgrind\n  --run_under=strace\n# the build flags\nbuild_flags:\n  --keep_going",
        t,
    );
    check_fix(
        "debug_flags:\n  --run_under=valgrind\npython_debug<caret>_flags:\n  --run_under=strace\n# the end of the file",
        "debug_flags:\n  --run_under=valgrind\n  --run_under=strace\n# the end of the file",
        t,
    );
    assert_eq!(
        run_fix(
            "debug_flags:\n  --run_under=valgrind\nbuild_flags:\n  --keep_going\npython_debug<caret>_flags:\n  --run_under=strace",
            t,
            false
        ),
        "debug_flags:\n  --run_under=valgrind\n  --run_under=strace\nbuild_flags:\n  --keep_going\n"
    );
}

#[test]
fn replace_with_index_fix() {
    let t = "Replace with index";
    check_fix("index_all_files<caret>_in_directories: true", "index: *", t);
    check_fix(
        "index_additional_files<caret>_in_directories:\n  *.xml\n  package.json",
        "index:\n  *.xml\n  package.json",
        t,
    );
    check_fix(
        "index_additional_files_in_directories:\n  *.xml\nindex_all_files<caret>_in_directories: true",
        "index: *",
        t,
    );
    check_fix(
        "index_all_files_in_directories: false\nindex_additional_files<caret>_in_directories:\n  *.xml",
        "index:\n  *.xml",
        t,
    );
    check_fix("index:\n  docs/*\nindex_additional_files<caret>_in_directories:\n  *.xml", "index:\n  docs/*", t);
    check_fix("index:\nindex_additional_files<caret>_in_directories:\n  *.xml", "index:\n  *.xml", t);
    check_fix("directories: .\nindex_all_files<caret>_in_directories: false", "directories: .", t);
    check_fix(
        "index_additional_files<caret>_in_directories:\n  *.xml\n# the targets\ntargets:\n  //...",
        "index:\n  *.xml\n# the targets\ntargets:\n  //...",
        t,
    );
    check_fix(
        "index_all_files_in_directories: false\n# the additional files\nindex_additional_files<caret>_in_directories:\n  *.xml\n# the targets\ntargets:\n  //...",
        "# the additional files\nindex:\n  *.xml\n# the targets\ntargets:\n  //...",
        t,
    );
}

#[test]
fn suppress_fixes() {
    check_fix(
        "directories:\n  dirA\nnot_supported<caret>_section: someValue",
        "directories:\n  dirA\n# suppress: unsupported_section\nnot_supported_section: someValue",
        "Suppress 'unsupported_section' for section",
    );
    check_fix(
        "build_flags:\n  not_a<caret>_flag",
        "build_flags:\n  # suppress: unknown_flag\n  not_a_flag",
        "Suppress 'unknown_flag' for item",
    );
    check_fix(
        "# suppress: unknown_flag the reason\nnot_supported<caret>_section: someValue",
        "# suppress: unknown_flag, unsupported_section the reason\nnot_supported_section: someValue",
        "Suppress 'unsupported_section' for section",
    );
    // no item suppression for a value on the section line; no suppression for errors
    let text = "build_flags: not_a_flag";
    let titles: Vec<String> = code_actions(text, TextRange::new(16, 16)).into_iter().map(|f| f.title).collect();
    assert_eq!(titles, ["Suppress 'unknown_flag' for section"]);
    assert!(code_actions("shard_sync: not_a_boolean", TextRange::new(15, 15)).is_empty());
    // the suppressed text has no problem left
    let fixed = run_fix("build_flags:\n  not_a<caret>_flag", "Suppress 'unknown_flag' for item", true);
    assert!(problem_codes(&fixed).is_empty());
    // the deprecation fix comes first, then its suppress action
    let titles: Vec<String> = code_actions("index_all_files_in_directories: true", TextRange::new(3, 3))
        .into_iter()
        .map(|f| f.title)
        .collect();
    assert_eq!(titles, ["Replace with index", "Suppress 'deprecation' for section"]);
}

#[test]
fn merge_duplicate_sections() {
    let text = "targets:\n  //a\nshard_sync: true\ntargets:\n  //b\n  //c\n";
    let fixes = code_actions(text, TextRange::new(34, 34));
    assert_eq!(fixes.len(), 1, "{fixes:?}");
    assert_eq!(fixes[0].title, "Merge into the first 'targets' section");
    let merged = apply(text, &fixes[0].edits);
    assert_eq!(merged, "targets:\n  //a\n  //b\n  //c\nshard_sync: true\n");
    assert_eq!(view(&merged), view(text));
    // not offered on the first occurrence or for scalars
    assert!(code_actions(text, TextRange::new(2, 2)).is_empty());
    assert!(code_actions("shard_sync: true\nshard_sync: false", TextRange::new(20, 20)).is_empty());
}

// ---------------------------------------------------------------------------------------------------------------------
// edit_directories (hirschgarten Add/ExcludeFromProjectViewDirectoriesActionTest)
// ---------------------------------------------------------------------------------------------------------------------

fn dirs_after(text: &str, dir: &str, include: bool) -> (Vec<Excludable<String>>, bool) {
    let edits = edit_directories(text, dir, include);
    assert!(edits.len() <= 1);
    let new = apply(text, &edits);
    (view(&new).directories, !edits.is_empty())
}

#[test]
fn add_directory() {
    assert_eq!(dirs_after("directories: \n  bar", "foo", true), (vec![inc("bar"), inc("foo")], true));
    assert_eq!(dirs_after("directories: buzz\n  bar", "foo", true), (vec![inc("buzz"), inc("bar"), inc("foo")], true));
    assert_eq!(dirs_after("directories:\n", "foo", true), (vec![inc("."), inc("foo")], true));
    let t = "targets:\n  //foo\n  //bar";
    let (d, changed) = dirs_after(t, "foo", true);
    assert_eq!((d, changed), (vec![inc("."), inc("foo")], true));
    assert_eq!(view(&apply(t, &edit_directories(t, "foo", true))).targets.len(), 2);
    assert_eq!(dirs_after("directories: .\n  bar", "bar", true), (vec![inc("."), inc("bar")], false));
    assert_eq!(dirs_after("directories: .", "bar", true), (vec![inc(".")], false));
    assert_eq!(dirs_after("directories: -bar\n  .", "bar", true), (vec![inc(".")], true));
    assert_eq!(dirs_after("directories: .\n  -bar\n  -bar", "bar", true), (vec![inc(".")], true));
    assert_eq!(dirs_after("directories: buzz\n  -bar", "bar", true), (vec![inc("buzz"), inc("bar")], true));
    assert_eq!(dirs_after("directories:\n  -.", "foo", true), (vec![exc("."), inc("foo")], true));
    // exact texts
    let t = "directories:\n  bar\n\ntargets: //x\n";
    assert_eq!(apply(t, &edit_directories(t, "./foo/", true)), "directories:\n  bar\n  foo\n\ntargets: //x\n");
    let t = "targets: //x\n";
    assert_eq!(apply(t, &edit_directories(t, "foo", true)), "directories:\n  .\n  foo\n\ntargets: //x\n");
    // outside the project: nothing
    assert!(edit_directories("directories: bar", "../x", true).is_empty());
    // the root into an empty/missing section: one `.` (hirschgarten adds it twice)
    assert_eq!(apply("", &edit_directories("", ".", true)), "directories:\n  .\n\n");
    assert_eq!(apply("directories:\n", &edit_directories("directories:\n", ".", true)), "directories:\n  .\n");
    assert_eq!(dirs_after("directories: bar", ".", true), (vec![inc("bar"), inc(".")], true));
}

#[test]
fn exclude_directory() {
    assert_eq!(dirs_after("directories: .", "foo", false), (vec![inc("."), exc("foo")], true));
    assert_eq!(
        dirs_after("directories: .\n  foo\n  bar", "foo", false),
        (vec![inc("."), inc("bar"), exc("foo")], true)
    );
    assert_eq!(dirs_after("directories: bar\n foo", "bar", false), (vec![inc("foo")], true));
    assert_eq!(dirs_after("directories: foo\n bar\n bar", "bar", false), (vec![inc("foo")], true));
    assert_eq!(dirs_after("directories: foo\n foo/bar", "foo/bar", false), (vec![inc("foo"), exc("foo/bar")], true));
    assert_eq!(dirs_after("directories: .\n -bar     ", "bar", false), (vec![inc("."), exc("bar")], false));
    assert_eq!(dirs_after("directories: .\n -foo", "foo/bar", false), (vec![inc("."), exc("foo")], false));
    // not included at all: nothing to exclude
    assert_eq!(dirs_after("directories: bar", "foo", false), (vec![inc("bar")], false));
    // deviation: an empty/missing section means `.`
    assert_eq!(dirs_after("targets: //x", "foo", false), (vec![inc("."), exc("foo")], true));
    let t = "directories:\n  .\n  foo\n";
    assert_eq!(apply(t, &edit_directories(t, "foo", false)), "directories:\n  .\n  -foo\n");
}

// ---------------------------------------------------------------------------------------------------------------------
// Completion and hover (hirschgarten ProjectViewSection(Item)CompletionContributorTest, documentation tests)
// ---------------------------------------------------------------------------------------------------------------------

fn complete_at(marked: &str, labels: &[&str]) -> Vec<CompletionCandidate> {
    let caret = marked.find("<caret>").unwrap() as u32;
    let text = marked.replace("<caret>", "");
    let all = strs(labels);
    let target_labels = move |prefix: &str| all.iter().filter(|l| l.starts_with(prefix)).cloned().collect();
    let (e, d, _) = no_ctx();
    completions(&text, caret, &PvContext { exists: &e, is_dir: &d, target_labels: &target_labels })
}

fn labels_of(c: &[CompletionCandidate]) -> Vec<String> {
    c.iter().map(|c| c.label.clone()).collect()
}

#[test]
fn section_name_completion() {
    let c = complete_at("<caret>", &[]);
    let l = labels_of(&c);
    for s in sections() {
        assert!(l.contains(&s.name.to_string()), "{}", s.name);
    }
    assert!(l.contains(&"import".to_string()) && l.contains(&"try_import".to_string()));
    let shard = c.iter().find(|c| c.label == "shard_sync").unwrap();
    assert_eq!((shard.insert.as_str(), shard.snippet), ("shard_sync: $0", true));
    let targets = c.iter().find(|c| c.label == "targets").unwrap();
    assert_eq!(targets.insert, "targets:\n  $0");
    let dep = c.iter().find(|c| c.label == "test_sources").unwrap();
    assert!(dep.sort.as_deref().unwrap().starts_with('z'));
    let c = complete_at("shard_sync: true\nsha<caret>", &[]);
    assert_eq!(c[0].replace, Some(TextRange::new(17, 20)));
    assert!(complete_at("  sha<caret>", &[]).is_empty());
    assert!(complete_at("# sha<caret>", &[]).is_empty());
}

#[test]
fn item_completion() {
    let l = labels_of(&complete_at("sharding_approach: a<caret>", &[]));
    assert_eq!(l, ["expand_and_shard", "query_and_shard", "shard_only"]);
    assert_eq!(labels_of(&complete_at("shard_sync: <caret>", &[])), ["true", "false"]);
    // build flags: every known key whose flag applies to `build`
    let l = labels_of(&complete_at("build_flags:\n  <caret>", &[]));
    let expected: Vec<String> = gd_bazelrc::flags::all()
        .iter()
        .filter(|f| f.commands.iter().any(|c| c == "build"))
        .flat_map(|f| f.keys().into_iter().map(|k| k.0))
        .collect();
    assert_eq!(l, expected);
    assert!(l.contains(&"--action_env".to_string()));
    // debug flags: run and test
    let l = labels_of(&complete_at("debug_flags:\n  <caret>", &[]));
    assert!(
        gd_bazelrc::flags::all()
            .iter()
            .filter(|f| !(f.commands.iter().any(|c| c == "run") && f.commands.iter().any(|c| c == "test")))
            .all(|f| !l.contains(&format!("--{}", f.name)))
    );
    assert_eq!(l, labels_of(&complete_at("python_debug_flags:\n  <caret>", &[])));
    // existing flags are not offered again
    let l = labels_of(&complete_at("build_flags:\n  --keep_going\n  <caret>", &[]));
    assert!(!l.contains(&"--keep_going".to_string()) && l.contains(&"--nokeep_going".to_string()));
    // targets with the `-` variant
    let tl = ["//a:x", "//a:y", "//b:z"];
    let c = complete_at("targets:\n  //a<caret>", &tl);
    assert_eq!(labels_of(&c), ["//a:x", "//a:y"]);
    assert_eq!(c[0].replace, Some(TextRange::new(11, 14)));
    assert_eq!(labels_of(&complete_at("targets:\n  //a:x\n  -//a<caret>", &tl)), ["-//a:x", "-//a:y"]);
    assert_eq!(labels_of(&complete_at("targets: //a:x\n  //a<caret>", &tl)), ["//a:y"]);
    assert_eq!(labels_of(&complete_at("gazelle_target: //b<caret>", &tl)), ["//b:z"]);
    // directories from package paths (and parents), `-` variant, present ones skipped
    let pkgs = ["//main:a", "//module1:b", "//module2/src:c", "@ext//x:y"];
    let l = labels_of(&complete_at("directories:\n  m<caret>", &pkgs));
    assert_eq!(l, [".", "main", "module1", "module2", "module2/src"]);
    let l = labels_of(&complete_at("directories:\n  -m<caret>", &pkgs));
    assert_eq!(l, ["-.", "-main", "-module1", "-module2", "-module2/src"]);
    let l = labels_of(&complete_at("directories:\n  main\n  m<caret>", &pkgs));
    assert!(!l.contains(&"main".to_string()));
    assert!(labels_of(&complete_at("enabled_rules:\n  rules_java\n  r<caret>", &[])).contains(&"rules_go".to_string()));
    assert!(
        !labels_of(&complete_at("enabled_rules:\n  rules_java\n  r<caret>", &[])).contains(&"rules_java".to_string())
    );
    // no completion for unknown sections, comments, paths and before the colon
    assert!(complete_at("unknown:\n  <caret>", &[]).is_empty());
    assert!(complete_at("targets:\n  # <caret>", &tl).is_empty());
    assert!(complete_at("bazel_binary: <caret>", &[]).is_empty());
    assert!(complete_at("targ<caret>ets: x", &[]).len() > 20, "still a section name");
    // blank lines inside the list keep the section
    assert_eq!(labels_of(&complete_at("shard_sync:\n\n  <caret>", &[])), ["true", "false"]);
}

#[test]
fn hover_docs() {
    let text = "build_flags:\n  --keep_going=true\nshard_sync: true\npython_debug_flags: --x";
    let h = hover(text, 3).unwrap();
    assert!(h.markdown.starts_with("**build_flags**"));
    assert!(h.markdown.contains("A set of flags that get passed to all build command invocations"));
    assert_eq!(h.range, Some(TextRange::new(0, 11)));
    let h = hover(text, 18).unwrap();
    assert!(h.markdown.starts_with("**[no]keep_going**"), "{}", h.markdown);
    assert_eq!(h.range, Some(TextRange::new(15, 27)));
    assert!(hover(text, 44).is_none(), "no hover on a boolean value");
    let h = hover(text, 52).unwrap();
    assert!(h.markdown.contains("**Deprecated:**"));
    assert!(hover("unknown: x", 2).is_none());
    // every section has documentation
    assert!(sections().iter().all(|s| !s.doc_markdown.is_empty() && !s.doc_markdown.contains("<code>")));
}

// ---------------------------------------------------------------------------------------------------------------------
// Highlights, links, entries
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn highlight_kinds() {
    let text = "# c\ntargets:\n  -//a:b\nbuild_flags: --x\nshard_sync: true\nimport_depth: 3\nimport x.bazelproject";
    let got: Vec<(&str, &str)> =
        highlights(text).into_iter().map(|(r, k)| (&text[r.start as usize..r.end as usize], k)).collect();
    assert_eq!(
        got,
        [
            ("# c", "comment"),
            ("targets", "keyword"),
            (":", "punctuation"),
            ("-", "operator"),
            ("//a:b", "string"),
            ("build_flags", "keyword"),
            (":", "punctuation"),
            ("--x", "attribute"),
            ("shard_sync", "keyword"),
            (":", "punctuation"),
            ("true", "constant"),
            ("import_depth", "keyword"),
            (":", "punctuation"),
            ("3", "number"),
            ("import", "keyword"),
            ("x.bazelproject", "string"),
        ]
    );
}

#[test]
fn links_and_entries() {
    let text = "import a/../b.bazelproject\ntry_import ../out.bazelproject\nimport_run_configurations:\n  run/x.xml\n";
    let l = document_links(text);
    let got: Vec<(&str, &str)> = l.iter().map(|(r, p)| (&text[r.start as usize..r.end as usize], p.as_str())).collect();
    assert_eq!(got, [("a/../b.bazelproject", "b.bazelproject"), ("run/x.xml", "run/x.xml")]);
    let text = "targets:\n  //a/...\n  -//b/...\ndirectories:\n  ./foo/\n  -bar\n";
    let at = |s: &str, v: &str| line_of_entry(text, s, v).map(|r| &text[r.start as usize..r.end as usize]);
    assert_eq!(at("targets", "-//b/..."), Some("-//b/..."));
    assert_eq!(at("targets", "//a/..."), Some("//a/..."));
    assert_eq!(at("directories", "foo"), Some("./foo/"));
    assert_eq!(at("directories", "-bar"), Some("-bar"));
    assert_eq!(at("directories", "baz"), None);
    assert_eq!(at("nope", "x"), None);
}

// ---------------------------------------------------------------------------------------------------------------------
// Robustness
#[test]
fn directory_coverage_follows_the_model() {
    use DirCoverage::*;
    let v = view("directories:\n  .\n  -legacy\n  -app/old\n  app/old/keep\n  /abs\n");
    assert_eq!(directory_coverage(&v, "src/main"), Included(".".into()));
    assert_eq!(directory_coverage(&v, "."), Included(".".into()));
    assert_eq!(directory_coverage(&v, ""), Included(".".into()));
    assert_eq!(directory_coverage(&v, "legacy"), Excluded("legacy".into()));
    assert_eq!(directory_coverage(&v, "legacy/a/b"), Excluded("legacy".into()));
    assert_eq!(directory_coverage(&v, "legacyx"), Included(".".into()));
    // An exclusion wins over a nested inclusion (the model drops everything below `-app/old`).
    assert_eq!(directory_coverage(&v, "app/old/keep/x"), Excluded("app/old".into()));
    let v = view("directories:\n  java\n  ./tools/\n  -java/gen\n");
    assert_eq!(directory_coverage(&v, "java/com/x"), Included("java".into()));
    assert_eq!(directory_coverage(&v, "tools/a"), Included("tools".into()));
    assert_eq!(directory_coverage(&v, "java/gen/y"), Excluded("java/gen".into()));
    assert_eq!(directory_coverage(&v, "legacy/src"), NotIncluded);
    assert_eq!(directory_coverage(&v, "."), NotIncluded);
    assert_eq!(directory_coverage(&v, "../out"), NotIncluded);
    // No `directories` = `.`.
    assert_eq!(directory_coverage(&view("targets: //x\n"), "a/b"), Included(".".into()));
}

// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn mutation_robustness() {
    let mut inputs: Vec<String> = ["file1", "file3", "github_bazel_scripts_ij", "externalTargets"]
        .iter()
        .map(|n| read_testdata(&format!("{n}.bazelproject")))
        .collect();
    inputs.push(read_testdata("parser/sections/WrongSyntax.bazelproject"));
    inputs.push(
        "\u{feff}# suppress: unknown_flag\npython_debug_flags: --x\nindex_all_files_in_directories: true\n\
         index_additional_files_in_directories:\n  *.xml\n  # c\ndirectories:\n  .\n  -a\ntry_import b\n: x\n  y\n"
            .to_string(),
    );
    let labels = ["//a:b", "//c/d:e"];
    for (k, input) in inputs.iter().enumerate() {
        for (j, m) in gd_core::testutil::mutate(input, 31 * k as u64 + 7, 50).iter().enumerate() {
            let f = parse(m);
            for s in &f.sections {
                assert!(s.range.end as usize <= m.len() && s.name_range.end <= s.range.end.max(s.name_range.end));
            }
            let tree = crate::syntax::parse_tree(m);
            assert_eq!(tree.tree.tokens().len(), tree.tokens.len(), "{k}/{j}: every token is in the tree");
            let _ = highlights(m);
            let _ = outline(m);
            let ds = problem_codes(m);
            let _ = ds;
            let _ = document_links(m);
            let _ = view(m);
            let _ = derived_patterns(&view(m), "sub/", &|_| None);
            for off in [0, m.len() / 4, m.len() / 2, m.len()] {
                let mut off = off;
                while !m.is_char_boundary(off) {
                    off -= 1;
                }
                let c = complete_at(&format!("{}<caret>{}", &m[..off], &m[off..]), &labels);
                assert!(c.len() < 5000);
                let _ = hover(m, off as u32);
                for f in code_actions(m, TextRange::new(off as u32, off as u32)) {
                    let _ = apply(m, &f.edits);
                }
            }
            for (dir, inc) in [("a", true), ("a", false), (".", false), ("x/y", true)] {
                let e = edit_directories(m, dir, inc);
                let _ = apply(m, &e);
            }
        }
    }
}
