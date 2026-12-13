//! Per-target reduction of a `TargetIdeInfo` to what consumers need (WP8b). D12: a full `TargetIdeInfo` lives only
//! while one file is processed; only [`InfoSummary`] records are kept and persisted.
//!
//! Consumers: [`crate::graph`] (deps, kind, executable, generator name), [`crate::index_from_graph`] (kind, tags,
//! srcs, main/test class, Python main file, BUILD file) and [`crate::model`] (srcs, jars, javac options, JDK, Python
//! imports/interpreter/generated sources, Go import path/embed/SDK). Mapping rules follow HG
//! `AspectBazelProjectMapper.createWorkspaceTarget` / `inferTargetKind` and the language plugins
//! (hirschgarten-sync.md §9.2–§9.5).

use crate::{info, paths};
use gd_core::paths as p;

/// Kind of a dependency edge, reduced from `Dependency.dependency_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum DepKind {
    /// `COMPILE_TIME` (0; absent in the JSON).
    Compile,
    /// `EXPORTED_COMPILE_TIME` (3).
    ExportedCompile,
    /// `RUNTIME` (1).
    Runtime,
    /// Toolchain (2) and tool (4) dependencies, and unknown values.
    Other,
}

impl DepKind {
    /// HG `DependencyLabel` kind of an aspect `dependency_type`.
    pub fn from_type(t: i32) -> Self {
        match t {
            info::dependency_type::COMPILE_TIME => DepKind::Compile,
            info::dependency_type::EXPORTED_COMPILE_TIME => DepKind::ExportedCompile,
            info::dependency_type::RUNTIME => DepKind::Runtime,
            _ => DepKind::Other,
        }
    }

    /// Compile or exported compile edge (the edges of a bounded `import_depth` walk).
    pub fn is_compile(self) -> bool {
        matches!(self, DepKind::Compile | DepKind::ExportedCompile)
    }
}

/// One dependency edge.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct DepSummary {
    /// Display-form label (`//a:b`, `@@repo//a:b`).
    pub label: String,
    /// Edge kind.
    pub kind: DepKind,
}

/// One JVM jar triple (absolute paths).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct JarSummary {
    /// Class jar (`binary_jars`).
    pub class_jar: Option<String>,
    /// Interface jar (ijar/hjar).
    pub interface_jar: Option<String>,
    /// Source jar.
    pub source_jar: Option<String>,
}

/// JVM part (Java, Kotlin, Scala, Java toolchains).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmSummary {
    /// `jvm_target_info.main_class` (blank → `None`).
    pub main_class: Option<String>,
    /// `jvm_target_info.test_class` (blank → `None`).
    pub test_class: Option<String>,
    /// `java_common.jars`, one entry per jar position of each `JvmOutputs`.
    pub jars: Vec<JarSummary>,
    /// `java_common.generated_jars` (annotation-processing output).
    pub generated_jars: Vec<JarSummary>,
    /// The language-level options of `java_common.javac_opts` ([`language_level_opts`]: `-source`/`-target`/
    /// `--release` with their values, `--enable-preview`); the model derives the Java level from them (HG: `-target`,
    /// `--release` in javacopts). The other options (error-prone flags, `-g`, …, ≈ 15 per target with rules_java 8)
    /// are dropped: no consumer reads them and every JVM target repeats them (D12).
    pub javac_opts: Vec<String>,
    /// Absolute `java_toolchain_info.java_home_path` (only on Java toolchain targets).
    pub jdk_home: Option<String>,
    /// The levels and boot JDK of a Java toolchain target (`None` elsewhere; boxed: every JVM target carries the
    /// field, D12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<Box<ToolchainSummary>>,
    /// Kotlin target (kotlin_target_info present).
    pub kotlin: bool,
    /// The parts of `kotlin_target_info` kotlin-lsp's `workspace.json` needs (`None` for non-Kotlin targets; absent in
    /// snapshots of 0.1.1 and earlier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kt: Option<KotlinSummary>,
}

