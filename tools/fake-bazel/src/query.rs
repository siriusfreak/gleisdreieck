//! `bazel query` over the generator's records: a subset of the query language (target patterns incl. `//...`,
//! `//p/...`, `//p:all`, `//p:*`, `//p:name`, `@repo//…`; `set(…)`, `kind(re, e)`, `filter(re, e)`, `+ - ^`,
//! `union except intersect`, parentheses) and the outputs `streamed_jsonproto`, `label`, `label_kind`, `package`.
//! Package errors are reported with Bazel 8.2.0's texts (`ERROR: <ws>/<pkg>/BUILD.bazel:<l>:<c>: name
//! 'UNDEFINED_SOURCES' is not defined`, `ERROR: package contains errors: <pkg>…`, `ERROR: Skipping '<pattern>': no
//! such package '<pkg>': …`); with `--keep_going` the exit is 3, without it 7, a syntax error exits 2.

use crate::ctx::{Ctx, Stop};
use crate::gendata::{ExtRepo, Gen, record_class, record_label, split_label};
use crate::regex;
use crate::scenario::HugeRecord;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Parsed query expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Target pattern.
    Pattern(String),
    /// `set(p…)`.
    Set(Vec<String>),
    /// `kind(re, e)`.
    Kind(String, Box<Expr>),
    /// `filter(re, e)`.
    Filter(String, Box<Expr>),
    /// `a + b`.
    Union(Box<Expr>, Box<Expr>),
    /// `a - b`.
    Except(Box<Expr>, Box<Expr>),
    /// `a ^ b`.
    Intersect(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Open,
    Close,
    Comma,
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' => {
                chars.next();
                out.push(Tok::Open);
            }
            ')' => {
                chars.next();
                out.push(Tok::Close);
            }
            ',' => {
                chars.next();
                out.push(Tok::Comma);
            }
            '"' | '\'' => {
                chars.next();
                let mut w = String::new();
                loop {
                    match chars.next() {
                        Some(x) if x == c => break,
                        Some(x) => w.push(x),
                        None => return Err("unclosed quotation".into()),
                    }
                }
                out.push(Tok::Word(w));
            }
            _ => {
                let mut w = String::new();
                while let Some(&x) = chars.peek() {
                    if x.is_whitespace() || matches!(x, '(' | ')' | ',' | '"' | '\'') {
                        break;
                    }
                    w.push(x);
                    chars.next();
                }
                out.push(Tok::Word(w));
            }
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

const FUNCTIONS: &[&str] = &[
    "allpaths",
    "attr",
    "buildfiles",
    "deps",
    "kind",
    "filter",
    "labels",
    "loadfiles",
    "rbuildfiles",
    "rdeps",
    "set",
    "siblings",
    "some",
    "somepath",
    "tests",
    "visible",
    "let",
    "same_pkg_direct_rdeps",
];

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    fn expect(&mut self, t: &Tok) -> Result<(), String> {
        match self.next() {
            Some(ref x) if x == t => Ok(()),
            Some(x) => Err(format!("syntax error at '{}'", show(&x))),
            None => Err("premature end of input".into()),
        }
    }

    fn word(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Word(w)) => Ok(w),
            Some(x) => Err(format!("syntax error at '{}'", show(&x))),
            None => Err("premature end of input".into()),
        }
    }

    fn expr(&mut self) -> Result<Expr, String> {
        let mut left = self.primary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Word(w)) if matches!(w.as_str(), "+" | "union") => 0,
                Some(Tok::Word(w)) if matches!(w.as_str(), "-" | "except") => 1,
                Some(Tok::Word(w)) if matches!(w.as_str(), "^" | "intersect") => 2,
                _ => return Ok(left),
            };
            self.pos += 1;
            let right = self.primary()?;
            left = match op {
                0 => Expr::Union(Box::new(left), Box::new(right)),
                1 => Expr::Except(Box::new(left), Box::new(right)),
                _ => Expr::Intersect(Box::new(left), Box::new(right)),
            };
        }
    }

    fn primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Tok::Open) => {
                let e = self.expr()?;
                self.expect(&Tok::Close)?;
                Ok(e)
            }
            Some(Tok::Word(w)) if self.peek() == Some(&Tok::Open) && FUNCTIONS.contains(&w.as_str()) => {
                self.pos += 1;
                match w.as_str() {
                    "set" => {
                        let mut v = Vec::new();
                        loop {
                            match self.next() {
                                Some(Tok::Close) => return Ok(Expr::Set(v)),
                                Some(Tok::Word(p)) => v.push(p),
                                Some(x) => return Err(format!("syntax error at '{}'", show(&x))),
                                None => return Err("premature end of input".into()),
                            }
                        }
                    }
                    "kind" | "filter" => {
                        let re = self.word()?;
                        self.expect(&Tok::Comma)?;
                        let e = self.expr()?;
                        self.expect(&Tok::Close)?;
                        Ok(if w == "kind" { Expr::Kind(re, Box::new(e)) } else { Expr::Filter(re, Box::new(e)) })
                    }
                    other => Err(format!("fake-bazel: query function '{other}' is not supported")),
                }
            }
            Some(Tok::Word(w)) if !matches!(w.as_str(), "+" | "-" | "^" | "union" | "except" | "intersect") => {
                Ok(Expr::Pattern(w))
            }
            Some(x) => Err(format!("syntax error at '{}'", show(&x))),
            None => Err("premature end of input".into()),
        }
    }
}

