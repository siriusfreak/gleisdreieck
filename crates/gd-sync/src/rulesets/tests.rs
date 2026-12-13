//! Rule-set table for `detect` (HG `calculateRulesets` + `calculateCanonicalName` + `deployIntelliJAspect`), plus a
//! check against the recorded Bazel outputs of `fixtures/recorded/bazel-*/ws-multilang` when they are present.

use super::*;
use gd_core::BazelVersion;
use gd_label::{RepoMapping, RepoMode};

fn dep(name: &str, apparent: Option<&str>) -> ModuleDep {
    ModuleDep { name: name.to_string(), apparent_name: apparent.map(str::to_string), version: "1.0".to_string() }
}

/// A direct dependency whose apparent name is its module name.
fn d(name: &str) -> ModuleDep {
    dep(name, Some(name))
}

fn bzlmod(pairs: &[(&str, &str)]) -> RepoMapping {
    let mut m = RepoMapping::main_only("/ws");
    m.mode = RepoMode::Bzlmod;
    for (a, c) in pairs {
        m.apparent_to_canonical.insert((*a).to_string(), (*c).to_string());
    }
    m
}

fn workspace() -> RepoMapping {
    let mut m = RepoMapping::main_only("/ws");
    m.mode = RepoMode::Workspace;
    m
}

fn http(canonical: &str, url: &str, strip: &str) -> ShowRepo {
    ShowRepo::Http {
        canonical: canonical.to_string(),
        urls: vec![url.to_string()],
        strip_prefix: (!strip.is_empty()).then(|| strip.to_string()),
    }
}

fn v(s: &str) -> BazelVersion {
    BazelVersion::parse(s).unwrap()
}

fn sem() -> gd_bazel_cli::StarlarkSemantics {
    gd_bazel_cli::StarlarkSemantics::default()
}

fn canon(s: &str) -> Binding {
    Binding::Canonical(s.to_string())
}

fn app(s: &str) -> Binding {
    Binding::Apparent(s.to_string())
}

fn map(pairs: &[(RuleSet, Binding)]) -> BTreeMap<RuleSet, Binding> {
    pairs.iter().cloned().collect()
}

const JAVA_URL: &str = "https://github.com/bazelbuild/rules_java/releases/download/8.11.0/rules_java-8.11.0.tar.gz";
const GO_URL: &str = "https://github.com/bazel-contrib/rules_go/releases/download/v0.54.1/rules_go-v0.54.1.zip";
const PB21_URL: &str = "https://github.com/protocolbuffers/protobuf/releases/download/v21.7/protobuf-all-21.7.zip";
const PB29_URL: &str = "https://github.com/protocolbuffers/protobuf/releases/download/v29.3/protobuf-29.3.zip";

#[test]
fn bzlmod_bazel8_canonical_names_by_url() {
    let mapping =
        bzlmod(&[("rules_java", "rules_java+"), ("rules_go", "rules_go+"), ("rules_kotlin", "rules_kotlin+")]);
    let show = [
        http("rules_java+", JAVA_URL, ""),
        http("rules_go+", GO_URL, ""),
        http(
            "rules_kotlin+",
            "https://github.com/bazelbuild/rules_kotlin/releases/download/v2.1.3/rules_kotlin-v2.1.3.tar.gz",
            "",
        ),
    ];
    let got =
        detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("rules_java"), d("rules_go"), d("rules_kotlin")], &show);
    // Python is bundled on Bazel 8 through the default autoloads (rules_python); CC has no autoload hint match;
    // Proto has no autoload hints at all (BazelRuleSetProvider.kt isBundledFor).
    assert_eq!(
        got.bindings,
        map(&[
            (RuleSet::Java, canon("@@rules_java+")),
            (RuleSet::Kotlin, canon("@@rules_kotlin+")),
            (RuleSet::Python, Binding::Builtin),
            (RuleSet::Go, canon("@@rules_go+")),
        ])
    );
    assert!(got.notes.is_empty());
}