/// `java_toolchain_info` levels (docs/DESIGN-v4-lsp.md §2.3).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ToolchainSummary {
    /// `source_version`: the default `-source` level (`--java_language_version`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_version: Option<String>,
    /// `target_version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    /// Absolute `boot_classpath_java_home_path`: the JDK whose API the code compiles against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_jdk_home: Option<String>,
}

/// Kotlin compiler settings of a Kotlin target (`kotlin_target_info`), reduced to what an IDE model uses.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct KotlinSummary {
    /// `-language-version` (blank → `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_version: Option<String>,
    /// `-api-version`. Always `None` since v4: the aspect writes the *language* version into `api_version`
    /// (`kotlin_info.bzl:281`), so the model takes the API version from `-api-version` in [`KotlinSummary::opts`] or
    /// from the companion aspect's `gd_kotlin.api_version` (docs/DESIGN-v4-lsp.md §2.2). Older snapshots may have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    /// The analysis-relevant `kotlinc_opts` (`-jvm-target=21`, `-opt-in=…`, some `-X…` flags), in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opts: Vec<String>,
    /// Absolute compiler plugin jars (`kotlinc_plugin_infos[].plugin_jars`); a jar rules_jvm_external made from a
    /// downloaded one (`bazel-out/…/processed_x.jar`) is replaced by the downloaded jar in the output base, which
    /// exists without a build (docs/DESIGN-v4-lsp.md §2.2 item 1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_jars: Vec<String>,
    /// Compiler plugin options as kotlinc spells them: `plugin:<id>:<key>=<value>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_options: Vec<String>,
    /// Display labels of `associates` (friend modules: `internal` declarations are visible).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associates: Vec<String>,
    /// The Kotlin standard library of the toolchain (`kotlin_target_info.stdlib_jars`; docs/DESIGN-v4-lsp.md §2.2
    /// item 4). Absent in snapshots of 0.1.2 and earlier.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stdlib: Vec<JarSummary>,
}

/// Python part.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct PySummary {
    /// `imports` attribute, relative to the package directory.
    pub imports: Vec<String>,
    /// Workspace-relative main file: `python_target_info.main`, else `<name>.py` among the sources of a runnable
    /// target (Bazel's default `main`).
    pub main_file: Option<String>,
    /// Absolute interpreter: `interpreter_path`, else the `interpreter` artifact (HG Python SDK).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<String>,
    /// Absolute `generated_sources` (generated-only targets; under `bazel-out`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_sources: Vec<String>,
}

/// Go part.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GoSummary {
    /// `go_target_info.import_path` (blank → `None`; a `go_test` usually inherits it through `embed`).
    pub importpath: Option<String>,
    /// Display-form labels of `go_target_info.embed`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embed: Vec<String>,
    /// Absolute GOROOT: two directories above the `sdk_home_path` `go` binary (HG `GoWorkspaceImporter`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goroot: Option<String>,
}

/// Compact, serde, persisted per target: label, kind, build_file (resolved, §4.2.2 S8), tags, testonly, deps
/// (label + compile/runtime), srcs (resolved), jvm {main_class, test_class, jars (class, interface, source),
/// generated jars, javac_opts, jdk home}, python {imports, main_file}, go {importpath}, executable, external.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct InfoSummary {
    /// Display-form label (`//pkg:name`, `@@canonical//pkg:name`).
    pub label: String,
    /// Rule class (`""` for tombstones of `no-ide` targets).
    pub kind: String,
    /// Workspace-relative for the main repository, absolute otherwise; the aspect always reports `<pkg>/BUILD`
    /// (the real name is fixed by `index_from_graph`).
    pub build_file: Option<String>,
    /// `tags` attribute.
    pub tags: Vec<String>,
    /// `testonly` attribute.
    pub testonly: bool,
    /// Dependencies in aspect order, without duplicates.
    pub deps: Vec<DepSummary>,
    /// Resolved `srcs` (source and generated files).
    pub srcs: Vec<paths::Place>,
    /// JVM data.
    pub jvm: Option<JvmSummary>,
    /// Python data.
    pub python: Option<PySummary>,
    /// Go data.
    pub go: Option<GoSummary>,
    /// `executable_info` present (HG: promotes a library rule to BINARY).
    pub executable: bool,
    /// Not in the main repository.
    pub external: bool,
    /// `generator_name` (blank → `None`): links a macro-generated target to an alias root (HG
    /// `WorkspaceTargetGraphBuilder`, BAZEL-3048).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator_name: Option<String>,
}

