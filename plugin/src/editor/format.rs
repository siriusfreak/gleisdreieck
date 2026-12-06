//! buildifier formatting (`formatting` kind; docs/DESIGN.md §4.8; 13a-2): one blocking `run_process` of
//! `buildifier` with the document on stdin.
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13a-2

use crate::state::Gleisdreieck;
use openidea_plugin::language_features::FormatOptions;
use openidea_plugin::providers::Document;
use openidea_plugin::{Error, Range, TextEdit};

pub fn format(
    p: &mut Gleisdreieck,
    doc: &Document,
    range: Option<Range>,
    options: FormatOptions,
) -> Result<Vec<TextEdit>, Error> {
    Ok(Vec::new())
}
