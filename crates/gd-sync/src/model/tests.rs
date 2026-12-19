use super::*;
use crate::graph::{Roots, TargetGraph};
use crate::reduce::{DepSummary, GoSummary, JvmSummary, PySummary};

const OB: &str = "/ob";
const EXEC: &str = "/ob/execroot/_main";
const BIN: &str = "/ob/execroot/_main/bazel-out/darwin_arm64-fastbuild/bin";
const MAVEN: &str = "@@rules_jvm_external++maven+maven";

fn resolver() -> paths::PathResolver {
    paths::PathResolver {
        workspace_root: "/ws".into(),
        exec_root: EXEC.into(),
        output_base: OB.into(),
        local_repos: Default::default(),
    }
}

/// A hand-written summary.
struct T(InfoSummary);

fn t(label: &str, kind: &str) -> T {
    T(InfoSummary {
        label: label.into(),
        kind: kind.into(),
        external: !label.starts_with("//"),
        build_file: Some(format!("{}/BUILD", label.trim_start_matches("//").split(':').next().unwrap_or_default())),
        ..Default::default()
    })
}

fn jar(class: Option<&str>, iface: Option<&str>, src: Option<&str>) -> JarSummary {
    JarSummary {
        class_jar: class.map(str::to_string),
        interface_jar: iface.map(str::to_string),
        source_jar: src.map(str::to_string),
    }
}

impl T {
    fn srcs(mut self, files: &[&str]) -> Self {
        self.0.srcs.extend(files.iter().map(|f| Place::Workspace((*f).into())));
        self
    }
    fn src(mut self, p: Place) -> Self {
        self.0.srcs.push(p);
        self
    }
    fn dep(mut self, label: &str) -> Self {
        self.0.deps.push(DepSummary { label: label.into(), kind: DepKind::Compile });
        self
    }
    fn dep_kind(mut self, label: &str, kind: DepKind) -> Self {
        self.0.deps.push(DepSummary { label: label.into(), kind });
        self
    }
    fn test(mut self) -> Self {
        self.0.testonly = true;
        self
    }
    fn jvm(mut self, f: impl FnOnce(&mut JvmSummary)) -> Self {
        let mut j = self.0.jvm.take().unwrap_or_default();
        f(&mut j);
        self.0.jvm = Some(j);
        self
    }
    fn jars(self, jars: Vec<JarSummary>) -> Self {
        self.jvm(|j| j.jars = jars)
    }
    fn py(mut self, f: impl FnOnce(&mut PySummary)) -> Self {
        let mut s = self.0.python.take().unwrap_or_default();
        f(&mut s);
        self.0.python = Some(s);
        self
    }
    fn go(mut self, f: impl FnOnce(&mut GoSummary)) -> Self {
        let mut s = self.0.go.take().unwrap_or_default();
        f(&mut s);
        self.0.go = Some(s);
        self
    }
    fn exec(mut self) -> Self {
        self.0.executable = true;
        self
    }
}

fn javac11(j: &mut JvmSummary) {
    j.javac_opts = vec!["-source".into(), "11".into(), "-target".into(), "11".into()];
}

fn ext(repo: &str, rel: &str) -> Place {
    Place::External { repo: repo.into(), abs: format!("{OB}/external/{repo}/{rel}") }
}

/// The hand-written ws-multilang set (fixtures/ws-multilang plus a few layouts it lacks: a `javatests/` root, a Maven
/// root nested in an ambiguous root, an ambiguous Java root, a checked-in jar).
fn ws_multilang() -> Vec<InfoSummary> {
    let guava = format!("{MAVEN}//:com_google_guava_guava");
    let failureaccess = format!("{MAVEN}//:com_google_guava_failureaccess");
    let junit = format!("{MAVEN}//:junit_junit");
    let hamcrest = format!("{MAVEN}//:org_hamcrest_hamcrest_core");
    let toolchain = "@@rules_java+//toolchains:current_java_toolchain";
    let mvn = |name: &str| format!("{BIN}/external/rules_jvm_external++maven+maven/v1/{name}");
    let mvn_src = |name: &str| format!("{OB}/external/rules_jvm_external++maven+maven/v1/{name}");
    let pip = "rules_python++pip+pip_312_packaging";
    let interp = format!("{OB}/external/rules_python++python+python_3_12/bin/python3");
    vec![
        // --- Java (fixtures/ws-multilang/java/BUILD)
        t("//java:library", "java_library")
            .srcs(&["java/com/example/multilang/Lib.java"])
            .dep(&guava)
            .dep_kind(toolchain, DepKind::Other)
            .jars(vec![jar(
                Some(&format!("{BIN}/java/liblibrary.jar")),
                Some(&format!("{BIN}/java/liblibrary-hjar.jar")),
                Some(&format!("{BIN}/java/liblibrary-src.jar")),
            )])
            .jvm(javac11)
            .0,
        t("//java:binary", "java_binary")
            .srcs(&["java/com/example/multilang/Bin.java"])
            .dep("//java:library")
            .jars(vec![jar(Some(&format!("{BIN}/java/binary.jar")), None, None)])
            .jvm(javac11)
            .exec()
            .0,
        t("//java:test", "java_test")
            .test()
            .srcs(&["java/com/example/multilang/LibTest.java"])
            .dep("//java:library")
            .dep(&junit)
            .jvm(javac11)
            .0,
        // --- a test-only root
        t("//javatests/com/example:it", "java_test")
            .test()
            .srcs(&["javatests/com/example/ItTest.java", "javatests/com/example/util/Helper.java"])
            .dep("//java:library")
            .jvm(|j| j.javac_opts = vec!["--release".into(), "17".into()])
            .0,
        // --- a Maven root inside an ambiguous root (`app/Legacy.java` is in the default package)
        t("//app:app", "java_library").srcs(&["app/src/main/java/com/acme/App.java"]).jvm(|_| {}).0,
        t("//app:legacy", "java_library").srcs(&["app/Legacy.java"]).jvm(|_| {}).0,
        // --- ambiguous roots: `proj` has a com/ segment, `lib2` has none
        t("//proj:proj", "java_library").srcs(&["proj/com/acme/proj/P.java"]).jvm(|_| {}).0,
        t("//lib2:lib2", "java_library").srcs(&["lib2/acme/util/U.java", "lib2/acme/util/V.java"]).jvm(|_| {}).0,
        // --- a checked-in jar (unknown kind without sources → its jar is a library)
        t("//third_party:tool", "java_import")
            .jars(vec![jar(Some("/ws/third_party/tool.jar"), None, Some("/ws/third_party/tool-src.jar"))])
            .0,
        // --- Kotlin (fixtures/ws-multilang/kotlin/BUILD)
        t("//kotlin:library", "kt_jvm_library")
            .srcs(&["kotlin/Lib.kt"])
            .dep_kind(toolchain, DepKind::Other)
            .jvm(|j| {
                j.kotlin = true;
                j.jars = vec![jar(
                    Some(&format!("{BIN}/kotlin/library.jar")),
                    Some(&format!("{BIN}/kotlin/library.abi.jar")),
                    Some(&format!("{BIN}/kotlin/library-sources.jar")),
                )];
            })
            .0,
        t("//kotlin:test", "kt_jvm_test")
            .test()
            .srcs(&["kotlin/Test.kt"])
            .dep("//kotlin:library")
            .dep(&junit)
            .jvm(|j| j.kotlin = true)
            .0,
        t("@@rules_kotlin+//kotlin/compiler:kotlin-stdlib", "kt_jvm_import")
            .jvm(|j| {
                j.kotlin = true;
                j.jars = vec![jar(
                    Some(&format!("{OB}/external/rules_kotlin++x+kotlin_git/lib/kotlin-stdlib.jar")),
                    Some(&format!("{OB}/external/rules_kotlin++x+kotlin_git/lib/kotlin-stdlib.jar")),
                    Some(&format!("{OB}/external/rules_kotlin++x+kotlin_git/lib/kotlin-stdlib-sources.jar")),
                )];
            })
            .0,
        // --- Maven
        t(&guava, "jvm_import")
            .dep(&failureaccess)
            .jars(vec![jar(
                Some(&mvn("guava/processed_guava-32.0.1-jre.jar")),
                Some(&mvn("guava/header_guava-32.0.1-jre.jar")),
                Some(&mvn_src("guava/guava-32.0.1-jre-sources.jar")),
            )])
            .0,
        t(&failureaccess, "jvm_import")
            .jars(vec![jar(
                Some(&mvn("failureaccess/processed_failureaccess-1.0.1.jar")),
                Some(&mvn("failureaccess/header_failureaccess-1.0.1.jar")),
                None,
            )])
            .0,
        t(&junit, "jvm_import")
            .dep(&hamcrest)
            .jars(vec![jar(
                Some(&mvn("junit/processed_junit-4.13.2.jar")),
                Some(&mvn("junit/header_junit-4.13.2.jar")),
                Some(&mvn_src("junit/junit-4.13.2-sources.jar")),
            )])
            .0,
        t(&hamcrest, "jvm_import")
            .jars(vec![jar(
                Some(&mvn("hamcrest/processed_hamcrest-core-1.3.jar")),
                Some(&mvn("hamcrest/header_hamcrest-core-1.3.jar")),
                None,
            )])
            .0,
        t(toolchain, "java_toolchain_alias")
            .jvm(|j| j.jdk_home = Some(format!("{OB}/external/rules_java++toolchains+remotejdk21_macos_aarch64")))
            .0,
        // --- Python (fixtures/ws-multilang/python/**)
        t("//python:library", "py_library").srcs(&["python/lib.py"]).py(|p| p.interpreter = Some(interp.clone())).0,
        t("//python:test", "py_test").test().srcs(&["python/test.py"]).dep("//python:library").py(|_| {}).0,
        t("//python/libs/my_lib:my_lib", "py_library")
            .srcs(&["python/libs/my_lib/__init__.py", "python/libs/my_lib/util.py"])
            .py(|p| p.imports = vec!["..".into()])
            .0,
        t("//python/libs/my_lib2:my_lib2", "py_library")
            .srcs(&["python/libs/my_lib2/__init__.py"])
            .dep("//python/libs/my_lib:my_lib")
            .py(|p| p.imports = vec!["..".into()])
            .0,
        t("//python/generated:generated_files_lib", "test_codegen_files_py")
            .py(|p| {
                p.imports = vec![".".into()];
                p.generated_sources = vec![format!("{BIN}/python/generated/gen.py")];
            })
            .0,
        t("//python/main:main", "py_binary")
            .exec()
            .srcs(&["python/main/main.py"])
            .dep("//python/libs/my_lib2:my_lib2")
            .dep(&format!("@@{pip}//:pkg"))
            .dep("//python/generated:generated_files_lib")
            .py(|p| p.main_file = Some("python/main/main.py".into()))
            .0,
        t(&format!("@@{pip}//:pkg"), "py_library")
            .src(ext(pip, "site-packages/packaging/__init__.py"))
            .src(ext(pip, "site-packages/packaging/version.py"))
            .py(|p| p.imports = vec!["site-packages".into()])
            .0,
        // --- Go (fixtures/ws-multilang/go/BUILD)
        t("//go:library", "go_library")
            .srcs(&["go/lib.go"])
            .go(|g| {
                g.importpath = Some("example.com/multilang/go/lib".into());
                g.goroot = Some(format!("{OB}/external/rules_go++go_sdk+main___download_0"));
            })
            .0,
        t("//go:test", "go_test").test().srcs(&["go/lib_test.go"]).go(|g| g.embed = vec!["//go:library".into()]).0,
        t("//go:failing_test", "go_test")
            .test()
            .srcs(&["go/failing_test.go"])
            .go(|g| g.embed = vec!["//go:library".into()])
            .0,
        t("//go:binary", "go_binary").exec().srcs(&["go/bin.go"]).dep("//go:library").go(|_| {}).0,
    ]
}

