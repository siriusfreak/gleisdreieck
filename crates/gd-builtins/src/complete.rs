//! Completion and signature-help engine over [`Builtins`] (port of HG `BazelGlobalFunctionCompletionContributor` and
//! `StarlarkArgumentCompletionContributor`). Position analysis (statement position, callee, already-passed
//! arguments, active argument) is the caller's job (WP4); this module turns its answers into candidates.

use super::{Builtins, Env, Function, Origin, ParamKind, docs};
use gd_core::{CompletionCandidate, CompletionKind, SignatureInfo};

/// HG `LIST_LITERAL_COMPLETION_FUNCTIONS`: inserted as `name(["$0"])`.
pub const LIST_LITERAL_FUNCTIONS: &[&str] = &["glob", "exports_files", "licenses"];

/// HG sorts argument items above everything else (`PrioritizedLookupElement` priority 1.0); this sort-text prefix
/// gives the same effect when merged with other candidates (whose sort text is their label).
pub const ARGUMENT_SORT_PREFIX: &str = "0_";

/// Global functions for `env`. In statement position all of them, elsewhere only functions with a return value
/// (HG `isInStatementPosition`). Insert `name($0)` snippet; `glob`/`exports_files`/`licenses` → `name(["$0"])` (HG).
/// Sorted by name.
pub fn function_candidates(b: &Builtins, env: Env, statement_position: bool) -> Vec<CompletionCandidate> {
    b.all(env).filter(|f| statement_position || !f.is_statement_like()).map(function_candidate).collect()
}

/// The completion item of one global function (also for [`crate::type_check_functions`], which callers add where
/// typed Starlark is enabled).
pub fn function_candidate(f: &Function) -> CompletionCandidate {
    let insert = if LIST_LITERAL_FUNCTIONS.contains(&f.name.as_str()) {
        format!("{}([\"$0\"])", f.name)
    } else {
        format!("{}($0)", f.name)
    };
    let detail = match f.origin {
        Origin::RulesGo => Some("rules_go".to_string()),
        Origin::RulesKotlin => Some("rules_kotlin".to_string()),
        Origin::Bazel | Origin::Synthetic => {
            f.return_type.as_deref().filter(|t| !matches!(*t, "unknown" | "NoneType")).map(|t| format!("-> {t}"))
        }
    };
    CompletionCandidate {
        label: f.name.clone(),
        insert,
        snippet: true,
        kind: CompletionKind::Function,
        detail,
        doc_markdown: Some(signature_doc(f)),
        sort: None,
        replace: None,
        filter: None,
    }
}

/// Signature code block plus the first paragraph of the doc (the full doc is the hover's job).
fn signature_doc(f: &Function) -> String {
    let mut s = format!("```starlark\n{}\n```", f.signature_line());
    if let Some(summary) = f.doc_html.as_deref().map(docs::summary).filter(|d| !d.is_empty()) {
        s.push_str("\n\n");
        s.push_str(&summary);
    }
    s
}

/// The parameters of `f` not yet passed (`already` = argument names of the call; a parameter is passed when any of
/// them equals its name or one of its aliases). Keyword parameters insert `"name = $0,"`; a default of `''` / `""` /
/// `[]` / `{}` puts the caret inside it (`name = [$0],`) (HG StarlarkArgumentCompletionContributor). Positional-only
/// parameters insert their bare name (HG: no insert handler). `*args` / `**kwargs` are not offered (deviation: HG
/// lists them, but `**kwargs = ` is never valid). Declaration order; sort text puts them above other candidates.
pub fn argument_candidates(f: &Function, already: &[&str]) -> Vec<CompletionCandidate> {
    f.params
        .iter()
        .filter(|p| p.kind == ParamKind::Normal)
        .filter(|p| !already.iter().any(|a| p.has_name_or_alias(a)))
        .enumerate()
        .map(|(i, p)| {
            let (insert, snippet) = if p.named {
                let value = match p.default.as_deref() {
                    Some("''") => "'$0'",
                    Some("\"\"") => "\"$0\"",
                    Some("[]") => "[$0]",
                    Some("{}") => "{$0}",
                    _ => "$0",
                };
                (format!("{} = {value},", p.name), true)
            } else {
                (p.name.clone(), false)
            };
            let detail =
                if p.required { Some("required".to_string()) } else { p.default.as_ref().map(|d| format!("= {d}")) };
            CompletionCandidate {
                label: p.name.clone(),
                insert,
                snippet,
                kind: CompletionKind::Property,
                detail,
                doc_markdown: p.doc_html.as_deref().map(docs::html_to_markdown).filter(|d| !d.is_empty()),
                sort: Some(format!("{ARGUMENT_SORT_PREFIX}{i:03}_{}", p.name)),
                replace: None,
                filter: None,
            }
        })
        .collect()
}

