use super::*;
use gd_core::BazelVersion;

fn v(major: u32, minor: u32, patch: u32) -> BazelVersion {
    BazelVersion::new(major, minor, patch)
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|x| (*x).to_string()).collect()
}

fn common() -> Common {
    Common { tool_tag: "gleisdreieck:0.1.0".into(), ..Common::default() }
}

// ------------------------------------------------------------------------------------------------ starlark semantics

const SEM_FLAGS: &str = include_str!("../tests/data/hand/semantics-8.2.0-flags.txt");
const SEM_TYPES: &str = include_str!("../tests/data/hand/semantics-9.3.3-types.txt");

#[test]
fn semantics_real_flags() {
    let sem = StarlarkSemantics::parse(SEM_FLAGS);
    assert_eq!(sem.enable_bzlmod, Some(false));
    assert_eq!(sem.enable_workspace, Some(true));
    assert_eq!(sem.disallow_empty_glob, Some(false));
    assert_eq!(sem.disable_autoloads_in_main_repo, Some(true));
    assert_eq!(sem.autoload_externally, Some(s(&["+@rules_python", "-java_binary", "rules_java"])));
    assert_eq!(sem.type_syntax, None);
    assert_eq!(sem.types_allowed_paths, None);
    assert_eq!(sem.raw, SEM_FLAGS.trim());
    let r8 = v(8, 2, 0);
    assert!(!sem.bzlmod(Some(&r8)));
    assert!(sem.workspace(Some(&r8)));
    // Autoloads are disabled in the main repo, so the list does not matter.
    assert!(sem.external_autoloads(Some(&r8)).is_empty());
}

#[test]
fn semantics_types_list_from_bazel_9() {
    let sem = StarlarkSemantics::parse(SEM_TYPES);
    assert_eq!(sem.types_allowed_paths, Some(s(&["//foo", "//bar"])));
    assert_eq!(sem.type_syntax, None);
    assert_eq!(sem.enable_bzlmod, None);
}

#[test]
fn semantics_defaults_by_version() {
    let empty = StarlarkSemantics::parse("StarlarkSemantics{}");
    assert_eq!(empty, StarlarkSemantics { raw: "StarlarkSemantics{}".into(), ..Default::default() });
    for (ver, bzlmod, workspace) in [(v(6, 5, 0), false, true), (v(7, 5, 0), true, true), (v(8, 2, 0), true, false)] {
        assert_eq!(empty.bzlmod(Some(&ver)), bzlmod, "{ver:?}");
        assert_eq!(empty.workspace(Some(&ver)), workspace, "{ver:?}");
    }
    // Unknown release → 7.5 (HG FALLBACK_VERSION).
    assert!(empty.bzlmod(None));
    assert!(empty.workspace(None));
    assert!(empty.external_autoloads(None).is_empty());
    assert!(empty.external_autoloads(Some(&v(7, 6, 0))).is_empty());
    assert_eq!(empty.external_autoloads(Some(&v(8, 2, 0))), s(&["rules_python", "rules_java", "rules_android"]));
    assert!(empty.external_autoloads(Some(&v(9, 0, 0))).is_empty());
}

#[test]
fn semantics_autoload_list_strips_plus_then_at() {
    let sem = StarlarkSemantics::parse(
        "StarlarkSemantics{incompatible_autoload_externally=[+@rules_python, @rules_java, -java_binary, +, , CcInfo]}",
    );
    assert_eq!(sem.external_autoloads(Some(&v(8, 2, 0))), s(&["rules_python", "rules_java", "-java_binary", "CcInfo"]));
    // Bazel 9 disables main-repo autoloads by default; an explicit `=false` re-enables the list.
    assert!(sem.external_autoloads(Some(&v(9, 1, 0))).is_empty());
    let on9 = StarlarkSemantics::parse(
        "StarlarkSemantics{incompatible_disable_autoloads_in_main_repo=false, incompatible_autoload_externally=[x]}",
    );
    assert_eq!(on9.external_autoloads(Some(&v(9, 1, 0))), s(&["x"]));
    let empty_list = StarlarkSemantics::parse("StarlarkSemantics{incompatible_autoload_externally=[]}");
    assert_eq!(empty_list.autoload_externally, Some(vec![]));
    assert!(empty_list.external_autoloads(Some(&v(8, 2, 0))).is_empty());
}