fn show(t: &Tok) -> String {
    match t {
        Tok::Word(w) => w.clone(),
        Tok::Open => "(".into(),
        Tok::Close => ")".into(),
        Tok::Comma => ",".into(),
    }
}

/// Parses a query expression.
pub fn parse(s: &str) -> Result<Expr, String> {
    let toks = lex(s)?;
    if toks.is_empty() {
        return Err("premature end of input".into());
    }
    let mut p = Parser { toks, pos: 0 };
    let e = p.expr()?;
    match p.next() {
        None => Ok(e),
        Some(t) => Err(format!("syntax error at '{}'", show(&t))),
    }
}

/// Selection inside one package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sel {
    /// Every record.
    All,
    /// These target names.
    Names(BTreeSet<String>),
}

/// (`repo` canonical name, `""` = main; package path).
pub type Key = (String, String);

/// Result of an evaluation.
pub type Res = BTreeMap<Key, Sel>;

/// A package-level problem, already rendered as Bazel's stderr text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QErr {
    /// Package (`None` when not attributable).
    pub pkg: Option<String>,
    /// Text (one or more lines, each ending in `\n`).
    pub text: String,
}

/// The evaluator.
pub struct Eval<'a> {
    data: Option<&'a Gen>,
    workspace: String,
    broken: BTreeSet<String>,
    ext: HashMap<String, Option<ExtRepo>>,
    names: HashMap<Key, BTreeSet<String>>,
    /// Errors in order of discovery (deduplicated per package).
    pub errors: Vec<QErr>,
    /// Lines Bazel prints after all loading errors (`package contains errors: <pkg>: <msg>` of packages reached
    /// through a recursive pattern).
    pub trailing: Vec<String>,
    reported: BTreeSet<String>,
}

impl<'a> Eval<'a> {
    /// New evaluator; `extra_broken` = packages failing in addition to `broken.txt`.
    pub fn new(data: Option<&'a Gen>, workspace: &str, extra_broken: &[String]) -> Self {
        let mut broken: BTreeSet<String> = data.map(|g| g.broken.clone()).unwrap_or_default();
        broken.extend(extra_broken.iter().cloned());
        Self {
            data,
            workspace: workspace.to_string(),
            broken,
            ext: HashMap::new(),
            names: HashMap::new(),
            errors: Vec::new(),
            trailing: Vec::new(),
            reported: BTreeSet::new(),
        }
    }

