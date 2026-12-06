//! Tests of the aspect materialisation. IA has no `sdk/lib` unit tests at 7a2dc9bd, so the load-rewrite cases are
//! hand-written; each cites the IA source line it follows (`IA/sdk/lib/<file>.kt:<line>`).

use super::*;
use gd_core::BazelVersion;
use std::path::PathBuf;

fn ia_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../third_party/intellij-aspect")
}

fn cfg(version: BazelVersion, bindings: &[(RuleSet, Binding)]) -> AspectConfig {
    AspectConfig {
        dir: ".bazelbsp".to_string(),
        package_prefix: String::new(),
        bazel_version: version,
        os: "mac os x".to_string(),
        bindings: bindings.iter().cloned().collect(),
        attr_aspects: None,
        drop_no_ide: false,
    }
}

fn canonical(s: &str) -> Binding {
    Binding::Canonical(s.to_string())
}

fn apparent(s: &str) -> Binding {
    Binding::Apparent(s.to_string())
}

fn bazel8() -> BazelVersion {
    BazelVersion::new(8, 2, 0)
}

fn file<'a>(tree: &'a [(String, String)], path: &str) -> &'a str {
    tree.iter().find(|(p, _)| p == path).map(|(_, c)| c.as_str()).unwrap_or_else(|| panic!("no {path} in tree"))
}

// ---------------------------------------------------------------------------------------------------------------------
// Embedded sources

#[test]
fn sources_are_exactly_the_vendored_archive_files() {
    fn walk(dir: &std::path::Path, rel: &str, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            let rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &rel, out);
            } else if name.ends_with(".bzl") {
                out.push(rel);
            }
        }
    }
    let mut on_disk = Vec::new();
    for pkg in ARCHIVE_PACKAGES {
        walk(&ia_dir().join(pkg), pkg, &mut on_disk);
    }
    on_disk.sort();
    let embedded: Vec<String> = sources().iter().map(|s| s.rel_path.to_string()).collect();
    assert_eq!(embedded, on_disk, "SOURCES must list every *.bzl of common/ intellij/ modules/, sorted");
    for s in sources() {
        let disk = std::fs::read_to_string(ia_dir().join(s.rel_path)).unwrap();
        assert_eq!(s.contents, disk, "{} differs from the vendored file", s.rel_path);
    }
}

#[test]
fn every_vendored_load_is_single_line_and_parses() {
    for s in sources() {
        for (i, line) in s.contents.lines().enumerate() {
            if line.starts_with("load(") {
                match parse_load(line) {
                    Some(Ok(_)) => {}
                    other => panic!("{}:{}: {line:?} → {other:?}", s.rel_path, i + 1),
                }
            }
            assert!(
                !line.trim_start().starts_with("load(") || line.starts_with("load("),
                "indented load in {}",
                s.rel_path
            );
        }
    }
}

