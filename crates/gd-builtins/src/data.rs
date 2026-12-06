//! On-disk formats: the raw hirschgarten signature schema and the merged `data/builtins.json`.
//!
//! The raw schema is HG `BazelGlobalFunction` / `BazelGlobalFunctionParameter`
//! (`HG/intellij.bazel.core/src/org/jetbrains/bazel/languages/starlark/bazel/BazelGlobalFunctions.kt`), used verbatim by
//! the 17 `builtins@<ver>.json` files and the two stardoc files (`rules_go@v0.61.1.json`, `rules_kotlin@v2.4.0.json`).
//!
//! The merged file is written by `xtask gen-builtins` (WP3) and read by [`crate::builtins`]. Every distinct function
//! definition (by content) is stored once with the indices of the Bazel versions that contain it; parameter
//! definitions and documentation strings are pooled as well, which keeps the 17 versions at < 1 MiB:
//!
//! ```text
//! { "format": 1, "source": {..}, "versions": ["7.5.0", ..], "inputs": [{"path", "sha256", "bytes"}, ..],
//!   "docs": ["<html>", ..], "params": [MergedParam, ..], "functions": [MergedFunction, ..] }
//! ```
//!
//! The stardoc files are not merged; they are copied verbatim to `data/stardoc/` and parsed with [`RawFunction`].

use serde::{Deserialize, Serialize};

/// Version of the merged format written by `xtask gen-builtins`.
pub const MERGED_FORMAT: u32 = 1;

/// The merged data file (`data/builtins.json`), embedded at compile time.
pub const BUILTINS_JSON: &str = include_str!("../data/builtins.json");

/// File name of the rules_go stardoc copy in `data/stardoc/` (verbatim HG `bazelSignatures/rules_go@v0.61.1.json`).
pub const RULES_GO_FILE: &str = "rules_go@v0.61.1.json";
/// File name of the rules_kotlin stardoc copy in `data/stardoc/` (verbatim HG `bazelSignatures/rules_kotlin@v2.4.0.json`).
pub const RULES_KOTLIN_FILE: &str = "rules_kotlin@v2.4.0.json";

/// Content of `data/stardoc/rules_go@v0.61.1.json`.
pub const RULES_GO_JSON: &str = include_str!("../data/stardoc/rules_go@v0.61.1.json");
/// Content of `data/stardoc/rules_kotlin@v2.4.0.json`.
pub const RULES_KOTLIN_JSON: &str = include_str!("../data/stardoc/rules_kotlin@v2.4.0.json");

/// One function of the raw HG schema (`BazelGlobalFunction`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RawFunction {
    /// Global symbol name.
    pub name: String,
    /// HTML documentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// Subset of `BZL`, `BUILD`, `MODULE`, `REPO`, `VENDOR`.
    #[serde(default)]
    pub environment: Vec<String>,
    /// Parameters in declaration order.
    #[serde(default)]
    pub params: Vec<RawParam>,
    /// Absent (or `NoneType`) for statement-like functions.
    #[serde(rename = "returnType", default, skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
}

/// One parameter of the raw HG schema (`BazelGlobalFunctionParameter`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RawParam {
    /// Name; `*args` / `**kwargs` keep their stars.
    pub name: String,
    /// HTML documentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// Default value as Starlark source text.
    #[serde(rename = "defaultValue", default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    /// May be passed by keyword.
    #[serde(default)]
    pub named: bool,
    /// May be passed positionally.
    #[serde(default)]
    pub positional: bool,
    /// Must be passed.
    #[serde(default)]
    pub required: bool,
    /// Other names a call may use for this parameter.
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Where the merged data came from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MergedSource {
    /// Upstream repository URL.
    pub repository: String,
    /// Upstream commit (`unknown` when the generator could not determine it).
    pub commit: String,
    /// Directory of the signature files inside the upstream repository.
    pub directory: String,
}