    fn repo(&mut self, name: &str) -> Option<&ExtRepo> {
        let base = name.trim_start_matches('@').trim_end_matches(['+', '~']).to_string();
        if !self.ext.contains_key(&base) {
            let r = self.data.and_then(|g| g.ext_repo(&base));
            self.ext.insert(base.clone(), r);
        }
        self.ext.get(&base).and_then(Option::as_ref)
    }

    /// Bazel 8.2.0: a package named directly reports `<file>: …` + `package contains errors: <pkg>: <msg>`; one
    /// reached through a recursive pattern reports `<file>: …` + `package contains errors: <pkg>` while loading and
    /// the `…: <pkg>: <msg>` line after all loading errors.
    fn broken_error(&mut self, pkg: &str, recursive: bool) {
        if !self.reported.insert(pkg.to_string()) {
            return;
        }
        let ws = &self.workspace;
        let (file, line, col) = locate_error(ws, pkg);
        let first = format!("ERROR: {ws}/{pkg}/{file}:{line}:{col}: name 'UNDEFINED_SOURCES' is not defined\n");
        let full = format!("ERROR: package contains errors: {pkg}: name 'UNDEFINED_SOURCES' is not defined\n");
        if recursive {
            self.errors.push(QErr {
                pkg: Some(pkg.to_string()),
                text: format!("{first}ERROR: package contains errors: {pkg}\n"),
            });
            self.trailing.push(full);
        } else {
            self.errors.push(QErr { pkg: Some(pkg.to_string()), text: format!("{first}{full}") });
        }
    }

    fn missing_error(&mut self, pattern: &str, pkg: &str) {
        if !self.reported.insert(pkg.to_string()) {
            return;
        }
        self.errors.push(QErr {
            pkg: Some(pkg.to_string()),
            text: format!(
                "ERROR: Skipping '{pattern}': no such package '{pkg}': BUILD file not found in any of the following \
                 directories. Add a BUILD file to a directory to mark it as a package.\n - {pkg}\n"
            ),
        });
    }

    /// Target names of a package (main or external).
    fn names_of(&mut self, key: &Key) -> BTreeSet<String> {
        if let Some(n) = self.names.get(key) {
            return n.clone();
        }
        let mut set = BTreeSet::new();
        if key.0.is_empty() {
            if let Some(g) = self.data {
                let _ = g.for_each_line(&key.1, &mut |line| {
                    if let Some((_, _, n)) = record_label(line).and_then(split_label) {
                        set.insert(n.to_string());
                    }
                    Ok(())
                });
            }
        } else if let Some(r) = self.repo(&key.0.clone()) {
            for line in r.pkgs.get(&key.1).map(Vec::as_slice).unwrap_or_default() {
                if let Some((_, _, n)) = record_label(line.as_bytes()).and_then(split_label) {
                    set.insert(n.to_string());
                }
            }
        }
        self.names.insert(key.clone(), set.clone());
        set
    }

