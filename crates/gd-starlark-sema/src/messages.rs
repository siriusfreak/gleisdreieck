//! Diagnostic codes and the English messages of HG `StarlarkBundle.properties`
//! (`third_party/hirschgarten/starlark-syntax/docs/StarlarkBundle.properties`; `MessageFormat` quoting resolved:
//! `''` → `'`).

/// Diagnostic codes (= inspection ids, docs/DESIGN.md §4.7.4).
pub mod codes {
    /// Parser errors.
    pub const SYNTAX: &str = "syntax";
    /// HG `StarlarkStringAnnotator`.
    pub const UNTERMINATED_STRING: &str = "unterminated-string";
    /// HG `StarlarkLoadPlacementInspection`.
    pub const LOAD_PLACEMENT: &str = "load-placement";
    /// HG `StarlarkLoadParametersInspection`.
    pub const LOAD_PARAMS: &str = "load-params";
    /// HG `StarlarkLoadPrivateSymbolInspection`.
    pub const LOAD_PRIVATE_SYMBOL: &str = "load-private-symbol";
    /// HG `StarlarkLoadAnnotator`.
    pub const UNRESOLVED_LOAD_SYMBOL: &str = "unresolved-load-symbol";
    /// HG `StarlarkFunctionDeclarationInspection`.
    pub const DEF_IN_BUILD: &str = "def-in-build";
    /// HG `StarlarkStatementContainerPlacementInspection`.
    pub const STATEMENT_PLACEMENT: &str = "statement-placement";
    /// HG `StarlarkControlFlowContextInspection`.
    pub const CONTROL_FLOW: &str = "control-flow";
    /// HG `StarlarkFunctionParameterValidationInspection`.
    pub const PARAM_VALIDATION: &str = "param-validation";
    /// HG `StarlarkFunctionCallValidationInspection`.
    pub const CALL_VALIDATION: &str = "call-validation";
    /// HG `StarlarkDeclarationAnnotator`.
    pub const UNUSED_DECLARATION: &str = "unused-declaration";
    /// HG `StarlarkGlobAnnotator`.
    pub const GLOB_EMPTY: &str = "glob-empty";
    /// HG `StarlarkVariableUsageInspection` (the "not defined" part).
    pub const UNDEFINED_VARIABLE: &str = "undefined-variable";
    /// HG `StarlarkBindingConflictInspection`.
    pub const BINDING_CONFLICT: &str = "binding-conflict";
    /// HG `StarlarkInvalidAssignmentTargetInspection`.
    pub const INVALID_ASSIGNMENT_TARGET: &str = "invalid-assignment-target";
    /// HG `StarlarkAssignmentArityMismatchInspection`.
    pub const ASSIGNMENT_ARITY: &str = "assignment-arity";
    /// HG `StarlarkInvalidDictKeyInspection`.
    pub const DICT_KEY: &str = "dict-key";
    /// HG `StarlarkUnsupportedPythonSyntaxInspection` (operators, chained comparisons, generators, unpacking).
    pub const UNSUPPORTED_PYTHON_SYNTAX: &str = "unsupported-python-syntax";
    /// HG `StarlarkUnsupportedPythonSyntaxInspection` (reserved Python keywords).
    pub const RESERVED_KEYWORD: &str = "reserved-keyword";

    /// Every code [`crate::diagnostics`] can produce.
    pub const ALL: &[&str] = &[
        SYNTAX,
        UNTERMINATED_STRING,
        LOAD_PLACEMENT,
        LOAD_PARAMS,
        LOAD_PRIVATE_SYMBOL,
        UNRESOLVED_LOAD_SYMBOL,
        DEF_IN_BUILD,
        STATEMENT_PLACEMENT,
        CONTROL_FLOW,
        PARAM_VALIDATION,
        CALL_VALIDATION,
        UNUSED_DECLARATION,
        GLOB_EMPTY,
        UNDEFINED_VARIABLE,
        BINDING_CONFLICT,
        INVALID_ASSIGNMENT_TARGET,
        ASSIGNMENT_ARITY,
        DICT_KEY,
        UNSUPPORTED_PYTHON_SYNTAX,
        RESERVED_KEYWORD,
    ];
}