#[test]
fn semantics_lookbehind_and_word_boundary() {
    // `x_enable_bzlmod`, `+enable_bzlmod`, `-enable_bzlmod` are other names (HG `(?<![\w+-])`).
    let sem = StarlarkSemantics::parse("{x_enable_bzlmod=false, +enable_bzlmod=false, -enable_bzlmod=false}");
    assert_eq!(sem.enable_bzlmod, None);
    // The first *valid* occurrence wins.
    let sem = StarlarkSemantics::parse("{x_enable_bzlmod=false, enable_bzlmod=true, enable_bzlmod=false}");
    assert_eq!(sem.enable_bzlmod, Some(true));
    // `\b` after the value: `truex` is not a boolean, the next occurrence is used.
    let sem = StarlarkSemantics::parse("{enable_bzlmod=truex, enable_bzlmod=false}");
    assert_eq!(sem.enable_bzlmod, Some(false));
    assert_eq!(StarlarkSemantics::parse("enable_bzlmod=true").enable_bzlmod, Some(true));
    assert_eq!(StarlarkSemantics::parse("enable_bzlmod=").enable_bzlmod, None);
    assert_eq!(StarlarkSemantics::parse("enable_bzlmod").enable_bzlmod, None);
    // A list without `]` is not a list; a non-list value neither.
    assert_eq!(StarlarkSemantics::parse("{experimental_starlark_types=[//a, //b").types_allowed_paths, None);
    assert_eq!(StarlarkSemantics::parse("{experimental_starlark_types=true}").types_allowed_paths, None);
    // A prefix of another name does not match (`enable_workspace_x=` is not `enable_workspace=`).
    assert_eq!(StarlarkSemantics::parse("{enable_workspace_x=true}").enable_workspace, None);
    let all = StarlarkSemantics::parse(
        "StarlarkSemantics{experimental_starlark_type_syntax=true, incompatible_disallow_empty_glob=true, é=1}",
    );
    assert_eq!(all.type_syntax, Some(true));
    assert_eq!(all.disallow_empty_glob, Some(true));
}

#[test]
fn semantics_serde_round_trip() {
    let sem = StarlarkSemantics::parse(SEM_FLAGS);
    let json = serde_json::to_string(&sem).unwrap();
    assert_eq!(serde_json::from_str::<StarlarkSemantics>(&json).unwrap(), sem);
}

// ------------------------------------------------------------------------------------------------ bazel info

const INFO_820: &str = include_str!("../tests/data/recorded/bazel-8.2.0/ws-minimal/info.txt");
const INFO_750: &str = include_str!("../tests/data/recorded/bazel-7.5.0/ws-minimal/info.txt");
const INFO_933: &str = include_str!("../tests/data/recorded/bazel-9.3.3/ws-minimal/info.txt");

#[test]
fn info_recorded_820() {
    let i = parse_info(INFO_820).unwrap();
    assert_eq!(i.release, Some(v(8, 2, 0)));
    assert_eq!(i.execution_root, "$EXEC_ROOT");
    assert_eq!(i.output_base, "$OUTPUT_BASE");
    assert_eq!(i.workspace, "$WORKSPACE");
    assert_eq!(i.bazel_bin, "$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/bin");
    assert_eq!(i.bazel_testlogs, "$EXEC_ROOT/bazel-out/darwin_arm64-fastbuild/testlogs");
    assert_eq!(i.output_path, "$EXEC_ROOT/bazel-out");
    assert_eq!(i.semantics.raw, "StarlarkSemantics{internal_bazel_only_utf_8_byte_strings=true}");
    assert!(i.semantics.bzlmod(i.release.as_ref()));
    assert!(!i.semantics.workspace(i.release.as_ref()));
    assert_eq!(i.semantics.external_autoloads(i.release.as_ref()), s(&["rules_python", "rules_java", "rules_android"]));
    let json = serde_json::to_string(&i).unwrap();
    assert_eq!(serde_json::from_str::<BazelInfo>(&json).unwrap(), i);
}

#[test]
fn info_recorded_750_and_933() {
    let i7 = parse_info(INFO_750).unwrap();
    assert_eq!(i7.release, Some(v(7, 5, 0)));
    assert_eq!(i7.semantics.raw, "StarlarkSemantics{}");
    assert!(i7.semantics.bzlmod(i7.release.as_ref()) && i7.semantics.workspace(i7.release.as_ref()));
    assert!(i7.semantics.external_autoloads(i7.release.as_ref()).is_empty());
    let i9 = parse_info(INFO_933).unwrap();
    assert_eq!(i9.release, Some(v(9, 3, 3)));
    assert!(i9.semantics.bzlmod(i9.release.as_ref()) && !i9.semantics.workspace(i9.release.as_ref()));
    assert!(i9.semantics.external_autoloads(i9.release.as_ref()).is_empty());
}

