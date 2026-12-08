//! `.bazelproject` parsing, model, imports, checks, completion and docs (docs/DESIGN.md §2.4.6, WP5).
//!
//! Port of `HG/intellij.bazel.projectview` (hirschgarten-sync.md §4; hirschgarten-languages.md §26): lexer and parser
//! (`syntax`), sections and their types (`sections`, docs generated into `docs.rs` by `xtask gen-pv-docs`), typed
//! reading/imports/location (`model`), checks and `# suppress:` comments (`check`), completion and hover
//! (`complete`), quick fixes and directory actions (`edit`) and the sync target patterns (`patterns`).
//!
//! Offsets are UTF-8 byte offsets (`gd_core::TextRange`). Paths are project-root-relative and `/`-separated.

mod check;
mod complete;
#[rustfmt::skip]
mod docs;
mod edit;
mod model;
mod patterns;
mod sections;
mod syntax;

#[cfg(test)]
mod tests;

pub use check::codes;
pub use syntax::debug_tree;

use gd_core::{CompletionCandidate, Diag, Edit, Fix, HoverContent, TextRange};

/// Kinds of top-level lines (kept for API compatibility; [`parse`] reports sections, imports and errors).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Section,
    Import { optional: bool },
    Comment,
    Blank,
    Error,
}

/// A `name:` block with its items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub name_range: TextRange,
    /// Trimmed item texts (the inline value first) and their ranges.
    pub items: Vec<(String, TextRange)>,
    pub range: TextRange,
}

/// A parsed `.bazelproject` (one file, imports not followed).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PvFile {
    pub sections: Vec<Section>,
    /// `(try, path, range)`.
    pub imports: Vec<(bool, String, TextRange)>,
    pub errors: Vec<Diag>,
}

/// HG lexer/parser rules incl. "# not a comment after content": a `#` is a comment only before any other
/// non-whitespace character of its line, so `//a:b # x` is the item `//a:b # x`. Items are trimmed; blank items are
/// dropped. `Section::range` spans the name to the last token of the section (trailing newlines included, like the
/// hirschgarten PSI). Imports are `(try_import, path, path range)` (the keyword range when the path is missing).
/// `errors` are the parser errors (code `syntax`).
pub fn parse(text: &str) -> PvFile {
    syntax::to_file(text, &syntax::parse_tree(text))
}

/// `(range, SDK highlight kind)`: section names and `import`/`try_import` (`keyword`), the section colon
/// (`punctuation`), comments (`comment`), a leading `-` of excludable items (`operator`), flags (`attribute`), labels,
/// paths and other strings (`string`), booleans and enum values (`constant`), integers (`number`).
pub fn highlights(text: &str) -> Vec<(TextRange, &'static str)> {
    let p = syntax::parse_tree(text);
    let file = syntax::to_file(text, &p);
    let mut out: Vec<(TextRange, &'static str)> = Vec::new();
    for t in &p.tokens {
        if t.kind == syntax::Tk::Comment {
            out.push((t.range, "comment"));
        }
    }
    for b in p.blocks() {
        if let syntax::Block::Import { keyword, item, .. } = b {
            out.push((keyword, "keyword"));
            if let Some(i) = item {
                out.push((i.range, "string"));
            }
        }
    }
    for s in &file.sections {
        out.push((s.name_range, "keyword"));
        let colon = TextRange::new(s.name_range.end, s.name_range.end + 1);
        if text.as_bytes().get(s.name_range.end as usize) == Some(&b':') {
            out.push((colon, "punctuation"));
        }
        let Some(def) = sections::find(&s.name) else { continue };
        for (item, r) in &s.items {
            let mut r = *r;
            if matches!(def.ty, ValueType::ExcludableLabel | ValueType::ExcludablePath) && item.starts_with('-') {
                out.push((TextRange::new(r.start, r.start + 1), "operator"));
                r = TextRange::new(r.start + 1, r.end);
            }
            let kind = match def.ty {
                ValueType::Flag(_) => "attribute",
                ValueType::Bool | ValueType::Enum(_) => "constant",
                ValueType::Int => "number",
                _ => "string",
            };
            out.push((r, kind));
        }
    }
    out.sort_by_key(|(r, _)| (r.start, r.end));
    out
}

/// `(name, range, name_range)` of every section, in document order.
pub fn outline(text: &str) -> Vec<(String, TextRange, TextRange)> {
    parse(text).sections.into_iter().map(|s| (s.name, s.range, s.name_range)).collect()
}

/// A list value with hirschgarten `ExcludableValue` semantics (`-x` = excluded `x`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Excludable<T> {
    pub value: T,
    pub excluded: bool,
}