#[test]
fn repo_name_io_bazel_rules_go_is_matched_by_url() {
    // bazel_dep(name = "rules_go", repo_name = "io_bazel_rules_go"): the URL of @@rules_go+ wins over the name.
    let mapping = bzlmod(&[("io_bazel_rules_go", "rules_go+")]);
    let direct = [dep("rules_go", Some("io_bazel_rules_go"))];
    let show = [http("rules_go+", GO_URL, "")];
    let names = external_ruleset_names(&mapping, &[], &direct);
    assert_eq!(names, ["io_bazel_rules_go"]);
    let defs = rule_set_definitions(&mapping, &names, &show);
    let routes = calculate_rulesets(&names, &defs, 8, &[]);
    let go = routes.iter().find(|(d, _)| d.rule_set == RuleSet::Go).unwrap();
    assert_eq!(go.1, Some(RulesetName::Canonical("rules_go+".to_string())), "URL route");
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &direct, &show);
    assert_eq!(got.bindings.get(&RuleSet::Go), Some(&canon("@@rules_go+")));
    // Without show_repo output the apparent name is used and mapped through the repo mapping.
    let routes = calculate_rulesets(&names, &[], 8, &[]);
    let go = routes.iter().find(|(d, _)| d.rule_set == RuleSet::Go).unwrap();
    assert_eq!(go.1, Some(RulesetName::Apparent("io_bazel_rules_go".to_string())));
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &direct, &[]);
    assert_eq!(got.bindings.get(&RuleSet::Go), Some(&canon("@@rules_go+")));
    // And without a mapping entry: the apparent name itself.
    let got = detect(&bzlmod(&[]), &[], Some(&v("8.2.0")), &sem(), &direct, &[]);
    assert_eq!(got.bindings.get(&RuleSet::Go), Some(&app("@io_bazel_rules_go")));
}

#[test]
fn protobuf_version_gate() {
    let mapping = bzlmod(&[("protobuf", "protobuf+"), ("rules_proto", "rules_proto+")]);
    let pb = |url: &str| [http("protobuf+", url, "protobuf-x")];
    // protobuf 21 on Bazel 8: identified by URL but < 27 and not bundled for 8 → PROTO dropped;
    // rules_proto present → LEGACY_RULES_PROTO with its deprecation warning.
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("protobuf"), d("rules_proto")], &pb(PB21_URL));
    assert_eq!(got.bindings.get(&RuleSet::Proto), None);
    assert_eq!(got.bindings.get(&RuleSet::LegacyRulesProto), Some(&canon("@@rules_proto+")));
    assert_eq!(got.notes, ["`rules_proto` is deprecated and should be replaced by `protobuf` version at least 27.0"]);
    // Same without rules_proto: neither.
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("protobuf")], &pb(PB21_URL));
    assert_eq!(got.bindings.get(&RuleSet::Proto), None);
    assert_eq!(got.bindings.get(&RuleSet::LegacyRulesProto), None);
    // protobuf 21 on Bazel 7: bundled → builtin (no @protobuf loads).
    let got = detect(&mapping, &[], Some(&v("7.5.0")), &sem(), &[d("protobuf")], &pb(PB21_URL));
    assert_eq!(got.bindings.get(&RuleSet::Proto), Some(&Binding::Builtin));
    // protobuf 29 / 27: canonical.
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("protobuf")], &pb(PB29_URL));
    assert_eq!(got.bindings.get(&RuleSet::Proto), Some(&canon("@@protobuf+")));
    let pb27 = "https://github.com/protocolbuffers/protobuf/archive/refs/tags/v27.0.tar.gz";
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("protobuf")], &pb(pb27));
    assert_eq!(got.bindings.get(&RuleSet::Proto), Some(&canon("@@protobuf+")));
    // A URL outside the versioning scheme counts as a mismatch (versionMatch: no regex match → false).
    let odd = "https://github.com/protocolbuffers/protobuf/archive/abcdef.tar.gz";
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("protobuf")], &pb(odd));
    assert_eq!(got.bindings.get(&RuleSet::Proto), None);
    // Name only (no show_repo): no version gate.
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("protobuf")], &[]);
    assert_eq!(got.bindings.get(&RuleSet::Proto), Some(&canon("@@protobuf+")));
    // Not present at all: builtin on 7, absent on 8 (no autoload hints).
    assert_eq!(
        detect(&bzlmod(&[]), &[], Some(&v("7.5.0")), &sem(), &[], &[]).bindings.get(&RuleSet::Proto),
        Some(&Binding::Builtin)
    );
    assert_eq!(detect(&bzlmod(&[]), &[], Some(&v("8.2.0")), &sem(), &[], &[]).bindings.get(&RuleSet::Proto), None);
}

