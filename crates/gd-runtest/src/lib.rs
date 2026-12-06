//! Run/test mapping (docs/DESIGN.md §2.4.12, WP10): source → target → test filter, run-configuration ids and argv,
//! test output → test tree, rerun, `--script_path` parser.
//!
//! Behaviour is ported from hirschgarten (`HG/`, Apache-2.0); see the module docs for the source of each part.

pub mod argv;
pub mod configs;
pub mod detect;
pub mod filter;
pub mod ids;
pub mod script;
pub mod testtree;

#[cfg(test)]
mod tests;
