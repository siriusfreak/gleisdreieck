//! "Configure Go" in the in-IDE engine against the MockHost: the `process:/bin/chmod` path and the fallback that
//! shows the terminal command.

use super::*;
use crate::run::testutil::{ALL_CAPS, ROOT, plugin};
use gd_engine::persist::{Meta, SnapshotCommit, root_hash};
use gd_sync::model::{GoDriver, ProjectModel};
use openidea_plugin::mock::MockHost;
use openidea_plugin::{NotificationLevel, ProcessOutput};

const SCRIPT: &str = "/project/.bazelbsp/gopackagesdriver.sh";

fn caps_with_chmod() -> Vec<&'static str> {
    let mut caps = ALL_CAPS.to_vec();
    caps.push(CHMOD_CAP);
    caps
}

fn host(caps: &[&str]) -> MockHost {
    let h = MockHost::install().with_capabilities(caps);
    h.set_setting("syncOnOpen", "\"never\"");
    h.add_file("/project/MODULE.bazel", "bazel_dep(name = \"rules_go\", repo_name = \"io_bazel_rules_go\")\n");
    h
}

/// A committed sync whose model has rules_go's driver (the shard format of `gd_sync::snapshot`, header only).
fn commit_go(p: &Gleisdreieck, repo: &str) {
    let mut io = SdkHostIo::new(&p.caps);
    let model = ProjectModel {
        go_driver: Some(GoDriver { rules_go: repo.into(), bazel: None, dirs: Vec::new() }),
        ..Default::default()
    };
    let shard = serde_json::json!({
        "kind": "header",
        "header": { "version": gd_sync::snapshot::SNAPSHOT_VERSION, "model": model },
    });
    let mut c = SnapshotCommit::new(&root_hash(ROOT));
    c.write_shard(&mut io, &shard.to_string()).unwrap();
    c.write_index(&mut io, &gd_index::TargetIndex::default()).unwrap();
    c.write_runconfigs(&mut io, "[]").unwrap();
    let mut meta = Meta::new(ROOT);
    c.commit(&mut io, &mut meta, 1, gd_sync::snapshot::Outcome::Complete).unwrap();
}

fn read(p: &Gleisdreieck, rel: &str) -> Option<String> {
    SdkHostIo::new(&p.caps).read_project_file(ROOT, rel).ok()
}

fn last(h: &MockHost, title: &str) -> openidea_plugin::mock::ActionNotification {
    h.notifications_with_actions()
        .into_iter()
        .rev()
        .find(|n| n.notification.title == title)
        .unwrap_or_else(|| panic!("no {title:?} in {:?}", h.notifications_with_actions()))
}

fn run(p: &mut Gleisdreieck, h: &MockHost, id: &str) -> Result<Option<String>, Error> {
    crate::commands::route(p, id, &h.invocation(), None)
}

#[test]
fn configure_go_writes_the_driver_and_runs_chmod_when_granted() {
    let caps = caps_with_chmod();
    let h = host(&caps);
    h.on_process(go::CHMOD_PROGRAM, |_, _| {
        Ok(ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
    });
    h.add_file("/project/.openidea/settings.toml", "# mine\n[editor]\nfontSize = 13\n");
    let mut p = plugin(&caps);
    commit_go(&p, "io_bazel_rules_go");
    assert_eq!(run(&mut p, &h, CMD).unwrap().as_deref(), Some(go::DRIVER_REL));

    let script = read(&p, go::DRIVER_REL).unwrap();
    assert!(script.starts_with("#!/usr/bin/env bash\n"), "{script}");
    assert!(
        script.contains(
            "\"$bazel\" run \"${flags[@]}\" --tool_tag=gleisdreieck:gopackagesdriver -- @io_bazel_rules_go//"
        )
    );
    let settings = read(&p, ".openidea/settings.toml").unwrap();
    assert!(settings.starts_with("# mine\n[editor]\nfontSize = 13\n"), "user settings kept: {settings}");
    assert!(settings.contains(&format!("GOPACKAGESDRIVER = \"{SCRIPT}\"")), "{settings}");
    assert!(settings.contains("\"-.bazelbsp\""), "{settings}");
    assert!(!settings.contains("projectStructure"), "Go only: {settings}");
    // chmod 755 in the project root, the script only.
    let runs = h.process_runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].program, "/bin/chmod");
    assert_eq!(runs[0].args, ["755", ".bazelbsp/gopackagesdriver.sh"]);
    assert_eq!(runs[0].cwd.as_deref(), Some(ROOT));
    let n = last(&h, DONE_TITLE);
    assert_eq!(n.notification.level, NotificationLevel::Info);
    assert!(n.notification.body.contains("Reopen the project"), "{}", n.notification.body);
    assert!(!n.notification.body.contains("chmod"), "{}", n.notification.body);
    assert!(n.actions.is_empty());

    // Again: the script is unchanged (not rewritten), chmod runs again (cheap, keeps it executable).
    run(&mut p, &h, CMD).unwrap();
    assert_eq!(h.process_runs().len(), 2);
}