/// One raw input of the generator with its SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedInput {
    /// Path relative to [`MergedSource::directory`] (e.g. `builtins/builtins@9.3.0.json`).
    pub path: String,
    /// Lowercase hex SHA-256 of the raw file.
    pub sha256: String,
    /// Size of the raw file in bytes.
    pub bytes: u64,
}

/// A pooled parameter definition of the merged file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MergedParam {
    /// Name; `*args` / `**kwargs` keep their stars.
    pub name: String,
    /// Index into [`Merged::docs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<u32>,
    /// Default value as Starlark source text.
    #[serde(rename = "defaultValue", default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    /// May be passed by keyword.
    pub named: bool,
    /// May be passed positionally.
    pub positional: bool,
    /// Must be passed.
    pub required: bool,
    /// Other names a call may use for this parameter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// A distinct function definition of the merged file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MergedFunction {
    /// Global symbol name.
    pub name: String,
    /// Index into [`Merged::docs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<u32>,
    /// Raw environment names, in upstream order.
    pub environment: Vec<String>,
    /// Indices into [`Merged::params`], in declaration order.
    pub params: Vec<u32>,
    /// Absent (or `NoneType`) for statement-like functions.
    #[serde(rename = "returnType", default, skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
    /// Indices into [`Merged::versions`] of the versions that contain exactly this definition (ascending).
    pub versions: Vec<u32>,
}

/// The merged data file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Merged {
    /// [`MERGED_FORMAT`].
    pub format: u32,
    /// Upstream origin.
    pub source: MergedSource,
    /// The shipped Bazel versions, ascending (equals [`crate::AVAILABLE_VERSIONS`]).
    pub versions: Vec<String>,
    /// The raw inputs (17 builtins files, then the two stardoc files) with their hashes.
    pub inputs: Vec<MergedInput>,
    /// Pooled HTML documentation strings.
    pub docs: Vec<String>,
    /// Pooled parameter definitions.
    pub params: Vec<MergedParam>,
    /// Distinct function definitions, sorted by name, then by first version.
    pub functions: Vec<MergedFunction>,
}

impl Merged {
    /// Parses a merged file.
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("builtins.json: {e}"))
    }

    /// The raw functions of the version with index `version` (into [`Merged::versions`]), in merged order.
    /// Dangling pool indices are skipped (they cannot occur in generated data).
    pub fn raw_functions(&self, version: u32) -> Vec<RawFunction> {
        let doc = |i: Option<u32>| i.and_then(|i| self.docs.get(i as usize)).cloned();
        self.functions
            .iter()
            .filter(|f| f.versions.contains(&version))
            .map(|f| RawFunction {
                name: f.name.clone(),
                doc: doc(f.doc),
                environment: f.environment.clone(),
                params: f
                    .params
                    .iter()
                    .filter_map(|&i| self.params.get(i as usize))
                    .map(|p| RawParam {
                        name: p.name.clone(),
                        doc: doc(p.doc),
                        default_value: p.default_value.clone(),
                        named: p.named,
                        positional: p.positional,
                        required: p.required,
                        aliases: p.aliases.clone(),
                    })
                    .collect(),
                return_type: f.return_type.clone(),
            })
            .collect()
    }
}

