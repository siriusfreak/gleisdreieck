//! Bazel builtin rule/function data and the completion/hover/signature engine (docs/DESIGN.md §2.4.4, WP3).
//!
//! Data: `data/builtins.json` (merged by `xtask gen-builtins` from hirschgarten `bazelSignatures/builtins/**`) plus the
//! verbatim rules_go / rules_kotlin stardoc files in `data/stardoc/`, embedded with `include_str!` (see [`data`]).
//! Never loaded inside `activate` or an editor call (warm-up only, §3.6).
//!
//! Port of HG `C/languages/starlark/bazel/{BazelGlobalFunctions,BazelBuiltinFunctionProvider,
//! BazelStardocFunctionProvider,StarlarkTypeCheckFunctions}.kt`. The three HG providers (versioned builtins, stardoc,
//! typed-Starlark `cast`/`isinstance`) map to: [`builtins`] (builtins + stardoc, in that order) and
//! [`type_check_functions`] (only valid where typed Starlark is enabled; the caller decides, HG
//! `isStarlarkTypeSyntaxEnabled`).

use std::collections::BTreeMap;
use std::sync::OnceLock;

pub mod complete;
pub mod data;
pub mod docs;

/// Starlark evaluation environment of a file (HG `Environment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum Env {
    /// `.bzl` (and every other non-special Starlark file, e.g. `.star`, `WORKSPACE.bzlmod`).
    Bzl,
    /// `BUILD`, `BUILD.bazel`.
    Build,
    /// `MODULE.bazel`, `*.MODULE.bazel`, `WORKSPACE`, `WORKSPACE.bazel`.
    Module,
    /// `REPO.bazel`.
    Repo,
    /// `VENDOR.bazel`.
    Vendor,
}

impl Env {
    /// All environments, in declaration order.
    pub const ALL: [Env; 5] = [Env::Bzl, Env::Build, Env::Module, Env::Repo, Env::Vendor];

    /// The upstream data name (`BZL`, `BUILD`, `MODULE`, `REPO`, `VENDOR`).
    pub fn as_str(self) -> &'static str {
        match self {
            Env::Bzl => "BZL",
            Env::Build => "BUILD",
            Env::Module => "MODULE",
            Env::Repo => "REPO",
            Env::Vendor => "VENDOR",
        }
    }

    /// Inverse of [`Env::as_str`].
    pub fn parse(s: &str) -> Option<Env> {
        Env::ALL.into_iter().find(|e| e.as_str() == s)
    }

    fn bit(self) -> u8 {
        match self {
            Env::Bzl => 1,
            Env::Build => 2,
            Env::Module => 4,
            Env::Repo => 8,
            Env::Vendor => 16,
        }
    }
}

/// Bit set of [`Env`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub struct EnvSet(u8);

impl EnvSet {
    /// The empty set.
    pub const EMPTY: EnvSet = EnvSet(0);
    /// Every environment.
    pub const ALL: EnvSet = EnvSet(31);

    /// Whether `env` is in the set.
    pub fn contains(self, env: Env) -> bool {
        self.0 & env.bit() != 0
    }

    /// The set plus `env`.
    #[must_use]
    pub fn with(self, env: Env) -> EnvSet {
        EnvSet(self.0 | env.bit())
    }

    /// Adds `env`.
    pub fn insert(&mut self, env: Env) {
        self.0 |= env.bit();
    }

    /// Whether the set is empty.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The members in [`Env::ALL`] order.
    pub fn iter(self) -> impl Iterator<Item = Env> {
        Env::ALL.into_iter().filter(move |e| self.contains(*e))
    }

    /// From upstream names (`"BUILD"`, …); unknown names are ignored.
    pub fn from_names<S: AsRef<str>>(names: &[S]) -> EnvSet {
        names.iter().filter_map(|n| Env::parse(n.as_ref())).fold(EnvSet::EMPTY, EnvSet::with)
    }
}

impl FromIterator<Env> for EnvSet {
    fn from_iter<I: IntoIterator<Item = Env>>(iter: I) -> Self {
        iter.into_iter().fold(EnvSet::EMPTY, EnvSet::with)
    }
}

/// HG `Environment.from` over `BazelFileType.ofFileName` (exact file names): `BUILD`/`BUILD.bazel`→Build,
/// `MODULE.bazel`/`*.MODULE.bazel` (Bazel ≥ 7.2 `include()` segments)/`WORKSPACE`/`WORKSPACE.bazel`→Module,
/// `REPO.bazel`→Repo, `VENDOR.bazel`→Vendor, everything else (`*.bzl`, `*.star`, `WORKSPACE.bzlmod`, …)→Bzl.
/// No syntax-crate dependency; WP4 owns a consistency test against `gd_starlark_syntax::file_kind`.
pub fn env_for_file_name(file_name: &str) -> Env {
    match file_name {
        "BUILD" | "BUILD.bazel" => Env::Build,
        "MODULE.bazel" | "WORKSPACE" | "WORKSPACE.bazel" => Env::Module,
        "REPO.bazel" => Env::Repo,
        "VENDOR.bazel" => Env::Vendor,
        n if n.len() > ".MODULE.bazel".len() && n.ends_with(".MODULE.bazel") => Env::Module,
        _ => Env::Bzl,
    }
}

