//! Rule-set detection (WP8a): exact port of hirschgarten `calculateRulesets`.
//!
//! Port of HG `intellij.bazel.backend/.../server/bsp/managers/{BazelBspAspectsManager.kt:80-174,
//! BazelExternalRulesetsQuery.kt:42-80,182-276}`, `.../server/sync/ProjectResolver.kt:118-145`,
//! `.../util/BazelRuleSetProvider.kt` and the `BazelRuleSetProvider` extensions (Java, Kotlin, Scala, Python, Go,
//! Protobuf, C++) (Apache-2.0, JetBrains s.r.o. and contributors); changes: the rule-set names come from the parsed
//! `mod graph` direct dependencies (the transitive `rules_java` of `rules_kotlin`/`rules_scala` is assumed instead of
//! read from the graph, and the root module name is taken from the repo mapping); the C++ rule sets are always
//! enabled (HG: only with CLion); `calculateCanonicalName` and the "Java is builtin on Bazel ≤ 7" rule of
//! `deployIntelliJAspect` are applied here, so a [`Binding`] is the repository string written into `load()`.
//!
//! Inputs per mode (DESIGN.md §4.2.2 S5):
//! - bzlmod: `direct` = `mod graph --output=json` direct deps, `show_repo` = `mod show_repo` of
//!   [`repos_to_show`]`(direct)` (other repositories in it are ignored, as in HG);
//! - WORKSPACE: `direct` = [`workspace_deps`] of `query //external:*` (`gd_bazel_cli::query_out::workspace_ruleset_names`);
//!   `show_repo` is not used (HG has no repository definitions there);
//! - a non-empty `enabled_rules` (project view) replaces both name sources.

use crate::aspect::{self, Binding, RuleSet};
use gd_bazel_cli::mod_out::{ModuleDep, ShowRepo};
use std::collections::BTreeMap;

/// Result of [`detect`]: the input of [`aspect::AspectConfig::bindings`] and the warnings to show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Detected {
    /// Enabled rule sets and how the aspect loads them.
    pub bindings: BTreeMap<aspect::RuleSet, aspect::Binding>,
    /// User-facing warnings (HG `BazelRuleSet.deprecated` of every detected rule set), in rule-set order.
    pub notes: Vec<String>,
}

/// HG `BazelRuleSet`.
struct RuleSetDef {
    rule_set: RuleSet,
    /// `rulesetNames` (apparent names).
    names: &'static [&'static str],
    /// `isBundled`: Bazel exposes the language natively before the Bazel 8 external rules migration.
    bundled: bool,
    autoload_hints: &'static [&'static str],
    /// URL prefixes of `http_archive` definitions (`hostLocations`).
    host_locations: &'static [&'static str],
    deprecated: Option<&'static str>,
    /// `minimalVersion` together with `versionRegex` (only protobuf: `.*/(?:download|tags)/v(\d+)\..*`).
    minimal_version: Option<u32>,
}

