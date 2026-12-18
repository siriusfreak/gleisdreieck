//! The Project Structure the plugin contributes to OpenIDEA (`project-structure.set`, plugin API 1.24; OpenIDEA
//! 0.1.61+; docs/DESIGN-v4-lsp.md §2.6): source/test/resource roots, excluded folders, libraries (class jar + source
//! jar) and modules with their JDK, language level and dependencies, computed from the synced model.
//!
//! The writer of the language-server files (the in-IDE engine's S10 and the daemon's) stores it as [`FILE`]; the
//! plugin reads that file after every sync (and when a project opens: the host keeps a contribution in memory only)
//! and hands it to the host when `project.structure` is granted. A file is the one hand-over both engines share: a
//! large model does not fit one daemon reply frame (1 MiB), and the host reads ≤ 16 MiB.
//!
//! What it holds (OpenIDEA 0.1.61 consumers in brackets, verified in its source):
//! - `source_roots` / `test_roots`: the JVM source roots of the model (generated `.bazelbsp/gensrc/…` ones included)
//!   and the Python import roots inside the project [Project view marks, index scope, jdtls `sourcePaths` only for a
//!   folder without `.project`].
//! - `resource_roots` / `test_resource_roots`: the Maven-layout `src/{main,test}/resources` next to a
//!   `src/{main,test}/{java,kotlin,scala}` source root, when they exist (the model has no resource information).
//! - `excluded`: Bazel's convenience symlinks (`bazel-bin`, `bazel-out`, `bazel-testlogs`, `bazel-<workspace>`),
//!   jdtls' output folder, the plugin's own `.bazelbsp/` internals (not `gensrc`) and the project view's `-dir`
//!   exclusions [index, search, file watching, External Libraries scan].
//! - `libraries`: every class jar of the model except module output jars, with its source jar; scope `test` when only
//!   test modules use it [External Libraries, the run classpath of IDE-launched Java runs, MCP readable roots, jdtls
//!   `referencedLibraries` (ignored for the `.project` the plugin writes), java-analyzer `replaceLibraries` (absorbed
//!   by the sink module of `java-analyzer.toml`, see [`crate::java_analyzer`])].
//! - `modules`: one per classpath world ([`crate::java_analyzer::worlds`]); the largest is the root module `.`, the
//!   others sit at the common folder of their sources (or `.bazelbsp/worlds/<name>`). JDK (the Java toolchain's home;
//!   the host accepts only a JDK it lists, so the plugin retries without one), language level, and dependencies:
//!   the world's jars in classpath order, then the worlds it uses [module JDK and language level of the root module:
//!   jdtls compiler level and JDK, Run of a Java file, Build Project; dependencies: Build Project of the root module].

use crate::java_analyzer;
use gd_sync::model::{JvmModel, LibOrigin, ProjectModel};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Project-relative path of the hand-over file.
pub const FILE: &str = ".bazelbsp/project-structure.json";
/// Format version of [`FILE`].
pub const VERSION: u32 = 1;
/// The most folders, libraries and modules one contribution may hold (OpenIDEA `project_structure::MAX_ENTRIES`).
pub const MAX_ENTRIES: usize = 100_000;
/// Folder of the modules of classpath worlds that have no folder of their own.
pub const WORLDS_DIR: &str = ".bazelbsp/worlds";
/// The `.bazelbsp/` folders that hold the plugin's own Starlark (the IntelliJ aspect, generated-source rules):
/// excluded so that they stay out of search and Find Usages. `.bazelbsp/gensrc` is a source root.
pub const BAZELBSP_INTERNAL: [&str; 5] =
    [".bazelbsp/common", ".bazelbsp/config", ".bazelbsp/intellij", ".bazelbsp/modules", ".bazelbsp/gd"];
/// Bazel's convenience symlinks (plus `bazel-<workspace directory name>`).
pub const BAZEL_SYMLINKS: [&str; 3] = ["bazel-bin", "bazel-out", "bazel-testlogs"];

/// A library (`project-structure.library`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    /// Unique within the contribution.
    pub name: String,
    /// Absolute class jars.
    pub classes: Vec<String>,
    /// Absolute source jars.
    pub sources: Vec<String>,
    /// `compile` or `test`.
    pub scope: String,
}

