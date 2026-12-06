//! `bazel query` output: `--output=streamed_jsonproto` lines (Bazel's `build.proto` `Target` in proto JSON form),
//! `label_kind` and `label`.
//!
//! Shape verified on 7.5.0 / 8.2.0 / 9.3.3 (fixtures/recorded/VERIFICATION.md U-19): `type`,
//! `rule.{name,ruleClass,location}`, `rule.attribute[].{name,type,stringValue,stringListValue,booleanValue,intValue,
//! explicitlySpecified,nodep}`; with `--proto:default_values=false` unset attributes are absent; `select()` values are
//! flattened into the list; `$rule_implementation_hash` (and any other `$`-attribute) is ignored; `location` is the
//! absolute `<BUILD file>:<line>:<column>`.

use super::CliError;
use std::collections::BTreeMap;

/// One target of the query output.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QueryTarget {
    /// Label as printed (`@@//pkg:name` with `--consistent_labels`).
    pub label: String,
    /// Target kind.
    pub kind: TargetKindQ,
    /// Rule class (`java_library`), rules only.
    pub rule_class: Option<String>,
    /// Attributes by name (rules only; `$`-attributes dropped).
    pub attrs: BTreeMap<String, AttrValue>,
    /// `<abs BUILD path>:<line>:<column>`.
    pub location: Option<String>,
}

/// `Target.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TargetKindQ {
    /// `RULE`.
    Rule,
    /// `SOURCE_FILE`.
    SourceFile,
    /// `GENERATED_FILE`.
    GeneratedFile,
    /// `PACKAGE_GROUP`.
    PackageGroup,
    /// `ENVIRONMENT_GROUP` and anything unknown.
    Other,
}

/// An attribute value, by `Attribute.type`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AttrValue {
    /// `STRING`, `LABEL`, `OUTPUT`, `NODEP_LABEL`, `LICENSE` (`stringValue`, `""` when absent).
    Str(String),
    /// `INTEGER` (`intValue`) and `TRISTATE` (1 yes, 0 no, -1 auto).
    Int(i64),
    /// `BOOLEAN` (`booleanValue`, else `intValue != 0`).
    Bool(bool),
    /// `LABEL_LIST`, `OUTPUT_LIST`, `NODEP_LABEL_LIST` (`stringListValue`).
    Labels(Vec<String>),
    /// `STRING_LIST`, `DISTRIBUTION_SET` (`stringListValue`).
    Strings(Vec<String>),
    /// Dicts, selector lists and other types (value not kept).
    Other,
}

#[derive(serde::Deserialize)]
struct RawTarget {
    #[serde(rename = "type")]
    ty: Option<String>,
    rule: Option<RawBody>,
    #[serde(rename = "sourceFile")]
    source_file: Option<RawBody>,
    #[serde(rename = "generatedFile")]
    generated_file: Option<RawBody>,
    #[serde(rename = "packageGroup")]
    package_group: Option<RawBody>,
    #[serde(rename = "environmentGroup")]
    environment_group: Option<RawBody>,
}

#[derive(serde::Deserialize)]
struct RawBody {
    name: Option<String>,
    #[serde(rename = "ruleClass")]
    rule_class: Option<String>,
    location: Option<String>,
    #[serde(default)]
    attribute: Vec<RawAttr>,
}

#[derive(serde::Deserialize)]
pub(crate) struct RawAttr {
    pub(crate) name: Option<String>,
    #[serde(rename = "type")]
    pub(crate) ty: Option<String>,
    #[serde(rename = "stringValue")]
    pub(crate) string_value: Option<String>,
    #[serde(rename = "stringListValue")]
    pub(crate) string_list_value: Option<Vec<String>>,
    #[serde(rename = "booleanValue")]
    pub(crate) boolean_value: Option<bool>,
    #[serde(rename = "intValue")]
    pub(crate) int_value: Option<i64>,
}

fn attr_value(a: RawAttr) -> AttrValue {
    let ty = a.ty.as_deref().unwrap_or("");
    match ty {
        "STRING" | "LABEL" | "OUTPUT" | "NODEP_LABEL" | "LICENSE" => AttrValue::Str(a.string_value.unwrap_or_default()),
        "LABEL_LIST" | "OUTPUT_LIST" | "NODEP_LABEL_LIST" => AttrValue::Labels(a.string_list_value.unwrap_or_default()),
        "STRING_LIST" | "DISTRIBUTION_SET" => AttrValue::Strings(a.string_list_value.unwrap_or_default()),
        "BOOLEAN" => AttrValue::Bool(a.boolean_value.or(a.int_value.map(|i| i != 0)).unwrap_or(false)),
        "INTEGER" | "TRISTATE" => AttrValue::Int(a.int_value.unwrap_or(0)),
        _ => AttrValue::Other,
    }
}