/// HG `BazelRuleSetProvider.all()` (all providers, C++ included).
const RULE_SETS: [RuleSetDef; 9] = [
    // java/intellij.bazel.java.sync/src/workspace/sync/java/JavaBazelRuleSetPlugin.kt
    RuleSetDef {
        rule_set: RuleSet::Java,
        names: &["rules_java"],
        bundled: true,
        autoload_hints: &["JavaInfo", "java_common", "JavaPluginInfo", "java_binary", "java_library"],
        host_locations: &["https://github.com/bazelbuild/rules_java/"],
        deprecated: None,
        minimal_version: None,
    },
    // .../sync/kotlin/KotlinRuleSetPlugin.kt
    RuleSetDef {
        rule_set: RuleSet::Kotlin,
        names: &["rules_kotlin", "io_bazel_rules_kotlin"],
        bundled: false,
        autoload_hints: &[],
        host_locations: &["https://github.com/bazelbuild/rules_kotlin/"],
        deprecated: None,
        minimal_version: None,
    },
    // .../sync/scala/ScalaBazelRuleSetPlugin.kt
    RuleSetDef {
        rule_set: RuleSet::Scala,
        names: &["rules_scala", "io_bazel_rules_scala"],
        bundled: false,
        autoload_hints: &[],
        host_locations: &["https://github.com/bazel-contrib/rules_scala/"],
        deprecated: None,
        minimal_version: None,
    },
    // python/backend/src/sync/PythonRuleSetPlugin.kt
    RuleSetDef {
        rule_set: RuleSet::Python,
        names: &["rules_python"],
        bundled: true,
        autoload_hints: &["PyInfo"],
        host_locations: &["https://github.com/bazel-contrib/rules_python/"],
        deprecated: None,
        minimal_version: None,
    },
    // golang/intellij.bazel.golang.backend/src/sync/GoRuleSetPlugin.kt
    RuleSetDef {
        rule_set: RuleSet::Go,
        names: &["rules_go", "io_bazel_rules_go"],
        bundled: false,
        autoload_hints: &[],
        host_locations: &["https://github.com/bazel-contrib/rules_go/"],
        deprecated: None,
        minimal_version: None,
    },
    // misc/intellij.bazel.protoedit/src/target/ProtobufRuleSetPlugin.kt
    RuleSetDef {
        rule_set: RuleSet::Proto,
        names: &["protobuf"],
        bundled: true,
        autoload_hints: &[],
        host_locations: &["https://github.com/protocolbuffers/protobuf/"],
        deprecated: None,
        minimal_version: Some(27),
    },
    RuleSetDef {
        rule_set: RuleSet::LegacyRulesProto,
        names: &["rules_proto"],
        bundled: false,
        autoload_hints: &[],
        host_locations: &["https://github.com/bazelbuild/rules_proto"],
        deprecated: Some("`rules_proto` is deprecated and should be replaced by `protobuf` version at least 27.0"),
        minimal_version: None,
    },
    // clion/intellij.bazel.clion.common/src/sync/CcRuleSetProvider.kt
    RuleSetDef {
        rule_set: RuleSet::Cc,
        names: &["rules_cc"],
        bundled: true,
        autoload_hints: &["CcInfo"],
        host_locations: &["https://github.com/bazelbuild/rules_cc"],
        deprecated: None,
        minimal_version: None,
    },
    RuleSetDef {
        rule_set: RuleSet::ForeignCc,
        names: &["rules_foreign_cc"],
        bundled: false,
        autoload_hints: &[],
        host_locations: &["https://github.com/bazel-contrib/rules_foreign_cc"],
        deprecated: None,
        minimal_version: None,
    },
];

/// HG `rootRulesToNeededTransitiveRules` (`server/bzlmod/RepoMapping.kt:27-30`).
const TRANSITIVE: [(&str, &str); 2] = [("rules_kotlin", "rules_java"), ("rules_scala", "rules_java")];

impl RuleSetDef {
    /// HG `BazelRuleSet.isBundledFor`.
    fn is_bundled_for(&self, major: u32, autoloads: &[String]) -> bool {
        if !self.bundled {
            return false;
        }
        if major < 8 {
            return true;
        }
        if self.autoload_hints.is_empty() {
            return false;
        }
        self.names.iter().chain(self.autoload_hints).any(|n| autoloads.iter().any(|a| a == n))
    }

    /// HG `BazelBspAspectsManager.versionMatch`.
    fn version_match(&self, url: &str) -> bool {
        match self.minimal_version {
            None => true,
            Some(min) => url_major_version(url).is_some_and(|v| v >= min),
        }
    }
}

/// `versionRegex.matchEntire(url)` with `.*/(?:download|tags)/v(\d+)\..*` → `group(1).toIntOrNull() ?: 0`; `None`
/// when the URL does not match (the greedy `.*` makes the rightmost occurrence win).
fn url_major_version(url: &str) -> Option<u32> {
    let re = regex_lite::Regex::new(r"^.*/(?:download|tags)/v(\d+)\..*$").ok()?;
    let digits = re.captures(url)?.get(1)?.as_str();
    // Kotlin `toIntOrNull() ?: 0`: an out-of-range number counts as version 0.
    Some(digits.parse::<i32>().map_or(0, i32::unsigned_abs))
}

