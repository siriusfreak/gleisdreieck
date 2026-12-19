//! Language-server-facing project model (WP8c, docs/DESIGN.md §2.4.10 `model`, §4.2.6; verify-project-model.md
//! §b–§c); serde.
//!
//! The model is a *flat* description of the workspace for servers that read files: one Eclipse project (jdtls), one
//! `pyrightconfig.json`, Go package data. It is computed from the reduced infos of the graph in two phases so that the
//! engine can time-slice file reads (S8b): [`package_reads_needed`] names the few files whose `package` declaration
//! decides a source root, [`build`] computes the model from what could be read.
//!
//! Ported behaviour (hirschgarten-sync.md §9.3–§9.5):
//! - JVM modules are the imported JVM targets of the workspace (HG `JavaBazelWorkspaceImporter`: imported targets at
//!   `import_depth`); everything else they depend on becomes a library (HG `JvmBuildTargetResolver`).
//! - Source roots are package roots, as Eclipse needs them: the `rules_java` conventional root first (HG
//!   `BazelConventionalRoots.javaRootIndex`, a copy of `_java_segments`), otherwise the directory minus the declared
//!   `package` (HG `JvmPackageNameParser`). Test roots: HG `isTestTarget` and `test_sources` (`ProjectViewGlobSet`).
//! - Python: import roots of the `imports` attribute, `bazel-bin`, `site-packages` of external dependencies, the
//!   interpreter of the first target that has one (HG `BazelPythonWorkspaceImporter`).
//! - Go: one package per import path, `go_test` inheriting the import path of its `embed` (HG `GoWorkspaceImporter`).
//!
//! Paths in the model are **workspace-relative** (or absolute for files outside the workspace); `gd-model-writers`
//! rebases them when the project root lies below the workspace root.

use crate::paths::Place;
use crate::reduce::{DepKind, InfoSummary, JarSummary};
use crate::{graph, paths};
use gd_core::paths as p;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// The project model handed to the writers (`gd-model-writers`) and persisted in the snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ProjectModel {
    /// JVM model (Java/Kotlin/Scala); `None` when no imported workspace target is a JVM target.
    pub java: Option<JvmModel>,
    /// Python model; `None` when no imported workspace target is a Python target.
    pub python: Option<PyModel>,
    /// Go model; `None` when no imported workspace target is a Go target.
    pub go: Option<GoModel>,
    /// Workspace-relative directories excluded by the project view (`-dir` entries of `directories:`), sorted.
    pub excluded_dirs: Vec<String>,
    /// Human-readable remarks about guesses the model had to make (bounded: one line per kind of problem).
    pub warnings: Vec<String>,
    /// rules_go's packages driver for gopls (DESIGN.md A22): set by the sync when the workspace uses Go
    /// ([`crate::rulesets::go_driver`]); `None` otherwise. Absent in snapshots of 0.1.1 and earlier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_driver: Option<GoDriver>,
}

/// One Eclipse source folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct SourceRoot {
    /// Workspace-relative directory (`""` = the workspace root).
    pub path: String,
    /// Every source file below this root belongs to test targets only (or matches `test_sources`).
    pub test: bool,
    /// Eclipse exclusion patterns relative to `path`, each a directory with a trailing `/` (`"sub/"`): nested source
    /// roots and excluded directories. Sorted.
    pub excluding: Vec<String>,
    /// Generated sources materialised under `.bazelbsp/gensrc/` (docs/DESIGN-v4-lsp.md §2.1): `.classpath` marks
    /// them `ignore_optional_problems`, `workspace.json` `"generated": true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generated: bool,
}

/// Where a library jar comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum LibOrigin {
    /// A target of another repository (Maven artifacts, `java_import` of a fetched repository, …).
    #[default]
    External,
    /// A main-repository target that is not a module: beyond `import_depth`, in a directory the project view
    /// excludes, or outside the project root.
    Workspace,
    /// The output jar of a module whose classes jdtls cannot see from its sources (Kotlin, Scala, generated sources;
    /// [`module_needs_output_jar`]). `.classpath` only: kotlin-lsp reads those modules' sources.
    Module,
    /// Annotation-processing output of a module (`<label>_generated`).
    Generated,
    /// rules_kotlin's standard library ([`KOTLIN_STDLIB_LIBRARY_NAME`]).
    Stdlib,
}

impl LibOrigin {
    fn is_external(&self) -> bool {
        *self == LibOrigin::External
    }
}

/// One jar on the classpath.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmLibrary {
    /// Display label of the target that provides the jar (`<label>_generated` for annotation-processing output,
    /// [`KOTLIN_STDLIB_LIBRARY_NAME`] for the Kotlin standard library).
    pub name: String,
    /// Absolute class jar.
    pub class_jar: String,
    /// Absolute source jar.
    pub source_jar: Option<String>,
    /// Where the jar comes from (absent = [`LibOrigin::External`]).
    #[serde(default, skip_serializing_if = "LibOrigin::is_external")]
    pub origin: LibOrigin,
}

/// Kotlin compiler settings of a module (kotlin-lsp `kotlinSettings.compilerArguments`), from `kotlinc_opts`,
/// the language/API version and the compiler plugins of its first Kotlin target.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct KotlinOpts {
    /// `-jvm-target` (`"1.8"`, `"21"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jvm_target: Option<String>,
    /// `-language-version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_version: Option<String>,
    /// `-api-version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    /// `-opt-in` markers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opt_in: Vec<String>,
    /// Absolute compiler plugin jars.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_classpaths: Vec<String>,
    /// `plugin:<id>:<key>=<value>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_options: Vec<String>,
    /// `-X` flags that change what the compiler accepts ([`ANALYSIS_X_FLAGS`]); code-generation flags are dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional: Vec<String>,
}

/// One kotlin-lsp module (`workspace.json`, docs/research/jvm-spike.md §4): the imported JVM targets that share source
/// roots (IntelliJ keeps one owner per content root, so targets of one directory are merged).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmModule {
    /// Unique module name (package path with `.`, plus the target name when a package holds several modules).
    pub name: String,
    /// Workspace-relative source roots (paths of [`JvmModel::source_roots`]), sorted.
    pub roots: Vec<String>,
    /// Every target of the module is a test target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub test: bool,
    /// Every module reachable over compile edges (kotlin-lsp does not follow module dependencies transitively, so
    /// the closure is listed), nearest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub module_deps: Vec<String>,
    /// Names of [`JvmModel::libraries`] reachable over compile edges, in classpath order: the Kotlin standard library
    /// first (Kotlin modules), then nearest first, so the module's own versions win. Module output jars are not
    /// listed (their sources are modules).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub libraries: Vec<String>,
    /// Modules of `associates` (their `internal` declarations are visible).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub friends: Vec<String>,
    /// Compiler settings when the module has Kotlin targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kotlin: Option<KotlinOpts>,
    /// Every root of the module is generated (`gen.<name>` modules of materialised generated sources).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generated: bool,
    /// The Java language level of the module (`"21"`): from its javacopts, else the Java toolchain's
    /// `source_version` (kotlin-lsp `javaSettings.languageLevelId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_level: Option<String>,
}

/// The JVM part of the model (one Eclipse project; per-target modules for kotlin-lsp).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmModel {
    /// Sorted by path.
    pub source_roots: Vec<SourceRoot>,
    /// One entry per class jar, in classpath order: sorted by name, except that the versions of one artifact
    /// ([`artifact_key`]) are adjacent with the one most modules depend on first ([`order_libraries`]).
    pub libraries: Vec<JvmLibrary>,
    /// Highest Java language level of the modules, normalised (`"8"`, `"11"`, `"21"`).
    pub java_level: Option<String>,
    /// Absolute JDK home of the Java toolchain (the most frequent one).
    pub jdk_home: Option<String>,
    /// Some module is a Kotlin target or has Kotlin sources.
    pub kotlin_present: bool,
    /// Modules (kotlin-lsp `workspace.json` when [`JvmModel::kotlin_present`], java-analyzer worlds; sorted by
    /// name). Absent in snapshots of 0.1.1; Java-only models have them since 0.1.4.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<JvmModule>,
}

/// The Python part of the model (`pyrightconfig.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct PyModel {
    /// Import roots: workspace-relative directories first (sorted), then `bazel-bin` entries, then absolute
    /// directories of external packages (sorted).
    pub extra_paths: Vec<String>,
    /// Absolute interpreter.
    pub interpreter: Option<String>,
    /// pyright `exclude` patterns: [`PYRIGHT_DEFAULT_EXCLUDE`] then the excluded directories (workspace-relative).
    pub exclude: Vec<String>,
}

/// How `.bazelbsp/gopackagesdriver.sh` runs rules_go's packages driver (`gd_model_writers::go`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GoDriver {
    /// Apparent name of rules_go's repository in the root module (`rules_go`, `io_bazel_rules_go`).
    pub rules_go: String,
    /// The project view's `bazel_binary` as an absolute path (or `~/…`); `None` = `bazel` from `PATH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bazel: Option<String>,
    /// The project view's included directories, relative to the project root ([`crate::rulesets::go_load_dirs`]):
    /// gopls' `./...` is narrowed to them; empty = the whole workspace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
}

/// The Go part of the model (data only: gopls is configured through `GOPACKAGESDRIVER`, verify-project-model §d).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GoModel {
    /// `(import path, files)`: workspace-relative `.go` files, both sorted.
    pub packages: Vec<(String, Vec<String>)>,
    /// Absolute GOROOT.
    pub goroot: Option<String>,
}

/// The inputs of the model: the graph of S8, the imported set at `import_depth`, the path resolver and the project
/// view.
#[derive(Debug, Clone, Copy)]
pub struct ModelInputs<'a> {
    /// The target graph of S8 (all infos of the sync).
    pub graph: &'a graph::TargetGraph,
    /// `graph.imported(view.import_depth)`: the targets that are modules; other JVM deps become libraries.
    pub imported: &'a BTreeSet<String>,
    /// The resolver the summaries were reduced with (workspace root, local repositories).
    pub resolver: &'a paths::PathResolver,
    /// The project view (`directories:` exclusions, `test_sources:`).
    pub view: &'a gd_projectview::ProjectView,
}