/// Signature help: label = [`Function::signature_line`], one entry per parameter (label = [`crate::Param::label`],
/// which occurs verbatim in the signature label; locate it with [`param_ranges`], never by first occurrence), doc =
/// first paragraph of the function doc.
pub fn signature(f: &Function, active_arg: ActiveArg) -> SignatureInfo {
    SignatureInfo {
        label: f.signature_line(),
        doc_markdown: f.doc_html.as_deref().map(docs::summary).filter(|d| !d.is_empty()),
        params: f
            .params
            .iter()
            .map(|p| (p.label(), p.doc_html.as_deref().map(docs::html_to_markdown).filter(|d| !d.is_empty())))
            .collect(),
        active_param: active_param(f, &active_arg),
    }
}

/// UTF-8 byte range of each parameter label inside `info.label`, found by searching **sequentially** (each label after
/// the end of the previous one). Consumers must use these ranges (SDK `ParameterLabel::Offsets`, after UTF-16
/// conversion) rather than passing the label text: the host resolves a text label to its *first* occurrence
/// (`OI/crates/ide-host/src/plugins/language_features.rs`), which is wrong for e.g. `licenses` after
/// `applicable_licenses`, `tags=[]` or `local` (dozens of builtins). `None` for a label that does not occur.
pub fn param_ranges(info: &SignatureInfo) -> Vec<Option<(usize, usize)>> {
    // Parameters start after the opening parenthesis (so a label never matches inside the function name).
    let mut from = info.label.find('(').map_or(0, |i| i + 1);
    info.params
        .iter()
        .map(|(label, _)| {
            let start = from + info.label.get(from..)?.find(label.as_str())?;
            let end = start + label.len();
            from = end;
            Some((start, end))
        })
        .collect()
}

/// Index of the parameter that `arg` binds to (call binding as in HG's call validation, §14.1 of the research note):
/// the n-th positional argument binds to the n-th positional parameter, then to `*args`; a keyword argument binds to
/// the parameter with that name or alias, else to `**kwargs`.
pub fn active_param(f: &Function, arg: &ActiveArg) -> Option<u32> {
    let ix = match arg {
        ActiveArg::None => None,
        ActiveArg::Positional(n) => {
            let n = usize::try_from(*n).unwrap_or(usize::MAX);
            f.params
                .iter()
                .enumerate()
                .filter(|(_, p)| p.positional && p.kind == ParamKind::Normal)
                .nth(n)
                .map(|(i, _)| i)
                .or_else(|| f.params.iter().position(|p| p.kind == ParamKind::VarArgs))
        }
        ActiveArg::Named(name) => f
            .params
            .iter()
            .position(|p| p.kind == ParamKind::Normal && p.has_name_or_alias(name))
            .or_else(|| f.params.iter().position(|p| p.kind == ParamKind::KwArgs)),
    };
    ix.and_then(|i| u32::try_from(i).ok())
}

/// The argument at the caret, as determined by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ActiveArg {
    /// The n-th (0-based) positional argument.
    Positional(u32),
    /// A keyword argument with this name.
    Named(String),
    /// Not inside an argument (or after `*x` / `**x`).
    None,
}