fn workspace_roots(s: &[InfoSummary]) -> Vec<String> {
    s.iter().filter(|t| !t.external).map(|t| t.label.clone()).collect()
}

struct Fixture {
    graph: TargetGraph,
    imported: BTreeSet<String>,
    resolver: paths::PathResolver,
    view: gd_projectview::ProjectView,
}

impl Fixture {
    fn new(summaries: Vec<InfoSummary>, roots: Vec<String>, depth: i32) -> Self {
        let graph = TargetGraph::new(summaries, Roots::Bep(roots));
        let imported = graph.imported(depth);
        Fixture { graph, imported, resolver: resolver(), view: gd_projectview::ProjectView::default() }
    }
    fn multilang() -> Self {
        let s = ws_multilang();
        let roots = workspace_roots(&s);
        Self::new(s, roots, -1)
    }
    fn inputs(&self) -> ModelInputs<'_> {
        ModelInputs { graph: &self.graph, imported: &self.imported, resolver: &self.resolver, view: &self.view }
    }
}

fn map(v: &[(&str, &str)]) -> BTreeMap<String, String> {
    v.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
}

fn root(path: &str, test: bool, excluding: &[&str]) -> SourceRoot {
    SourceRoot {
        path: path.into(),
        test,
        excluding: excluding.iter().map(|s| s.to_string()).collect(),
        generated: false,
    }
}

fn packages_read() -> BTreeMap<String, String> {
    map(&[
        ("app/Legacy.java", ""),
        ("lib2/acme/util/U.java", "package acme.util;\n\npublic class U {}\n"),
        ("proj/com/acme/proj/P.java", "com.acme.proj"),
        ("kotlin/Lib.kt", "com.example.kotlin"),
    ])
}

// ---------------------------------------------------------------------------------------------------------------------
// Acceptance: the hand-written ws-multilang set
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn package_reads_are_one_per_ambiguous_directory() {
    let f = Fixture::multilang();
    assert_eq!(
        package_reads_needed(&f.inputs()),
        vec!["app/Legacy.java", "kotlin/Lib.kt", "lib2/acme/util/U.java", "proj/com/acme/proj/P.java"]
    );
}

#[test]
fn source_roots_from_conventions_and_packages() {
    let f = Fixture::multilang();
    let m = build(&f.inputs(), &packages_read());
    let j = m.java.as_ref().unwrap();
    assert_eq!(
        j.source_roots,
        vec![
            root("app", false, &["src/main/java/"]),
            root("app/src/main/java", false, &[]),
            root("java", false, &[]),
            root("javatests", true, &[]),
            root("kotlin", false, &[]),
            root("lib2", false, &[]),
            root("proj", false, &[]),
        ]
    );
    // Kotlin's package does not match its directory; Kotlin allows that, so no warning.
    assert!(m.warnings.is_empty(), "{:?}", m.warnings);
}

#[test]
fn source_roots_by_convention_without_packages() {
    let f = Fixture::multilang();
    let m = build(&f.inputs(), &BTreeMap::new());
    let paths: Vec<&str> = m.java.as_ref().unwrap().source_roots.iter().map(|r| r.path.as_str()).collect();
    // proj/com/… → above `com`; lib2/acme/util has no top-level package segment → the directory itself.
    assert_eq!(paths, vec!["app", "app/src/main/java", "java", "javatests", "kotlin", "lib2/acme/util", "proj"]);
    assert_eq!(m.warnings.len(), 1, "{:?}", m.warnings);
    assert!(m.warnings[0].contains("4 source directories"), "{}", m.warnings[0]);
}