/// Options of [`build_with`] that [`ModelInputs`] does not carry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ModelOptions {
    /// `""`, or `"sub/"` when the project root lies below the workspace root: project-view paths (`directories:`,
    /// `test_sources:`) are project-relative and get this prefix.
    pub package_prefix: String,
    /// The sync built the targets (`intellij-build` output group, "Build and Sync"): libraries use the class jar
    /// (`binary_jars[0]`). Otherwise they use the interface jar (`interface_jars[0]`, the header jar an ordinary
    /// `bazel build` of the dependents leaves behind); either falls back to the other (DESIGN.md §4.2.6, [U-12]).
    pub built: bool,
    /// Materialised generated sources (daemon only, D33; empty in the in-IDE engine): a target with a directory is
    /// a source root instead of a built jar; the Kotlin toolchain API versions.
    pub gensrc: crate::gensrc::GensrcIndex,
}

/// Upper bound of [`package_reads_needed`] (DESIGN.md §4.2.2 S8b: ≤ 2 000 reads per sync).
pub const MAX_PACKAGE_READS: usize = 2_000;

/// pyright `exclude` defaults (DESIGN.md §4.2.6).
pub const PYRIGHT_DEFAULT_EXCLUDE: [&str; 5] = ["**/node_modules", "**/__pycache__", "**/.*", "bazel-*", ".bazelbsp"];

/// Name of the Kotlin standard-library entries (HG `KOTLIN_STDLIB_LIBRARY_NAME`).
pub const KOTLIN_STDLIB_LIBRARY_NAME: &str = "rules_kotlin_kotlin-stdlibs";

/// HG `Constants.JVM_LANGUAGES_EXTENSIONS`.
const JVM_EXTENSIONS: [&str; 3] = ["java", "kt", "scala"];

/// HG `JvmBuildTargetResolver.wellKnownTargetKinds`.
const WELL_KNOWN_JVM_KINDS: [&str; 14] = [
    "java_library",
    "java_binary",
    "java_test",
    "kt_jvm_library",
    "kt_jvm_binary",
    "kt_jvm_test",
    "jvm_library",
    "_jvm_library_jps",
    "jvm_resources",
    "_resourcegroup_jps",
    "scala_library",
    "scala_binary",
    "scala_test",
    "intellij_plugin_debug_target",
];

// ---------------------------------------------------------------------------------------------------------------------
// Package declarations
// ---------------------------------------------------------------------------------------------------------------------

/// Port of HG `JvmPackageNameParser.findPackage`: the name of the first line matching `^\s*package\s+([\p{L}0-9_.]+)`
/// (Java `package a.b;`, Kotlin `package a.b`); with `chained` (Scala) all declarations joined with `.`. `None` when
/// the text declares no package. Comments, string literals and annotations are not taken into account (as in HG).
pub fn parse_package(text: &str, chained: bool) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut found: Vec<&str> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("package") else { continue };
        let after = rest.trim_start();
        if after.len() == rest.len() {
            continue; // `\s+` required: `packages`, `package;`
        }
        let end = after.find(|c: char| !(c.is_alphabetic() || c.is_ascii_digit() || c == '_' || c == '.'));
        let name = match end {
            Some(i) => after.get(..i).unwrap_or_default(),
            None => after,
        };
        // Scala `package object x` declares members of `x`, not the file's package.
        if name.is_empty() || (chained && name == "object") {
            continue;
        }
        if !chained {
            return Some(name.to_string());
        }
        found.push(name);
    }
    if found.is_empty() { None } else { Some(found.join(".")) }
}

/// A value of the `packages` map of [`build`]: a package name (`""` = default package) or the text of the file.
fn package_value(v: &str, chained: bool) -> Option<String> {
    let t = v.trim();
    let is_name = t.chars().all(|c| c.is_alphabetic() || c.is_ascii_digit() || c == '_' || c == '.');
    if is_name {
        return Some(t.trim_matches('.').to_string());
    }
    // File text: no declaration means the default package.
    Some(parse_package(v, chained).unwrap_or_default())
}

// ---------------------------------------------------------------------------------------------------------------------
// Conventional roots
// ---------------------------------------------------------------------------------------------------------------------

const JAVA_ROOTS: [&str; 4] = ["java", "javatests", "src", "testsrc"];
const NESTED_JAVA_ROOTS: [&str; 2] = ["java", "javatests"];
const TOP_LEVEL_PACKAGES: [&str; 3] = ["com", "org", "net"];
const MAVEN_SOURCE_SETS: [&str; 2] = ["main", "test"];
/// HG has `java`, `resources`; DESIGN.md §4.2.6 adds the Maven Kotlin layout (`src/main/kotlin`), and Scala likewise.
const MAVEN_SOURCE_ROOTS: [&str; 4] = ["java", "kotlin", "scala", "resources"];

fn maven_root_index(segments: &[&str], src: usize) -> Option<usize> {
    let set = segments.get(src + 1)?;
    let root = segments.get(src + 2)?;
    (MAVEN_SOURCE_SETS.contains(set) && MAVEN_SOURCE_ROOTS.contains(root)).then_some(src + 2)
}

/// Port of HG `BazelConventionalRoots.javaRootIndex` (a copy of `rules_java` `_java_segments`): the index of the Java
/// root in the segments of a repository-relative file path, `None` when there is none. Examples: `java/com/foo/Foo.java`
/// → `java`; `svc/src/main/java/com/foo/Foo.java` → `java`; `app/src/com/foo/Foo.java` → `src`.
pub fn java_root_index(segments: &[&str]) -> Option<usize> {
    let first = segments.iter().position(|s| JAVA_ROOTS.contains(s))?;
    let first_is_src = segments.get(first) == Some(&"src");
    // a `java`, `javatests` or `testsrc` root below other directories is final
    if first != 0 && !first_is_src {
        return Some(first);
    }
    // `src` and a root at the start can hold the real root deeper: the first nested root below them
    let last = segments.len().saturating_sub(1);
    let nested = (first + 1..last).find(|&i| match segments.get(i) {
        Some(&"src") => true,
        Some(s) if NESTED_JAVA_ROOTS.contains(s) => first_is_src,
        _ => false,
    });
    // a Maven layout at a `src` root wins over a nested root
    let first_maven = if first_is_src { maven_root_index(segments, first) } else { None };
    let Some(nested) = nested else { return Some(first_maven.unwrap_or(first)) };
    if segments.get(nested + 1).is_some_and(|s| TOP_LEVEL_PACKAGES.contains(s)) {
        Some(first_maven.unwrap_or(nested))
    } else if segments.get(nested) == Some(&"src") {
        Some(maven_root_index(segments, nested).unwrap_or(first))
    } else {
        Some(first_maven.unwrap_or(first))
    }
}

/// The conventional root directory of the files of `dir` (workspace-relative), if any.
fn conventional_root(dir: &str) -> Option<String> {
    let mut segments: Vec<&str> = if dir.is_empty() { Vec::new() } else { dir.split('/').collect() };
    segments.push("File.java"); // HG passes the file's segments; the file name never is a root
    let i = java_root_index(&segments)?;
    Some(segments.get(..=i).unwrap_or_default().join("/"))
}

/// The package root of `dir` whose files declare `pkg`; `None` when the directory does not end with the package path.
fn root_from_package(dir: &str, pkg: &str) -> Option<String> {
    if pkg.is_empty() {
        return Some(dir.to_string());
    }
    let pkg_path = pkg.replace('.', "/");
    if dir == pkg_path {
        return Some(String::new());
    }
    dir.strip_suffix(pkg_path.as_str()).and_then(|r| r.strip_suffix('/')).map(str::to_string)
}

