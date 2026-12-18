//! Project Structure from the Bazel model (`project-structure.set`, plugin API 1.24, OpenIDEA 0.1.61+;
//! docs/DESIGN-v4-lsp.md §2.6). The writer of the language-server files (in-IDE engine or gleisdreieck-daemon) leaves
//! the contribution in `.bazelbsp/project-structure.json` ([`ps::FILE`], computed by
//! `gd_model_writers::project_structure`); this module hands it to the host:
//!
//! - after every successful sync or model write ([`crate::jvm::after_model_job`]) and when a project is adopted (the
//!   host keeps a contribution in memory only, so every IDE session starts without one);
//! - only with the optional `project.structure` grant: without it nothing is sent and the files stay the only model
//!   (the status says so);
//! - a text equal to the one last applied for the root is not sent again; a file that disappeared clears what was
//!   applied (an empty structure);
//! - the module JDK is the Bazel Java toolchain's home, which the host accepts only when it lists that JDK
//!   (`build.sdks`): a refusal naming the JDK is retried once without module JDKs (the language levels stay).
//!
//! The host removes the contribution itself when the plugin is disabled or uninstalled.

use crate::state::Gleisdreieck;
use gd_engine::gd_model_writers::project_structure::{self as ps, Contribution};
use openidea_plugin::{
    Error, LogLevel, ProjectStructure, StructureDependency, StructureLibrary, StructureModule, host,
};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// The capability.
pub const CAP: &str = "project.structure";

/// What happened for a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// `project.structure` is not granted.
    NotGranted,
    /// No hand-over file (no model yet, or `project.write` missing).
    NoModel,
    /// The same text was applied before.
    Unchanged,
    /// Applied (`jdk` = with module JDKs).
    Applied { roots: usize, excluded: usize, libraries: usize, modules: usize, jdk: bool },
    /// A previously applied contribution was cleared.
    Cleared,
    /// The file could not be parsed or the host refused it.
    Failed(String),
}

impl Outcome {
    /// One line for the status and the self-check (counts only: no names or paths).
    pub fn line(&self) -> String {
        match self {
            Outcome::NotGranted => format!("project structure: not sent (no {CAP} grant; the files are the model)"),
            Outcome::NoModel => "project structure: no model yet".into(),
            Outcome::Unchanged => "project structure: unchanged".into(),
            Outcome::Applied { roots, excluded, libraries, modules, jdk } => format!(
                "project structure: applied ({roots} roots, {excluded} excluded, {libraries} libraries, {modules} \
                 modules{})",
                if *jdk { "" } else { ", module JDK left to the IDE" }
            ),
            Outcome::Cleared => "project structure: cleared".into(),
            Outcome::Failed(kind) => format!("project structure: not applied ({kind})"),
        }
    }
}

#[derive(Default)]
struct Applied {
    /// Hash of the text applied last (`None` = nothing applied).
    hash: Option<u64>,
    /// The last outcome.
    last: Option<Outcome>,
}

thread_local! {
    static STATE: RefCell<BTreeMap<String, Applied>> = const { RefCell::new(BTreeMap::new()) };
}

/// Forgets what was applied (tests; a project that closed).
pub fn forget(root: &str) {
    STATE.with(|s| s.borrow_mut().remove(root));
}

/// The last outcome for a root (Language Support Status).
pub fn last(root: &str) -> Option<Outcome> {
    STATE.with(|s| s.borrow().get(root).and_then(|a| a.last.clone()))
}

fn record(root: &str, hash: Option<Option<u64>>, outcome: Outcome) -> Outcome {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let a = s.entry(root.to_string()).or_default();
        if let Some(h) = hash {
            a.hash = h;
        }
        a.last = Some(outcome.clone());
    });
    outcome
}