/// `sharding_approach:` values (case-insensitive in the file).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ShardingApproach {
    ExpandAndShard,
    QueryAndShard,
    ShardOnly,
}

/// The typed project view; defaults per hirschgarten-sync.md §4.3.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProjectView {
    pub targets: Vec<Excludable<String>>,
    pub directories: Vec<Excludable<String>>,
    pub derive_targets_from_directories: bool,
    pub build_flags: Vec<String>,
    pub sync_flags: Vec<String>,
    pub debug_flags: Vec<String>,
    pub bazel_binary: Option<String>,
    pub allow_manual_targets_sync: bool,
    pub import_depth: i32,
    pub enabled_rules: Vec<String>,
    pub aspects_attrs: Option<Vec<String>>,
    pub drop_no_ide: bool,
    pub shard_sync: bool,
    pub target_shard_size: u32,
    pub sharding_approach: Option<ShardingApproach>,
    pub index: Vec<String>,
    pub gazelle_target: Option<String>,
    pub import_run_configurations: Vec<String>,
    pub run_config_run_with_bazel: Option<bool>,
    pub test_sources: Vec<String>,
}

impl Default for ProjectView {
    /// The hirschgarten defaults (hirschgarten-sync.md §4.3): empty lists, `import_depth = -1`,
    /// `target_shard_size = 1000`, everything else off / unset.
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            directories: Vec::new(),
            derive_targets_from_directories: false,
            build_flags: Vec::new(),
            sync_flags: Vec::new(),
            debug_flags: Vec::new(),
            bazel_binary: None,
            allow_manual_targets_sync: false,
            import_depth: -1,
            enabled_rules: Vec::new(),
            aspects_attrs: None,
            drop_no_ide: false,
            shard_sync: false,
            target_shard_size: 1000,
            sharding_approach: None,
            index: Vec::new(),
            gazelle_target: None,
            import_run_configurations: Vec::new(),
            run_config_run_with_bazel: None,
            test_sources: Vec::new(),
        }
    }
}

/// The result of [`load`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedView {
    pub view: ProjectView,
    pub files: Vec<String>,
    /// `(file, diagnostic)`.
    pub problems: Vec<(String, Diag)>,
}

/// Loads the project view at `root_rel` (project-relative) with hirschgarten `ProjectViewFactory` semantics: sections
/// in file order, imports expanded in place (lists appended, scalars replaced), import paths relative to the project
/// root, imports outside the root ignored, cycles skipped, each imported file parsed (and checked) once.
/// `read(path)` gets normalised project-relative paths; `None` = missing. `files` lists the files read (main first);
/// `problems` are the unsuppressed checks of every file (`missing_path` is not checked here: `read` cannot tell whether
/// a binary exists). A main file that cannot be read gives the default view and one problem.
/// Resource limits (not in hirschgarten; each gives an `unresolved_import` problem and skips the rest): imports nest
/// at most 32 deep, at most 1024 files are read, and the merged view holds at most 250 000 entries (repeated imports
/// merge again, so they could otherwise grow it exponentially).
pub fn load(root_rel: &str, read: &mut dyn FnMut(&str) -> Option<String>) -> LoadedView {
    model::load(root_rel, read)
}

/// The project view file to use (see [`locate`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Located {
    Existing(String),
    CreateDefault { path: String, contents: String },
}

