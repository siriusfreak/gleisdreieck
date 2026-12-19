//! A22 in the in-IDE engine: the recorded ws-multilang sync (rules_go 0.54.1 via bzlmod) detects Go, prompts once,
//! keeps the script in step with rules_go's repository name; "Configure Go" plans the script and the Go-only patch.

use crate::GoPlanError;
use crate::build::testkit::*;
use crate::fake::{FAKE_OUTPUT_BASE, FakeIo};
use crate::{Engine, Request, Settings};
use gd_model_writers::go;
use gd_sync::model::{GoDriver, ProjectModel};
use gd_sync::snapshot::Outcome;

const SETTINGS: &str = ".openidea/settings.toml";

fn recorded() -> (FakeIo, Engine, Settings) {
    let mut io = FakeIo::from_transcripts(&format!("{REC_MULTI}/transcripts"));
    assert!(io.load_errors().is_empty(), "{:?}", io.load_errors());
    add_tree(&mut io, ROOT, concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/ws-multilang"));
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    (io, Engine::new(), Settings { library_jars: "off".into(), ..Settings::default() })
}

#[test]
fn recorded_sync_prompts_once_then_keeps_the_script_current() {
    let (mut io, mut e, s) = recorded();
    let mut effects = e.open_project(&mut io, ROOT, &s).effects;
    effects.extend(run(&mut io, &mut e, &s));
    assert!(finished(&effects).contains(&(crate::JobKind::Sync, true)), "{}", outputs(&effects));
    let (_, body, actions) = notification(&effects, go::PROMPT_TITLE).unwrap_or_else(|| panic!("{effects:?}"));
    assert!(body.contains("Configure Go") && body.contains("reopen"), "{body}");
    assert_eq!(actions, vec![crate::UiAction::new("Configure Go", "go-configure")]);
    assert_eq!(stored_meta(&io).onboarding.get(go::FLAG_PROMPTED), Some(&true));
    assert!(io.project_file(ROOT, go::DRIVER_REL).is_none(), "a sync does not create an unconfigured script");

    // "Configure Go" (the plugin writes the plan): bzlmod `bazel_dep(name = "rules_go")` → `@rules_go`.
    let plan = e.go_configure_plan(&mut io, ROOT).unwrap();
    assert!(plan.script.contains("-- @rules_go//go/tools/gopackagesdriver \"${args[@]}\""), "{}", plan.script);
    assert_eq!(plan.driver_path, go::driver_path(ROOT));
    assert_eq!(plan.configured.as_deref(), Some(plan.driver_path.as_str()));
    assert!(plan.settings.contains("\"-.bazelbsp\""), "{}", plan.settings);
    assert!(!plan.settings.contains("[projectStructure]"), "Go only: {}", plan.settings);
    // An older script (rules_go under another repository name) and the patched settings.
    let old = go::driver_script(&GoDriver { rules_go: "io_bazel_rules_go".into(), bazel: None, dirs: Vec::new() });
    io.add_project_file(ROOT, go::DRIVER_REL, &old);
    io.add_project_file(ROOT, SETTINGS, &plan.settings);

    // The next sync: no second notification; the script follows the repository name.
    io.advance(61_000);
    io.load_transcripts(&format!("{REC_MULTI}/transcripts"));
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert!(finished(&effects).contains(&(crate::JobKind::Sync, true)), "{}", outputs(&effects));
    assert!(notification(&effects, go::PROMPT_TITLE).is_none(), "configured: no notification");
    assert_eq!(io.project_file(ROOT, go::DRIVER_REL), Some(plan.script.as_str()), "{}", outputs(&effects));
    assert!(outputs(&effects).contains("Go packages driver updated"), "{}", outputs(&effects));

    // The settings carry this machine's driver path: .gitignore lists them next to .bazelbsp/.
    e.submit(&mut io, ROOT, &s, Request::AddGitignore).unwrap();
    let _ = run(&mut io, &mut e, &s);
    let gi = io.project_file(ROOT, ".gitignore").unwrap_or_default();
    assert!(gi.contains("/.bazelbsp/\n") && gi.contains("/.openidea/settings.toml\n"), "{gi}");
}

#[test]
fn a_dismissed_prompt_is_not_shown_again() {
    let (mut io, mut e, s) = recorded();
    let mut effects = e.open_project(&mut io, ROOT, &s).effects;
    effects.extend(run(&mut io, &mut e, &s));
    assert!(notification(&effects, go::PROMPT_TITLE).is_some());
    // Closed without "Configure Go"; a new IDE session (fresh engine) syncs again.
    let mut e = Engine::new();
    io.advance(61_000);
    io.load_transcripts(&format!("{REC_MULTI}/transcripts"));
    let mut effects = e.open_project(&mut io, ROOT, &s).effects;
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    effects.extend(run(&mut io, &mut e, &s));
    assert!(finished(&effects).contains(&(crate::JobKind::Sync, true)), "{}", outputs(&effects));
    assert!(notification(&effects, go::PROMPT_TITLE).is_none(), "persisted: {:?}", notifications(&effects));
}

#[test]
fn configure_plan_cases() {
    // No sync yet.
    let mut io = FakeIo::new();
    let e = Engine::new();
    assert_eq!(e.go_configure_plan(&mut io, ROOT), Err(GoPlanError::NoSync));
    // A sync without Go.
    let mut io = FakeIo::new();
    commit_sync(&mut io, sample_model(), Outcome::Complete, &sample_index());
    let e = synced_engine(&mut io);
    assert_eq!(e.go_configure_plan(&mut io, ROOT), Err(GoPlanError::NoGo));
    // Go (WORKSPACE name, bazel_binary): merged into the user's settings, their own keys kept.
    let model = ProjectModel {
        go_driver: Some(GoDriver {
            rules_go: "io_bazel_rules_go".into(),
            bazel: Some("/opt/bazel".into()),
            dirs: Vec::new(),
        }),
        ..sample_model()
    };
    let mut io = FakeIo::new();
    commit_sync(&mut io, model, Outcome::Complete, &sample_index());
    io.add_project_file(ROOT, SETTINGS, "[languageServers.gopls.settings]\ndirectoryFilters = [\"-vendor\"]\n");
    let e = synced_engine(&mut io);
    let plan = e.go_configure_plan(&mut io, ROOT).unwrap();
    assert!(
        plan.script.contains(
            "\"$bazel\" run \"${flags[@]}\" --tool_tag=gleisdreieck:gopackagesdriver -- @io_bazel_rules_go//"
        )
    );
    let at = |w: &str| plan.settings.find(w).unwrap_or_else(|| panic!("{w} in {}", plan.settings));
    assert!(at("\"-vendor\"") < at("\"-bazel-bin\"") && at("\"-bazel-bin\"") < at("\"-.bazelbsp\""), "merged");
    assert_eq!(plan.settings.matches("directoryFilters").count(), 1, "{}", plan.settings);
    assert!(plan.settings.contains(&format!("GOPACKAGESDRIVER = \"{}\"", go::driver_path(ROOT))), "{}", plan.settings);
    assert_eq!(plan.current_script, None);
    // An invalid settings file is not touched.
    io.add_project_file(ROOT, SETTINGS, "[languages.go.modules]\nenv = 1\n");
    assert!(matches!(e.go_configure_plan(&mut io, ROOT), Err(GoPlanError::Settings(_))));
    // The apply-ide-settings preview carries the driver too.
    io.add_project_file(ROOT, SETTINGS, "");
    let diff = e.ide_settings_preview(&mut io, ROOT).unwrap().unwrap();
    assert!(diff.contains("GOPACKAGESDRIVER") && diff.contains("directoryFilters"), "{diff}");
}

#[test]
fn a_deleted_script_is_recreated_with_a_chmod_hint() {
    let (mut io, mut e, s) = recorded();
    let _ = e.open_project(&mut io, ROOT, &s);
    let _ = run(&mut io, &mut e, &s);
    let plan = e.go_configure_plan(&mut io, ROOT).unwrap();
    // Configured earlier, then .bazelbsp/ was deleted (`git clean -fdX`).
    io.add_project_file(ROOT, SETTINGS, &plan.settings);
    io.advance(61_000);
    io.load_transcripts(&format!("{REC_MULTI}/transcripts"));
    e.submit(&mut io, ROOT, &s, Request::Sync { build: false }).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(io.project_file(ROOT, go::DRIVER_REL), Some(plan.script.as_str()), "{}", outputs(&effects));
    let (_, body, actions) = notification(&effects, "Make the Go packages driver executable").unwrap();
    assert!(body.contains(&go::chmod_hint(ROOT)), "{body}");
    assert_eq!(actions[0].command, "go-configure");
}