#[test]
fn libraries_are_non_imported_jvm_deps_with_source_jars() {
    let f = Fixture::multilang();
    let m = build(&f.inputs(), &packages_read());
    let j = m.java.unwrap();
    let names: Vec<(&str, &str)> = j.libraries.iter().map(|l| (l.name.as_str(), p::file_name(&l.class_jar))).collect();
    assert_eq!(
        names,
        vec![
            ("//kotlin:library", "library.abi.jar"),
            ("//third_party:tool", "tool.jar"),
            ("@@rules_jvm_external++maven+maven//:com_google_guava_failureaccess", "failureaccess-1.0.1.jar"),
            ("@@rules_jvm_external++maven+maven//:com_google_guava_guava", "guava-32.0.1-jre.jar"),
            ("@@rules_jvm_external++maven+maven//:junit_junit", "junit-4.13.2.jar"),
            ("@@rules_jvm_external++maven+maven//:org_hamcrest_hamcrest_core", "hamcrest-core-1.3.jar"),
            ("rules_kotlin_kotlin-stdlibs", "kotlin-stdlib.jar"),
        ]
    );
    let guava = j.libraries.iter().find(|l| l.name.ends_with("guava_guava")).unwrap();
    assert_eq!(
        guava.source_jar.as_deref(),
        Some("/ob/external/rules_jvm_external++maven+maven/v1/guava/guava-32.0.1-jre-sources.jar")
    );
    assert!(j.libraries.iter().all(|l| l.class_jar.starts_with('/')));
    assert_eq!(j.java_level.as_deref(), Some("17"));
    assert_eq!(j.jdk_home.as_deref(), Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64"));
    assert!(j.kotlin_present);
}

#[test]
fn built_sync_uses_class_jars() {
    let f = Fixture::multilang();
    let m = build_with(&f.inputs(), &packages_read(), &ModelOptions { built: true, ..Default::default() });
    let j = m.java.unwrap();
    let kt = j.libraries.iter().find(|l| l.name == "//kotlin:library").unwrap();
    assert_eq!(p::file_name(&kt.class_jar), "library.jar");
    let guava = j.libraries.into_iter().find(|l| l.name.ends_with("guava_guava")).unwrap();
    // rules_jvm_external's `processed_` jar is replaced by the downloaded jar it is made from (exists without a build)
    assert_eq!(guava.class_jar, "/ob/external/rules_jvm_external++maven+maven/v1/guava/guava-32.0.1-jre.jar");
}

#[test]
fn python_extra_paths() {
    let f = Fixture::multilang();
    let m = build(&f.inputs(), &BTreeMap::new());
    let py = m.python.unwrap();
    assert_eq!(
        py.extra_paths,
        vec![
            "python/libs",
            "bazel-bin",
            "bazel-bin/python/generated",
            "/ob/external/rules_python++pip+pip_312_packaging/site-packages",
        ]
    );
    assert_eq!(py.interpreter.as_deref(), Some("/ob/external/rules_python++python+python_3_12/bin/python3"));
    assert_eq!(py.exclude, PYRIGHT_DEFAULT_EXCLUDE.iter().map(|s| s.to_string()).collect::<Vec<_>>());
}

#[test]
fn go_packages_merge_embedded_tests() {
    let f = Fixture::multilang();
    let go = build(&f.inputs(), &BTreeMap::new()).go.unwrap();
    assert_eq!(
        go.packages,
        vec![(
            "example.com/multilang/go/lib".to_string(),
            vec!["go/failing_test.go".to_string(), "go/lib.go".to_string(), "go/lib_test.go".to_string()]
        )]
    );
    assert_eq!(go.goroot.as_deref(), Some("/ob/external/rules_go++go_sdk+main___download_0"));
}

#[test]
fn model_round_trips_through_serde() {
    let f = Fixture::multilang();
    let m = build(&f.inputs(), &packages_read());
    let text = serde_json::to_string(&m).unwrap();
    let back: ProjectModel = serde_json::from_str(&text).unwrap();
    assert_eq!(back, m);
    // deterministic
    assert_eq!(build(&f.inputs(), &packages_read()), m);
}

// ---------------------------------------------------------------------------------------------------------------------
// Import depth, project view
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn targets_beyond_import_depth_become_libraries() {
    let s = ws_multilang();
    let f = Fixture::new(s, vec!["//java:binary".into()], 0);
    let m = build(&f.inputs(), &BTreeMap::new());
    let j = m.java.unwrap();
    assert_eq!(j.source_roots, vec![root("java", false, &[])]);
    let names: Vec<&str> = j.libraries.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "//java:library",
            "@@rules_jvm_external++maven+maven//:com_google_guava_failureaccess",
            "@@rules_jvm_external++maven+maven//:com_google_guava_guava",
        ]
    );
    assert!(m.python.is_none());
    assert!(m.go.is_none());
    assert!(!j.kotlin_present);
}

#[test]
fn no_jvm_modules_no_java_model() {
    let s = ws_multilang();
    let f = Fixture::new(s, vec!["//python:test".into()], -1);
    let m = build(&f.inputs(), &BTreeMap::new());
    assert!(m.java.is_none());
    assert!(m.python.is_some());
    assert!(package_reads_needed(&f.inputs()).is_empty());
}

#[test]
fn excluded_directories() {
    let mut f = Fixture::multilang();
    f.view.directories = vec![
        gd_projectview::Excludable { value: ".".into(), excluded: false },
        gd_projectview::Excludable { value: "kotlin".into(), excluded: true },
        gd_projectview::Excludable { value: "java/com/example/multilang/gen/".into(), excluded: true },
        gd_projectview::Excludable { value: "./java/com/example/multilang/gen".into(), excluded: true },
    ];
    let m = build(&f.inputs(), &packages_read());
    assert_eq!(m.excluded_dirs, vec!["java/com/example/multilang/gen", "kotlin"]);
    let j = m.java.unwrap();
    assert!(j.source_roots.iter().all(|r| r.path != "kotlin"));
    let java = j.source_roots.iter().find(|r| r.path == "java").unwrap();
    assert_eq!(java.excluding, vec!["com/example/multilang/gen/"]);
    let py = m.python.unwrap();
    assert_eq!(py.exclude.last().map(String::as_str), Some("kotlin"));
}

#[test]
fn package_prefix_maps_project_view_paths() {
    let mut f = Fixture::multilang();
    f.view.directories = vec![gd_projectview::Excludable { value: "legacy".into(), excluded: true }];
    f.view.test_sources = vec!["src/*".into()];
    let opts = ModelOptions { package_prefix: "app/".into(), built: false, ..Default::default() };
    let m = build_with(&f.inputs(), &packages_read(), &opts);
    assert_eq!(m.excluded_dirs, vec!["app/legacy"]);
    let j = m.java.unwrap();
    let app_main = j.source_roots.iter().find(|r| r.path == "app/src/main/java").unwrap();
    assert!(app_main.test, "app/src/** matches test_sources `src/*` relative to the project root");
    let app = j.source_roots.iter().find(|r| r.path == "app").unwrap();
    assert!(!app.test);
    assert_eq!(app.excluding, vec!["legacy/", "src/main/java/"]);
}

#[test]
fn test_sources_globs_mark_roots() {
    let mut f = Fixture::multilang();
    f.view.test_sources = vec!["java/*".into()];
    let m = build(&f.inputs(), &packages_read());
    let j = m.java.unwrap();
    assert!(j.source_roots.iter().find(|r| r.path == "java").unwrap().test);
    assert!(!j.source_roots.iter().find(|r| r.path == "kotlin").unwrap().test);
}

// ---------------------------------------------------------------------------------------------------------------------
// Source roots in detail
// ---------------------------------------------------------------------------------------------------------------------

fn java_lib(label: &str, files: &[&str]) -> InfoSummary {
    t(label, "java_library").srcs(files).jvm(|_| {}).0
}

fn roots_of(summaries: Vec<InfoSummary>, packages: &BTreeMap<String, String>) -> (Vec<SourceRoot>, Vec<String>) {
    let roots = workspace_roots(&summaries);
    let f = Fixture::new(summaries, roots, -1);
    let m = build(&f.inputs(), packages);
    (m.java.map(|j| j.source_roots).unwrap_or_default(), m.warnings)
}

#[test]
fn mismatched_java_package_warns_and_uses_the_directory() {
    let (roots, warnings) = roots_of(vec![java_lib("//x:x", &["x/y/A.java"])], &map(&[("x/y/A.java", "com.other")]));
    assert_eq!(roots, vec![root("x/y", false, &[])]);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("`x/y (com.other)`"), "{}", warnings[0]);
}