#[test]
fn url_major_version_table() {
    let cases: [(&str, Option<u32>); 9] = [
        (PB21_URL, Some(21)),
        (PB29_URL, Some(29)),
        ("https://github.com/protocolbuffers/protobuf/archive/refs/tags/v27.1.tar.gz", Some(27)),
        ("https://x/download/v3.1/y", Some(3)),
        ("https://x/download/v30/y", None),
        ("https://x/download/30.1/y", None),
        // Greedy `.*`: the rightmost occurrence wins.
        ("https://x/download/v27.0/tags/v3.1", Some(3)),
        ("https://x/tags/v3.1/download/v28.0", Some(28)),
        ("https://x/download/v99999999999.1/", Some(0)),
    ];
    for (url, want) in cases {
        assert_eq!(url_major_version(url), want, "{url}");
    }
}

#[test]
fn only_top_level_http_archives_are_matched() {
    // A strip_prefix with '/' is a sub-rule of a bigger archive (BazelBspAspectsManager.kt:85-87).
    let mapping = bzlmod(&[("rules_go", "rules_go+")]);
    let show = [http("rules_go+", GO_URL, "rules_go-0.54/sub")];
    let names = external_ruleset_names(&mapping, &[], &[d("rules_go")]);
    let defs = rule_set_definitions(&mapping, &names, &show);
    let routes = calculate_rulesets(&names, &defs, 8, &[]);
    let go = routes.iter().find(|(d, _)| d.rule_set == RuleSet::Go).unwrap();
    assert_eq!(go.1, Some(RulesetName::Apparent("rules_go".to_string())));
    // A top-level strip_prefix is fine; the URL route then gives the show_repo canonical name.
    let show = [http("rules_go+", GO_URL, "rules_go-0.54")];
    let defs = rule_set_definitions(&mapping, &names, &show);
    let go = calculate_rulesets(&names, &defs, 8, &[]).into_iter().find(|(d, _)| d.rule_set == RuleSet::Go).unwrap();
    assert_eq!(go.1, Some(RulesetName::Canonical("rules_go+".to_string())));
    // Local and other repositories never match by URL.
    let show = [
        ShowRepo::Local { canonical: "rules_go+".to_string(), path: "/src/rules_go".to_string() },
        ShowRepo::Other { canonical: "rules_go+".to_string(), rule: "git_repository".to_string() },
    ];
    let defs = rule_set_definitions(&mapping, &names, &show);
    let go = calculate_rulesets(&names, &defs, 8, &[]).into_iter().find(|(d, _)| d.rule_set == RuleSet::Go).unwrap();
    assert_eq!(go.1, Some(RulesetName::Apparent("rules_go".to_string())));
}

#[test]
fn urls_must_start_with_the_host_location() {
    // A fork hosted elsewhere is not identified by URL; the apparent name is used.
    let mapping = bzlmod(&[("rules_java", "rules_java+")]);
    let show = [http("rules_java+", "https://mirror.example.com/bazelbuild/rules_java/rules_java-8.tar.gz", "")];
    let names = external_ruleset_names(&mapping, &[], &[d("rules_java")]);
    let defs = rule_set_definitions(&mapping, &names, &show);
    let java =
        calculate_rulesets(&names, &defs, 8, &[]).into_iter().find(|(d, _)| d.rule_set == RuleSet::Java).unwrap();
    assert_eq!(java.1, Some(RulesetName::Apparent("rules_java".to_string())));
}

#[test]
fn show_repo_is_limited_to_the_rule_set_names() {
    // HG looks up the repositories of the rule-set name list only (ProjectResolver.kt:123-130): a repository that
    // no name maps to is ignored even when its URL looks like rules_go.
    let mapping = bzlmod(&[("other", "other+")]);
    let show = [http("other+", GO_URL, "")];
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[], &show);
    assert_eq!(got.bindings.get(&RuleSet::Go), None);
    // Every direct dependency is in the name list, so a renamed module is still identified by its URL (HG does the
    // same; the engine only fetches `repos_to_show`, which skips unknown names).
    let mapping = bzlmod(&[("my_go", "my_go+")]);
    let show = [http("my_go+", GO_URL, "")];
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("my_go")], &show);
    assert_eq!(got.bindings.get(&RuleSet::Go), Some(&canon("@@my_go+")));
    assert!(repos_to_show(&[d("my_go")]).is_empty());
    // In WORKSPACE mode no repository definitions are used at all.
    let got = detect(&workspace(), &[], Some(&v("8.2.0")), &sem(), &workspace_deps(&["my_go".to_string()]), &show);
    assert_eq!(got.bindings.get(&RuleSet::Go), None);
}

