//! Bazel project sync logic (docs/DESIGN.md §2.4.10): aspect materialisation and rule sets (WP8a), target info,
//! reduction, paths, graph, scope, snapshot and index construction (WP8b), project model (WP8c); v3: affected
//! packages of file changes (`affected`: types by WP19, rules by WP23; docs/DESIGN-v3-daemon.md §5.5.2).
//!
//! This file (module declarations and re-exports) belongs to the integrator; each sub-package owns exactly its module
//! files. WP0 stubs carry a module-level allow line that the owning WP removes.

pub mod affected;
pub mod aspect;
pub mod config;
pub mod gensrc;
pub mod graph;
pub mod info;
pub mod libjars;
pub mod model;
pub mod module_file;
pub mod paths;
pub mod reduce;
pub mod rulesets;
pub mod scope;
pub mod snapshot;

mod index_from_graph;

pub use index_from_graph::index_from_graph;
