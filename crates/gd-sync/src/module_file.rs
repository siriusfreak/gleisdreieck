//! The root module's direct dependencies read from `MODULE.bazel` with the Starlark parser — no Bazel, no network.
//!
//! The rule-set detection ([`crate::rulesets`]) needs only the root module's direct `bazel_dep`s (module name and
//! apparent name). `bazel mod graph` gives them too, but it resolves the full, unpruned module graph first and can wait
//! indefinitely on a module registry for modules the lockfile and caches do not have; it is only the fallback when the
//! file cannot be read reliably ([`ModuleFileError`]).
//!
//! Read: `bazel_dep(name, version, max_compatibility_level, repo_name, dev_dependency)` (keyword arguments; `name` may
//! be positional), `module(name, version)`, `include("//pkg:x.MODULE.bazel")` (Bazel ≥ 7.2; nested includes, each
//! file with its own variables), top-level string variables (`V = "1.2"`, `"a" + V`), `single_version_override(
//! module_name, version)` (the dependency's version becomes the pinned one). Other calls (`use_extension`, `use_repo`,
//! `register_toolchains`, the other overrides, …) do not change the direct dependencies and are skipped.
//!
//! Versions are the declared ones (or the `single_version_override` pin), not the versions Bazel's minimal version
//! selection picks; rule-set version gates use `mod show_repo` URLs, which stay Bazel's. Development dependencies are
//! included, as in `mod graph` (`--ignore_dev_dependency` is not looked at).

use gd_bazel_cli::mod_out::ModuleDep;
use gd_starlark_syntax::ast::{self, Arg, BinOp, Expr, Stmt};
use std::collections::BTreeMap;
use std::fmt;

/// At most this many files (the root `MODULE.bazel` and its includes) are read.
pub const MAX_FILES: usize = 256;
/// Includes nested deeper than this are not followed (the file is unusable).
const MAX_DEPTH: usize = 32;
/// The root module file.
pub const ROOT_FILE: &str = "MODULE.bazel";

/// One `bazel_dep` of the root module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BazelDep {
    /// Module name.
    pub name: String,
    /// Apparent repository name: `repo_name`, else the module name; `None` for `repo_name = None` (no repository).
    pub repo_name: Option<String>,
    /// Declared version (`""` when not given), replaced by a `single_version_override` version.
    pub version: String,
    /// `dev_dependency = True`.
    pub dev_dependency: bool,
    /// Workspace-relative file that declares it (`MODULE.bazel` or an included `*.MODULE.bazel`).
    pub file: String,
}

/// What [`parse_root_module`] read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RootModule {
    /// `module(name = …)`.
    pub name: Option<String>,
    /// `module(version = …)`.
    pub version: Option<String>,
    /// `bazel_dep`s in declaration order (includes expanded where they are called).
    pub deps: Vec<BazelDep>,
    /// Workspace-relative files read, the root first.
    pub files: Vec<String>,
}

impl RootModule {
    /// The direct dependencies in `mod graph` form: sorted by module name and version, one per `(name, apparent
    /// name)`.
    pub fn direct_deps(&self) -> Vec<ModuleDep> {
        let mut out: Vec<ModuleDep> = Vec::new();
        for d in &self.deps {
            if out.iter().any(|o| o.name == d.name && o.apparent_name == d.repo_name) {
                continue;
            }
            out.push(ModuleDep {
                name: d.name.clone(),
                apparent_name: d.repo_name.clone(),
                version: d.version.clone(),
            });
        }
        out.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
        out
    }
}

/// Why the file cannot be used (the caller falls back to `bazel mod graph`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleFileError {
    /// The file does not exist.
    Missing(String),
    /// The file cannot be read: `(file, error)`.
    Unreadable(String, String),
    /// A syntax error: `(file, line, message)`.
    Syntax(String, u32, String),
    /// A construct whose effect on the dependencies cannot be known without Bazel: `(file, line, what)`.
    Unsupported(String, u32, String),
}