/// The names of `direct` that select a known rule set: every dependency whose module name or apparent name is one of
/// the rule-set names. Each entry is a `mod show_repo` argument: `@<apparent name>`, or the module name when the
/// graph has no `apparentName` (Bazel ≤ 7.4.1). Order of `direct`, without duplicates.
pub fn repos_to_show(direct: &[gd_bazel_cli::mod_out::ModuleDep]) -> Vec<String> {
    let known = |n: &str| RULE_SETS.iter().any(|d| d.names.contains(&n));
    let mut out: Vec<String> = Vec::new();
    for d in direct {
        if !(known(&d.name) || d.apparent_name.as_deref().is_some_and(known)) {
            continue;
        }
        let arg = match d.apparent_name.as_deref() {
            Some(a) => format!("@{a}"),
            None => d.name.clone(),
        };
        if !out.contains(&arg) {
            out.push(arg);
        }
    }
    out
}

/// WORKSPACE rule-set repositories (`query //external:*` names) as `direct` input of [`detect`]: each name is its
/// own apparent name.
pub fn workspace_deps(names: &[String]) -> Vec<ModuleDep> {
    names
        .iter()
        .map(|n| ModuleDep { name: n.clone(), apparent_name: Some(n.clone()), version: String::new() })
        .collect()
}

/// Exact port of HG `calculateRulesets` (`ProjectResolver.kt:118-145`, `BazelBspAspectsManager.kt:80-117`):
/// http_archive URL-prefix match first (top-level `strip_prefix` only), then the version gate (protobuf ≥ 27, else
/// PROTO is dropped in favour of LEGACY_RULES_PROTO/builtin), then the apparent name, then builtin;
/// "JAVA always builtin on Bazel <= 7"; kotlin/scala imply java (hirschgarten-sync.md §5.2/§5.3).
///
/// `version` `None` = HG's fallback release (7.5). Bindings: a URL match gives `Canonical("@@<show_repo name>")`;
/// an apparent name gives `Canonical("@@<canonical>")` when the bzlmod mapping knows it, else `Apparent("@<name>")`.
pub fn detect(
    mapping: &gd_label::RepoMapping,
    enabled_rules: &[String],
    version: Option<&gd_core::BazelVersion>,
    semantics: &gd_bazel_cli::StarlarkSemantics,
    direct: &[gd_bazel_cli::mod_out::ModuleDep],
    show_repo: &[gd_bazel_cli::mod_out::ShowRepo],
) -> Detected {
    let major = version.map_or(gd_bazel_cli::FALLBACK_VERSION.major, |v| v.major);
    let autoloads = semantics.external_autoloads(version);
    let names = external_ruleset_names(mapping, enabled_rules, direct);
    let definitions = rule_set_definitions(mapping, &names, show_repo);

    let mut out = Detected::default();
    for (def, name) in calculate_rulesets(&names, &definitions, major, &autoloads) {
        if let Some(note) = def.deprecated {
            out.notes.push(note.to_string());
        }
        // HG deployIntelliJAspect: Java is builtin on Bazel <= 7 (rules_java of that era gives incomplete info).
        let binding =
            if def.rule_set == RuleSet::Java && major <= 7 { Binding::Builtin } else { canonical_name(name, mapping) };
        out.bindings.insert(def.rule_set, binding);
    }
    out
}

/// HG `RuleSetName`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RulesetName {
    /// Canonical name from `show_repo`, without `@@`.
    Canonical(String),
    /// Apparent name from the rule-set name list, without `@`.
    Apparent(String),
}