#[test]
fn duplicate_urls_map_to_the_last_definition() {
    // associateBy: the last canonical name for a URL wins.
    let mapping = bzlmod(&[("rules_go", "rules_go+"), ("io_bazel_rules_go", "rules_go2+")]);
    let show = [http("rules_go+", GO_URL, ""), http("rules_go2+", GO_URL, "")];
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("rules_go"), d("io_bazel_rules_go")], &show);
    assert_eq!(got.bindings.get(&RuleSet::Go), Some(&canon("@@rules_go2+")));
}

#[test]
fn java_is_builtin_on_bazel_7() {
    let mapping = bzlmod(&[("rules_java", "rules_java~"), ("rules_kotlin", "rules_kotlin~")]);
    let show = [http("rules_java~", JAVA_URL, "")];
    for version in ["7.5.0", "7.6.1"] {
        let got = detect(&mapping, &[], Some(&v(version)), &sem(), &[d("rules_java"), d("rules_kotlin")], &show);
        assert_eq!(got.bindings.get(&RuleSet::Java), Some(&Binding::Builtin), "{version}");
        assert_eq!(got.bindings.get(&RuleSet::Kotlin), Some(&canon("@@rules_kotlin~")));
        // Bundled on Bazel < 8: Python, Proto, CC builtin when not declared.
        assert_eq!(got.bindings.get(&RuleSet::Python), Some(&Binding::Builtin));
        assert_eq!(got.bindings.get(&RuleSet::Proto), Some(&Binding::Builtin));
        assert_eq!(got.bindings.get(&RuleSet::Cc), Some(&Binding::Builtin));
    }
    // Unknown release: HG's fallback (7.5) → Java builtin as well.
    let got = detect(&mapping, &[], None, &sem(), &[d("rules_java")], &show);
    assert_eq!(got.bindings.get(&RuleSet::Java), Some(&Binding::Builtin));
    // Bazel 8: the canonical repository.
    let got = detect(&mapping, &[], Some(&v("8.0.0")), &sem(), &[d("rules_java")], &show);
    assert_eq!(got.bindings.get(&RuleSet::Java), Some(&canon("@@rules_java~")));
}

#[test]
fn autoloads_decide_bundled_rule_sets_on_bazel_8_and_9() {
    let none = bzlmod(&[]);
    // Bazel 8 defaults: rules_python, rules_java (and rules_android) are autoloaded.
    let got = detect(&none, &[], Some(&v("8.2.0")), &sem(), &[], &[]);
    assert_eq!(got.bindings, map(&[(RuleSet::Java, Binding::Builtin), (RuleSet::Python, Binding::Builtin)]));
    // An explicit list: hints (CcInfo, JavaInfo) count as well as names; `+`/`@` prefixes are stripped.
    let s = gd_bazel_cli::StarlarkSemantics::parse(
        "StarlarkSemantics{incompatible_autoload_externally=[+CcInfo, @JavaInfo]}",
    );
    let got = detect(&none, &[], Some(&v("8.2.0")), &s, &[], &[]);
    assert_eq!(got.bindings, map(&[(RuleSet::Java, Binding::Builtin), (RuleSet::Cc, Binding::Builtin)]));
    // An empty list disables autoloads.
    let s = gd_bazel_cli::StarlarkSemantics::parse("StarlarkSemantics{incompatible_autoload_externally=[]}");
    assert!(detect(&none, &[], Some(&v("8.2.0")), &s, &[], &[]).bindings.is_empty());
    // Bazel 9: autoloads disabled in the main repository by default → nothing bundled.
    assert!(detect(&none, &[], Some(&v("9.0.0")), &sem(), &[], &[]).bindings.is_empty());
    // ... unless re-enabled.
    let s = gd_bazel_cli::StarlarkSemantics::parse(
        "StarlarkSemantics{incompatible_autoload_externally=[rules_python], incompatible_disable_autoloads_in_main_repo=false}",
    );
    assert_eq!(
        detect(&none, &[], Some(&v("9.0.0")), &s, &[], &[]).bindings,
        map(&[(RuleSet::Python, Binding::Builtin)])
    );
    // A declared rule set is not builtin even when autoloaded.
    let m = bzlmod(&[("rules_python", "rules_python+")]);
    let got = detect(&m, &[], Some(&v("8.2.0")), &sem(), &[d("rules_python")], &[]);
    assert_eq!(got.bindings.get(&RuleSet::Python), Some(&canon("@@rules_python+")));
}