/// Convention fallback without a package declaration: the directory above the first `com`/`org`/`net` segment, else
/// the directory itself.
fn root_by_convention(dir: &str) -> String {
    let segments: Vec<&str> = if dir.is_empty() { Vec::new() } else { dir.split('/').collect() };
    match segments.iter().position(|s| TOP_LEVEL_PACKAGES.contains(s)) {
        Some(i) => segments.get(..i).unwrap_or_default().join("/"),
        None => dir.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// test_sources globs (HG `ProjectViewGlobSet`)
// ---------------------------------------------------------------------------------------------------------------------

/// Port of HG `ProjectViewGlobSet.of(projectRoot, test_sources)`; matches project-relative paths.
#[derive(Debug, Default)]
struct GlobSet {
    all: bool,
    filenames: HashSet<String>,
    extensions: HashSet<String>,
    directories: Vec<String>,
    matchers: Vec<Vec<char>>,
}

fn has_wildcards(s: &str) -> bool {
    s.contains(['*', '?'])
}

impl GlobSet {
    fn new(patterns: &[String]) -> Self {
        let mut g = GlobSet::default();
        for pattern in patterns.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            if pattern == "*" || pattern == "**" {
                g.all = true;
            } else if !pattern.contains('/') && !has_wildcards(pattern) {
                g.filenames.insert(pattern.to_string());
            } else if let Some(ext) = pattern.strip_prefix("*.").filter(|e| !pattern.contains('/') && !has_wildcards(e))
            {
                g.extensions.insert(ext.to_string());
            } else if pattern.trim_end_matches('*').ends_with('/') && !has_wildcards(pattern.trim_end_matches('*')) {
                g.directories.push(p::normalize(pattern.trim_end_matches('*')));
            } else {
                let base = pattern.trim_end_matches('*').trim_end_matches('/');
                g.matchers.push(format!("{base}*").chars().collect());
            }
        }
        g
    }

    fn is_empty(&self) -> bool {
        !self.all
            && self.filenames.is_empty()
            && self.extensions.is_empty()
            && self.directories.is_empty()
            && self.matchers.is_empty()
    }

    fn matches(&self, rel: &str) -> bool {
        if self.all {
            return true;
        }
        if self.directories.iter().any(|d| p::is_within(d, rel)) {
            return true;
        }
        let name = p::file_name(rel);
        if self.filenames.contains(name) {
            return true;
        }
        if let Some((_, ext)) = name.rsplit_once('.')
            && self.extensions.contains(ext)
        {
            return true;
        }
        let text: Vec<char> = rel.chars().collect();
        self.matchers.iter().any(|m| wildcard_match(m, &text))
    }
}

/// IntelliJ wildcard matching of a whole string: `*` = any sequence (also `/`), `?` = one character.
fn wildcard_match(pattern: &[char], text: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < text.len() {
        match pattern.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || Some(&c) == text.get(ti) => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern.get(pi..).unwrap_or_default().iter().all(|&c| c == '*')
}

// ---------------------------------------------------------------------------------------------------------------------
// Scan of the JVM modules
// ---------------------------------------------------------------------------------------------------------------------

fn extension(path: &str) -> &str {
    p::file_name(path).rsplit_once('.').map_or("", |(_, e)| e)
}

fn is_jvm_source(path: &str) -> bool {
    JVM_EXTENSIONS.contains(&extension(path))
}

/// HG `isTestTarget`: `testonly` or a test rule.
fn is_test_target(t: &InfoSummary) -> bool {
    t.testonly || t.is_test()
}

/// A JVM module: an imported JVM target with workspace sources or in the main repository.
fn is_jvm_module(t: &InfoSummary, imported: &BTreeSet<String>) -> bool {
    t.jvm.is_some()
        && (!t.external || t.srcs.iter().any(|s| matches!(s, Place::Workspace(f) if is_jvm_source(f))))
        && imported.contains(&t.label)
}

/// Aggregate of the files of one directory without conventional root.
#[derive(Debug, Default)]
struct AmbiguousDir {
    /// Some file of the directory belongs to a non-test target and does not match `test_sources`.
    prod: bool,
    /// The file whose package is read: the first `.java` file, else the first file (lexicographic).
    representative: String,
    representative_is_java: bool,
    has_java: bool,
}

#[derive(Debug, Default)]
struct JvmScan {
    /// Conventional root → some file below it is a production file.
    conventional: BTreeMap<String, bool>,
    ambiguous: BTreeMap<String, AmbiguousDir>,
    any_module: bool,
}

fn scan_jvm(inputs: &ModelInputs, tests: &GlobSet, prefix: &str) -> JvmScan {
    let mut scan = JvmScan::default();
    let mut conv_cache: HashMap<String, Option<String>> = HashMap::new();
    for t in inputs.graph.iter().filter(|t| is_jvm_module(t, inputs.imported)) {
        scan.any_module = true;
        let target_test = is_test_target(t);
        for file in t.srcs.iter().filter_map(Place::workspace_rel).filter(|f| is_jvm_source(f)) {
            let prod = !target_test && !(!tests.is_empty() && tests.matches(&project_rel(file, prefix)));
            let dir = p::parent(file).unwrap_or_default();
            let root = conv_cache.entry(dir.to_string()).or_insert_with(|| conventional_root(dir));
            if let Some(root) = root {
                *scan.conventional.entry(root.clone()).or_default() |= prod;
                continue;
            }
            let is_java = extension(file) == "java";
            let a = scan.ambiguous.entry(dir.to_string()).or_insert_with(|| AmbiguousDir {
                representative: file.to_string(),
                representative_is_java: is_java,
                ..AmbiguousDir::default()
            });
            a.prod |= prod;
            a.has_java |= is_java;
            let better = (is_java && !a.representative_is_java)
                || (is_java == a.representative_is_java && file < a.representative.as_str());
            if better {
                a.representative = file.to_string();
                a.representative_is_java = is_java;
            }
        }
    }
    scan
}

/// `ws_rel` relative to the project root (`prefix` = `""` or `"sub/"`); paths outside it keep their `../` form.
fn project_rel(ws_rel: &str, prefix: &str) -> String {
    let pre = prefix.trim_end_matches('/');
    if pre.is_empty() {
        return ws_rel.to_string();
    }
    match p::strip_root(pre, ws_rel) {
        Some(r) => r.to_string(),
        None => {
            let ups = pre.split('/').filter(|s| !s.is_empty()).count();
            format!("{}{ws_rel}", "../".repeat(ups))
        }
    }
}

/// A project-relative path of the project view as a workspace-relative path (`None` for the root itself).
fn view_path_to_ws(path: &str, prefix: &str) -> Option<String> {
    let rel = p::normalize(path.trim());
    if rel == "." {
        return None;
    }
    let ws = p::join(prefix.trim_end_matches('/'), &rel);
    if ws == "." || ws.is_empty() || ws.starts_with("..") || ws.starts_with('/') { None } else { Some(ws) }
}

/// Phase 1 (DESIGN.md §2.4.10): workspace-relative Java/Kotlin/Scala files whose `package` declaration decides a
/// source root — one representative file (a `.java` file when there is one) per directory of module sources that has
/// no `rules_java` conventional root; sorted, at most [`MAX_PACKAGE_READS`].
pub fn package_reads_needed(inputs: &ModelInputs) -> Vec<String> {
    let scan = scan_jvm(inputs, &GlobSet::default(), "");
    let mut out: Vec<String> = scan.ambiguous.into_values().map(|a| a.representative).collect();
    out.sort();
    out.truncate(MAX_PACKAGE_READS);
    out
}

/// Phase 2 (DESIGN.md §2.4.10) with default [`ModelOptions`] (project root = workspace root, no "Build and Sync").
pub fn build(inputs: &ModelInputs, packages: &BTreeMap<String, String>) -> ProjectModel {
    build_with(inputs, packages, &ModelOptions::default())
}

/// Phase 2: the model, given the package declarations that could be read. `packages` maps workspace-relative files
/// (normally those of [`package_reads_needed`]) to their package name (`""` = default package; [`parse_package`]),
/// or to the file text, which is then parsed. A directory without an entry falls back to convention.
pub fn build_with(inputs: &ModelInputs, packages: &BTreeMap<String, String>, opts: &ModelOptions) -> ProjectModel {
    let prefix = opts.package_prefix.as_str();
    let excluded_dirs: Vec<String> = inputs
        .view
        .directories
        .iter()
        .filter(|d| d.excluded)
        .filter_map(|d| view_path_to_ws(&d.value, prefix))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut warnings = Vec::new();
    let java = build_jvm(inputs, packages, opts, &excluded_dirs, &mut warnings);
    let python = build_python(inputs, &excluded_dirs);
    let go = build_go(inputs);
    ProjectModel { java, python, go, excluded_dirs, warnings, go_driver: None }
}

// ---------------------------------------------------------------------------------------------------------------------
// JVM
// ---------------------------------------------------------------------------------------------------------------------

/// The package of an ambiguous directory from `packages`: the representative's entry, else any file directly in it.
fn dir_package(dir: &str, a: &AmbiguousDir, packages: &BTreeMap<String, String>) -> Option<String> {
    if let Some(v) = packages.get(&a.representative) {
        return package_value(v, a.representative.ends_with(".scala"));
    }
    let start = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    packages
        .range(start.clone()..)
        .take_while(|(k, _)| k.starts_with(&start))
        .find(|(k, _)| k.get(start.len()..).is_some_and(|rest| !rest.contains('/') && is_jvm_source(rest)))
        .and_then(|(k, v)| package_value(v, k.ends_with(".scala")))
}

fn examples(v: &[String]) -> String {
    let shown: Vec<String> = v.iter().take(3).map(|s| format!("`{s}`")).collect();
    let more = if v.len() > 3 { format!(" and {} more", v.len() - 3) } else { String::new() };
    format!("{}{more}", shown.join(", "))
}

fn source_roots(
    inputs: &ModelInputs,
    packages: &BTreeMap<String, String>,
    prefix: &str,
    excluded_dirs: &[String],
    warnings: &mut Vec<String>,
) -> (Vec<SourceRoot>, bool) {
    let tests = GlobSet::new(&inputs.view.test_sources);
    let scan = scan_jvm(inputs, &tests, prefix);
    let mut roots: BTreeMap<String, bool> = scan.conventional; // root → prod
    let mut mismatched: Vec<String> = Vec::new();
    let mut guessed: Vec<String> = Vec::new();
    for (dir, a) in &scan.ambiguous {
        let root = match dir_package(dir, a, packages) {
            Some(pkg) => match root_from_package(dir, &pkg) {
                Some(r) => r,
                None => {
                    // Kotlin and Scala do not tie packages to directories; Java does (jdtls reports the file).
                    if a.has_java {
                        mismatched.push(format!("{dir} ({pkg})"));
                    }
                    dir.clone()
                }
            },
            None => {
                guessed.push(dir.clone());
                root_by_convention(dir)
            }
        };
        *roots.entry(root).or_default() |= a.prod;
    }
    if !mismatched.is_empty() {
        warnings.push(format!(
            "{} Java source directories declare a package that does not match their location ({}); they are used \
             as source roots as they are",
            mismatched.len(),
            examples(&mismatched)
        ));
    }
    if !guessed.is_empty() {
        warnings.push(format!(
            "the package declarations of {} source directories could not be read ({}); their source roots were \
             guessed by convention",
            guessed.len(),
            examples(&guessed)
        ));
    }
    // Roots inside excluded directories are dropped; excluded directories inside roots are excluded from them.
    roots.retain(|r, _| !excluded_dirs.iter().any(|e| p::is_within(e, r)));
    let nested = nested_children(&roots, excluded_dirs);
    let out = roots
        .iter()
        .map(|(root, prod)| {
            let excluding = nested
                .get(root.as_str())
                .into_iter()
                .flatten()
                .filter_map(|c| p::strip_root(root, c))
                .filter(|r| !r.is_empty())
                .map(|r| format!("{r}/"))
                .collect();
            SourceRoot { path: root.clone(), test: !prod, excluding, generated: false }
        })
        .collect();
    (out, scan.any_module)
}

/// For every source root, the outermost other roots and excluded directories strictly below it (sorted): each
/// candidate belongs to its nearest ancestor root, unless an excluded directory lies in between. Walking the ancestors
/// keeps this linear in the number of roots (times the path depth); a pairwise comparison took seconds for 20 000
/// Maven-layout modules.
fn nested_children<'a>(
    roots: &'a BTreeMap<String, bool>,
    excluded_dirs: &'a [String],
) -> HashMap<&'a str, Vec<&'a str>> {
    let root_set: HashSet<&str> = roots.keys().map(String::as_str).collect();
    let excluded_set: HashSet<&str> = excluded_dirs.iter().map(String::as_str).collect();
    let mut out: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for c in root_set.iter().chain(excluded_set.iter()).copied().filter(|c| !c.is_empty()) {
        let mut cur = c;
        loop {
            let anc = p::parent(cur).unwrap_or_default();
            if root_set.contains(anc) {
                out.entry(anc).or_default().insert(c);
                break;
            }
            if anc.is_empty() || excluded_set.contains(anc) {
                break;
            }
            cur = anc;
        }
    }
    out.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect()
}

/// The class jar of a jar triple per [`ModelOptions::built`]; `empty.jar` placeholders are skipped (HG
/// `isEmptyJarList`).
fn pick_jar(j: &JarSummary, built: bool) -> Option<&String> {
    let jar = if built {
        j.class_jar.as_ref().or(j.interface_jar.as_ref())
    } else {
        j.interface_jar.as_ref().or(j.class_jar.as_ref())
    };
    jar.filter(|c| p::file_name(c) != "empty.jar")
}

#[derive(Default)]
struct Libraries {
    seen: HashSet<String>,
    out: Vec<JvmLibrary>,
}

impl Libraries {
    fn add_jars(&mut self, name: &str, jars: &[JarSummary], built: bool, origin: LibOrigin, r: &paths::PathResolver) {
        for j in jars {
            // The standard library's jars are files of rules_kotlin's compiler repository: prefer the one that is not
            // a `bazel-out` (ijar) output, which exists without a build.
            let fetched = if origin == LibOrigin::Stdlib {
                [j.class_jar.as_ref(), j.interface_jar.as_ref()]
                    .into_iter()
                    .flatten()
                    .find(|c| !c.contains("/bazel-out/"))
            } else {
                None
            };
            let Some(picked) = fetched.or_else(|| pick_jar(j, built)) else { continue };
            // rules_jvm_external's `header_`/`processed_` jars exist only after a build; the downloaded jar they are
            // made from exists once the repository is fetched (docs/research/jvm-spike.md §2).
            let raw = if origin == LibOrigin::External { raw_repository_jar(picked, r) } else { None };
            let class = raw.unwrap_or_else(|| picked.clone());
            if !self.seen.insert(class.clone()) {
                continue;
            }
            let source_jar = j
                .source_jar
                .as_ref()
                .map(|s| {
                    if origin == LibOrigin::External {
                        raw_repository_jar(s, r).unwrap_or_else(|| s.clone())
                    } else {
                        s.clone()
                    }
                })
                .filter(|s| *s != class);
            self.out.push(JvmLibrary { name: name.to_string(), class_jar: class, source_jar, origin });
        }
    }
}

/// The library name and origin of a non-module JVM target: rules_kotlin's standard library targets (also reached as
/// ordinary dependencies) are [`KOTLIN_STDLIB_LIBRARY_NAME`], so every module finds them under one name.
fn library_of(t: &InfoSummary) -> (String, LibOrigin) {
    if is_kotlin_stdlib(t) {
        (KOTLIN_STDLIB_LIBRARY_NAME.to_string(), LibOrigin::Stdlib)
    } else if t.external {
        (t.label.clone(), LibOrigin::External)
    } else {
        (t.label.clone(), LibOrigin::Workspace)
    }
}

/// The downloaded jar that a rules_jvm_external `jvm_import` output under `bazel-out/<cfg>/bin/external/<hub>/` was
/// made from; it exists once the repository is fetched (every analysis of the `jvm_import` fetches it), the
/// `bazel-out` file only after a build. `None` for any other jar.
///
/// - unpinned `maven_install` (coursier in the hub): `…/bin/external/<hub>/v1/<url path>/header_<file>` (or
///   `processed_<file>`) → `<output_base>/external/<hub>/v1/<url path>/<file>`;
/// - pinned `maven_install` (`lock_file`, rules_jvm_external 5–6): the hub copies every artifact out of its own
///   `http_file` repository (`copy_file` → `…/bin/external/<hub>/<group path>/<artifact>/<version>/<file>`, the
///   `jvm_import` jar, its `header_`/`processed_` outputs and the `srcjar`); the download is
///   `<output_base>/external/<prefix><escaped coordinates>/file/v1/<group path>/<artifact>/<version>/<file>`, where
///   `<prefix>` is the hub's canonical name without its last segment (`rules_jvm_external++maven+`, empty under
///   WORKSPACE) and the escaped coordinates are rules_jvm_external's `to_repository_name`
///   (`group:artifact[:classifier]:version` with `.-:/+$` → `_`), shared by every hub that pins the artifact.
pub fn raw_repository_jar(jar: &str, r: &paths::PathResolver) -> Option<String> {
    const MARK: &str = "/bin/external/";
    if r.output_base.is_empty() || !jar.contains("/bazel-out/") {
        return None;
    }
    let rest = jar.get(jar.find(MARK)? + MARK.len()..)?;
    let (hub, rel) = rest.split_once('/')?;
    let (dir, file) = rel.rsplit_once('/')?;
    let stripped = file.strip_prefix("header_").or_else(|| file.strip_prefix("processed_"));
    let ob = r.output_base.trim_end_matches('/');
    if dir.starts_with("v1/") {
        let name = stripped?;
        if name.is_empty() {
            return None;
        }
        return Some(format!("{ob}/external/{hub}/{dir}/{name}"));
    }
    let name = stripped.unwrap_or(file);
    let Some(repo) = pinned_repository_name(dir, name) else {
        // Not Maven coordinates: a `header_`/`processed_` jar of a jar in the same repository (before 0.2.2 the only
        // mapping).
        let name = stripped.filter(|n| !n.is_empty())?;
        return Some(format!("{ob}/external/{hub}/{dir}/{name}"));
    };
    let prefix = hub.rfind(['+', '~']).and_then(|i| hub.get(..=i)).unwrap_or("");
    Some(format!("{ob}/external/{prefix}{repo}/file/v1/{dir}/{name}"))
}

/// rules_jvm_external's `escape`.
fn rje_escape(s: &str) -> String {
    let s: String = s.chars().map(|c| if matches!(c, '.' | '-' | ':' | '/' | '+' | '$') { '_' } else { c }).collect();
    let s = s.replace(['[', ']'], "");
    s.split(',').next().unwrap_or_default().to_string()
}

/// The `http_file` repository name of a pinned artifact at `<group path>/<artifact>/<version>/<file>`: `None` unless
/// the file is `<artifact>-<version>[-<classifier>].jar`.
fn pinned_repository_name(dir: &str, file: &str) -> Option<String> {
    let parts: Vec<&str> = dir.split('/').collect();
    let [group @ .., artifact, version] = parts.as_slice() else { return None };
    if group.is_empty() || artifact.is_empty() || version.is_empty() {
        return None;
    }
    let stem = file.strip_suffix(".jar")?;
    let rest = stem.strip_prefix(&format!("{artifact}-{version}"))?;
    let classifier = match rest {
        "" => None,
        c => Some(c.strip_prefix('-').filter(|c| !c.is_empty())?),
    };
    let mut coords = format!("{}:{artifact}", group.join("."));
    if let Some(c) = classifier {
        coords.push(':');
        coords.push_str(c);
    }
    coords.push(':');
    coords.push_str(version);
    Some(rje_escape(&coords))
}

/// HG `shouldCreateOutputJarsLibrary`, extended for jdtls: a module whose own output jar must be on the classpath
/// because jdtls cannot see its classes from sources — only non-JVM sources, an unknown rule kind without sources,
/// Kotlin/Scala sources (verify-project-model §f: Kotlin classes reach jdtls only as jars) or generated sources.
fn module_needs_output_jar(t: &InfoSummary) -> bool {
    if t.kind.ends_with("_resources") {
        return false;
    }
    let non_generated: Vec<&Place> = t.srcs.iter().filter(|s| !matches!(s, Place::Output(_))).collect();
    let src_path = |s: &&Place| match s {
        Place::Workspace(f) | Place::Output(f) | Place::Absolute(f) => f.clone(),
        Place::External { abs, .. } => abs.clone(),
    };
    let has_known_jvm = non_generated.iter().any(|s| is_jvm_source(&src_path(s)));
    let only_non_jvm = !non_generated.is_empty() && !has_known_jvm;
    let unknown_without_sources =
        non_generated.is_empty() && !WELL_KNOWN_JVM_KINDS.contains(&t.kind.as_str()) && !t.executable;
    let non_java = t.jvm.as_ref().is_some_and(|j| j.kotlin)
        || non_generated.iter().any(|s| matches!(extension(&src_path(s)), "kt" | "scala"));
    let generated = t.srcs.iter().any(|s| matches!(s, Place::Output(f) if is_jvm_source(f) || f.ends_with(".srcjar")));
    only_non_jvm || unknown_without_sources || non_java || generated
}

/// The Kotlin standard library of rules_kotlin (`@@rules_kotlin…//kotlin/compiler:kotlin-stdlib*`, `annotations`; also
/// `@@io_bazel_rules_kotlin//…` under WORKSPACE).
/// The summaries keep no `stdlib_jars` of `kotlin_target_info`, so the jars come from these targets (HG
/// `calculateKotlinStdlibLibraries`).
fn is_kotlin_stdlib(t: &InfoSummary) -> bool {
    let Some(rest) = t.label.strip_prefix("@@") else { return false };
    let Some((repo, target)) = rest.split_once("//") else { return false };
    // bzlmod `rules_kotlin+`/`rules_kotlin~`, WORKSPACE `io_bazel_rules_kotlin`
    (repo.starts_with("rules_kotlin") || repo.starts_with("io_bazel_rules_kotlin"))
        && target.strip_prefix("kotlin/compiler:").is_some_and(|n| n.starts_with("kotlin-stdlib") || n == "annotations")
}

/// HG `javaVersionFromJavacOpts` (`-target`/`--target`/`--release`, separate or `=` value); `-source`/`--source` as
/// fallback (HG falls back to the toolchain's `source_version`, which the summaries do not keep).
fn java_level_of(opts: &[String]) -> Option<String> {
    let find = |names: &[&str]| -> Option<String> {
        let mut it = opts.iter();
        while let Some(o) = it.next() {
            let o = o.trim();
            let (flag, inline) = match o.split_once(['=', ' ']) {
                Some((f, v)) => (f, Some(v.trim())),
                None => (o, None),
            };
            if names.contains(&flag) {
                let v = match inline {
                    Some(v) if !v.is_empty() => Some(v.to_string()),
                    _ => it.next().map(|v| v.trim().to_string()),
                };
                return v.filter(|v| !v.is_empty());
            }
        }
        None
    };
    find(&["-target", "--target", "--release", "-release"]).or_else(|| find(&["-source", "--source"]))
}

/// `"1.8"` → `"8"`, `"21"` → `"21"`; non-numeric levels → `None`.
fn normalize_level(level: &str) -> Option<(u32, String)> {
    let l = level.trim();
    let l = l.strip_prefix("1.").filter(|r| !r.is_empty() && !r.contains('.')).unwrap_or(l);
    let n: u32 = l.parse().ok()?;
    Some((n, n.to_string()))
}

/// `-X` flags of `kotlinc_opts` that change what the compiler accepts (kept for kotlin-lsp); every other `-X` flag
/// is about code generation and dropped.
pub const ANALYSIS_X_FLAGS: [&str; 14] = [
    "-Xcontext-receivers",
    "-Xcontext-parameters",
    "-Xjsr305",
    "-Xexplicit-api",
    "-Xexpect-actual-classes",
    "-Xinline-classes",
    "-Xjvm-default",
    "-Xskip-prerelease-check",
    "-Xallow-unstable-dependencies",
    "-Xconsistent-data-class-copy-visibility",
    "-Xnested-type-aliases",
    "-Xmulti-dollar-interpolation",
    "-Xwhen-guards",
    "-Xnon-local-break-continue",
];

/// Upper bound of the dependency entries of all kotlin-lsp modules (each module lists its transitive closure); above
/// it the modules collapse into one (docs/research/jvm-spike.md §4 "Flat variant").
pub const MAX_MODULE_DEP_ENTRIES: usize = 1_000_000;

/// Name of the single module of the flat fallback.
pub const FLAT_MODULE_NAME: &str = "bazel-workspace";

/// The compiler settings of a Kotlin target. The API version comes from `-api-version` in `kotlinc_opts`, else from
/// the toolchain (`toolchain_api`, the companion aspect's `gd_kotlin.api_version`), else it is omitted (kotlinc
/// defaults it to the language version); never from the aspect's `api_version` (docs/DESIGN-v4-lsp.md §2.2 item 2).
///
/// The language version: `-language-version`, else the toolchain's (`toolchain.1`), else `KtJvmInfo.language_version`.
/// rules_kotlin fills `KtJvmInfo.language_version` with the toolchain's *API* version, so without the companion
/// aspect (in-IDE syncs) that value is the API version and the best guess for the language version.
fn kotlin_opts(k: &crate::reduce::KotlinSummary, toolchain: (Option<&str>, Option<&str>)) -> KotlinOpts {
    let (toolchain_api, toolchain_lang) = toolchain;
    let mut o = KotlinOpts {
        language_version: toolchain_lang.map(str::to_string).or_else(|| k.language_version.clone()),
        api_version: toolchain_api
            .map(str::to_string)
            .or_else(|| k.api_version.clone())
            .or_else(|| k.language_version.clone()),
        plugin_classpaths: k.plugin_jars.clone(),
        plugin_options: k.plugin_options.clone(),
        ..KotlinOpts::default()
    };
    let mut it = k.opts.iter().map(|s| s.trim());
    while let Some(opt) = it.next() {
        let (flag, inline) = match opt.split_once('=') {
            Some((f, v)) => (f, Some(v.to_string())),
            None => (opt, None),
        };
        let mut value = |inline: Option<String>| inline.or_else(|| it.next().map(str::to_string));
        match flag {
            "-jvm-target" | "-jvm_target" => o.jvm_target = value(inline),
            "-opt-in" | "-Xopt-in" => {
                if let Some(v) = value(inline) {
                    o.opt_in.extend(v.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_string));
                }
            }
            "-language-version" => o.language_version = value(inline).or(o.language_version.take()),
            "-api-version" => o.api_version = value(inline).or(o.api_version.take()),
            f if ANALYSIS_X_FLAGS.contains(&f) => o.additional.push(opt.to_string()),
            _ => {}
        }
    }
    o
}

