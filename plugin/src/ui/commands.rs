//! `view.*`, `status-menu`, `copy-label`, `jump-to-build`, `open-label` (13b).
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13b

use crate::state::Gleisdreieck;
use openidea_plugin::{Error, Invocation};

pub fn run_command(
    p: &mut Gleisdreieck,
    id: &str,
    ctx: &Invocation,
    arg: Option<&str>,
) -> Result<Option<String>, Error> {
    Err(Error::NotFound(format!("command {id} (not implemented yet)")))
}