/// hirschgarten `ProjectViewFileLocalizer.pickProjectViewFileForProject`: the override (setting `projectViewFile`)
/// when it exists, else `.bazelproject`, `projectview.bazelproject`, `.bazelbsp/.bazelproject`; when none exists,
/// [`Located::CreateDefault`] at [`DEFAULT_PATH`] with `tools/intellij/.managed.bazelproject` (read via `read`) or
/// [`default_template`] (`%s` → `.`). Paths are project-relative.
pub fn locate(
    override_path: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
    read: &mut dyn FnMut(&str) -> Option<String>,
) -> Located {
    model::locate(override_path, exists, read)
}

/// The per-user project view created from the template.
pub const DEFAULT_PATH: &str = ".bazelbsp/.bazelproject";

/// Header comment + `derive_targets_from_directories: true` + `directories: .` (hirschgarten
/// `INFERRED_DIRECTORY_PROJECT_VIEW_TEMPLATE`).
pub fn default_template() -> String {
    model::default_template()
}

/// A supported section: name, list or scalar, value type, Markdown docs, deprecation message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SectionDef {
    pub name: &'static str,
    pub list: bool,
    pub ty: ValueType,
    pub doc_markdown: &'static str,
    pub deprecated: Option<&'static str>,
}

/// The type of a section's values (hirschgarten `ProjectViewSectionType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueType {
    Bool,
    Int,
    Path,
    ExcludablePath,
    Label,
    ExcludableLabel,
    /// Commands the flags apply to.
    Flag(&'static [&'static str]),
    Str,
    Glob,
    Enum(&'static [&'static str]),
}

/// Every supported section in hirschgarten's registration order (deprecated ones last).
pub fn sections() -> &'static [SectionDef] {
    &sections::SECTIONS
}

/// Host questions for diagnostics and completion.
#[derive(Clone, Copy)]
pub struct PvContext<'a> {
    /// Whether a project-relative (or absolute) path exists.
    pub exists: &'a dyn Fn(&str) -> bool,
    /// Whether a project-relative path is a directory (currently unused).
    pub is_dir: &'a dyn Fn(&str) -> bool,
    /// Synced target labels for a typed prefix (may return a superset; the host filters).
    pub target_labels: &'a dyn Fn(&str) -> Vec<String>,
}

/// Ids ([`codes`]): unsupported_section, invalid_value, missing_path, unknown_flag, flag_not_allowed,
/// unresolved_import, deprecation (plus `syntax` for parser errors); honours `# suppress: id` (warnings only).
/// `ctx.exists` answers for imports (normalised project-relative path) and for `bazel_binary` /
/// `import_run_configurations` paths (project-relative, or absolute as written). Deprecations carry their quick fix.
pub fn diagnostics(text: &str, ctx: &PvContext) -> Vec<Diag> {
    let env = check::CheckEnv { path_exists: ctx.exists, import_exists: ctx.exists };
    edit::diagnostics(text, &env)
}

/// Section names (with `: ` / `:\n  ` snippets) and `import`/`try_import` at column 0; in a section, values by type:
/// `true`/`false`, enum variants, flags valid for all of the section's commands minus those present, targets from
/// `ctx.target_labels(typed text)` (with the `-` variant), directories (package directories of
/// `ctx.target_labels("//<typed>")` and their parents, plus `.`), known rule-set names for `enabled_rules`.
pub fn completions(text: &str, offset: u32, ctx: &PvContext) -> Vec<CompletionCandidate> {
    complete::completions(text, offset, ctx)
}

/// Section docs, flag docs (via gd-bazelrc).
pub fn hover(text: &str, offset: u32) -> Option<HoverContent> {
    complete::hover(text, offset)
}

/// Quick fixes for the problems intersecting `range`: `python_debug_flags` → `debug_flags` (merge), deprecated
/// `index_*` → `index`, `Suppress '<id>' for item/section` (warnings); and `Merge into the first '<name>' section`
/// for a repeated list section.
pub fn code_actions(text: &str, range: TextRange) -> Vec<Fix> {
    edit::code_actions(text, range)
}

