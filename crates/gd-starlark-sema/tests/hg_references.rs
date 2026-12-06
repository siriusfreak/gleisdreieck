//! HG `StarlarkScopeTest` (and other reference tests), re-run against `definition`: the target of the reference at
//! `<caret>` must start at `<target>` (or there must be none).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::string_slice)]

mod common;
use common::*;

/// Cases that depend on typed Starlark (Bazel ≥ 10 type checking, `cast` / `isinstance`), which MVP does not model.
const TYPED: &[&str] = &[
    "type argument of cast resolves to type alias",
    "type argument of isinstance resolves to type alias",
    "type alias used as value resolves to type alias with type checking on Bazel 10",
];

#[test]
fn hg_scope_test() {
    let mut failures = Vec::new();
    let mut ran = 0;
    for c in load_cases("references", "StarlarkScopeTest") {
        if c.unsupported.is_some() || TYPED.contains(&c.name.as_str()) {
            continue;
        }
        ran += 1;
        let (w, _, markers) = case_world(&c);
        let (p, a) = w.parse();
        let caret = markers["caret"];
        let defs = gd_starlark_sema::definition(&p, &a, &w, caret);
        let got: Vec<u32> = defs.iter().filter(|d| d.path == w.path).filter_map(|d| d.range).map(|r| r.start).collect();
        let ok = match markers.get("target") {
            Some(&t) => got == vec![t],
            None => got.is_empty(),
        };
        if !ok {
            failures.push(format!(
                "{}\n{}\n caret {caret} target {:?} got {defs:?}",
                c.name,
                w.text,
                markers.get("target")
            ));
        }
    }
    assert!(failures.is_empty(), "{} of {ran} scope cases failed:\n{}", failures.len(), failures.join("\n\n"));
    assert!(ran >= 65, "only {ran} cases ran");
}
