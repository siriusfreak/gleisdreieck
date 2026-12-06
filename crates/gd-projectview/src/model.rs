//! Typed reading and merging (hirschgarten `ProjectViewSectionType.kt`, `ProjectViewFactory.kt`,
//! `ProjectViewExtensions.kt`), imports (`ImportFactory`), file location (`ProjectViewFileLocalizer`) and the default
//! template (`ProjectViewFileUtils`).

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gd_core::{Diag, Severity, TextRange, paths};

use crate::check::{self, CheckEnv};
use crate::sections::{self, SHARDING_VARIANTS};
use crate::syntax::{self, Block};
use crate::{DEFAULT_PATH, Excludable, LoadedView, Located, ProjectView, ShardingApproach, ValueType};

/// A read section value: list items (validated, excludables keep their `-`) or one scalar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Val {
    List(Vec<String>),
    Scalar(String),
}

/// Sections of one file (imports already expanded), in first-insertion order (Kotlin `LinkedHashMap` semantics).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Partial(Vec<(&'static str, Val)>);

impl Partial {
    /// hirschgarten `mergeSection`: collections are appended, scalars replaced.
    fn merge(&mut self, key: &'static str, v: Val) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some((_, existing)) => match (existing, v) {
                (Val::List(a), Val::List(b)) => a.extend(b),
                (slot, v) => *slot = v,
            },
            None => self.0.push((key, v)),
        }
    }

    fn get(&self, key: &str) -> Option<&Val> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }
}

pub(crate) fn is_bool(v: &str) -> bool {
    v == "true" || v == "false"
}

pub(crate) fn is_int(v: &str) -> bool {
    v.parse::<i32>().is_ok()
}

pub(crate) fn is_label(v: &str) -> bool {
    gd_label::parse(v).is_ok()
}

/// `String.toNioPathOrNull` fails only on NUL characters.
pub(crate) fn is_path(v: &str) -> bool {
    !v.contains('\0')
}

pub(crate) fn enum_value<'a>(variants: &[&'a str], v: &str) -> Option<&'a str> {
    variants.iter().copied().find(|x| x.eq_ignore_ascii_case(v))
}

/// Whether a single item reads as a value of `ty` (`-` already stripped for excludables).
pub(crate) fn valid_value(ty: ValueType, v: &str) -> bool {
    match ty {
        ValueType::Bool => is_bool(v),
        ValueType::Int => is_int(v),
        ValueType::Path | ValueType::ExcludablePath => is_path(v),
        ValueType::Label | ValueType::ExcludableLabel => is_label(v),
        ValueType::Enum(vs) => enum_value(vs, v).is_some(),
        ValueType::Flag(_) | ValueType::Str | ValueType::Glob => true,
    }
}

/// `(excluded, value)` of an excludable item (hirschgarten `excludable()`: a leading `-`).
pub(crate) fn split_excludable(item: &str) -> (bool, &str) {
    match item.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, item),
    }
}

fn valid_item(ty: ValueType, item: &str) -> bool {
    match ty {
        ValueType::ExcludableLabel | ValueType::ExcludablePath => valid_value(ty, split_excludable(item).1),
        _ => valid_value(ty, item),
    }
}

/// hirschgarten `ProjectViewSectionType.readFrom`: a list drops unparsable items; a scalar needs exactly one valid item.
pub(crate) fn read_section(name: &str, items: &[String]) -> Option<(&'static str, Val)> {
    let def = sections::find(name)?;
    if def.list {
        let vals = items.iter().filter(|i| valid_item(def.ty, i)).cloned().collect();
        Some((def.name, Val::List(vals)))
    } else {
        match items {
            [one] if valid_item(def.ty, one) => Some((def.name, Val::Scalar(one.clone()))),
            _ => None,
        }
    }
}

fn list(p: &Partial, key: &str) -> Vec<String> {
    match p.get(key) {
        Some(Val::List(v)) => v.clone(),
        _ => Vec::new(),
    }
}