/// `(range, project-rel path)` of import paths and `import_run_configurations` entries inside the project root.
pub fn document_links(text: &str) -> Vec<(TextRange, String)> {
    edit::document_links(text)
}

/// The **only** implementation of project-view → sync patterns (hirschgarten-sync.md §4.3). Project-view paths are
/// project-root-relative; `package_prefix` ("" or "sub/") maps them into the workspace (`.` → `//sub/...`).
/// `has_build_file` takes project-relative dirs. Includes first, excludes after; Err when there are only excludes.
///
/// `targets` entries are used as written (unparsable ones dropped); with `derive_targets_from_directories` every
/// included directory adds `//<prefix><dir>/...` and every excluded one `-//<prefix><dir>/...` (absolute paths are
/// skipped; no `directories` means `.`; only excluded directories is an error). An excluded recursive main-repository
/// pattern whose directory has no BUILD file at or below it (`has_build_file(dir) == Some(false)`, `None` = unknown,
/// kept) is dropped, as Bazel rejects it.
pub fn derived_patterns(
    view: &ProjectView,
    package_prefix: &str,
    has_build_file: &dyn Fn(&str) -> Option<bool>,
) -> Result<Vec<gd_label::patterns::TargetPattern>, String> {
    patterns::derived_patterns(view, package_prefix, has_build_file)
}

/// Add/Exclude actions (HG semantics). Add (`include`): removes `-dir` and adds `dir` unless an included ancestor
/// already covers it; Exclude: removes `dir` and adds `-dir` when it is included (directly or by an ancestor). Both
/// first add `.` when `directories` is missing or empty, and do nothing when the result would not change. A missing
/// section is created at the top of the file. Returns at most one edit.
pub fn edit_directories(text: &str, project_rel_dir: &str, include: bool) -> Vec<Edit> {
    edit::edit_directories(text, project_rel_dir, include)
}

/// How the project view's `directories:` treat a directory ([`directory_coverage`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DirCoverage {
    /// Included by this entry (the nearest included one at or above the directory; `.` when `directories` is empty).
    Included(String),
    /// Excluded by this `-entry` (the nearest excluded one at or above the directory).
    Excluded(String),
    /// Below no entry.
    NotIncluded,
}

/// Whether the project-relative directory `project_rel_dir` is part of the view, with the semantics of the sync's
/// model: an excluded entry at or above the directory wins over every included one (a `-dir` drops everything below
/// it from the language-server files, even below an included `dir/sub`); no `directories` at all means `.`. Entries
/// with absolute or `..` paths, and `-.`, are ignored. Entries are returned normalised (`.` for the root).
pub fn directory_coverage(view: &ProjectView, project_rel_dir: &str) -> DirCoverage {
    let dir = edit::norm_dir(project_rel_dir);
    let covers = |e: &str| e == "." || e == dir || dir.starts_with(&format!("{e}/"));
    let nearest = |excluded: bool| {
        view.directories
            .iter()
            .filter(|d| d.excluded == excluded)
            .map(|d| edit::norm_dir(&d.value))
            // `-.` excludes nothing in the model.
            .filter(|e| !(excluded && e == "."))
            .filter(|e| !e.starts_with('/') && !e.starts_with("..") && covers(e))
            .max_by_key(|e| if e == "." { 0 } else { e.len() + 1 })
    };
    if dir.starts_with('/') || dir.starts_with("..") {
        return DirCoverage::NotIncluded;
    }
    if let Some(e) = nearest(true) {
        return DirCoverage::Excluded(e);
    }
    if view.directories.is_empty() {
        return DirCoverage::Included(".".into());
    }
    nearest(false).map_or(DirCoverage::NotIncluded, DirCoverage::Included)
}

/// For sync-time pattern diagnostics: the range of the first item of `section` equal to `value` (exactly, else after
/// normalising `./`, trailing `/` and a leading `//`).
pub fn line_of_entry(text: &str, section: &str, value: &str) -> Option<TextRange> {
    edit::line_of_entry(text, section, value)
}
