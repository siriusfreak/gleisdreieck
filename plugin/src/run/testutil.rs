//! Shared test fixtures of 13b (`run/**`, `ui/**`): a plugin with a preloaded target index for the MockHost
//! project `/project`.

use crate::state::{CapSet, Gleisdreieck, ProjectUi};
use gd_index::{IndexSource, Lang, TargetIndex, TargetSummary};

/// The MockHost project root.
pub const ROOT: &str = "/project";
/// The value capabilities of a fully granted install.
pub const ALL_CAPS: &[&str] = &[
    "project.read",
    "project.write",
    "events",
    "storage",
    "process:bazel",
    "clipboard",
    "editor.read",
    "run.output",
    "fs.read:~/.cache/bazel",
    "fs.read:/private/var/tmp",
];

/// A target summary.
pub fn summary(label: &str, kind: &str, build_line: u32, srcs: &[&str]) -> TargetSummary {
    let mut t = TargetSummary::new(label, kind, IndexSource::Aspect);
    let pkg = t.package().to_string();
    t.build_file = Some(if pkg.is_empty() { "BUILD.bazel".to_string() } else { format!("{pkg}/BUILD.bazel") });
    t.build_line = Some(build_line);
    t.srcs = srcs.iter().map(|s| (*s).to_string()).collect();
    t
}

/// The sample workspace: Java library/test/binary, Go/Python/C++ tests, a root-package binary, a genrule and an
/// external target.
pub fn sample_targets() -> Vec<TargetSummary> {
    let mut lib = summary("//java/com/x:lib", "java_library", 1, &["java/com/x/Lib.java"]);
    lib.langs = vec![Lang::Java];
    let mut foo = summary("//java/com/x:FooTest", "java_test", 5, &["java/com/x/FooTest.java"]);
    foo.test_class = Some("com.x.FooTest".into());
    let mut bar = summary("//java/com/x:BarTest", "java_test", 12, &["java/com/x/BarTest.java"]);
    bar.test_class = Some("com.x.BarTest".into());
    let mut app = summary("//java/com/x:app", "java_binary", 20, &["java/com/x/App.java"]);
    app.main_class = Some("com.x.App".into());
    let go = summary("//go/pkg:pkg_test", "go_test", 3, &["go/pkg/x_test.go"]);
    let py = summary("//py:test_mod", "py_test", 1, &["py/test_mod.py"]);
    let cc = summary("//cc:foo_test", "cc_test", 1, &["cc/foo_test.cc"]);
    let root_bin = summary("//:tool", "sh_binary", 1, &["tool.sh"]);
    let genrule = summary("//tools/gen:gen", "genrule", 2, &[]);
    let mut ext = summary("@@rules_x//x:ext", "java_library", 1, &[]);
    ext.external = true;
    vec![lib, foo, bar, app, go, py, cc, root_bin, genrule, ext]
}

/// Loads `targets` into the plugin's engine for `root` the way a session start does (committed snapshot + index).
pub fn load_index(p: &mut Gleisdreieck, root: &str, targets: Vec<TargetSummary>) {
    use gd_engine::persist::{Meta, SnapshotCommit, root_hash};
    let mut index = TargetIndex::default();
    index.targets = targets;
    index.deps.insert("//java/com/x:app".into(), vec!["//java/com/x:lib".into()]);
    index.deps.insert("//java/com/x:FooTest".into(), vec!["//java/com/x:lib".into()]);
    index.finish();
    let mut io = gd_engine::fake::FakeIo::new();
    let mut c = SnapshotCommit::new(&root_hash(root));
    c.write_shard(&mut io, "{}").unwrap();
    c.write_index(&mut io, &index).unwrap();
    c.write_runconfigs(&mut io, "[]").unwrap();
    let mut meta = Meta::new(root);
    c.commit(&mut io, &mut meta, 1, gd_sync::snapshot::Outcome::Complete).unwrap();
    assert!(p.engine.preload(&mut io, root, u32::MAX));
    assert!(!p.engine.project(root).unwrap().index.targets.is_empty());
}

/// A plugin with `caps` granted, the root adopted and the sample index loaded.
pub fn plugin(caps: &[&str]) -> Gleisdreieck {
    plugin_with(caps, sample_targets())
}

/// A plugin with `caps` granted, the root adopted and `targets` loaded (an engine preloads a root only once).
pub fn plugin_with(caps: &[&str], targets: Vec<TargetSummary>) -> Gleisdreieck {
    let mut p = Gleisdreieck {
        caps: CapSet::from_capabilities(&caps.iter().map(|c| (*c).to_string()).collect::<Vec<_>>()),
        ..Default::default()
    };
    p.roots.insert(ROOT.to_string(), ProjectUi::default());
    load_index(&mut p, ROOT, targets);
    p
}

/// Makes the engine busy for `root` (a queued quick sync; nothing is spawned without a tick).
pub fn make_busy(p: &mut Gleisdreieck, root: &str) {
    let mut io = gd_engine::fake::FakeIo::new();
    let s = gd_engine::Settings::default();
    p.engine.submit(&mut io, root, &s, gd_engine::Request::QuickSync).unwrap();
    assert!(p.engine.busy(root));
}

/// The exported configurations of the sample index, registered with the mock host the way the IDE would list them.
pub fn export_to_host(p: &mut Gleisdreieck, host: &openidea_plugin::mock::MockHost) {
    let configs = crate::run::configs::execution_configurations(p, ROOT);
    host.set_execution_configurations(configs);
}

/// Absolute path in the sample root.
pub fn abs(rel: &str) -> String {
    format!("{ROOT}/{rel}")
}