/// The conflict key of a library: the target name of a label in the root package of another repository (two Maven
/// repositories name an artifact alike, `@maven//:com_google_guava_guava` and `@maven_teamcity//:…`), the Maven name
/// of the Kotlin standard library for [`KOTLIN_STDLIB_LIBRARY_NAME`], else the name itself.
pub fn artifact_key(name: &str) -> &str {
    if name == KOTLIN_STDLIB_LIBRARY_NAME {
        return "org_jetbrains_kotlin_kotlin_stdlib";
    }
    match name.strip_prefix('@').and_then(|r| r.split_once("//:")) {
        Some((_, target)) if !target.is_empty() => target,
        _ => name,
    }
}

/// Orders `.classpath` libraries (jdtls resolves a type from the first entry that has it): by name, except that the
/// versions of one artifact ([`artifact_key`]) are adjacent, at the position of the one that the most modules reach
/// over compile edges (`uses`), which comes first; ties by name; the Kotlin standard library of rules_kotlin first.
/// Returns the warning naming the conflicts, if any.
fn order_libraries(libs: &mut [JvmLibrary], uses: &HashMap<String, usize>) -> Option<String> {
    let mut groups: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for l in libs.iter().filter(|l| matches!(l.origin, LibOrigin::External | LibOrigin::Stdlib)) {
        groups.entry(artifact_key(&l.name)).or_default().insert(l.name.as_str());
    }
    // name → (primary name of its group, rank in the group)
    let mut place: HashMap<String, (String, usize)> = HashMap::new();
    let mut conflicts: Vec<String> = Vec::new();
    for (key, names) in groups.iter().filter(|(_, n)| n.len() > 1) {
        let count =
            |n: &str| if n == KOTLIN_STDLIB_LIBRARY_NAME { usize::MAX } else { uses.get(n).copied().unwrap_or(0) };
        let mut ranked: Vec<&str> = names.iter().copied().collect();
        ranked.sort_by(|a, b| count(b).cmp(&count(a)).then(a.cmp(b)));
        let primary = ranked.first().copied().unwrap_or_default().to_string();
        let shown: Vec<String> = ranked
            .iter()
            .map(|n| match count(n) {
                usize::MAX => format!("{n} (Kotlin toolchain)"),
                c => format!("{n} ({c})"),
            })
            .collect();
        conflicts.push(format!("{key}: {}", shown.join(" before ")));
        for (i, n) in ranked.iter().enumerate() {
            place.insert((*n).to_string(), (primary.clone(), i));
        }
    }
    libs.sort_by(|a, b| {
        let ka = place.get(&a.name).map_or((a.name.as_str(), 0), |(p, i)| (p.as_str(), *i));
        let kb = place.get(&b.name).map_or((b.name.as_str(), 0), |(p, i)| (p.as_str(), *i));
        ka.cmp(&kb).then_with(|| (&a.name, &a.class_jar).cmp(&(&b.name, &b.class_jar)))
    });
    (!conflicts.is_empty()).then(|| {
        format!(
            "{} libraries are on the classpath in more than one version ({}); .classpath lists the version that most \
             modules depend on first (in parentheses: modules using it), so Java files of the other targets may \
             resolve the other version; workspace.json gives each module its own",
            conflicts.len(),
            examples(&conflicts)
        )
    })
}