/// HG `BazelExternalRulesetsQuery.fetchExternalRulesetNames` (apparent names, in order, without duplicates).
fn external_ruleset_names(
    mapping: &gd_label::RepoMapping,
    enabled_rules: &[String],
    direct: &[ModuleDep],
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut push = |n: String| {
        if !names.contains(&n) {
            names.push(n);
        }
    };
    // BazelEnabledRulesetsQueryImpl: enabled_rules + the rule sets they need; Bazel is not queried.
    if !enabled_rules.is_empty() {
        for r in enabled_rules {
            push(r.clone());
        }
        for r in enabled_rules {
            for (_, needed) in TRANSITIVE.iter().filter(|(root, _)| root == r) {
                push((*needed).to_string());
            }
        }
        return names;
    }
    let bzlmod = mapping.mode == gd_label::RepoMode::Bzlmod;
    // BzlmodDependency.toApparentName: `apparentName`, else (Bazel <= 7.4.1) the mapping of `<name>~` / `<name>+`.
    let apparent_of_module = |module: &str| -> Option<String> {
        [format!("{module}~"), format!("{module}+")]
            .iter()
            .find_map(|c| mapping.apparent_of(c).filter(|a| !a.is_empty()).map(str::to_string))
    };
    // Direct dependencies (bzlmod) or WORKSPACE repositories (`workspace_deps`, apparent = name).
    for d in direct {
        let apparent = match &d.apparent_name {
            Some(a) => Some(a.clone()),
            None if bzlmod => apparent_of_module(&d.name),
            None => Some(d.name.clone()),
        };
        if let Some(a) = apparent {
            push(a);
        }
    }
    if bzlmod {
        // Indirect: `rules_java` below a direct `rules_kotlin` / `rules_scala` (assumed present in the graph: every
        // released rules_kotlin/rules_scala module depends on rules_java).
        for (root, needed) in TRANSITIVE {
            if let Some(d) = direct.iter().find(|d| d.name == root) {
                let apparent =
                    if d.apparent_name.is_some() { Some(needed.to_string()) } else { apparent_of_module(needed) };
                if let Some(a) = apparent {
                    push(a);
                }
            }
        }
        // The root module itself (the project *is* e.g. rules_kotlin): every non-empty apparent name of `""`.
        for (apparent, canonical) in &mapping.apparent_to_canonical {
            if canonical.is_empty() && !apparent.is_empty() {
                push(apparent.clone());
            }
        }
    }
    names
}

/// The `show_repo` results HG would have: those of the rule-set names' canonical repositories (bzlmod only;
/// `ProjectResolver.kt:123-130`), in input order.
fn rule_set_definitions<'a>(
    mapping: &gd_label::RepoMapping,
    names: &[String],
    show_repo: &'a [ShowRepo],
) -> Vec<&'a ShowRepo> {
    if mapping.mode != gd_label::RepoMode::Bzlmod {
        return Vec::new();
    }
    let canonicals: Vec<&str> =
        names.iter().filter_map(|n| mapping.canonical_of(n)).filter(|c| !c.is_empty()).collect();
    show_repo.iter().filter(|r| canonicals.contains(&r.canonical())).collect()
}