#[test]
fn kotlin_and_scala_imply_java() {
    // rules_java below rules_kotlin (BazelExternalRulesetsQuery.kt:232-235): visible via the merged mapping.
    let mapping = bzlmod(&[("rules_kotlin", "rules_kotlin+"), ("rules_java", "rules_java+")]);
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("rules_kotlin")], &[]);
    assert_eq!(
        got.bindings,
        map(&[
            (RuleSet::Java, canon("@@rules_java+")),
            (RuleSet::Kotlin, canon("@@rules_kotlin+")),
            (RuleSet::Python, Binding::Builtin),
        ])
    );
    // Not visible from the root module: the apparent name.
    let mapping = bzlmod(&[("rules_scala", "rules_scala+")]);
    let names = external_ruleset_names(&mapping, &[], &[d("rules_scala")]);
    assert_eq!(names, ["rules_scala", "rules_java"]);
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[d("rules_scala")], &[]);
    assert_eq!(got.bindings.get(&RuleSet::Java), Some(&app("@rules_java")));
    assert_eq!(got.bindings.get(&RuleSet::Scala), Some(&canon("@@rules_scala+")));
    // Matched by module name, not apparent name (BzlmodGraph.getAllDirectRulesetDependencyNames uses `name`).
    let names = external_ruleset_names(&bzlmod(&[]), &[], &[dep("rules_kotlin", Some("io_bazel_rules_kotlin"))]);
    assert_eq!(names, ["io_bazel_rules_kotlin", "rules_java"]);
    let names = external_ruleset_names(&bzlmod(&[]), &[], &[dep("my_kotlin", Some("rules_kotlin"))]);
    assert_eq!(names, ["rules_kotlin"]);
}

#[test]
fn enabled_rules_replace_discovery() {
    // BazelEnabledRulesetsQueryImpl: enabled rules + their needed transitive rules; graph and WORKSPACE ignored.
    let mapping = bzlmod(&[("rules_kotlin", "rules_kotlin+"), ("rules_go", "rules_go+")]);
    let names =
        external_ruleset_names(&mapping, &["rules_kotlin".to_string(), "rules_kotlin".to_string()], &[d("rules_go")]);
    assert_eq!(names, ["rules_kotlin", "rules_java"]);
    let got = detect(&mapping, &["rules_kotlin".to_string()], Some(&v("8.2.0")), &sem(), &[d("rules_go")], &[]);
    assert_eq!(got.bindings.get(&RuleSet::Go), None);
    assert_eq!(got.bindings.get(&RuleSet::Kotlin), Some(&canon("@@rules_kotlin+")));
    assert_eq!(got.bindings.get(&RuleSet::Java), Some(&app("@rules_java")));
}

#[test]
fn workspace_mode() {
    // WORKSPACE names are apparent names; show_repo is not used; the mapping does not translate names.
    let names: Vec<String> =
        ["io_bazel_rules_go", "rules_python", "io_bazel_rules_kotlin"].iter().map(|s| s.to_string()).collect();
    let direct = workspace_deps(&names);
    assert_eq!(
        direct[0],
        ModuleDep {
            name: "io_bazel_rules_go".into(),
            apparent_name: Some("io_bazel_rules_go".into()),
            version: String::new()
        }
    );
    let show = [http("io_bazel_rules_go", GO_URL, "")];
    let got = detect(&workspace(), &[], Some(&v("7.5.0")), &sem(), &direct, &show);
    assert_eq!(
        got.bindings,
        map(&[
            (RuleSet::Java, Binding::Builtin),
            (RuleSet::Kotlin, app("@io_bazel_rules_kotlin")),
            (RuleSet::Python, app("@rules_python")),
            (RuleSet::Go, app("@io_bazel_rules_go")),
            (RuleSet::Proto, Binding::Builtin),
            (RuleSet::Cc, Binding::Builtin),
        ])
    );
    // No implied rules_java in WORKSPACE mode.
    assert_eq!(
        external_ruleset_names(&workspace(), &[], &workspace_deps(&["rules_kotlin".to_string()])),
        ["rules_kotlin"]
    );
    // A dependency without apparent name in WORKSPACE mode is taken by name.
    assert_eq!(external_ruleset_names(&workspace(), &[], &[dep("rules_go", None)]), ["rules_go"]);
}