/// For each of `labels`: how many of `modules` reach it over compile edges (reverse breadth-first search).
fn reach_counts(g: &graph::TargetGraph, modules: &HashSet<&str>, labels: &[&str]) -> HashMap<String, usize> {
    let mut rev: HashMap<&str, Vec<&str>> = HashMap::new();
    for t in g.iter() {
        for d in t.deps.iter().filter(|d| d.kind.is_compile()) {
            rev.entry(d.label.as_str()).or_default().push(t.label.as_str());
        }
    }
    let mut out = HashMap::new();
    for &l in labels {
        let mut seen: HashSet<&str> = HashSet::from([l]);
        let mut queue: VecDeque<&str> = VecDeque::from([l]);
        let mut n = 0usize;
        while let Some(x) = queue.pop_front() {
            for &up in rev.get(x).into_iter().flatten() {
                if seen.insert(up) {
                    n += usize::from(modules.contains(up));
                    queue.push_back(up);
                }
            }
        }
        out.insert(l.to_string(), n);
    }
    out
}

fn build_jvm(
    inputs: &ModelInputs,
    packages: &BTreeMap<String, String>,
    opts: &ModelOptions,
    excluded_dirs: &[String],
    warnings: &mut Vec<String>,
) -> Option<JvmModel> {
    let (source_roots, any_module) = source_roots(inputs, packages, &opts.package_prefix, excluded_dirs, warnings);
    if !any_module {
        return None;
    }
    let g = inputs.graph;
    let r = inputs.resolver;
    let prefix = opts.package_prefix.trim_matches('/');
    // A module whose sources all lie in excluded directories or outside the project root has no source root: it is
    // a library (its jar) like a target beyond `import_depth`, so its classes stay visible (targets without
    // workspace sources, such as a checked-in `java_import`, stay modules).
    let visible_file =
        |f: &str| (prefix.is_empty() || p::is_within(prefix, f)) && !excluded_dirs.iter().any(|e| p::is_within(e, f));
    let modules: Vec<&InfoSummary> = g
        .iter()
        .filter(|t| is_jvm_module(t, inputs.imported))
        .filter(|t| {
            let mut files = t.srcs.iter().filter_map(Place::workspace_rel).filter(|f| is_jvm_source(f)).peekable();
            files.peek().is_none() || files.any(&visible_file)
        })
        .collect();
    let module_labels: HashSet<&str> = modules.iter().map(|t| t.label.as_str()).collect();
    let mut libs = Libraries::default();
    let mut kotlin_present = false;
    let mut level: Option<(u32, String)> = None;
    for m in &modules {
        let Some(jvm) = &m.jvm else { continue };
        let kotlin = jvm.kotlin || m.srcs.iter().filter_map(Place::workspace_rel).any(|f| extension(f) == "kt");
        kotlin_present |= kotlin;
        // Test rules are nobody's dependency: their jars would only duplicate classes. A target whose generated
        // sources are materialised is a source root instead (docs/DESIGN-v4-lsp.md §2.1).
        if module_needs_output_jar(m) && !m.is_test() && opts.gensrc.dir_of(&m.label).is_none() {
            libs.add_jars(&m.label, &jvm.jars, opts.built, LibOrigin::Module, r);
        }
        if !jvm.generated_jars.is_empty() {
            libs.add_jars(&format!("{}_generated", m.label), &jvm.generated_jars, opts.built, LibOrigin::Generated, r);
        }
        if let Some(l) = java_level_of(&jvm.javac_opts).as_deref().and_then(normalize_level)
            && level.as_ref().is_none_or(|(n, _)| l.0 > *n)
        {
            level = Some(l);
        }
    }
    // Libraries: every JVM target reachable from the modules over compile and exported edges that is not a module
    // itself (external, or beyond `import_depth`). One flat Eclipse project needs the transitive compile classpath.
    let mut visited: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&InfoSummary> = modules.iter().copied().collect();
    while let Some(t) = queue.pop_front() {
        for d in t.deps.iter().filter(|d| d.kind.is_compile()) {
            if module_labels.contains(d.label.as_str()) || !visited.insert(d.label.as_str()) {
                continue;
            }
            let Some(dep) = g.get(&d.label) else { continue };
            let Some(jvm) = &dep.jvm else { continue };
            let (name, origin) = library_of(dep);
            libs.add_jars(&name, &jvm.jars, opts.built, origin, r);
            queue.push_back(dep);
        }
    }
    if kotlin_present {
        // The toolchain's standard library as the aspect reports it (`kotlin_target_info.stdlib_jars`); snapshots
        // of 0.1.2 and earlier: rules_kotlin's stdlib targets of the graph.
        let mut toolchain_stdlib = false;
        for m in &modules {
            if let Some(k) = m.jvm.as_ref().and_then(|j| j.kt.as_ref()).filter(|k| !k.stdlib.is_empty()) {
                libs.add_jars(KOTLIN_STDLIB_LIBRARY_NAME, &k.stdlib, opts.built, LibOrigin::Stdlib, r);
                toolchain_stdlib = true;
            }
        }
        if toolchain_stdlib {
            // `stdlib_jars` may come without source jars; rules_kotlin's stdlib targets of the graph have them.
            for t in g.iter().filter(|t| is_kotlin_stdlib(t)) {
                for j in t.jvm.iter().flat_map(|j| &j.jars) {
                    let (Some(class), Some(src)) = (j.class_jar.as_deref(), j.source_jar.as_ref()) else { continue };
                    let name = p::file_name(class);
                    for l in libs.out.iter_mut().filter(|l| l.origin == LibOrigin::Stdlib && l.source_jar.is_none()) {
                        if p::file_name(&l.class_jar) == name {
                            l.source_jar = Some(src.clone());
                        }
                    }
                }
            }
        } else {
            for t in g.iter().filter(|t| is_kotlin_stdlib(t)) {
                if let Some(jvm) = &t.jvm {
                    libs.add_jars(KOTLIN_STDLIB_LIBRARY_NAME, &jvm.jars, opts.built, LibOrigin::Stdlib, r);
                }
            }
        }
    }
    let mut libraries = libs.out;
    // Version conflicts: count the modules that reach each version of a conflicting artifact.
    let mut by_key: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for l in libraries.iter().filter(|l| l.origin == LibOrigin::External) {
        by_key.entry(artifact_key(&l.name)).or_default().insert(l.name.as_str());
    }
    let conflicting: Vec<String> =
        by_key.values().filter(|n| n.len() > 1).flatten().map(|n| (*n).to_string()).collect();
    let uses = if conflicting.is_empty() {
        HashMap::new()
    } else {
        let labels: Vec<&str> = conflicting.iter().map(String::as_str).collect();
        reach_counts(g, &module_labels, &labels)
    };
    if let Some(w) = order_libraries(&mut libraries, &uses) {
        warnings.push(w);
    }
    // Materialised generated sources: one source root per target (§2.1).
    let mut source_roots = source_roots;
    for m in &modules {
        if let Some(dir) = opts.gensrc.dir_of(&m.label)
            && !source_roots.iter().any(|r| r.path == dir)
        {
            source_roots.push(SourceRoot {
                path: dir.to_string(),
                test: is_test_target(m),
                excluding: Vec::new(),
                generated: true,
            });
        }
    }
    // A source root that contains generated roots (the workspace root `""`, or the project root) excludes them:
    // Eclipse rejects nested source folders without an exclusion.
    let generated: Vec<String> = source_roots.iter().filter(|r| r.generated).map(|r| r.path.clone()).collect();
    for r in source_roots.iter_mut().filter(|r| !r.generated) {
        for g in &generated {
            if let Some(rel) = p::strip_root(&r.path, g).filter(|rel| !rel.is_empty()) {
                let e = format!("{rel}/");
                if !r.excluding.contains(&e) {
                    r.excluding.push(e);
                    r.excluding.sort();
                }
            }
        }
    }
    source_roots.sort_by(|a, b| a.path.cmp(&b.path));
    // The compile classpath of materialised proto code (the proto runtime): libraries, listed by the gen modules.
    let mut gensrc_libs: HashMap<String, Vec<String>> = HashMap::new();
    for m in &modules {
        let Some(t) = opts.gensrc.targets.get(&m.label).filter(|t| t.dir.is_some() && !t.over_cap) else { continue };
        let mut names = Vec::new();
        for jar in &t.classpath {
            let name = match libraries.iter().find(|l| &l.class_jar == jar) {
                Some(l) => l.name.clone(),
                None => {
                    let name = format!("{}_gensrc_classpath", m.label);
                    libraries.push(JvmLibrary {
                        name: name.clone(),
                        class_jar: jar.clone(),
                        source_jar: None,
                        origin: LibOrigin::External,
                    });
                    name
                }
            };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        gensrc_libs.insert(m.label.clone(), names);
    }
    let toolchain_level = toolchain_source_level(g);
    // Per-module view: kotlin-lsp's workspace.json (Kotlin present) and java-analyzer's classpath worlds. A Java-only
    // model above [`JAVA_ONLY_MODULES_MAX`] module targets skips it (the per-module closures cost tens of MiB at 50k
    // targets, D12); java-analyzer then gets one flat world.
    let modules_out = if !kotlin_present && modules.len() > JAVA_ONLY_MODULES_MAX {
        Vec::new()
    } else {
        let cx = LspCx {
            g,
            module_labels: &module_labels,
            gensrc: &opts.gensrc,
            gensrc_libs: &gensrc_libs,
            toolchain_level: toolchain_level.clone(),
        };
        lsp_modules(&cx, &modules, &source_roots, &libraries, prefix, warnings)
    };
    Some(JvmModel {
        source_roots,
        libraries,
        java_level: level.map(|(_, s)| s).or(toolchain_level),
        jdk_home: jdk_home(g),
        kotlin_present,
        modules: modules_out,
    })
}

/// Above this many module targets a Java-only model has no [`JvmModel::modules`].
pub const JAVA_ONLY_MODULES_MAX: usize = 5_000;

/// The source root of a workspace-relative file: its nearest ancestor directory among `roots`.
fn root_of<'a>(roots: &HashSet<&'a str>, file: &str) -> Option<&'a str> {
    let mut dir = p::parent(file).unwrap_or_default();
    loop {
        if let Some(r) = roots.get(dir) {
            return Some(r);
        }
        if dir.is_empty() {
            return None;
        }
        dir = p::parent(dir).unwrap_or_default();
    }
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while let Some(&up) = parent.get(i) {
        if up == i {
            break;
        }
        let grand = parent.get(up).copied().unwrap_or(up);
        if let Some(slot) = parent.get_mut(i) {
            *slot = grand;
        }
        i = up;
    }
    i
}

