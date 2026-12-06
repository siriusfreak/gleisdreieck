//! Editor commands of the project-tree context menu (docs/DESIGN.md §3.1 routing `pv-*|new-package`; 13a-1):
//! - `pv-add-dir` / `pv-exclude-dir` (§4.9): `gd_projectview::edit_directories` on the **active** project view
//!   (setting `projectViewFile`, else the stored override, else hirschgarten's lookup; a missing view is created from
//!   the default template), written with `Project::write_file` (refused while the file has unsaved changes →
//!   "Save the project view first"). The write triggers `files-changed` for `*.bazelproject`, which marks the project
//!   out of date (13c).
//! - `new-package` (HG `NewBazelPackageAction`): asks for a directory name below the selected directory, creates it
//!   with an empty `BUILD.bazel` and opens that file.

use crate::state::Gleisdreieck;
use gd_core::{Edit, paths};
use openidea_plugin::{Error, Invocation, NotificationLevel, Project, host};

/// The project of the invocation and its normalised root.
fn project_of(ctx: &Invocation) -> Result<(Project, String), Error> {
    let project = ctx.project().or_else(host::invoking_project).ok_or_else(|| Error::Invalid("no project".into()))?;
    let root = paths::normalize(&project.root()?);
    Ok((project, root))
}

/// The directory the command acts on: the selected path (a file stands for its directory), else the argument, else
/// the project root. Absolute and normalised; `None` outside the project.
fn target_dir(ctx: &Invocation, arg: Option<&str>, project: &Project, root: &str) -> Option<String> {
    let raw =
        ctx.selected_paths().into_iter().next().or_else(|| arg.filter(|a| !a.trim().is_empty()).map(str::to_string));
    let abs = match raw {
        Some(p) if p.starts_with('/') => paths::normalize(&p),
        Some(p) => paths::join(root, &p),
        None => root.to_string(),
    };
    if !paths::is_within(root, &abs) {
        return None;
    }
    let is_file = project.stat(&abs).is_ok_and(|s| s.kind == openidea_plugin::FileKind::File);
    if is_file { paths::parent(&abs).map(str::to_string) } else { Some(abs) }
}

/// Applies non-overlapping edits (any order) to `text`; `None` if an edit does not fit the text.
pub(crate) fn apply_edits(text: &str, edits: &[Edit]) -> Option<String> {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|e| std::cmp::Reverse(e.range.start));
    let mut out = text.to_string();
    let mut limit = text.len();
    for e in sorted {
        let r = e.range.as_usize();
        if r.start > r.end || r.end > limit || !out.is_char_boundary(r.start) || !out.is_char_boundary(r.end) {
            return None;
        }
        out.replace_range(r.clone(), &e.text);
        limit = r.start;
    }
    Some(out)
}

/// The project-relative path of the active project view, its current text and whether it is to be created (the text
/// is then the template). An existing view that cannot be read (not UTF-8, too large, no permission) is an error:
/// editing from an empty text would overwrite the user's file with a lone `directories:` section.
fn active_view(p: &Gleisdreieck, project: &Project, root: &str) -> Result<(String, String, bool), Error> {
    let setting = p.roots.get(root).map(|u| u.settings.project_view_file.clone()).filter(|s| !s.trim().is_empty());
    let stored = || {
        let key = gd_engine::persist::keys::pv(&gd_engine::persist::root_hash(root));
        host::storage::get(&key).ok().flatten().filter(|s| !s.trim().is_empty())
    };
    let override_path = setting.or_else(stored);
    let exists = |rel: &str| project.exists(rel).unwrap_or(false);
    let mut read = |rel: &str| project.read_file(rel).ok();
    match gd_projectview::locate(override_path.as_deref(), &exists, &mut read) {
        gd_projectview::Located::Existing(path) => match project.read_file(&path) {
            Ok(text) => Ok((path, text, false)),
            Err(e) => Err(Error::Failed(format!("cannot read the project view {path}: {e}"))),
        },
        // `locate` saw no project view, but only through `exists`, which reads a failed check as "missing": confirm
        // the default path is really free before creating it, so an existing file is never replaced by the template.
        gd_projectview::Located::CreateDefault { path, contents } => match project.exists(&path) {
            Ok(false) => Ok((path, contents, true)),
            Ok(true) => Err(Error::Failed(format!("cannot read the project view {path}"))),
            Err(e) => Err(Error::Failed(format!("cannot check the project view {path}: {e}"))),
        },
    }
}