#[test]
fn old_graphs_without_apparent_name_use_the_mapping() {
    // Bazel <= 7.4.1: BzlmodDependency.toApparentName looks up `<name>~` / `<name>+` in the mapping.
    let mapping = bzlmod(&[("io_bazel_rules_go", "rules_go~"), ("rules_python", "rules_python+")]);
    let names = external_ruleset_names(
        &mapping,
        &[],
        &[dep("rules_go", None), dep("rules_python", None), dep("unknown", None)],
    );
    assert_eq!(names, ["io_bazel_rules_go", "rules_python"]);
    let got = detect(&mapping, &[], Some(&v("7.4.1")), &sem(), &[dep("rules_go", None)], &[]);
    assert_eq!(got.bindings.get(&RuleSet::Go), Some(&canon("@@rules_go~")));
    // Indirect rules_java without apparent names: mapped too, or dropped.
    let mapping = bzlmod(&[("rules_kotlin", "rules_kotlin~"), ("my_java", "rules_java~")]);
    assert_eq!(external_ruleset_names(&mapping, &[], &[dep("rules_kotlin", None)]), ["rules_kotlin", "my_java"]);
    assert_eq!(external_ruleset_names(&bzlmod(&[]), &[], &[dep("rules_kotlin", None)]), Vec::<String>::new());
}

#[test]
fn root_module_is_a_rule_set() {
    // The project *is* rules_kotlin: its own module name maps to the main repository (`@@`).
    let mapping = bzlmod(&[("rules_kotlin", "")]);
    let names = external_ruleset_names(&mapping, &[], &[]);
    assert_eq!(names, ["rules_kotlin"]);
    let got = detect(&mapping, &[], Some(&v("8.2.0")), &sem(), &[], &[]);
    assert_eq!(got.bindings.get(&RuleSet::Kotlin), Some(&canon("@@")));
    // An ordinary root module name changes nothing.
    let got = detect(&bzlmod(&[("my_project", "")]), &[], Some(&v("9.0.0")), &sem(), &[], &[]);
    assert!(got.bindings.is_empty());
}

#[test]
fn names_are_deduplicated_in_order() {
    let mapping = bzlmod(&[("rules_kotlin", "rules_kotlin+"), ("rules_java", "rules_java+"), ("ws", "")]);
    let names = external_ruleset_names(&mapping, &[], &[d("rules_java"), d("rules_kotlin"), d("rules_java")]);
    assert_eq!(names, ["rules_java", "rules_kotlin", "ws"]);
}

#[test]
fn repos_to_show_table() {
    let direct = [
        d("rules_java"),
        dep("rules_go", Some("io_bazel_rules_go")),
        dep("my_kotlin", Some("rules_kotlin")),
        dep("rules_python", None),
        d("googletest"),
        dep("protobuf", Some("com_google_protobuf")),
        d("rules_java"),
        d("platforms"),
    ];
    assert_eq!(
        repos_to_show(&direct),
        ["@rules_java", "@io_bazel_rules_go", "@rules_kotlin", "rules_python", "@com_google_protobuf"]
    );
    assert!(repos_to_show(&[]).is_empty());
    // Every rule-set name is known.
    for def in &RULE_SETS {
        for n in def.names {
            assert_eq!(repos_to_show(&[d(n)]), [format!("@{n}")]);
        }
    }
}

#[test]
fn deprecation_notes_follow_detection() {
    let got = detect(&bzlmod(&[]), &["rules_proto".to_string()], Some(&v("9.0.0")), &sem(), &[], &[]);
    assert_eq!(got.bindings, map(&[(RuleSet::LegacyRulesProto, app("@rules_proto"))]));
    assert_eq!(got.notes.len(), 1);
    assert!(detect(&bzlmod(&[]), &[], Some(&v("9.0.0")), &sem(), &[], &[]).notes.is_empty());
}