/// The module name of a group of targets (sorted by label): the package path with `.` (`root` for the root
/// package), plus `.<target>` when the group is one target whose name differs from its package's last segment, or
/// when the targets span several packages (then the first one's).
fn module_name(members: &[&InfoSummary]) -> String {
    let dotted = |pkg: &str| if pkg.is_empty() { "root".to_string() } else { pkg.replace('/', ".") };
    let Some(first) = members.first() else { return "module".to_string() };
    let pkg = first.package_path();
    let one_package = members.iter().all(|t| t.package_path() == pkg);
    if one_package && (members.len() > 1 || p::file_name(pkg) == first.name()) {
        dotted(pkg)
    } else if pkg.is_empty() {
        first.name().to_string()
    } else {
        format!("{}.{}", dotted(pkg), first.name())
    }
}

/// The Kotlin toolchain's (API, language) versions of a target from the companion aspect.
fn kotlin_toolchain<'a>(g: &'a crate::gensrc::GensrcIndex, label: &str) -> (Option<&'a str>, Option<&'a str>) {
    (g.kotlin_api_version(label), g.kotlin_language_version(label))
}

/// The most frequent Java toolchain `source_version` of the graph, normalised (`"21"`).
fn toolchain_source_level(g: &graph::TargetGraph) -> Option<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for v in g.iter().filter_map(|t| t.jvm.as_ref()?.toolchain.as_ref()?.source_version.as_deref()) {
        if let Some((_, l)) = normalize_level(v) {
            *counts.entry(l).or_default() += 1;
        }
    }
    let mut best: Option<(String, usize)> = None;
    for (l, n) in counts {
        if best.as_ref().is_none_or(|(_, b)| n > *b) {
            best = Some((l, n));
        }
    }
    best.map(|(l, _)| l)
}