#[test]
fn info_lenient_lines_and_required_keys() {
    let out = "WARNING: ignored\r\nrelease: development version\r\nexecution_root: /e\r\noutput_base: /o\r\n\
               workspace: /w x\r\nbad key: v\r\nworkspace: /w\r\n";
    let i = parse_info(out).unwrap();
    assert_eq!(i.release, None);
    assert_eq!((i.execution_root.as_str(), i.output_base.as_str(), i.workspace.as_str()), ("/e", "/o", "/w"));
    assert_eq!((i.bazel_bin.as_str(), i.bazel_testlogs.as_str(), i.output_path.as_str()), ("", "", ""));
    assert_eq!(i.semantics, StarlarkSemantics::default());
    let pre = parse_info("release: release 9.0.0rc2\nexecution_root: /e\noutput_base: /o\nworkspace: /w\n").unwrap();
    assert_eq!(pre.release.as_ref().map(|r| (r.major, r.minor, r.pre.clone())), Some((9, 0, Some("rc2".into()))));
    // A value may contain ": " itself (first separator splits).
    let colon = parse_info("execution_root: /a: b\noutput_base: /o\nworkspace: /w").unwrap();
    assert_eq!(colon.execution_root, "/a: b");
}

#[test]
fn info_missing_required_key_is_an_error() {
    let partial = include_str!("../tests/data/hand/info-partial.txt");
    assert!(matches!(parse_info(partial), Err(CliError::Parse(m)) if m.contains("execution_root")));
    assert!(parse_info("").is_err());
    assert!(matches!(
        parse_info("execution_root: /e\noutput_base: /o\n"),
        Err(CliError::Parse(m)) if m.contains("workspace")
    ));
}

#[test]
fn unsupported_versions_hg_texts() {
    assert_eq!(
        unsupported_version_message(&v(6, 5, 0)).as_deref(),
        Some("Bazel major version 6 is deprecated; the oldest supported version is 7.5.")
    );
    assert_eq!(
        unsupported_version_message(&v(7, 4, 1)).as_deref(),
        Some("Bazel-7 versions older than 7.5 are unsupported.")
    );
    assert_eq!(
        unsupported_version_message(&v(8, 1, 9)).as_deref(),
        Some("Bazel-8 versions older than 8.2 are unsupported.")
    );
    for ok in [v(7, 5, 0), v(7, 7, 1), v(8, 2, 0), v(8, 6, 0), v(9, 0, 0), v(10, 0, 0)] {
        assert_eq!(unsupported_version_message(&ok), None, "{ok:?}");
    }
    let rc = BazelVersion::parse("8.2.0rc1").unwrap();
    assert_eq!(unsupported_version_message(&rc), None);
}

#[test]
fn editor_version_sources() {
    let info = parse_info(INFO_820).unwrap();
    assert_eq!(editor_version(Some(&info), Some("7.5.0")), Some(v(8, 2, 0)));
    let no_release = BazelInfo { release: None, ..info };
    assert_eq!(editor_version(Some(&no_release), Some("7.5.0\n")), Some(v(7, 5, 0)));
    assert_eq!(editor_version(None, Some("\u{feff}  \n 8.2.1 \n9.0.0")), Some(v(8, 2, 1)));
    assert_eq!(editor_version(None, Some("8.4")), Some(v(8, 4, 0)));
    assert_eq!(editor_version(None, Some("8.2.x")), Some(v(8, 2, 0)));
    let rc = editor_version(None, Some("9.0.0rc2")).unwrap();
    assert_eq!((rc.major, rc.minor, rc.patch, rc.pre.as_deref()), (9, 0, 0, Some("rc2")));
    for none in ["latest", "8", "8.x", "last_green", "mycorp/8.2.0", "", "   ", ".8.2", "99999999999.1"] {
        assert_eq!(editor_version(None, Some(none)), None, "{none:?}");
    }
    assert_eq!(editor_version(None, None), None);
}

// ------------------------------------------------------------------------------------------------ program

#[test]
fn program_choice() {
    let both = |_: &str| true;
    let none = |_: &str| false;
    let only_bazelisk = |c: &str| c == "process:bazelisk";
    let only_bazel = |c: &str| c == "process:bazel";
    assert_eq!(choose_program("auto", &both), Some(Program::Bazel));
    assert_eq!(choose_program("auto", &only_bazelisk), Some(Program::Bazelisk));
    assert_eq!(choose_program("auto", &none), None);
    assert_eq!(choose_program("", &only_bazel), Some(Program::Bazel));
    assert_eq!(choose_program("weird", &only_bazelisk), Some(Program::Bazelisk));
    assert_eq!(choose_program("bazelisk", &both), Some(Program::Bazelisk));
    assert_eq!(choose_program(" bazelisk ", &both), Some(Program::Bazelisk));
    assert_eq!(choose_program("bazelisk", &only_bazel), None);
    assert_eq!(choose_program("bazel", &only_bazelisk), None);
    assert_eq!(Program::Bazel.capability(), "process:bazel");
    assert_eq!(Program::Bazelisk.capability(), "process:bazelisk");
    assert_eq!((Program::Bazel.name(), Program::Bazelisk.name()), ("bazel", "bazelisk"));
}

// ------------------------------------------------------------------------------------------------ status

