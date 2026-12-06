#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Language-server-facing project model (WP8c); serde.

use crate::{graph, paths};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ProjectModel {
    pub java: Option<JvmModel>,
    pub python: Option<PyModel>,
    pub go: Option<GoModel>,
    pub excluded_dirs: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct SourceRoot {
    /// Workspace-relative directory.
    pub path: String,
    pub test: bool,
    pub excluding: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmLibrary {
    pub name: String,
    /// Absolute.
    pub class_jar: String,
    pub source_jar: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct JvmModel {
    pub source_roots: Vec<SourceRoot>,
    pub libraries: Vec<JvmLibrary>,
    pub java_level: Option<String>,
    pub jdk_home: Option<String>,
    pub kotlin_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct PyModel {
    pub extra_paths: Vec<String>,
    pub interpreter: Option<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GoModel {
    /// `(import path, files)`.
    pub packages: Vec<(String, Vec<String>)>,
    pub goroot: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct ModelInputs<'a> {
    pub graph: &'a graph::TargetGraph,
    pub imported: &'a BTreeSet<String>,
    pub resolver: &'a paths::PathResolver,
    pub view: &'a gd_projectview::ProjectView,
}

/// Two-phase so the engine can time-slice file reads (≤ 200 per tick, ≤ 2 000 total):
/// 1. ws-rel Java/Kotlin files whose `package` line is needed (ambiguous source roots only);
pub fn package_reads_needed(inputs: &ModelInputs) -> Vec<String> {
    todo!()
}

/// 2. the model, given the package declarations that could be read (missing entries → convention fallback).
///
/// Source roots: rules_java convention first (java/, javatests/, src/{main,test}/{java,kotlin}), package declaration
/// when ambiguous, nested roots → `excluding`; libraries = jars of non-imported JVM deps (§4.2.6).
pub fn build(inputs: &ModelInputs, packages: &BTreeMap<String, String>) -> ProjectModel {
    todo!()
}
