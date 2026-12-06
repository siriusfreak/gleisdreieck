//! S5 repository mapping / rule-set inputs and S8a local repositories: ports of HG `RepoMapping.kt`
//! (`calculateRepoNameMappingOnly`, `extendRepoMappingByPathInfo`, `extendRepoMapping`).

use gd_bazel_cli::BazelInfo;
use gd_bazel_cli::mod_out::ShowRepo;
use gd_core::paths;
use gd_label::{RepoMapping, RepoMode};
use gd_projectview::ProjectView;
use std::collections::{BTreeMap, BTreeSet};

/// HG `rootRulesToNeededTransitiveRules`: these rule sets need `rules_java` resolved from their own module.
const NEEDS_TRANSITIVE: [(&str, &str); 2] = [("rules_kotlin", "rules_java"), ("rules_scala", "rules_java")];

/// Upper bound of names asked in S8a (§4.2.2: one batched call, ≤ 4 000 names).
pub(crate) const MAX_UNKNOWN_REPOS: usize = 4_000;

/// Canonical repositories whose own mapping must be dumped (HG: `rules_kotlin`/`rules_scala` present while
/// `rules_java` is not visible from the root module).
pub(crate) fn transitive_repos(root: &BTreeMap<String, String>) -> Vec<String> {
    let needy: Vec<&str> =
        NEEDS_TRANSITIVE.iter().filter(|(_, needed)| !root.contains_key(*needed)).map(|(r, _)| *r).collect();
    let mut out: Vec<String> =
        root.values().filter(|c| !c.is_empty() && needy.iter().any(|n| c.contains(n))).cloned().collect();
    out.sort();
    out.dedup();
    out
}

/// The apparent → canonical map: the transitive maps first, the root module's map wins (HG
/// `transitive + root`), plus `"" → ""`.
pub(crate) fn merge_name_maps(
    root: BTreeMap<String, String>,
    transitive: Vec<BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for m in transitive {
        out.extend(m);
    }
    out.extend(root);
    out.entry(String::new()).or_insert_with(String::new);
    out
}

/// External repositories named in the view's `targets:` (`@name//…` → `@name`, `@@c//…` → `@@c`): S5 asks
/// `mod show_repo` about them together with the rule-set repositories.
pub(crate) fn target_repos(view: &ProjectView) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in &view.targets {
        let v = t.value.trim();
        if !v.starts_with('@') {
            continue;
        }
        let Some((repo, _)) = v.split_once("//") else { continue };
        if repo == "@" || repo == "@@" || repo.is_empty() {
            continue;
        }
        let repo = repo.to_string();
        if !out.contains(&repo) {
            out.push(repo);
        }
    }
    out
}

/// `mod show_repo` stdout → definitions (text before Bazel 9, streamed JSON from 9 on).
pub(crate) fn parse_show(stdout: &str, json: bool) -> Vec<ShowRepo> {
    if json {
        gd_bazel_cli::mod_out::parse_show_repo_json(stdout)
    } else {
        gd_bazel_cli::mod_out::parse_show_repo_text(stdout)
    }
}

fn external_dir(info: &BazelInfo, canonical: &str) -> String {
    paths::join(&info.output_base, &format!("external/{canonical}"))
}

/// HG `extendRepoMappingByPathInfo` for a bzlmod mapping: every canonical repository visible from the root module gets
/// a path (local definitions → their source directory, resolved against the workspace; others →
/// `<output_base>/external/<c>`); every described repository is recorded (local ones in `local_repos`).
pub(crate) fn bzlmod_mapping(info: &BazelInfo, names: BTreeMap<String, String>, show: &[ShowRepo]) -> RepoMapping {
    let mut m = RepoMapping {
        mode: RepoMode::Bzlmod,
        apparent_to_canonical: BTreeMap::new(),
        canonical_to_path: BTreeMap::from([(String::new(), paths::normalize(&info.workspace))]),
        local_repos: BTreeSet::new(),
    };
    let _ = add_show_results(&mut m, info, show, &[]);
    for c in names.values() {
        if !c.is_empty() && !m.canonical_to_path.contains_key(c) {
            m.canonical_to_path.insert(c.clone(), external_dir(info, c));
        }
    }
    m.apparent_to_canonical = names;
    m
}

/// WORKSPACE mode (or a failed `dump_repo_mapping`, HG `RepoMappingDisabled`): apparent names are canonical.
pub(crate) fn workspace_mapping(info: &BazelInfo) -> RepoMapping {
    let mut m = RepoMapping::main_only(&info.workspace);
    m.mode = RepoMode::Workspace;
    m
}