#[test]
fn every_rule_set_is_covered_once() {
    let mut seen: Vec<RuleSet> = RULE_SETS.iter().map(|d| d.rule_set).collect();
    seen.sort();
    assert_eq!(seen, RuleSet::ALL.to_vec());
    // Bundled flags and hints as in the HG providers.
    let bundled: Vec<RuleSet> = RULE_SETS.iter().filter(|d| d.bundled).map(|d| d.rule_set).collect();
    assert_eq!(bundled, [RuleSet::Java, RuleSet::Python, RuleSet::Proto, RuleSet::Cc]);
}

// ---------------------------------------------------------------------------------------------------------------------
// Recorded Bazel outputs (WP12a fixtures; skipped when absent)

fn recorded(version: &str) -> Option<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/recorded")
        .join(format!("bazel-{version}/ws-multilang"));
    dir.join("mod_graph.json").exists().then_some(dir)
}

fn detect_recorded(version: &str) -> Option<(Detected, Vec<String>, RepoMapping)> {
    use gd_bazel_cli::mod_out;
    let dir = recorded(version)?;
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
    let dump = read("dump_repo_mapping.txt")?;
    let mut mapping = bzlmod(&[]);
    mapping.apparent_to_canonical = mod_out::parse_dump_repo_mapping(&dump, 1).unwrap().remove(0);
    let (_, direct) = mod_out::parse_mod_graph_direct_deps(&read("mod_graph.json")?).unwrap();
    let show = match read("show_repo.ndjson") {
        Some(json) => mod_out::parse_show_repo_json(&json),
        None => mod_out::parse_show_repo_text(&read("show_repo.txt")?),
    };
    let semantics = gd_bazel_cli::StarlarkSemantics::parse(read("semantics.txt")?.trim());
    let to_show = repos_to_show(&direct);
    Some((detect(&mapping, &[], Some(&v(version)), &semantics, &direct, &show), to_show, mapping))
}

#[test]
fn recorded_ws_multilang() {
    let mut ran = 0;
    for (version, sep) in [("7.5.0", "~"), ("8.2.0", "+"), ("9.3.3", "+")] {
        let Some((got, to_show, mapping)) = detect_recorded(version) else {
            eprintln!("recorded fixtures for {version} absent; skipped");
            continue;
        };
        ran += 1;
        let c = |n: &str| canon(&format!("@@{n}{sep}"));
        let mut want = map(&[
            (RuleSet::Java, c("rules_java")),
            (RuleSet::Kotlin, c("rules_kotlin")),
            (RuleSet::Python, c("rules_python")),
            (RuleSet::Go, c("rules_go")),
            (RuleSet::Cc, c("rules_cc")),
        ]);
        if version.starts_with('7') {
            want.insert(RuleSet::Java, Binding::Builtin);
            want.insert(RuleSet::Proto, Binding::Builtin);
        }
        assert_eq!(got.bindings, want, "bazel {version}");
        // The show_repo arguments name the same repositories the recorder looked up (MANIFEST transcript 06).
        let canonical: Vec<String> =
            to_show.iter().map(|a| mapping.canonical_of(a.trim_start_matches('@')).unwrap().to_string()).collect();
        let want_repos: Vec<String> = ["rules_java", "rules_kotlin", "rules_python", "rules_go", "rules_cc"]
            .iter()
            .map(|n| format!("{n}{sep}"))
            .collect();
        let mut sorted = canonical.clone();
        sorted.sort();
        let mut want_sorted = want_repos.clone();
        want_sorted.sort();
        assert_eq!(sorted, want_sorted, "bazel {version}");
    }
    eprintln!("recorded ws-multilang versions checked: {ran}");
}

// ---- Go packages driver (A22) ----------------------------------------------------------------------------------------

fn rules_go_repo_m(m: &RepoMapping) -> String {
    rules_go_repo(m, &[])
}