impl InfoSummary {
    /// HG `inferTargetKind`: test rule.
    pub fn is_test(&self) -> bool {
        gd_index::guess_kind(&self.kind).0
    }

    /// HG `TargetKind.isExecutable` after `inferTargetKind`: a binary or test rule, or any rule with
    /// `executable_info`.
    pub fn is_runnable(&self) -> bool {
        let (test, binary) = gd_index::guess_kind(&self.kind);
        test || binary || self.executable
    }

    /// The target name (`"b"` of `"//a:b"`).
    pub fn name(&self) -> &str {
        self.label.rsplit_once(':').map_or(self.label.as_str(), |(_, n)| n)
    }

    /// The package path without repository (`"a/b"` of `"@@r//a/b:x"`, `""` for the root package).
    pub fn package_path(&self) -> &str {
        let pkg = self.label.rsplit_once(':').map_or(self.label.as_str(), |(p, _)| p);
        pkg.split_once("//").map_or(pkg, |(_, p)| p)
    }
}

/// javac options that select the language level, kept in order with their values: `-source`/`--source`,
/// `-target`/`--target`, `--release`/`-release` (separate value or `=value`), `--enable-preview`.
pub fn language_level_opts(opts: &[String]) -> Vec<String> {
    const WITH_VALUE: [&str; 6] = ["-source", "--source", "-target", "--target", "--release", "-release"];
    let mut out = Vec::new();
    let mut it = opts.iter();
    while let Some(o) = it.next() {
        let o_t = o.trim();
        if WITH_VALUE.contains(&o_t) {
            out.push(o_t.to_string());
            if let Some(v) = it.next() {
                out.push(v.trim().to_string());
            }
        } else if o_t == "--enable-preview"
            || WITH_VALUE.iter().any(|f| o_t.strip_prefix(f).is_some_and(|rest| rest.starts_with('=')))
        {
            out.push(o_t.to_string());
        }
    }
    out
}

fn non_blank(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() { None } else { Some(t.to_string()) }
}

fn jar_triples(outputs: &[info::JvmOutputs], r: &paths::PathResolver) -> Vec<JarSummary> {
    let mut out = Vec::new();
    for o in outputs {
        let n = o.binary_jars.len().max(o.interface_jars.len()).max(o.source_jars.len());
        for i in 0..n {
            let j = JarSummary {
                class_jar: o.binary_jars.get(i).map(|a| r.abs(a)),
                interface_jar: o.interface_jars.get(i).map(|a| r.abs(a)),
                source_jar: o.source_jars.get(i).map(|a| r.abs(a)),
            };
            if !out.contains(&j) {
                out.push(j);
            }
        }
    }
    out
}

