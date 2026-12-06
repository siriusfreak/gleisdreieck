//! Aspect-side index construction (WP8b); the index types live in `gd-index` (§2.4.10a).

use crate::{graph, paths, reduce::InfoSummary};
use gd_core::paths as p;
use gd_index::{IndexSource, Lang, TargetIndex, TargetSummary};
use std::collections::BTreeSet;

/// Languages of a summary, most specific first (HG `inferTargetKind`: the rule tables, then per language plugin:
/// `kotlin_target_info` → Kotlin, JVM → Java, Python, Go), completed by the extensions of the sources.
fn langs(s: &InfoSummary, srcs: &[String]) -> Vec<Lang> {
    let mut out = gd_index::langs_for_kind(&s.kind);
    let mut add = |l: Lang| {
        if !out.contains(&l) {
            out.push(l);
        }
    };
    if let Some(j) = &s.jvm
        && (j.kotlin || !j.jars.is_empty() || j.main_class.is_some() || j.test_class.is_some())
    {
        if j.kotlin {
            add(Lang::Kotlin);
        }
        add(Lang::Java);
    }
    if s.python.is_some() {
        add(Lang::Python);
    }
    if s.go.is_some() {
        add(Lang::Go);
    }
    for f in srcs {
        if let Some(l) = gd_index::lang_of_file(f) {
            add(l);
        }
    }
    out
}

/// The real BUILD file of a main-repository target: `build_file_in(<pkg dir>)` (a workspace-relative path, or a
/// bare file name inside the package directory); `None` when it does not know it.
fn real_build_file(s: &InfoSummary, build_file_in: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if s.external {
        return None;
    }
    let dir = match &s.build_file {
        Some(b) if !b.starts_with('/') => p::parent(b).unwrap_or_default().to_string(),
        _ => s.package_path().to_string(),
    };
    let found = build_file_in(&dir)?;
    let found = found.trim().trim_start_matches("./");
    if found.is_empty() || found.starts_with('/') {
        return None;
    }
    if dir.is_empty() || found.contains('/') { Some(p::normalize(found)) } else { Some(p::join(&dir, found)) }
}

/// One index entry for a summary (no BUILD file).
fn summary_of(s: &InfoSummary) -> TargetSummary {
    let mut t = TargetSummary::new(&s.label, &s.kind, IndexSource::Aspect);
    // HG `inferTargetKind`: `executable_info` promotes a library rule to BINARY; tests stay tests.
    t.is_executable = t.is_executable || (s.executable && !t.is_test);
    t.tags = s.tags.clone();
    t.srcs = s.srcs.iter().filter_map(paths::Place::workspace_rel).map(str::to_string).collect();
    t.langs = langs(s, &t.srcs);
    if let Some(j) = &s.jvm {
        t.main_class = j.main_class.clone();
        t.test_class = j.test_class.clone();
    }
    if let Some(py) = &s.python
        && t.is_runnable()
        && !t.external
    {
        t.main_file = py.main_file.clone();
    }
    t
}

/// build_file: the aspect always reports `<pkg>/BUILD`; the real name (BUILD vs BUILD.bazel) comes from
/// `build_file_in(ws-rel pkg dir)` (plugin: BuildIndex; gd-cli: fs) or the query `location` already in the index.
///
/// Indexes the **imported** targets of `g` (`imported` from [`graph::TargetGraph::imported`]; labels not in the
/// graph are skipped) as [`IndexSource::Aspect`] summaries, with `deps` = their compile, exported and runtime
/// dependencies (display form; the edges behind `executables_for_file`, IFACE-CHANGES WP2b-1). `build_line` is left
/// to the query (merge it over the query index with [`TargetIndex::merge`]).
///
/// The index is **not finished**: its lookup maps (by label, file and package, dependents) are left unbuilt, because
/// the engine only ever merges it ([`TargetIndex::merge`] reads `targets` and `deps` and finishes the destination).
/// Building them here would keep ~36 MiB per 50 000 targets alive from S8b to the S9 merge, the memory peak of a
/// sync (DESIGN.md §2.4.10). Lookups on the returned index still work (a linear scan, or maps built per call); a
/// caller that queries it repeatedly calls [`TargetIndex::finish`] first. Targets come in `imported` order, i.e.
/// sorted by label, with display-form labels (the graph's labels are already display form).
pub fn index_from_graph(
    g: &graph::TargetGraph,
    imported: &BTreeSet<String>,
    build_file_in: &dyn Fn(&str) -> Option<String>,
) -> gd_index::TargetIndex {
    let mut index = TargetIndex::default();
    index.targets.reserve(imported.len());
    for label in imported {
        let Some(s) = g.get(label) else { continue };
        let mut t = summary_of(s);
        t.build_file = real_build_file(s, build_file_in);
        let mut deps: Vec<String> = Vec::new();
        for d in &s.deps {
            if d.kind != crate::reduce::DepKind::Other && !deps.contains(&d.label) {
                deps.push(d.label.clone());
            }
        }
        if !deps.is_empty() {
            index.deps.insert(t.label.clone(), deps);
        }
        index.targets.push(t);
    }
    index
}

#[cfg(test)]
mod tests;