#[test]
fn rules_go_repo_names() {
    // bzlmod: the apparent name of rules_go's canonical repository (Bazel 8 `+`, Bazel 7 `~`, versioned `~x.y`).
    assert_eq!(rules_go_repo_m(&bzlmod(&[("rules_go", "rules_go+"), ("gazelle", "gazelle+")])), "rules_go");
    assert_eq!(rules_go_repo_m(&bzlmod(&[("io_bazel_rules_go", "rules_go~")])), "io_bazel_rules_go");
    assert_eq!(rules_go_repo_m(&bzlmod(&[("my_go", "rules_go~0.50.1")])), "my_go");
    assert_eq!(
        rules_go_repo_m(&bzlmod(&[("go_rules", "rules_go+"), ("io_bazel_rules_go", "rules_go+")])),
        "io_bazel_rules_go",
        "the conventional names win over others"
    );
    assert_eq!(rules_go_repo_m(&bzlmod(&[("rules_gold", "rules_gold+")])), "rules_go", "another module");
    assert_eq!(rules_go_repo_m(&bzlmod(&[])), "rules_go", "not a direct dependency: the default name");
    // WORKSPACE: rules_go's documented name, unless only `rules_go` exists.
    assert_eq!(rules_go_repo_m(&workspace()), "io_bazel_rules_go");
    let mut w = workspace();
    w.apparent_to_canonical.insert("rules_go".into(), "rules_go".into());
    assert_eq!(rules_go_repo_m(&w), "rules_go");
    w.apparent_to_canonical.insert("io_bazel_rules_go".into(), "io_bazel_rules_go".into());
    assert_eq!(rules_go_repo_m(&w), "io_bazel_rules_go");
    // Unknown mapping.
    assert_eq!(rules_go_repo_m(&RepoMapping::main_only("/ws")), "rules_go");
    // MODULE.bazel `bazel_dep` (also when `mod dump_repo_mapping` failed and the mapping is unknown).
    let unknown = RepoMapping::main_only("/ws");
    assert_eq!(rules_go_repo(&unknown, &[d("gazelle"), d("rules_go")]), "rules_go");
    assert_eq!(rules_go_repo(&unknown, &[dep("rules_go", Some("io_bazel_rules_go"))]), "io_bazel_rules_go");
    assert_eq!(rules_go_repo(&workspace(), &[dep("rules_go", Some("rules_go"))]), "rules_go", "beats the mapping");
    assert_eq!(rules_go_repo(&unknown, &[dep("rules_go", None)]), "rules_go", "Bazel <= 7.4.1: no apparent name");
    // WORKSPACE repository names (`workspace_deps`).
    assert_eq!(rules_go_repo(&workspace(), &workspace_deps(&["io_bazel_rules_go".into()])), "io_bazel_rules_go");
}

#[test]
fn go_driver_needs_go_and_resolves_bazel_binary() {
    let m = rules_go_repo_m(&bzlmod(&[("io_bazel_rules_go", "rules_go+")]));
    assert_eq!(go_driver(false, m.clone(), None, "/ws"), None);
    let d = go_driver(true, m.clone(), None, "/ws").unwrap();
    assert_eq!((d.rules_go.as_str(), d.bazel), ("io_bazel_rules_go", None));
    assert_eq!(
        go_driver(true, m.clone(), Some("tools/bazel"), "/ws").unwrap().bazel.as_deref(),
        Some("/ws/tools/bazel")
    );
    assert_eq!(go_driver(true, m.clone(), Some("/opt/bazel"), "/ws").unwrap().bazel.as_deref(), Some("/opt/bazel"));
    assert_eq!(go_driver(true, m.clone(), Some("~/bin/bazel"), "/ws").unwrap().bazel.as_deref(), Some("~/bin/bazel"));
    assert_eq!(go_driver(true, m.clone(), Some("  "), "/ws").unwrap().bazel, None);
    assert!(is_go_kind("go_library") && is_go_kind("go_test") && !is_go_kind("cgo_x") && !is_go_kind("java_go"));
}

#[test]
fn go_load_dirs_from_the_project_view() {
    let ex = |v: &str, excluded: bool| gd_projectview::Excludable { value: v.to_string(), excluded };
    let mut view = gd_projectview::ProjectView {
        directories: vec![
            ex("svc/b/", false),
            ex("svc", false),
            ex("lib", false),
            ex("svc/x", true),
            ex("../up", false),
        ],
        ..Default::default()
    };
    assert_eq!(go_load_dirs(&view), ["lib", "svc"], "sorted, nested dirs folded, excluded and outside dirs dropped");
    view.directories.push(ex(".", false));
    assert!(go_load_dirs(&view).is_empty(), "the whole project: ./... unchanged");
    view.directories = vec![ex("it's", false)];
    assert!(go_load_dirs(&view).is_empty(), "unsafe names are dropped");
}