/// HG `BazelBspAspectsManager.calculateRulesets`: the detected rule sets in `RULE_SETS` order and their names
/// (`None` = builtin).
fn calculate_rulesets(
    names: &[String],
    definitions: &[&ShowRepo],
    major: u32,
    autoloads: &[String],
) -> Vec<(&'static RuleSetDef, Option<RulesetName>)> {
    // Only top-level archives: all canonical rule sets have an empty strip_prefix or strip one directory
    // (`<name>-<version>`); sub-rules built from the same archive strip more.
    let top_level = definitions.iter().filter_map(|d| match d {
        ShowRepo::Http { canonical, urls, strip_prefix } if !strip_prefix.as_deref().unwrap_or("").contains('/') => {
            Some((canonical, urls))
        }
        _ => None,
    });
    // `associateBy { url }`: url → canonical, insertion order of the first occurrence, value of the last.
    let mut by_url: Vec<(&str, &str)> = Vec::new();
    for (canonical, urls) in top_level {
        for url in urls {
            match by_url.iter_mut().find(|(u, _)| *u == url.as_str()) {
                Some(entry) => entry.1 = canonical.as_str(),
                None => by_url.push((url.as_str(), canonical.as_str())),
            }
        }
    }

    let mut out = Vec::new();
    for def in &RULE_SETS {
        let url_match =
            def.host_locations.iter().find_map(|loc| by_url.iter().find(|(url, _)| url.starts_with(loc)).copied());
        if let Some((url, canonical)) = url_match {
            if !def.version_match(url) {
                // Identified, but the wrong version: usable only in bundled form.
                if def.is_bundled_for(major, autoloads) {
                    out.push((def, None));
                }
                continue;
            }
            out.push((def, Some(RulesetName::Canonical(canonical.to_string()))));
            continue;
        }
        if let Some(n) = def.names.iter().find(|n| names.iter().any(|x| x == *n)) {
            out.push((def, Some(RulesetName::Apparent((*n).to_string()))));
            continue;
        }
        if def.is_bundled_for(major, autoloads) {
            out.push((def, None));
        }
    }
    out
}

/// HG `RulesetInstance.calculateCanonicalName` + the `"@"` prefix of `deployIntelliJAspect`.
fn canonical_name(name: Option<RulesetName>, mapping: &gd_label::RepoMapping) -> Binding {
    match name {
        None => Binding::Builtin,
        Some(RulesetName::Canonical(c)) => Binding::Canonical(format!("@@{c}")),
        Some(RulesetName::Apparent(a)) => {
            let canonical =
                if mapping.mode == gd_label::RepoMode::Bzlmod { mapping.apparent_to_canonical.get(&a) } else { None };
            match canonical {
                Some(c) => Binding::Canonical(format!("@@{c}")),
                None => Binding::Apparent(format!("@{a}")),
            }
        }
    }
}

// ---- Go (DESIGN.md A22) ---------------------------------------------------------------------------------------------

/// Apparent names of rules_go's repository, preferred first (bzlmod `bazel_dep(name = "rules_go")` and its
/// `repo_name`; the WORKSPACE name of rules_go's own instructions).
const RULES_GO_NAMES: [&str; 2] = ["rules_go", "io_bazel_rules_go"];

/// The module of a canonical repository name: `rules_go+`, `rules_go~` and `rules_go~0.50.1` → `rules_go`.
fn module_of_canonical(canonical: &str) -> &str {
    canonical.split(['+', '~']).next().unwrap_or(canonical)
}

/// The apparent name under which the root module sees rules_go, for `@<name>//go/tools/gopackagesdriver`:
/// 1. a direct dependency on rules_go (`direct`: bzlmod `bazel_dep(name = "rules_go", repo_name = …)` from MODULE.bazel
///    or `mod graph`; WORKSPACE repository names): its apparent name (`rules_go`, or the `repo_name`, e.g.
///    `io_bazel_rules_go`);
/// 2. bzlmod mapping: the apparent name mapped to rules_go's canonical repository, `rules_go` / `io_bazel_rules_go`
///    preferred over other names;
/// 3. WORKSPACE: `io_bazel_rules_go` (rules_go's documented name), or `rules_go` when only that repository exists;
/// 4. otherwise (mapping unknown, rules_go not a direct dependency): `rules_go`.
pub fn rules_go_repo(mapping: &gd_label::RepoMapping, direct: &[ModuleDep]) -> String {
    let rank = |n: &str| RULES_GO_NAMES.iter().position(|k| *k == n).unwrap_or(RULES_GO_NAMES.len());
    let from_direct = direct
        .iter()
        .filter_map(|d| {
            let apparent = d.apparent_name.as_deref();
            let is_rules_go = d.name == "rules_go" || apparent.is_some_and(|a| RULES_GO_NAMES.contains(&a));
            // `repo_name = None`: no repository visible to the root module.
            is_rules_go.then(|| apparent.unwrap_or(d.name.as_str())).filter(|a| !a.is_empty())
        })
        .min_by(|a, b| rank(a).cmp(&rank(b)).then(a.cmp(b)));
    if let Some(a) = from_direct {
        return a.to_string();
    }
    let has = |n: &str| mapping.apparent_to_canonical.contains_key(n);
    match mapping.mode {
        gd_label::RepoMode::Workspace => {
            let name = if has("rules_go") && !has("io_bazel_rules_go") { "rules_go" } else { "io_bazel_rules_go" };
            name.to_string()
        }
        _ => {
            let mut names: Vec<&str> = mapping
                .apparent_to_canonical
                .iter()
                .filter(|(a, c)| !a.is_empty() && module_of_canonical(c) == "rules_go")
                .map(|(a, _)| a.as_str())
                .collect();
            names.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.len().cmp(&b.len())).then(a.cmp(b)));
            match names.first() {
                Some(n) => (*n).to_string(),
                None => RULES_GO_NAMES.iter().find(|n| has(n)).copied().unwrap_or("rules_go").to_string(),
            }
        }
    }
}