    fn classes_of(&mut self, key: &Key) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut add = |line: &[u8]| {
            if let (Some((_, _, n)), Some(c)) = (record_label(line).and_then(split_label), record_class(line)) {
                out.insert(n.to_string(), c.to_string());
            }
        };
        if key.0.is_empty() {
            if let Some(g) = self.data {
                let _ = g.for_each_line(&key.1, &mut |l| {
                    add(l);
                    Ok(())
                });
            }
        } else if let Some(r) = self.repo(&key.0.clone()) {
            for line in r.pkgs.get(&key.1).map(Vec::as_slice).unwrap_or_default() {
                add(line.as_bytes());
            }
        }
        out
    }

    fn materialise(&mut self, key: &Key, sel: &Sel) -> BTreeSet<String> {
        match sel {
            Sel::All => self.names_of(key),
            Sel::Names(n) => n.clone(),
        }
    }

    /// Evaluates `e`.
    pub fn eval(&mut self, e: &Expr) -> Res {
        match e {
            Expr::Pattern(p) => self.pattern(p),
            Expr::Set(ps) => {
                let mut out = Res::new();
                for p in ps {
                    let r = self.pattern(p);
                    union_into(&mut out, r);
                }
                out
            }
            Expr::Union(a, b) => {
                let mut l = self.eval(a);
                let r = self.eval(b);
                union_into(&mut l, r);
                l
            }
            Expr::Except(a, b) => {
                let l = self.eval(a);
                let r = self.eval(b);
                let mut out = Res::new();
                for (k, s) in l {
                    match r.get(&k) {
                        None => {
                            out.insert(k, s);
                        }
                        Some(Sel::All) => {}
                        Some(Sel::Names(rn)) => {
                            let left = self.materialise(&k, &s);
                            let keep: BTreeSet<String> = left.difference(rn).cloned().collect();
                            if !keep.is_empty() {
                                out.insert(k, Sel::Names(keep));
                            }
                        }
                    }
                }
                out
            }
            Expr::Intersect(a, b) => {
                let l = self.eval(a);
                let r = self.eval(b);
                let mut out = Res::new();
                for (k, s) in l {
                    let Some(rs) = r.get(&k) else { continue };
                    match (&s, rs) {
                        (Sel::All, Sel::All) => {
                            out.insert(k, Sel::All);
                        }
                        _ => {
                            let ln = self.materialise(&k, &s);
                            let rn = self.materialise(&k, rs);
                            let keep: BTreeSet<String> = ln.intersection(&rn).cloned().collect();
                            if !keep.is_empty() {
                                out.insert(k, Sel::Names(keep));
                            }
                        }
                    }
                }
                out
            }
            Expr::Kind(re, inner) => {
                let r = self.eval(inner);
                // Every generated record is a rule: `kind(rule, x)` is `x`.
                if matches!(re.as_str(), "rule" | ".*" | "")
                    || regex::search(re, " rule") && regex::search(re, "x rule")
                {
                    return r;
                }
                let mut out = Res::new();
                for (k, s) in r {
                    let names = self.materialise(&k, &s);
                    let classes = self.classes_of(&k);
                    let keep: BTreeSet<String> = names
                        .into_iter()
                        .filter(|n| classes.get(n).is_some_and(|c| regex::search(re, &format!("{c} rule"))))
                        .collect();
                    if !keep.is_empty() {
                        out.insert(k, Sel::Names(keep));
                    }
                }
                out
            }
            Expr::Filter(re, inner) => {
                let r = self.eval(inner);
                let mut out = Res::new();
                for (k, s) in r {
                    let names = self.materialise(&k, &s);
                    let keep: BTreeSet<String> =
                        names.into_iter().filter(|n| regex::search(re, &display_label(&k, n))).collect();
                    if !keep.is_empty() {
                        out.insert(k, Sel::Names(keep));
                    }
                }
                out
            }
        }
    }

    fn main_pkg(&mut self, pattern: &str, pkg: &str) -> bool {
        if self.broken.contains(pkg) {
            self.broken_error(pkg, false);
            false
        } else if self.data.is_some_and(|g| g.pkgs.contains_key(pkg)) {
            true
        } else {
            self.missing_error(pattern, pkg);
            false
        }
    }

    fn pattern(&mut self, pat: &str) -> Res {
        let mut out = Res::new();
        let (repo, rest) = match pat.strip_prefix('@') {
            Some(_) => match pat.split_once("//") {
                Some((r, rest)) => (r.trim_start_matches('@').to_string(), rest.to_string()),
                None => (pat.trim_start_matches('@').to_string(), String::new()),
            },
            None => (String::new(), pat.strip_prefix("//").unwrap_or(pat).to_string()),
        };
        let repo = if matches!(repo.as_str(), "" | "_main") { String::new() } else { repo };
        let rest = rest
            .strip_suffix(":all")
            .or_else(|| rest.strip_suffix(":*"))
            .or_else(|| rest.strip_suffix(":all-targets"))
            .map_or((rest.clone(), None), |r| (r.to_string(), Some(Sel::All)));
        let (path, explicit_all) = rest;
        if let Some(prefix) = path.strip_suffix("...").map(|p| p.trim_end_matches('/').to_string()) {
            // Recursive pattern.
            let under = |p: &str| prefix.is_empty() || p == prefix || p.starts_with(&format!("{prefix}/"));
            let mut any = false;
            if repo.is_empty() {
                let pkgs: Vec<String> =
                    self.data.map(|g| g.pkgs.keys().filter(|p| under(p)).cloned().collect()).unwrap_or_default();
                let broken: Vec<String> = self.broken.iter().filter(|p| under(p)).cloned().collect();
                for p in broken {
                    self.broken_error(&p, true);
                    any = true;
                }
                for p in pkgs {
                    if !self.broken.contains(&p) {
                        out.insert((String::new(), p), Sel::All);
                        any = true;
                    }
                }
            } else if let Some(r) = self.repo(&repo) {
                let canonical = r.canonical.clone();
                let pkgs: Vec<String> = r.pkgs.keys().filter(|p| under(p)).cloned().collect();
                for p in pkgs {
                    out.insert((canonical.clone(), p), Sel::All);
                    any = true;
                }
            } else {
                self.repo_error(pat, &repo);
                return out;
            }
            if !any {
                self.errors.push(QErr {
                    pkg: None,
                    text: format!("ERROR: Skipping '{pat}': no targets found beneath '{prefix}'\n"),
                });
            }
            return out;
        }
        let (pkg, name) = match path.split_once(':') {
            Some((p, n)) => (p.to_string(), Some(n.to_string())),
            None if explicit_all.is_some() => (path.clone(), None),
            None => (path.clone(), Some(path.rsplit('/').next().unwrap_or_default().to_string())),
        };
        let key = if repo.is_empty() {
            if !self.main_pkg(pat, &pkg) {
                return out;
            }
            (String::new(), pkg.clone())
        } else {
            let Some(r) = self.repo(&repo) else {
                self.repo_error(pat, &repo);
                return out;
            };
            let canonical = r.canonical.clone();
            if !r.pkgs.contains_key(&pkg) {
                self.missing_error(pat, &format!("@@{canonical}//{pkg}"));
                return out;
            }
            (canonical, pkg.clone())
        };
        match name {
            None => {
                out.insert(key, Sel::All);
            }
            Some(n) => {
                if self.names_of(&key).contains(&n) {
                    out.insert(key, Sel::Names(BTreeSet::from([n])));
                } else {
                    let ws = self.workspace.clone();
                    self.errors.push(QErr {
                        pkg: None,
                        text: format!(
                            "ERROR: no such target '{}': target '{n}' not declared in package '{pkg}' defined by \
                             {ws}/{pkg}/BUILD.bazel\n",
                            display_label(&key, &n)
                        ),
                    });
                }
            }
        }
        out
    }

    fn repo_error(&mut self, pat: &str, repo: &str) {
        self.errors.push(QErr {
            pkg: None,
            text: format!("ERROR: Skipping '{pat}': No repository visible as '@{repo}' from main repository\n"),
        });
    }
}