fn reduce_jvm(info: &info::TargetIdeInfo, r: &paths::PathResolver) -> Option<JvmSummary> {
    if info.java_common.is_none()
        && info.jvm_target_info.is_none()
        && info.kotlin_target_info.is_none()
        && info.java_toolchain_info.is_none()
    {
        return None;
    }
    let common = info.java_common.as_ref();
    let jvm = info.jvm_target_info.as_ref();
    let tc = info.java_toolchain_info.as_ref();
    Some(JvmSummary {
        main_class: jvm.and_then(|j| non_blank(&j.main_class)),
        test_class: jvm.and_then(|j| non_blank(&j.test_class)),
        jars: common.map(|c| jar_triples(&c.jars, r)).unwrap_or_default(),
        generated_jars: common.map(|c| jar_triples(&c.generated_jars, r)).unwrap_or_default(),
        javac_opts: common.map(|c| language_level_opts(&c.javac_opts)).unwrap_or_default(),
        jdk_home: tc.and_then(|t| non_blank(&t.java_home_path)).map(|h| r.exec_path(&h)),
        toolchain: tc.map(|t| {
            Box::new(ToolchainSummary {
                source_version: non_blank(&t.source_version),
                target_version: non_blank(&t.target_version),
                boot_jdk_home: non_blank(&t.boot_classpath_java_home_path).map(|h| r.exec_path(&h)),
            })
        }),
        kotlin: info.kotlin_target_info.is_some(),
        kt: info.kotlin_target_info.as_ref().map(|k| reduce_kotlin(k, r)),
    })
}

/// The `kotlinc_opts` an IDE model uses, in order with their values: `-jvm-target`, `-opt-in`, `-language-version`,
/// `-api-version` and the `-X` flags of [`crate::model::ANALYSIS_X_FLAGS`]; code-generation flags are dropped (D12).
fn kotlin_analysis_opts(opts: &[String]) -> Vec<String> {
    const WITH_VALUE: [&str; 5] = ["-jvm-target", "-opt-in", "-Xopt-in", "-language-version", "-api-version"];
    let mut out = Vec::new();
    let mut it = opts.iter().map(|o| o.trim()).filter(|o| !o.is_empty());
    while let Some(o) = it.next() {
        let flag = o.split_once('=').map_or(o, |(f, _)| f);
        if WITH_VALUE.contains(&flag) {
            out.push(o.to_string());
            if flag == o
                && let Some(v) = it.next()
            {
                out.push(v.to_string());
            }
        } else if crate::model::ANALYSIS_X_FLAGS.contains(&flag) {
            out.push(o.to_string());
        }
    }
    out
}

fn reduce_kotlin(k: &info::KotlinTargetInfo, r: &paths::PathResolver) -> KotlinSummary {
    let mut plugin_jars: Vec<String> = Vec::new();
    let mut plugin_options: Vec<String> = Vec::new();
    for p in &k.kotlinc_plugin_infos {
        for j in &p.plugin_jars {
            let abs = r.abs(j);
            let abs = crate::model::raw_repository_jar(&abs, r).unwrap_or(abs);
            if !plugin_jars.contains(&abs) {
                plugin_jars.push(abs);
            }
        }
        for o in &p.kotlinc_plugin_options {
            let opt = format!("plugin:{}:{}", o.plugin_id.trim(), o.option_value.trim());
            if !o.plugin_id.trim().is_empty() && !plugin_options.contains(&opt) {
                plugin_options.push(opt);
            }
        }
    }
    let mut associates: Vec<String> = Vec::new();
    for a in k.associated_targets.iter().filter(|a| !a.label.trim().is_empty()) {
        let l = gd_index::display_label(&a.label);
        if !associates.contains(&l) {
            associates.push(l);
        }
    }
    KotlinSummary {
        language_version: non_blank(&k.language_version),
        // Never `k.api_version`: the aspect fills it with the language version.
        api_version: None,
        opts: kotlin_analysis_opts(&k.kotlinc_opts),
        plugin_jars,
        plugin_options,
        associates,
        stdlib: jar_triples(&k.stdlib_jars, r),
    }
}

