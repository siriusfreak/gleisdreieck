//! Library jars after a plain sync (0.2.2, both engines). An analysis-only sync leaves the jars of the model's
//! libraries partly missing: the compile jars of workspace targets the language servers see as libraries (targets
//! beyond `import_depth` or outside the view, Kotlin module output jars that Java code needs), and — rarely — Maven
//! downloads that were not fetched into the output base (a remote repository cache). Without them jdtls, kotlin-lsp
//! and java-analyzer resolve nothing from those libraries, and the user would have to know about "Build and Sync".
//!
//! After the model is written the sync therefore ([`plan`]):
//! - fetches the repositories of missing downloads (`bazel fetch --repo=@@…`, Bazel ≥ 7.1);
//! - builds the companion aspect's `gd-compile-jars` group ([`crate::gensrc::COMPILE_JARS_GROUP`]) of the library
//!   targets with missing jars, at most [`MAX_TARGETS`] (a Java header jar is a turbine run, a Kotlin ABI jar a
//!   kotlinc run of that target; nothing else of the synced modules is compiled);
//! - rewrites the language-server files, which list only jars that exist ([`gd_model_writers`]' `jars`).
//!
//! [`relocate`] finds the download of a pinned artifact whose `http_file` repository is named differently than
//! [`crate::model::raw_repository_jar`] computes (another rules_jvm_external version) by its file path.

use crate::model::{JvmModel, LibOrigin, ProjectModel};
use std::collections::BTreeSet;

/// Most library targets one sync builds jars for.
pub const MAX_TARGETS: usize = 2_000;

/// What the step does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Labels whose compile jars are built (display form, `//p:t` / `@@repo//p:t`), sorted.
    pub build: Vec<String>,
    /// Canonical repositories to fetch, sorted.
    pub fetch: Vec<String>,
    /// Absolute library jars of the model.
    pub total: u32,
    /// Of those, missing.
    pub missing: u32,
    /// More than [`MAX_TARGETS`] targets needed jars (the rest stay missing).
    pub capped: usize,
}

impl Plan {
    /// Nothing to do.
    pub fn is_empty(&self) -> bool {
        self.build.is_empty() && self.fetch.is_empty()
    }
}

fn is_label(s: &str) -> bool {
    (s.starts_with("//") || s.starts_with('@')) && s.contains("//") && !s.contains(char::is_whitespace)
}

/// The canonical repository of an output-base path `<ob>/external/<repo>/…` (not below the execution root).
fn external_repo<'a>(jar: &'a str, ob: &str) -> Option<&'a str> {
    let ob = ob.trim_end_matches('/');
    if ob.is_empty() {
        return None;
    }
    let rest = jar.strip_prefix(ob)?.strip_prefix("/external/")?;
    rest.split('/').next().filter(|r| !r.is_empty())
}

/// The step for `m` (`exists` checks absolute paths; `max` caps the targets).
pub fn plan(m: &ProjectModel, output_base: &str, exists: &dyn Fn(&str) -> bool, max: usize) -> Plan {
    let mut p = Plan::default();
    let Some(j) = &m.java else { return p };
    let mut build: BTreeSet<String> = BTreeSet::new();
    let mut fetch: BTreeSet<String> = BTreeSet::new();
    for l in &j.libraries {
        if !l.class_jar.starts_with('/') {
            continue;
        }
        p.total += 1;
        let class_ok = exists(&l.class_jar);
        let source_missing = l.source_jar.as_deref().filter(|s| s.starts_with('/') && !exists(s));
        if !class_ok {
            p.missing += 1;
        }
        for jar in std::iter::once(l.class_jar.as_str()).filter(|_| !class_ok).chain(source_missing) {
            if let Some(repo) = external_repo(jar, output_base) {
                fetch.insert(repo.to_string());
                continue;
            }
            let buildable = matches!(l.origin, LibOrigin::Workspace | LibOrigin::Module | LibOrigin::External);
            if buildable && is_label(&l.name) {
                build.insert(l.name.clone());
            }
        }
    }
    p.fetch = fetch.into_iter().collect();
    p.build = build.into_iter().collect();
    if p.build.len() > max {
        p.capped = p.build.len() - max;
        p.build.truncate(max);
    }
    p
}

