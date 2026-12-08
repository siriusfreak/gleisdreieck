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
}

/// The JVM part of the model (one Eclipse project).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmModel {
    /// Sorted by path.
    pub source_roots: Vec<SourceRoot>,
    /// Sorted by name, then class jar; one entry per class jar.
    pub libraries: Vec<JvmLibrary>,
    /// Highest Java language level of the modules, normalised (`"8"`, `"11"`, `"21"`).
    pub java_level: Option<String>,
    /// Absolute JDK home of the Java toolchain (the most frequent one).
    pub jdk_home: Option<String>,
    /// Some module is a Kotlin target or has Kotlin sources.
    pub kotlin_present: bool,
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
            SourceRoot { path: root.clone(), test: !prod, excluding }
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
    fn add_jars(&mut self, name: &str, jars: &[JarSummary], built: bool) {
        for j in jars {
            let Some(class) = pick_jar(j, built) else { continue };
            if !self.seen.insert(class.clone()) {
                continue;
            }
            let source_jar = j.source_jar.clone().filter(|s| s != class);
            self.out.push(JvmLibrary { name: name.to_string(), class_jar: class.clone(), source_jar });
        }
    }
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
    let modules: Vec<&InfoSummary> = g.iter().filter(|t| is_jvm_module(t, inputs.imported)).collect();
    let module_labels: HashSet<&str> = modules.iter().map(|t| t.label.as_str()).collect();
    let mut libs = Libraries::default();
    let mut kotlin_present = false;
    let mut level: Option<(u32, String)> = None;
    for m in &modules {
        let Some(jvm) = &m.jvm else { continue };
        let kotlin = jvm.kotlin || m.srcs.iter().filter_map(Place::workspace_rel).any(|f| extension(f) == "kt");
        kotlin_present |= kotlin;
        if module_needs_output_jar(m) {
            libs.add_jars(&m.label, &jvm.jars, opts.built);
        }
        if !jvm.generated_jars.is_empty() {
            libs.add_jars(&format!("{}_generated", m.label), &jvm.generated_jars, opts.built);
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
            libs.add_jars(&dep.label, &jvm.jars, opts.built);
            queue.push_back(dep);
        }
    }
    if kotlin_present {
        for t in g.iter().filter(|t| is_kotlin_stdlib(t)) {
            if let Some(jvm) = &t.jvm {
                libs.add_jars(KOTLIN_STDLIB_LIBRARY_NAME, &jvm.jars, opts.built);
            }
        }
    }
    let mut libraries = libs.out;
    libraries.sort_by(|a, b| (&a.name, &a.class_jar).cmp(&(&b.name, &b.class_jar)));
    Some(JvmModel { source_roots, libraries, java_level: level.map(|(_, s)| s), jdk_home: jdk_home(g), kotlin_present })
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
