//! WP11c model requests: ownership cases (ours / user / absent), S10 of a recorded sync, `WriteModel`,
//! `ApplyIdeSettings` (+ preview) and `AddGitignore`.

use super::*;
use crate::build::testkit::*;
use crate::fake::{FAKE_OUTPUT_BASE, FakeIo};
use crate::{Effect, Request, Settings};
use gd_sync::snapshot::Outcome;

const ALL: Want = Want { eclipse: true, pyright: true, explicit: false };
const EXPLICIT: Want = Want { eclipse: true, pyright: true, explicit: true };

fn write(io: &mut FakeIo, meta: &mut Meta, want: Want) -> WriteReport {
    write_files(io, ROOT, meta, &sample_model(), "", want)
}

/// Drops every ownership record of `rel` (plugin storage and the shared `.bazelbsp/model-files.json`).
fn forget(io: &mut FakeIo, meta: &mut Meta, rel: &str) {
    meta.written.remove(rel);
    let mut shared = io.project_file(ROOT, ledger::FILE).map(ledger::parse).unwrap_or_default();
    shared.remove(rel);
    io.add_project_file(ROOT, ledger::FILE, &ledger::render(&shared));
}

fn project_writes(io: &FakeIo) -> Vec<String> {
    io.write_log().iter().filter(|(k, _)| k == "project").map(|(_, n)| n.clone()).collect()
}

// ---- ownership (acceptance: ours / user / absent) ---------------------------------------------------------------