impl fmt::Display for ModuleFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(p) => write!(f, "{p} does not exist"),
            Self::Unreadable(p, e) => write!(f, "cannot read {p}: {e}"),
            Self::Syntax(p, l, m) => write!(f, "{p}:{l}: syntax error: {m}"),
            Self::Unsupported(p, l, m) => write!(f, "{p}:{l}: {m}"),
        }
    }
}

impl std::error::Error for ModuleFileError {}

/// A value of a top-level expression, as far as it matters here.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Val {
    Str(String),
    Bool(bool),
    None,
    /// Anything else (calls, lists, unknown names, …).
    Unknown,
}

/// Calls that may change the root module's direct dependencies; anywhere but as a plain top-level call they make the
/// file unusable.
const DEP_CALLS: &[&str] = &["bazel_dep", "include", "single_version_override"];

struct Reader<'r> {
    read: &'r mut dyn FnMut(&str) -> Result<Option<String>, String>,
    out: RootModule,
    overrides: BTreeMap<String, String>,
    /// Files being read (include cycle detection).
    stack: Vec<String>,
}

/// Reads the root module: `read(path)` returns a workspace-relative file (`Ok(None)` when it does not exist).
pub fn parse_root_module(
    read: &mut dyn FnMut(&str) -> Result<Option<String>, String>,
) -> Result<RootModule, ModuleFileError> {
    let mut r = Reader { read, out: RootModule::default(), overrides: BTreeMap::new(), stack: Vec::new() };
    r.file(ROOT_FILE, 0)?;
    let Reader { mut out, overrides, .. } = r;
    for d in &mut out.deps {
        if let Some(v) = overrides.get(&d.name) {
            d.version = v.clone();
        }
    }
    Ok(out)
}

/// The file of an `include()` label relative to `from` (the including file): `//pkg:name`, `@//pkg:name`,
/// `@@//pkg:name`, `@<root module>//pkg:name`, `:name`, `name`.
fn include_path(label: &str, from: &str, root_name: Option<&str>) -> Result<String, String> {
    let rest = if let Some(r) = label.strip_prefix("@@") {
        r
    } else if let Some(r) = label.strip_prefix('@') {
        r
    } else {
        label
    };
    let (repo, rest) = match rest.find("//") {
        Some(i) if label.starts_with('@') => (rest.get(..i).unwrap_or_default(), rest.get(i..).unwrap_or_default()),
        _ => ("", rest),
    };
    if !repo.is_empty() && Some(repo) != root_name {
        return Err(format!("include of {label:?}: only files of the main repository can be included"));
    }
    let (pkg, name) = if let Some(abs) = rest.strip_prefix("//") {
        match abs.split_once(':') {
            Some((p, n)) => (p.to_string(), n.to_string()),
            None => (abs.to_string(), abs.rsplit('/').next().unwrap_or(abs).to_string()),
        }
    } else {
        let here = from.rsplit_once('/').map_or("", |(d, _)| d);
        (here.to_string(), rest.strip_prefix(':').unwrap_or(rest).to_string())
    };
    if !name.ends_with(".MODULE.bazel") {
        return Err(format!("include of {label:?}: the file name must end with .MODULE.bazel"));
    }
    let path = if pkg.is_empty() { name } else { format!("{pkg}/{name}") };
    if path.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err(format!("include of {label:?}: invalid path"));
    }
    Ok(path)
}