#[test]
fn status_table() {
    use BazelStatus::*;
    let all =
        [Cmd::Build, Cmd::Test, Cmd::Coverage, Cmd::Run, Cmd::Query, Cmd::Aquery, Cmd::Mod, Cmd::Info, Cmd::Other];
    for cmd in all {
        assert_eq!(status_of(None, cmd), Killed);
        assert_eq!(status_of(Some(-1), cmd), Killed);
        assert_eq!(status_of(Some(-9), cmd), Killed);
        assert_eq!(status_of(Some(0), cmd), Success);
        assert_eq!(status_of(Some(1), cmd), BuildError);
        assert_eq!(status_of(Some(2), cmd), BadCommandLine);
        assert_eq!(status_of(Some(4), cmd), NoTests);
        assert_eq!(status_of(Some(8), cmd), Cancelled);
        assert_eq!(status_of(Some(9), cmd), LockHeld);
        assert_eq!(status_of(Some(33), cmd), Oom);
        assert_eq!(status_of(Some(39), cmd), RemoteCacheEvicted);
        for fatal in [36, 37, 38, 45, 5, 7, 34, 35, 47, 137, 255] {
            assert_eq!(status_of(Some(fatal), cmd), Fatal, "{fatal} {cmd:?}");
        }
        let three = status_of(Some(3), cmd);
        let expected = if matches!(cmd, Cmd::Test | Cmd::Coverage) { TestsFailed } else { QueryPartial };
        assert_eq!(three, expected, "{cmd:?}");
    }
}

#[test]
fn usable_statuses() {
    use BazelStatus::*;
    for st in [Success, QueryPartial, NoTests] {
        assert!(is_usable(st));
    }
    for st in [TestsFailed, BuildError, BadCommandLine, Cancelled, LockHeld, Oom, RemoteCacheEvicted, Fatal, Killed] {
        assert!(!is_usable(st), "{st:?}");
    }
}

#[test]
fn cmd_from_word_and_invocation() {
    assert_eq!(Cmd::from_word("build"), Cmd::Build);
    assert_eq!(Cmd::from_word("test"), Cmd::Test);
    assert_eq!(Cmd::from_word("coverage"), Cmd::Coverage);
    assert_eq!(Cmd::from_word("run"), Cmd::Run);
    assert_eq!(Cmd::from_word("query"), Cmd::Query);
    assert_eq!(Cmd::from_word("cquery"), Cmd::Query);
    assert_eq!(Cmd::from_word("aquery"), Cmd::Aquery);
    assert_eq!(Cmd::from_word("mod"), Cmd::Mod);
    assert_eq!(Cmd::from_word("info"), Cmd::Info);
    assert_eq!(Cmd::from_word("shutdown"), Cmd::Other);
    assert_eq!(info().cmd(), Cmd::Info);
    assert_eq!(query("/q", QueryOutput::Label, false, true, &[]).cmd(), Cmd::Query);
    assert_eq!(mod_graph_json().cmd(), Cmd::Mod);
    assert_eq!(Invocation::default().cmd(), Cmd::Other);
}

// ------------------------------------------------------------------------------------------------ validation, targets

#[test]
fn validate_limits() {
    let ok = Invocation {
        startup: s(&["--noblock_for_lock"]),
        args: vec!["x".repeat(MAX_ARG_BYTES); 255],
        ..Default::default()
    };
    assert_eq!(validate(&ok), Ok(()));
    let mut too_many = ok.clone();
    too_many.args.push("y".into());
    assert_eq!(validate(&too_many), Err(CliError::TooManyArgs));
    let mut too_long = ok;
    if let Some(a) = too_long.args.get_mut(3) {
        a.push('z');
    }
    // Index into argv: 1 startup option + args[3].
    assert_eq!(validate(&too_long), Err(CliError::ArgTooLong(4)));
    // Bytes, not chars.
    let utf8 = Invocation { args: vec!["é".repeat(MAX_ARG_BYTES / 2 + 1)], ..Default::default() };
    assert_eq!(validate(&utf8), Err(CliError::ArgTooLong(0)));
    assert_eq!(CliError::ArgTooLong(4).to_string(), "argument 4 is longer than 4096 bytes");
    assert_eq!(CliError::TooManyArgs.to_string(), "more than 256 arguments");
}

#[test]
fn targets_spill_switches_above_200() {
    let pats = |n: usize| (0..n).map(|i| format!("//p:t{i}")).collect::<Vec<_>>();
    assert_eq!(Targets::spill(vec![], "/d/targets-h.txt"), (Targets::None, None));
    let (t, f) = Targets::spill(pats(200), "/d/targets-h.txt");
    assert_eq!((t, f), (Targets::Inline(pats(200)), None));
    let (t, f) = Targets::spill(pats(201), "/d/targets-h.txt");
    assert_eq!(t, Targets::PatternFile("/d/targets-h.txt".into()));
    let (path, contents) = f.unwrap();
    assert_eq!(path, "/d/targets-h.txt");
    assert_eq!(contents.lines().count(), 201);
    assert!(contents.starts_with("//p:t0\n//p:t1\n") && contents.ends_with("//p:t200\n"));
    // Through a builder: the invocation stays valid and carries the file to write.
    let (t, f) = Targets::spill(pats(1000), "/d/targets-h.txt");
    let inv = build(&common(), t, "/d/bep.json", false).unwrap().with_pattern_file(f);
    assert_eq!(inv.args.last().map(String::as_str), Some("--target_pattern_file=/d/targets-h.txt"));
    assert_eq!(
        inv.pattern_file.as_ref().map(|(p, c)| (p.as_str(), c.lines().count())),
        Some(("/d/targets-h.txt", 1000))
    );
    // Inline lists beyond the host limit are rejected instead of silently truncated.
    assert_eq!(build(&common(), Targets::Inline(pats(300)), "", false), Err(CliError::TooManyArgs));
}

