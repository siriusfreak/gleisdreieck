//! `McpProvider`: read-only tools `bazel_targets`, `bazel_target_info`, `bazel_owners`, `bazel_query`
//! (docs/DESIGN.md §4.11; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation};

pub fn call(p: &mut Gleisdreieck, tool: &str, arguments: &str, ctx: &Invocation) -> Result<String, Error> {
    Err(Error::NotFound(format!("tool {tool} (not implemented yet)")))
}
