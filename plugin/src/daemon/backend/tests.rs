use super::*;
use crate::daemon::testkit::ready_client;
use crate::state::{Mode, ProjectUi};
use gd_index::Lookup;
use gd_proto::testkit::ScriptedPeer;
use std::collections::BTreeMap;
use std::path::Path;

#[test]
fn fallback_roots_read_the_local_index() {
    let p = crate::run::testutil::plugin(&["project.read"]);
    let root = crate::run::testutil::ROOT;
    let n = with_index(&p, root, CallClass::Editor, |q| {
        assert_eq!(q.generation(), 0);
        q.targets_for_file("java/com/x/Lib.java").ready().map(|v| v.len())
    });
    assert_eq!(n, Some(1));
    // An unknown root reads an empty index (always Ready, like "not synced").
    let r = with_index(&p, "/elsewhere", CallClass::Editor, |q| q.get("//a:b"));
    assert_eq!(r, Lookup::Ready(None));
}

#[test]
fn daemon_roots_read_through_the_route() {
    let mut p = crate::state::Gleisdreieck::default();
    p.roots.insert("/ws".into(), ProjectUi { mode: Mode::Daemon, ..Default::default() });
    // Routed but without a client: everything Unavailable.
    let r = with_index(&p, "/ws", CallClass::Command, |q| q.dir_state("a"));
    assert!(matches!(r, Lookup::Unavailable(_)));
    let peer = ScriptedPeer::default();
    peer.on_typed::<gd_proto::methods::PackageLookup>(|p| {
        Ok(p.dirs.iter().map(|_| gd_proto::DirStateWire::Missing).collect())
    });
    let client = ready_client(peer);
    crate::daemon::register_route("/ws", &client);
    let r = with_index(&p, "/ws", CallClass::Command, |q| q.dir_state("a"));
    assert_eq!(r, Lookup::Ready(gd_index::DirState::Missing));
    // A nested read of the same client answers instead of panicking on the borrowed client (a trap in the host).
    let nested =
        with_index(&p, "/ws", CallClass::Command, |_| with_index(&p, "/ws", CallClass::Command, |q| q.dir_state("a")));
    assert!(matches!(nested, Lookup::Unavailable(_)), "{nested:?}");
    let mut off = Disconnected(DOWN);
    assert_eq!(off.generation(), 0);
    assert!(matches!(off.search("x", &Default::default(), &Default::default()), Lookup::Unavailable(_)));
    assert!(matches!(
        off.tree_children(&Default::default(), &Default::default(), &Default::default()),
        Lookup::Unavailable(_)
    ));
    crate::daemon::unregister_route("/ws");
}

/// Direct index reads (`engine.project(…)`, `.index` of a `ProjectState`) in one source text, ignoring comments.
fn index_reads(text: &str) -> usize {
    let mut n = 0;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("//") {
            continue;
        }
        let code = match t.find(" // ") {
            Some(i) => t.get(..i).unwrap_or(t),
            None => t,
        };
        n += code.matches("engine.project(").count();
        let mut rest = code;
        while let Some(i) = rest.find(".index") {
            let after = rest.get(i + ".index".len()..).unwrap_or("");
            let next = after.chars().next();
            if !next.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '(') {
                n += 1;
            }
            rest = after;
        }
    }
    n
}

fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "tests") {
                sources(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            if name != "tests.rs" && name != "testutil.rs" && !name.ends_with("_tests.rs") && name != "manifest_lint.rs"
            {
                out.push(p);
            }
        }
    }
}

/// §6.3 lint (WP25; WP26 extends it to the UI modules): every index read goes through `daemon::backend::with_index`
/// (or the editor world's `Facts::remote`). Direct `ProjectState.index` / `engine.project(…)` reads are allowed only in
/// the backend and fallback modules below; the other files are a **ratchet**: their current counts may only go down
/// (each names the package that moves it behind the seam). A new file or a higher count fails.
#[test]
fn index_reads_go_through_the_backend() {
    // Backend and fallback modules: they are the seam (local engine driver, fallback world facts, mode switching).
    let seam: &[&str] = &["daemon/", "world.rs", "events.rs"];
    // Ratchet (file → most direct reads), owners in brackets.
    let ratchet: BTreeMap<&str, usize> = BTreeMap::from([
        ("buildindex.rs", 2), // [13a] BUILD index from the fallback index (daemon mode: T0 in the daemon)
        ("commands.rs", 2),   // [13c] active job / project view (daemon: `sync-cancel` routed to the daemon)
        ("editor/bazelversion.rs", 1), // [13a] `bazel info release`
        ("editor/projectview.rs", 4), // [WP26] `.bazelproject` completion → `IndexQuery::complete`
        ("editor/projectview/common.rs", 2), // [WP26]
        ("editor/starlark.rs", 2), // [13a] document indexer package keys
        ("effects.rs", 4),    // [integrator] IndexChanged → BUILD index / file notes
        ("run/launch.rs", 3), // [WP26] execution root
        ("run/mod.rs", 4),    // [WP26] `index_of`, view, release
        ("ui/targets.rs", 4), // [WP26] paged targets view
    ]);
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let mut seen = BTreeMap::new();
    for f in &files {
        let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        let n = index_reads(&std::fs::read_to_string(f).unwrap());
        if n == 0 || seam.iter().any(|s| rel == *s || (s.ends_with('/') && rel.starts_with(s))) {
            continue;
        }
        seen.insert(rel.clone(), n);
        let allowed = ratchet.get(rel.as_str()).copied().unwrap_or(0);
        assert!(
            n <= allowed,
            "{rel}: {n} direct index reads (allowed {allowed}); read through daemon::backend::with_index (docs/DESIGN-v3-daemon.md §6.3)"
        );
    }
    // The scanner sees the known call sites.
    assert!(seen.contains_key("ui/targets.rs"), "{seen:?}");
    assert_eq!(index_reads("let x = p.engine.project(r).map(|s| &s.index); // s.index\n// engine.project("), 2);
    assert_eq!(index_reads("p.build_index.get(r); s.index(3); s.indexed"), 0);
}