#[test]
fn configure_go_without_chmod_shows_the_terminal_command() {
    let h = host(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    commit_go(&p, "rules_go");
    run(&mut p, &h, CMD).unwrap();
    assert!(read(&p, go::DRIVER_REL).unwrap().contains("-- @rules_go//go/tools/gopackagesdriver \"${args[@]}\""));
    assert!(read(&p, ".openidea/settings.toml").unwrap().contains("GOPACKAGESDRIVER"));
    assert!(h.process_runs().is_empty(), "no chmod without the grant");
    let n = last(&h, DONE_TITLE);
    assert_eq!(n.notification.level, NotificationLevel::Warning);
    assert!(n.notification.body.contains(&format!("chmod 755 {SCRIPT}")), "{}", n.notification.body);
    assert!(n.notification.body.contains("Reopen the project"), "{}", n.notification.body);
    assert_eq!(n.actions[0].command, "open-permissions");
}

#[test]
fn a_failing_chmod_falls_back_to_the_terminal_command() {
    let caps = caps_with_chmod();
    let h = host(&caps);
    h.on_process(go::CHMOD_PROGRAM, |_, _| {
        Ok(ProcessOutput { status: Some(1), stdout: String::new(), stderr: "Operation not permitted".into() })
    });
    let mut p = plugin(&caps);
    commit_go(&p, "rules_go");
    run(&mut p, &h, CMD).unwrap();
    let body = last(&h, DONE_TITLE).notification.body;
    assert!(body.contains("could not be made executable") && body.contains("Operation not permitted"), "{body}");
    assert!(body.contains(&format!("chmod 755 {SCRIPT}")), "{body}");
}

#[test]
fn configure_go_needs_a_sync_with_go_and_project_write() {
    let h = host(ALL_CAPS);
    let mut p = plugin(ALL_CAPS);
    run(&mut p, &h, CMD).unwrap();
    let n = last(&h, "Go packages driver not configured");
    assert!(n.notification.body.contains("Sync the project first"), "{}", n.notification.body);
    assert_eq!(n.actions[0].command, "sync");
    assert!(read(&p, go::DRIVER_REL).is_none());

    let caps: Vec<&str> = ALL_CAPS.iter().copied().filter(|c| *c != "project.write").collect();
    let h = host(&caps);
    let mut p = plugin(&caps);
    run(&mut p, &h, CMD).unwrap();
    assert_eq!(last(&h, "Configure Go: permission needed").actions[0].command, "open-permissions");
}

#[test]
fn apply_ide_settings_writes_the_driver_before_the_settings() {
    let caps = caps_with_chmod();
    let h = host(&caps);
    h.on_process(go::CHMOD_PROGRAM, |_, _| {
        Ok(ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
    });
    let mut p = plugin(&caps);
    commit_go(&p, "io_bazel_rules_go");
    // Declined: nothing is written.
    run(&mut p, &h, "apply-ide-settings").unwrap();
    assert!(read(&p, go::DRIVER_REL).is_none() && h.process_runs().is_empty());
    h.answer_next_prompt(Some(&["ok"]));
    run(&mut p, &h, "apply-ide-settings").unwrap();
    assert!(read(&p, go::DRIVER_REL).unwrap().contains("@io_bazel_rules_go//"));
    assert_eq!(h.process_runs().len(), 1);
    assert!(p.engine.busy(ROOT), "the settings patch job is queued");
}