#[test]
fn absent_files_are_written_and_recorded() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    let rep = write(&mut io, &mut meta, ALL);
    assert_eq!(rep.written, vec![DOT_PROJECT, DOT_CLASSPATH, JDT_PREFS, PYRIGHT, PROJECT_STRUCTURE]);
    assert!(rep.user_owned.is_empty() && rep.errors.is_empty());
    for f in [DOT_PROJECT, DOT_CLASSPATH, JDT_PREFS, PYRIGHT, PROJECT_STRUCTURE] {
        let text = io.project_file(ROOT, f).unwrap();
        assert_eq!(meta.written.get(f), Some(&content_hash(text)), "{f}");
    }
    let cp = io.project_file(ROOT, DOT_CLASSPATH).unwrap();
    assert!(cp.contains(r#"<classpathentry kind="src" path="app/src/main/java"/>"#), "{cp}");
    assert!(cp.contains("guava.jar") && cp.contains("sourcepath="), "{cp}");
    // The default JRE (the IDE binds it to the project JDK); the level is in the JDT preferences.
    assert!(cp.contains(r#"<classpathentry kind="con" path="org.eclipse.jdt.launching.JRE_CONTAINER"/>"#), "{cp}");
    assert!(!cp.contains("JavaSE-"), "{cp}");
    let prefs = io.project_file(ROOT, JDT_PREFS).unwrap();
    assert!(prefs.contains("org.eclipse.jdt.core.builder.resourceCopyExclusionFilter=*"), "{prefs}");
    assert!(prefs.contains("org.eclipse.jdt.core.compiler.compliance=21"), "{prefs}");
    let project = io.project_file(ROOT, DOT_PROJECT).unwrap();
    assert!(project.contains("<name>ws</name>"), "the project directory's name: {project}");
    let py = io.project_file(ROOT, PYRIGHT).unwrap();
    assert!(py.contains("python/libs"), "{py}");
    // The Project Structure hand-over (API 1.24): the source roots, the libraries with their source jars, a module.
    let ps =
        gd_model_writers::project_structure::Contribution::parse(io.project_file(ROOT, PROJECT_STRUCTURE).unwrap())
            .unwrap();
    assert!(ps.source_roots.iter().any(|r| r == "app/src/main/java"), "{ps:?}");
    assert!(ps.source_roots.iter().any(|r| r == "python/libs"), "{ps:?}");
    let guava = ps.libraries.iter().find(|l| l.classes[0].ends_with("guava.jar")).expect("guava");
    assert_eq!(guava.sources.len(), 1, "{guava:?}");
}

#[test]
fn our_files_are_rewritten_only_when_the_model_changes() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    write(&mut io, &mut meta, ALL);
    let n = project_writes(&io).len();
    // Same model: nothing rewritten (no file-watcher churn), hashes kept.
    let rep = write(&mut io, &mut meta, ALL);
    assert_eq!(rep.unchanged, vec![DOT_PROJECT, DOT_CLASSPATH, JDT_PREFS, PYRIGHT, PROJECT_STRUCTURE]);
    assert_eq!(project_writes(&io).len(), n);
    // A changed model rewrites our files.
    let mut m = sample_model();
    m.python.as_mut().unwrap().extra_paths.push("more".into());
    let rep = write_files(&mut io, ROOT, &mut meta, &m, "", ALL);
    assert_eq!(rep.written, vec![PYRIGHT, PROJECT_STRUCTURE], "the Python root is a source root");
    assert!(io.project_file(ROOT, PYRIGHT).unwrap().contains("more"));
}

#[test]
fn user_files_are_left_alone_by_the_sync() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    write(&mut io, &mut meta, ALL);
    // The user's own classpath (no generated mark) and pyright config; a hand-written .project without our record.
    io.add_project_file(ROOT, DOT_CLASSPATH, "<classpath><!-- mine --></classpath>\n");
    io.add_project_file(ROOT, PYRIGHT, "{\"typeCheckingMode\": \"strict\"}\n");
    io.add_project_file(ROOT, DOT_PROJECT, "<projectDescription><name>mine</name></projectDescription>\n");
    forget(&mut io, &mut meta, DOT_PROJECT);
    let before = io.write_log().len();
    let rep = write(&mut io, &mut meta, ALL);
    assert_eq!(rep.user_owned, vec![DOT_PROJECT, DOT_CLASSPATH, PYRIGHT]);
    assert_eq!(rep.edited, vec![DOT_CLASSPATH, PYRIGHT], ".project has no record: the user's own");
    assert!(rep.written.is_empty());
    assert_eq!(io.write_log().len(), before, "nothing written");
    assert_eq!(io.project_file(ROOT, PYRIGHT), Some("{\"typeCheckingMode\": \"strict\"}\n"));
}

/// The `<filter>` element jdtls adds to `.project` at every start (Eclipse formatting, timestamp id; 253 bytes).
const JDTLS_FILTER: &str = "\t\t<filter>\n\t\t\t<id>1765061628311</id>\n\t\t\t<name></name>\n\t\t\t<type>26</type>\n\t\t\t<matcher>\n\t\t\t\t<id>org.eclipse.core.resources.regexFilterMatcher</id>\n\t\t\t\t<arguments>node_modules|\\.git|__CREATED_BY_JAVA_LANGUAGE_SERVER__</arguments>\n\t\t\t</matcher>\n\t\t</filter>\n";

/// What jdtls does to our `.project`: its filter is inserted into `<filteredResources>`.
fn jdtls_rewrite(ours: &str) -> String {
    let at = ours.find("\t</filteredResources>").unwrap();
    let (head, tail) = ours.split_at(at);
    format!("{head}{JDTLS_FILTER}{tail}")
}

/// Runtime finding (m3-model): jdtls rewrote `.project` at every start, so every later sync found it "edited outside
/// the plugin" and warned. Its own filter is now ignored by the ownership check and kept on rewrites.
#[test]
fn jdtls_filter_in_dot_project_keeps_it_ours() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    write(&mut io, &mut meta, ALL);
    let ours = io.project_file(ROOT, DOT_PROJECT).unwrap().to_string();
    let touched = jdtls_rewrite(&ours);
    assert_eq!(touched.len() - ours.len(), 253, "the size jdtls adds in the runtime report");
    io.add_project_file(ROOT, DOT_PROJECT, &touched);
    let n = project_writes(&io).len();
    let rep = write(&mut io, &mut meta, ALL);
    assert!(rep.user_owned.is_empty(), "{rep:?}");
    assert!(rep.unchanged.contains(&DOT_PROJECT.to_string()), "{rep:?}");
    assert_eq!(project_writes(&io).len(), n, "not rewritten (jdtls would only add its filter again)");
    assert_eq!(io.project_file(ROOT, DOT_PROJECT), Some(touched.as_str()));

    // A rewrite (new project content: the directory was renamed) keeps jdtls' filter, and the result is still ours.
    let old_text = gd_model_writers::eclipse_project("old");
    let mut renamed_meta = Meta::new("/other/renamed");
    renamed_meta.written.insert(DOT_PROJECT.into(), content_hash(&old_text));
    io.add_project_file("/other/renamed", DOT_PROJECT, &jdtls_rewrite(&old_text));
    let mut m = sample_model();
    m.python = None;
    let rep = write_files(&mut io, "/other/renamed", &mut renamed_meta, &m, "", ALL);
    assert!(rep.written.contains(&DOT_PROJECT.to_string()), "{rep:?}");
    let written = io.project_file("/other/renamed", DOT_PROJECT).unwrap().to_string();
    assert!(written.contains("<name>renamed</name>") && written.contains(JDTLS_FILTER), "{written}");
    assert_eq!(split_jdtls_filters(&written).0, gd_model_writers::eclipse_project("renamed"));
    let rep = write_files(&mut io, "/other/renamed", &mut renamed_meta, &m, "", ALL);
    assert!(rep.unchanged.contains(&DOT_PROJECT.to_string()), "ours after the rewrite: {rep:?}");

    // Another edit (the mark still there) after our recorded write is the user's: kept by every sync, with the way
    // back in the log; deleting the file hands it back.
    let edited = touched.replace("javanature", "javanature-x");
    io.add_project_file(ROOT, DOT_PROJECT, &edited);
    let rep = write(&mut io, &mut meta, ALL);
    assert_eq!((rep.user_owned.clone(), rep.edited.clone()), (vec![DOT_PROJECT.into()], vec![DOT_PROJECT.into()]));
    assert_eq!(io.project_file(ROOT, DOT_PROJECT), Some(edited.as_str()));
    assert!(rep.log_lines().iter().any(|l| l.contains(gd_model_writers::HAND_BACK)), "{:?}", rep.log_lines());
    io.remove_project_file(ROOT, DOT_PROJECT);
    let rep = write(&mut io, &mut meta, ALL);
    assert!(rep.written.contains(&DOT_PROJECT.to_string()), "{rep:?}");
    // No record anywhere: the full mark adopts it; without the mark it is the user's.
    let marked = io.project_file(ROOT, DOT_PROJECT).unwrap().to_string();
    forget(&mut io, &mut meta, DOT_PROJECT);
    io.add_project_file(ROOT, DOT_PROJECT, &marked.replace("javanature", "javanature-x"));
    let rep = write(&mut io, &mut meta, ALL);
    assert_eq!(rep.adopted, vec![DOT_PROJECT]);
    assert!(rep.user_owned.is_empty() && rep.written.contains(&DOT_PROJECT.to_string()), "{rep:?}");
    let unmarked: String =
        marked.lines().filter(|l| !l.contains(gd_model_writers::GENERATED_MARK)).map(|l| format!("{l}\n")).collect();
    forget(&mut io, &mut meta, DOT_PROJECT);
    io.add_project_file(ROOT, DOT_PROJECT, &unmarked.replace("javanature", "javanature-x"));
    let rep = write(&mut io, &mut meta, ALL);
    assert_eq!(rep.user_owned, vec![DOT_PROJECT]);
    assert!(rep.edited.is_empty(), "{rep:?}");
}