/// Where a definition comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Origin {
    /// Bazel's API export (`builtins@<ver>.json`).
    Bazel,
    /// rules_go stardoc (`rules_go@v0.61.1.json`).
    RulesGo,
    /// rules_kotlin stardoc (`rules_kotlin@v2.4.0.json`).
    RulesKotlin,
    /// Added by the HG generator or by this crate: `load`, and the typed-Starlark `cast` / `isinstance`.
    Synthetic,
}

/// Kind of a parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ParamKind {
    /// An ordinary parameter.
    Normal,
    /// `*args`.
    VarArgs,
    /// `**kwargs`.
    KwArgs,
}

/// One parameter of a builtin function.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Param {
    /// The upstream name; `*args` / `**kwargs` keep their stars (as in HG). See [`Param::bare_name`].
    pub name: String,
    /// HTML documentation.
    pub doc_html: Option<String>,
    /// Default value as Starlark source text.
    pub default: Option<String>,
    /// May be passed by keyword.
    pub named: bool,
    /// May be passed positionally.
    pub positional: bool,
    /// Must be passed.
    pub required: bool,
    /// Other names a call may use for this parameter (e.g. `applicable_licenses` for `package_metadata`).
    pub aliases: Vec<String>,
    /// Derived from the name's `*` / `**` prefix (HG `isVarArgs` / `isKwArgs`).
    pub kind: ParamKind,
}

impl Param {
    /// The name without a `*` / `**` prefix.
    pub fn bare_name(&self) -> &str {
        self.name.trim_start_matches('*')
    }

    /// HG `hasNameOrAlias`: a call argument `name` binds to this parameter.
    pub fn has_name_or_alias(&self, name: &str) -> bool {
        self.name == name || self.aliases.iter().any(|a| a == name)
    }

    /// The parameter as shown in [`Function::signature_line`]: `name`, `name=default`, `*args`, `**kwargs`.
    pub fn label(&self) -> String {
        match &self.default {
            Some(d) if self.kind == ParamKind::Normal => format!("{}={}", self.name, d),
            _ => self.name.clone(),
        }
    }

    fn from_raw(p: data::RawParam) -> Param {
        let kind = if p.name.starts_with("**") {
            ParamKind::KwArgs
        } else if p.name.starts_with('*') {
            ParamKind::VarArgs
        } else {
            ParamKind::Normal
        };
        Param {
            name: p.name,
            doc_html: p.doc,
            default: p.default_value,
            named: p.named,
            positional: p.positional,
            required: p.required,
            aliases: p.aliases,
            kind,
        }
    }
}

/// One global function (rule, macro, Starlark builtin, provider constructor, …).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Function {
    /// Global symbol name.
    pub name: String,
    /// HTML documentation.
    pub doc_html: Option<String>,
    /// Environments in which the function exists.
    pub env: EnvSet,
    /// Parameters in declaration order.
    pub params: Vec<Param>,
    /// Return type name; `None` for statement-like functions (rules, `package`, …).
    pub return_type: Option<String>,
    /// Data source.
    pub origin: Origin,
}

impl Function {
    /// No return type / `NoneType` (HG offers such functions only in statement position).
    pub fn is_statement_like(&self) -> bool {
        matches!(self.return_type.as_deref(), None | Some("NoneType"))
    }

    /// `"cc_library(name, srcs=[], ...)"`: every parameter's [`Param::label`], comma-separated.
    pub fn signature_line(&self) -> String {
        let params: Vec<String> = self.params.iter().map(Param::label).collect();
        format!("{}({})", self.name, params.join(", "))
    }

    /// The parameter a call argument `name` binds to (by name or alias; HG `hasNameOrAlias`).
    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|p| p.has_name_or_alias(name))
    }

    /// Converts a raw upstream definition.
    pub fn from_raw(f: data::RawFunction, origin: Origin) -> Function {
        Function {
            env: EnvSet::from_names(&f.environment),
            name: f.name,
            doc_html: f.doc,
            params: f.params.into_iter().map(Param::from_raw).collect(),
            return_type: f.return_type,
            origin,
        }
    }
}

/// The builtins of one Bazel version (name → definitions, builtins before stardoc as in HG's provider order).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Builtins {
    by_name: BTreeMap<String, Vec<Function>>,
    version: String,
}