// ------------------------------------------------------------------------------------------------ builders

#[test]
fn info_argv() {
    let inv = info();
    assert!(inv.startup.is_empty() && inv.pattern_file.is_none());
    assert_eq!(
        inv.argv(),
        s(&[
            "info",
            "release",
            "execution_root",
            "output_base",
            "workspace",
            "bazel-bin",
            "bazel-testlogs",
            "output_path",
            "starlark-semantics"
        ])
    );
}

#[test]
fn probe_argv_order() {
    let c = Common {
        sync_flags: s(&["--define=s=1"]),
        build_flags: s(&["--config=ci"]),
        debug_flags: s(&["-c", "dbg"]),
        user_flags: s(&["--user"]),
        color: true,
        ..common()
    };
    assert_eq!(
        options_probe(&c, "/d/bep-probe-h.json").argv(),
        s(&[
            "build",
            "--tool_tag=gleisdreieck:0.1.0",
            "--nobuild",
            "--define=s=1",
            "--curses=no",
            "--color=no",
            "--noprogress_in_terminal_title",
            "--config=ci",
            "--build_event_json_file=/d/bep-probe-h.json",
            BEP_UPLOAD_WAIT,
        ])
    );
}

#[test]
fn effective_options_from_cmd_line() {
    let cmd = s(&[
        "--enable_platform_specific_config",
        "--build_tag_filters=-slow",
        "--remote_download_outputs=toplevel",
        "--nobuild",
        "--build_tag_filters=-slow,-flaky",
        "--remote_download_minimal",
    ]);
    let eff = parse_effective_options(&cmd);
    assert_eq!(eff.build_tag_filters.as_deref(), Some("-slow,-flaky"));
    assert_eq!(eff.remote_download_outputs.as_deref(), Some("minimal"));
    assert_eq!(parse_effective_options(&[]), EffectiveOptions::default());
    let two_args = parse_effective_options(&s(&["--build_tag_filters", "-x", "--remote_download_outputs", "all"]));
    assert_eq!(two_args.build_tag_filters.as_deref(), Some("-x"));
    assert_eq!(two_args.remote_download_outputs.as_deref(), Some("all"));
    let regex_only = parse_effective_options(&s(&[r"--remote_download_regex=.*\.jar", "--remote_download_toplevel"]));
    assert_eq!(regex_only.remote_download_outputs.as_deref(), Some("toplevel"));
    // A dangling `--build_tag_filters` without value is ignored.
    assert_eq!(parse_effective_options(&s(&["--build_tag_filters"])).build_tag_filters, None);
}

const ASPECT: &str = "//.bazelbsp/config:aspect.bzl%intellij_aspect";

#[test]
fn sync_build_plain_matches_design_order() {
    let inv = sync_build(
        &common(),
        &EffectiveOptions::default(),
        &v(8, 2, 0),
        ASPECT,
        &["intellij-info"],
        false,
        Targets::PatternFile("/d/targets-h.txt".into()),
        "/d/bep-h-0.json",
    )
    .unwrap();
    assert_eq!(
        inv.argv(),
        s(&[
            "build",
            "--tool_tag=gleisdreieck:0.1.0",
            "--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect",
            "--output_groups=intellij-info",
            "--keep_going",
            "--norun_validations",
            "--skip_incompatible_explicit_targets",
            "--build_tag_filters=-no-ide",
            "--curses=no",
            "--color=no",
            "--noprogress_in_terminal_title",
            r"--remote_download_regex=.*\.intellij-info\.txt$",
            "--build_event_json_file=/d/bep-h-0.json",
            BEP_UPLOAD_WAIT,
            "--target_pattern_file=/d/targets-h.txt",
        ])
    );
    assert!(inv.pattern_file.is_none());
}