#[test]
fn jdtls_filters_are_split_off_and_put_back() {
    // A `.project` without `<filteredResources>`: jdtls creates the block, which is removed with its filter.
    let plain = "<projectDescription>\n\t<name>x</name>\n</projectDescription>\n";
    let touched = format!(
        "<projectDescription>\n\t<name>x</name>\n\t<filteredResources>\n{JDTLS_FILTER}\t</filteredResources>\n</projectDescription>\n"
    );
    let (stripped, removed) = split_jdtls_filters(&touched);
    assert_eq!(stripped, plain);
    assert_eq!(removed, vec![JDTLS_FILTER.to_string()]);
    // Other filters stay.
    let ours = gd_model_writers::eclipse_project("ws");
    assert_eq!(split_jdtls_filters(&ours), (ours.clone(), Vec::new()));
    let (back, removed) = split_jdtls_filters(&jdtls_rewrite(&ours));
    assert_eq!(back, ours);
    assert_eq!(with_jdtls_filters(&ours, &removed), jdtls_rewrite(&ours));
    // No `<filteredResources>` in the new text: nothing to put back into.
    assert_eq!(with_jdtls_filters(plain, &removed), plain);
}

#[test]
fn explicit_request_merges_pyright_and_replaces_only_marked_eclipse_files() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    write(&mut io, &mut meta, ALL);
    // Our classpath, edited by the user → replaced (handed back); a hand-written .project (no record, no mark) → kept;
    // a user pyrightconfig → merged, user keys kept.
    let edited = io.project_file(ROOT, DOT_CLASSPATH).unwrap().replace("</classpath>", "<!-- x --></classpath>");
    io.add_project_file(ROOT, DOT_CLASSPATH, &edited);
    io.add_project_file(ROOT, DOT_PROJECT, "<projectDescription><name>mine</name></projectDescription>\n");
    forget(&mut io, &mut meta, DOT_PROJECT);
    io.add_project_file(
        ROOT,
        PYRIGHT,
        "{\n  // comment\n  \"typeCheckingMode\": \"strict\",\n  \"extraPaths\": [\"own\"]\n}\n",
    );
    let rep = write(&mut io, &mut meta, EXPLICIT);
    assert_eq!(rep.written, vec![DOT_CLASSPATH, PYRIGHT]);
    assert_eq!(rep.user_owned, vec![DOT_PROJECT]);
    assert!(!io.project_file(ROOT, DOT_CLASSPATH).unwrap().contains("<!-- x -->"));
    let py = io.project_file(ROOT, PYRIGHT).unwrap();
    assert!(py.contains("typeCheckingMode") && py.contains("\"own\"") && py.contains("python/libs"), "{py}");
    // The merged file stays the user's: the next automatic write leaves it (and the user's keys) alone.
    let merged = py.to_string();
    assert_eq!(meta.written.get(PYRIGHT), None);
    let rep = write(&mut io, &mut meta, ALL);
    assert!(rep.user_owned.contains(&PYRIGHT.to_string()), "{rep:?}");
    assert_eq!(io.project_file(ROOT, PYRIGHT), Some(merged.as_str()));
    // Invalid user JSON cannot be merged: reported, untouched.
    io.add_project_file(ROOT, PYRIGHT, "{ not json");
    let rep = write(&mut io, &mut meta, EXPLICIT);
    assert_eq!(rep.errors.len(), 1, "{rep:?}");
    assert_eq!(io.project_file(ROOT, PYRIGHT), Some("{ not json"));
}