#[test]
fn package_equal_to_directory_gives_the_workspace_root() {
    let (roots, _) = roots_of(
        vec![java_lib("//acme:a", &["acme/A.java"]), java_lib("//java:b", &["java/com/b/B.java"])],
        &map(&[("acme/A.java", "acme")]),
    );
    assert_eq!(roots, vec![root("", false, &["java/"]), root("java", false, &[])]);
}

#[test]
fn package_lookup_uses_any_file_of_the_directory() {
    let s = vec![java_lib("//d:d", &["d/p/A.java", "d/p/B.java"])];
    // The representative is A.java; a value for B.java (e.g. read by an earlier sync) is used as well.
    let (roots, warnings) = roots_of(s, &map(&[("d/p/B.java", "p")]));
    assert_eq!(roots, vec![root("d", false, &[])]);
    assert!(warnings.is_empty());
}

#[test]
fn package_reads_prefer_java_files_and_are_capped() {
    let s = vec![
        t("//k:k", "kt_jvm_library").srcs(&["k/a/A.kt", "k/a/Z.java", "k/a/B.java"]).jvm(|_| {}).0,
        java_lib("//java:j", &["java/com/J.java"]),
    ];
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    assert_eq!(package_reads_needed(&f.inputs()), vec!["k/a/B.java"]);

    let many: Vec<InfoSummary> =
        (0..MAX_PACKAGE_READS + 10).map(|i| java_lib(&format!("//d{i:05}:x"), &[&format!("d{i:05}/X.java")])).collect();
    let roots = workspace_roots(&many);
    let f = Fixture::new(many, roots, -1);
    let reads = package_reads_needed(&f.inputs());
    assert_eq!(reads.len(), MAX_PACKAGE_READS);
    assert_eq!(reads[0], "d00000/X.java");
}

#[test]
fn test_attribute_needs_every_file_to_be_test() {
    let s = vec![
        t("//javatests:a", "java_test").test().srcs(&["javatests/com/A.java"]).jvm(|_| {}).0,
        t("//javatests:util", "java_library").srcs(&["javatests/com/Util.java"]).jvm(|_| {}).0,
        // `testonly` libraries count as test targets (HG isTestTarget)
        t("//src/test/java:u", "java_library").test().srcs(&["src/test/java/com/U.java"]).jvm(|_| {}).0,
    ];
    let (roots, _) = roots_of(s, &BTreeMap::new());
    assert_eq!(roots, vec![root("javatests", false, &[]), root("src/test/java", true, &[])]);
}

#[test]
fn nested_roots_list_only_the_outermost_children() {
    let s = vec![
        java_lib("//a:a", &["a/A.java"]),
        java_lib("//a/src:b", &["a/src/com/B.java"]),
        java_lib("//a/src/main/java:c", &["a/src/main/java/com/C.java"]),
    ];
    let (roots, _) = roots_of(s, &map(&[("a/A.java", "")]));
    assert_eq!(
        roots,
        vec![root("a", false, &["src/"]), root("a/src", false, &["main/java/"]), root("a/src/main/java", false, &[])]
    );
}

#[test]
fn nested_roots_below_the_workspace_root_and_excluded_directories() {
    let s = vec![
        java_lib("//:top", &["Top.java"]),
        java_lib("//a:a", &["a/A.java"]),
        java_lib("//a-b:ab", &["a-b/AB.java"]),
        java_lib("//x/y:y", &["x/y/Y.java"]),
        java_lib("//x/y/z:z", &["x/y/z/Z.java"]),
    ];
    let roots = workspace_roots(&s);
    let mut f = Fixture::new(s, roots, -1);
    f.view.directories = vec![gd_projectview::Excludable { value: "x".into(), excluded: true }];
    let pk = map(&[("Top.java", ""), ("a/A.java", ""), ("a-b/AB.java", ""), ("x/y/Y.java", ""), ("x/y/z/Z.java", "")]);
    let m = build(&f.inputs(), &pk);
    // `x/y` and `x/y/z` lie in the excluded `x`: dropped; `x` itself is excluded from the workspace-root root.
    assert_eq!(
        m.java.unwrap().source_roots,
        vec![root("", false, &["a/", "a-b/", "x/"]), root("a", false, &[]), root("a-b", false, &[])]
    );
}

#[test]
fn nested_root_search_is_not_quadratic() {
    // 20 000 Maven-layout modules below a workspace-root root (the pairwise version took seconds natively).
    let mut s: Vec<InfoSummary> =
        (0..20_000).map(|i| java_lib(&format!("//m{i}:lib"), &[&format!("m{i}/src/main/java/com/x/A.java")])).collect();
    s.push(java_lib("//:top", &["Top.java"]));
    let (roots, _) = roots_of(s, &map(&[("Top.java", "")]));
    assert_eq!(roots.len(), 20_001);
    let top = roots.first().unwrap();
    assert_eq!(top.path, "");
    assert_eq!(top.excluding.len(), 20_000);
    assert_eq!(top.excluding.first().map(String::as_str), Some("m0/src/main/java/"));
}

#[test]
fn generated_and_external_sources_make_no_roots() {
    let s = vec![
        t("//gen:gen", "java_library")
            .src(Place::Output(format!("{BIN}/gen/G.java")))
            .jars(vec![jar(Some(&format!("{BIN}/gen/libgen.jar")), None, Some(&format!("{BIN}/gen/libgen-src.jar")))])
            .0,
        java_lib("//java:x", &["java/com/X.java"]),
    ];
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    assert_eq!(j.source_roots, vec![root("java", false, &[])]);
    // the generated classes reach jdtls through the target's own jar
    assert_eq!(j.libraries.len(), 1);
    assert_eq!(j.libraries[0].name, "//gen:gen");
    assert_eq!(j.libraries[0].source_jar.as_deref(), Some(&*format!("{BIN}/gen/libgen-src.jar")));
}

#[test]
fn annotation_processing_jars_and_empty_jars() {
    let s = vec![
        t("//java:ap", "java_library")
            .srcs(&["java/com/Ap.java"])
            .jvm(|j| j.generated_jars = vec![jar(Some(&format!("{BIN}/java/libap-gen.jar")), None, None)])
            .dep("@@r//:empty")
            .0,
        t("@@r//:empty", "java_import").jars(vec![jar(Some("/ob/external/r/empty.jar"), None, None)]).0,
    ];
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    assert_eq!(
        j.libraries,
        vec![JvmLibrary {
            name: "//java:ap_generated".into(),
            class_jar: format!("{BIN}/java/libap-gen.jar"),
            source_jar: None,
            origin: LibOrigin::Generated,
        }]
    );
}

#[test]
fn runtime_and_toolchain_deps_are_not_libraries() {
    let s = vec![
        java_lib("//java:x", &["java/com/X.java"]),
        t("//java:y", "java_library")
            .srcs(&["java/com/Y.java"])
            .dep_kind("@@r//:rt", DepKind::Runtime)
            .dep_kind("@@r//:tool", DepKind::Other)
            .dep_kind("@@r//:exp", DepKind::ExportedCompile)
            .jvm(|_| {})
            .0,
        t("@@r//:rt", "jvm_import").jars(vec![jar(Some("/ob/external/r/rt.jar"), None, None)]).0,
        t("@@r//:tool", "jvm_import").jars(vec![jar(Some("/ob/external/r/tool.jar"), None, None)]).0,
        t("@@r//:exp", "jvm_import").jars(vec![jar(Some("/ob/external/r/exp.jar"), None, None)]).0,
    ];
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    let names: Vec<&str> = j.libraries.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, vec!["@@r//:exp"]);
}

