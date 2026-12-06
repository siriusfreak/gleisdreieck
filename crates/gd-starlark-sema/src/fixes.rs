//! Code actions (docs/DESIGN.md §4.7.5): the quick fixes attached to the diagnostics overlapping a range.

use crate::scope::Analysis;
use crate::{World, diag};
use gd_core::{Fix, TextRange};
use gd_starlark_syntax::Parse;

pub(crate) fn code_actions(p: &Parse, a: &Analysis, w: &dyn World, range: TextRange) -> Vec<Fix> {
    let mut out: Vec<Fix> = Vec::new();
    for d in diag::diagnostics(p, a, w) {
        if d.range.start > range.end || range.start > d.range.end {
            continue;
        }
        for f in d.fixes {
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}
