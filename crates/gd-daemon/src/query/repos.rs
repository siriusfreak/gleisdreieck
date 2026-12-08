//! Apparent → canonical repository names shared by the read handlers and the indexer (post-release: in daemon mode
//! every external repository was indexed with 0 packages, and `@rules_java//…` labels typed by the user never matched
//! the index, which keys external repositories by their canonical name, `rules_java+` / `rules_java~`).
//!
//! The names come from `mod dump_repo_mapping ""` (the root module's view, asked by the indexer the first time an
//! external repository is needed, and again after the lockfile changed) and from package lists of `@apparent//...`
//! (`index.repo`), whose `--consistent_labels` output names the canonical repository. They are persisted with the
//! index state, so a restarted daemon resolves typed labels before Bazel ran. WORKSPACE mode has no mapping: names
//! stay as typed there (apparent names are canonical).

use std::collections::BTreeMap;
use std::sync::RwLock;

/// The apparent → canonical map (`""` = the main repository, e.g. the root module's own name).
#[derive(Debug, Default)]
pub struct RepoNames {
    map: RwLock<BTreeMap<String, String>>,
}

/// A label whose apparent repository was replaced by the canonical one ([`RepoNames::canonical_label`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewritten {
    /// The label in canonical form (`@@rules_java+//java:x`, `//pkg:x` for the main repository).
    pub label: String,
    /// The repository part as typed (`@rules_java`).
    typed: String,
    /// The repository part it became (`@@rules_java+`, `""` for the main repository).
    canon: String,
}

impl Rewritten {
    /// `text` (a completion or label of the canonical form) written with the typed repository again; other texts
    /// (relative `:name` completions, other repositories) unchanged.
    pub fn back(&self, text: &str) -> String {
        match text.strip_prefix(self.canon.as_str()).and_then(|r| r.strip_prefix("//")) {
            Some(rest) => format!("{}//{rest}", self.typed),
            None => text.to_string(),
        }
    }
}

/// `label` with its apparent repository (`@name//…`, one `@`) replaced through `canonical_of`; `None` when the label
/// names no apparent repository (`//…`, `@@…`, `@//…`, relative labels) or the name is unknown.
pub fn rewrite(label: &str, canonical_of: impl Fn(&str) -> Option<String>) -> Option<Rewritten> {
    let t = label.trim();
    let rest = t.strip_prefix('@')?;
    if rest.starts_with('@') {
        return None;
    }
    let (name, tail) = rest.split_once("//")?;
    if name.is_empty() {
        return None;
    }
    let c = canonical_of(name)?;
    let canon = if c.is_empty() { String::new() } else { format!("@@{c}") };
    Some(Rewritten { label: format!("{canon}//{tail}"), typed: format!("@{name}"), canon })
}

impl RepoNames {
    /// Replaces the map with the root module's mapping (`mod dump_repo_mapping ""`).
    pub fn replace(&self, map: BTreeMap<String, String>) {
        *self.map.write().unwrap_or_else(|e| e.into_inner()) = map;
    }

    /// Records one name learned elsewhere (a package list), unless the mapping already has it. Returns whether the
    /// map changed.
    pub fn learn(&self, apparent: &str, canonical: &str) -> bool {
        if apparent.is_empty() || apparent == canonical {
            return false;
        }
        let mut m = self.map.write().unwrap_or_else(|e| e.into_inner());
        if m.contains_key(apparent) {
            return false;
        }
        m.insert(apparent.to_string(), canonical.to_string());
        true
    }

    /// The canonical name of an apparent name (`""` = main repository).
    pub fn canonical(&self, apparent: &str) -> Option<String> {
        self.map.read().unwrap_or_else(|e| e.into_inner()).get(apparent).cloned()
    }

