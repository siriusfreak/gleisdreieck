//! WP8c against the WP12a recordings: the S8b model step (`package_reads_needed` → reads → `build`) on the real
//! aspect output of `fixtures/ws-multilang` for every recorded Bazel version, with package declarations read from the
//! fixture workspace. Skipped (with a note) when the recording is absent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_sync::graph::{Roots, TargetGraph};
use gd_sync::model::{self, ModelInputs, SourceRoot};
use gd_sync::paths::PathResolver;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn resolver() -> PathResolver {
    PathResolver {
        workspace_root: "/ws".into(),
        exec_root: "/ob/execroot/_main".into(),
        output_base: "/ob".into(),
        local_repos: Default::default(),
    }
}

fn graph_of(dir: &Path) -> Option<TargetGraph> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("infos"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let bep = std::fs::read_to_string(dir.join("bep-sync.json")).ok()?;
    let mut bep_model = gd_bep::BepModel::new();
    for e in gd_bep::BepReader::new().feed_full_text(&bep) {
        bep_model.apply(&e);
    }
    let summaries = files
        .iter()
        .map(|f| {
            let info = gd_sync::info::parse_json(&std::fs::read_to_string(f).unwrap()).unwrap();
            gd_sync::reduce::reduce(&info, &resolver())
        })
        .collect();
    Some(TargetGraph::new(summaries, Roots::Bep(bep_model.root_labels())))
}

#[test]
fn model_of_recorded_ws_multilang() {
    let root = repo().join("fixtures/recorded");
    if !root.is_dir() {
        eprintln!("note: {} absent, recorded model test skipped", root.display());
        return;
    }
    let ws = repo().join("fixtures/ws-multilang");
    let mut ran = 0;
    for ver in ["bazel-7.5.0", "bazel-8.2.0", "bazel-9.3.3"] {
        let Some(graph) = graph_of(&root.join(ver).join("ws-multilang")) else { continue };
        let imported = graph.imported(-1);
        let r = resolver();
        let view = gd_projectview::ProjectView::default();
        let inputs = ModelInputs { graph: &graph, imported: &imported, resolver: &r, view: &view };

        // S8b: read the files the model asks for (here from the fixture workspace).
        let reads = model::package_reads_needed(&inputs);
        assert!(reads.iter().all(|f| f.starts_with("kotlin/") || f.starts_with("broken/")), "{ver}: {reads:?}");
        let packages: BTreeMap<String, String> = reads
            .iter()
            .filter_map(|f| {
                let text = std::fs::read_to_string(ws.join(f)).ok()?;
                Some((f.clone(), model::parse_package(&text, f.ends_with(".scala")).unwrap_or_default()))
            })
            .collect();
        let m = model::build(&inputs, &packages);

        let j = m.java.as_ref().unwrap_or_else(|| panic!("{ver}: no JVM model"));
        let java = j.source_roots.iter().find(|r| r.path == "java");
        assert_eq!(
            java,
            Some(&SourceRoot { path: "java".into(), test: false, excluding: Vec::new(), generated: false }),
            "{ver}"
        );
        assert!(j.source_roots.iter().any(|r| r.path == "kotlin" && !r.test), "{ver}: {:?}", j.source_roots);
        let guava = j.libraries.iter().find(|l| l.name.ends_with("//:com_google_guava_guava")).unwrap();
        // the downloaded Maven jar (exists after the repository fetch), not the header jar of a build
        assert!(guava.class_jar.starts_with("/ob/external/rules_jvm_external"), "{ver}: {guava:?}");
        assert!(guava.class_jar.ends_with("/guava-32.0.1-jre.jar"), "{ver}: {guava:?}");
        assert!(guava.source_jar.as_deref().is_some_and(|s| s.ends_with("-sources.jar")), "{ver}: {guava:?}");
        assert!(j.libraries.iter().any(|l| l.name.ends_with("//:junit_junit")), "{ver}");
        // Kotlin classes reach jdtls as jars; the module's own jar and the stdlib are on the classpath.
        assert!(j.kotlin_present);
        assert!(j.libraries.iter().any(|l| l.name == "//kotlin:library"), "{ver}");
        assert!(j.libraries.iter().any(|l| l.name == model::KOTLIN_STDLIB_LIBRARY_NAME), "{ver}");
        // no workspace module is a library; test targets' jars are not either
        assert!(!j.libraries.iter().any(|l| l.name == "//java:library"), "{ver}");
        assert!(!j.libraries.iter().any(|l| l.name == "//kotlin:test"), "{ver}");
        // kotlin-lsp modules: one per source directory (`java/`, `kotlin/`), with the Kotlin compiler settings
        let names: Vec<&str> = j.modules.iter().map(|m| m.name.as_str()).collect();
        assert!(names.contains(&"java") && names.contains(&"kotlin"), "{ver}: {names:?}");
        let kt = j.modules.iter().find(|m| m.name == "kotlin").unwrap();
        assert_eq!(kt.roots, vec!["kotlin".to_string()], "{ver}");
        assert_eq!(kt.libraries.first().map(String::as_str), Some(model::KOTLIN_STDLIB_LIBRARY_NAME), "{ver}");
        assert!(kt.libraries.iter().any(|l| l.ends_with("//:junit_junit")), "{ver}: {kt:?}");
        let opts = kt.kotlin.as_ref().unwrap();
        assert_eq!(opts.language_version.as_deref(), Some("2.1"), "{ver}");
        assert!(opts.jvm_target.is_some(), "{ver}: {opts:?}");
        assert!(j.java_level.is_some(), "{ver}");
        assert!(j.jdk_home.as_deref().is_some_and(|h| h.starts_with("/ob/external/")), "{ver}: {:?}", j.jdk_home);

        let py = m.python.as_ref().unwrap();
        assert!(py.extra_paths.iter().any(|p| p.ends_with("pip_312_packaging/site-packages")), "{ver}: {py:?}");
        assert!(py.extra_paths.contains(&"bazel-bin".to_string()));
        assert!(py.interpreter.as_deref().is_some_and(|i| i.starts_with('/')), "{ver}: {py:?}");

        let go = m.go.as_ref().unwrap();
        let lib = go.packages.iter().find(|(ip, _)| ip == "example.com/multilang/go/lib").unwrap();
        assert!(lib.1.contains(&"go/lib.go".to_string()) && lib.1.contains(&"go/lib_test.go".to_string()), "{ver}");
        assert!(go.goroot.is_some());
        ran += 1;
    }
    assert!(ran >= 1, "no ws-multilang recording found");
}