fn reduce_python(
    info: &info::TargetIdeInfo,
    srcs: &[paths::Place],
    r: &paths::PathResolver,
    label: &str,
) -> Option<PySummary> {
    let pti = info.python_target_info.as_ref();
    if pti.is_none() && info.py_ide_info.is_none() {
        return None;
    }
    let imports = match pti {
        Some(t) if !t.imports.is_empty() => t.imports.clone(),
        _ => info.py_ide_info.as_ref().map(|p| p.imports.clone()).unwrap_or_default(),
    };
    let mut main_file =
        pti.and_then(|t| t.main.as_ref()).and_then(|m| r.resolve(m).workspace_rel().map(str::to_string));
    let kind = info.kind.as_deref().unwrap_or_default();
    let (test, binary) = gd_index::guess_kind(kind);
    if main_file.is_none() && (test || binary || info.executable_info.is_some()) {
        // Bazel's default `main`: `<name>.py`, matched against the sources by suffix.
        let name = label.rsplit_once(':').map_or(label, |(_, n)| n);
        let main = format!("{}.py", p::file_name(name));
        let pkg = label.rsplit_once(':').map_or("", |(pk, _)| pk.split_once("//").map_or(pk, |(_, x)| x));
        let exact = p::join(pkg, &format!("{name}.py"));
        let rels = srcs.iter().filter_map(paths::Place::workspace_rel);
        main_file = rels
            .clone()
            .find(|s| *s == exact)
            .or_else(|| rels.clone().find(|s| p::file_name(s) == main))
            .map(str::to_string);
    }
    let interpreter = pti.and_then(|t| {
        non_blank(&t.interpreter_path).map(|ip| r.exec_path(&ip)).or_else(|| t.interpreter.as_ref().map(|a| r.abs(a)))
    });
    let generated_sources = pti.map(|t| t.generated_sources.iter().map(|a| r.abs(a)).collect()).unwrap_or_default();
    Some(PySummary { imports, main_file, interpreter, generated_sources })
}

fn reduce_go(info: &info::TargetIdeInfo, r: &paths::PathResolver) -> Option<GoSummary> {
    let g = info.go_target_info.as_ref()?;
    let goroot = g.sdk_home_path.as_ref().and_then(|a| {
        let bin = r.abs(a);
        p::parent(&bin).and_then(p::parent).map(str::to_string)
    });
    Some(GoSummary {
        importpath: non_blank(&g.import_path),
        embed: g.embed.iter().filter(|k| !k.label.is_empty()).map(|k| gd_index::display_label(&k.label)).collect(),
        goroot,
    })
}

/// Reduces one info (hirschgarten-sync.md §9.2): labels in display form, artifacts resolved with `r`, deps
/// deduplicated on (label, kind), blank strings dropped.
pub fn reduce(info: &info::TargetIdeInfo, r: &paths::PathResolver) -> InfoSummary {
    let label = gd_index::display_label(&info.key.label);
    let mut deps: Vec<DepSummary> = Vec::with_capacity(info.deps.len());
    let mut seen = std::collections::HashSet::with_capacity(info.deps.len());
    for d in &info.deps {
        if d.target.label.trim().is_empty() {
            continue;
        }
        let dep =
            DepSummary { label: gd_index::display_label(&d.target.label), kind: DepKind::from_type(d.dependency_type) };
        if seen.insert((dep.label.clone(), dep.kind)) {
            deps.push(dep);
        }
    }
    let mut srcs: Vec<paths::Place> = Vec::with_capacity(info.srcs.len());
    let mut seen_src = std::collections::HashSet::with_capacity(info.srcs.len());
    for a in &info.srcs {
        let place = r.resolve(a);
        if seen_src.insert(place.clone()) {
            srcs.push(place);
        }
    }
    let build_file = info.build_file_artifact_location.as_ref().map(|a| match r.resolve(a) {
        paths::Place::Workspace(rel) => rel,
        other => other.to_abs(&r.workspace_root),
    });
    deps.shrink_to_fit();
    srcs.shrink_to_fit();
    let python = reduce_python(info, &srcs, r, &label);
    InfoSummary {
        external: !label.starts_with("//"),
        kind: info.kind.as_deref().map(str::trim).unwrap_or_default().to_string(),
        build_file,
        tags: info.tags.clone(),
        testonly: info.testonly,
        deps,
        jvm: reduce_jvm(info, r),
        python,
        go: reduce_go(info, r),
        executable: info.executable_info.is_some(),
        generator_name: info.generator_name.as_deref().and_then(non_blank),
        srcs,
        label,
    }
}

#[cfg(test)]
mod tests;
