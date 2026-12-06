//! Run-related commands: `run.*`, `gutter`, `save-run-config`, `test-*`, `run-*`, `target-actions` (13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation};

pub fn run_command(
    p: &mut Gleisdreieck,
    id: &str,
    ctx: &Invocation,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
    match id {
        "run.prepare" => super::prepare::prepare(p, ctx, arg),
        _ => Err(Error::NotFound(format!("command {id} (not implemented yet)"))),
    }
}
