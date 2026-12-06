use super::*;
use crate::state::CapSet;
use openidea_plugin::mock::MockHost;

const ROOT: &str = "/project";

fn caps(list: &[&str]) -> CapSet {
    CapSet::from_capabilities(&list.iter().map(|c| (*c).to_string()).collect::<Vec<_>>())
}

fn spawn_bazel(args: &[&str]) -> Spawn {
    Spawn {
        program: "bazel".into(),
        args: args.iter().map(|a| (*a).to_string()).collect(),
        env: Vec::new(),
        lossless: None,
    }
}

const ALL: &[&str] = &["project.read", "project.write", "storage", "process:bazel", "fs.read:/ext"];

#[test]
fn capabilities_come_from_the_plugin_state_for_every_io() {
    let _host = MockHost::install().with_capabilities(ALL);
    let io = SdkHostIo::new(&caps(&["process:bazel", "project.write"]));
    assert!(io.has_capability("process:bazel"));
    assert!(!io.has_capability("process:bazelisk"));
    // 13b builds its io with `default()`: it sees the same registry.
    let other = SdkHostIo::default();
    assert!(other.has_capability("project.write"));
    assert!(other.trusted(ROOT));
}

#[test]
fn spawn_poll_kill_and_release_map_onto_child_handles() {
    let _host = MockHost::install().with_capabilities(ALL);
    let mut io = SdkHostIo::new(&caps(ALL));
    let id = io.spawn(ROOT, &spawn_bazel(&["info", "--tool_tag=x"])).unwrap();
    assert_eq!(live_handles().get(ROOT), Some(&1));
    let log = spawn_log();
    let last = log.last().unwrap();
    assert_eq!((last.root.as_str(), last.program.as_str()), (ROOT, "bazel"));
    assert_eq!(last.args, ["info", "--tool_tag=x"]);
    assert_eq!(last.lossless, None);
    let c = io.poll(id).unwrap();
    assert_eq!(c.stdout, "started: bazel\n");
    assert_eq!(c.exit, None);
    io.kill(id).unwrap();
    assert_eq!(io.poll(id).unwrap().exit, Some(Exit::Killed));
    io.release(id);
    assert!(live_handles().is_empty());
    assert!(matches!(io.poll(id), Err(IoError::NotFound(_))));
    assert!(matches!(io.kill(id), Err(IoError::NotFound(_))));
    io.release(id); // twice is harmless
}

#[test]
fn lossless_spawns_use_start_stream_and_record_the_cap() {
    let _host = MockHost::install().with_capabilities(ALL);
    let mut io = SdkHostIo::new(&caps(ALL));
    let mut s = spawn_bazel(&["query", "//..."]);
    s.lossless = Some(128 << 20);
    s.env.push(("GD_X".into(), "1".into()));
    let id = io.spawn(ROOT, &s).unwrap();
    assert_eq!(spawn_log().last().unwrap().lossless, Some(128 << 20));
    assert_eq!(io.poll(id).unwrap().stdout, "started: bazel\n");
    io.release(id);
}

#[test]
fn spawn_errors_are_mapped_and_the_handle_limit_holds() {
    let _host = MockHost::install().with_capabilities(&["project.read", "process:bazel"]);
    let mut io = SdkHostIo::new(&caps(&["project.read", "process:bazel"]));
    let mut s = spawn_bazel(&["info"]);
    s.program = "bazelisk".into();
    assert!(matches!(io.spawn(ROOT, &s), Err(IoError::Denied(c)) if c == "process:bazelisk"));
    assert!(io.trusted(ROOT), "a missing grant is not Restricted Mode");
    assert!(matches!(io.spawn("/not-open", &spawn_bazel(&["info"])), Err(IoError::NotFound(_))));
    let ids: Vec<ProcId> = (0..MAX_HANDLES).map(|_| io.spawn(ROOT, &spawn_bazel(&["info"])).unwrap()).collect();
    assert!(matches!(io.spawn(ROOT, &spawn_bazel(&["info"])), Err(IoError::Failed(_))));
    for id in ids {
        io.release(id);
    }
    assert!(io.spawn(ROOT, &spawn_bazel(&["info"])).is_ok());
}

#[test]
fn restricted_mode_errors_mark_the_root_untrusted() {
    assert!(is_restricted(&Error::Invalid("the project is in Restricted Mode".into())));
    assert!(is_restricted(&Error::Denied("project not trusted".into())));
    assert!(!is_restricted(&Error::Denied("process:bazel".into())));
    assert!(!is_restricted(&Error::Failed("bazel: No such file".into())));
    assert!(!is_restricted(&Error::Cancelled));
    let _host = MockHost::install();
    with(|r| r.untrusted.insert(ROOT.to_string()));
    assert!(!SdkHostIo::default().trusted(ROOT));
    forget_root(ROOT);
    assert!(SdkHostIo::default().trusted(ROOT));
}

#[test]
fn errors_map_one_to_one() {
    assert_eq!(io_error(Error::Denied("a".into())), IoError::Denied("a".into()));
    assert_eq!(io_error(Error::NotFound("b".into())), IoError::NotFound("b".into()));
    assert_eq!(io_error(Error::Invalid("c".into())), IoError::Invalid("c".into()));
    assert_eq!(io_error(Error::Failed("d".into())), IoError::Failed("d".into()));
    assert_eq!(io_error(Error::Cancelled), IoError::Cancelled);
    assert!(matches!(io_error(Error::Stale), IoError::Failed(_)));
}