/// The 17 shipped versions, ascending.
pub const AVAILABLE_VERSIONS: &[&str] = &[
    "7.5.0", "7.6.0", "7.7.0", "8.0.0", "8.1.0", "8.2.0", "8.3.0", "8.4.0", "8.4.1", "8.5.0", "8.6.0", "9.0.0",
    "9.0.1", "9.1.0", "9.2.0", "9.3.0", "10.0.0",
];

/// `(major, minor, patch)` of an entry of [`AVAILABLE_VERSIONS`].
fn triple(v: &str) -> (u32, u32, u32) {
    let mut it = v.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// Greatest shipped version ≤ project; earliest if older; latest if `None` (HG `BazelBuiltinFunctionProvider`).
/// A pre-release counts as its release (`9.0.0rc2` → `9.0.0`), as HG's `BazelRelease` drops the suffix.
pub fn select_version(project: Option<&gd_core::BazelVersion>) -> &'static str {
    let latest = AVAILABLE_VERSIONS.last().copied().unwrap_or("");
    let Some(p) = project else { return latest };
    let want = (p.major, p.minor, p.patch);
    AVAILABLE_VERSIONS
        .iter()
        .rev()
        .find(|v| triple(v) <= want)
        .or_else(|| AVAILABLE_VERSIONS.first())
        .copied()
        .unwrap_or(latest)
}

static CACHE: [OnceLock<Builtins>; AVAILABLE_VERSIONS.len()] = [const { OnceLock::new() }; AVAILABLE_VERSIONS.len()];
static EMPTY: OnceLock<Builtins> = OnceLock::new();

/// Lazily built, cached per version. `version` should be an entry of [`AVAILABLE_VERSIONS`] (normally the result of
/// [`select_version`]); any other string is mapped through `select_version(BazelVersion::parse(version))`.
pub fn builtins(version: &str) -> &'static Builtins {
    let exact = AVAILABLE_VERSIONS.iter().position(|v| *v == version);
    let ix = exact.or_else(|| {
        let selected = select_version(gd_core::BazelVersion::parse(version).as_ref());
        AVAILABLE_VERSIONS.iter().position(|v| *v == selected)
    });
    match ix.and_then(|i| Some((i, CACHE.get(i)?))) {
        Some((i, cell)) => cell.get_or_init(|| load(i)),
        None => EMPTY.get_or_init(Builtins::default),
    }
}

/// Builds the builtins of `AVAILABLE_VERSIONS[ix]` from the embedded data. Malformed data (impossible for the
/// committed files, checked by tests) degrades to fewer functions, never to a panic.
fn load(ix: usize) -> Builtins {
    let version = AVAILABLE_VERSIONS.get(ix).copied().unwrap_or("");
    let mut funcs = Vec::new();
    if let Ok(merged) = data::Merged::parse(data::BUILTINS_JSON)
        && let Some(vi) = merged.versions.iter().position(|v| v == version)
    {
        let vi = u32::try_from(vi).unwrap_or(u32::MAX);
        for f in merged.raw_functions(vi) {
            // `load` is not a Bazel export: HG's generator adds it (BazelBuiltinSignaturesGenerator).
            let origin = if f.name == "load" { Origin::Synthetic } else { Origin::Bazel };
            funcs.push(Function::from_raw(f, origin));
        }
    }
    if !funcs.iter().any(|f| f.name == "load") {
        funcs.push(synthetic_load());
    }
    for (text, origin) in [(data::RULES_KOTLIN_JSON, Origin::RulesKotlin), (data::RULES_GO_JSON, Origin::RulesGo)] {
        // HG BazelStardocFunctionProvider order: rules_kotlin, then rules_go.
        funcs.extend(data::parse_raw(text).unwrap_or_default().into_iter().map(|f| Function::from_raw(f, origin)));
    }
    Builtins::from_functions(version, funcs)
}

/// The synthetic `load` entry (HG `BazelBuiltinSignaturesGenerator`); used when a data file lacks one.
fn synthetic_load() -> Function {
    let p = |name: &str, doc: &str, positional: bool, required: bool| {
        Param::from_raw(data::RawParam {
            name: name.to_string(),
            doc: Some(doc.to_string()),
            default_value: None,
            named: false,
            positional,
            required,
            aliases: Vec::new(),
        })
    };
    Function {
        name: "load".to_string(),
        doc_html: Some(
            "Loads specified symbols from an external .bzl file. This function allows importing functions, rules, \
             and other symbols defined in Starlark extension files."
                .to_string(),
        ),
        env: EnvSet::EMPTY.with(Env::Build).with(Env::Bzl),
        params: vec![
            p(
                "label",
                "Label reference to the .bzl file containing the symbols to import (e.g. \"@repo//path/to/file.bzl\")",
                true,
                true,
            ),
            p("*symbols", "Symbol names to import from the extension file.", true, false),
            p(
                "**aliases",
                "Symbol imports with aliases. The key is the local alias and the value is the original symbol name.",
                false,
                false,
            ),
        ],
        return_type: None,
        origin: Origin::Synthetic,
    }
}