#[test]
fn sync_build_flags_merge_and_manual() {
    let c = Common {
        sync_flags: s(&["--define=a=1", "--build_tag_filters=-from_sync"]),
        build_flags: s(&["--config=x", "--build_tag_filters=-from_build", "--remote_download_minimal"]),
        color: true,
        ..common()
    };
    let eff = EffectiveOptions { build_tag_filters: Some("-from_probe".into()), remote_download_outputs: None };
    let inv = sync_build(
        &c,
        &eff,
        &v(7, 5, 0),
        ASPECT,
        &["intellij-info", "intellij-build"],
        true,
        Targets::Inline(s(&["//...", "-//broken/..."])),
        "/d/b.json",
    )
    .unwrap();
    assert_eq!(
        inv.argv(),
        s(&[
            "build",
            "--tool_tag=gleisdreieck:0.1.0",
            "--aspects=//.bazelbsp/config:aspect.bzl%intellij_aspect",
            "--output_groups=intellij-info,intellij-build",
            "--keep_going",
            "--norun_validations",
            "--skip_incompatible_explicit_targets",
            "--build_manual_tests",
            "--define=a=1",
            "--build_tag_filters=-from_build,-no-ide",
            "--curses=no",
            "--color=no",
            "--noprogress_in_terminal_title",
            "--config=x",
            "--remote_download_minimal",
            r"--remote_download_regex=.*\.intellij-info\.txt$",
            "--remote_download_outputs=toplevel",
            "--build_event_json_file=/d/b.json",
            BEP_UPLOAD_WAIT,
            "--",
            "//...",
            "-//broken/...",
        ])
    );
}

#[test]
fn sync_build_tag_filter_sources() {
    let run = |c: &Common, eff: &EffectiveOptions| {
        let inv = sync_build(c, eff, &v(9, 0, 0), ASPECT, &["intellij-info"], false, Targets::None, "").unwrap();
        let tags: Vec<String> = inv.args.iter().filter(|a| a.starts_with("--build_tag_filters")).cloned().collect();
        let toplevel = inv.args.iter().filter(|a| *a == "--remote_download_outputs=toplevel").count();
        (tags, toplevel, inv)
    };
    // From the probe.
    let eff =
        EffectiveOptions { build_tag_filters: Some("-slow".into()), remote_download_outputs: Some("minimal".into()) };
    let (tags, toplevel, inv) = run(&common(), &eff);
    assert_eq!(tags, s(&["--build_tag_filters=-slow,-no-ide"]));
    assert_eq!(toplevel, 1);
    assert!(!inv.args.iter().any(|a| a.starts_with("--build_event_json_file")), "no BEP flags without a path");
    assert!(!inv.args.iter().any(|a| a == "--"), "no targets");
    // From sync_flags (two-argument form) over the probe; build_flags' `toplevel` beats the probe's `minimal`.
    let c = Common {
        sync_flags: s(&["--build_tag_filters", "-sync"]),
        build_flags: s(&["--remote_download_outputs=toplevel"]),
        ..common()
    };
    let (tags, toplevel, inv) = run(&c, &eff);
    assert_eq!(tags, s(&["--build_tag_filters=-sync,-no-ide"]));
    assert!(!inv.args.iter().any(|a| a == "-sync"), "the two-argument form is removed completely");
    assert_eq!(toplevel, 1, "only the user's own flag, nothing added");
    // Empty / whitespace existing values do not produce a leading comma.
    let blank = EffectiveOptions { build_tag_filters: Some(" ".into()), remote_download_outputs: Some("all".into()) };
    let (tags, toplevel, _) = run(&common(), &blank);
    assert_eq!((tags, toplevel), (s(&["--build_tag_filters=-no-ide"]), 0));
    let trailing = EffectiveOptions { build_tag_filters: Some("a,".into()), ..Default::default() };
    assert_eq!(run(&common(), &trailing).0, s(&["--build_tag_filters=a,-no-ide"]));
}

#[test]
fn sync_build_remote_regex_only_from_7() {
    let has_regex = |ver: BazelVersion| {
        sync_build(&common(), &EffectiveOptions::default(), &ver, ASPECT, &[], false, Targets::None, "")
            .unwrap()
            .args
            .iter()
            .any(|a| a.starts_with("--remote_download_regex="))
    };
    assert!(!has_regex(v(6, 5, 0)));
    assert!(has_regex(v(7, 0, 0)));
    assert!(has_regex(v(9, 3, 3)));
    // No output groups → no `--output_groups=` flag.
    let inv = sync_build(&common(), &EffectiveOptions::default(), &v(8, 2, 0), ASPECT, &[], false, Targets::None, "")
        .unwrap();
    assert!(!inv.args.iter().any(|a| a.starts_with("--output_groups")));
    // Minimal below 7 still gets `toplevel` (HG adds it regardless of the version).
    let eff = EffectiveOptions { remote_download_outputs: Some("minimal".into()), ..Default::default() };
    let old = sync_build(&common(), &eff, &v(6, 5, 0), ASPECT, &[], false, Targets::None, "").unwrap();
    assert!(old.args.iter().any(|a| a == "--remote_download_outputs=toplevel"));
}