fn union_into(into: &mut Res, other: Res) {
    for (k, s) in other {
        match (into.get_mut(&k), s) {
            (None, s) => {
                into.insert(k, s);
            }
            (Some(Sel::All), _) => {}
            (Some(slot), Sel::All) => *slot = Sel::All,
            (Some(Sel::Names(a)), Sel::Names(b)) => a.extend(b),
        }
    }
}

fn display_label(key: &Key, name: &str) -> String {
    if key.0.is_empty() { format!("//{}:{name}", key.1) } else { format!("@@{}//{}:{name}", key.0, key.1) }
}

/// `BUILD.bazel`/`BUILD` and the 1-based line/column of `UNDEFINED_SOURCES` in a package's BUILD file (`1:1` when the
/// package does not exist on disk or the identifier is not there).
pub fn locate_error(workspace: &str, pkg: &str) -> (String, usize, usize) {
    for file in ["BUILD.bazel", "BUILD"] {
        let p = std::path::Path::new(workspace).join(pkg).join(file);
        if let Ok(text) = std::fs::read_to_string(&p) {
            for (i, line) in text.lines().enumerate() {
                if let Some(c) = line.find("UNDEFINED_SOURCES") {
                    return (file.to_string(), i + 1, c + 1);
                }
            }
            return (file.to_string(), 1, 1);
        }
    }
    ("BUILD.bazel".to_string(), 1, 1)
}