// --- annotators -------------------------------------------------------------------------------------------------
pub(crate) const GLOB_EMPTY_PATTERN: &str =
    "Pattern matches no file. If 'allow_empty' is 'False' (default), each pattern should match at least one file";
pub(crate) const GLOB_EMPTY: &str = "Glob expression resolves to an empty set of files";
pub(crate) const MISSING_CLOSING_TRIPLE_QUOTE: &str = "Missing closing triple quote";
pub(crate) const QUICKFIX_GLOB_ALLOW_EMPTY: &str = "Set allow_empty = True";

pub(crate) fn unresolved_reference(text: &str) -> String {
    format!("Unresolved reference: {text}")
}
pub(crate) fn unused_declaration(kind: &str, name: &str) -> String {
    format!("{kind} \"{name}\" is never used")
}
pub(crate) fn missing_closing_quote(quote: char) -> String {
    format!("Missing closing quote [{quote}]")
}

// --- inspections ------------------------------------------------------------------------------------------------
pub(crate) fn assignment_arity_mismatch(targets: usize, values: usize) -> String {
    format!("Cannot unpack {values} values into {targets} targets.")
}
pub(crate) fn assignment_target_invalid(text: &str) -> String {
    format!("Cannot assign to '{text}'.")
}
pub(crate) const ASSIGNMENT_TARGET_AUGMENTED_SEQUENCE: &str =
    "Cannot perform an augmented assignment on a list or tuple expression.";
pub(crate) fn binding_conflict_cross_kind(name: &str, qualifier: &str) -> String {
    format!("Conflicting {qualifier} declaration of '{name}'.")
}
pub(crate) const BINDING_CONFLICT_ORIGINAL: &str = "Conflicting declaration.";
pub(crate) fn binding_conflict_same_kind(name: &str) -> String {
    format!("'{name}' redeclared at top level.")
}
pub(crate) const BREAK_OUTSIDE_FOR: &str = "Break statement must be inside a for loop.";
pub(crate) const CONTINUE_OUTSIDE_FOR: &str = "Continue statement must be inside a for loop.";
pub(crate) const RETURN_OUTSIDE_FUNCTION: &str = "Return statements must be inside a function.";
pub(crate) const CALL_ARGUMENT_AFTER_KWARGS: &str = "No arguments are allowed after **kwargs.";
pub(crate) fn call_duplicate_named_argument(name: &str) -> String {
    format!("Duplicate named argument: '{name}'.")
}
pub(crate) fn call_missing_required_argument(names: &str) -> String {
    format!("Missing required argument: '{names}'.")
}
pub(crate) const CALL_MULTIPLE_KWARGS_UNPACKING: &str = "Only one **kwargs unpacking is allowed.";
pub(crate) fn call_multiple_values_for_parameter(name: &str) -> String {
    format!("Multiple values for parameter: '{name}'.")
}
pub(crate) fn call_named_parameter_not_found(name: &str) -> String {
    format!("Cannot find a parameter with name: '{name}'.")
}
pub(crate) fn call_not_available_in_environment(name: &str, env: &str, available: &str) -> String {
    format!("Function '{name}' is not available in {env}. Available in: {available}.")
}
pub(crate) const CALL_OVERRIDE_MISSING_DEP: &str = "Missing bazel_dep to be overridden.";
pub(crate) const CALL_POSITIONAL_AFTER_KEYWORD_OR_STAR: &str =
    "Positional argument cannot appear after named argument, *args, or **kwargs.";
pub(crate) const CALL_STAR_AFTER_KWARGS: &str = "*args unpacking must appear before **kwargs.";
pub(crate) const CALL_TOO_MANY_POSITIONAL: &str = "Too many positional arguments.";
pub(crate) fn call_unnamed_arg_with_name(name: &str) -> String {
    format!("This parameter is positional only: '{name}'.")
}
pub(crate) const DICT_KEY_DUPLICATE: &str = "Duplicate dictionary key.";
pub(crate) const DICT_KEY_NOT_HASHABLE: &str = "Dictionary key must be hashable.";
pub(crate) const FOR_PLACEMENT_BUILD: &str = "'for' statement is not allowed in BUILD files. You may inline the loop, \
     move it to a function definition (in a .bzl file), or use a list comprehension.";
