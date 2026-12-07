//! Parsed `.bazelrc` options for change classification (docs/DESIGN-v3-daemon.md §5.4.1, §5.5.2; `iface-v3`).
//! Type by WP19; the bodies belong to WP23 ("gd-bazelrc helpers").
//!
//! Only what the daemon's T0 walk and T1 change rules need: the option lines of the workspace `.bazelrc` chain in
//! order (the caller resolves `import`/`try-import` and passes the files in import order), the loading-relevant
//! options of `common`/`build`/`query` (S-7) and `--deleted_packages` (E-33).

use crate::rc;

/// One option line of a `.bazelrc` (after `import`/`try-import` expansion).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RcOption {
    /// Command (`common`, `build`, `query`, …).
    pub command: String,
    /// `--config` name for `build:foo` lines.
    pub config: Option<String>,
    /// The option as written (`--deleted_packages=a,b`).
    pub value: String,
}

/// The options of a workspace's `.bazelrc` chain, in order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Options {
    /// Options in file order.
    pub entries: Vec<RcOption>,
}

/// Commands whose options apply to `bazel query` (the T1 indexer); `always` is the old spelling of `common`.
const LOADING_COMMANDS: &[&str] = &["common", "always", "build", "query"];

/// Option names (without `--`/`--no`) that change what `bazel query //...` loads.
const LOADING_OPTIONS: &[&str] = &["deleted_packages", "package_path", "enable_bzlmod", "enable_workspace", "repo_env"];

impl RcOption {
    /// `(name, value)` of the option: `--foo=bar` → (`foo`, `Some("bar")`), `--nofoo` → (`nofoo`, `None`);
    /// positional words have an empty name.
    fn split(&self) -> (&str, Option<&str>) {
        let v = self.value.as_str();
        let Some(body) = v.strip_prefix("--") else { return ("", Some(v)) };
        match body.split_once('=') {
            Some((n, val)) => (n, Some(val)),
            None => (body, None),
        }
    }

    /// The loading-relevant key of this option (`enable_bzlmod` for `--noenable_bzlmod` too) and its effective
    /// value, or `None` when the option is irrelevant for T1.
    fn loading_key(&self) -> Option<(String, String)> {
        if !LOADING_COMMANDS.contains(&self.command.as_str()) || self.config.is_some() {
            return None;
        }
        let (name, value) = self.split();
        if name.is_empty() {
            return None;
        }
        let (base, negated) = match name.strip_prefix("no") {
            Some(rest) if is_loading_name(rest) && !is_loading_name(name) => (rest, true),
            _ => (name, false),
        };
        if !is_loading_name(base) {
            return None;
        }
        let v = match (negated, value) {
            (true, _) => "false".to_string(),
            (false, Some(v)) => v.to_string(),
            (false, None) => "true".to_string(),
        };
        Some((base.to_string(), v))
    }
}

fn is_loading_name(n: &str) -> bool {
    LOADING_OPTIONS.contains(&n) || n.starts_with("incompatible_")
}

impl Options {
    /// Options of the parsed rc files (`(workspace-relative path, text)` in import order).
    pub fn from_files(files: &[(String, String)]) -> Options {
        let mut entries = Vec::new();
        for (_, text) in files {
            let parsed = rc::parse(text);
            for line in &parsed.lines {
                if line.command.is_empty() {
                    continue;
                }
                for f in &line.flags {
                    let value = match (&f.name, &f.value) {
                        (n, Some(v)) if !n.is_empty() => format!("{n}={}", v.trim()),
                        (n, None) if !n.is_empty() => n.clone(),
                        (_, Some(v)) => v.trim().to_string(),
                        (_, None) => continue,
                    };
                    entries.push(RcOption { command: line.command.clone(), config: line.config.clone(), value });
                }
            }
        }
        Options { entries }
    }

    /// Effective values of every loading-relevant option, in order, keyed by the base name.
    fn loading_values(&self) -> std::collections::BTreeMap<String, Vec<String>> {
        let mut m: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
        for e in &self.entries {
            if let Some((k, v)) = e.loading_key() {
                m.entry(k).or_default().push(v);
            }
        }
        m
    }

    /// Names of the loading-relevant options under `common`/`build`/`query` (`--deleted_packages`,
    /// `--package_path`, `--enable_bzlmod`, `--enable_workspace`, `--repo_env`, `--incompatible_*`) that differ
    /// between `self` and `other`; empty = no T1-relevant change. Names are returned as `--name`, sorted.
    pub fn loading_relevant_diff(&self, other: &Options) -> Vec<String> {
        let a = self.loading_values();
        let b = other.loading_values();
        let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
        keys.sort();
        keys.dedup();
        keys.into_iter().filter(|k| a.get(*k) != b.get(*k)).map(|k| format!("--{k}")).collect()
    }