/// Parses one NDJSON line of `--output=streamed_jsonproto`. Errors: blank line, invalid JSON, missing `type`, body
/// or name.
pub fn parse_streamed_jsonproto_line(line: &str) -> Result<QueryTarget, CliError> {
    let line = line.trim();
    if line.is_empty() {
        return Err(CliError::Parse("empty query output line".to_string()));
    }
    let raw: RawTarget =
        serde_json::from_str(line).map_err(|e| CliError::Parse(format!("query output line is not a target: {e}")))?;
    let ty = raw.ty.ok_or_else(|| CliError::Parse("query target without `type`".to_string()))?;
    let (kind, body) = match ty.as_str() {
        "RULE" => (TargetKindQ::Rule, raw.rule),
        "SOURCE_FILE" => (TargetKindQ::SourceFile, raw.source_file),
        "GENERATED_FILE" => (TargetKindQ::GeneratedFile, raw.generated_file),
        "PACKAGE_GROUP" => (TargetKindQ::PackageGroup, raw.package_group),
        _ => (TargetKindQ::Other, raw.environment_group),
    };
    let body = body.ok_or_else(|| CliError::Parse(format!("query target of type {ty} without its body")))?;
    let label =
        body.name.filter(|n| !n.is_empty()).ok_or_else(|| CliError::Parse("query target without name".into()))?;
    let mut attrs = BTreeMap::new();
    if kind == TargetKindQ::Rule {
        for a in body.attribute {
            let Some(name) = a.name.clone().filter(|n| !n.is_empty() && !n.starts_with('$')) else {
                continue;
            };
            attrs.insert(name, attr_value(a));
        }
    }
    Ok(QueryTarget { label, kind, rule_class: body.rule_class, attrs, location: body.location })
}

/// Start of the label in a `label_kind` line: the first ` //` or ` @` (kinds are words such as `source file`,
/// `java_library rule`).
fn label_start(line: &str) -> Option<usize> {
    let a = line.find(" //");
    let b = line.find(" @");
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn is_label(s: &str) -> bool {
    s.starts_with("//") || s.starts_with('@')
}

/// `--output=label_kind` → `(kind, label)` per line (`genrule rule //p:x`, `source file //p:f.txt`); other lines are
/// skipped.
pub fn parse_label_kind(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let i = label_start(line)?;
            let kind = line.get(..i)?.trim();
            let label = line.get(i + 1..)?.trim();
            (!kind.is_empty() && is_label(label)).then(|| (kind.to_string(), label.to_string()))
        })
        .collect()
}

/// `--output=label` → labels (lines that are not absolute labels are skipped).
pub fn parse_labels(stdout: &str) -> Vec<String> {
    stdout.lines().map(str::trim).filter(|l| is_label(l)).map(str::to_string).collect()
}

/// WORKSPACE rule-set repositories from the [`crate::workspace_external_query`] output (port of HG
/// `BazelWorkspaceExternalRulesetsQueryImpl.parseWorkspaceExternalRulesetNames`): the `name` of every rule whose class
/// contains `git_repository`, or contains `http_archive` and was not generated by a macro other than an
/// `http_archive` wrapper; in output order. Unparsable lines are skipped.
pub fn workspace_ruleset_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| parse_streamed_jsonproto_line(line).ok())
        .filter(|t| t.kind == TargetKindQ::Rule)
        .filter(|t| {
            let class = t.rule_class.as_deref().unwrap_or("");
            if class.contains("git_repository") {
                return true;
            }
            if !class.contains("http_archive") {
                return false;
            }
            match t.attrs.get("generator_function") {
                Some(AttrValue::Str(g)) => g.is_empty() || g.contains("http_archive"),
                _ => true,
            }
        })
        .filter_map(|t| match t.attrs.get("name") {
            Some(AttrValue::Str(n)) if !n.is_empty() => Some(n.clone()),
            _ => None,
        })
        .collect()
}