pub(crate) const FOR_PLACEMENT_WORKSPACE: &str = "'for' statement is not allowed in WORKSPACE files. You may inline \
     the loop, move it to a function definition (in a .bzl file), or use a list comprehension.";
pub(crate) const FOR_PLACEMENT: &str =
    "'for' statement is not allowed at the top-level. You may move it inside a function or use a comprehension.";
pub(crate) const FUNCTION_DECLARATION_IN_BUILD: &str =
    "Function declaration is not allowed in BUILD files. It can be defined in a .bzl file and then loaded.";
pub(crate) const FUNCTION_DECLARATION_IN_WORKSPACE: &str =
    "Function declaration is not allowed in WORKSPACE files. It can be defined in a .bzl file and then loaded.";
pub(crate) const FUNCTION_DECLARATION_IN_MODULE: &str = "Function declaration is not allowed in module files.";
pub(crate) const IF_PLACEMENT_BUILD: &str = "`if` statements are not allowed in BUILD files. You may move \
     conditional logic to a function definition (in a .bzl file) or use an `if` expression.";
pub(crate) const IF_PLACEMENT_WORKSPACE: &str = "`if` statements are not allowed in WORKSPACE files. You may move \
     conditional logic to a function definition (in a .bzl file) or use an `if` expression.";
pub(crate) const IF_PLACEMENT: &str =
    "'if' statement is not allowed at the top-level. You may move it inside a function or use an `if` expression.";
pub(crate) const LOAD_AFTER_STATEMENT: &str = "Load statements are not allowed after any other statement.";
pub(crate) const LOAD_MISSING_FILENAME: &str =
    "Load statement should specify a filename and at least one symbol to load.";
pub(crate) const LOAD_MISSING_SYMBOL: &str = "Load statement should specify at least one symbol to load.";
pub(crate) const LOAD_NAME_DEFINED_MORE_THAN_ONCE: &str =
    "Load statement should not define the same name more than once.";
pub(crate) const LOAD_NOT_ALLOWED_IN_MODULE: &str = "Load statements are not allowed in MODULE.bazel files.";
pub(crate) const LOAD_NOT_AT_TOP_LEVEL: &str = "Load statements are allowed only at the top level.";
pub(crate) const LOAD_PRIVATE_SYMBOL: &str = "Private symbols cannot be loaded.";
pub(crate) const PARAMETERS_AFTER_KEYWORD_VARIADIC: &str =
    "Function can have at most one **kwargs parameter, and no other parameters are allowed after **kwargs.";
pub(crate) const PARAMETERS_BARE_ASTERISK: &str = "Bare * must be followed by keyword-only parameters.";
pub(crate) fn parameters_duplicate_name(name: &str) -> String {
    format!("Duplicate parameter name '{name}'.")
}
pub(crate) const PARAMETERS_MANDATORY_AFTER_OPTIONAL: &str = "Mandatory parameter cannot follow an optional parameter.";
pub(crate) const PARAMETERS_MULTIPLE_VARIADIC: &str = "Function can have at most one *args parameter.";
pub(crate) fn unsupported_binary_operator(op: &str) -> String {
    format!("Operator '{op}' is not supported in Starlark.")
}
pub(crate) const UNSUPPORTED_CHAINED_COMPARISON: &str = "Chained comparisons are not supported in Starlark.";
pub(crate) const UNSUPPORTED_GENERATOR_EXPRESSION: &str = "Generator expressions are not supported in Starlark.";
pub(crate) const UNSUPPORTED_UNPACKING_EXPRESSION: &str = "Unpacking expressions are not supported in Starlark.";
pub(crate) fn unsupported_keyword(kw: &str) -> String {
    format!("Unsupported keyword: '{kw}'.")
}
pub(crate) fn variable_undefined(name: &str) -> String {
    format!("Variable '{name}' is not defined.")
}

// --- rename -------------------------------------------------------------------------------------------------------
pub(crate) fn rename_target_conflict(name: &str, file: &str) -> String {
    format!("Target '{name}' already exists in file '{file}'")
}
pub(crate) fn rename_name_conflict(name: &str, scope: &str) -> String {
    format!("'{name}' already exists in '{scope}'")
}