    /// Packages listed by `--deleted_packages` under `common`/`build`/`query` (main repository only, without the
    /// leading `//`, in order, deduplicated).
    pub fn deleted_packages(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            let Some((k, v)) = e.loading_key() else { continue };
            if k != "deleted_packages" {
                continue;
            }
            for p in v.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                if p.starts_with('@') && !p.starts_with("@//") && !p.starts_with("@@//") {
                    continue;
                }
                let p = p.trim_start_matches('@').trim_start_matches('@').trim_start_matches("//");
                let p = p.trim_end_matches('/').to_string();
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(text: &str) -> Options {
        Options::from_files(&[(".bazelrc".to_string(), text.to_string())])
    }

    #[test]
    fn parses_lines_in_order_with_configs() {
        let o =
            opts("build --jobs=4\nbuild:ci --keep_going\nquery --deleted_packages a,b\n# c\ncommon --enable_bzlmod\n");
        let v: Vec<(String, Option<String>, String)> =
            o.entries.iter().map(|e| (e.command.clone(), e.config.clone(), e.value.clone())).collect();
        assert_eq!(
            v,
            vec![
                ("build".into(), None, "--jobs=4".into()),
                ("build".into(), Some("ci".into()), "--keep_going".into()),
                ("query".into(), None, "--deleted_packages=a,b".into()),
                ("common".into(), None, "--enable_bzlmod".into()),
            ]
        );
    }

    #[test]
    fn several_files_in_import_order() {
        let o = Options::from_files(&[
            (".bazelrc".into(), "build --deleted_packages=x\n".into()),
            ("tools/ci.bazelrc".into(), "build --deleted_packages=//y/z/,x\n".into()),
        ]);
        assert_eq!(o.deleted_packages(), vec!["x".to_string(), "y/z".to_string()]);
    }

    #[test]
    fn deleted_packages_only_loading_commands_without_config() {
        let o = opts(
            "build --deleted_packages=a\ntest --deleted_packages=t\nbuild:ci --deleted_packages=c\n\
             common --deleted_packages=@@//m,@other//e\nalways --deleted_packages=w\n",
        );
        assert_eq!(o.deleted_packages(), vec!["a".to_string(), "m".to_string(), "w".to_string()]);
    }

    #[test]
    fn loading_diff_ignores_irrelevant_options() {
        let a = opts("build --jobs=4\nbuild --copt=-O2\ntest --test_output=errors\n");
        let b = opts("build --jobs=8\nbuild --copt=-O3\ntest --test_output=all\nbuild:ci --enable_bzlmod=false\n");
        assert!(a.loading_relevant_diff(&b).is_empty());
    }

    #[test]
    fn loading_diff_names_changed_options() {
        let a = opts("common --enable_bzlmod\nbuild --deleted_packages=a\nquery --repo_env=X=1\n");
        let b = opts(
            "common --noenable_bzlmod\nbuild --deleted_packages=a,b\nquery --repo_env=X=1\n\
             build --incompatible_disallow_empty_glob\n",
        );
        assert_eq!(
            a.loading_relevant_diff(&b),
            vec![
                "--deleted_packages".to_string(),
                "--enable_bzlmod".to_string(),
                "--incompatible_disallow_empty_glob".to_string()
            ]
        );
        assert_eq!(b.loading_relevant_diff(&a).len(), 3);
        assert!(a.loading_relevant_diff(&a.clone()).is_empty());
    }

    #[test]
    fn negation_equals_false() {
        let a = opts("build --noincompatible_foo\n");
        let b = opts("build --incompatible_foo=false\n");
        assert!(a.loading_relevant_diff(&b).is_empty());
        let c = opts("build --incompatible_foo\n");
        assert_eq!(a.loading_relevant_diff(&c), vec!["--incompatible_foo".to_string()]);
    }

    #[test]
    fn package_path_and_workspace() {
        let a = opts("common --enable_workspace\n");
        let b = opts("common --enable_workspace\nbuild --package_path=%workspace%:/x\n");
        assert_eq!(a.loading_relevant_diff(&b), vec!["--package_path".to_string()]);
    }

    #[test]
    fn empty_and_garbage_are_total() {
        assert_eq!(opts(""), Options::default());
        let o = opts("\"\nbuild\n--x\n:::\nimport %workspace%/a\n");
        let _ = o.deleted_packages();
        let _ = o.loading_relevant_diff(&Options::default());
    }
}