/// A module dependency (`project-structure.module-dependency`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Dependency {
    /// `library` or `module`.
    pub kind: String,
    /// Library name or module path.
    pub target: String,
    /// `compile` or `test`.
    pub scope: String,
}

/// A module (`project-structure.module-settings`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Module {
    /// Project-relative folder (`.` = the root).
    pub path: String,
    /// The classpath world it stands for (java-analyzer.toml module name).
    pub world: String,
    /// Absolute JDK home (the host accepts only a JDK it lists).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jdk: Option<String>,
    /// `8`, `11`, `17`, `21`, …
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_level: Option<String>,
    /// Classpath order: libraries, then modules.
    pub dependencies: Vec<Dependency>,
}

/// The contribution ([`FILE`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Contribution {
    /// [`VERSION`].
    pub version: u32,
    /// Project-relative, `/`-separated folders (`.` = the root).
    pub source_roots: Vec<String>,
    /// Test source folders.
    pub test_roots: Vec<String>,
    /// Resource folders.
    pub resource_roots: Vec<String>,
    /// Test resource folders.
    pub test_resource_roots: Vec<String>,
    /// Excluded folders.
    pub excluded: Vec<String>,
    /// Libraries.
    pub libraries: Vec<Library>,
    /// Modules.
    pub modules: Vec<Module>,
    /// What had to be left out (logged by the plugin).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Contribution {
    /// Folders, libraries and modules (what [`MAX_ENTRIES`] bounds).
    pub fn entries(&self) -> usize {
        self.source_roots.len()
            + self.test_roots.len()
            + self.resource_roots.len()
            + self.test_resource_roots.len()
            + self.excluded.len()
            + self.libraries.len()
            + self.modules.len()
    }

    /// Nothing to contribute.
    pub fn is_empty(&self) -> bool {
        self.entries() == 0
    }

    /// Byte-stable JSON (pretty, trailing newline).
    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into());
        s.push('\n');
        s
    }

    /// Parses [`FILE`]; `None` for another format version or malformed text.
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str::<Self>(text).ok().filter(|c| c.version == VERSION)
    }

    /// The same without module JDKs (when the host does not list the toolchain's JDK).
    pub fn without_jdks(&self) -> Self {
        let mut c = self.clone();
        for m in &mut c.modules {
            m.jdk = None;
        }
        c
    }
}

/// Where the project lies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    /// The project root is the workspace root (Bazel's convenience symlinks are inside it).
    pub at_workspace_root: bool,
    /// The workspace directory's name (`bazel-<name>` symlink).
    pub workspace_name: String,
}

/// A project-relative folder as the host takes it (`""` → `.`); `None` when it leaves the project or is absolute.
fn folder(p: &str) -> Option<String> {
    let p = p.trim_end_matches('/');
    if p.starts_with('/') || p.split('/').any(|s| s == "..") || p.contains(':') {
        return None;
    }
    Some(if p.is_empty() { ".".to_string() } else { p.to_string() })
}

fn push_unique(v: &mut Vec<String>, s: String, seen: &mut BTreeSet<String>) {
    if seen.insert(s.clone()) {
        v.push(s);
    }
}

/// The deepest folder that contains every path (`""` when they share none).
fn common_dir(paths: &[String]) -> String {
    let mut it = paths.iter().filter(|p| !p.is_empty() && *p != ".");
    let Some(first) = it.next() else { return String::new() };
    let mut common: Vec<&str> = first.split('/').collect();
    for p in it {
        let segs: Vec<&str> = p.split('/').collect();
        let n = common.iter().zip(&segs).take_while(|(a, b)| a == b).count();
        common.truncate(n);
    }
    common.join("/")
}

fn sanitize(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect()
}

/// The `src/main/resources`-style sibling of a Maven-layout source root (`…/src/main/java` → `…/src/main/resources`).
fn resource_sibling(root: &str) -> Option<String> {
    let (parent, last) = root.rsplit_once('/')?;
    if !matches!(last, "java" | "kotlin" | "scala") {
        return None;
    }
    let (grand, kind) = parent.rsplit_once('/')?;
    if !matches!(kind, "main" | "test") || gd_core::paths::file_name(grand) != "src" {
        return None;
    }
    Some(format!("{parent}/resources"))
}