/// The typed-Starlark functions `cast(type, value)` and `isinstance(value, type)` (HG `StarlarkTypeCheckFunctions`,
/// env BZL, [`Origin::Synthetic`]). They are **not** part of [`Builtins`]: HG offers them only where typed Starlark is
/// enabled for the file (`isStarlarkTypeSyntaxEnabled`), which the caller (WP4) decides.
pub fn type_check_functions() -> &'static [Function] {
    static FUNCS: OnceLock<Vec<Function>> = OnceLock::new();
    FUNCS.get_or_init(|| {
        let p = |name: &str| Param {
            name: name.to_string(),
            doc_html: None,
            default: None,
            named: false,
            positional: true,
            required: true,
            aliases: Vec::new(),
            kind: ParamKind::Normal,
        };
        let f = |name: &str, params: Vec<Param>, ret: &str| Function {
            name: name.to_string(),
            doc_html: None,
            env: EnvSet::EMPTY.with(Env::Bzl),
            params,
            return_type: Some(ret.to_string()),
            origin: Origin::Synthetic,
        };
        vec![f("cast", vec![p("type"), p("value")], "T"), f("isinstance", vec![p("value"), p("type")], "bool")]
    })
}

/// Global names that are not callables of the data files but always exist in some Bazel environment: Starlark
/// constants and Bazel's top-level modules/values (`native`, `attr`, …). Deliberately generous (used to suppress
/// "unknown name" reports, never to produce them).
pub const KNOWN_GLOBAL_VALUES: &[&str] = &[
    "False",
    "None",
    "True",
    "PACKAGE_NAME",
    "REPOSITORY_NAME",
    "apple_common",
    "attr",
    "cc_common",
    "config",
    "config_common",
    "coverage_common",
    "java_common",
    "json",
    "native",
    "platform_common",
    "proto",
    "proto_common_do_not_use",
    "testing",
    "CcInfo",
    "CcSharedLibraryInfo",
    "CcToolchainConfigInfo",
    "DebugPackageInfo",
    "ExecutionInfo",
    "FeatureFlagInfo",
    "InstrumentedFilesInfo",
    "JavaInfo",
    "JavaPluginInfo",
    "PackageSpecificationInfo",
    "ProtoInfo",
    "PyInfo",
    "PyRuntimeInfo",
    "TemplateVariableInfo",
];

impl Builtins {
    /// A `Builtins` from explicit definitions (tests and fakes, e.g. WP4's `TestWorld`). Order matters: for a name
    /// with several definitions the first environment match wins.
    pub fn from_functions(version: &str, functions: impl IntoIterator<Item = Function>) -> Builtins {
        let mut by_name: BTreeMap<String, Vec<Function>> = BTreeMap::new();
        for f in functions {
            by_name.entry(f.name.clone()).or_default().push(f);
        }
        Builtins { by_name, version: version.to_string() }
    }

    /// The Bazel version of the data (an entry of [`AVAILABLE_VERSIONS`]; empty for hand-built sets).
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The first definition of `name` available in `env` (HG `BazelGlobalFunctions.by`).
    pub fn get(&self, name: &str, env: Env) -> Option<&Function> {
        self.by_name.get(name)?.iter().find(|f| f.env.contains(env))
    }

    /// Ignoring env (for "not available in X" checks): the first definition of `name`.
    pub fn get_any(&self, name: &str) -> Option<&Function> {
        self.by_name.get(name)?.first()
    }

    /// One definition per name available in `env`, sorted by name (HG `BazelGlobalFunctions.all`).
    pub fn all(&self, env: Env) -> impl Iterator<Item = &Function> {
        self.by_name.values().filter_map(move |fs| fs.iter().find(|f| f.env.contains(env)))
    }

    /// Every definition regardless of environment, sorted by name (then provider order).
    pub fn iter(&self) -> impl Iterator<Item = &Function> {
        self.by_name.values().flatten()
    }

    /// Number of definitions.
    pub fn len(&self) -> usize {
        self.by_name.values().map(Vec::len).sum()
    }

    /// Whether there are no definitions.
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    /// Including Starlark core names (`True`, `len`, …) and [`KNOWN_GLOBAL_VALUES`]; any environment.
    pub fn is_known_global(&self, name: &str) -> bool {
        self.by_name.contains_key(name) || KNOWN_GLOBAL_VALUES.contains(&name)
    }
}

#[cfg(test)]
mod tests;
