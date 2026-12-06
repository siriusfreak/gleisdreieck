//! S8 (info files → summaries) and S8b (index, package declarations, model) helpers.

use crate::{HostIo, IoError};
use gd_index::TargetIndex;
use gd_sync::model::{ModelInputs, ModelOptions, ProjectModel};
use gd_sync::paths::PathResolver;
use gd_sync::reduce::{self, InfoSummary};
use std::collections::BTreeMap;

/// Info files read per tick (§4.2.2 S8).
pub(crate) const INFOS_PER_TICK: usize = 300;
/// Package-declaration reads per tick and in total (§4.2.2 S8b).
pub(crate) const PACKAGE_READS_PER_TICK: usize = 200;
/// See [`PACKAGE_READS_PER_TICK`].
pub(crate) const PACKAGE_READS_MAX: usize = 2_000;
/// Lines scanned for a `package` declaration.
const PACKAGE_SCAN_LINES: usize = 200;

/// Why one info file could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InfoError {
    /// `read_external` failed.
    Read(IoError),
    /// The text is neither IA JSON nor text proto.
    Parse(String),
}

/// Reads, parses and reduces one info file; the full `TargetIdeInfo` is dropped before returning (D12).
pub(crate) fn read_summary(io: &mut dyn HostIo, abs: &str, r: &PathResolver) -> Result<InfoSummary, InfoError> {
    let text = io.read_external(abs).map_err(InfoError::Read)?;
    let info = if text.trim_start().starts_with('{') {
        gd_sync::info::parse_json(&text)
    } else {
        gd_sync::info::parse_textproto(&text)
    }
    .map_err(InfoError::Parse)?;
    drop(text);
    Ok(reduce::reduce(&info, r))
}

/// The two-phase model functions (`gd_sync::model`).
#[derive(Clone, Copy)]
pub(crate) struct ModelFns {
    /// Phase 1: files whose `package` line is needed.
    pub reads: for<'a> fn(&ModelInputs<'a>) -> Vec<String>,
    /// Phase 2: the model (with the "Build and Sync" flag and the package prefix, `gd_sync::model::build_with`).
    pub build: for<'a> fn(&ModelInputs<'a>, &BTreeMap<String, String>, &ModelOptions) -> ProjectModel,
}

impl std::fmt::Debug for ModelFns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ModelFns")
    }
}

impl ModelFns {
    /// `gd_sync::model`.
    pub const REAL: ModelFns =
        ModelFns { reads: gd_sync::model::package_reads_needed, build: gd_sync::model::build_with };
}

/// The model functions for this host: the real ones, or (tests with the `fake` feature only, when the host grants
/// [`super::FAKE_MODEL_CAPABILITY`]) a small stand-in.
pub(crate) fn model_fns(io: &dyn HostIo) -> ModelFns {
    #[cfg(any(test, feature = "fake"))]
    {
        if io.has_capability(super::FAKE_MODEL_CAPABILITY) {
            return fake_model::FNS;
        }
    }
    let _ = io;
    ModelFns::REAL
}

#[cfg(any(test, feature = "fake"))]
mod fake_model {
    //! Stand-in for `gd_sync::model` (a WP0 stub until WP8c): Java/Kotlin sources of imported main-repository targets
    //! are "read", and the model lists what it was given.
    use super::*;

    fn reads(inputs: &ModelInputs<'_>) -> Vec<String> {
        let mut out: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for label in inputs.imported {
            let Some(s) = inputs.graph.get(label) else { continue };
            for p in &s.srcs {
                if let Some(rel) = p.workspace_rel()
                    && (rel.ends_with(".java") || rel.ends_with(".kt"))
                {
                    out.insert(rel.to_string());
                }
            }
        }
        out.into_iter().collect()
    }

    fn build(inputs: &ModelInputs<'_>, packages: &BTreeMap<String, String>, opts: &ModelOptions) -> ProjectModel {
        let mut m = ProjectModel::default();
        m.warnings.push(format!("fake model: {} imported targets", inputs.imported.len()));
        m.warnings.push(format!("options: built={} package_prefix={:?}", opts.built, opts.package_prefix));
        for (file, pkg) in packages {
            m.warnings.push(format!("package {pkg} in {file}"));
        }
        m
    }