#[test]
fn settings_select_files_and_prefix_rebases() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    let rep = write(&mut io, &mut meta, Want { eclipse: false, pyright: true, explicit: false });
    assert_eq!(rep.written, vec![PYRIGHT, PROJECT_STRUCTURE]);
    // A project root below the workspace root: source roots outside it are dropped, Python paths become `../`.
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    let rep = write_files(&mut io, ROOT, &mut meta, &sample_model(), "app/", ALL);
    assert!(rep.errors.is_empty());
    let cp = io.project_file(ROOT, DOT_CLASSPATH).unwrap();
    assert!(cp.contains(r#"path="src/main/java""#), "{cp}");
    assert!(io.project_file(ROOT, PYRIGHT).unwrap().contains("../python/libs"));
    // No JVM / Python model: nothing.
    let mut io = FakeIo::new();
    let rep = write_files(&mut io, ROOT, &mut meta, &ProjectModel::default(), "", ALL);
    assert_eq!(rep, WriteReport::default());
}

#[test]
fn write_errors_are_reported() {
    let mut io = FakeIo::new();
    io.revoke("project.write");
    let mut meta = Meta::new(ROOT);
    let rep = write(&mut io, &mut meta, ALL);
    assert_eq!(rep.errors.len(), 5);
    assert!(meta.written.is_empty(), "no hash without a write");
}

// ---- S10 of a recorded sync -------------------------------------------------------------------------------------

/// A full first-open sync of the recorded ws-multilang session (Bazel 8.2.0, real `gd_sync::model`): S10 writes
/// `.project`, `.classpath` and `pyrightconfig.json`, records them in the meta; a user edit is then respected by the
/// next sync and the explicit request merges it.
#[test]
fn sync_writes_language_server_files_recorded() {
    let mut io = FakeIo::from_transcripts(&format!("{REC_MULTI}/transcripts"));
    assert!(io.load_errors().is_empty(), "{:?}", io.load_errors());
    add_tree(&mut io, ROOT, concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/ws-multilang"));
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    let mut e = crate::Engine::new();
    let s = Settings::default();
    let mut effects = e.open_project(&mut io, ROOT, &s).effects;
    effects.extend(run(&mut io, &mut e, &s));
    assert_eq!(
        finished(&effects),
        vec![(crate::JobKind::QuickSync, true), (crate::JobKind::Sync, true)],
        "{}",
        outputs(&effects)
    );
    let cp = io.project_file(ROOT, DOT_CLASSPATH).unwrap_or_else(|| panic!("{}", outputs(&effects)));
    assert!(cp.contains(gd_model_writers::GENERATED_MARK));
    assert!(cp.contains(r#"kind="src""#), "{cp}");
    assert!(io.project_file(ROOT, DOT_PROJECT).is_some());
    assert!(io.project_file(ROOT, PYRIGHT).is_some());
    assert!(outputs(&effects).contains(
        "language-server files written: .project, .classpath, .settings/org.eclipse.jdt.core.prefs, workspace.json, \
         java-analyzer.toml, pyrightconfig.json"
    ));
    let ws = io.project_file(ROOT, WORKSPACE_JSON).unwrap();
    assert!(ws.contains("\"name\": \"kotlin\"") && ws.contains("\"<WORKSPACE>/kotlin\""), "{ws}");
    // 0.2.2: the in-IDE engine writes java-analyzer.toml from the same model as the daemon (it never did, and a stale
    // daemon file stayed on disk).
    let ja = io.project_file(ROOT, JAVA_ANALYZER).unwrap();
    assert!(gd_model_writers::java_analyzer::looks_generated(ja), "{ja}");
    assert!(ja.contains("[[module]]") && ja.contains("sources = ["), "{ja}");
    let meta = stored_meta(&io);
    for f in [DOT_PROJECT, DOT_CLASSPATH, JDT_PREFS, WORKSPACE_JSON, JAVA_ANALYZER, PYRIGHT] {
        assert_eq!(meta.written.get(f), Some(&content_hash(io.project_file(ROOT, f).unwrap())), "{f}");
    }

    // The explicit request with an unchanged model: nothing to write.
    io.add_project_file(ROOT, PYRIGHT, "{\"typeCheckingMode\": \"basic\"}\n");
    e.submit(&mut io, ROOT, &s, Request::WriteModel).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(notifications(&effects), vec!["Language-server files updated"]);
    let py = io.project_file(ROOT, PYRIGHT).unwrap();
    assert!(py.contains("typeCheckingMode") && py.contains("extraPaths"), "merged: {py}");
    assert_eq!(finished(&effects), vec![(crate::JobKind::ModelWrite, true)]);
}

// ---- Request::WriteModel ----------------------------------------------------------------------------------------

#[test]
fn write_model_request_cases() {
    let s = Settings::default();
    // No committed sync.
    let mut io = FakeIo::new();
    let mut e = crate::Engine::new();
    let (_, t) = e.submit(&mut io, ROOT, &s, Request::WriteModel).unwrap();
    assert_eq!(t.next_tick_ms, Some(250));
    let effects = run(&mut io, &mut e, &s);
    let (_, _, actions) = notification(&effects, "Sync the project first").unwrap();
    assert_eq!(actions, vec![UiAction::new("Sync", "sync")]);
    assert_eq!(finished(&effects), vec![(crate::JobKind::ModelWrite, false)]);
    assert!(io.spawned().is_empty(), "no Bazel process");

    // Committed sync with a model: written; trust and program grants are not needed.
    let mut io = FakeIo::new();
    io.revoke("process:bazel");
    io.set_trusted(ROOT, false);
    commit_sync(&mut io, sample_model(), Outcome::Complete, &sample_index());
    let mut e = synced_engine(&mut io);
    e.submit(&mut io, ROOT, &s, Request::WriteModel).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Language-server files updated").unwrap();
    assert_eq!(
        body,
        "Written: .project, .classpath, .settings/org.eclipse.jdt.core.prefs, pyrightconfig.json, \
         .bazelbsp/project-structure.json."
    );
    assert_eq!(stored_meta(&io).written.len(), 5);
    // Again: up to date.
    e.submit(&mut io, ROOT, &s, Request::WriteModel).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(notifications(&effects), vec!["Language-server files unchanged"]);

    // Query-only sync: nothing to write.
    let mut io = FakeIo::new();
    commit_sync(&mut io, sample_model(), Outcome::QueryOnly, &sample_index());
    let mut e = synced_engine(&mut io);
    e.submit(&mut io, ROOT, &s, Request::WriteModel).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(notifications(&effects), vec!["No language-server files to write"]);
    assert!(io.project_file(ROOT, DOT_CLASSPATH).is_none());

    // No project.write.
    let mut io = FakeIo::new();
    commit_sync(&mut io, sample_model(), Outcome::Complete, &sample_index());
    io.revoke("project.write");
    let mut e = synced_engine(&mut io);
    e.submit(&mut io, ROOT, &s, Request::WriteModel).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, _, actions) = notification(&effects, "Regenerate language-server files: permission needed").unwrap();
    assert_eq!(actions, vec![UiAction::new("Grant access", "open-permissions")]);
}

// ---- Request::ApplyIdeSettings ----------------------------------------------------------------------------------

#[test]
fn apply_ide_settings_preview_then_write() {
    let mut io = FakeIo::new();
    commit_sync(&mut io, sample_model(), Outcome::Complete, &sample_index());
    io.add_project_file(ROOT, SETTINGS_TOML, "# my settings\n[editor]\nfontSize = 13\n");
    let mut e = synced_engine(&mut io);
    let s = Settings::default();
    let diff = e.ide_settings_preview(&mut io, ROOT).unwrap().unwrap();
    assert!(diff.starts_with(".openidea/settings.toml:\n"), "{diff}");
    assert!(diff.contains("+ ") && !diff.contains("- "), "only additions: {diff}");
    for want in
        ["bazel-bin", "bazel-ws", ".bazelbsp", "experimental", "/jdk/21", "/usr/bin/python3", "gleisdreieck.bazel"]
    {
        assert!(diff.contains(want), "{want} in {diff}");
    }
    assert!(io.project_file(ROOT, SETTINGS_TOML).unwrap().starts_with("# my settings"), "preview writes nothing");

    e.submit(&mut io, ROOT, &s, Request::ApplyIdeSettings).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Recommended IDE settings applied").unwrap();
    assert!(body.contains("Reopen the project"), "{body}");
    let text = io.project_file(ROOT, SETTINGS_TOML).unwrap();
    assert!(text.starts_with("# my settings\n[editor]\nfontSize = 13\n"), "user keys and comments kept: {text}");
    assert!(text.contains("[projectStructure]") && text.contains("[languages.java]"), "{text}");
    // Nothing left to change.
    assert_eq!(e.ide_settings_preview(&mut io, ROOT), Ok(None));
    e.submit(&mut io, ROOT, &s, Request::ApplyIdeSettings).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(notifications(&effects), vec!["IDE settings already applied"]);
}

#[test]
fn apply_ide_settings_refuses_invalid_toml() {
    let mut io = FakeIo::new();
    io.add_project_file(ROOT, SETTINGS_TOML, "[projectStructure]\nexcluded = \"not an array\"\n");
    let mut e = crate::Engine::new();
    let s = Settings::default();
    let err = e.ide_settings_preview(&mut io, ROOT).unwrap_err();
    assert!(err.contains("excluded"), "{err}");
    e.submit(&mut io, ROOT, &s, Request::ApplyIdeSettings).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert!(notification(&effects, "Cannot apply the IDE settings").is_some());
    assert_eq!(io.project_file(ROOT, SETTINGS_TOML), Some("[projectStructure]\nexcluded = \"not an array\"\n"));
    assert_eq!(finished(&effects), vec![(crate::JobKind::ModelWrite, false)]);
}

#[test]
fn apply_ide_settings_without_sync_and_without_grant() {
    // Without a sync the generic part (excluded dirs, formatter) is still recommended.
    let mut io = FakeIo::new();
    let mut e = crate::Engine::new();
    let s = Settings::default();
    let diff = e.ide_settings_preview(&mut io, ROOT).unwrap().unwrap();
    assert!(diff.contains("bazel-out") && diff.contains("starlark"), "{diff}");
    assert!(!diff.contains("jdk"), "{diff}");
    io.revoke("project.write");
    e.submit(&mut io, ROOT, &s, Request::ApplyIdeSettings).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert!(notification(&effects, "Apply recommended IDE settings: permission needed").is_some());
    assert!(io.project_file(ROOT, SETTINGS_TOML).is_none());
}

// ---- Request::AddGitignore --------------------------------------------------------------------------------------

#[test]
fn gitignore_lists_only_generated_files() {
    let mut io = FakeIo::new();
    commit_sync(&mut io, sample_model(), Outcome::Complete, &sample_index());
    io.add_project_file(ROOT, ".bazelbsp/config/aspect.bzl", "");
    io.add_project_file(ROOT, ".gitignore", "/bazel-*\n.project\n");
    let mut e = synced_engine(&mut io);
    let s = Settings::default();
    // Only the aspect dir exists so far (no model files were written).
    e.submit(&mut io, ROOT, &s, Request::AddGitignore).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Generated files added to .gitignore").unwrap();
    assert_eq!(body, "Added /.bazelbsp/.");
    assert_eq!(
        io.project_file(ROOT, ".gitignore"),
        Some("/bazel-*\n.project\n\n# gleisdreieck (Bazel)\n/.bazelbsp/\n")
    );

    // After the model files are written: only jdtls' output dir. The language-server files themselves are never
    // ignored (the IDE stops delivering changes of ignored files, so jdtls / pyright would not reload them).
    e.submit(&mut io, ROOT, &s, Request::WriteModel).unwrap();
    let _ = run(&mut io, &mut e, &s);
    io.advance(61_000); // identical notification titles are rate-limited (60 s)
    e.submit(&mut io, ROOT, &s, Request::AddGitignore).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Generated files added to .gitignore").unwrap();
    assert_eq!(body, "Added /bazel-ide-out/.");
    let gi = io.project_file(ROOT, ".gitignore").unwrap();
    assert!(gi.ends_with("# gleisdreieck (Bazel)\n/.bazelbsp/\n/bazel-ide-out/\n"), "{gi}");
    // Up to date now.
    e.submit(&mut io, ROOT, &s, Request::AddGitignore).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert_eq!(notifications(&effects), vec![".gitignore is up to date"]);
}

/// Runtime finding (m3-model): `.classpath`, `.project` and `pyrightconfig.json` in `.gitignore` stop their live
/// reload. Blocks written by earlier versions lose those entries; the user's own lines stay.
#[test]
fn gitignore_drops_live_model_files_from_our_block() {
    let mut io = FakeIo::new();
    commit_sync(&mut io, sample_model(), Outcome::Complete, &sample_index());
    io.add_project_file(ROOT, ".bazelbsp/config/aspect.bzl", "");
    let old = "/out\n.project\n\n# gleisdreieck (Bazel)\n/.bazelbsp/\n/.project\n/.classpath\n/bazel-ide-out/\n\
               /pyrightconfig.json\n\n# more\n/x\n";
    io.add_project_file(ROOT, ".gitignore", old);
    let mut e = synced_engine(&mut io);
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, Request::AddGitignore).unwrap();
    let effects = run(&mut io, &mut e, &s);
    let (_, body, _) = notification(&effects, "Generated files added to .gitignore").unwrap();
    assert_eq!(
        body,
        "Removed /.project, /.classpath, /pyrightconfig.json (ignored files are not reloaded by the language servers)."
    );
    assert_eq!(
        io.project_file(ROOT, ".gitignore"),
        Some("/out\n.project\n\n# gleisdreieck (Bazel)\n/.bazelbsp/\n/bazel-ide-out/\n\n# more\n/x\n")
    );
    assert_eq!(without_live_model_entries("# gleisdreieck (Bazel)\n/.bazelbsp/"), None);
    assert_eq!(without_live_model_entries("# gleisdreieck (Bazel)\n/.project"), Some("# gleisdreieck (Bazel)".into()));
}

#[test]
fn gitignore_needs_project_write() {
    let mut io = FakeIo::new();
    io.revoke("project.write");
    let mut e = crate::Engine::new();
    let s = Settings::default();
    e.submit(&mut io, ROOT, &s, Request::AddGitignore).unwrap();
    let effects = run(&mut io, &mut e, &s);
    assert!(notification(&effects, "Add generated files to .gitignore: permission needed").is_some());
    assert!(effects.iter().any(|e| matches!(e, Effect::JobFinished { ok: false, .. })));
}

// ---- units -------------------------------------------------------------------------------------------------------

#[test]
fn line_diff_shows_changes() {
    assert_eq!(line_diff("a\nb\nc\n", "a\nb\nc\n"), "");
    assert_eq!(line_diff("a\nc\n", "a\nb\nc\n"), "+ b\n");
    assert_eq!(line_diff("a\nb\n", "a\nx\n"), "- b\n+ x\n");
    assert_eq!(line_diff("", "x\ny\n"), "+ x\n+ y\n");
    let big: String = (0..3_000).map(|i| format!("{i}\n")).collect();
    assert!(line_diff(&big, &format!("{big}new\n")).contains("1 lines added"));
}

#[test]
fn header_of_a_committed_snapshot() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    assert!(committed(&mut io, &meta).is_none());
    commit_sync(&mut io, sample_model(), Outcome::Partial { errors: 2 }, &sample_index());
    meta = stored_meta(&io);
    let (model, info, outcome) = committed(&mut io, &meta).unwrap();
    assert_eq!(model, sample_model());
    assert_eq!(info.workspace, ROOT);
    assert_eq!(outcome, Some(Outcome::Partial { errors: 2 }));
    // A damaged header is "no snapshot".
    io.write_data(&crate::persist::names::snap(&h(), 0), "{").unwrap();
    assert!(committed(&mut io, &meta).is_none());
}

#[test]
fn project_names() {
    assert_eq!(project_name("/a/b/ws"), "ws");
    assert_eq!(project_name("/a/b/ws/"), "ws");
    assert_eq!(project_name("/"), "bazel-project");
}

// ---- 0.1.2: workspace.json, S10 diagnostics ---------------------------------------------------------------------

#[test]
fn workspace_json_is_written_with_kotlin_and_respects_ownership() {
    let model = sample_kotlin_model();
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    let rep = write_files(&mut io, ROOT, &mut meta, &model, "", ALL);
    assert!(rep.written.contains(&WORKSPACE_JSON.to_string()), "{rep:?}");
    let text = io.project_file(ROOT, WORKSPACE_JSON).unwrap().to_string();
    assert!(text.contains("\"<WORKSPACE>/app/src/main/java\""), "{text}");
    assert_eq!(meta.written.get(WORKSPACE_JSON), Some(&content_hash(&text)));
    // Without Kotlin there is no workspace.json.
    let mut io2 = FakeIo::new();
    let rep = write_files(&mut io2, ROOT, &mut Meta::new(ROOT), &sample_model(), "", ALL);
    assert!(!rep.written.contains(&WORKSPACE_JSON.to_string()));
    // An Nx workspace.json is never touched, not even by the explicit request.
    let mut io3 = FakeIo::new();
    io3.add_project_file(ROOT, WORKSPACE_JSON, "{\"version\": 2, \"projects\": {}}\n");
    let mut meta3 = Meta::new(ROOT);
    let rep = write_files(&mut io3, ROOT, &mut meta3, &model, "", EXPLICIT);
    assert_eq!(rep.user_owned, vec![WORKSPACE_JSON.to_string()]);
    assert_eq!(io3.project_file(ROOT, WORKSPACE_JSON), Some("{\"version\": 2, \"projects\": {}}\n"));
    // Our file without a recorded hash (plugin storage reset): it carries our mark, so the sync replaces it (0.2.1;
    // before, only the explicit request did and the stale model stayed).
    let mut io4 = FakeIo::new();
    io4.add_project_file(ROOT, WORKSPACE_JSON, &text.replace("\"app\"", "\"old\""));
    let rep = write_files(&mut io4, ROOT, &mut Meta::new(ROOT), &model, "", ALL);
    assert!(rep.written.contains(&WORKSPACE_JSON.to_string()), "{rep:?}");
    assert_eq!(rep.adopted, vec![WORKSPACE_JSON.to_string()]);
    assert_eq!(io4.project_file(ROOT, WORKSPACE_JSON), Some(text.as_str()));
}

/// Review of 0.2.1: a workspace.json the user edited after a sync wrote it is kept by every later sync (it still has
/// the shape of ours, which 0.2.1 took as "ours"), even when the plugin's storage lost its record (the shared ledger
/// still has it); deleting it or Regenerate hands it back.
#[test]
fn a_user_edited_workspace_json_is_preserved() {
    let model = sample_kotlin_model();
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    write_files(&mut io, ROOT, &mut meta, &model, "", ALL);
    let ours = io.project_file(ROOT, WORKSPACE_JSON).unwrap().to_string();
    let mine = ours.replace("\"app\"", "\"app-mine\"");
    assert_ne!(mine, ours);
    assert!(gd_model_writers::kotlin_lsp::looks_generated(&mine), "still the shape of ours");
    io.add_project_file(ROOT, WORKSPACE_JSON, &mine);
    for meta in [&mut meta, &mut Meta::new(ROOT)] {
        let rep = write_files(&mut io, ROOT, meta, &model, "", ALL);
        assert_eq!(rep.edited, vec![WORKSPACE_JSON.to_string()], "{rep:?}");
        assert_eq!(io.project_file(ROOT, WORKSPACE_JSON), Some(mine.as_str()));
    }
    let rep = write_files(&mut io, ROOT, &mut meta, &model, "", EXPLICIT);
    assert!(rep.written.contains(&WORKSPACE_JSON.to_string()), "Regenerate hands it back: {rep:?}");
    assert_eq!(io.project_file(ROOT, WORKSPACE_JSON), Some(ours.as_str()));
}

/// The shared ledger `.bazelbsp/model-files.json` is the record both engines read: written with every write, and
/// enough on its own (a fresh plugin storage) to keep a file ours.
#[test]
fn the_shared_ledger_records_every_owned_file() {
    let mut io = FakeIo::new();
    let mut meta = Meta::new(ROOT);
    write(&mut io, &mut meta, ALL);
    let shared = ledger::parse(io.project_file(ROOT, ledger::FILE).expect("shared ledger"));
    for f in [DOT_PROJECT, DOT_CLASSPATH, JDT_PREFS, PYRIGHT] {
        let text = io.project_file(ROOT, f).unwrap();
        assert_eq!(shared.get(f), Some(&gd_core::fnv1a64(text.as_bytes())), "{f}");
    }
    // A fresh storage (plugin reinstalled): still ours, nothing reported as the user's.
    let mut m = sample_model();
    m.python.as_mut().unwrap().extra_paths.push("more".into());
    let rep = write_files(&mut io, ROOT, &mut Meta::new(ROOT), &m, "", ALL);
    assert!(rep.user_owned.is_empty() && rep.adopted.is_empty(), "{rep:?}");
    assert!(rep.written.contains(&PYRIGHT.to_string()), "{rep:?}");
}

fn recorded_sync(io: &mut FakeIo, s: &Settings) -> Vec<Effect> {
    add_tree(io, ROOT, concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/ws-multilang"));
    io.grant(&format!("fs.read:{FAKE_OUTPUT_BASE}"));
    let mut e = crate::Engine::new();
    let mut effects = e.open_project(io, ROOT, s).effects;
    effects.extend(run(io, &mut e, s));
    effects
}

fn status_tooltips(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Status { tooltip, .. } => Some(tooltip.clone()),
            _ => None,
        })
        .collect()
}

