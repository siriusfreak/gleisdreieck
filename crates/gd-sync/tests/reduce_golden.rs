//! `reduce` goldens per language over real aspect output (WP8b acceptance: "reduce keeps exactly the fields consumers
//! need"). Inputs: `tests/data/infos/bazel-8.2.0/` (curated copy of the WP12a recording, see its README); outputs:
//! `tests/data/reduce-golden/<lang>.json`. `UPDATE_GOLDEN=1` rewrites them.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_sync::info::parse_json;
use gd_sync::paths::PathResolver;
use gd_sync::reduce::{InfoSummary, reduce};

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/infos/bazel-8.2.0");

fn resolver() -> PathResolver {
    PathResolver {
        workspace_root: "/ws".into(),
        exec_root: "/ob/execroot/_main".into(),
        output_base: "/ob".into(),
        local_repos: Default::default(),
    }
}

fn reduce_files(files: &[&str]) -> Vec<InfoSummary> {
    files
        .iter()
        .map(|f| {
            let text = std::fs::read_to_string(format!("{DATA}/{f}")).unwrap();
            reduce(&parse_json(&text).unwrap(), &resolver())
        })
        .collect()
}

fn golden(lang: &str, files: &[&str]) -> Vec<InfoSummary> {
    let s = reduce_files(files);
    let text = serde_json::to_string_pretty(&s).unwrap() + "\n";
    gd_core::golden::assert_golden(&format!("tests/data/reduce-golden/{lang}.json"), &text);
    s
}

fn get<'a>(s: &'a [InfoSummary], label: &str) -> &'a InfoSummary {
    s.iter().find(|x| x.label == label).unwrap_or_else(|| panic!("{label} missing"))
}

#[test]
fn java() {
    let s = golden(
        "java",
        &[
            "ws-multilang/961545204.library.json",
            "ws-multilang/1210426692.binary.json",
            "ws-multilang/1467111687.test.json",
            "ws-multilang/714143097.com_google_guava_guava.json",
            "ws-multilang/1622870085.junit_junit.json",
            "ws-multilang/1037329685.current_java_toolchain.json",
            "ws-multilang/1460686252.current_java_toolchain.json",
        ],
    );
    let test = get(&s, "//java:test");
    assert!(test.is_test() && test.executable);
    assert_eq!(test.jvm.as_ref().unwrap().test_class.as_deref(), Some("com.example.multilang.LibTest"));
    let bin = get(&s, "//java:binary");
    assert_eq!(bin.jvm.as_ref().unwrap().main_class.as_deref(), Some("com.example.multilang.Bin"));
    let guava = get(&s, "@@rules_jvm_external++maven+maven//:com_google_guava_guava");
    assert!(guava.external);
    let jar = &guava.jvm.as_ref().unwrap().jars[0];
    assert!(jar.class_jar.as_deref().unwrap().ends_with("processed_guava-32.0.1-jre.jar"));
    assert!(jar.source_jar.as_deref().unwrap().ends_with("-sources.jar"), "{jar:?}");
    let tc = get(&s, "@@rules_java+//toolchains:current_java_toolchain");
    assert_eq!(
        tc.jvm.as_ref().unwrap().jdk_home.as_deref(),
        Some("/ob/external/rules_java++toolchains+remotejdk21_macos_aarch64")
    );
}

#[test]
fn kotlin() {
    let s = golden(
        "kotlin",
        &[
            "ws-multilang/336099570.library.json",
            "ws-multilang/399914923.binary.json",
            "ws-multilang/1945366511.test.json",
            "ws-multilang/117555951.kotlin-stdlib.json",
        ],
    );
    assert!(s.iter().filter(|x| x.label.starts_with("//")).all(|x| x.jvm.as_ref().unwrap().kotlin));
    assert_eq!(
        get(&s, "//kotlin:binary").jvm.as_ref().unwrap().main_class.as_deref(),
        Some("com.example.kotlin.BinKt")
    );
}

#[test]
fn python() {
    let s = golden(
        "python",
        &[
            "ws-multilang/1144950366.binary.json",
            "ws-multilang/121974267.test.json",
            "ws-multilang/130456589.library.json",
            "ws-multilang/926817771.main.json",
            "ws-multilang/1015064034.my_lib2.json",
            "ws-multilang/568401043.generated_files_lib.json",
            "ws-multilang/1726472504.generated_directory_lib.json",
            "ws-multilang/1305872125.pkg.json",
        ],
    );
    let py = |l: &str| get(&s, l).python.clone().unwrap();
    assert_eq!(py("//python:binary").main_file.as_deref(), Some("python/bin.py"));
    assert_eq!(py("//python:test").main_file.as_deref(), Some("python/test.py"));
    assert_eq!(py("//python/main:main").main_file.as_deref(), Some("python/main/main.py"));
    assert_eq!(py("//python:library").main_file, None);
    assert_eq!(py("//python/libs/my_lib2:my_lib2").imports, vec!["../"]);
    assert_eq!(py("//python/generated:generated_files_lib").generated_sources.len(), 3);
    assert!(py("//python:binary").interpreter.as_deref().unwrap().ends_with("/bin/python3"));
    assert!(get(&s, "@@rules_python++pip+pip_312_iniconfig//:pkg").external);
}

#[test]
fn go() {
    let s = golden(
        "go",
        &[
            "ws-multilang/1044750117.library.json",
            "ws-multilang/1472182100.binary.json",
            "ws-multilang/1302047943.test.json",
        ],
    );
    let go = |l: &str| get(&s, l).go.clone().unwrap();
    assert_eq!(go("//go:library").importpath.as_deref(), Some("example.com/multilang/go/lib"));
    assert_eq!(go("//go:test").importpath, None);
    assert_eq!(go("//go:test").embed, vec!["//go:library"]);
    assert_eq!(go("//go:library").goroot.as_deref(), Some("/ob/external/rules_go++go_sdk+main___download_0"));
}

#[test]
fn cc() {
    let s = golden("cc", &["ws-multilang/1231183999.library.json", "ws-multilang/1406821851.binary.json"]);
    assert!(s.iter().all(|x| x.jvm.is_none() && x.python.is_none() && x.go.is_none()));
    assert!(get(&s, "//cpp:binary").is_runnable());
}

#[test]
fn generic() {
    let s = golden(
        "generic",
        &[
            "ws-minimal/612038030.upper.json",
            "ws-minimal/1586866677.words.json",
            "ws-minimal/1872231567.stamp.json",
            "ws-minimal/75280208.stamp.json",
            "ws-minimal/1464792058.pass_test.json",
            "ws-minimal/2088557871.hello.json",
        ],
    );
    let upper = get(&s, "//lib:upper");
    assert_eq!(upper.deps.len(), 1);
    assert_eq!(upper.deps[0].kind, gd_sync::reduce::DepKind::Other);
    assert!(get(&s, "//tests:pass_test").is_test());
    assert!(get(&s, "//tools:hello").is_runnable());
}
