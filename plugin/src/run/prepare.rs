//! The `run.prepare` command (`runConfigTypes.prepareCommand`; JVM debug via `gd_runtest::argv::debug_patch`; 13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation};

/// `arg == None` → info message (§3.8).
pub fn prepare(p: &mut Gleisdreieck, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
    Ok(None)
}