    /// A copy of the map.
    pub fn all(&self) -> BTreeMap<String, String> {
        self.map.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the map is empty (nothing known yet, or WORKSPACE mode).
    pub fn is_empty(&self) -> bool {
        self.map.read().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// [`rewrite`] through this map.
    pub fn canonical_label(&self, label: &str) -> Option<Rewritten> {
        if !label.trim_start().starts_with('@') {
            return None;
        }
        let m = self.map.read().unwrap_or_else(|e| e.into_inner());
        rewrite(label, |n| m.get(n).cloned())
    }

    /// `label` in canonical form (unchanged when it names no known apparent repository).
    pub fn canonical_or_same(&self, label: &str) -> String {
        self.canonical_label(label).map_or_else(|| label.to_string(), |r| r.label)
    }

    /// Apparent names starting with `prefix` whose canonical repository satisfies `keep`, sorted (the main repository's
    /// names are left out: `@ws_name//` completes like `//`).
    pub fn apparent_names(&self, prefix: &str, keep: impl Fn(&str) -> bool) -> Vec<String> {
        let m = self.map.read().unwrap_or_else(|e| e.into_inner());
        m.iter()
            .filter(|(a, c)| !a.is_empty() && !c.is_empty() && a.starts_with(prefix) && keep(c))
            .map(|(a, _)| a.clone())
            .collect()
    }

    /// Loads a persisted map (`{"apparent": "canonical", …}`); a missing or broken file is an empty map.
    pub fn load(&self, path: &std::path::Path) {
        if let Some(m) =
            std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok())
        {
            self.replace(m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> RepoNames {
        let n = RepoNames::default();
        // The root module's mapping of fixtures/recorded/bazel-8.2.0/ws-multilang/dump_repo_mapping.txt (part).
        n.replace(BTreeMap::from([
            (String::new(), String::new()),
            ("ws_multilang".into(), String::new()),
            ("rules_java".into(), "rules_java+".into()),
            ("maven".into(), "rules_jvm_external++maven+maven".into()),
            ("bazel_tools".into(), "bazel_tools".into()),
        ]));
        n
    }

    #[test]
    fn apparent_labels_become_canonical_and_back() {
        let n = names();
        let r = n.canonical_label("@rules_java//java:defs").unwrap();
        assert_eq!(r.label, "@@rules_java+//java:defs");
        assert_eq!(r.back("@@rules_java+//java/bazel"), "@rules_java//java/bazel");
        assert_eq!(r.back(":defs"), ":defs");
        assert_eq!(r.back("@@other+//x"), "@@other+//x");
        let p = n.canonical_label("@rules_java//").unwrap();
        assert_eq!(p.label, "@@rules_java+//");
        assert_eq!(n.canonical_or_same("@maven//:guava"), "@@rules_jvm_external++maven+maven//:guava");
        // The root module's own name is the main repository.
        let m = n.canonical_label("@ws_multilang//java:lib").unwrap();
        assert_eq!(m.label, "//java:lib");
        assert_eq!(m.back("//java:lib2"), "@ws_multilang//java:lib2");
        assert_eq!(m.back("@@rules_java+//x"), "@@rules_java+//x");
        // Canonical, main and relative labels and unknown names stay.
        for l in ["@@rules_java+//java:x", "//java:x", "@//java:x", ":x", "x", "@unknown//x", "@rules_java", "@"] {
            assert_eq!(n.canonical_label(l), None, "{l}");
            assert_eq!(n.canonical_or_same(l), l);
        }
    }

    #[test]
    fn learned_names_and_completion_names() {
        let n = names();
        assert!(!n.learn("rules_java", "rules_java~"), "the mapping wins");
        assert!(n.learn("rules_go", "rules_go+"));
        assert!(!n.learn("x", "x"));
        assert_eq!(n.canonical("rules_go").as_deref(), Some("rules_go+"));
        assert_eq!(n.apparent_names("rules_", |_| true), ["rules_go", "rules_java"]);
        assert_eq!(n.apparent_names("", |c| c == "rules_java+"), ["rules_java"]);
        assert!(n.apparent_names("ws", |_| true).is_empty(), "main repository names");
        let dir = std::env::temp_dir().join(format!("gd-repo-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("names.json");
        std::fs::write(&path, serde_json::to_vec(&n.all()).unwrap()).unwrap();
        let back = RepoNames::default();
        back.load(&path);
        assert_eq!(back.all(), n.all());
        let empty = RepoNames::default();
        empty.load(&dir.join("missing.json"));
        assert!(empty.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