    pub(super) const FNS: ModelFns = ModelFns { reads, build };
}

/// The `package` declaration of a Java/Kotlin source (`package a.b;` / `package a.b`), skipping comments,
/// annotations of the file and blank lines; `None` when the first declaration is something else.
pub(crate) fn package_decl(text: &str) -> Option<String> {
    let mut in_block = false;
    for raw in text.lines().take(PACKAGE_SCAN_LINES) {
        let mut line = raw.trim();
        if in_block {
            match line.find("*/") {
                Some(i) => {
                    in_block = false;
                    line = line.get(i + 2..).unwrap_or_default().trim();
                }
                None => continue,
            }
        }
        while let Some(rest) = line.strip_prefix("/*") {
            match rest.find("*/") {
                Some(i) => line = rest.get(i + 2..).unwrap_or_default().trim(),
                None => {
                    in_block = true;
                    line = "";
                }
            }
        }
        if line.is_empty() || line.starts_with("//") || line.starts_with("@file:") || line.starts_with('#') {
            continue;
        }
        let rest = line.strip_prefix("package")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let name: String = rest
            .trim()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_' || *c == '`' || *c == '$')
            .filter(|c| *c != '`')
            .collect();
        return (!name.is_empty()).then_some(name);
    }
    None
}

/// Workspace-relative package directory → real BUILD file (workspace-relative) from the query `location`s already in
/// the index: the `build_file_in` input of `index_from_graph`.
pub(crate) fn build_files_by_package(index: &TargetIndex) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for t in index.targets.iter().filter(|t| !t.external) {
        if let Some(b) = &t.build_file {
            let dir = gd_core::paths::parent(b).unwrap_or_default().to_string();
            out.entry(dir).or_insert_with(|| b.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_declarations() {
        assert_eq!(package_decl("package a.b;\nclass X {}"), Some("a.b".into()));
        assert_eq!(package_decl("// c\n/* multi\n line */\n\npackage com.x.y\n"), Some("com.x.y".into()));
        assert_eq!(package_decl("@file:JvmName(\"X\")\npackage k.t\n"), Some("k.t".into()));
        assert_eq!(package_decl("/* a */ package p;"), Some("p".into()));
        assert_eq!(package_decl("import x.y;\npackage no;"), None);
        assert_eq!(package_decl("packages x;"), None);
        assert_eq!(package_decl(""), None);
        assert_eq!(package_decl("package `in`.x"), Some("in.x".into()));
    }

    #[test]
    fn build_files_from_query_locations() {
        let mut idx = TargetIndex::default();
        let mut t = gd_index::TargetSummary::new("//a/b:x", "java_library", gd_index::IndexSource::Query);
        t.build_file = Some("a/b/BUILD.bazel".into());
        let mut root = gd_index::TargetSummary::new("//:r", "genrule", gd_index::IndexSource::Query);
        root.build_file = Some("BUILD".into());
        idx.targets = vec![t, root];
        let m = build_files_by_package(&idx);
        assert_eq!(m["a/b"], "a/b/BUILD.bazel");
        assert_eq!(m[""], "BUILD");
    }

    #[test]
    fn unreadable_and_invalid_infos() {
        let mut io = crate::fake::FakeIo::new();
        let r = PathResolver {
            workspace_root: "/w".into(),
            exec_root: "/e".into(),
            output_base: "/o".into(),
            local_repos: BTreeMap::new(),
        };
        assert!(matches!(read_summary(&mut io, "/o/x.json", &r), Err(InfoError::Read(IoError::Denied(_)))));
        io.grant("fs.read:/o");
        io.add_external_file("/o/x.json", "{ not json");
        assert!(matches!(read_summary(&mut io, "/o/x.json", &r), Err(InfoError::Parse(_))));
        io.add_external_file("/o/y.json", r#"{"key":{"label":"@@//a:b"},"kind":"genrule"}"#);
        assert_eq!(read_summary(&mut io, "/o/y.json", &r).unwrap().label, "//a:b");
    }
}