/// B3 of jvm-navigation-diagnosis.md: a `.classpath` open with unsaved changes made S10 fail silently (log only).
#[test]
fn sync_write_errors_are_notified_and_shown_in_the_status() {
    let mut io = FakeIo::from_transcripts(&format!("{REC_MULTI}/transcripts"));
    io.set_unsaved(DOT_CLASSPATH);
    let effects = recorded_sync(&mut io, &Settings::default());
    let (level, body, actions) = notification(&effects, WRITE_ERROR_TITLE).expect("write error notification");
    assert_eq!(level, crate::Level::Error);
    assert!(body.contains("cannot write .classpath") && body.contains("unsaved"), "{body}");
    assert!(actions.contains(&UiAction::new("Regenerate", "write-model")));
    let tip = status_tooltips(&effects).last().cloned().unwrap_or_default();
    assert!(tip.contains("language-server files not written (cannot write .classpath"), "{tip}");
    // The other files were written.
    assert!(io.project_file(ROOT, DOT_PROJECT).is_some() && io.project_file(ROOT, WORKSPACE_JSON).is_some());
}

#[test]
fn a_sync_without_model_files_warns_with_the_reason() {
    let mut io = FakeIo::from_transcripts(&format!("{REC_MULTI}/transcripts"));
    let s = Settings { write_eclipse: false, write_pyright: false, ..Settings::default() };
    let effects = recorded_sync(&mut io, &s);
    let (level, body, _) = notification(&effects, "Language-server files were not written").expect("warning");
    assert_eq!(level, crate::Level::Warning);
    assert!(body.contains("writeEclipseFiles and writePyrightConfig are off"), "{body}");
    let tip = status_tooltips(&effects).last().cloned().unwrap_or_default();
    assert!(tip.contains("language-server files not written: settings writeEclipseFiles"), "{tip}");
    assert!(io.project_file(ROOT, DOT_CLASSPATH).is_none());
}