/// Parses a raw signature file (a JSON array of [`RawFunction`]).
pub fn parse_raw(text: &str) -> Result<Vec<RawFunction>, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// Builds the merged structure from the raw files of each version (`per_version[i]` belongs to `versions[i]`).
///
/// Deterministic: functions are sorted by name, then by their first version; parameters and docs are pooled in
/// first-use order of that sorted function list.
pub fn merge(
    source: MergedSource,
    versions: &[&str],
    per_version: &[Vec<RawFunction>],
    inputs: Vec<MergedInput>,
) -> Merged {
    use std::collections::BTreeMap;
    // Distinct definitions (by full content) → the versions containing them; `order` keeps first-seen order.
    let mut by_def: BTreeMap<&RawFunction, Vec<u32>> = BTreeMap::new();
    let mut order: Vec<&RawFunction> = Vec::new();
    for (vi, funcs) in per_version.iter().enumerate() {
        for f in funcs {
            let entry = by_def.entry(f).or_default();
            if entry.is_empty() {
                order.push(f);
            }
            let vi = u32::try_from(vi).unwrap_or(u32::MAX);
            if entry.last() != Some(&vi) {
                entry.push(vi);
            }
        }
    }
    let mut defs: Vec<(&RawFunction, Vec<u32>)> =
        order.into_iter().map(|f| (f, by_def.get(f).cloned().unwrap_or_default())).collect();
    // Stable sort keeps first-seen order among equal keys.
    defs.sort_by(|(a, av), (b, bv)| a.name.cmp(&b.name).then(av.first().cmp(&bv.first())));

    let mut docs: Vec<String> = Vec::new();
    let mut doc_ix: BTreeMap<String, u32> = BTreeMap::new();
    let mut intern = |s: &Option<String>| -> Option<u32> {
        let s = s.as_ref()?;
        if let Some(&i) = doc_ix.get(s) {
            return Some(i);
        }
        let i = u32::try_from(docs.len()).unwrap_or(u32::MAX);
        docs.push(s.clone());
        doc_ix.insert(s.clone(), i);
        Some(i)
    };
    let mut params: Vec<MergedParam> = Vec::new();
    let mut param_ix: BTreeMap<MergedParam, u32> = BTreeMap::new();
    let mut functions = Vec::with_capacity(defs.len());
    for (f, vers) in defs {
        let doc = intern(&f.doc);
        let mut pis = Vec::with_capacity(f.params.len());
        for p in &f.params {
            let mp = MergedParam {
                name: p.name.clone(),
                doc: intern(&p.doc),
                default_value: p.default_value.clone(),
                named: p.named,
                positional: p.positional,
                required: p.required,
                aliases: p.aliases.clone(),
            };
            let i = match param_ix.get(&mp) {
                Some(&i) => i,
                None => {
                    let i = u32::try_from(params.len()).unwrap_or(u32::MAX);
                    params.push(mp.clone());
                    param_ix.insert(mp, i);
                    i
                }
            };
            pis.push(i);
        }
        functions.push(MergedFunction {
            name: f.name.clone(),
            doc,
            environment: f.environment.clone(),
            params: pis,
            return_type: f.return_type.clone(),
            versions: vers,
        });
    }
    Merged {
        format: MERGED_FORMAT,
        source,
        versions: versions.iter().map(|v| (*v).to_string()).collect(),
        inputs,
        docs,
        params,
        functions,
    }
}

/// Serialises the merged file deterministically: valid JSON with one array element per line (line-diffable, compact).
pub fn render_merged(m: &Merged) -> String {
    fn arr<T: Serialize>(out: &mut String, key: &str, items: &[T], last: bool) {
        out.push_str(&format!("\"{key}\": ["));
        for (i, it) in items.iter().enumerate() {
            out.push_str(if i == 0 { "\n" } else { ",\n" });
            out.push_str(&serde_json::to_string(it).unwrap_or_else(|_| "null".to_string()));
        }
        out.push_str(if items.is_empty() { "]" } else { "\n]" });
        out.push_str(if last { "\n" } else { ",\n" });
    }
    let mut out = String::from("{\n");
    out.push_str(&format!("\"format\": {},\n", m.format));
    out.push_str(&format!(
        "\"source\": {},\n",
        serde_json::to_string(&m.source).unwrap_or_else(|_| "null".to_string())
    ));
    out.push_str(&format!(
        "\"versions\": {},\n",
        serde_json::to_string(&m.versions).unwrap_or_else(|_| "[]".to_string())
    ));
    arr(&mut out, "inputs", &m.inputs, false);
    arr(&mut out, "docs", &m.docs, false);
    arr(&mut out, "params", &m.params, false);
    arr(&mut out, "functions", &m.functions, true);
    out.push_str("}\n");
    out
}