/// The contribution of a model rebased onto the project root (`crate::rebase_model`). `exists` tells whether a
/// project-relative folder or an absolute jar exists.
pub fn contribution(m: &ProjectModel, cx: &Context, exists: &dyn Fn(&str) -> bool) -> Contribution {
    let mut c = Contribution { version: VERSION, ..Contribution::default() };
    let mut seen_roots = BTreeSet::new();
    if let Some(j) = &m.java {
        for r in &j.source_roots {
            let Some(f) = folder(&r.path) else { continue };
            let list = if r.test { &mut c.test_roots } else { &mut c.source_roots };
            push_unique(list, f, &mut seen_roots);
        }
        let mut res_seen = BTreeSet::new();
        for r in &j.source_roots {
            if let Some(res) = resource_sibling(&r.path).and_then(|p| folder(&p))
                && !seen_roots.contains(&res)
                && exists(&res)
            {
                let test = r.test || res.ends_with("src/test/resources");
                let list = if test { &mut c.test_resource_roots } else { &mut c.resource_roots };
                push_unique(list, res, &mut res_seen);
            }
        }
    }
    if let Some(py) = &m.python {
        for p in &py.extra_paths {
            if p.starts_with("bazel-") {
                continue;
            }
            if let Some(f) = folder(p).filter(|f| f != ".") {
                push_unique(&mut c.source_roots, f, &mut seen_roots);
            }
        }
    }
    let mut excluded_seen = BTreeSet::new();
    let mut excluded: Vec<String> = Vec::new();
    if cx.at_workspace_root {
        // Symlinks into the output base: not checked (a host `exists` may refuse a link that leaves the project), an
        // excluded folder that is missing is harmless.
        let own = (!cx.workspace_name.is_empty()).then(|| format!("bazel-{}", cx.workspace_name));
        for s in BAZEL_SYMLINKS.iter().map(|s| s.to_string()).chain(own) {
            push_unique(&mut excluded, s, &mut excluded_seen);
        }
    }
    for s in std::iter::once(crate::DEFAULT_OUTPUT_DIR).chain(BAZELBSP_INTERNAL) {
        if exists(s) {
            push_unique(&mut excluded, s.to_string(), &mut excluded_seen);
        }
    }
    for d in &m.excluded_dirs {
        if let Some(f) = folder(d).filter(|f| f != "." && !seen_roots.contains(f)) {
            push_unique(&mut excluded, f, &mut excluded_seen);
        }
    }
    c.excluded = excluded;
    if let Some(j) = &m.java {
        let (libraries, by_jar) = libraries(j, exists);
        c.libraries = libraries;
        c.modules = modules(j, &by_jar, &c.libraries, exists);
    }
    if c.entries() > MAX_ENTRIES {
        c.warnings.push(format!(
            "{} libraries left out: the contribution would hold more than {MAX_ENTRIES} folders, libraries and modules",
            c.libraries.len()
        ));
        c.libraries.clear();
        for m in &mut c.modules {
            m.dependencies.retain(|d| d.kind != "library");
        }
    }
    c
}

/// The model's libraries (module output jars left out) and the unique library name of each class jar.
fn libraries(j: &JvmModel, exists: &dyn Fn(&str) -> bool) -> (Vec<Library>, HashMap<String, String>) {
    // Scope: `test` when only test modules use it (a flat model has no modules: everything is `compile`).
    let mut used_by_main: BTreeSet<&str> = BTreeSet::new();
    let mut used_by_test: BTreeSet<&str> = BTreeSet::new();
    for x in &j.modules {
        for n in &x.libraries {
            if x.test {
                used_by_test.insert(n.as_str());
            } else {
                used_by_main.insert(n.as_str());
            }
        }
    }
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut by_jar: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for l in &j.libraries {
        if l.origin == LibOrigin::Module || !l.class_jar.starts_with('/') || by_jar.contains_key(&l.class_jar) {
            continue;
        }
        if !exists(&l.class_jar) {
            continue;
        }
        let base =
            if l.name.trim().is_empty() { gd_core::paths::file_name(&l.class_jar).to_string() } else { l.name.clone() };
        let mut name = base.clone();
        if names.contains(&name) {
            name = format!("{base} ({})", gd_core::paths::file_name(&l.class_jar));
            let mut n = 2;
            while names.contains(&name) {
                name = format!("{base} ({n})");
                n += 1;
            }
        }
        names.insert(name.clone());
        by_jar.insert(l.class_jar.clone(), name.clone());
        let test = !used_by_main.contains(l.name.as_str()) && used_by_test.contains(l.name.as_str());
        let sources = l.source_jar.iter().filter(|s| s.starts_with('/') && exists(s)).cloned().collect();
        out.push(Library {
            name,
            classes: vec![l.class_jar.clone()],
            sources,
            scope: if test { "test" } else { "compile" }.into(),
        });
    }
    (out, by_jar)
}

