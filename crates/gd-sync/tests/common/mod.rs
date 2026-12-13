//! Synthetic aspect output for the memory and timing acceptance tests (DESIGN.md §2.4.10: "a synthetic 50 000-target
//! info set"). Each info is generated as JSON text in the shape of the recorded Bazel 8.2.0 infos and handed to
//! `parse_json` one at a time, as the engine does in S8.

#![allow(dead_code, clippy::expect_used)]

use gd_sync::paths::PathResolver;

/// Number of targets of the acceptance set.
pub const TARGETS: usize = 50_000;

const BIN: &str = "bazel-out/darwin_arm64-fastbuild/bin";

/// The javac options of the recorded `java_library` (rules_java 8 defaults).
const JAVAC_OPTS: &str = r#"["-source","11","-target","11","-XDskipDuplicateBridges=true","-XDcompilePolicy=simple","--should-stop=ifError=FLOW","-g","-parameters","-Xep:ReturnValueIgnored:OFF","-Xep:IgnoredPureGetter:OFF","-Xep:EmptyTopLevelDeclaration:OFF","-Xep:LenientFormatStringValidation:OFF","-Xep:ReturnMissingNullable:OFF","-Xep:UseCorrectAssertInTests:OFF"]"#;

pub fn resolver() -> PathResolver {
    PathResolver {
        workspace_root: "/Users/dev/src/monorepo".into(),
        exec_root: "/private/var/tmp/_bazel_dev/0123456789abcdef0123456789abcdef/execroot/_main".into(),
        output_base: "/private/var/tmp/_bazel_dev/0123456789abcdef0123456789abcdef".into(),
        local_repos: Default::default(),
    }
}

pub fn package(i: usize) -> String {
    format!("services/team{:03}/module{:02}", i / 400, (i / 20) % 20)
}

pub fn label(i: usize) -> String {
    let kind = i % 10;
    let suffix = match kind {
        0..=3 => "lib",
        4 => "test",
        5 => "bin",
        6 => "py_lib",
        7 => "py_test",
        8 => "go_lib",
        _ => "gen",
    };
    format!("//{}:{suffix}{}", package(i), i % 20)
}