#[test]
fn local_repository_sources_in_the_workspace_are_modules() {
    let s = vec![
        t("@@local+//lib:l", "java_library").srcs(&["third_party/local/java/com/L.java"]).jvm(|_| {}).0,
        java_lib("//java:x", &["java/com/X.java"]),
    ];
    let f = Fixture::new(s, vec!["//java:x".into(), "@@local+//lib:l".into()], -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    let paths: Vec<&str> = j.source_roots.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(paths, vec!["java", "third_party/local/java"]);
}

#[test]
fn cyclic_dependencies_terminate() {
    let s = vec![
        java_lib("//java:x", &["java/com/X.java"]),
        t("@@r//:a", "jvm_import").dep("@@r//:b").jars(vec![jar(Some("/ob/a.jar"), None, None)]).0,
        t("@@r//:b", "jvm_import").dep("@@r//:a").jars(vec![jar(Some("/ob/b.jar"), None, None)]).0,
    ];
    let mut s = s;
    s[0].deps.push(DepSummary { label: "@@r//:a".into(), kind: DepKind::Compile });
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    assert_eq!(j.libraries.len(), 2);
}

// ---------------------------------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn java_root_index_table() {
    let idx = |p: &str| {
        let s: Vec<&str> = p.split('/').collect();
        java_root_index(&s).map(|i| s[..=i].join("/"))
    };
    // BazelConventionalRoots doc examples
    assert_eq!(idx("java/com/foo/Foo.java").as_deref(), Some("java"));
    assert_eq!(idx("svc/src/main/java/com/foo/Foo.java").as_deref(), Some("svc/src/main/java"));
    assert_eq!(idx("app/src/com/foo/Foo.java").as_deref(), Some("app/src"));
    // a java/javatests/testsrc root below other directories is final
    assert_eq!(idx("a/java/src/com/Foo.java").as_deref(), Some("a/java"));
    assert_eq!(idx("a/javatests/com/Foo.java").as_deref(), Some("a/javatests"));
    assert_eq!(idx("a/testsrc/com/Foo.java").as_deref(), Some("a/testsrc"));
    // a root at the start: the first nested root counts only when a top-level package follows it
    assert_eq!(idx("java/src/com/Foo.java").as_deref(), Some("java/src"));
    assert_eq!(idx("java/src/foo/Foo.java").as_deref(), Some("java"));
    assert_eq!(idx("java/javatests/com/Foo.java").as_deref(), Some("java"));
    // `src`: nested java root, Maven layouts
    assert_eq!(idx("src/java/com/Foo.java").as_deref(), Some("src/java"));
    assert_eq!(idx("src/java/foo/Foo.java").as_deref(), Some("src"));
    assert_eq!(idx("src/main/java/foo/Foo.java").as_deref(), Some("src/main/java"));
    assert_eq!(idx("src/test/java/foo/FooTest.java").as_deref(), Some("src/test/java"));
    assert_eq!(idx("src/main/kotlin/foo/Foo.kt").as_deref(), Some("src/main/kotlin"));
    assert_eq!(idx("src/main/resources/foo/a.txt").as_deref(), Some("src/main/resources"));
    assert_eq!(idx("x/src/foo/src/main/java/a/A.java").as_deref(), Some("x/src/foo/src/main/java"));
    assert_eq!(idx("x/src/foo/src/bar/A.java").as_deref(), Some("x/src"));
    assert_eq!(idx("src/Foo.java").as_deref(), Some("src"));
    assert_eq!(idx("java/Foo.java").as_deref(), Some("java"));
    // none
    assert_eq!(idx("kotlin/Lib.kt"), None);
    assert_eq!(idx("a/b/C.java"), None);
    assert_eq!(java_root_index(&[]), None);
}

#[test]
fn parse_package_cases() {
    // HG JvmPackageNameParserTest
    assert_eq!(parse_package("\npublic class Test {\n}\n", false), None);
    assert_eq!(
        parse_package("package dir1.dir2.dir3\n\npublic class Test {}", false).as_deref(),
        Some("dir1.dir2.dir3")
    );
    assert_eq!(parse_package("package com.example\n", false).as_deref(), Some("com.example"));
    assert_eq!(parse_package("package dir1.dir2\n\npackage object dir3 {\n}\n", false).as_deref(), Some("dir1.dir2"));
    // Java, Kotlin, whitespace, comments before, non-ASCII
    assert_eq!(parse_package("// c\n/* x */\n  package  a.b_c.d1;\nclass X {}", false).as_deref(), Some("a.b_c.d1"));
    assert_eq!(parse_package("\u{feff}package ü.ß\n", false).as_deref(), Some("ü.ß"));
    assert_eq!(parse_package("packages a.b\npackage;\npackage\n", false), None);
    // Scala chained clauses
    assert_eq!(parse_package("package a\npackage b.c\n\nobject X", true).as_deref(), Some("a.b.c"));
    assert_eq!(parse_package("package a.b\npackage object c {}", true).as_deref(), Some("a.b"));
    assert_eq!(parse_package("", true), None);
}

#[test]
fn package_values_are_names_or_text() {
    assert_eq!(package_value("com.acme", false).as_deref(), Some("com.acme"));
    assert_eq!(package_value("  com.acme\n", false).as_deref(), Some("com.acme"));
    assert_eq!(package_value("", false).as_deref(), Some(""));
    assert_eq!(package_value("package a.b;\nclass X {}\n", false).as_deref(), Some("a.b"));
    assert_eq!(package_value("class X {}\n", false).as_deref(), Some(""));
}

#[test]
fn roots_from_packages() {
    assert_eq!(root_from_package("java/com/acme", "com.acme").as_deref(), Some("java"));
    assert_eq!(root_from_package("com/acme", "com.acme").as_deref(), Some(""));
    assert_eq!(root_from_package("x", "").as_deref(), Some("x"));
    assert_eq!(root_from_package("xcom/acme", "com.acme"), None);
    assert_eq!(root_from_package("kotlin", "com.example.kotlin"), None);
    assert_eq!(root_by_convention("a/b/com/x"), "a/b");
    assert_eq!(root_by_convention("org/x"), "");
    assert_eq!(root_by_convention("a/b"), "a/b");
}