#[test]
fn sync_build_validates() {
    let huge = "x".repeat(MAX_ARG_BYTES);
    let r = sync_build(&common(), &EffectiveOptions::default(), &v(8, 2, 0), &huge, &[], false, Targets::None, "");
    assert_eq!(r, Err(CliError::ArgTooLong(2)));
}

#[test]
fn build_argv_order() {
    let c = Common {
        build_flags: s(&["--config=b"]),
        debug_flags: s(&["--compilation_mode=dbg"]),
        user_flags: s(&["--user=1"]),
        sync_flags: s(&["--never_in_build"]),
        ..common()
    };
    let inv = build(&c, Targets::PatternFile("/d/targets-h.txt".into()), "/d/bep-h-1.json", true).unwrap();
    assert_eq!(
        inv.argv(),
        s(&[
            "build",
            "--tool_tag=gleisdreieck:0.1.0",
            "--keep_going",
            "--curses=no",
            "--color=no",
            "--noprogress_in_terminal_title",
            "--config=b",
            "--compilation_mode=dbg",
            "--user=1",
            "--build_event_json_file=/d/bep-h-1.json",
            BEP_UPLOAD_WAIT,
            "--target_pattern_file=/d/targets-h.txt",
        ])
    );
    let no_debug = build(&Common { color: true, ..c }, Targets::Inline(s(&["//a:b"])), "", false).unwrap();
    assert_eq!(
        no_debug.argv(),
        s(&[
            "build",
            "--tool_tag=gleisdreieck:0.1.0",
            "--keep_going",
            "--curses=no",
            "--color=yes",
            "--noprogress_in_terminal_title",
            "--config=b",
            "--user=1",
            "--",
            "//a:b",
        ])
    );
    // Empty tool tag → no flag; an already prefixed tag is not doubled.
    let bare = build(&Common::default(), Targets::None, "", false).unwrap();
    assert_eq!(
        bare.argv(),
        s(&["build", "--keep_going", "--curses=no", "--color=no", "--noprogress_in_terminal_title"])
    );
    let prefixed = Common { tool_tag: "--tool_tag=x:1".into(), ..Common::default() };
    assert_eq!(
        build(&prefixed, Targets::None, "", false).unwrap().args.get(1).map(String::as_str),
        Some("--tool_tag=x:1")
    );
}

#[test]
fn query_argv_and_noblock_startup() {
    let inv = query("/d/query-h.txt", QueryOutput::LabelKind, false, true, &s(&["--consistent_labels"]));
    assert_eq!(inv.startup, s(&["--noblock_for_lock"]));
    assert_eq!(
        inv.argv(),
        s(&[
            "--noblock_for_lock",
            "query",
            "--query_file=/d/query-h.txt",
            "--output=label_kind",
            "--consistent_labels"
        ])
    );
    let plain = query("/q", QueryOutput::Label, true, false, &[]);
    assert_eq!(plain.argv(), s(&["query", "--query_file=/q", "--output=label", "--keep_going"]));
    assert_eq!(QueryOutput::StreamedJsonProto.as_str(), "streamed_jsonproto");
}

#[test]
fn quick_sync_query_argv() {
    assert_eq!(
        quick_sync_query("$DATA/query.txt").argv(),
        s(&[
            "query",
            "--query_file=$DATA/query.txt",
            "--output=streamed_jsonproto",
            "--keep_going",
            "--consistent_labels",
            "--proto:output_rule_attrs=name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,\
             imports,importpath,embed,generator_name",
            "--proto:default_values=false",
            "--noproto:rule_inputs_and_outputs",
        ])
    );
}

#[test]
fn quick_sync_expression_forms() {
    // The exact recorded expression (fixtures/recorded/bazel-8.2.0/ws-multilang/query-expr.txt).
    let recorded = include_str!("../tests/data/recorded/bazel-8.2.0/ws-multilang/query-expr.txt");
    assert_eq!(quick_sync_expression("\"//...\" - \"//broken/...\"", "", false), recorded.trim_end());
    assert_eq!(
        quick_sync_expression(" \"//a/...\" ", "sub/", true),
        "attr(\"tags\", \"^((?!no-ide).)*$\", kind(rule, \"//a/...\")) - \"//sub/.bazelbsp/...\""
    );
    for prefix in ["sub", "/sub/", "sub/"] {
        assert!(quick_sync_expression("\"//x\"", prefix, false).ends_with(" - \"//sub/.bazelbsp/...\""), "{prefix}");
    }
    assert!(quick_sync_expression("\"//x\"", "/", false).ends_with(" - \"//.bazelbsp/...\""));
}