/// Whether `e` contains a call of one of [`DEP_CALLS`] (anywhere: comprehension, conditional, argument, …).
fn has_dep_call(e: &Expr) -> bool {
    let mut stack = vec![e];
    while let Some(e) = stack.pop() {
        match e {
            Expr::Call(c) => {
                if ident(&c.callee).is_some_and(|n| DEP_CALLS.contains(&n)) {
                    return true;
                }
                stack.push(&c.callee);
                stack.extend(c.args.iter().map(Arg::value));
            }
            Expr::List(l) => stack.extend(l.elems.iter()),
            Expr::Tuple(t) => stack.extend(t.elems.iter()),
            Expr::Dict(d) => {
                for en in &d.entries {
                    stack.push(&en.key);
                    stack.extend(en.value.as_ref());
                }
            }
            Expr::Paren(inner, _) => stack.push(inner),
            Expr::ListComp(c) | Expr::DictComp(c) | Expr::Generator(c) => {
                stack.extend(comp_exprs(c));
            }
            Expr::Dot(d) => stack.push(&d.object),
            Expr::Index(i) => {
                stack.push(&i.object);
                stack.extend(i.index.as_deref());
            }
            Expr::Slice(s) => {
                stack.push(&s.object);
                stack.extend([s.start.as_deref(), s.stop.as_deref(), s.step.as_deref()].into_iter().flatten());
            }
            Expr::Unary(u) => stack.extend(u.operand.as_deref()),
            Expr::Binary(b) => {
                stack.push(&b.lhs);
                stack.extend(b.rhs.as_deref());
            }
            Expr::Cond(c) => {
                stack.push(&c.then);
                stack.extend([c.cond.as_deref(), c.else_.as_deref()].into_iter().flatten());
            }
            Expr::Lambda(l) => stack.extend(l.body.as_deref()),
            Expr::Star(s) => stack.extend(s.expr.as_deref()),
            Expr::Ident(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Bytes(_)
            | Expr::Bool(_)
            | Expr::None_(_)
            | Expr::Ellipsis(_)
            | Expr::Error(_) => {}
        }
    }
    false
}

fn comp_exprs(c: &ast::Comp) -> Vec<&Expr> {
    let mut out: Vec<&Expr> = Vec::new();
    out.extend(c.element.as_deref());
    out.extend(c.value.as_deref());
    for cl in &c.clauses {
        match cl {
            ast::CompClause::For { target, iter, .. } => {
                out.extend([target.as_ref(), iter.as_ref()].into_iter().flatten())
            }
            ast::CompClause::If { cond, .. } => out.extend(cond.as_ref()),
        }
    }
    out
}

/// Whether a statement other than a top-level call or assignment contains a dependency call.
fn stmt_has_dep_call(s: &Stmt) -> bool {
    match s {
        Stmt::Expr(e) => has_dep_call(&e.expr),
        Stmt::Assign(a) => a.targets.iter().chain(a.value.as_ref()).any(has_dep_call),
        Stmt::AugAssign(a) => std::iter::once(&a.target).chain(a.value.as_ref()).any(has_dep_call),
        Stmt::Def(d) => d.body.iter().any(stmt_has_dep_call),
        Stmt::If(i) => {
            i.cond.as_ref().is_some_and(has_dep_call)
                || i.then.iter().any(stmt_has_dep_call)
                || i.elifs.iter().any(|(c, b)| c.as_ref().is_some_and(has_dep_call) || b.iter().any(stmt_has_dep_call))
                || i.else_.as_ref().is_some_and(|b| b.iter().any(stmt_has_dep_call))
        }
        Stmt::For(f) => f.iter.as_ref().is_some_and(has_dep_call) || f.body.iter().any(stmt_has_dep_call),
        Stmt::Return(r) => r.value.as_ref().is_some_and(has_dep_call),
        Stmt::TypeDecl(_)
        | Stmt::Load(_)
        | Stmt::Pass(_)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::TypeAlias(_)
        | Stmt::Error(_) => false,
    }
}

impl Reader<'_> {
    fn file(&mut self, path: &str, depth: usize) -> Result<(), ModuleFileError> {
        if self.stack.iter().any(|p| p == path) {
            return Err(ModuleFileError::Unsupported(path.to_string(), 1, "include cycle".into()));
        }
        if self.out.files.len() >= MAX_FILES {
            return Err(ModuleFileError::Unsupported(path.to_string(), 1, format!("more than {MAX_FILES} files")));
        }
        let text = match (self.read)(path) {
            Ok(Some(t)) => t,
            Ok(None) => return Err(ModuleFileError::Missing(path.to_string())),
            Err(e) => return Err(ModuleFileError::Unreadable(path.to_string(), e)),
        };
        self.out.files.push(path.to_string());
        let parse = gd_starlark_syntax::parse(&text);
        let lines = gd_core::LineIndex::new(&text);
        let line = |r: gd_core::TextRange| lines.line_of(r.start) + 1;
        if let Some(e) = parse.errors.first() {
            return Err(ModuleFileError::Syntax(path.to_string(), line(e.range), e.message.clone()));
        }
        self.stack.push(path.to_string());
        let mut vars: BTreeMap<String, Val> = BTreeMap::new();
        for s in &parse.file.stmts {
            let unsupported =
                |what: &str| ModuleFileError::Unsupported(path.to_string(), line(s.range()), what.to_string());
            match s {
                Stmt::Expr(es) => match &es.expr {
                    Expr::Call(call) if ident(&call.callee).is_some() => {
                        if call.args.iter().any(|a| has_dep_call(a.value())) {
                            return Err(unsupported("dependency call inside a call"));
                        }
                        let callee = ident(&call.callee).unwrap_or_default();
                        self.call(callee, call, &vars, path, depth).map_err(|m| unsupported(&m))?;
                    }
                    other if has_dep_call(other) => return Err(unsupported("dependency call in an expression")),
                    _ => {}
                },
                Stmt::Assign(a) => {
                    if a.value.as_ref().is_some_and(has_dep_call) {
                        return Err(unsupported("dependency call in an assignment"));
                    }
                    let value = a.value.as_ref().map_or(Val::Unknown, |v| eval(v, &vars));
                    match a.targets.as_slice() {
                        [t] if ident(t.unparen()).is_some() => {
                            vars.insert(ident(t.unparen()).unwrap_or_default().to_string(), value);
                        }
                        targets => {
                            // Tuple targets and the like: every name they bind becomes unknown.
                            for t in targets {
                                for n in bound_names(t) {
                                    vars.insert(n, Val::Unknown);
                                }
                            }
                        }
                    }
                }
                Stmt::AugAssign(a) => {
                    if let Some(n) = ident(a.target.unparen()) {
                        let lhs = vars.get(n).cloned().unwrap_or(Val::Unknown);
                        let rhs = a.value.as_ref().map_or(Val::Unknown, |v| eval(v, &vars));
                        let v = match (lhs, rhs) {
                            (Val::Str(x), Val::Str(y))
                                if text.get(a.op.start as usize..a.op.end as usize) == Some("+=") =>
                            {
                                Val::Str(x + &y)
                            }
                            _ => Val::Unknown,
                        };
                        vars.insert(n.to_string(), v);
                    }
                }
                other if stmt_has_dep_call(other) => return Err(unsupported("dependency call inside a block")),
                _ => {}
            }
        }
        self.stack.pop();
        Ok(())
    }

    fn call(
        &mut self,
        callee: &str,
        call: &ast::CallExpr,
        vars: &BTreeMap<String, Val>,
        path: &str,
        depth: usize,
    ) -> Result<(), String> {
        let arg = |name: &str, pos: Option<usize>| -> Option<Val> {
            let named = call.args.iter().find_map(|a| match a {
                Arg::Named { name: n, value, .. } if n.name == name => Some(eval(value, vars)),
                _ => None,
            });
            named.or_else(|| {
                let i = pos?;
                call.args
                    .iter()
                    .filter_map(|a| match a {
                        Arg::Positional(e) => Some(e),
                        _ => None,
                    })
                    .nth(i)
                    .map(|e| eval(e, vars))
            })
        };
        let star = call.args.iter().any(|a| matches!(a, Arg::Star(..) | Arg::StarStar(..)));
        match callee {
            "module" => {
                if let Some(Val::Str(n)) = arg("name", None) {
                    self.out.name = Some(n);
                }
                if let Some(Val::Str(v)) = arg("version", None) {
                    self.out.version = Some(v);
                }
            }
            "bazel_dep" => {
                if star {
                    return Err("bazel_dep with *args/**kwargs".into());
                }
                let Some(Val::Str(name)) = arg("name", Some(0)).filter(|v| matches!(v, Val::Str(s) if !s.is_empty()))
                else {
                    return Err("bazel_dep without a literal name".into());
                };
                let repo_name = match arg("repo_name", None) {
                    None => Some(name.clone()),
                    Some(Val::Str(r)) if r.is_empty() => Some(name.clone()),
                    Some(Val::Str(r)) => Some(r),
                    Some(Val::None) => None,
                    Some(_) => return Err(format!("bazel_dep {name:?}: repo_name is not a literal")),
                };
                let version = match arg("version", None) {
                    Some(Val::Str(v)) => v,
                    _ => String::new(),
                };
                let dev_dependency = matches!(arg("dev_dependency", None), Some(Val::Bool(true)));
                self.out.deps.push(BazelDep { name, repo_name, version, dev_dependency, file: path.to_string() });
            }
            "include" => {
                if depth >= MAX_DEPTH {
                    return Err("includes nested too deeply".into());
                }
                let Some(Val::Str(label)) = arg("label", Some(0)) else {
                    return Err("include without a literal label".into());
                };
                let file = include_path(&label, path, self.out.name.as_deref())?;
                self.file(&file, depth + 1).map_err(|e| e.to_string())?;
            }
            "single_version_override" => {
                if let (Some(Val::Str(m)), Some(Val::Str(v))) = (arg("module_name", Some(0)), arg("version", None))
                    && !v.is_empty()
                {
                    self.overrides.insert(m, v);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The name of a plain identifier.
fn ident(e: &Expr) -> Option<&str> {
    e.as_ident().map(|i| i.name.as_str())
}

/// Names bound by an assignment target (`a`, `a, b`, `[a, (b, c)]`).
fn bound_names(t: &Expr) -> Vec<String> {
    match t.unparen() {
        Expr::Ident(i) => vec![i.name.clone()],
        Expr::Tuple(x) => x.elems.iter().flat_map(bound_names).collect(),
        Expr::List(x) => x.elems.iter().flat_map(bound_names).collect(),
        _ => Vec::new(),
    }
}

/// A string, `True`/`False`, `None`, a known variable or a `+` of strings; anything else is [`Val::Unknown`].
fn eval(e: &Expr, vars: &BTreeMap<String, Val>) -> Val {
    match e.unparen() {
        Expr::Str(s) => Val::Str(s.value.clone()),
        Expr::Bool(l) => Val::Bool(l.text == "True"),
        Expr::None_(_) => Val::None,
        Expr::Ident(i) => vars.get(&i.name).cloned().unwrap_or(Val::Unknown),
        Expr::Binary(b) if b.op == BinOp::Add => match (eval(&b.lhs, vars), b.rhs.as_deref().map(|r| eval(r, vars))) {
            (Val::Str(x), Some(Val::Str(y))) => Val::Str(x + &y),
            _ => Val::Unknown,
        },
        _ => Val::Unknown,
    }
}

/// Fallback when neither `MODULE.bazel` nor `mod graph` gave the direct dependencies: the module repositories of the
/// root module's repository mapping (`mod dump_repo_mapping ""`, apparent → canonical). A module's repository is
/// `<module>+` (Bazel 8/9), `<module>~` (7.1+) or `<module>~<version>` (7.0); extension repositories have more
/// separators and builtin ones none. Versions are unknown (`""`).
pub fn deps_from_repo_mapping(root: &BTreeMap<String, String>) -> Vec<ModuleDep> {
    let mut out: Vec<ModuleDep> = root
        .iter()
        .filter(|(apparent, _)| !apparent.is_empty())
        .filter_map(|(apparent, canonical)| {
            let i = canonical.find(['+', '~'])?;
            let module = canonical.get(..i)?;
            let rest = canonical.get(i + 1..)?;
            (!module.is_empty() && !rest.contains(['+', '~'])).then(|| ModuleDep {
                name: module.to_string(),
                apparent_name: Some(apparent.clone()),
                version: String::new(),
            })
        })
        .collect();
    out.sort_by(|a, b| (&a.name, &a.apparent_name).cmp(&(&b.name, &b.apparent_name)));
    out
}

#[cfg(test)]
mod tests;