/// What [`lsp_modules`] reads besides the modules.
struct LspCx<'a> {
    g: &'a graph::TargetGraph,
    module_labels: &'a HashSet<&'a str>,
    gensrc: &'a crate::gensrc::GensrcIndex,
    /// Library names of the compile classpath of materialised proto code, per label.
    gensrc_libs: &'a HashMap<String, Vec<String>>,
    toolchain_level: Option<String>,
}

/// kotlin-lsp modules (docs/research/jvm-spike.md §4, §8): the visible modules grouped by shared source roots, each
/// with its transitive module and library dependencies. A target with materialised generated sources is a module
/// `gen.<name>` whose root is its `.bazelbsp/gensrc/…` directory (docs/DESIGN-v4-lsp.md §2.1).
fn lsp_modules(
    cx: &LspCx<'_>,
    modules: &[&InfoSummary],
    source_roots: &[SourceRoot],
    libraries: &[JvmLibrary],
    prefix: &str,
    warnings: &mut Vec<String>,
) -> Vec<JvmModule> {
    let g = cx.g;
    let module_labels = cx.module_labels;
    let roots: HashSet<&str> =
        source_roots.iter().map(|r| r.path.as_str()).filter(|r| prefix.is_empty() || p::is_within(prefix, r)).collect();
    let generated_roots: HashSet<&str> = source_roots.iter().filter(|r| r.generated).map(|r| r.path.as_str()).collect();
    // Group targets that share a source root (union-find over target indices).
    let mut parent: Vec<usize> = (0..modules.len()).collect();
    let mut owner: HashMap<&str, usize> = HashMap::new();
    let mut target_roots: Vec<BTreeSet<&str>> = vec![BTreeSet::new(); modules.len()];
    for (i, t) in modules.iter().enumerate() {
        if let Some(dir) = cx.gensrc.dir_of(&t.label).and_then(|d| roots.get(d))
            && let Some(set) = target_roots.get_mut(i)
        {
            set.insert(dir);
            owner.entry(dir).or_insert(i);
        }
        for f in t.srcs.iter().filter_map(Place::workspace_rel).filter(|f| is_jvm_source(f)) {
            let Some(root) = root_of(&roots, f) else { continue };
            if let Some(set) = target_roots.get_mut(i) {
                set.insert(root);
            }
            match owner.get(root) {
                Some(&j) => {
                    let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                    if a != b
                        && let Some(slot) = parent.get_mut(a.max(b))
                    {
                        *slot = a.min(b);
                    }
                }
                None => {
                    owner.insert(root, i);
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..modules.len() {
        if target_roots.get(i).is_some_and(|r| !r.is_empty()) {
            let r = find(&mut parent, i);
            groups.entry(r).or_default().push(i);
        }
    }
    // Groups sorted by their first label; unique names.
    let mut ordered: Vec<Vec<&InfoSummary>> = groups
        .into_values()
        .map(|ix| {
            let mut v: Vec<&InfoSummary> = ix.iter().filter_map(|&i| modules.get(i).copied()).collect();
            v.sort_by(|a, b| a.label.cmp(&b.label));
            v
        })
        .collect();
    ordered.sort_by(|a, b| a.first().map(|t| &t.label).cmp(&b.first().map(|t| &t.label)));
    let mut names: Vec<String> = Vec::with_capacity(ordered.len());
    let mut taken: HashSet<String> = HashSet::new();
    let all_generated = |members: &[&InfoSummary]| {
        members.iter().all(|t| cx.gensrc.dir_of(&t.label).is_some_and(|d| generated_roots.contains(d)))
            && members.iter().all(|t| !t.srcs.iter().filter_map(Place::workspace_rel).any(is_jvm_source))
    };
    for members in &ordered {
        let base = if all_generated(members) { format!("gen.{}", module_name(members)) } else { module_name(members) };
        let mut name = base.clone();
        let mut n = 2;
        while !taken.insert(name.clone()) {
            name = format!("{base}-{n}");
            n += 1;
        }
        names.push(name);
    }
    let mut group_of: HashMap<&str, usize> = HashMap::new();
    for (gi, members) in ordered.iter().enumerate() {
        for t in members {
            group_of.insert(t.label.as_str(), gi);
        }
    }
    let defined: HashSet<&str> =
        libraries.iter().filter(|l| l.origin != LibOrigin::Module).map(|l| l.name.as_str()).collect();
    let stdlib_defined = defined.contains(KOTLIN_STDLIB_LIBRARY_NAME);
    let has_generated = |t: &InfoSummary| t.jvm.as_ref().is_some_and(|j| !j.generated_jars.is_empty());
    let mut out: Vec<JvmModule> = Vec::with_capacity(ordered.len());
    let mut entries = 0usize;
    for (gi, members) in ordered.iter().enumerate() {
        let mut module_deps: Vec<String> = Vec::new();
        let mut libs: Vec<String> = Vec::new();
        let mut seen_mod: HashSet<usize> = HashSet::from([gi]);
        let mut seen_lib: HashSet<String> = HashSet::new();
        let kotlin_member = members.iter().find(|t| t.jvm.as_ref().is_some_and(|j| j.kotlin));
        let mut push_lib = |name: String, libs: &mut Vec<String>| {
            if defined.contains(name.as_str()) && seen_lib.insert(name.clone()) {
                libs.push(name);
            }
        };
        if kotlin_member.is_some() && stdlib_defined {
            push_lib(KOTLIN_STDLIB_LIBRARY_NAME.to_string(), &mut libs);
        }
        for t in members.iter().filter(|t| has_generated(t)) {
            push_lib(format!("{}_generated", t.label), &mut libs);
        }
        for t in members.iter() {
            for n in cx.gensrc_libs.get(&t.label).into_iter().flatten() {
                push_lib(n.clone(), &mut libs);
            }
        }
        let mut visited: HashSet<&str> = members.iter().map(|t| t.label.as_str()).collect();
        let mut queue: VecDeque<&InfoSummary> = members.iter().copied().collect();
        while let Some(t) = queue.pop_front() {
            for d in t.deps.iter().filter(|d| d.kind.is_compile()) {
                if !visited.insert(d.label.as_str()) {
                    continue;
                }
                let Some(dep) = g.get(&d.label) else { continue };
                if dep.jvm.is_none() {
                    continue;
                }
                if module_labels.contains(dep.label.as_str()) {
                    if let Some(&dg) = group_of.get(dep.label.as_str())
                        && seen_mod.insert(dg)
                        && let Some(n) = names.get(dg)
                    {
                        module_deps.push(n.clone());
                    }
                    if has_generated(dep) {
                        push_lib(format!("{}_generated", dep.label), &mut libs);
                    }
                    for n in cx.gensrc_libs.get(&dep.label).into_iter().flatten() {
                        push_lib(n.clone(), &mut libs);
                    }
                } else {
                    push_lib(library_of(dep).0, &mut libs);
                }
                queue.push_back(dep);
            }
        }
        entries += module_deps.len() + libs.len();
        if entries > MAX_MODULE_DEP_ENTRIES {
            warnings.push(format!(
                "the kotlin-lsp model would list more than {MAX_MODULE_DEP_ENTRIES} module dependencies; \
                 workspace.json has one module for all source roots instead (the first version of a library wins)"
            ));
            return vec![flat_module(&roots, modules, libraries, cx)];
        }
        let mut friends: Vec<String> = Vec::new();
        for t in members {
            let Some(k) = t.jvm.as_ref().and_then(|j| j.kt.as_ref()) else { continue };
            for a in &k.associates {
                if let Some(&ag) = group_of.get(a.as_str())
                    && ag != gi
                    && let Some(n) = names.get(ag)
                    && !friends.contains(n)
                {
                    friends.push(n.clone());
                }
            }
        }
        let mut module_roots: Vec<String> = members
            .iter()
            .flat_map(|t| {
                t.srcs
                    .iter()
                    .filter_map(Place::workspace_rel)
                    .filter(|f| is_jvm_source(f))
                    .filter_map(|f| root_of(&roots, f))
                    .chain(cx.gensrc.dir_of(&t.label).filter(|d| roots.contains(d)))
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect();
        module_roots.sort();
        module_roots.dedup();
        let java_level = members
            .iter()
            .filter_map(|t| java_level_of(&t.jvm.as_ref()?.javac_opts).as_deref().and_then(normalize_level))
            .max_by_key(|(n, _)| *n)
            .map(|(_, l)| l)
            .or_else(|| cx.toolchain_level.clone());
        let generated = !module_roots.is_empty() && module_roots.iter().all(|r| generated_roots.contains(r.as_str()));
        out.push(JvmModule {
            name: names.get(gi).cloned().unwrap_or_default(),
            roots: module_roots,
            test: members.iter().all(|t| is_test_target(t)),
            module_deps,
            libraries: libs,
            friends,
            kotlin: kotlin_member.map(|t| {
                t.jvm
                    .as_ref()
                    .and_then(|j| j.kt.as_ref())
                    .map(|k| kotlin_opts(k, kotlin_toolchain(cx.gensrc, &t.label)))
                    .unwrap_or_default()
            }),
            generated,
            java_level,
        });
    }
    widen_generated_modules(&mut out);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A `gen.` module (materialised generated code) also sees the libraries of the modules that depend on it, after
/// its own: generated code compiles against runtimes (protobuf-java, grpc, grpc-kotlin) that its Bazel target may
/// take from a toolchain or from source-built targets whose jars exist only after a build, while the depending code
/// usually has the same runtime as a downloaded jar. IntelliJ resolves a class's supertypes in the scope of the
/// module that declares it, so without this a use of a generated stub reports "cannot access supertype".
fn widen_generated_modules(out: &mut [JvmModule]) {
    let gen_names: HashSet<String> = out.iter().filter(|m| m.generated).map(|m| m.name.clone()).collect();
    if gen_names.is_empty() {
        return;
    }
    let mut extra: HashMap<String, Vec<String>> = HashMap::new();
    for m in out.iter().filter(|m| !m.generated) {
        for d in m.module_deps.iter().filter(|d| gen_names.contains(*d)) {
            let e = extra.entry(d.clone()).or_default();
            for l in &m.libraries {
                if !e.contains(l) {
                    e.push(l.clone());
                }
            }
        }
    }
    for m in out.iter_mut().filter(|m| m.generated) {
        for l in extra.remove(&m.name).unwrap_or_default() {
            if !m.libraries.contains(&l) {
                m.libraries.push(l);
            }
        }
    }
}

/// The flat fallback: one module with every visible source root and every library except module output jars.
fn flat_module(roots: &HashSet<&str>, modules: &[&InfoSummary], libraries: &[JvmLibrary], cx: &LspCx<'_>) -> JvmModule {
    let mut all: Vec<String> = roots.iter().map(|r| (*r).to_string()).collect();
    all.sort();
    let mut libs: Vec<String> = Vec::new();
    let stdlib = libraries.iter().any(|l| l.origin == LibOrigin::Stdlib);
    if stdlib {
        libs.push(KOTLIN_STDLIB_LIBRARY_NAME.to_string());
    }
    for l in libraries.iter().filter(|l| l.origin != LibOrigin::Module) {
        if !libs.contains(&l.name) {
            libs.push(l.name.clone());
        }
    }
    let kotlin = modules.iter().find_map(|t| {
        let k = t.jvm.as_ref()?.kt.as_ref()?;
        Some(kotlin_opts(k, kotlin_toolchain(cx.gensrc, &t.label)))
    });
    JvmModule {
        name: FLAT_MODULE_NAME.to_string(),
        roots: all,
        test: false,
        module_deps: Vec::new(),
        libraries: libs,
        friends: Vec::new(),
        kotlin: kotlin
            .or_else(|| modules.iter().any(|t| t.jvm.as_ref().is_some_and(|j| j.kotlin)).then(KotlinOpts::default)),
        generated: false,
        java_level: cx.toolchain_level.clone(),
    }
}

/// HG `JdkResolver`: the most frequent toolchain `java_home` (ties: first in label order).
fn jdk_home(g: &graph::TargetGraph) -> Option<String> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for h in g.iter().filter_map(|t| t.jvm.as_ref()?.jdk_home.as_deref()) {
        match counts.iter_mut().find(|(k, _)| *k == h) {
            Some((_, n)) => *n += 1,
            None => counts.push((h, 1)),
        }
    }
    let mut best: Option<(&str, usize)> = None;
    for (h, n) in counts {
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((h, n));
        }
    }
    best.map(|(h, _)| h.to_string())
}

// ---------------------------------------------------------------------------------------------------------------------
// Python
// ---------------------------------------------------------------------------------------------------------------------

/// `<output_base>/external/<repo>` (or the sibling-layout directory) of an external file.
fn external_repo_root(abs: &str, repo: &str) -> Option<String> {
    let marker = format!("/{repo}/");
    let i = abs.find(&marker)?;
    abs.get(..i + marker.len() - 1).map(str::to_string)
}

/// The directory of `site-packages` that contains `abs`, if any.
fn site_packages_dir(abs: &str) -> Option<String> {
    let i = abs.find("/site-packages/")?;
    abs.get(..i + "/site-packages".len()).map(str::to_string)
}

/// A workspace-relative directory below the workspace (`None` for `.` or paths that leave it).
fn inside_ws(path: &str) -> Option<String> {
    let n = p::normalize(path);
    if n == "." || n.starts_with("..") || n.starts_with('/') { None } else { Some(n) }
}

fn build_python(inputs: &ModelInputs, excluded_dirs: &[String]) -> Option<PyModel> {
    let g = inputs.graph;
    let r = inputs.resolver;
    let py_imported: Vec<&InfoSummary> =
        g.iter().filter(|t| t.python.is_some() && inputs.imported.contains(&t.label)).collect();
    if !py_imported.iter().any(|t| !t.external) {
        return None;
    }
    let mut ws_roots: BTreeSet<String> = BTreeSet::new();
    let mut bin_roots: BTreeSet<String> = BTreeSet::new();
    let mut abs_roots: BTreeSet<String> = BTreeSet::new();
    let ws_root = p::normalize(&r.workspace_root);
    let add_abs =
        |abs: String, ws: &mut BTreeSet<String>, out: &mut BTreeSet<String>| match p::strip_root(&ws_root, &abs)
            .filter(|_| !r.workspace_root.is_empty())
        {
            Some(rel) => {
                if let Some(d) = inside_ws(rel) {
                    ws.insert(d);
                }
            }
            None => {
                out.insert(abs);
            }
        };
    for t in &py_imported {
        let Some(py) = &t.python else { continue };
        let pkg = t.package_path();
        let repo = t.label.strip_prefix("@@").and_then(|l| l.split_once("//")).map(|(r, _)| r);
        let local = repo.and_then(|rp| r.local_repos.get(rp));
        // HG tries the import against the source tree and against `bazel-bin` and keeps the directories that exist:
        // the source tree when the target has sources there, `bazel-bin` when it has generated ones.
        let generated = !py.generated_sources.is_empty() || t.srcs.iter().any(|s| matches!(s, Place::Output(_)));
        let in_tree = t.srcs.iter().any(|s| matches!(s, Place::Workspace(_))) || !generated;
        for imp in &py.imports {
            match (t.external, local) {
                (false, _) => {
                    if let Some(d) = inside_ws(&p::join(pkg, imp)) {
                        if generated {
                            bin_roots.insert(format!("bazel-bin/{d}"));
                        }
                        if in_tree {
                            ws_roots.insert(d);
                        }
                    }
                }
                // HG `importBasePaths`: local repositories resolve against their source tree.
                (true, Some(root)) => {
                    let abs = p::join(&p::join(&p::join(&r.workspace_root, root), pkg), imp);
                    add_abs(abs, &mut ws_roots, &mut abs_roots);
                }
                (true, None) => {}
            }
        }
    }
    bin_roots.insert("bazel-bin".to_string());
    // External (non-local) Python dependencies of the imported targets, transitively (HG
    // `externalSourceDependenciesByTarget`): their `site-packages`, else their import roots, else the repository root.
    let mut visited: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&InfoSummary> = py_imported.iter().copied().collect();
    for t in &py_imported {
        visited.insert(t.label.as_str());
    }
    while let Some(t) = queue.pop_front() {
        for d in t.deps.iter().filter(|d| d.kind != DepKind::Other) {
            if !visited.insert(d.label.as_str()) {
                continue;
            }
            if let Some(dep) = g.get(&d.label) {
                queue.push_back(dep);
            }
        }
        let Some(py) = &t.python else { continue };
        let ext_files: Vec<(&str, &str)> = t
            .srcs
            .iter()
            .filter_map(|s| match s {
                Place::External { repo, abs } => Some((repo.as_str(), abs.as_str())),
                _ => None,
            })
            .collect();
        let Some(&(repo, first)) = ext_files.first() else { continue };
        let site: BTreeSet<String> = ext_files.iter().filter_map(|(_, a)| site_packages_dir(a)).collect();
        if !site.is_empty() {
            abs_roots.extend(site);
        } else if let Some(root) = external_repo_root(first, repo) {
            if py.imports.is_empty() {
                abs_roots.insert(root);
            } else {
                for imp in &py.imports {
                    abs_roots.insert(p::join(&p::join(&root, t.package_path()), imp));
                }
            }
        }
    }
    let interpreter = py_imported
        .iter()
        .find_map(|t| t.python.as_ref()?.interpreter.clone())
        .or_else(|| g.iter().find_map(|t| t.python.as_ref()?.interpreter.clone()));
    let mut extra_paths: Vec<String> = ws_roots.into_iter().collect();
    extra_paths.extend(bin_roots);
    extra_paths.extend(abs_roots);
    let mut exclude: Vec<String> = PYRIGHT_DEFAULT_EXCLUDE.iter().map(|s| s.to_string()).collect();
    for e in excluded_dirs {
        if !exclude.contains(e) {
            exclude.push(e.clone());
        }
    }
    Some(PyModel { extra_paths, interpreter, exclude })
}

// ---------------------------------------------------------------------------------------------------------------------
// Go
// ---------------------------------------------------------------------------------------------------------------------

fn build_go(inputs: &ModelInputs) -> Option<GoModel> {
    let g = inputs.graph;
    let targets: Vec<&InfoSummary> =
        g.iter().filter(|t| t.go.is_some() && !t.external && inputs.imported.contains(&t.label)).collect();
    if targets.is_empty() {
        return None;
    }
    let mut packages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for t in &targets {
        let Some(go) = &t.go else { continue };
        // HG: a `go_test` with `embed` inherits the embedded library's import path.
        let importpath = go
            .importpath
            .clone()
            .or_else(|| go.embed.iter().find_map(|e| g.get(e).and_then(|lib| lib.go.as_ref()?.importpath.clone())));
        let Some(importpath) = importpath else { continue };
        let files = packages.entry(importpath).or_default();
        files.extend(
            t.srcs.iter().filter_map(Place::workspace_rel).filter(|f| extension(f) == "go").map(str::to_string),
        );
    }
    let goroot = targets
        .iter()
        .find_map(|t| t.go.as_ref()?.goroot.clone())
        .or_else(|| g.iter().find_map(|t| t.go.as_ref()?.goroot.clone()));
    Some(GoModel { packages: packages.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect(), goroot })
}

#[cfg(test)]
mod tests;