/// The SDK record of a contribution.
pub fn to_sdk(c: &Contribution) -> ProjectStructure {
    ProjectStructure {
        source_roots: c.source_roots.clone(),
        test_roots: c.test_roots.clone(),
        resource_roots: c.resource_roots.clone(),
        test_resource_roots: c.test_resource_roots.clone(),
        excluded: c.excluded.clone(),
        libraries: c
            .libraries
            .iter()
            .map(|l| StructureLibrary {
                name: l.name.clone(),
                classes: l.classes.clone(),
                sources: l.sources.clone(),
                javadocs: Vec::new(),
                scope: l.scope.clone(),
            })
            .collect(),
        modules: c
            .modules
            .iter()
            .map(|m| StructureModule {
                path: m.path.clone(),
                jdk: m.jdk.clone(),
                language_level: m.language_level.clone(),
                dependencies: m
                    .dependencies
                    .iter()
                    .map(|d| StructureDependency {
                        kind: d.kind.clone(),
                        target: d.target.clone(),
                        scope: d.scope.clone(),
                        exported: false,
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Whether a host refusal is about a module JDK it does not list (`project_structure::checked`).
fn jdk_refused(e: &Error) -> bool {
    matches!(e, Error::Invalid(m) if m.contains("is not a JDK the IDE lists"))
}

fn kind(e: &Error) -> &'static str {
    match e {
        Error::Denied(_) => "denied: untrusted project or no grant",
        Error::Invalid(_) => "refused as invalid",
        Error::NotFound(_) => "project not open",
        _ => "host error",
    }
}

/// The counts of an applied contribution.
fn applied(c: &Contribution, jdk: bool) -> Outcome {
    Outcome::Applied {
        roots: c.source_roots.len() + c.test_roots.len() + c.resource_roots.len() + c.test_resource_roots.len(),
        excluded: c.excluded.len(),
        libraries: c.libraries.len(),
        modules: c.modules.len(),
        jdk,
    }
}

/// Sends `c` with `set`; a refusal of the module JDK is retried once without module JDKs.
pub fn send(c: &Contribution, mut set: impl FnMut(&ProjectStructure) -> Result<(), Error>) -> Result<Outcome, Error> {
    let has_jdk = c.modules.iter().any(|m| m.jdk.is_some());
    match set(&to_sdk(c)) {
        Err(e) if has_jdk && jdk_refused(&e) => {
            host::log(LogLevel::Info, &format!("gleisdreieck: project structure without module JDKs: {e}"));
            let bare = c.without_jdks();
            set(&to_sdk(&bare)).map(|()| applied(&bare, false))
        }
        r => r.map(|()| applied(c, has_jdk)),
    }
}

/// Hands the root's contribution to the host (module docs).
pub fn apply(p: &Gleisdreieck, root: &str) -> Outcome {
    if !p.caps.has(CAP) {
        return record(root, None, Outcome::NotGranted);
    }
    let Some(project) = host::project_of(root) else { return record(root, None, Outcome::NoModel) };
    let applied = STATE.with(|s| s.borrow().get(root).and_then(|a| a.hash));
    let text = match project.read_file(&gd_core::paths::join(root, ps::FILE)) {
        Ok(t) => t,
        Err(_) if applied.is_some() => {
            // The model went away (files no longer written): clear what this session applied.
            return match project.set_structure(&ProjectStructure::default()) {
                Ok(()) => record(root, Some(None), Outcome::Cleared),
                Err(e) => record(root, None, Outcome::Failed(kind(&e).into())),
            };
        }
        Err(_) => return record(root, None, Outcome::NoModel),
    };
    let hash = gd_core::fnv1a64(text.as_bytes());
    if applied == Some(hash) {
        return record(root, None, Outcome::Unchanged);
    }
    let Some(c) = Contribution::parse(&text) else {
        return record(root, None, Outcome::Failed("unreadable .bazelbsp/project-structure.json".into()));
    };
    for w in &c.warnings {
        host::log(LogLevel::Warn, &format!("gleisdreieck: project structure: {w}"));
    }
    let result = send(&c, |st| project.set_structure(st));
    match result {
        Ok(outcome) => {
            crate::selfcheck::record_nudge(outcome.line());
            record(root, Some(Some(hash)), outcome)
        }
        Err(e) => {
            host::log(LogLevel::Warn, &format!("gleisdreieck: project-structure.set: {e}"));
            let outcome = Outcome::Failed(kind(&e).into());
            crate::selfcheck::record_nudge(outcome.line());
            record(root, None, outcome)
        }
    }
}

#[cfg(test)]
mod tests;