/// The attribute list of `INDEX_ATTRS` (§5.4.2); the generator writes exactly these.
pub const INDEX_ATTRS: &[&str] = &[
    "name",
    "srcs",
    "deps",
    "runtime_deps",
    "exports",
    "tags",
    "testonly",
    "main_class",
    "test_class",
    "main",
    "imports",
    "importpath",
    "embed",
    "generator_name",
    "generator_function",
    "data",
    "outs",
    "out",
];

/// Output options of one query.
#[derive(Debug, Clone)]
pub struct OutOpts {
    /// `--output`.
    pub output: String,
    /// `--relative_locations`.
    pub relative: bool,
    /// `--consistent_labels`.
    pub consistent: bool,
    /// Attributes to keep (when `--proto:output_rule_attrs` does not cover INDEX_ATTRS).
    pub attrs: Option<BTreeSet<String>>,
    /// Absolute prefix for main-repository locations.
    pub workspace: String,
    /// Output base (external locations).
    pub output_base: String,
    /// Units after which to stop.
    pub stop_after: Option<u64>,
    /// Over-long records to inject.
    pub huge: Vec<HugeRecord>,
}

/// Outputs the query result; returns the number of records written.
pub fn write(ctx: &mut Ctx, eval: &mut Eval<'_>, res: &Res, o: &OutOpts) -> Result<u64, Stop> {
    let pacing = ctx.pacing();
    let mut count: u64 = 0;
    let mut packages: BTreeSet<String> = BTreeSet::new();
    let mut emit = |ctx: &mut Ctx, key: &Key, line: &[u8]| -> Result<(), Stop> {
        ctx.check()?;
        if o.stop_after.is_some_and(|n| count >= n) {
            return Err(Stop::Limit);
        }
        match o.output.as_str() {
            "package" => {
                let p = if key.0.is_empty() {
                    key.1.clone()
                } else if o.consistent {
                    format!("@@{}//{}", key.0, key.1)
                } else {
                    format!("@{}//{}", key.0.trim_end_matches(['+', '~']), key.1)
                };
                if packages.insert(p.clone()) {
                    ctx.print(p.as_bytes())?;
                    ctx.print(b"\n")?;
                }
            }
            "label" | "label_kind" => {
                let label = record_label(line).unwrap_or_default();
                let label = if o.consistent { label.to_string() } else { label.trim_start_matches("@@").to_string() };
                if o.output == "label_kind" {
                    let class = record_class(line).unwrap_or("rule");
                    ctx.print(format!("{class} rule {label}\n").as_bytes())?;
                } else {
                    ctx.print(format!("{label}\n").as_bytes())?;
                }
            }
            _ => {
                let rewritten = rewrite(line, key, o);
                ctx.print(&rewritten)?;
                ctx.print(b"\n")?;
            }
        }
        count += 1;
        ctx.units = count;
        if pacing.query_chunk_records > 0 && count.is_multiple_of(pacing.query_chunk_records) {
            ctx.flush()?;
            ctx.sleep(pacing.query_chunk_ms)?;
        }
        Ok(())
    };
    for (key, sel) in res {
        let names = match sel {
            Sel::All => None,
            Sel::Names(n) => Some(n.clone()),
        };
        let keep = |line: &[u8]| match &names {
            None => true,
            Some(n) => record_label(line).and_then(split_label).is_some_and(|(_, _, name)| n.contains(name)),
        };
        if key.0.is_empty() && o.output == "package" && names.is_none() && o.stop_after.is_none() {
            // Every package in packages.tsv has records: print it without reading them (`//... --output=package`
            // at R1M would otherwise read 1.3 GB).
            if eval.data.is_some_and(|g| g.pkgs.contains_key(&key.1)) {
                emit(ctx, key, b"")?;
            }
            continue;
        }
        if key.0.is_empty() {
            if let Some(g) = eval.data {
                g.for_each_line(&key.1, &mut |line| if keep(line) { emit(ctx, key, line) } else { Ok(()) })?;
            }
            for h in o.huge.iter().filter(|h| h.package == key.1) {
                let name = h.name.clone().unwrap_or_else(|| "huge_record".into());
                if names.as_ref().is_none_or(|n| n.contains(&name)) {
                    let line = huge_record(&h.package, &name, h.bytes);
                    emit(ctx, key, line.as_bytes())?;
                }
            }
        } else if let Some(r) = eval.repo(&key.0.clone()).cloned() {
            for line in r.pkgs.get(&key.1).map(Vec::as_slice).unwrap_or_default() {
                if keep(line.as_bytes()) {
                    emit(ctx, key, line.as_bytes())?;
                }
            }
        }
    }
    ctx.flush()?;
    Ok(count)
}