/// The module table equals the `intellij_module.define(file = …, rulesets = […])` calls of `modules/*.bzl` and the
/// `MODULES` order of `intellij/modules.bzl` (+ `rules_proto_info`, IA `config/BUILD` `aspect_ide`).
#[test]
fn module_tables_match_the_vendored_definitions() {
    let defined = |file: &str| -> Vec<String> {
        let text = std::fs::read_to_string(ia_dir().join(format!("modules/{file}.bzl"))).unwrap();
        let def = text.split("intellij_module.define(").nth(1).unwrap_or_else(|| panic!("no define in {file}"));
        let def = def.split("\n)").next().unwrap();
        assert!(def.contains(&format!("file = \"{file}\"")), "{file}: file name");
        match def.split("rulesets = [").nth(1) {
            None => Vec::new(),
            Some(r) => r
                .split(']')
                .next()
                .unwrap()
                .split(',')
                .map(|s| s.trim().trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    };
    for def in [&IDE_ASPECT, &CC_DEBUG_ASPECT] {
        for m in def.modules {
            assert_eq!(defined(m.file), m.rulesets, "rulesets of {}", m.file);
        }
    }
    // MODULES order: the list in intellij/modules.bzl names variables; map them to files via its loads.
    let text = std::fs::read_to_string(ia_dir().join("intellij/modules.bzl")).unwrap();
    let var_to_file: BTreeMap<String, String> = text
        .lines()
        .filter_map(|l| {
            let l = l.strip_prefix("load(\"//modules:")?;
            let (file, rest) = l.split_once(".bzl\", ")?;
            let var = rest.split_once(" = ")?.0;
            Some((var.to_string(), file.to_string()))
        })
        .collect();
    let list = text.split("MODULES = [").nth(1).unwrap().split(']').next().unwrap();
    let mut files: Vec<String> =
        list.split(',').map(str::trim).filter(|v| !v.is_empty()).map(|v| var_to_file[v].clone()).collect();
    files.push("rules_proto_info".to_string());
    let ours: Vec<&str> = IDE_ASPECT.modules.iter().map(|m| m.file).collect();
    assert_eq!(files, ours);
    for m in IDE_ASPECT.modules.iter().chain(CC_DEBUG_ASPECT.modules) {
        for r in m.rulesets {
            assert!(RuleSet::from_ia_name(r).is_some() || *r == "PLATFORMS", "unknown rule set {r}");
        }
    }
}

#[test]
fn rule_set_names_round_trip() {
    for r in RuleSet::ALL {
        assert_eq!(RuleSet::from_ia_name(r.ia_name()), Some(r));
        assert!(r.default_repo().starts_with('@') && !r.default_repo().starts_with("@@"));
    }
    assert_eq!(RuleSet::from_ia_name("PLATFORMS"), None);
    // IA sdk/lib/aspectchoice.kt:19-30
    assert_eq!(RuleSet::Proto.default_repo(), "@protobuf");
    assert_eq!(RuleSet::LegacyRulesProto.default_repo(), "@rules_proto");
    assert_eq!(RuleSet::ForeignCc.default_repo(), "@rules_foreign_cc");
}

// ---------------------------------------------------------------------------------------------------------------------
// Load-rewrite table (rewrite_load_line)

#[test]
fn load_rewrite_table() {
    let java_canon = (RuleSet::Java, canonical("@@rules_java+"));
    let kotlin_app = (RuleSet::Kotlin, apparent("@io_bazel_rules_kotlin"));
    let py_builtin = (RuleSet::Python, Binding::Builtin);
    let cc_builtin = (RuleSet::Cc, Binding::Builtin);
    let cc_canon = (RuleSet::Cc, canonical("@@rules_cc+"));
    let proto_builtin = (RuleSet::Proto, Binding::Builtin);
    let b8 = || bazel8();
    let b7 = || BazelVersion::new(7, 5, 0);

    struct Case {
        cite: &'static str,
        version: BazelVersion,
        prefix: &'static str,
        bindings: Vec<(RuleSet, Binding)>,
        line: &'static str,
        want: Option<&'static str>,
    }
    let case = |cite, version, prefix, bindings: Vec<(RuleSet, Binding)>, line, want| Case {
        cite,
        version,
        prefix,
        bindings,
        line,
        want,
    };
    let cases = vec![
        // Not a load statement: LOAD_STATEMENT_RX does not match, the line is kept.
        case("loads.kt:21,39-41", b8(), "", vec![], "x = 1", Some("x = 1")),
        case(
            "loads.kt:21 (no leading blank)",
            b8(),
            "",
            vec![],
            "  load(\"//a:b.bzl\", \"c\")",
            Some("  load(\"//a:b.bzl\", \"c\")"),
        ),
        case("loads.kt:21 (one line only)", b8(), "", vec![], "load(\"//a:b.bzl\",", Some("load(\"//a:b.bzl\",")),
        case(
            "loads.kt:21 ([^)]+)",
            b8(),
            "",
            vec![],
            "load(\"//a:b.bzl\", x = f())",
            Some("load(\"//a:b.bzl\", x = f())"),
        ),
        case(
            "loads.kt:21 (comma right after module)",
            b8(),
            "",
            vec![],
            "load(\"//a:b.bzl\" , \"c\")",
            Some("load(\"//a:b.bzl\" , \"c\")"),
        ),
        case(
            "loads.kt:21 (trailing text)",
            b8(),
            "",
            vec![],
            "load(\"//a:b.bzl\", \"c\")  # x",
            Some("load(\"//a:b.bzl\", \"c\")  # x"),
        ),
        // Invalid module identifier: IA throws; kept verbatim here.
        case("loads.kt:87-88", b8(), "", vec![], "load(\"a.bzl\", \"c\")", Some("load(\"a.bzl\", \"c\")")),
        case(
            "loads.kt:23,87-88 (@ needs a name)",
            b8(),
            "",
            vec![],
            "load(\"@//a:b.bzl\", \"c\")",
            Some("load(\"@//a:b.bzl\", \"c\")"),
        ),
        // Relative loads are untouched by every transformer.
        case(
            "loads.kt:79-81; transformers.kt:31",
            b8(),
            "",
            vec![],
            "load(\":module.bzl\", \"intellij_module\")",
            Some("load(\":module.bzl\", \"intellij_module\")"),
        ),
        // Absolute loads get the deploy prefix.
        case(
            "loads.kt:83-85; transformers.kt:30-36",
            b8(),
            "",
            vec![],
            "load(\"//common:common.bzl\", \"intellij_common\")",
            Some("load(\"//.bazelbsp/common:common.bzl\", \"intellij_common\")"),
        ),
        case(
            "transformers.kt:34 (prefix below workspace root)",
            b8(),
            "sub/",
            vec![],
            "load(\"//config:config.bzl\", \"config\")",
            Some("load(\"//sub/.bazelbsp/config:config.bzl\", \"config\")"),
        ),
        // Argument list is trimmed and re-joined with ", ".
        case(
            "loads.kt:77,104",
            b8(),
            "",
            vec![],
            "load(\"//a:b.bzl\",    \"c\", d = \"e\"   )",
            Some("load(\"//.bazelbsp/a:b.bzl\", \"c\", d = \"e\")"),
        ),
        case(
            "loads.kt:77,104 (no blank after comma)",
            b8(),
            "",
            vec![],
            "load(\"//a:b.bzl\",\"c\")",
            Some("load(\"//.bazelbsp/a:b.bzl\", \"c\")"),
        ),
        // External repositories: mapped names are replaced, others kept.
        case(
            "transformers.kt:43-56",
            b8(),
            "",
            vec![java_canon.clone()],
            "load(\"@rules_java//java:defs.bzl\", \"JavaInfo\")",
            Some("load(\"@@rules_java+//java:defs.bzl\", \"JavaInfo\")"),
        ),
        case(
            "transformers.kt:43-56 (apparent)",
            b8(),
            "",
            vec![kotlin_app.clone()],
            "load(\"@rules_kotlin//kotlin/internal:defs.bzl\", \"KtJvmInfo\")",
            Some("load(\"@io_bazel_rules_kotlin//kotlin/internal:defs.bzl\", \"KtJvmInfo\")"),
        ),
        case(
            "transformers.kt:49 (unmapped repo)",
            b8(),
            "",
            vec![java_canon.clone()],
            "load(\"@bazel_tools//tools/build_defs/cc:action_names.bzl\", \"ACTION_NAMES\")",
            Some("load(\"@bazel_tools//tools/build_defs/cc:action_names.bzl\", \"ACTION_NAMES\")"),
        ),
        case(
            "transformers.kt:49 (rule set without binding)",
            b8(),
            "",
            vec![],
            "load(\"@rules_go//go:def.bzl\", \"go_context\")",
            Some("load(\"@rules_go//go:def.bzl\", \"go_context\")"),
        ),
        case(
            "transformers.kt:49 (already canonical)",
            b8(),
            "",
            vec![java_canon.clone()],
            "load(\"@@rules_java+//java:defs.bzl\", \"JavaInfo\")",
            Some("load(\"@@rules_java+//java:defs.bzl\", \"JavaInfo\")"),
        ),
        // Builtin rule sets: their loads are deleted.
        case(
            "transformers.kt:62-71",
            b8(),
            "",
            vec![py_builtin.clone()],
            "load(\"@rules_python//python:defs.bzl\", \"PyInfo\")",
            None,
        ),
        case(
            "transformers.kt:62-71 (protobuf)",
            b7(),
            "",
            vec![proto_builtin.clone()],
            "load(\"@protobuf//bazel/common:proto_info.bzl\", \"ProtoInfo\")",
            None,
        ),
        case(
            "transformers.kt:62-71 (other repo kept)",
            b8(),
            "",
            vec![py_builtin.clone()],
            "load(\"@rules_java//java:defs.bzl\", \"JavaInfo\")",
            Some("load(\"@rules_java//java:defs.bzl\", \"JavaInfo\")"),
        ),
        // Field loads of builtin rule sets: deleted (materialize injects the constant).
        case(
            "transformers.kt:91-110; deploy.kt:63-65",
            b8(),
            "",
            vec![cc_builtin.clone()],
            "load(\"@rules_cc//cc:find_cc_toolchain.bzl\", \"CC_TOOLCHAIN_TYPE\")",
            None,
        ),
        case(
            "transformers.kt:112-115; deploy.kt:66-68",
            b8(),
            "",
            vec![py_builtin.clone()],
            "load(\"@rules_python//python/private:toolchain_types.bzl\", PYTHON_TOOLCHAIN_TYPE = \"TARGET_TOOLCHAIN_TYPE\")",
            None,
        ),
        case(
            "transformers.kt:117-120; deploy.kt:69-71",
            b7(),
            "",
            vec![],
            "load(\"@rules_java//java/common:java_semantics.bzl\", JAVA_SEMANTICS = \"semantics\")",
            None,
        ),
        // Field loads of non-builtin rule sets are ordinary external loads.
        case(
            "deploy.kt:63 (CC not builtin)",
            b8(),
            "",
            vec![cc_canon.clone()],
            "load(\"@rules_cc//cc:find_cc_toolchain.bzl\", \"CC_TOOLCHAIN_TYPE\")",
            Some("load(\"@@rules_cc+//cc:find_cc_toolchain.bzl\", \"CC_TOOLCHAIN_TYPE\")"),
        ),
        // Field loads only match external loads (transformers.kt:98).
        case(
            "transformers.kt:98 (absolute load)",
            b8(),
            "",
            vec![cc_builtin.clone()],
            "load(\"//x:y.bzl\", \"CC_TOOLCHAIN_TYPE\")",
            Some("load(\"//.bazelbsp/x:y.bzl\", \"CC_TOOLCHAIN_TYPE\")"),
        ),
        // Java is builtin on Bazel <= 7 even with a canonical binding (HG BazelBspAspectsManager.kt:137,147).
        case(
            "HG BazelBspAspectsManager.kt:137,147",
            b7(),
            "",
            vec![java_canon.clone()],
            "load(\"@rules_java//java:defs.bzl\", \"JavaInfo\")",
            None,
        ),
        case(
            "HG BazelBspAspectsManager.kt:147 (Java not detected)",
            b7(),
            "",
            vec![],
            "load(\"@rules_java//java:defs.bzl\", \"JavaInfo\")",
            None,
        ),
        case(
            "HG BazelBspAspectsManager.kt:137 (Bazel 8)",
            b8(),
            "",
            vec![java_canon.clone()],
            "load(\"@rules_java//java/common:java_semantics.bzl\", JAVA_SEMANTICS = \"semantics\")",
            Some("load(\"@@rules_java+//java/common:java_semantics.bzl\", JAVA_SEMANTICS = \"semantics\")"),
        ),
    ];
    for c in cases {
        let mut config = cfg(c.version.clone(), &c.bindings);
        config.package_prefix = c.prefix.to_string();
        let got = rewrite_load_line(c.line, &config);
        assert_eq!(got.as_deref(), c.want, "{} ({})", c.cite, c.line);
    }
}

#[test]
fn binding_strings_are_normalised() {
    // `Binding` values without the @/@@ prefix still produce valid repository names.
    let config = cfg(bazel8(), &[(RuleSet::Go, canonical("rules_go+")), (RuleSet::Kotlin, apparent("rules_kotlin"))]);
    assert_eq!(
        rewrite_load_line("load(\"@rules_go//go:def.bzl\", \"go_context\")", &config).as_deref(),
        Some("load(\"@@rules_go+//go:def.bzl\", \"go_context\")")
    );
    assert_eq!(
        rewrite_load_line("load(\"@rules_kotlin//kotlin:jvm.bzl\", \"x\")", &config).as_deref(),
        Some("load(\"@rules_kotlin//kotlin:jvm.bzl\", \"x\")")
    );
    // The main repository (project *is* rules_kotlin): "@@".
    let config = cfg(bazel8(), &[(RuleSet::Kotlin, canonical("@@"))]);
    assert_eq!(
        rewrite_load_line("load(\"@rules_kotlin//kotlin/internal:opts.bzl\", \"x\")", &config).as_deref(),
        Some("load(\"@@//kotlin/internal:opts.bzl\", \"x\")")
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// transform_file

fn plan(config: &AspectConfig) -> Plan {
    Plan::new(config)
}

#[test]
fn transform_file_moves_loads_first_and_drops_the_trailing_newline() {
    // loads.kt:33-53
    let text = "# header\nload(\"//a:b.bzl\", \"c\")\n\nx = 1\nload(\":d.bzl\", \"e\")\ny = 2\n";
    let got = transform_file(text, &plan(&cfg(bazel8(), &[])));
    assert_eq!(got, "load(\"//.bazelbsp/a:b.bzl\", \"c\")\nload(\":d.bzl\", \"e\")\n# header\n\nx = 1\ny = 2");
    // Without loads the output starts with the separator newline.
    assert_eq!(transform_file("# generated BUILD file", &plan(&cfg(bazel8(), &[]))), "\n# generated BUILD file");
    assert_eq!(transform_file("", &plan(&cfg(bazel8(), &[]))), "\n");
    // CRLF input: lines are split like Kotlin useLines.
    assert_eq!(
        transform_file("a\r\nload(\":x.bzl\", \"y\")\r\n", &plan(&cfg(bazel8(), &[]))),
        "load(\":x.bzl\", \"y\")\na"
    );
}

#[test]
fn transform_file_injects_field_constants_for_builtin_rule_sets() {
    let cc_info = sources().iter().find(|s| s.rel_path == "modules/cc_info.bzl").unwrap().contents;
    let got = transform_file(cc_info, &plan(&cfg(bazel8(), &[(RuleSet::Cc, Binding::Builtin)])));
    assert!(!got.contains("@rules_cc"), "{got}");
    let after_loads = got.lines().find(|l| !l.starts_with("load(")).unwrap();
    assert_eq!(after_loads, "CC_TOOLCHAIN_TYPE = Label(\"@bazel_tools//tools/cpp:toolchain_type\")");
    assert_eq!(got.matches("CC_TOOLCHAIN_TYPE = ").count(), 1);

    // Java on Bazel 7: JAVA_SEMANTICS struct, both @rules_java loads gone (java_toolchain_info.bzl:15-16).
    let jti = sources().iter().find(|s| s.rel_path == "modules/java_toolchain_info.bzl").unwrap().contents;
    let got =
        transform_file(jti, &plan(&cfg(BazelVersion::new(7, 5, 0), &[(RuleSet::Java, canonical("@@rules_java+"))])));
    assert!(!got.contains("@rules_java"), "{got}");
    assert!(got.contains(
        "\nJAVA_SEMANTICS = struct(JAVA_TOOLCHAIN_TYPE = Label(\"@bazel_tools//tools/jdk:toolchain_type\"))\n# Copyright"
    ));

    // Several field loads in one file: applied in deploy.kt order (CC, PYTHON, JAVA), each prepended.
    let text = "load(\"@rules_cc//cc:x.bzl\", \"CC_TOOLCHAIN_TYPE\")\n\
                load(\"@rules_python//p:x.bzl\", PYTHON_TOOLCHAIN_TYPE = \"T\")\nbody";
    let config = cfg(bazel8(), &[(RuleSet::Cc, Binding::Builtin), (RuleSet::Python, Binding::Builtin)]);
    assert_eq!(
        transform_file(text, &plan(&config)),
        "\nPYTHON_TOOLCHAIN_TYPE = Label(\"@bazel_tools//tools/python:toolchain_type\")\n\
         CC_TOOLCHAIN_TYPE = Label(\"@bazel_tools//tools/cpp:toolchain_type\")\nbody"
    );
}

#[test]
fn transform_file_rewrites_the_scala_toolchain_constant() {
    // transformers.kt:122-130; deploy.kt:72-74
    let scala = sources().iter().find(|s| s.rel_path == "modules/scala_info.bzl").unwrap().contents;
    assert!(scala.contains("\nSCALA_TOOLCHAIN_TYPE = \"@rules_scala//scala:toolchain_type\"\n"));
    let got = transform_file(scala, &plan(&cfg(bazel8(), &[(RuleSet::Scala, canonical("@@rules_scala+"))])));
    assert_eq!(got.matches("SCALA_TOOLCHAIN_TYPE = ").count(), 1);
    assert!(got.contains("\nSCALA_TOOLCHAIN_TYPE = \"@@rules_scala+//scala:toolchain_type\"\n# Copyright"), "{got}");
    // Without a Scala binding the line stays where it is.
    let got = transform_file(scala, &plan(&cfg(bazel8(), &[])));
    assert!(got.contains("\nSCALA_TOOLCHAIN_TYPE = \"@rules_scala//scala:toolchain_type\"\n"));
    // A builtin Scala (never produced by detect) is not in repoMapping: no rewrite.
    let mut lines =
        vec!["x".to_string(), "SCALA_TOOLCHAIN_TYPE = \"old\"".to_string(), "SCALA_TOOLCHAIN_TYPE = 2".to_string()];
    transform_scala_toolchain_type(&mut lines, "@scala");
    assert_eq!(lines, ["SCALA_TOOLCHAIN_TYPE = \"@scala//scala:toolchain_type\"", "x"]);
    let mut lines = vec!["SCALA_TOOLCHAIN_TYPE=1".to_string()];
    transform_scala_toolchain_type(&mut lines, "@scala");
    assert_eq!(lines, ["SCALA_TOOLCHAIN_TYPE=1"]);
}

#[test]
fn platforms_transformer_table() {
    // transformers.kt:76-86 (regex ^PLATFORM_\w+ = "(@platforms)//[^"]+"); deploy.kt:76-81
    let cases = [
        ("PLATFORM_LINUX = \"@platforms//os:linux\"", "PLATFORM_LINUX = \"@@platforms//os:linux\""),
        ("PLATFORM_ARM = \"@platforms//cpu:aarch64\"  # x", "PLATFORM_ARM = \"@@platforms//cpu:aarch64\"  # x"),
        ("PLATFORM_A_1 = \"@platforms//x\"", "PLATFORM_A_1 = \"@@platforms//x\""),
        ("PLATFORM_ = \"@platforms//os:linux\"", "PLATFORM_ = \"@platforms//os:linux\""),
        ("PLATFORM_X = \"@platforms//\"", "PLATFORM_X = \"@platforms//\""),
        ("PLATFORM_X = \"@platforms//os", "PLATFORM_X = \"@platforms//os"),
        ("  PLATFORM_X = \"@platforms//os:linux\"", "  PLATFORM_X = \"@platforms//os:linux\""),
        ("OTHER = \"@platforms//os:linux\"", "OTHER = \"@platforms//os:linux\""),
        ("PLATFORM_X = \"@other//os:linux\"", "PLATFORM_X = \"@other//os:linux\""),
        ("PLATFORM_X=\"@platforms//os:linux\"", "PLATFORM_X=\"@platforms//os:linux\""),
    ];
    for (input, want) in cases {
        let mut lines = vec![input.to_string()];
        transform_platforms_repository(&mut lines, "@@platforms");
        assert_eq!(lines, [want], "{input}");
    }
    // HG never maps PLATFORMS: materialised platform_info.bzl keeps @platforms.
    let tree = materialize(&cfg(bazel8(), &[(RuleSet::Cc, canonical("@@rules_cc+"))]));
    assert!(file(&tree, ".bazelbsp/modules/platform_info.bzl").contains("PLATFORM_LINUX = \"@platforms//os:linux\""));
}

// ---------------------------------------------------------------------------------------------------------------------
// Generated configuration files

#[test]
fn generated_aspect_file_matches_ia_config_kt() {
    // config.kt:108-140 + definition.kt:81-84
    let mut config = cfg(bazel8(), &[(RuleSet::Java, canonical("@@rules_java+")), (RuleSet::Python, Binding::Builtin)]);
    let tree = materialize(&config);
    assert_eq!(
        file(&tree, ".bazelbsp/config/aspect.bzl"),
        format!(
            "{HEADER}\n\n# generated by //sdk/lib/config.kt - do not edit\n\n\
             load(\"//.bazelbsp/intellij:aspect.bzl\", \"intellij_configure_aspect\")\n\
             load(\"//.bazelbsp/modules:run_info.bzl\", run_info = \"module\")\n\
             load(\"//.bazelbsp/modules:test_info.bzl\", test_info = \"module\")\n\
             load(\"//.bazelbsp/modules:extra_rules_info.bzl\", extra_rules_info = \"module\")\n\
             load(\"//.bazelbsp/modules:java_info.bzl\", java_info = \"module\")\n\
             load(\"//.bazelbsp/modules:java_toolchain_info.bzl\", java_toolchain_info = \"module\")\n\
             load(\"//.bazelbsp/modules:java_common_info.bzl\", java_common_info = \"module\")\n\
             load(\"//.bazelbsp/modules:jvm_info.bzl\", jvm_info = \"module\")\n\
             load(\"//.bazelbsp/modules:py_info.bzl\", py_info = \"module\")\n\
             load(\"//.bazelbsp/modules:python_info.bzl\", python_info = \"module\")\n\n\
             intellij_aspect = intellij_configure_aspect(\n    \
             modules = [run_info, test_info, extra_rules_info, java_info, java_toolchain_info, java_common_info, \
             jvm_info, py_info, python_info],\n    \
             container = \"//.bazelbsp/config:module_container\",\n)\n"
        )
    );
    // attr_aspects and drop_no_ide, in IA's attribute order.
    config.attr_aspects = Some(vec!["deps".to_string(), "exports".to_string(), "a\"b".to_string()]);
    config.drop_no_ide = true;
    let tree = materialize(&config);
    assert!(file(&tree, ".bazelbsp/config/aspect.bzl").ends_with(
        "    container = \"//.bazelbsp/config:module_container\",\n    \
         attr_aspects = [\"deps\", \"exports\", \"a\\\"b\"],\n    drop_no_ide = True,\n)\n"
    ));
    config.attr_aspects = Some(Vec::new());
    assert!(file(&materialize(&config), ".bazelbsp/config/aspect.bzl").contains("\n    attr_aspects = [],\n"));
    // The C++ debug aspect: only modules without rule sets or with CC (no PLATFORMS).
    let cc = materialize(&cfg(bazel8(), &[(RuleSet::Cc, canonical("@@rules_cc+"))]));
    assert_eq!(
        file(&cc, ".bazelbsp/config/cc_debug_aspect.bzl"),
        format!(
            "{HEADER}\n\n# generated by //sdk/lib/config.kt - do not edit\n\n\
             load(\"//.bazelbsp/intellij:aspect.bzl\", \"intellij_configure_aspect\")\n\
             load(\"//.bazelbsp/modules:cc_debug_info.bzl\", cc_debug_info = \"module\")\n\n\
             intellij_cc_debug_aspect = intellij_configure_aspect(\n    modules = [cc_debug_info],\n    \
             container = \"//.bazelbsp/config:module_container\",\n)\n"
        )
    );
    // No rule set at all: only the always-on modules; the debug aspect has an empty module list.
    let none = materialize(&cfg(bazel8(), &[]));
    assert!(file(&none, ".bazelbsp/config/aspect.bzl").contains("modules = [run_info, test_info, extra_rules_info],"));
    assert!(file(&none, ".bazelbsp/config/cc_debug_aspect.bzl").contains(
        "\"intellij_configure_aspect\")\n\n\nintellij_cc_debug_aspect = intellij_configure_aspect(\n    modules = [],"
    ));
}

#[test]
fn modules_follow_the_rule_sets() {
    let aspect_of = |bindings: &[(RuleSet, Binding)]| -> String {
        file(&materialize(&cfg(bazel8(), bindings)), ".bazelbsp/config/aspect.bzl").to_string()
    };
    let modules_line = |text: &str| text.lines().find(|l| l.starts_with("    modules = ")).unwrap().to_string();
    assert_eq!(
        modules_line(&aspect_of(&[(RuleSet::Kotlin, apparent("@rules_kotlin"))])),
        "    modules = [run_info, test_info, extra_rules_info, java_common_info, jvm_info, kotlin_info],"
    );
    assert_eq!(
        modules_line(&aspect_of(&[(RuleSet::LegacyRulesProto, canonical("@@rules_proto+"))])),
        "    modules = [run_info, test_info, extra_rules_info, proto_info, rules_proto_info],"
    );
    assert_eq!(
        modules_line(&aspect_of(&[(RuleSet::Proto, canonical("@@protobuf+")), (RuleSet::ForeignCc, Binding::Builtin)])),
        "    modules = [run_info, test_info, extra_rules_info, foreign_cc_info, protobuf_info, proto_info],"
    );
    // Every module: all rule sets.
    let all: Vec<(RuleSet, Binding)> = RuleSet::ALL.iter().map(|r| (*r, Binding::Builtin)).collect();
    let line = modules_line(&aspect_of(&all));
    let expected: Vec<&str> = IDE_ASPECT.modules.iter().map(|m| m.file).collect();
    assert_eq!(line, format!("    modules = [{}],", expected.join(", ")));
}

#[test]
fn config_files_match_ia_config_kt() {
    let mut config = cfg(BazelVersion::parse("9.0.0rc2").unwrap(), &[]);
    config.os = "Windows 11".to_string();
    let tree = materialize(&config);
    // config.kt:94-101: version without pre-release suffix (HG toVersionString), os lower-cased.
    assert_eq!(
        file(&tree, ".bazelbsp/config/config.bzl"),
        format!(
            "{HEADER}\n\n# generated by //sdk/lib/config.kt - do not edit\n\nconfig = struct(\n  \
             bazel_version = \"9.0.0\",\n  os = \"windows 11\",\n)\n"
        )
    );
    // config.kt:79-92 (trimIndent: no surrounding newlines).
    assert_eq!(
        file(&tree, ".bazelbsp/config/BUILD"),
        format!(
            "{HEADER}\n# generated by //sdk/lib/config.kt - do not edit\n\n\
             load(\"//.bazelbsp/modules:module.bzl\", \"intellij_module\")\n\n\
             intellij_module.container(\n    name = \"module_container\",\n    \
             visibility = [\"//visibility:public\"],\n)"
        )
    );
    // aspect_lib.bzl: one generated BUILD per archive package, through transformFile.
    for pkg in ARCHIVE_PACKAGES {
        assert_eq!(file(&tree, &format!(".bazelbsp/{pkg}/BUILD")), format!("{HEADER}\n\n# generated BUILD file"));
    }
}

#[test]
fn java_os_names() {
    assert_eq!(java_os_name("macos"), "mac os x");
    assert_eq!(java_os_name("linux"), "linux");
    assert_eq!(java_os_name("windows"), "windows");
    assert_eq!(java_os_name("FreeBSD"), "freebsd");
}

#[test]
fn aspect_label_and_directories() {
    let mut config = cfg(bazel8(), &[]);
    assert_eq!(aspect_label(&config), "//.bazelbsp/config:aspect.bzl%intellij_aspect");
    config.package_prefix = "sub/".to_string();
    assert_eq!(aspect_label(&config), "//sub/.bazelbsp/config:aspect.bzl%intellij_aspect");
    config.package_prefix = "a/b".to_string();
    assert_eq!(aspect_label(&config), "//a/b/.bazelbsp/config:aspect.bzl%intellij_aspect");
    config.package_prefix = "a\\b\\".to_string();
    config.dir = ".bazelbsp/".to_string();
    assert_eq!(aspect_label(&config), "//a/b/.bazelbsp/config:aspect.bzl%intellij_aspect");
    config.dir = String::new();
    config.package_prefix = String::new();
    assert_eq!(aspect_label(&config), "//.bazelbsp/config:aspect.bzl%intellij_aspect");
    // Files are written below `dir` (project-relative); loads use `<package_prefix><dir>`.
    config.dir = ".bazelbsp".to_string();
    config.package_prefix = "sub/".to_string();
    let tree = materialize(&config);
    assert!(tree.iter().all(|(p, _)| p.starts_with(".bazelbsp/")));
    assert!(file(&tree, ".bazelbsp/modules/java_info.bzl").contains("load(\"//sub/.bazelbsp/common:common.bzl\""));
    assert!(
        file(&tree, ".bazelbsp/config/aspect.bzl").contains("container = \"//sub/.bazelbsp/config:module_container\"")
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Whole trees

/// Invariants of a materialised tree: header, file set, sorted, load hygiene.
fn check_tree(config: &AspectConfig, tree: &[(String, String)]) {
    let plan = Plan::new(config);
    let mut expected: Vec<String> = sources().iter().map(|s| format!(".bazelbsp/{}", s.rel_path)).collect();
    expected.extend(ARCHIVE_PACKAGES.iter().map(|p| format!(".bazelbsp/{p}/BUILD")));
    expected.extend(
        ["config/BUILD", "config/aspect.bzl", "config/cc_debug_aspect.bzl", "config/config.bzl"]
            .iter()
            .map(|f| format!(".bazelbsp/{f}")),
    );
    expected.sort();
    let paths: Vec<String> = tree.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(paths, expected);
    for (path, content) in tree {
        assert!(content.starts_with(&format!("{HEADER}\n")), "{path}: header");
        for line in content.lines() {
            let Some(Ok(load)) = parse_load(line) else { continue };
            match &load.repo {
                Repo::Relative => {}
                Repo::Absolute => assert!(load.path.starts_with(&format!("{}/", plan.prefix)), "{path}: {line}"),
                Repo::External(name) => {
                    assert!(!plan.is_builtin_load(&load), "{path}: builtin load left: {line}");
                    let allowed = name == "@bazel_tools"
                        || plan.mapping.values().any(|v| v == name)
                        || RuleSet::ALL
                            .iter()
                            .any(|r| r.default_repo() == name && !plan.mapping.contains_key(name.as_str()));
                    assert!(allowed, "{path}: unexpected repository in {line}");
                }
            }
        }
    }
}

/// Golden rendering: generated files in full; copied files as their transformed head followed by a marker when the
/// rest is exactly the vendored file's non-load lines.
fn render_golden(title: &str, config: &AspectConfig, tree: &[(String, String)]) -> String {
    let mut out = format!(
        "# materialize() golden: {title}\n# aspect_label: {}\n# bindings: {:?}\n",
        aspect_label(config),
        config.bindings
    );
    for (path, content) in tree {
        out.push_str(&format!("==== {path}\n"));
        let rel = path.strip_prefix(".bazelbsp/").unwrap();
        let source = sources().iter().find(|s| s.rel_path == rel);
        let body = source.map(|s| {
            s.contents.lines().filter(|l| !matches!(parse_load(l), Some(Ok(_)))).collect::<Vec<_>>().join("\n")
        });
        match body {
            Some(body) if !body.is_empty() && content.ends_with(&body) => {
                let head = content.strip_suffix(&body).unwrap();
                out.push_str(head);
                out.push_str(&format!(
                    "[... {} lines verbatim: the non-load lines of third_party/intellij-aspect/{rel}]\n",
                    body.lines().count()
                ));
            }
            _ => {
                out.push_str(content);
                out.push('\n');
            }
        }
    }
    out
}

fn golden_case(name: &str, title: &str, config: &AspectConfig) -> Vec<(String, String)> {
    let tree = materialize(config);
    check_tree(config, &tree);
    assert_eq!(tree, materialize(config), "deterministic");
    gd_core::golden::assert_golden(
        &format!("tests/data/aspect-golden/{name}.txt"),
        &render_golden(title, config, &tree),
    );
    tree
}

/// Bindings of `rulesets::detect` for a bzlmod Bazel 8.2 workspace with rules_java, rules_python, rules_go and an old
/// protobuf (21.7: identified by URL, below the minimal version 27, not bundled on Bazel 8 → dropped).
fn bzlmod_bazel8_detected() -> BTreeMap<RuleSet, Binding> {
    use gd_bazel_cli::mod_out::{ModuleDep, ShowRepo};
    let dep = |n: &str, v: &str| ModuleDep {
        name: n.to_string(),
        apparent_name: Some(n.to_string()),
        version: v.to_string(),
    };
    let mut mapping = gd_label::RepoMapping::main_only("/ws");
    mapping.mode = gd_label::RepoMode::Bzlmod;
    for (a, c) in [
        ("rules_java", "rules_java+"),
        ("rules_python", "rules_python+"),
        ("rules_go", "rules_go+"),
        ("protobuf", "protobuf+"),
    ] {
        mapping.apparent_to_canonical.insert(a.to_string(), c.to_string());
    }
    let http = |c: &str, url: &str, strip: Option<&str>| ShowRepo::Http {
        canonical: c.to_string(),
        urls: vec![url.to_string()],
        strip_prefix: strip.map(str::to_string),
    };
    let show = [
        http(
            "rules_java+",
            "https://github.com/bazelbuild/rules_java/releases/download/8.11.0/rules_java-8.11.0.tar.gz",
            None,
        ),
        http(
            "rules_python+",
            "https://github.com/bazel-contrib/rules_python/releases/download/1.4.1/rules_python-1.4.1.tar.gz",
            Some("rules_python-1.4.1"),
        ),
        http(
            "rules_go+",
            "https://github.com/bazel-contrib/rules_go/releases/download/v0.54.1/rules_go-v0.54.1.zip",
            None,
        ),
        http(
            "protobuf+",
            "https://github.com/protocolbuffers/protobuf/releases/download/v21.7/protobuf-all-21.7.zip",
            Some("protobuf-21.7"),
        ),
    ];
    let detected = crate::rulesets::detect(
        &mapping,
        &[],
        Some(&bazel8()),
        &gd_bazel_cli::StarlarkSemantics::default(),
        &[
            dep("rules_java", "8.11.0"),
            dep("rules_python", "1.4.1"),
            dep("rules_go", "0.54.1"),
            dep("protobuf", "21.7"),
        ],
        &show,
    );
    detected.bindings
}

#[test]
fn golden_bzlmod_bazel8_java_python_go() {
    let bindings = bzlmod_bazel8_detected();
    assert_eq!(
        bindings,
        BTreeMap::from([
            (RuleSet::Java, canonical("@@rules_java+")),
            (RuleSet::Python, canonical("@@rules_python+")),
            (RuleSet::Go, canonical("@@rules_go+")),
        ])
    );
    let config = AspectConfig { bindings, ..cfg(bazel8(), &[]) };
    let tree = golden_case(
        "bzlmod-bazel8-java-python-go",
        "bzlmod, Bazel 8.2.0, rules_java+rules_python+rules_go (protobuf 21.7 dropped)",
        &config,
    );
    let aspect = file(&tree, ".bazelbsp/config/aspect.bzl");
    assert!(!aspect.contains("protobuf_info") && !aspect.contains("proto_info"), "PROTO dropped: {aspect}");
    assert!(file(&tree, ".bazelbsp/modules/java_info.bzl").starts_with(&format!(
        "{HEADER}\nload(\"@@rules_java+//java:defs.bzl\", \"JavaInfo\")\n\
         load(\"@@rules_java+//java/common:java_plugin_info.bzl\", \"JavaPluginInfo\")\n"
    )));
}

#[test]
fn golden_workspace_bazel75_builtin_java() {
    use gd_bazel_cli::mod_out::ShowRepo;
    // WORKSPACE, Bazel 7.5: rules_python and an old com_google_protobuf declared in WORKSPACE; show_repo is not
    // consulted in WORKSPACE mode. Java/Python-less names fall back to the bundled rules (Bazel < 8).
    let mut mapping = gd_label::RepoMapping::main_only("/ws");
    mapping.mode = gd_label::RepoMode::Workspace;
    let names = vec!["rules_python".to_string(), "com_google_protobuf".to_string(), "bazel_skylib".to_string()];
    let ignored = [ShowRepo::Http {
        canonical: "com_google_protobuf".to_string(),
        urls: vec![
            "https://github.com/protocolbuffers/protobuf/releases/download/v21.7/protobuf-all-21.7.zip".to_string(),
        ],
        strip_prefix: Some("protobuf-21.7".to_string()),
    }];
    let v = BazelVersion::new(7, 5, 0);
    let detected = crate::rulesets::detect(
        &mapping,
        &[],
        Some(&v),
        &gd_bazel_cli::StarlarkSemantics::default(),
        &crate::rulesets::workspace_deps(&names),
        &ignored,
    );
    assert_eq!(
        detected.bindings,
        BTreeMap::from([
            (RuleSet::Java, Binding::Builtin),
            (RuleSet::Python, apparent("@rules_python")),
            (RuleSet::Proto, Binding::Builtin),
            (RuleSet::Cc, Binding::Builtin),
        ])
    );
    let config = AspectConfig { bindings: detected.bindings, os: "linux".to_string(), ..cfg(v, &[]) };
    let tree = golden_case(
        "workspace-bazel75-builtin-java",
        "WORKSPACE, Bazel 7.5.0, builtin Java/Proto/CC, @rules_python",
        &config,
    );
    let all: String = tree.iter().map(|(_, c)| c.as_str()).collect();
    assert!(!all.contains("@protobuf//bazel"), "builtin PROTO: no @protobuf//bazel load");
    assert!(!all.contains("load(\"@rules_java"), "builtin JAVA: no rules_java load");
    assert!(!all.contains("load(\"@rules_cc"), "builtin CC: no rules_cc load");
    assert!(
        file(&tree, ".bazelbsp/modules/python_info.bzl")
            .contains("load(\"@rules_python//python/private:toolchain_types.bzl\"")
    );
    assert!(
        file(&tree, ".bazelbsp/modules/protobuf_info.bzl").starts_with(&format!(
            "{HEADER}\nload(\"//.bazelbsp/common:artifact_location.bzl\", \"artifact_location\")"
        ))
    );
    let aspect = file(&tree, ".bazelbsp/config/aspect.bzl");
    assert!(aspect.contains("protobuf_info, proto_info]"), "{aspect}");
}

#[test]
fn golden_project_below_workspace_root() {
    let mut config = cfg(
        BazelVersion::new(9, 0, 0),
        &[
            (RuleSet::Java, canonical("@@rules_java+")),
            (RuleSet::Kotlin, canonical("@@rules_kotlin+")),
            (RuleSet::Scala, apparent("@io_bazel_rules_scala")),
            (RuleSet::Cc, canonical("@@rules_cc+")),
        ],
    );
    config.package_prefix = "sub/".to_string();
    config.os = "linux".to_string();
    config.attr_aspects = Some(vec!["deps".to_string(), "runtime_deps".to_string(), "exports".to_string()]);
    config.drop_no_ide = true;
    let tree = golden_case(
        "project-below-workspace-root",
        "project root = <workspace>/sub, Bazel 9.0.0, java+kotlin+scala+cc, aspects_attrs, drop_no_ide",
        &config,
    );
    assert!(
        file(&tree, ".bazelbsp/modules/scala_info.bzl")
            .contains("\nSCALA_TOOLCHAIN_TYPE = \"@io_bazel_rules_scala//scala:toolchain_type\"\n")
    );
    assert!(
        file(&tree, ".bazelbsp/modules/java_info.bzl")
            .contains("load(\"//sub/.bazelbsp/common:artifact_location.bzl\"")
    );
}
