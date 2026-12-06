#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Per-target reduction of a `TargetIdeInfo` to what consumers need (WP8b). D12: a full `TargetIdeInfo` lives only
//! while one file is processed; only [`InfoSummary`] records are kept and persisted.

use crate::{info, paths};

/// Kind of a dependency edge, reduced from `Dependency.dependency_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum DepKind {
    Compile,
    ExportedCompile,
    Runtime,
    /// Toolchain and tool dependencies.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct DepSummary {
    pub label: String,
    pub kind: DepKind,
}

/// One JVM jar triple (absolute paths).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct JarSummary {
    pub class_jar: Option<String>,
    pub interface_jar: Option<String>,
    pub source_jar: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmSummary {
    pub main_class: Option<String>,
    pub test_class: Option<String>,
    pub jars: Vec<JarSummary>,
    pub generated_jars: Vec<JarSummary>,
    pub javac_opts: Vec<String>,
    pub jdk_home: Option<String>,
    /// Kotlin target (kotlin_target_info present).
    pub kotlin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct PySummary {
    pub imports: Vec<String>,
    /// Workspace-relative main file.
    pub main_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GoSummary {
    pub importpath: Option<String>,
}

/// Compact, serde, persisted per target: label, kind, build_file (resolved, §4.2.2 S8), tags, testonly, deps
/// (label + compile/runtime), srcs (resolved), jvm {main_class, test_class, jars (class, interface, source),
/// generated jars, javac_opts, jdk home}, python {imports, main_file}, go {importpath}, executable, external.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct InfoSummary {
    pub label: String,
    pub kind: String,
    /// Workspace-relative for the main repository, absolute otherwise; the aspect always reports `<pkg>/BUILD`
    /// (the real name is fixed by `index_from_graph`).
    pub build_file: Option<String>,
    pub tags: Vec<String>,
    pub testonly: bool,
    pub deps: Vec<DepSummary>,
    pub srcs: Vec<paths::Place>,
    pub jvm: Option<JvmSummary>,
    pub python: Option<PySummary>,
    pub go: Option<GoSummary>,
    pub executable: bool,
    pub external: bool,
}

pub fn reduce(info: &info::TargetIdeInfo, r: &paths::PathResolver) -> InfoSummary {
    todo!()
}