fn rewrite(line: &[u8], key: &Key, o: &OutOpts) -> Vec<u8> {
    if o.relative && o.consistent && o.attrs.is_none() {
        return line.to_vec();
    }
    let Ok(text) = std::str::from_utf8(line) else { return line.to_vec() };
    let mut text = text.to_string();
    if let Some(keep) = &o.attrs {
        text = filter_attrs(&text, keep);
    }
    if !o.relative {
        let prefix = if key.0.is_empty() {
            format!("{}/", o.workspace)
        } else {
            format!("{}/external/{}/", o.output_base, key.0)
        };
        text = text.replacen("\"location\":\"", &format!("\"location\":\"{prefix}"), 1);
    }
    if !o.consistent {
        text = text.replace("\"@@//", "\"//");
    }
    text.into_bytes()
}

/// Keeps the entries of the record's `"attribute":[…]` array whose `name` is in `keep` (or starts with `$`), byte
/// for byte (no re-serialisation, so key order and escapes stay Bazel's).
pub fn filter_attrs(line: &str, keep: &BTreeSet<String>) -> String {
    const KEY: &str = "\"attribute\":[";
    let Some(start) = line.find(KEY).map(|i| i + KEY.len()) else { return line.to_string() };
    let bytes = line.as_bytes();
    let mut kept: Vec<&str> = Vec::new();
    let mut i = start;
    let mut end = line.len();
    while let Some(&b) = bytes.get(i) {
        match b {
            b']' => {
                end = i;
                break;
            }
            b'{' => {
                let obj_start = i;
                let mut depth = 0usize;
                let mut in_str = false;
                let mut esc = false;
                while let Some(&c) = bytes.get(i) {
                    i += 1;
                    if in_str {
                        if esc {
                            esc = false;
                        } else if c == b'\\' {
                            esc = true;
                        } else if c == b'"' {
                            in_str = false;
                        }
                        continue;
                    }
                    match c {
                        b'"' => in_str = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let obj = line.get(obj_start..i).unwrap_or_default();
                let name = crate::gendata::record_label(obj.as_bytes()).unwrap_or_default();
                if name.starts_with('$') || keep.contains(name) {
                    kept.push(obj);
                }
            }
            _ => i += 1,
        }
    }
    let mut out = String::with_capacity(line.len());
    out.push_str(line.get(..start).unwrap_or_default());
    out.push_str(&kept.join(","));
    out.push_str(line.get(end..).unwrap_or_default());
    out
}

/// A syntactically valid record line of (at least) `bytes` bytes: a `lib` target whose `srcs` list is padded.
pub fn huge_record(pkg: &str, name: &str, bytes: u64) -> String {
    let head = format!(
        "{{\"type\":\"RULE\",\"rule\":{{\"name\":\"@@//{pkg}:{name}\",\"ruleClass\":\"lib\",\"location\":\"{pkg}/BUILD.bazel:1:1\",\
         \"attribute\":[{{\"name\":\"name\",\"type\":\"STRING\",\"stringValue\":\"{name}\",\"explicitlySpecified\":true,\
         \"nodep\":false}},{{\"name\":\"srcs\",\"type\":\"LABEL_LIST\",\"stringListValue\":["
    );
    let tail = "],\"explicitlySpecified\":true,\"nodep\":false}]}}";
    let mut s = String::with_capacity(bytes as usize + 64);
    s.push_str(&head);
    let mut i: u64 = 0;
    while (s.len() + tail.len()) < bytes as usize {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("\"@@//{pkg}:huge_{i:09}.java\""));
        i += 1;
    }
    s.push_str(tail);
    s
}

/// The keep-set for `--proto:output_rule_attrs` (`None` = no filtering needed).
pub fn attr_filter(spec: Option<&str>) -> Option<BTreeSet<String>> {
    let spec = spec?;
    let set: BTreeSet<String> = spec.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect();
    if INDEX_ATTRS.iter().all(|a| set.contains(*a)) { None } else { Some(set) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_t1_shapes() {
        assert_eq!(
            parse("kind(rule, set(//a:all //b/c:all))").unwrap(),
            Expr::Kind("rule".into(), Box::new(Expr::Set(vec!["//a:all".into(), "//b/c:all".into()])))
        );
        assert_eq!(
            parse("//... - //x/... union @ext//:y").unwrap(),
            Expr::Union(
                Box::new(Expr::Except(
                    Box::new(Expr::Pattern("//...".into())),
                    Box::new(Expr::Pattern("//x/...".into()))
                )),
                Box::new(Expr::Pattern("@ext//:y".into()))
            )
        );
        assert_eq!(parse("'//a:b'").unwrap(), Expr::Pattern("//a:b".into()));
        assert_eq!(parse("kind(rule, set(").unwrap_err(), "premature end of input");
        assert!(parse("deps(//a)").unwrap_err().contains("not supported"));
        assert!(parse("").is_err());
        assert!(parse("//a )").is_err());
    }

    #[test]
    fn huge_records_have_the_requested_size() {
        for n in [300u64, 4096, 3 * 1024 * 1024] {
            let r = huge_record("a/b", "huge_record", n);
            assert!(r.len() as u64 >= n && (r.len() as u64) < n + 64, "{n} → {}", r.len());
            let v: serde_json::Value = serde_json::from_str(&r).unwrap();
            assert_eq!(v["rule"]["name"], "@@//a/b:huge_record");
        }
    }

    #[test]
    fn attr_filter_keeps_bytes() {
        let line = r#"{"type":"RULE","rule":{"name":"@@//a:b","attribute":[{"name":"deps","type":"LABEL_LIST","stringListValue":["@@//a:c"]},{"name":"srcs","selectorList":{"type":"LABEL_LIST","elements":[{"label":"x","value":"}"}]}},{"name":"$rule_implementation_hash","stringValue":"h"}]}}"#;
        let keep: BTreeSet<String> = ["deps".to_string()].into();
        assert_eq!(
            filter_attrs(line, &keep),
            r#"{"type":"RULE","rule":{"name":"@@//a:b","attribute":[{"name":"deps","type":"LABEL_LIST","stringListValue":["@@//a:c"]},{"name":"$rule_implementation_hash","stringValue":"h"}]}}"#
        );
        let keep: BTreeSet<String> = ["srcs".to_string()].into();
        assert!(filter_attrs(line, &keep).contains(r#"[{"name":"srcs","selectorList""#));
        assert_eq!(filter_attrs("{}", &keep), "{}");
    }

    #[test]
    fn attr_filter_only_when_needed() {
        assert_eq!(attr_filter(None), None);
        assert_eq!(attr_filter(Some(&INDEX_ATTRS.join(","))), None);
        assert_eq!(attr_filter(Some("name,deps")).map(|s| s.len()), Some(2));
    }
}