/// Records `show_repo` results (HG `extendRepoMapping`): local definitions (except `bazel_tools`) → `local_repos` and
/// their absolute source path; other definitions and requested names Bazel did not describe → their external
/// directory, so that they are not asked again. Returns the number of **new** local repositories.
pub(crate) fn add_show_results(
    m: &mut RepoMapping,
    info: &BazelInfo,
    show: &[ShowRepo],
    requested: &[String],
) -> usize {
    let mut new_local = 0;
    let mut described: BTreeSet<String> = BTreeSet::new();
    for s in show {
        let c = s.canonical().trim_start_matches('@').to_string();
        described.insert(c.clone());
        match s {
            ShowRepo::Local { path, .. } if c != "bazel_tools" && !c.is_empty() => {
                let abs = paths::join(&info.workspace, path);
                if m.local_repos.insert(c.clone()) {
                    new_local += 1;
                }
                m.canonical_to_path.insert(c, abs);
            }
            _ if c.is_empty() => {}
            _ => {
                m.canonical_to_path.entry(c.clone()).or_insert_with(|| external_dir(info, &c));
            }
        }
    }
    for r in requested {
        let c = r.trim_start_matches('@');
        if !c.is_empty() && !described.contains(c) {
            m.canonical_to_path.entry(c.to_string()).or_insert_with(|| external_dir(info, c));
        }
    }
    new_local
}

/// Removes the repository a failed `show_repo` complained about from `names` (HG retries the batch without it).
/// Returns whether something was removed.
pub(crate) fn drop_bad_repo(names: &mut Vec<String>, stderr: &str) -> bool {
    let Some(bad) = gd_bazel_cli::mod_out::bad_repo_from_stderr(stderr) else { return false };
    let bare = bad.trim_start_matches('@').to_string();
    let before = names.len();
    names.retain(|n| n.trim_start_matches('@') != bare);
    names.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> BazelInfo {
        BazelInfo { workspace: "/w".into(), output_base: "/ob".into(), ..BazelInfo::default() }
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn transitive_only_when_rules_java_is_missing() {
        let root = map(&[("", ""), ("rules_kotlin", "rules_kotlin+"), ("io_bazel_rules_scala", "rules_scala+")]);
        assert_eq!(transitive_repos(&root), vec!["rules_kotlin+", "rules_scala+"]);
        let with_java = map(&[("rules_kotlin", "rules_kotlin+"), ("rules_java", "rules_java+")]);
        assert!(transitive_repos(&with_java).is_empty());
        let merged = merge_name_maps(map(&[("a", "root_a")]), vec![map(&[("a", "t_a"), ("rules_java", "rj+")])]);
        assert_eq!(merged, map(&[("", ""), ("a", "root_a"), ("rules_java", "rj+")]));
    }

    #[test]
    fn mapping_paths_follow_hg() {
        let show = vec![
            ShowRepo::Local { canonical: "mylib+".into(), path: "third_party/mylib".into() },
            ShowRepo::Local { canonical: "bazel_tools".into(), path: "/install/embedded_tools".into() },
            ShowRepo::Http { canonical: "rules_java+".into(), urls: vec![], strip_prefix: None },
        ];
        let m = bzlmod_mapping(&info(), map(&[("", ""), ("mylib", "mylib+"), ("rules_java", "rules_java+")]), &show);
        assert_eq!(m.mode, RepoMode::Bzlmod);
        assert_eq!(m.canonical_to_path[""], "/w");
        assert_eq!(m.canonical_to_path["mylib+"], "/w/third_party/mylib");
        assert_eq!(m.canonical_to_path["rules_java+"], "/ob/external/rules_java+");
        assert_eq!(m.canonical_to_path["bazel_tools"], "/ob/external/bazel_tools");
        assert_eq!(m.local_repos, BTreeSet::from(["mylib+".to_string()]));
        let r = gd_sync::paths::PathResolver::from_info(&info(), &m);
        assert_eq!(r.local_repos["mylib+"], "/w/third_party/mylib");
    }

    #[test]
    fn s8a_results_extend_the_mapping() {
        let mut m = workspace_mapping(&info());
        m.mode = RepoMode::Bzlmod;
        let show = vec![ShowRepo::Local { canonical: "@@loc+".into(), path: "/abs/loc".into() }];
        let n = add_show_results(&mut m, &info(), &show, &["@@loc+".into(), "@@gone+".into()]);
        assert_eq!(n, 1);
        assert_eq!(m.canonical_to_path["loc+"], "/abs/loc");
        assert_eq!(m.canonical_to_path["gone+"], "/ob/external/gone+");
        assert_eq!(add_show_results(&mut m, &info(), &show, &[]), 0, "already known");
    }

    #[test]
    fn target_repos_and_bad_repo() {
        let mut v = ProjectView::default();
        for t in ["//a/...", "@foo//x:y", "@@bar+//...", "@foo//z", "@//main"] {
            v.targets.push(gd_projectview::Excludable { value: t.into(), excluded: false });
        }
        assert_eq!(target_repos(&v), vec!["@foo", "@@bar+"]);
        let mut names = vec!["@foo".to_string(), "@rules_go".to_string()];
        assert!(drop_bad_repo(&mut names, "ERROR: In repo argument foo: no such repo."));
        assert_eq!(names, vec!["@rules_go"]);
        assert!(!drop_bad_repo(&mut names, "ERROR: other"));
    }
}