#[test]
fn expected_bazelbsp_skip_line() {
    let line = "ERROR: Skipping '//.bazelbsp/...': no targets found beneath '.bazelbsp'";
    assert!(is_expected_bazelbsp_skip(line, ""));
    assert!(is_expected_bazelbsp_skip(
        "\u{1b}[31m\u{1b}[1mERROR: \u{1b}[0mSkipping '//.bazelbsp/...': no targets found beneath '.bazelbsp'",
        ""
    ));
    assert!(!is_expected_bazelbsp_skip(line, "sub/"));
    assert!(is_expected_bazelbsp_skip(
        "ERROR: Skipping '//sub/.bazelbsp/...': no targets found beneath 'sub/.bazelbsp'",
        "sub"
    ));
    assert!(!is_expected_bazelbsp_skip("ERROR: Skipping '//app/...': no targets found beneath 'app'", ""));
    assert!(!is_expected_bazelbsp_skip("INFO: Skipping '//.bazelbsp/...': no targets found beneath", ""));
}

#[test]
fn busy_lock_lines() {
    assert!(is_busy_lock_line("Another command (pid=67809) is running. Exiting immediately."));
    assert!(is_busy_lock_line(
        "Another command (pid=67908) is running. Waiting for it to complete on the server (server_pid=64956)..."
    ));
    assert!(is_busy_lock_line("Another command is running (pid = 1)"));
    assert!(!is_busy_lock_line("INFO: Analyzed 15 targets"));
}

#[test]
fn cquery_aquery_run_argv() {
    let c = Common { build_flags: s(&["--config=b"]), sync_flags: s(&["--s"]), user_flags: s(&["--u"]), ..common() };
    assert_eq!(
        cquery_files(&c, "/d/q.txt").argv(),
        s(&[
            "cquery",
            "--tool_tag=gleisdreieck:0.1.0",
            "--query_file=/d/q.txt",
            "--output=files",
            "--keep_going",
            "--curses=no",
            "--color=no",
            "--noprogress_in_terminal_title",
            "--config=b",
        ])
    );
    assert_eq!(
        aquery_cpp_compile(&c, "/d/q.txt").argv(),
        s(&[
            "aquery",
            "--tool_tag=gleisdreieck:0.1.0",
            "--query_file=/d/q.txt",
            "--output=jsonproto",
            "--include_commandline",
            "--noinclude_artifacts",
            "--keep_going",
            "--curses=no",
            "--color=no",
            "--noprogress_in_terminal_title",
            "--config=b",
        ])
    );
    assert_eq!(
        run_label(&c, "//:gazelle", &s(&["update", "-mode=fix"])).argv(),
        s(&[
            "run",
            "--tool_tag=gleisdreieck:0.1.0",
            "--curses=no",
            "--color=no",
            "--noprogress_in_terminal_title",
            "--config=b",
            "//:gazelle",
            "--",
            "update",
            "-mode=fix",
        ])
    );
    assert_eq!(run_label(&c, "//:gazelle", &[]).args.last().map(String::as_str), Some("//:gazelle"));
}

#[test]
fn mod_argv() {
    assert_eq!(mod_dump_repo_mapping(&[""]).argv(), s(&["mod", "dump_repo_mapping", ""]));
    assert_eq!(
        mod_dump_repo_mapping(&["", "rules_kotlin+", "bazel_tools"]).argv(),
        s(&["mod", "dump_repo_mapping", "", "rules_kotlin+", "bazel_tools"]),
        "request order is kept: the output is zipped with it"
    );
    assert_eq!(mod_graph_json().argv(), s(&["mod", "graph", "--output=json"]));
    let names = s(&["@@rules_python+", "@@rules_java+", "@@rules_java+", "@mylib"]);
    assert_eq!(
        mod_show_repo(&names, false).argv(),
        s(&["mod", "show_repo", "@@rules_java+", "@@rules_python+", "@mylib"])
    );
    assert_eq!(
        mod_show_repo(&names, true).argv(),
        s(&["mod", "show_repo", "--output=streamed_jsonproto", "@@rules_java+", "@@rules_python+", "@mylib"])
    );
    assert_eq!(
        workspace_external_query().argv(),
        s(&[
            "query",
            "//external:*",
            "--output=streamed_jsonproto",
            "--order_output=no",
            "--proto:output_rule_attrs=name,generator_function",
        ])
    );
}

#[test]
fn show_repo_batches_respect_the_argument_limit() {
    assert!(mod_show_repo_batches(&[], true).is_empty());
    let names: Vec<String> = (0..600).rev().map(|i| format!("@@repo{i:04}+")).chain(["@@repo0001+".into()]).collect();
    let batches = mod_show_repo_batches(&names, true);
    assert_eq!(batches.len(), 3);
    let total: usize = batches.iter().map(|b| b.args.len() - 3).sum();
    assert_eq!(total, 600, "duplicates removed");
    for b in &batches {
        assert_eq!(validate(b), Ok(()));
        assert!(b.args.len() <= MAX_ARGS);
    }
    assert_eq!(batches.first().and_then(|b| b.args.get(3)).map(String::as_str), Some("@@repo0000+"));
    assert_eq!(batches.last().and_then(|b| b.args.last()).map(String::as_str), Some("@@repo0599+"));
}
