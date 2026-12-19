//! 0.2.2: no consumer gets a jar that does not exist. A Bazel sync analyses targets without building them, so a
//! library jar of the model may not exist yet (a workspace target's compile jar before the sync's library-jar build;
//! a `bazel-out` file after `bazel clean`). jdtls, kotlin-lsp and java-analyzer report a missing classpath entry and
//! resolve nothing from it, and an unresolved entry cannot become resolvable later without a rewrite; so every writer
//! gets the model with only the jars that exist ([`existing_jars`]), and the self-checks count the jars each file on
//! disk lists that do not exist ([`file_jars`], `JARS_MISSING`).

use gd_sync::model::JvmModel;
use std::collections::HashSet;

/// The fix the self-checks give for `JARS_MISSING` (the files list jars that do not exist).
pub const JARS_MISSING_FIX: &str = "Run Bazel: Sync Project: the sync fetches missing Maven downloads, builds the \
     compile jars of library targets (setting libraryJars = auto) and rewrites the files with the jars that exist. \
     With libraryJars = off, or when the library-jar build failed (see the sync log), run Bazel: Build and Sync.";

/// How many of the model's absolute library jars exist.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JarCheck {
    /// Absolute class jars checked.
    pub total: u32,
    /// Of those, missing (left out of the files).
    pub missing: u32,
    /// Labels of up to 5 libraries with a missing jar.
    pub examples: Vec<String>,
}

/// `j` without libraries whose absolute class jar does not exist (also removed from the modules' library lists) and
/// without source jars that do not exist. Relative paths are kept (they are not jars of the output base).
pub fn existing_jars(j: &JvmModel, exists: &dyn Fn(&str) -> bool) -> (JvmModel, JarCheck) {
    let mut out = j.clone();
    let mut check = JarCheck::default();
    let mut dropped: HashSet<String> = HashSet::new();
    let mut kept_names: HashSet<String> = HashSet::new();
    out.libraries.retain_mut(|l| {
        if l.class_jar.starts_with('/') {
            check.total += 1;
            if !exists(&l.class_jar) {
                check.missing += 1;
                if check.examples.len() < 5 && !check.examples.contains(&l.name) {
                    check.examples.push(l.name.clone());
                }
                dropped.insert(l.name.clone());
                return false;
            }
        }
        if l.source_jar.as_deref().is_some_and(|s| s.starts_with('/') && !exists(s)) {
            l.source_jar = None;
        }
        kept_names.insert(l.name.clone());
        true
    });
    if !dropped.is_empty() {
        // A name can stand for several jars (one target, several outputs): it stays while one of them exists.
        for m in &mut out.modules {
            m.libraries.retain(|n| !dropped.contains(n) || kept_names.contains(n));
        }
    }
    (out, check)
}

/// The absolute `.jar` paths a generated file lists: every quoted string (`"…"`, JSON, TOML, XML attributes) that is
/// an absolute path ending in `.jar`; `jar://`/`file://` URLs count with their path.
pub fn file_jars(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, s) in text.split('"').enumerate() {
        // Odd pieces are the insides of quotes.
        if i % 2 == 0 {
            continue;
        }
        let s = s.strip_prefix("jar://").or_else(|| s.strip_prefix("file://")).unwrap_or(s);
        let s = s.split("!/").next().unwrap_or(s);
        if s.starts_with('/') && s.ends_with(".jar") && !out.iter().any(|e| e == s) {
            out.push(s.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_sync::model::{JvmLibrary, JvmModule};

    #[test]
    fn missing_jars_are_left_out_everywhere() {
        let lib = |n: &str, c: &str, s: Option<&str>| JvmLibrary {
            name: n.into(),
            class_jar: c.into(),
            source_jar: s.map(str::to_string),
            ..JvmLibrary::default()
        };
        let j = JvmModel {
            libraries: vec![
                lib("//a", "/ob/a.jar", Some("/ob/a-src.jar")),
                lib("//b", "/ob/bazel-out/b-hjar.jar", None),
                lib("//c", "/ob/c.jar", Some("/ob/missing-src.jar")),
                lib("//d", "/ob/d1.jar", None),
                lib("//d", "/ob/bazel-out/d2.jar", None),
                lib("rel", "lib/x.jar", None),
            ],
            modules: vec![JvmModule {
                name: "m".into(),
                libraries: vec!["//a".into(), "//b".into(), "//c".into(), "//d".into(), "rel".into()],
                ..JvmModule::default()
            }],
            ..JvmModel::default()
        };
        let (f, c) = existing_jars(&j, &|p| !p.contains("bazel-out") && !p.contains("missing"));
        assert_eq!(c, JarCheck { total: 5, missing: 2, examples: vec!["//b".into(), "//d".into()] });
        let names: Vec<&str> = f.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["//a", "//c", "//d", "rel"]);
        assert_eq!(f.libraries[1].source_jar, None, "missing source jar dropped");
        assert_eq!(f.libraries[0].source_jar.as_deref(), Some("/ob/a-src.jar"));
        assert_eq!(f.modules[0].libraries, ["//a", "//c", "//d", "rel"]);
    }

    #[test]
    fn jars_listed_by_files() {
        let cp = r#"<classpathentry kind="lib" path="/ob/a.jar" sourcepath="/ob/a-sources.jar"/><x path="src"/>"#;
        assert_eq!(file_jars(cp), ["/ob/a.jar", "/ob/a-sources.jar"]);
        let toml = "classpath = [\n  \"/ob/b.jar\",\n]\nsources = [\"java\"]\n";
        assert_eq!(file_jars(toml), ["/ob/b.jar"]);
        let json = r#"{"roots":[{"path":"jar:///ob/c.jar!/"},{"path":"/ob/c.jar"}],"x":"<WORKSPACE>/src"}"#;
        assert_eq!(file_jars(json), ["/ob/c.jar"]);
    }
}