#[test]
fn project_files_are_root_relative() {
    let host = MockHost::install().with_capabilities(ALL);
    host.add_file("MODULE.bazel", "module(name = \"x\")\n");
    host.add_file("a/BUILD", "");
    host.add_file("a/b/BUILD", "");
    let mut io = SdkHostIo::new(&caps(ALL));
    assert_eq!(io.read_project_file(ROOT, "MODULE.bazel").unwrap(), "module(name = \"x\")\n");
    assert!(matches!(io.read_project_file(ROOT, "nope"), Err(IoError::NotFound(_))));
    assert!(io.project_exists(ROOT, "a/b/BUILD").unwrap());
    assert!(io.project_exists(ROOT, "").unwrap());
    assert!(!io.project_exists(ROOT, "zzz").unwrap());
    let mut found = io.find_project_files(ROOT, "**/BUILD", 10).unwrap();
    found.sort();
    assert_eq!(found, ["a/BUILD", "a/b/BUILD"]);
    assert_eq!(io.find_project_files(ROOT, "**/BUILD", 1).unwrap().len(), 1);
    io.write_project_file(ROOT, ".bazelbsp/x.bzl", "# x\n").unwrap();
    assert_eq!(io.read_project_file(ROOT, ".bazelbsp/x.bzl").unwrap(), "# x\n");
    let mut ro = SdkHostIo::new(&caps(&["project.read"]));
    assert!(matches!(ro.write_project_file(ROOT, "x", "y"), Err(IoError::Denied(c)) if c == "project.write"));
}

#[test]
fn rel_of_strips_the_root() {
    assert_eq!(rel_of("/p", "/p/a/BUILD").as_deref(), Some("a/BUILD"));
    assert_eq!(rel_of("/p", "a/BUILD").as_deref(), Some("a/BUILD"));
    assert_eq!(rel_of("/p", "./a").as_deref(), Some("a"));
    assert_eq!(rel_of("/p", "/q/a"), None);
    assert_eq!(rel_of("/p", "/p"), None);
}

#[test]
fn data_dir_files_are_flat() {
    let _host = MockHost::install().with_capabilities(ALL);
    let mut io = SdkHostIo::new(&caps(ALL));
    let dir = io.data_dir().unwrap();
    assert!(dir.starts_with('/') && !dir.ends_with('/'));
    assert_eq!(io.read_data("index-x.json").unwrap(), None);
    io.write_data("index-x.json", "{}").unwrap();
    assert_eq!(io.read_data("index-x.json").unwrap().as_deref(), Some("{}"));
    // The engine reads BEP files of the data dir through `read_external` (no grant needed there).
    assert_eq!(io.read_external(&format!("{dir}/index-x.json")).unwrap(), "{}");
    assert_eq!(io.stat_external(&format!("{dir}/index-x.json")).unwrap(), Some(2));
    for bad in ["", "a/b", "..", "a\\b"] {
        assert!(matches!(io.read_data(bad), Err(IoError::Invalid(_))), "{bad:?}");
        assert!(matches!(io.write_data(bad, "x"), Err(IoError::Invalid(_))), "{bad:?}");
    }
}

#[test]
fn external_files_need_a_grant() {
    let host = MockHost::install().with_capabilities(ALL);
    host.add_external_file("/ext/out/a.txt", "hello");
    host.add_external_file("/other/b.txt", "x");
    let mut io = SdkHostIo::new(&caps(ALL));
    assert_eq!(io.read_external("/ext/out/a.txt").unwrap(), "hello");
    assert_eq!(io.stat_external("/ext/out/a.txt").unwrap(), Some(5));
    assert_eq!(io.stat_external("/ext/out").unwrap(), Some(0), "a directory exists");
    assert_eq!(io.stat_external("/ext/out/missing").unwrap(), None);
    assert!(matches!(io.read_external("/other/b.txt"), Err(IoError::Denied(_))));
    assert!(matches!(io.stat_external("/other/b.txt"), Err(IoError::Denied(_))));
}

#[test]
fn storage_round_trips() {
    let host = MockHost::install().with_capabilities(ALL);
    let mut io = SdkHostIo::new(&caps(ALL));
    assert_eq!(io.storage_get("v1/p/x/meta"), None);
    io.storage_set("v1/p/x/meta", "{}").unwrap();
    assert_eq!(io.storage_get("v1/p/x/meta").as_deref(), Some("{}"));
    assert_eq!(host.storage().get("v1/p/x/meta").map(String::as_str), Some("{}"));
}

#[test]
fn the_clock_is_wall_time() {
    let a = now_ms();
    assert!(a > 1_700_000_000_000, "{a}");
    assert!(SdkHostIo::default().now_ms() >= a);
}

#[test]
fn a_missing_file_outside_the_project_is_not_found() {
    // The host refuses `fs::stat`/`fs::read-file` of a missing granted path with `invalid("<path>: no such file")`
    // (sandbox `resolve`); the engine must see `NotFound` (S10's library-jar check counts it as missing).
    assert!(matches!(
        io_error(Error::Invalid("/ext/bazel-out/lib.jar: no such file".into())),
        IoError::NotFound(m) if m.starts_with("/ext/")
    ));
    assert!(matches!(io_error(Error::Invalid("/x: use an absolute path".into())), IoError::Invalid(_)));
    assert!(matches!(io_error(Error::NotFound("x".into())), IoError::NotFound(_)));
}