/// A Go rule (`go_library`, `go_binary`, `go_test`, `go_proto_library`, …).
pub fn is_go_kind(kind: &str) -> bool {
    kind.starts_with("go_")
}

/// The packages-driver settings of a sync (`ProjectModel::go_driver`): `None` unless the workspace uses Go
/// (`uses_go`: the rule-set detection found rules_go, the model has Go packages or the index has `go_*` targets).
/// `bazel_binary` is the project view's `bazel_binary:`; a relative path is resolved against `workspace`.
/// `rules_go` is [`rules_go_repo`].
pub fn go_driver(
    uses_go: bool,
    rules_go: String,
    bazel_binary: Option<&str>,
    workspace: &str,
) -> Option<crate::model::GoDriver> {
    if !uses_go {
        return None;
    }
    let bazel = bazel_binary.map(str::trim).filter(|b| !b.is_empty()).map(|b| {
        if b.starts_with('/') || b.starts_with('~') || workspace.is_empty() {
            b.to_string()
        } else {
            gd_core::paths::normalize(&format!("{}/{b}", workspace.trim_end_matches('/')))
        }
    });
    Some(crate::model::GoDriver { rules_go, bazel, dirs: Vec::new() })
}

/// The directories gopls' initial workspace load (`./...`) is narrowed to (docs/DESIGN-v4-lsp.md §2.4 item 2): the
/// project view's included `directories:`, relative to the project root, sorted and de-duplicated; empty when the
/// view includes the whole project (`.`) or has no directories (then `./...` stays the whole workspace).
///
/// This replaces `GOPACKAGESDRIVER_BAZEL_QUERY_SCOPE`: with a scope set, rules_go's driver turns every request that
/// is not a `.go` file (`./...`, `builtin`) into an import-path query, finds no labels, and answers with an empty
/// stdout, which gopls reports as "packages.Load error: unexpected end of JSON input" (reproduced with rules_go
/// 0.54.1). Excluded directories cannot be expressed as driver patterns; they are left to the project view's sync.
pub fn go_load_dirs(view: &gd_projectview::ProjectView) -> Vec<String> {
    let ok = |d: &str| !d.trim().is_empty() && !d.contains(['"', '\'', '\n', '\\', '$', '`']);
    let mut dirs: Vec<String> = Vec::new();
    for d in view.directories.iter().filter(|d| !d.excluded && ok(&d.value)) {
        let n = gd_core::paths::normalize(d.value.trim());
        let n = n.trim_matches('/');
        if n.is_empty() || n == "." {
            return Vec::new();
        }
        if !n.starts_with("..") {
            dirs.push(n.to_string());
        }
    }
    dirs.sort();
    dirs.dedup();
    // A directory below another listed one adds nothing.
    let all = dirs.clone();
    dirs.retain(|d| !all.iter().any(|o| o != d && d.starts_with(&format!("{o}/"))));
    dirs
}

#[cfg(test)]
mod tests;
