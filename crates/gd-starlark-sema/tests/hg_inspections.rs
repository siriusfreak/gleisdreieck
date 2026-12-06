//! HG inspection and annotator tests, re-run against `diagnostics` (cases extracted verbatim from
//! `pluginTests/test/.../starlark/{inspection,annotation}/*Test.kt`; see third_party/.../starlark-sema/PROVENANCE.md).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::string_slice)]

mod common;
use common::*;

fn real(w: TestWorld) -> TestWorld {
    w.real_builtins("9.3.0")
}

fn same(w: TestWorld) -> TestWorld {
    w
}

#[test]
fn hg_assignment_arity_mismatch() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkAssignmentArityMismatchInspectionTest",
        &["assignment-arity"],
        &[],
        &same,
    );
    assert_cases("arity", r, 15);
}

#[test]
fn hg_binding_conflict() {
    let skip = [(
        "assignment and type alias should highlight same-kind global conflict with type checking",
        "typed Starlark (Bazel 10 type checking) is not supported in MVP",
    )];
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkBindingConflictInspectionTest",
        &["binding-conflict"],
        &skip,
        &same,
    );
    assert_cases("binding-conflict", r, 19);
}

#[test]
fn hg_control_flow() {
    let r =
        run_highlighting_cases("inspection", "StarlarkControlFlowContextInspectionTest", &["control-flow"], &[], &same);
    assert_cases("control-flow", r, 6);
}

#[test]
fn hg_call_validation() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkFunctionCallValidationInspectionTest",
        &["call-validation"],
        &[],
        &|w| w.own_builtins(call_validation_builtins()),
    );
    assert_cases("call-validation", r, 39);
}

#[test]
fn hg_function_declaration() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkFunctionDeclarationInspectionTest",
        &["def-in-build"],
        &[],
        &same,
    );
    assert_cases("def-in-build", r, 4);
}

#[test]
fn hg_parameter_validation() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkFunctionParameterValidationInspectionTest",
        &["param-validation"],
        &[],
        &same,
    );
    assert_cases("param-validation", r, 16);
}

#[test]
fn hg_invalid_assignment_target() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkInvalidAssignmentTargetInspectionTest",
        &["invalid-assignment-target"],
        &[],
        &same,
    );
    assert_cases("invalid-assignment-target", r, 20);
}

#[test]
fn hg_invalid_dict_key() {
    let r = run_highlighting_cases("inspection", "StarlarkInvalidDictKeyInspectionTest", &["dict-key"], &[], &same);
    assert_cases("dict-key", r, 28);
}

#[test]
fn hg_load_parameters() {
    let r = run_highlighting_cases("inspection", "StarlarkLoadParametersInspectionTest", &["load-params"], &[], &same);
    assert_cases("load-params", r, 8);
}

#[test]
fn hg_load_placement() {
    let r =
        run_highlighting_cases("inspection", "StarlarkLoadPlacementInspectionTest", &["load-placement"], &[], &same);
    assert_cases("load-placement", r, 7);
}

#[test]
fn hg_load_private_symbol() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkLoadPrivateSymbolInspectionTest",
        &["load-private-symbol"],
        &[],
        &same,
    );
    assert_cases("load-private-symbol", r, 7);
}

#[test]
fn hg_statement_placement() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkStatementContainerPlacementInspectionTest",
        &["statement-placement"],
        &[],
        &same,
    );
    assert_cases("statement-placement", r, 10);
}

#[test]
fn hg_unsupported_python_syntax() {
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkUnsupportedPythonSyntaxInspectionTest",
        &["unsupported-python-syntax", "reserved-keyword"],
        &[],
        &same,
    );
    assert_cases("unsupported-python-syntax", r, 15);
}

#[test]
fn hg_variable_usage() {
    let skip = [
        ("cast call in a typed file should not be highlighted", "typed Starlark (`cast`) is not supported in MVP"),
        (
            "type alias used as value should not be highlighted with type checking on Bazel 10",
            "typed Starlark (Bazel 10 type checking) is not supported in MVP",
        ),
    ];
    let r = run_highlighting_cases(
        "inspection",
        "StarlarkVariableUsageInspectionTest",
        &["undefined-variable"],
        &skip,
        &real,
    );
    assert_cases("undefined-variable", r, 40);
}

#[test]
fn hg_load_annotator() {
    let r = run_highlighting_cases("annotation", "StarlarkLoadAnnotatorTest", &["unresolved-load-symbol"], &[], &same);
    assert_cases("unresolved-load-symbol", r, 2);
}

#[test]
fn hg_glob_annotator() {
    let r = run_highlighting_cases("annotation", "StarlarkGlobAnnotatorTest", &["glob-empty"], &[], &same);
    assert_cases("glob-empty", r, 15);
}

#[test]
fn hg_unused_declaration() {
    let r = run_highlighting_cases("annotation", "StarlarkUnusedDeclarationTest", &["unused-declaration"], &[], &same);
    assert_cases("unused-declaration", r, 10);
}

#[test]
fn hg_string_annotator() {
    let r = run_highlighting_cases("annotation", "StarlarkStringAnnotatorTest", &["unterminated-string"], &[], &same);
    assert_cases("unterminated-string", r, 2);
}

#[test]
fn hg_module_override_insight() {
    // The two navigation cases of this class are in navigation.rs (`module_override_navigates_to_bazel_dep`).
    let r = run_highlighting_cases("references", "ModuleOverrideInsightTest", &["call-validation"], &[], &|w| {
        w.real_builtins("9.1.0")
    });
    assert_cases("module-override", r, 1);
}