/// One module per classpath world (module docs).
fn modules(
    j: &JvmModel,
    by_jar: &HashMap<String, String>,
    libraries: &[Library],
    exists: &dyn Fn(&str) -> bool,
) -> Vec<Module> {
    let mut worlds = java_analyzer::worlds(j, &|p: &str| {
        if p.starts_with('/') {
            exists(p)
        } else {
            // Roots were already filtered by the sync; a world must not lose them to a missing generated folder.
            true
        }
    });
    worlds.retain(|w| !(w.sources.is_empty() && w.test_sources.is_empty()));
    if worlds.is_empty() {
        return Vec::new();
    }
    // The largest world is the root module; the others keep the catalogue order.
    let primary = worlds
        .iter()
        .enumerate()
        .max_by(|(ia, a), (ib, b)| a.members.cmp(&b.members).then(ib.cmp(ia)))
        .map(|(i, _)| i)
        .unwrap_or(0);
    // The root module first, then the others in catalogue order.
    let first = worlds.remove(primary);
    worlds.insert(0, first);
    let mut paths: BTreeMap<String, String> = BTreeMap::new();
    let mut used: BTreeSet<String> = BTreeSet::new();
    for (i, w) in worlds.iter().enumerate() {
        let all: Vec<String> = w.sources.iter().chain(&w.test_sources).cloned().collect();
        let dir = common_dir(&all);
        let path = match folder(&dir) {
            _ if i == 0 => ".".to_string(),
            Some(d) if d != "." && !used.contains(&d) => d,
            _ => {
                let mut p = format!("{WORLDS_DIR}/{}", sanitize(&w.name));
                let mut n = 2;
                while used.contains(&p) {
                    p = format!("{WORLDS_DIR}/{}-{n}", sanitize(&w.name));
                    n += 1;
                }
                p
            }
        };
        used.insert(path.clone());
        paths.insert(w.name.clone(), path);
    }
    let scope_of: HashMap<&str, &str> = libraries.iter().map(|l| (l.name.as_str(), l.scope.as_str())).collect();
    let jdk = j.jdk_home.clone().filter(|h| h.starts_with('/'));
    let mut out: Vec<Module> = Vec::new();
    for w in &worlds {
        let mut deps: Vec<Dependency> = Vec::new();
        let mut seen = BTreeSet::new();
        for jar in &w.classpath {
            if let Some(name) = by_jar.get(jar)
                && seen.insert(name.clone())
            {
                let scope = scope_of.get(name.as_str()).copied().unwrap_or("compile");
                deps.push(Dependency { kind: "library".into(), target: name.clone(), scope: scope.into() });
            }
        }
        for d in &w.dependencies {
            if let Some(p) = paths.get(d) {
                deps.push(Dependency { kind: "module".into(), target: p.clone(), scope: "compile".into() });
            }
        }
        out.push(Module {
            path: paths.get(&w.name).cloned().unwrap_or_else(|| ".".into()),
            world: w.name.clone(),
            jdk: jdk.clone(),
            language_level: w.level.map(|l| l.to_string()),
            dependencies: deps,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_sync::model::{JvmLibrary, JvmModule, PyModel, SourceRoot};

    fn lib(name: &str, jar: &str, src: Option<&str>) -> JvmLibrary {
        JvmLibrary {
            name: name.into(),
            class_jar: jar.into(),
            source_jar: src.map(str::to_string),
            origin: LibOrigin::External,
        }
    }

    fn module(name: &str, roots: &[&str], test: bool, libs: &[&str], deps: &[&str]) -> JvmModule {
        JvmModule {
            name: name.into(),
            roots: roots.iter().map(|s| s.to_string()).collect(),
            test,
            libraries: libs.iter().map(|s| s.to_string()).collect(),
            module_deps: deps.iter().map(|s| s.to_string()).collect(),
            java_level: Some("21".into()),
            ..JvmModule::default()
        }
    }

    const M: &str = "/ob/external/rules_jvm_external++maven+maven/v1/https/repo1/";
    const T: &str = "/ob/external/rules_jvm_external++maven+maven_teamcity/v1/https/repo1/";

    fn model() -> ProjectModel {
        let root = |p: &str, test: bool| SourceRoot { path: p.into(), test, ..SourceRoot::default() };
        ProjectModel {
            java: Some(JvmModel {
                source_roots: vec![
                    root(".bazelbsp/gensrc/jvm/1", false),
                    root("java/app/src/main/java", false),
                    root("java/app/src/test/java", true),
                    root("plugins/tc/src/main/kotlin", false),
                ],
                libraries: vec![
                    lib("@maven//:guava", &format!("{M}guava-33.jar"), Some(&format!("{M}guava-33-sources.jar"))),
                    lib("@maven//:junit", &format!("{M}junit-4.jar"), None),
                    lib("@maven_teamcity//:guava", &format!("{T}guava-30.jar"), None),
                    lib("//kotlin:out", "/ob/bazel-out/kotlin/out.jar", None),
                    JvmLibrary {
                        name: "//kotlin:lib".into(),
                        class_jar: "/ob/bazel-out/kotlin/lib.jar".into(),
                        origin: LibOrigin::Module,
                        ..JvmLibrary::default()
                    },
                ],
                java_level: Some("21".into()),
                jdk_home: Some("/ob/external/remotejdk21".into()),
                kotlin_present: true,
                modules: vec![
                    module("java.app", &["java/app/src/main/java"], false, &["@maven//:guava"], &[]),
                    module("java.app2", &["java/app/src/main/java"], false, &["@maven//:guava"], &[]),
                    module("java.app_test", &["java/app/src/test/java"], true, &["@maven//:junit"], &["java.app"]),
                    module(
                        "plugins.tc",
                        &["plugins/tc/src/main/kotlin"],
                        false,
                        &["@maven_teamcity//:guava", "//kotlin:out"],
                        &["java.app"],
                    ),
                ],
            }),
            python: Some(PyModel {
                extra_paths: vec!["py/lib".into(), "bazel-bin/py".into(), "/abs/site-packages".into()],
                ..PyModel::default()
            }),
            excluded_dirs: vec!["experimental".into()],
            ..ProjectModel::default()
        }
    }

    fn cx() -> Context {
        Context { at_workspace_root: true, workspace_name: "ws".into() }
    }

    #[test]
    fn roots_excluded_libraries_and_world_modules() {
        let on_disk = [".bazelbsp/config", ".bazelbsp/intellij", "java/app/src/main/resources"];
        let exists = |p: &str| p.starts_with('/') || on_disk.contains(&p);
        let c = contribution(&model(), &cx(), &exists);
        assert_eq!(
            c.source_roots,
            [".bazelbsp/gensrc/jvm/1", "java/app/src/main/java", "plugins/tc/src/main/kotlin", "py/lib"]
        );
        assert_eq!(c.test_roots, ["java/app/src/test/java"]);
        assert_eq!(c.resource_roots, ["java/app/src/main/resources"]);
        assert!(c.test_resource_roots.is_empty());
        assert_eq!(
            c.excluded,
            [
                "bazel-bin",
                "bazel-out",
                "bazel-testlogs",
                "bazel-ws",
                ".bazelbsp/config",
                ".bazelbsp/intellij",
                "experimental"
            ]
        );
        let libs: Vec<(&str, &str)> = c.libraries.iter().map(|l| (l.name.as_str(), l.scope.as_str())).collect();
        assert_eq!(
            libs,
            [
                ("@maven//:guava", "compile"),
                ("@maven//:junit", "test"),
                ("@maven_teamcity//:guava", "compile"),
                ("//kotlin:out", "compile")
            ]
        );
        assert_eq!(c.libraries[0].sources, [format!("{M}guava-33-sources.jar")]);
        // Two worlds: maven (3 members, the root module) and maven_teamcity (its own folder).
        let mods: Vec<(&str, &str)> = c.modules.iter().map(|m| (m.path.as_str(), m.world.as_str())).collect();
        assert_eq!(mods, [(".", "maven"), ("plugins/tc/src/main/kotlin", "maven_teamcity")]);
        assert_eq!(c.modules[0].language_level.as_deref(), Some("21"));
        assert_eq!(c.modules[0].jdk.as_deref(), Some("/ob/external/remotejdk21"));
        let deps = |i: usize| -> Vec<(String, String)> {
            c.modules[i].dependencies.iter().map(|d| (d.kind.clone(), d.target.clone())).collect()
        };
        assert_eq!(deps(0), [("library".into(), "@maven//:guava".into()), ("library".into(), "@maven//:junit".into())]);
        assert_eq!(
            deps(1),
            [
                ("library".into(), "@maven_teamcity//:guava".into()),
                ("library".into(), "//kotlin:out".into()),
                ("module".into(), ".".into())
            ]
        );
        assert!(c.warnings.is_empty());
        let text = c.to_json();
        assert_eq!(Contribution::parse(&text), Some(c.clone()));
        assert_eq!(c.without_jdks().modules.iter().filter(|m| m.jdk.is_some()).count(), 0);
    }

    #[test]
    fn below_the_workspace_root_no_symlinks_and_missing_jars_are_left_out() {
        let exists = |p: &str| !p.contains("junit") && !p.starts_with("bazel-");
        let c = contribution(&model(), &Context { at_workspace_root: false, workspace_name: "ws".into() }, &exists);
        assert!(c.excluded.iter().all(|e| !e.starts_with("bazel-")));
        assert!(c.libraries.iter().all(|l| l.name != "@maven//:junit"));
        assert!(c.modules.iter().flat_map(|m| &m.dependencies).all(|d| d.target != "@maven//:junit"));
    }

    #[test]
    fn duplicate_library_names_get_the_jar_name() {
        let mut m = model();
        let j = m.java.as_mut().unwrap();
        j.libraries.push(lib("@maven//:guava", "/ob/other/guava-android.jar", None));
        let c = contribution(&m, &cx(), &|_| true);
        let names: Vec<&str> = c.libraries.iter().map(|l| l.name.as_str()).collect();
        assert!(names.contains(&"@maven//:guava (guava-android.jar)"), "{names:?}");
    }

    #[test]
    fn over_the_host_limit_libraries_are_dropped() {
        let mut m = model();
        let j = m.java.as_mut().unwrap();
        for i in 0..MAX_ENTRIES {
            j.libraries.push(lib(&format!("@maven//:a{i}"), &format!("{M}a{i}.jar"), None));
        }
        let c = contribution(&m, &cx(), &|_| true);
        assert!(c.libraries.is_empty() && c.entries() <= MAX_ENTRIES);
        assert_eq!(c.warnings.len(), 1);
        assert!(c.modules.iter().flat_map(|m| &m.dependencies).all(|d| d.kind == "module"));
    }

    #[test]
    fn helpers() {
        assert_eq!(folder(""), Some(".".into()));
        assert_eq!(folder("a/b/"), Some("a/b".into()));
        assert_eq!(folder("../x"), None);
        assert_eq!(folder("/abs"), None);
        assert_eq!(common_dir(&["a/b/c".into(), "a/b/d".into()]), "a/b");
        assert_eq!(common_dir(&["a/b".into(), "c".into()]), "");
        assert_eq!(resource_sibling("x/src/main/java"), Some("x/src/main/resources".into()));
        assert_eq!(resource_sibling("src/test/kotlin"), Some("src/test/resources".into()));
        assert_eq!(resource_sibling("x/java"), None);
        assert_eq!(Contribution::parse("{\"version\":0}"), None);
    }
}