#[test]
fn java_levels() {
    let o = |v: &[&str]| java_level_of(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(o(&["-source", "8", "-target", "11"]).as_deref(), Some("11"));
    assert_eq!(o(&["--release", "17"]).as_deref(), Some("17"));
    assert_eq!(o(&["--release=21"]).as_deref(), Some("21"));
    assert_eq!(o(&["-target 1.8"]).as_deref(), Some("1.8"));
    assert_eq!(o(&["-source", "11"]).as_deref(), Some("11"));
    assert_eq!(o(&["--enable-preview"]), None);
    assert_eq!(o(&["-target"]), None);
    assert_eq!(normalize_level("1.8"), Some((8, "8".into())));
    assert_eq!(normalize_level("21"), Some((21, "21".into())));
    assert_eq!(normalize_level("1.8.0"), None);
    assert_eq!(normalize_level("x"), None);
}

#[test]
fn glob_set_semantics() {
    let g = GlobSet::new(&["javatests/*".into(), "*Test.java".into(), "*.kts".into(), "Foo.java".into()]);
    assert!(g.matches("javatests/a/B.java"));
    assert!(g.matches("x/FooTest.java"), "`*` crosses directories");
    assert!(g.matches("build.kts"));
    assert!(g.matches("a/b/Foo.java"));
    assert!(!g.matches("java/a/B.java"));
    let g = GlobSet::new(&["src/test/".into(), "a/*/it".into(), "b?/x".into()]);
    assert!(g.matches("src/test/java/A.java"));
    assert!(g.matches("a/q/r/it/X.java"));
    assert!(g.matches("b1/x/Y.java"));
    assert!(!g.matches("b12/x/Y.java"));
    assert!(!g.matches("src/main/A.java"));
    assert!(GlobSet::new(&["**".into()]).matches("any/thing"));
    assert!(GlobSet::new(&[]).is_empty());
    assert!(!GlobSet::new(&[]).matches("x"));
}

#[test]
fn wildcards() {
    let w = |p: &str, t: &str| wildcard_match(&p.chars().collect::<Vec<_>>(), &t.chars().collect::<Vec<_>>());
    assert!(w("a*", "abc"));
    assert!(w("*c", "abc"));
    assert!(w("a*b*c", "aXbYbZc"));
    assert!(w("a?c", "abc"));
    assert!(!w("a?c", "ac"));
    assert!(w("**", ""));
    assert!(!w("a", ""));
    assert!(!w("abc", "ab"));
}

#[test]
fn project_relative_paths() {
    assert_eq!(project_rel("a/b", ""), "a/b");
    assert_eq!(project_rel("sub/a", "sub/"), "a");
    assert_eq!(project_rel("other/a", "sub/x/"), "../../other/a");
    assert_eq!(view_path_to_ws("./a/b/", ""), Some("a/b".into()));
    assert_eq!(view_path_to_ws(".", "sub/"), None);
    assert_eq!(view_path_to_ws("a", "sub/"), Some("sub/a".into()));
    assert_eq!(view_path_to_ws("../x", ""), None);
}

#[test]
fn external_python_roots() {
    assert_eq!(external_repo_root("/ob/external/r/x/y.py", "r").as_deref(), Some("/ob/external/r"));
    assert_eq!(
        site_packages_dir("/ob/external/r/site-packages/a/b.py").as_deref(),
        Some("/ob/external/r/site-packages")
    );
    assert_eq!(site_packages_dir("/ob/external/r/a.py"), None);
    // a non-pip external library: its import roots below the repository root
    let s = vec![
        t("//py:a", "py_library").srcs(&["py/a.py"]).dep("@@lib//src:l").py(|_| {}).0,
        t("@@lib//src:l", "py_library").src(ext("lib", "src/pkg/m.py")).py(|p| p.imports = vec![".".into()]).0,
        t("@@lib2//:m", "py_library").src(ext("lib2", "m.py")).py(|_| {}).0,
    ];
    let mut s = s;
    s[0].deps.push(DepSummary { label: "@@lib2//:m".into(), kind: DepKind::Compile });
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let py = build(&f.inputs(), &BTreeMap::new()).python.unwrap();
    assert_eq!(py.extra_paths, vec!["bazel-bin", "/ob/external/lib/src", "/ob/external/lib2"]);
}

#[test]
fn local_python_repository_import_roots() {
    let s = vec![
        t("//py:a", "py_library").srcs(&["py/a.py"]).dep("@@loc+//p:l").py(|_| {}).0,
        t("@@loc+//p:l", "py_library").srcs(&["third_party/loc/p/l.py"]).py(|p| p.imports = vec![".".into()]).0,
        t("@@far+//:f", "py_library")
            .src(Place::Absolute("/elsewhere/far/f.py".into()))
            .py(|p| p.imports = vec!["x".into()])
            .0,
    ];
    let mut s = s;
    s[0].deps.push(DepSummary { label: "@@far+//:f".into(), kind: DepKind::Compile });
    let graph = TargetGraph::new(s, Roots::Bep(vec!["//py:a".into(), "@@loc+//p:l".into(), "@@far+//:f".into()]));
    let imported = graph.imported(-1);
    let mut r = resolver();
    r.local_repos.insert("loc+".into(), "/ws/third_party/loc".into());
    r.local_repos.insert("far+".into(), "/elsewhere/far".into());
    let view = gd_projectview::ProjectView::default();
    let inputs = ModelInputs { graph: &graph, imported: &imported, resolver: &r, view: &view };
    let py = build(&inputs, &BTreeMap::new()).python.unwrap();
    assert_eq!(py.extra_paths, vec!["third_party/loc/p", "bazel-bin", "/elsewhere/far/x"]);
}

#[test]
fn empty_graph_gives_empty_model() {
    let f = Fixture::new(Vec::new(), Vec::new(), -1);
    assert_eq!(build(&f.inputs(), &BTreeMap::new()), ProjectModel::default());
    assert!(package_reads_needed(&f.inputs()).is_empty());
}

#[test]
fn hostile_package_values_do_not_panic() {
    let f = Fixture::multilang();
    for (i, text) in
        gd_core::testutil::mutate("package com.example.multilang;\nclass X {}\n", 7, 300).iter().enumerate()
    {
        let packages = map(&[("proj/com/acme/proj/P.java", text), ("app/Legacy.java", &format!("{i}.{text}"))]);
        let m = build(&f.inputs(), &packages);
        assert!(m.java.unwrap().source_roots.len() < 20);
    }
}

#[test]
fn kotlin_stdlib_labels() {
    for (label, yes) in [
        ("@@rules_kotlin+//kotlin/compiler:kotlin-stdlib", true),
        ("@@rules_kotlin~//kotlin/compiler:annotations", true),
        ("@@io_bazel_rules_kotlin//kotlin/compiler:kotlin-stdlib-jdk8", true),
        ("@@rules_kotlin+//kotlin/compiler:kotlin-reflect", false),
        ("//kotlin/compiler:kotlin-stdlib", false),
        ("@@other//kotlin/compiler:kotlin-stdlib", false),
    ] {
        assert_eq!(is_kotlin_stdlib(&t(label, "kt_jvm_import").0), yes, "{label}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// 0.1.2: own output jars, version conflicts, excluded modules, kotlin-lsp modules (docs/research/jvm-spike.md)
// ---------------------------------------------------------------------------------------------------------------------

fn kt_lib(label: &str, files: &[&str], jar_name: &str) -> T {
    let pkg = label.trim_start_matches("//").split(':').next().unwrap_or_default().to_string();
    t(label, "kt_jvm_library").srcs(files).jvm(move |j| {
        j.kotlin = true;
        j.kt = Some(crate::reduce::KotlinSummary {
            language_version: Some("2.1".into()),
            api_version: Some("2.1".into()),
            opts: vec!["-Xlambdas=class".into(), "-jvm-target=21".into(), "-opt-in=kotlin.RequiresOptIn".into()],
            ..Default::default()
        });
        j.jars = vec![jar(
            Some(&format!("{BIN}/{pkg}/{jar_name}.jar")),
            Some(&format!("{BIN}/{pkg}/{jar_name}.abi.jar")),
            Some(&format!("{BIN}/{pkg}/{jar_name}-sources.jar")),
        )];
    })
}

fn mvn_jar(repo: &str, artifact: &str, version: &str) -> InfoSummary {
    let label = format!("@@rules_jvm_external++maven+{repo}//:com_google_guava_{artifact}");
    let dir = format!(
        "rules_jvm_external++maven+{repo}/v1/https/repo1.maven.org/maven2/com/google/guava/{artifact}/{version}"
    );
    t(&label, "jvm_import")
        .jars(vec![jar(
            Some(&format!("{BIN}/external/{dir}/processed_{artifact}-{version}.jar")),
            Some(&format!("{BIN}/external/{dir}/header_{artifact}-{version}.jar")),
            None,
        )])
        .0
}

/// The report's layout (jvm-spike.md §1): a Kotlin plugin with a test (`associates`), a mixed Kotlin/Java target on
/// the other Maven repository, a Java SPI, a Java tool.
fn teamcity() -> Vec<InfoSummary> {
    let guava = "@@rules_jvm_external++maven+maven//:com_google_guava_guava";
    let guava_tc = "@@rules_jvm_external++maven+maven_teamcity//:com_google_guava_guava";
    let mut test = kt_lib(
        "//plugins/server-base:server-baseTest",
        &["plugins/server-base/src/test/kotlin/com/acme/server/ServerBaseTest.kt"],
        "server-baseTest",
    )
    .dep("//plugins/server-base:server-base")
    .0;
    test.kind = "kt_jvm_test".into();
    if let Some(k) = test.jvm.as_mut().and_then(|j| j.kt.as_mut()) {
        k.associates = vec!["//plugins/server-base:server-base".into()];
    }
    vec![
        t("//shared/spi:shared-spi", "java_library")
            .srcs(&["shared/spi/src/main/java/com/acme/spi/Spi.java"])
            .dep(guava)
            .jars(vec![jar(Some(&format!("{BIN}/shared/spi/libshared-spi.jar")), None, None)])
            .0,
        kt_lib(
            "//plugins/server-base:server-base",
            &["plugins/server-base/src/main/kotlin/com/acme/server/ServerBase.kt"],
            "server-base",
        )
        .dep("//shared/spi:shared-spi")
        .dep(guava)
        .0,
        test,
        kt_lib(
            "//plugins/agent:agent",
            &[
                "plugins/agent/src/main/kotlin/com/acme/agent/Agent.kt",
                "plugins/agent/src/main/java/com/acme/agent/AgentJava.java",
            ],
            "agent",
        )
        .dep("//plugins/server-base:server-base")
        .dep(guava_tc)
        .0,
        t("//tools/javaonly:javaonly", "java_library")
            .srcs(&["tools/javaonly/src/main/java/com/acme/tools/Tool.java"])
            .dep("//plugins/server-base:server-base")
            .dep("//plugins/agent:agent")
            .dep(guava)
            .jvm(|_| {})
            .0,
        mvn_jar("maven", "guava", "32.0.1-jre"),
        mvn_jar("maven_teamcity", "guava", "33.4.8-android"),
    ]
}

fn teamcity_model(view: impl FnOnce(&mut gd_projectview::ProjectView)) -> (JvmModel, Vec<String>) {
    let s = teamcity();
    let roots = workspace_roots(&s);
    let mut f = Fixture::new(s, roots, -1);
    view(&mut f.view);
    let m = build(&f.inputs(), &BTreeMap::new());
    (m.java.unwrap(), m.warnings)
}

#[test]
fn own_output_jars_only_for_kotlin_targets_that_are_not_tests() {
    let (j, _) = teamcity_model(|_| {});
    let own: Vec<(&str, LibOrigin)> =
        j.libraries.iter().filter(|l| l.name.starts_with("//")).map(|l| (l.name.as_str(), l.origin)).collect();
    // Java targets are source roots; the Kotlin test target's jar has no dependents. Kotlin libraries stay: jdtls
    // reaches Kotlin classes only through them (jvm-spike.md §5: without them Java → Kotlin is unresolved).
    assert_eq!(
        own,
        vec![("//plugins/agent:agent", LibOrigin::Module), ("//plugins/server-base:server-base", LibOrigin::Module)]
    );
    assert!(j.libraries.iter().all(|l| !l.class_jar.contains("server-baseTest")));
}

#[test]
fn conflicting_versions_put_the_majority_version_first_and_warn() {
    let (j, warnings) = teamcity_model(|_| {});
    let guavas: Vec<&str> =
        j.libraries.iter().filter(|l| l.name.ends_with("//:com_google_guava_guava")).map(|l| l.name.as_str()).collect();
    // `maven`'s guava is reached by shared-spi, server-base, server-baseTest, agent and javaonly; `maven_teamcity`'s
    // by agent and javaonly.
    assert_eq!(
        guavas,
        vec![
            "@@rules_jvm_external++maven+maven//:com_google_guava_guava",
            "@@rules_jvm_external++maven+maven_teamcity//:com_google_guava_guava"
        ]
    );
    let w = warnings.iter().find(|w| w.contains("more than one version")).expect("conflict warning");
    assert!(w.contains("com_google_guava_guava") && w.contains("(5) before") && w.contains("(2)"), "{w}");
    // The downloaded jars, adjacent.
    let pos: Vec<usize> =
        j.libraries.iter().enumerate().filter(|(_, l)| l.name.ends_with("guava_guava")).map(|(i, _)| i).collect();
    assert_eq!(pos[1], pos[0] + 1);
    assert!(j.libraries[pos[1]].class_jar.ends_with("/33.4.8-android/guava-33.4.8-android.jar"));
}

#[test]
fn the_minority_version_wins_when_more_modules_use_it() {
    // Only other2:y uses `maven`'s guava; agent, javaonly (through agent) and other:x use `maven_teamcity`'s, which
    // therefore comes first although its label sorts later.
    let mut s = teamcity();
    for t in s.iter_mut().filter(|t| t.label == "//shared/spi:shared-spi" || t.label.ends_with(":server-base")) {
        t.deps.retain(|d| !d.label.ends_with("+maven//:com_google_guava_guava"));
    }
    if let Some(t) = s.iter_mut().find(|t| t.label == "//tools/javaonly:javaonly") {
        t.deps.retain(|d| !d.label.ends_with("+maven//:com_google_guava_guava"));
    }
    s.push(
        t("//other:x", "java_library")
            .srcs(&["other/java/com/acme/X.java"])
            .dep("@@rules_jvm_external++maven+maven_teamcity//:com_google_guava_guava")
            .jvm(|_| {})
            .0,
    );
    s.push(
        t("//other2:y", "java_library")
            .srcs(&["other2/java/com/acme/Y.java"])
            .dep("@@rules_jvm_external++maven+maven//:com_google_guava_guava")
            .jvm(|_| {})
            .0,
    );
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    let guavas: Vec<&str> =
        j.libraries.iter().filter(|l| l.name.ends_with("//:com_google_guava_guava")).map(|l| l.name.as_str()).collect();
    assert_eq!(guavas[0], "@@rules_jvm_external++maven+maven_teamcity//:com_google_guava_guava");
}

#[test]
fn artifact_keys() {
    assert_eq!(artifact_key("@@rules_jvm_external++maven+maven//:junit_junit"), "junit_junit");
    assert_eq!(artifact_key("@maven//:junit_junit"), "junit_junit");
    assert_eq!(artifact_key("@@r//some/pkg:x"), "@@r//some/pkg:x");
    assert_eq!(artifact_key("//java:lib"), "//java:lib");
    assert_eq!(artifact_key(KOTLIN_STDLIB_LIBRARY_NAME), "org_jetbrains_kotlin_kotlin_stdlib");
}

#[test]
fn a_module_in_an_excluded_directory_becomes_a_library() {
    // jvm-spike.md §7: `-shared` in the project view made shared-spi vanish (no root and no jar).
    let (j, _) = teamcity_model(|v| {
        v.directories = vec![
            gd_projectview::Excludable { value: ".".into(), excluded: false },
            gd_projectview::Excludable { value: "shared".into(), excluded: true },
        ]
    });
    assert!(j.source_roots.iter().all(|r| !r.path.starts_with("shared")));
    let spi = j.libraries.iter().find(|l| l.name == "//shared/spi:shared-spi").expect("shared-spi jar");
    assert_eq!(spi.origin, LibOrigin::Workspace);
    assert!(spi.class_jar.ends_with("libshared-spi.jar"));
    // kotlin-lsp: a library dependency instead of a module
    let sb = j.modules.iter().find(|m| m.name == "plugins.server-base").unwrap();
    assert!(sb.libraries.contains(&"//shared/spi:shared-spi".to_string()), "{sb:?}");
    assert!(!j.modules.iter().any(|m| m.name.starts_with("shared")));
}

#[test]
fn a_module_outside_the_project_root_becomes_a_library() {
    let s = teamcity();
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let opts = ModelOptions { package_prefix: "plugins/".into(), built: false, ..Default::default() };
    let j = build_with(&f.inputs(), &BTreeMap::new(), &opts).java.unwrap();
    assert!(j.libraries.iter().any(|l| l.name == "//shared/spi:shared-spi" && l.origin == LibOrigin::Workspace));
    let names: Vec<&str> = j.modules.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, vec!["plugins.agent", "plugins.server-base", "plugins.server-base.server-baseTest"]);
}

#[test]
fn kotlin_lsp_modules_per_source_root_with_transitive_dependencies() {
    let (j, _) = teamcity_model(|_| {});
    let names: Vec<&str> = j.modules.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "plugins.agent",
            "plugins.server-base",
            "plugins.server-base.server-baseTest",
            "shared.spi.shared-spi",
            "tools.javaonly"
        ]
    );
    let get = |n: &str| j.modules.iter().find(|m| m.name == n).unwrap();
    let agent = get("plugins.agent");
    assert_eq!(agent.roots, vec!["plugins/agent/src/main/java", "plugins/agent/src/main/kotlin"]);
    assert_eq!(agent.module_deps, vec!["plugins.server-base", "shared.spi.shared-spi"]);
    // stdlib absent in this graph; own (teamcity) guava before server-base's (maven) one
    assert_eq!(
        agent.libraries,
        vec![
            "@@rules_jvm_external++maven+maven_teamcity//:com_google_guava_guava",
            "@@rules_jvm_external++maven+maven//:com_google_guava_guava"
        ]
    );
    let opts = agent.kotlin.as_ref().unwrap();
    assert_eq!(opts.jvm_target.as_deref(), Some("21"));
    assert_eq!(opts.language_version.as_deref(), Some("2.1"));
    assert_eq!(opts.opt_in, vec!["kotlin.RequiresOptIn"]);
    assert!(opts.additional.is_empty(), "code-generation flags are dropped: {opts:?}");
    let test = get("plugins.server-base.server-baseTest");
    assert!(test.test);
    assert_eq!(test.friends, vec!["plugins.server-base"]);
    assert_eq!(test.module_deps, vec!["plugins.server-base", "shared.spi.shared-spi"]);
    let tool = get("tools.javaonly");
    assert!(tool.kotlin.is_none());
    assert_eq!(tool.module_deps, vec!["plugins.server-base", "plugins.agent", "shared.spi.shared-spi"]);
    // module output jars are never kotlin-lsp libraries
    assert!(j.modules.iter().flat_map(|m| &m.libraries).all(|l| !l.starts_with("//plugins")));
}

#[test]
fn targets_sharing_a_directory_are_one_module() {
    // fixtures/ws-multilang/kotlin: library and test in one directory (jvm-spike.md §2: two modules with one content
    // root lose the test's junit).
    let f = Fixture::multilang();
    let j = build(&f.inputs(), &packages_read()).java.unwrap();
    let kt = j.modules.iter().find(|m| m.name == "kotlin").expect("kotlin module");
    assert_eq!(kt.roots, vec!["kotlin"]);
    assert!(!kt.test, "library is not a test");
    assert_eq!(kt.libraries.first().map(String::as_str), Some(KOTLIN_STDLIB_LIBRARY_NAME));
    assert!(
        kt.libraries.iter().any(|l| l.ends_with("junit_junit"))
            && kt.libraries.iter().any(|l| l.ends_with("hamcrest_core"))
    );
    let java = j.modules.iter().find(|m| m.name == "java").expect("java module");
    assert!(java.kotlin.is_none());
    // Java only: modules too (java-analyzer's classpath worlds), without Kotlin settings; no workspace.json
    let f = Fixture::new(ws_multilang(), vec!["//java:binary".into()], -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    assert!(!j.kotlin_present && !j.modules.is_empty());
    assert!(j.modules.iter().all(|m| m.kotlin.is_none()));
}

#[test]
fn kotlin_option_parsing() {
    let k = crate::reduce::KotlinSummary {
        language_version: Some("1.9".into()),
        opts: vec![
            "-jvm-target".into(),
            "17".into(),
            "-Xcontext-receivers".into(),
            "-Xjsr305=strict".into(),
            "-Xsam-conversions=class".into(),
            "-opt-in=a.B,c.D".into(),
            "-api-version=1.8".into(),
        ],
        plugin_jars: vec!["/ob/p.jar".into()],
        plugin_options: vec!["plugin:org.jetbrains.kotlin.serialization:x=y".into()],
        ..Default::default()
    };
    let o = kotlin_opts(&k, (None, None));
    assert_eq!(o.jvm_target.as_deref(), Some("17"));
    assert_eq!(o.language_version.as_deref(), Some("1.9"));
    assert_eq!(o.api_version.as_deref(), Some("1.8"));
    assert_eq!(o.opt_in, vec!["a.B", "c.D"]);
    assert_eq!(o.additional, vec!["-Xcontext-receivers", "-Xjsr305=strict"]);
    assert_eq!(o.plugin_classpaths, vec!["/ob/p.jar"]);
}

#[test]
fn raw_repository_jars() {
    let r = resolver();
    assert_eq!(
        raw_repository_jar(&format!("{BIN}/external/rules_jvm_external++maven+maven/v1/a/b/1/header_b-1.jar"), &r)
            .as_deref(),
        Some("/ob/external/rules_jvm_external++maven+maven/v1/a/b/1/b-1.jar")
    );
    assert_eq!(raw_repository_jar(&format!("{BIN}/java/liblib-hjar.jar"), &r), None);
    assert_eq!(raw_repository_jar("/ob/external/r/lib/x.jar", &r), None);
    assert_eq!(raw_repository_jar(&format!("{BIN}/external/r/_ijar/x/x-ijar.jar"), &r), None);
    // Pinned (lock_file) layout, rules_jvm_external 6.8: the hub copies the download of its http_file repository.
    let hub = format!("{BIN}/external/rules_jvm_external++maven+maven/com/google/guava/guava/33.4.8-jre");
    let dl = "/ob/external/rules_jvm_external++maven+com_google_guava_guava_33_4_8_jre/file/v1/com/google/guava/guava/\
              33.4.8-jre/guava-33.4.8-jre.jar";
    for f in ["header_guava-33.4.8-jre.jar", "processed_guava-33.4.8-jre.jar", "guava-33.4.8-jre.jar"] {
        assert_eq!(raw_repository_jar(&format!("{hub}/{f}"), &r).as_deref(), Some(dl), "{f}");
    }
    assert_eq!(
        raw_repository_jar(&format!("{hub}/guava-33.4.8-jre-sources.jar"), &r).as_deref(),
        Some(
            "/ob/external/rules_jvm_external++maven+com_google_guava_guava_sources_33_4_8_jre/file/v1/com/google/guava/\
             guava/33.4.8-jre/guava-33.4.8-jre-sources.jar"
        )
    );
    // Bazel 7 separators; WORKSPACE (no prefix).
    assert_eq!(
        raw_repository_jar(&format!("{BIN}/external/rules_jvm_external~~maven~maven_teamcity/commons-io/commons-io/2.18.0/header_commons-io-2.18.0.jar"), &r)
            .as_deref(),
        Some("/ob/external/rules_jvm_external~~maven~commons_io_commons_io_2_18_0/file/v1/commons-io/commons-io/2.18.0/commons-io-2.18.0.jar")
    );
    assert_eq!(
        raw_repository_jar(&format!("{BIN}/external/maven/org/x/a/1.0/a-1.0.jar"), &r).as_deref(),
        Some("/ob/external/org_x_a_1_0/file/v1/org/x/a/1.0/a-1.0.jar")
    );
    // An external java_library is not an artifact.
    assert_eq!(raw_repository_jar(&format!("{BIN}/external/protobuf+/java/core/libcore-hjar.jar"), &r), None);
    assert_eq!(raw_repository_jar(&format!("{BIN}/external/foo+/a/b/c/libc-hjar.jar"), &r), None);
}

/// Runtime finding (kotlin-lsp on the report's layout): a Kotlin target that reaches rules_kotlin's stdlib as an
/// ordinary dependency named the jar after the stdlib label, so no module listed the stdlib ("Unresolved reference
/// 'listOf'").
#[test]
fn the_stdlib_reached_as_a_dependency_keeps_its_library_name() {
    let stdlib = "@@rules_kotlin+//kotlin/compiler:kotlin-stdlib";
    let s = vec![
        kt_lib("//a:a", &["a/src/main/kotlin/com/a/A.kt"], "a").dep(stdlib).0,
        t(stdlib, "kt_jvm_import")
            .jvm(|j| {
                j.kotlin = true;
                j.jars = vec![jar(
                    Some("/ob/external/k/lib/kotlin-stdlib.jar"),
                    None,
                    Some("/ob/external/k/lib/kotlin-stdlib-sources.jar"),
                )];
            })
            .0,
    ];
    let roots = workspace_roots(&s);
    let f = Fixture::new(s, roots, -1);
    let j = build(&f.inputs(), &BTreeMap::new()).java.unwrap();
    let std: Vec<(&str, LibOrigin)> = j
        .libraries
        .iter()
        .filter(|l| l.class_jar.ends_with("kotlin-stdlib.jar"))
        .map(|l| (l.name.as_str(), l.origin))
        .collect();
    assert_eq!(std, vec![(KOTLIN_STDLIB_LIBRARY_NAME, LibOrigin::Stdlib)]);
    assert_eq!(j.modules[0].libraries, vec![KOTLIN_STDLIB_LIBRARY_NAME]);
}
