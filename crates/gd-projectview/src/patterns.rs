//! Project view → sync target patterns (hirschgarten `ProjectViewTargets.kt` `createTargetsFromDirectories`,
//! `TargetCollection.fromExcludableList`, `dropExcludedPatternsWithoutPackages`; hirschgarten-sync.md §4.3).

use gd_label::patterns::{TargetPattern, directory_pattern, parse_pattern};
use gd_label::{PackageSpec, Repo};

use crate::{Excludable, ProjectView};

/// The project-relative directory of a main-repository recursive pattern, or `None` when it cannot be checked
/// (other repository, not recursive, outside the project root).
fn checkable_dir(pattern: &str, package_prefix: &str) -> Option<String> {
    let label = gd_label::parse(pattern).ok()?;
    if label.repo != Some(Repo::Main) || !matches!(label.package, PackageSpec::Recursive(_)) {
        return None;
    }
    let pkg = label.package_path();
    let prefix = package_prefix.trim_matches('/');
    if prefix.is_empty() {
        return Some(if pkg.is_empty() { ".".to_string() } else { pkg });
    }
    if pkg == prefix {
        return Some(".".to_string());
    }
    pkg.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')).map(str::to_string)
}

/// See [`crate::derived_patterns`].
pub(crate) fn derived_patterns(
    view: &ProjectView,
    package_prefix: &str,
    has_build_file: &dyn Fn(&str) -> Option<bool>,
) -> Result<Vec<TargetPattern>, String> {
    let mut includes: Vec<TargetPattern> = Vec::new();
    let mut excludes: Vec<TargetPattern> = Vec::new();
    for t in &view.targets {
        // Unparsable entries are dropped (hirschgarten reads them with `Label.parseOrNull`).
        if let Ok(mut p) = parse_pattern(&t.value) {
            p.exclude = t.excluded;
            if t.excluded { excludes.push(p) } else { includes.push(p) }
        }
    }
    if view.derive_targets_from_directories {
        let default_dirs = [Excludable { value: ".".to_string(), excluded: false }];
        let dirs: &[Excludable<String>] = if view.directories.is_empty() { &default_dirs } else { &view.directories };
        if dirs.iter().all(|d| d.excluded) {
            return Err("'directories' section has no included targets.".to_string());
        }
        let to_pattern = |d: &Excludable<String>| -> Option<TargetPattern> {
            let v = d.value.trim();
            if v.is_empty() || v.starts_with('/') {
                return None;
            }
            Some(TargetPattern { exclude: d.excluded, text: directory_pattern(package_prefix, v) })
        };
        includes.extend(dirs.iter().filter(|d| !d.excluded).filter_map(to_pattern));
        excludes.extend(dirs.iter().filter(|d| d.excluded).filter_map(to_pattern));
    }
    // Bazel rejects a negative recursive pattern without packages beneath it ("no targets found beneath").
    excludes.retain(|p| match checkable_dir(&p.text, package_prefix) {
        Some(dir) => has_build_file(&dir) != Some(false),
        None => true,
    });
    if includes.is_empty() && !excludes.is_empty() {
        return Err("The project view excludes targets but includes none.".to_string());
    }
    includes.extend(excludes);
    Ok(includes)
}