/// Points library jars of pinned artifacts that do not exist at the download of the same file in another
/// `http_file` repository of `external_names` (the entries of `<output_base>/external/`) whose name ends with the
/// same escaped coordinates. Returns how many paths changed.
pub fn relocate(j: &mut JvmModel, output_base: &str, external_names: &[String], exists: &dyn Fn(&str) -> bool) -> u32 {
    if external_names.is_empty() {
        return 0;
    }
    let ob = output_base.trim_end_matches('/');
    let fix = |jar: &str| -> Option<String> {
        let repo = external_repo(jar, ob)?;
        let tail = jar.get(format!("{ob}/external/{repo}/").len()..)?;
        if !tail.starts_with("file/v1/") || exists(jar) {
            return None;
        }
        let coords = repo.rsplit(['+', '~']).next().unwrap_or(repo);
        external_names
            .iter()
            .filter(|n| n.as_str() != repo)
            .filter(|n| {
                n.as_str() == coords || ["+", "~", "_"].iter().any(|sep| n.ends_with(&format!("{sep}{coords}")))
            })
            .map(|n| format!("{ob}/external/{n}/{tail}"))
            .find(|c| exists(c))
    };
    let mut changed = 0;
    for l in &mut j.libraries {
        if l.origin != LibOrigin::External {
            continue;
        }
        if let Some(c) = fix(&l.class_jar) {
            l.class_jar = c;
            changed += 1;
        }
        if let Some(s) = l.source_jar.as_deref().and_then(&fix) {
            l.source_jar = Some(s);
            changed += 1;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::JvmLibrary;

    fn lib(name: &str, jar: &str, src: Option<&str>, origin: LibOrigin) -> JvmLibrary {
        JvmLibrary { name: name.into(), class_jar: jar.into(), source_jar: src.map(str::to_string), origin }
    }

    const BIN: &str = "/ob/execroot/_main/bazel-out/k8-fastbuild/bin";

    #[test]
    fn plan_builds_workspace_jars_and_fetches_downloads() {
        let m = ProjectModel {
            java: Some(JvmModel {
                libraries: vec![
                    lib("//libs/java:text", &format!("{BIN}/libs/java/libtext-hjar.jar"), None, LibOrigin::Workspace),
                    lib("//common/model", &format!("{BIN}/common/model/model.abi.jar"), None, LibOrigin::Module),
                    lib(
                        "//ok:x",
                        &format!("{BIN}/ok/libx-hjar.jar"),
                        Some(&format!("{BIN}/ok/libx-src.jar")),
                        LibOrigin::Workspace,
                    ),
                    lib(
                        "@@rules_jvm_external++maven+maven//:g",
                        "/ob/external/rules_jvm_external++maven+com_g_g_1/file/v1/com/g/g/1/g-1.jar",
                        None,
                        LibOrigin::External,
                    ),
                    lib(
                        "@@grpc-java+//api",
                        &format!("{BIN}/external/grpc-java+/api/libapi-hjar.jar"),
                        None,
                        LibOrigin::External,
                    ),
                    lib("//apt:x_generated", &format!("{BIN}/apt/libx-gen.jar"), None, LibOrigin::Generated),
                    lib("relative", "lib/x.jar", None, LibOrigin::Workspace),
                ],
                ..JvmModel::default()
            }),
            ..ProjectModel::default()
        };
        let exists = |p: &str| p.contains("/ok/libx-hjar.jar");
        let p = plan(&m, "/ob/", &exists, 10);
        assert_eq!(p.build, ["//common/model", "//libs/java:text", "//ok:x", "@@grpc-java+//api"], "{p:?}");
        assert_eq!(p.fetch, ["rules_jvm_external++maven+com_g_g_1"]);
        assert_eq!((p.total, p.missing, p.capped), (6, 5, 0));
        let capped = plan(&m, "/ob", &exists, 2);
        assert_eq!((capped.build.len(), capped.capped), (2, 2));
        assert!(plan(&m, "/ob", &|_| true, 10).is_empty());
    }

    #[test]
    fn relocate_finds_the_download_under_another_repository_name() {
        let mut j = JvmModel {
            libraries: vec![lib(
                "@@rules_jvm_external++maven+maven//:g",
                "/ob/external/rules_jvm_external++maven+com_g_g_1/file/v1/com/g/g/1/g-1.jar",
                Some("/ob/external/rules_jvm_external++maven+com_g_g_sources_1/file/v1/com/g/g/1/g-1-sources.jar"),
                LibOrigin::External,
            )],
            ..JvmModel::default()
        };
        let names = vec![
            "rules_jvm_external++maven+maven_com_g_g_1".to_string(),
            "rules_jvm_external++maven+maven_com_g_g_sources_1".to_string(),
            "other".to_string(),
        ];
        let exists = |p: &str| p.contains("maven_com_g_g");
        assert_eq!(relocate(&mut j, "/ob", &names, &exists), 2);
        assert_eq!(
            j.libraries[0].class_jar,
            "/ob/external/rules_jvm_external++maven+maven_com_g_g_1/file/v1/com/g/g/1/g-1.jar"
        );
        assert!(j.libraries[0].source_jar.as_deref().unwrap().contains("maven_com_g_g_sources_1/file/v1/"));
        assert_eq!(relocate(&mut j, "/ob", &names, &exists), 0, "existing paths stay");
    }
}