fn al(root: &str, rel: &str, source: bool) -> String {
    format!(r#"{{"is_external":false,"is_source":{source},"relative_path":"{rel}","root_path":"{root}"}}"#)
}

/// The info of target `i` of `n` (JSON text, ~1–3 KiB).
pub fn info_json(i: usize, n: usize) -> String {
    let pkg = package(i);
    let lbl = label(i);
    let name = lbl.rsplit_once(':').map_or("x", |(_, n)| n);
    let kind_no = i % 10;
    let kind = match kind_no {
        0..=3 => "java_library",
        4 => "java_test",
        5 => "java_binary",
        6 => "py_library",
        7 => "py_test",
        8 => "go_library",
        _ => "genrule",
    };
    let mut deps = Vec::new();
    for k in 1..=4 {
        // mostly backwards edges (a DAG), some into other teams
        let j = (i + n - (k * 7 + i % 13)) % n;
        deps.push(format!(r#"{{"target":{{"aspect_ids":[],"configuration":"00000f1","label":"{}"}}}}"#, label(j)));
    }
    deps.push(format!(
        r#"{{"dependency_type":1,"target":{{"configuration":"00000f1","label":"{}"}}}}"#,
        label((i + 3) % n)
    ));
    deps.push(
        r#"{"dependency_type":2,"target":{"configuration":"00000f1","label":"@@rules_java+//toolchains:current_java_toolchain"}}"#
            .to_string(),
    );
    if i.is_multiple_of(5) {
        deps.push(r#"{"target":{"configuration":"00000f1","label":"@@rules_jvm_external++maven+maven//:com_google_guava_guava"}}"#.to_string());
    }
    let ext = match kind_no {
        0..=5 => "java",
        6 | 7 => "py",
        8 => "go",
        _ => "txt",
    };
    let srcs: Vec<String> = (0..3).map(|k| al("", &format!("{pkg}/src/{name}_{k}.{ext}"), true)).collect();
    let mut lang = String::new();
    match kind_no {
        0..=5 => {
            let jar = |s: &str| al(BIN, &format!("{pkg}/lib{name}{s}.jar"), false);
            lang = format!(
                r#","java_common":{{"generated_jars":[],"jars":[{{"binary_jars":[{}],"interface_jars":[{}],"source_jars":[{}]}}],"javac_opts":{JAVAC_OPTS},"jdeps":[{}],"jvm_target":true}},"java_provider":{{"full_compile_jars":[{}],"has_api_generating_plugins":false}},"jvm_target_info":{{"args":[],"jvm_flags":[],"main_class":"{}","resources":[],"test_class":"{}"}}"#,
                jar(""),
                jar("-hjar"),
                jar("-src"),
                al(BIN, &format!("{pkg}/lib{name}.jdeps.intellij-generated-1"), false),
                jar("-hjar"),
                if kind_no == 5 { format!("com.example.team{}.Main", i / 400) } else { String::new() },
                if kind_no == 4 { format!("com.example.team{}.Test{i}", i / 400) } else { String::new() },
            );
        }
        6 | 7 => {
            lang = r#","py_ide_info":{"args":[],"imports":["."],"python_version":2,"srcs_version":3},"python_target_info":{"generated_sources":[],"imports":["."],"interpreter":{"is_external":true,"is_source":true,"relative_path":"bin/python3","root_path":"external/rules_python++python+python_3_12_aarch64-apple-darwin"},"version":"PY3"}"#.to_string();
        }
        8 => {
            lang = format!(
                r#","go_target_info":{{"import_path":"example.com/{pkg}","sdk_home_path":{{"is_external":true,"is_source":true,"relative_path":"bin/go","root_path":"external/rules_go++go_sdk+main___download_0"}},"sources":[{}]}}"#,
                srcs.join(",")
            );
        }
        _ => {}
    }
    let exec = if matches!(kind_no, 4 | 5 | 7) {
        format!(r#","executable_info":{{"executable_file":{}}}"#, al(BIN, &format!("{pkg}/{name}"), false))
    } else {
        String::new()
    };
    let test = if matches!(kind_no, 4 | 7) { r#","test_info":{"size":"medium"}"# } else { "" };
    format!(
        r#"{{"build_file_artifact_location":{},"deps":[{}],"env":{{}},"env_inherit":[],"features":[],"generator_name":"{name}","key":{{"aspect_ids":[],"configuration":"00000f1","label":"{lbl}"}},"kind":"{kind}","srcs":[{}],"tags":[{}],"testonly":{},"workspace_name":"_main"{lang}{exec}{test}}}"#,
        al("", &format!("{pkg}/BUILD"), true),
        deps.join(","),
        srcs.join(","),
        if i.is_multiple_of(7) { r#""manual""# } else { "" },
        kind_no == 4 || kind_no == 7,
    )
}

/// The BEP roots: every main-repository target (the project view covers the whole workspace).
pub fn roots(n: usize) -> Vec<String> {
    (0..n).map(label).collect()
}

/// `n` reduced summaries (labels are unique for `n` ≤ 50 000 — 125 teams × 20 modules × 20 names).
pub fn summaries(n: usize) -> Vec<gd_sync::reduce::InfoSummary> {
    let r = resolver();
    (0..n)
        .map(|i| {
            let text = info_json(i, n);
            let info = gd_sync::info::parse_json(&text).expect("synthetic info parses");
            gd_sync::reduce::reduce(&info, &r)
        })
        .collect()
}

pub fn snapshot(
    summaries: Vec<gd_sync::reduce::InfoSummary>,
    roots: Vec<String>,
    model: gd_sync::model::ProjectModel,
) -> gd_sync::snapshot::SyncSnapshot {
    let r = resolver();
    gd_sync::snapshot::SyncSnapshot {
        version: gd_sync::snapshot::SNAPSHOT_VERSION,
        created_ms: 1_765_000_000_000,
        bazel: gd_bazel_cli::BazelInfo {
            workspace: r.workspace_root.clone(),
            execution_root: r.exec_root.clone(),
            output_base: r.output_base.clone(),
            ..Default::default()
        },
        repo_mapping: gd_label::RepoMapping::main_only(&r.workspace_root),
        rule_sets: vec![gd_sync::aspect::RuleSet::Java, gd_sync::aspect::RuleSet::Python, gd_sync::aspect::RuleSet::Go],
        scope: gd_sync::scope::SyncScope::Full { build: false },
        outcome: gd_sync::snapshot::Outcome::Complete,
        model,
        summaries,
        roots,
        config: None,
    }
}