fn scalar<'p>(p: &'p Partial, key: &str) -> Option<&'p str> {
    match p.get(key) {
        Some(Val::Scalar(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn excludables(items: Vec<String>) -> Vec<Excludable<String>> {
    items
        .into_iter()
        .map(|i| {
            let (excluded, v) = split_excludable(&i);
            Excludable { value: v.trim().to_string(), excluded }
        })
        .collect()
}

/// The typed view (hirschgarten defaults; `python_debug_flags` is appended to `debug_flags`; `index` falls back to
/// the deprecated `index_all_files_in_directories` (`*`) and `index_additional_files_in_directories`).
pub(crate) fn to_view(p: &Partial) -> ProjectView {
    let mut v = ProjectView::default();
    let b = |k: &str| scalar(p, k).map(|s| s == "true");
    v.targets = excludables(list(p, "targets"));
    v.directories = excludables(list(p, "directories"));
    v.derive_targets_from_directories = b("derive_targets_from_directories").unwrap_or(false);
    v.build_flags = list(p, "build_flags");
    v.sync_flags = list(p, "sync_flags");
    v.debug_flags = list(p, "debug_flags");
    v.debug_flags.extend(list(p, "python_debug_flags"));
    v.bazel_binary = scalar(p, "bazel_binary").map(str::to_string);
    v.allow_manual_targets_sync = b("allow_manual_targets_sync").unwrap_or(false);
    if let Some(d) = scalar(p, "import_depth").and_then(|s| s.parse().ok()) {
        v.import_depth = d;
    }
    v.enabled_rules = list(p, "enabled_rules");
    v.aspects_attrs = p.get("aspects_attrs").map(|_| list(p, "aspects_attrs"));
    v.drop_no_ide = b("drop_no_ide").unwrap_or(false);
    v.shard_sync = b("shard_sync").unwrap_or(false);
    if let Some(n) = scalar(p, "target_shard_size").and_then(|s| s.parse::<i32>().ok())
        && let Ok(n) = u32::try_from(n)
    {
        v.target_shard_size = n;
    }
    v.sharding_approach =
        scalar(p, "sharding_approach").and_then(|s| enum_value(SHARDING_VARIANTS, s)).map(|s| match s {
            "expand_and_shard" => ShardingApproach::ExpandAndShard,
            "query_and_shard" => ShardingApproach::QueryAndShard,
            _ => ShardingApproach::ShardOnly,
        });
    v.index = list(p, "index");
    if v.index.is_empty() {
        v.index = if b("index_all_files_in_directories") == Some(true) {
            vec!["*".to_string()]
        } else {
            list(p, "index_additional_files_in_directories")
        };
    }
    v.gazelle_target = scalar(p, "gazelle_target").map(str::to_string);
    v.import_run_configurations = list(p, "import_run_configurations");
    v.run_config_run_with_bazel = b("run_config_run_with_bazel");
    v.test_sources = list(p, "test_sources");
    v
}

/// hirschgarten `ImportFactory.from`: the normalized project-relative path, or `Err(normalized)` when it lies outside
/// the project root (absolute paths count as outside: the project root's absolute path is unknown here).
pub(crate) fn resolve_import(path: &str) -> Result<String, String> {
    let n = paths::normalize(path.trim());
    if n.starts_with('/') || n == ".." || n.starts_with("../") { Err(n) } else { Ok(n) }
}

/// Most nested imports below the main file (main = 0). hirschgarten has no limit (the JVM stack bounds it); here a long
/// chain would overflow the 1 MiB wasm stack, so a deeper import is reported and skipped.
pub(crate) const MAX_IMPORT_DEPTH: usize = 32;
/// Most distinct files read for one load; further imports are reported and skipped.
pub(crate) const MAX_FILES: usize = 1024;
/// Most entries (list items, scalar values, expanded imports) merged into the view. hirschgarten merges a file each
/// time it is imported, so repeated imports can grow the view exponentially; past this budget the rest is reported
/// and skipped.
pub(crate) const MAX_EXPANDED: usize = 250_000;

/// One file's merge steps in block order: its own section values, and the (already parsed) files it imports.
/// Keeping the steps instead of a merged [`Partial`] per file keeps memory linear in the input; the merged view is
/// built once, with [`MAX_EXPANDED`] as the budget.
enum Step {
    Section(&'static str, Val),
    Import { ops: Rc<[Step]>, file: Rc<str>, range: TextRange },
}

struct Loader<'r> {
    read: &'r mut dyn FnMut(&str) -> Option<String>,
    texts: BTreeMap<String, Option<String>>,
    parsed: BTreeMap<String, Rc<[Step]>>,
    in_progress: BTreeSet<String>,
    files: Vec<String>,
    problems: Vec<(String, Diag)>,
}

fn import_problem(range: TextRange, message: String) -> Diag {
    Diag::new(range, Severity::Error, check::codes::UNRESOLVED_IMPORT, message)
}

impl Loader<'_> {
    /// Whether reading `path` would exceed [`MAX_FILES`].
    fn over_file_limit(&self, path: &str) -> bool {
        !self.texts.contains_key(path) && self.texts.len() >= MAX_FILES
    }

    fn fetch(&mut self, path: &str) -> Option<String> {
        if let Some(t) = self.texts.get(path) {
            return t.clone();
        }
        if self.over_file_limit(path) {
            return None;
        }
        let t = (self.read)(path);
        self.texts.insert(path.to_string(), t.clone());
        t
    }

    /// Parses `path` (whose text is `text`, `depth` imports below the main file) into its merge steps.
    fn parse_file(&mut self, path: &str, text: &str, depth: usize) -> Rc<[Step]> {
        if !self.files.iter().any(|f| f == path) {
            self.files.push(path.to_string());
        }
        let file_rc: Rc<str> = Rc::from(path);
        let p = syntax::parse_tree(text);
        // Resolve the imports first so that the checks know which ones exist. Imports cut by a limit count as
        // existing (they get their own problem below).
        let mut resolved_imports = BTreeSet::new();
        let mut cut = BTreeSet::new();
        for b in p.blocks() {
            if let Block::Import { item: Some(item), .. } = b
                && let Ok(target) = resolve_import(syntax::slice(text, item.range))
            {
                if depth >= MAX_IMPORT_DEPTH {
                    if !self.in_progress.contains(&target) {
                        cut.insert(target.clone());
                    }
                    resolved_imports.insert(target);
                } else if self.over_file_limit(&target) {
                    cut.insert(target.clone());
                    resolved_imports.insert(target);
                } else if self.fetch(&target).is_some() {
                    resolved_imports.insert(target);
                }
            }
        }
        let env = CheckEnv { path_exists: &|_| true, import_exists: &|p| resolved_imports.contains(p) };
        for d in check::check(text, &p, &env) {
            self.problems.push((path.to_string(), d));
        }
        // Walk the blocks in order: sections merge their value, imports merge the imported view in place.
        let mut out = Vec::new();
        let file = syntax::to_file(text, &p);
        let mut si = 0usize;
        let mut ii = 0usize;
        for b in p.blocks() {
            match b {
                Block::Section { .. } => {
                    if let Some(s) = file.sections.get(si) {
                        let items: Vec<String> = s.items.iter().map(|(t, _)| t.clone()).collect();
                        if let Some((k, v)) = read_section(&s.name, &items) {
                            out.push(Step::Section(k, v));
                        }
                    }
                    si += 1;
                }
                Block::Import { .. } => {
                    if let Some((_, target_path, range)) = file.imports.get(ii)
                        && let Ok(target) = resolve_import(target_path)
                        && !target_path.is_empty()
                        && resolved_imports.contains(&target)
                    {
                        if cut.contains(&target) {
                            let message = if depth >= MAX_IMPORT_DEPTH {
                                format!(
                                    "'{target}' is not imported: imports are nested more than {MAX_IMPORT_DEPTH} deep"
                                )
                            } else {
                                format!(
                                    "'{target}' is not imported: more than {MAX_FILES} project view files are imported"
                                )
                            };
                            self.problems.push((path.to_string(), import_problem(*range, message)));
                        } else if let Some(ops) = self.import(&target, depth + 1) {
                            out.push(Step::Import { ops, file: file_rc.clone(), range: *range });
                        }
                    }
                    ii += 1;
                }
                Block::Error => {}
            }
        }
        out.into()
    }

    /// hirschgarten `Parser.import`: cycles yield nothing, a file is parsed (and checked) once.
    fn import(&mut self, path: &str, depth: usize) -> Option<Rc<[Step]>> {
        if self.in_progress.contains(path) {
            return None;
        }
        if let Some(p) = self.parsed.get(path) {
            return Some(p.clone());
        }
        let text = self.fetch(path)?;
        self.in_progress.insert(path.to_string());
        let result = self.parse_file(path, &text, depth);
        self.in_progress.remove(path);
        self.parsed.insert(path.to_string(), result.clone());
        Some(result)
    }
}

/// Builds the merged view from the steps (an imported file merges in place each time it is imported).
struct Expander {
    out: Partial,
    budget: usize,
    exhausted: bool,
    /// Imports cut because a reused file nests them deeper than [`MAX_IMPORT_DEPTH`], `(file, range)`.
    cut: Vec<(Rc<str>, TextRange)>,
    cut_seen: BTreeSet<(Rc<str>, u32, u32)>,
}

impl Expander {
    /// Takes `cost` entries from the budget; `false` (budget exhausted, nothing taken) when they do not fit.
    fn take(&mut self, cost: usize) -> bool {
        if cost > self.budget {
            self.exhausted = true;
            return false;
        }
        self.budget -= cost;
        true
    }

    /// Every step costs at least one entry, so the work is bounded by the budget too.
    fn expand(&mut self, steps: &[Step], depth: usize) {
        for s in steps {
            if self.exhausted {
                return;
            }
            match s {
                Step::Section(k, Val::List(items)) => {
                    if self.take(items.len().max(1)) {
                        self.out.merge(k, Val::List(items.clone()));
                    } else if self.budget > 0 {
                        let n = self.budget;
                        self.budget = 0;
                        self.out.merge(k, Val::List(items.iter().take(n).cloned().collect()));
                    }
                }
                Step::Section(k, v) => {
                    if self.take(1) {
                        self.out.merge(k, v.clone());
                    }
                }
                Step::Import { ops, file, range } => {
                    if !self.take(1) {
                        return;
                    }
                    if depth < MAX_IMPORT_DEPTH {
                        self.expand(ops, depth + 1);
                    } else if self.cut_seen.insert((file.clone(), range.start, range.end)) {
                        self.cut.push((file.clone(), *range));
                    }
                }
            }
        }
    }
}

/// See [`crate::load`].
pub(crate) fn load(root_rel: &str, read: &mut dyn FnMut(&str) -> Option<String>) -> LoadedView {
    let main = paths::normalize(root_rel);
    let mut loader = Loader {
        read,
        texts: BTreeMap::new(),
        parsed: BTreeMap::new(),
        in_progress: BTreeSet::new(),
        files: Vec::new(),
        problems: Vec::new(),
    };
    let Some(text) = loader.fetch(&main) else {
        return LoadedView {
            view: ProjectView::default(),
            files: Vec::new(),
            problems: vec![(
                main.clone(),
                import_problem(TextRange::new(0, 0), format!("Project view '{main}' cannot be read")),
            )],
        };
    };
    loader.in_progress.insert(main.clone());
    let steps = loader.parse_file(&main, &text, 0);
    drop(text);
    loader.texts.clear();
    loader.parsed.clear();
    let mut ex = Expander {
        out: Partial::default(),
        budget: MAX_EXPANDED,
        exhausted: false,
        cut: Vec::new(),
        cut_seen: BTreeSet::new(),
    };
    ex.expand(&steps, 0);
    let mut problems = loader.problems;
    for (file, range) in ex.cut {
        let message = format!("Imports are nested more than {MAX_IMPORT_DEPTH} deep; the rest is not imported");
        problems.push((file.to_string(), import_problem(range, message)));
    }
    if ex.exhausted {
        let message = format!("The imports expand to more than {MAX_EXPANDED} entries; the rest is not imported");
        problems.push((main, import_problem(TextRange::new(0, 0), message)));
    }
    LoadedView { view: to_view(&ex.out), files: loader.files, problems }
}

const LEGACY_PATH: &str = "projectview.bazelproject";
const ROOT_PATH: &str = ".bazelproject";
const MANAGED_TEMPLATE: &str = "tools/intellij/.managed.bazelproject";

/// See [`crate::locate`].
pub(crate) fn locate(
    override_path: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
    read: &mut dyn FnMut(&str) -> Option<String>,
) -> Located {
    if let Some(o) = override_path.map(str::trim).filter(|o| !o.is_empty()) {
        let o = paths::normalize(o);
        if exists(&o) {
            return Located::Existing(o);
        }
    }
    for p in [ROOT_PATH, LEGACY_PATH, DEFAULT_PATH] {
        if exists(p) {
            return Located::Existing(p.to_string());
        }
    }
    let raw = read(MANAGED_TEMPLATE).unwrap_or_else(|| TEMPLATE.to_string());
    Located::CreateDefault { path: DEFAULT_PATH.to_string(), contents: format_template(&raw) }
}

/// Kotlin `rawText.format(".")` for the `%s` placeholder (and `%%`); other text is kept.
fn format_template(raw: &str) -> String {
    raw.replace("%%", "\u{0}").replace("%s", ".").replace('\u{0}', "%")
}

/// hirschgarten `INFERRED_DIRECTORY_PROJECT_VIEW_TEMPLATE` after `trimIndent()`.
const TEMPLATE: &str = "# This project view file may be overwritten by the Bazel plugin.\n\
# To use it as default, place it in the Bazel module or workspace root directory.\n\
# For more options, see project view file documentation: https://www.jetbrains.com/help/idea/bazel-project-view.html\n\
\n\
derive_targets_from_directories: true\n\
directories: %s\n";

/// See [`crate::default_template`].
pub(crate) fn default_template() -> String {
    format_template(TEMPLATE)
}