/// `pv-add-dir` (`include`) / `pv-exclude-dir`.
pub(super) fn project_view_directory(
    p: &mut Gleisdreieck,
    ctx: &Invocation,
    arg: Option<&str>,
    include: bool,
) -> Result<Option<String>, Error> {
    let (project, root) = project_of(ctx)?;
    let Some(dir) = target_dir(ctx, arg, &project, &root) else {
        host::notify(NotificationLevel::Warning, "Bazel", "Select a directory inside the project.");
        return Ok(None);
    };
    let rel = paths::strip_root(&root, &dir).unwrap_or("");
    let rel = if rel.is_empty() { "." } else { rel };
    let (view, text, create) = match active_view(p, &project, &root) {
        Ok(v) => v,
        Err(e) => {
            // Reported like the other refusals of this command (`Ok(None)` + notification), never written.
            host::notify(NotificationLevel::Error, "Bazel", &format!("{e}. The project view was not changed."));
            return Ok(None);
        }
    };
    let edits = gd_projectview::edit_directories(&text, rel, include);
    if edits.is_empty() && !create {
        let what = if include { "already included in" } else { "already excluded from" };
        host::notify(NotificationLevel::Info, "Bazel", &format!("{rel} is {what} {view}."));
        return Ok(None);
    }
    let Some(new_text) = apply_edits(&text, &edits) else {
        return Err(Error::Failed(format!("cannot edit {view}")));
    };
    match project.write_file(&view, &new_text) {
        Ok(()) => Ok(Some(view)),
        Err(Error::Invalid(_)) => {
            host::notify(NotificationLevel::Warning, "Bazel", "Save the project view first.");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Whether `name` is a valid relative package path to create (Bazel package name rules: non-empty `/`-separated
/// segments without `.`/`..`, no characters Bazel rejects in package names).
pub(crate) fn valid_package_path(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.ends_with('/')
        && name.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        && name.chars().all(|c| !c.is_control() && !matches!(c, ':' | '\\' | '"' | '\''))
        && name.chars().all(|c| c != ' ' || name.trim() == name)
}

/// `new-package`.
pub(super) fn new_package(_p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    let (project, root) = project_of(ctx)?;
    let Some(dir) = target_dir(ctx, arg, &project, &root) else {
        host::notify(NotificationLevel::Warning, "Bazel", "Select a directory inside the project.");
        return Ok(None);
    };
    let Some(name) = host::input("New Bazel package (directory name)", None)? else { return Ok(None) };
    let name = name.trim().trim_matches('/').to_string();
    if !valid_package_path(&name) {
        host::notify(NotificationLevel::Warning, "Bazel", &format!("'{name}' is not a valid package name."));
        return Ok(None);
    }
    let pkg = paths::join(&dir, &name);
    if gd_label::BUILD_FILES.iter().any(|b| project.exists(&paths::join(&pkg, b)).unwrap_or(false)) {
        host::notify(NotificationLevel::Warning, "Bazel", &format!("{name} is already a Bazel package."));
        return Ok(None);
    }
    let build = paths::join(&pkg, "BUILD.bazel");
    project.write_file(&build, "")?;
    let _ = host::open_editor(&build, None);
    Ok(Some(build))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_core::TextRange;

    #[test]
    fn edits_apply_in_any_order() {
        let edits = [
            Edit { range: TextRange::new(0, 1), text: "A".into() },
            Edit { range: TextRange::new(4, 4), text: "!".into() },
        ];
        assert_eq!(apply_edits("abcd", &edits).as_deref(), Some("Abcd!"));
        assert_eq!(apply_edits("ab", &[Edit { range: TextRange::new(1, 9), text: String::new() }]), None);
        assert_eq!(apply_edits("é", &[Edit { range: TextRange::new(1, 1), text: String::new() }]), None);
    }

    fn setup() -> openidea_plugin::mock::MockHost {
        let mock = openidea_plugin::mock::MockHost::install();
        mock.add_dir("java");
        mock.select_paths(&["/project/java"]);
        mock
    }

    fn run(mock: &openidea_plugin::mock::MockHost, include: bool) -> Option<String> {
        let mut p = Gleisdreieck::default();
        project_view_directory(&mut p, &mock.invocation(), None, include).unwrap()
    }

    /// Review finding (security): an existing project view that cannot be read (not UTF-8, over the read limit, no
    /// permission) used to be edited as "" and overwritten with a lone `directories:` section.
    #[test]
    fn an_unreadable_project_view_is_never_overwritten() {
        for include in [true, false] {
            let mock = setup();
            // `exists` says yes, `read_file` refuses (the mock's stand-in for a file the host will not read as text).
            mock.add_dir(".bazelproject");
            assert_eq!(run(&mock, include), None);
            let project = host::invoking_project().unwrap();
            assert!(project.read_file(".bazelproject").is_err(), "the view was written");
            assert!(!project.exists(gd_projectview::DEFAULT_PATH).unwrap(), "a second view was created");
            let n = mock.notifications();
            assert!(
                n.iter()
                    .any(|n| n.body.contains("cannot read the project view .bazelproject")
                        && n.body.contains("not changed")),
                "{:?}",
                n.iter().map(|n| &n.body).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn a_readable_view_is_edited_and_a_missing_one_is_created() {
        let mock = setup();
        assert_eq!(run(&mock, false).as_deref(), Some(gd_projectview::DEFAULT_PATH));
        let created = host::invoking_project().unwrap().read_file(gd_projectview::DEFAULT_PATH).unwrap();
        assert!(created.contains("derive_targets_from_directories") && created.contains("-java"), "{created}");

        let mock = setup();
        mock.add_file(".bazelproject", "# keep me\ntargets:\n  //...\n");
        assert_eq!(run(&mock, false).as_deref(), Some(".bazelproject"));
        let text = host::invoking_project().unwrap().read_file(".bazelproject").unwrap();
        assert!(text.contains("# keep me") && text.contains("//...") && text.contains("-java"), "{text}");
    }

    #[test]
    fn package_names() {
        for ok in ["a", "a/b", "foo-bar_1.x", "a+b"] {
            assert!(valid_package_path(ok), "{ok}");
        }
        for bad in ["", "/a", "a/", "a//b", "../x", "a/./b", "a:b", "a\\b", " a"] {
            assert!(!valid_package_path(bad), "{bad}");
        }
    }
}
