//! The `.bazelrc` language: hirschgarten's lexer (`Bazelrc.flex`), parser (`Parsing.kt`), highlighter, flag annotator
//! (`BazelrcFlagAnnotator.kt`), completion (`BazelrcCompletionContributor.kt`), quick fixes and import references.

mod lexer;

use gd_core::{CompletionCandidate, CompletionKind, Diag, Edit, Fix, HoverContent, Severity, TextRange};

use crate::flags;
use crate::psi::{Builder, Child, LeafName, Node, NodeKind, Token};
pub use lexer::Tk;

/// One flag element of a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcFlag {
    /// `"--foo"` or `"-c"` (the `FLAG` token); empty for a positional value such as `//...` or `-//x`.
    pub name: String,
    /// The raw text after `=` (possibly empty), or of the space-separated value tokens; `None` without value.
    pub value: Option<String>,
    /// The whole flag element.
    pub range: TextRange,
    /// The `FLAG` token (empty range at the element start when there is none).
    pub name_range: TextRange,
}

/// `command[:config] flags…`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcLine {
    /// The `COMMAND` token text (without quotes; empty when missing).
    pub command: String,
    pub config: Option<String>,
    pub command_range: TextRange,
    /// The `CONFIG` token (the name after `:`), when there is one.
    pub config_range: Option<TextRange>,
    pub flags: Vec<RcFlag>,
}

/// `import` / `try-import`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcImport {
    pub optional: bool,
    /// The path as written, without surrounding quotes (empty when missing).
    pub path: String,
    /// The path token (the keyword when the path is missing).
    pub range: TextRange,
}

/// A parsed `.bazelrc`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RcFile {
    pub lines: Vec<RcLine>,
    pub imports: Vec<RcImport>,
    /// Parser errors (code [`codes::SYNTAX`]).
    pub errors: Vec<Diag>,
}

/// Diagnostic codes produced by this module.
pub mod codes {
    pub const SYNTAX: &str = "syntax";
    pub const UNKNOWN_FLAG: &str = "unknown_flag";
    pub const UNDOCUMENTED_FLAG: &str = "undocumented_flag";
    pub const NOOP_FLAG: &str = "noop_flag";
    pub const DEPRECATED_FLAG: &str = "deprecated_flag";
    pub const OLD_FLAG_NAME: &str = "old_flag_name";
    pub const FLAG_NOT_APPLICABLE: &str = "flag_not_applicable";
}

/// Composite node kinds (`BazelrcElementTypes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nk {
    File,
    Line,
    Flag,
    Import,
}

pub(crate) struct Parsed {
    pub tokens: Vec<Token<Tk>>,
    pub tree: Node<Nk>,
}

fn trivia(k: Tk) -> bool {
    k.is_trivia()
}

struct Parser<'a, 't> {
    b: Builder<'a, Tk, Nk>,
    text: &'t str,
}

impl Parser<'_, '_> {
    fn at(&mut self, k: Tk) -> bool {
        self.b.token_type() == Some(k)
    }

    fn at_any(&mut self, ks: &[Tk]) -> bool {
        self.b.token_type().is_some_and(|t| ks.contains(&t))
    }

    fn match_token(&mut self, k: Tk) -> bool {
        if self.at(k) {
            self.b.advance();
            true
        } else {
            false
        }
    }

    fn advance_error(&mut self, msg: &str) {
        let m = self.b.mark();
        self.b.advance();
        self.b.error_marker(m, msg);
    }

    fn expect(&mut self, k: Tk, msg: &str) -> bool {
        if self.match_token(k) {
            true
        } else {
            self.advance_error(msg);
            false
        }
    }

    fn parse_file(&mut self) {
        const COMMAND_PREFIXES: [Tk; 3] = [Tk::Command, Tk::DoubleQuote, Tk::SingleQuote];
        while !self.b.eof() {
            if self.at(Tk::Import) {
                self.parse_import();
            } else if self.at_any(&COMMAND_PREFIXES) {
                self.parse_line();
            } else {
                self.advance_error("<import>, <try-import> or command expected)");
            }
        }
    }

    fn parse_import(&mut self) {
        let m = self.b.mark();
        self.expect(Tk::Import, "<import> or <try-import> expected");
        if !self.match_token(Tk::Value) {
            self.b.error("Import path expected");
        }
        while self.at(Tk::Value) {
            self.advance_error("Unexpected import path");
        }
        self.b.done(m, Nk::Import);
    }

    fn parse_line(&mut self) {
        let m = self.b.mark();
        self.parse_command();
        while self.at_any(&[Tk::Flag, Tk::Eq, Tk::Value]) {
            self.parse_flag();
        }
        self.b.done(m, Nk::Line);
    }

    fn parse_command(&mut self) {
        let mut quote = None;
        if self.at_any(&[Tk::DoubleQuote, Tk::SingleQuote]) {
            quote = self.b.token_type();
            self.b.advance();
        }
        self.expect(Tk::Command, "Command expected");
        if self.match_token(Tk::Colon) {
            self.match_token(Tk::Config);
        }
        if let Some(q) = quote
            && !self.past_new_line()
        {
            self.match_token(q);
        }
    }

    fn parse_flag(&mut self) {
        let m = self.b.mark();
        self.match_token(Tk::Flag);
        self.match_token(Tk::Eq);
        self.match_token(Tk::Value);
        while self.at_any(&[Tk::Value, Tk::SingleQuote, Tk::DoubleQuote]) && !self.past_new_line() {
            self.b.advance();
        }
        self.b.done(m, Nk::Flag);
    }

    /// Whether the trivia right before the current token contains a newline (hirschgarten `pastNewLine`).
    fn past_new_line(&mut self) -> bool {
        let mut off = -1isize;
        while let Some(t) = self.b.raw_lookup(off) {
            if !t.kind.is_trivia() {
                return false;
            }
            if self.text.get(t.range.start as usize..t.range.end as usize).is_some_and(|s| s.contains('\n')) {
                return true;
            }
            off -= 1;
        }
        false
    }
}

pub(crate) fn parse_tree(text: &str) -> Parsed {
    let tokens = lexer::tokenize(text);
    let tree = {
        let mut p = Parser { b: Builder::new(&tokens, &trivia), text };
        p.parse_file();
        p.b.build(Nk::File, u32::try_from(text.len()).unwrap_or(u32::MAX))
    };
    Parsed { tokens, tree }
}

fn tok_text<'t>(text: &'t str, t: &Token<Tk>) -> &'t str {
    text.get(t.range.start as usize..t.range.end as usize).unwrap_or("")
}

fn direct_tokens<'p>(p: &'p Parsed, n: &'p Node<Nk>) -> impl Iterator<Item = &'p Token<Tk>> + 'p {
    n.children.iter().filter_map(|c| match c {
        Child::Token(i) => p.tokens.get(*i),
        Child::Node(_) => None,
    })
}

fn collect_errors(n: &Node<Nk>, out: &mut Vec<Diag>) {
    if let NodeKind::Error(msg) = &n.kind {
        out.push(Diag::new(n.range, Severity::Error, codes::SYNTAX, msg.clone()));
    }
    for c in n.nodes() {
        collect_errors(c, out);
    }
}

fn unquote(s: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q) {
            return inner.strip_suffix(q).unwrap_or(inner);
        }
    }
    s
}

fn to_file(text: &str, p: &Parsed) -> RcFile {
    let mut rc = RcFile::default();
    for n in p.tree.nodes() {
        match n.kind {
            NodeKind::Node(Nk::Line) => {
                let mut line = RcLine {
                    command: String::new(),
                    config: None,
                    command_range: TextRange::new(n.range.start, n.range.start),
                    config_range: None,
                    flags: Vec::new(),
                };
                for t in direct_tokens(p, n) {
                    match t.kind {
                        Tk::Command if line.command.is_empty() => {
                            line.command = tok_text(text, t).to_string();
                            line.command_range = t.range;
                        }
                        Tk::Config if line.config.is_none() => {
                            line.config = Some(tok_text(text, t).to_string());
                            line.config_range = Some(t.range);
                        }
                        _ => {}
                    }
                }
                for f in n.nodes().filter(|f| f.kind == NodeKind::Node(Nk::Flag)) {
                    line.flags.push(to_flag(text, p, f));
                }
                rc.lines.push(line);
            }
            NodeKind::Node(Nk::Import) => {
                let toks: Vec<&Token<Tk>> = direct_tokens(p, n).collect();
                let kw = toks.iter().find(|t| t.kind == Tk::Import);
                let optional = kw.is_some_and(|t| tok_text(text, t).starts_with("try-"));
                let path_tok = toks.iter().find(|t| t.kind == Tk::Value);
                let (path, range) = match (path_tok, kw) {
                    (Some(t), _) => (unquote(tok_text(text, t)).to_string(), t.range),
                    (None, Some(k)) => (String::new(), k.range),
                    (None, None) => (String::new(), n.range),
                };
                rc.imports.push(RcImport { optional, path, range });
            }
            _ => {}
        }
    }
    collect_errors(&p.tree, &mut rc.errors);
    rc
}

fn to_flag(text: &str, p: &Parsed, f: &Node<Nk>) -> RcFlag {
    let toks: Vec<&Token<Tk>> = f.tokens().iter().filter_map(|&i| p.tokens.get(i)).collect();
    let name_tok = toks.iter().find(|t| t.kind == Tk::Flag);
    let eq = toks.iter().find(|t| t.kind == Tk::Eq);
    let first_value = toks.iter().find(|t| matches!(t.kind, Tk::Value | Tk::SingleQuote | Tk::DoubleQuote));
    let value_start = match (eq, first_value) {
        (Some(e), _) => Some(e.range.end),
        (None, Some(v)) => Some(v.range.start),
        (None, None) => None,
    };
    RcFlag {
        name: name_tok.map(|t| tok_text(text, t).to_string()).unwrap_or_default(),
        value: value_start.map(|s| text.get(s as usize..f.range.end as usize).unwrap_or("").to_string()),
        range: f.range,
        name_range: name_tok.map_or(TextRange::new(f.range.start, f.range.start), |t| t.range),
    }
}

/// Parses a `.bazelrc` (hirschgarten `Bazelrc.flex` states, `\` continuations).
pub fn parse(text: &str) -> RcFile {
    to_file(text, &parse_tree(text))
}

/// The parse tree in hirschgarten's `DebugUtil.psiToString` format (`testData/bazelrc/parser/*.txt`).
pub fn debug_tree(text: &str) -> String {
    let p = parse_tree(text);
    crate::psi::dump(
        &p.tree,
        text,
        &p.tokens,
        &|n: &Nk| match n {
            Nk::File => "FILE".to_string(),
            Nk::Line => "BazelrcLine(LINE)".to_string(),
            Nk::Flag => "BazelrcFlag(FLAG)".to_string(),
            Nk::Import => "BazelrcImport(IMPORT)".to_string(),
        },
        &|k: Tk| match k {
            Tk::Ws => LeafName::Whitespace,
            Tk::Comment => LeafName::Comment("Bazelrc:COMMENT".to_string()),
            k => LeafName::Element(format!("Bazelrc:{}", k.debug_name())),
        },
    )
}

/// `(range, SDK highlight kind)` per token: comments, `import` keywords and commands (`keyword`), `:` (`punctuation`),
/// configs (`label`), flags (`attribute`), `=` (`operator`), values and quotes (`string`).
pub fn highlights(text: &str) -> Vec<(TextRange, &'static str)> {
    lexer::tokenize(text)
        .iter()
        .filter_map(|t| {
            let kind = match t.kind {
                Tk::Ws => return None,
                Tk::Comment => "comment",
                Tk::Import | Tk::Command => "keyword",
                Tk::Colon => "punctuation",
                Tk::Config => "label",
                Tk::Flag => "attribute",
                Tk::Eq => "operator",
                Tk::Value | Tk::SingleQuote | Tk::DoubleQuote => "string",
            };
            Some((t.range, kind))
        })
        .collect()
}

fn flag_diag(line: &RcLine, f: &RcFlag) -> Option<Diag> {
    let name = f.name.as_str();
    if name.is_empty() || flags::is_starlark_flag(name) {
        return None;
    }
    let r = f.name_range;
    let Some(fr) = flags::lookup(name) else {
        return Some(Diag::new(r, Severity::Warning, codes::UNKNOWN_FLAG, format!("Unknown flag: {name}")));
    };
    let flag = fr.flag;
    if flag.is_hidden() {
        return Some(Diag::new(r, Severity::Info, codes::UNDOCUMENTED_FLAG, format!("Undocumented flag: {name}")));
    }
    if flag.is_no_op() {
        let mut d = Diag::new(r, Severity::Info, codes::NOOP_FLAG, format!("Flag: {name} doesn't do anything"));
        d.unnecessary = true;
        d.fixes.push(Fix {
            title: "Delete NO_OP flag use".to_string(),
            edits: vec![Edit { range: f.range, text: String::new() }],
            preferred: true,
        });
        return Some(d);
    }
    let deprecated = if flag.name == "watchfs" { line.command == "startup" } else { flag.is_deprecated() };
    if deprecated {
        let mut d = Diag::new(r, Severity::Warning, codes::DEPRECATED_FLAG, format!("Flag: {name} is deprecated"));
        d.deprecated = true;
        return Some(d);
    }
    if fr.via_old_name {
        let prefix = if fr.negated { "--no" } else { "--" };
        let new_name = format!("{prefix}{}", flag.name);
        let mut d = Diag::new(
            r,
            Severity::Info,
            codes::OLD_FLAG_NAME,
            format!("'{name}' is deprecated. use '{new_name}' instead."),
        );
        d.deprecated = true;
        d.fixes.push(Fix {
            title: format!("Replace with {} variant", flag.name),
            edits: vec![Edit { range: r, text: new_name }],
            preferred: true,
        });
        return Some(d);
    }
    if !flag.applies_to(&line.command) {
        return Some(Diag::new(
            r,
            Severity::Info,
            codes::FLAG_NOT_APPLICABLE,
            format!("Flag: {name} is not applicable to command {}", line.command),
        ));
    }
    None
}

/// Flag checks (hirschgarten `BazelrcFlagAnnotator`, first match wins): unknown → warning; undocumented (`HIDDEN`) →
/// info; no-op → info + "delete" fix; deprecated (`watchfs` only under `startup`) → warning; old name → info + rename
/// fix; not applicable to the line's command (other than `common`/`always`) → info. Starlark flags and the bare `--`
/// are skipped. Also returns `rc.errors`.
pub fn diagnostics(rc: &RcFile) -> Vec<Diag> {
    let mut out = rc.errors.clone();
    for line in &rc.lines {
        for f in &line.flags {
            if let Some(d) = flag_diag(line, f) {
                out.push(d);
            }
        }
    }
    out
}

/// `(name, description)` of every command hirschgarten completes, plus `startup` (rc-only startup options).
pub const COMMANDS: &[(&str, &str)] = &[
    ("common", "flags that apply to all commands"),
    ("analyze-profile", "Analyzes build profile data."),
    ("aquery", "Analyzes the given targets and queries the action graph."),
    ("build", "Builds the specified targets."),
    ("canonicalize-flags", "Canonicalizes a list of bazel options."),
    ("clean", "Removes output files and optionally stops the server."),
    ("coverage", "Generates code coverage report for specified test targets."),
    ("cquery", "Loads, analyzes, and queries the specified targets w/ configurations."),
    ("dump", "Dumps the internal state of the bazel server process."),
    ("fetch", "Fetches external repositories that are prerequisites to the targets."),
    ("help", "Prints help for commands, or the index."),
    ("info", "Displays runtime info about the bazel server."),
    ("license", "Prints the license of this software."),
    ("mobile-install", "Installs targets to mobile devices."),
    ("mod", "Queries the Bzlmod external dependency graph"),
    ("print_action", "Prints the command line args for compiling a file."),
    ("query", "Executes a dependency graph query."),
    ("run", "Runs the specified target."),
    ("shutdown", "Stops the bazel server."),
    ("sync", "Syncs all repositories specified in the workspace file"),
    ("test", "Builds and runs the specified test targets."),
    ("vendor", "Fetches external repositories into a folder specified by the flag --vendor_dir."),
    ("version", "Prints version information for bazel."),
    ("startup", "Startup options, passed to the Bazel server when it starts."),
];

const IMPORT_KEYWORDS: &[(&str, &str)] =
    &[("import", "add a required import statement"), ("try-import", "adds an optional import statement")];

/// The end of the logical line containing `pos` (the next `\n` that is not escaped by a `\`).
fn logical_line_end(text: &str, pos: usize) -> usize {
    let b = text.as_bytes();
    let mut i = pos;
    while i < b.len() {
        if b.get(i) == Some(&b'\n') {
            let escaped = match i.checked_sub(1).and_then(|j| b.get(j)) {
                Some(b'\\') => true,
                Some(b'\r') => i >= 2 && b.get(i - 2) == Some(&b'\\'),
                _ => false,
            };
            if !escaped {
                return i;
            }
        }
        i += 1;
    }
    b.len()
}

/// The start of the whitespace-delimited word ending at `offset`.
fn word_start(text: &str, offset: usize) -> usize {
    let b = text.as_bytes();
    let mut i = offset.min(b.len());
    while i > 0 && b.get(i - 1).is_some_and(|c| !c.is_ascii_whitespace()) {
        i -= 1;
    }
    i
}

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Completion at `offset`: commands and `import`/`try-import` at the start of a line; config names after `cmd:`
/// (`declared_configs` — e.g. from imported files — plus the configs of this file); flags applicable to the line's
/// command after it (hirschgarten: old names and `NO_OP` flags are not offered).
pub fn completions(text: &str, offset: u32, declared_configs: &[String]) -> Vec<CompletionCandidate> {
    let off = (offset as usize).min(text.len());
    let p = parse_tree(text);
    let rc = to_file(text, &p);
    // Nothing inside a comment (hirschgarten's completion patterns match only command, config and flag tokens).
    if p.tokens.iter().any(|t| t.kind == Tk::Comment && t.range.start < to32(off) && to32(off) <= t.range.end) {
        return Vec::new();
    }
    let ws = word_start(text, off);
    let replace = Some(TextRange::new(to32(ws), to32(off)));

    // Inside a line: config or flag position.
    for (line_node, line) in p.tree.nodes().filter(|n| n.kind == NodeKind::Node(Nk::Line)).zip(rc.lines.iter()) {
        let start = line_node.range.start as usize;
        let end = logical_line_end(text, start);
        if off < start || off > end {
            continue;
        }
        let config_tok = direct_tokens(&p, line_node).find(|t| t.kind == Tk::Colon);
        if line.command.is_empty()
            || (off <= line.command_range.end as usize && off >= line.command_range.start as usize)
        {
            break; // the command word itself: fall through to command completion
        }
        if let Some(colon) = config_tok {
            let config_end = direct_tokens(&p, line_node)
                .find(|t| t.kind == Tk::Config)
                .map_or(colon.range.end, |t| t.range.end) as usize;
            if off >= colon.range.end as usize && off <= config_end {
                let mut names: Vec<String> = declared_configs.to_vec();
                names.extend(declared_configs_of(&rc));
                names.sort();
                names.dedup();
                let r = Some(TextRange::new(colon.range.end, to32(off)));
                return names
                    .into_iter()
                    .map(|n| CompletionCandidate {
                        label: n.clone(),
                        insert: n,
                        kind: CompletionKind::Value,
                        replace: r,
                        ..Default::default()
                    })
                    .collect();
            }
        }
        let word = text.get(ws..off).unwrap_or("");
        if let Some((name, _)) = word.split_once('=') {
            return value_candidates(name, to32(ws + name.len() + 1), to32(off));
        }
        if !word.is_empty() && !word.starts_with('-') {
            return Vec::new();
        }
        return flag_candidates(&line.command, replace);
    }

    // Start of a line: commands and import keywords (only when nothing but the word precedes the caret).
    let line_start = text.get(..ws).map_or(0, |s| s.rfind('\n').map_or(0, |i| i + 1));
    let before = text.get(line_start..ws).unwrap_or("");
    let ws = if text.get(ws..).is_some_and(|w| w.starts_with(['"', '\''])) { ws + 1 } else { ws };
    let replace = Some(TextRange::new(to32(ws.min(off)), to32(off)));
    if !before.trim().is_empty() {
        return Vec::new();
    }
    let mut out: Vec<CompletionCandidate> = COMMANDS
        .iter()
        .map(|(name, desc)| CompletionCandidate {
            label: (*name).to_string(),
            insert: (*name).to_string(),
            kind: CompletionKind::Keyword,
            detail: Some((*desc).to_string()),
            replace,
            ..Default::default()
        })
        .collect();
    out.extend(IMPORT_KEYWORDS.iter().map(|(kw, desc)| CompletionCandidate {
        label: (*kw).to_string(),
        insert: format!("{kw} "),
        kind: CompletionKind::Keyword,
        detail: Some((*desc).to_string()),
        replace,
        ..Default::default()
    }));
    out
}

fn flag_candidates(command: &str, replace: Option<TextRange>) -> Vec<CompletionCandidate> {
    let mut out = Vec::new();
    for f in flags::for_command(command) {
        if f.is_no_op() {
            continue;
        }
        for (key, _, old) in f.keys() {
            if old {
                continue;
            }
            out.push(CompletionCandidate {
                label: key.clone(),
                insert: key,
                kind: CompletionKind::Property,
                detail: f.value_help.clone(),
                doc_markdown: Some(flags::short_help(f)),
                replace,
                ..Default::default()
            });
        }
    }
    out
}

/// Values of `--flag=` for boolean, tri-state and enumerated flags.
fn value_candidates(flag_text: &str, start: u32, end: u32) -> Vec<CompletionCandidate> {
    let Some(fr) = flags::lookup(flag_text) else { return Vec::new() };
    let values: Vec<String> = match &fr.flag.ty {
        flags::FlagType::Bool => vec!["true".into(), "false".into()],
        flags::FlagType::TriState => vec!["auto".into(), "yes".into(), "no".into()],
        flags::FlagType::OneOf(v) => v.clone(),
        _ => return Vec::new(),
    };
    values
        .into_iter()
        .map(|v| CompletionCandidate {
            label: v.clone(),
            insert: v,
            kind: CompletionKind::Value,
            replace: Some(TextRange::new(start, end)),
            ..Default::default()
        })
        .collect()
}

fn declared_configs_of(rc: &RcFile) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in &rc.lines {
        if let Some(c) = &l.config
            && !c.is_empty()
            && !out.contains(c)
        {
            out.push(c.clone());
        }
    }
    out
}

/// Hover on a flag (its documentation), a command or an import keyword.
pub fn hover(text: &str, offset: u32) -> Option<HoverContent> {
    let toks = lexer::tokenize(text);
    let t = toks
        .iter()
        .find(|t| t.range.start <= offset && offset < t.range.end && !t.kind.is_trivia())
        .or_else(|| toks.iter().find(|t| t.range.end == offset && !t.kind.is_trivia()))?;
    let s = tok_text(text, t);
    let markdown = match t.kind {
        Tk::Flag => flags::doc_markdown(flags::lookup(s)?.flag),
        Tk::Command => {
            let (_, desc) = COMMANDS.iter().find(|(c, _)| *c == s)?;
            format!("**{s}**\n\n{desc}")
        }
        Tk::Import => {
            let (_, desc) = IMPORT_KEYWORDS.iter().find(|(c, _)| *c == s)?;
            format!("**{s}**: {desc}")
        }
        _ => return None,
    };
    Some(HoverContent { markdown, range: Some(t.range) })
}

/// Quick fixes for the flags intersecting `range`: delete a no-op flag, rename an old flag name.
pub fn code_actions(text: &str, range: TextRange) -> Vec<Fix> {
    let rc = parse(text);
    diagnostics(&rc)
        .into_iter()
        .filter(|d| d.range.start <= range.end && range.start <= d.range.end)
        .flat_map(|d| d.fixes)
        .collect()
}

/// `(path range, absolute path)` of every import: `%workspace%` as first segment = `workspace_root`, other relative
/// paths are relative to `file_dir` (hirschgarten `BazelrcImportReference`).
pub fn import_targets(rc: &RcFile, file_dir: &str, workspace_root: &str) -> Vec<(TextRange, String)> {
    rc.imports
        .iter()
        .filter(|i| !i.path.is_empty())
        .map(|i| {
            let p = i.path.as_str();
            let abs = if let Some(rest) = p.strip_prefix("%workspace%") {
                gd_core::paths::join(workspace_root, rest.trim_start_matches('/'))
            } else {
                gd_core::paths::join(file_dir, p)
            };
            (i.range, abs)
        })
        .collect()
}

/// `(key, range)` anchors of the document index ([`index_edges`]).
pub type Anchors = Vec<(String, TextRange)>;

/// Key prefix of a config name in the document index ([`index_edges`]).
pub const CONFIG_KEY: &str = "bazelrc-config:";

/// Document-index edges of a `.bazelrc` (OpenIDEA document indexer): every `command:<config>` declares the key
/// `bazelrc-config:<config>` at the config name, every `--config=<config>` / `--config <config>` references it at
/// the value. Configs are one namespace across the project's rc files (imports included), so Find Usages and Rename
/// of a config cover all of them. Quoted or computed names are skipped. `(definitions, references)`.
pub fn index_edges(rc: &RcFile, text: &str) -> (Anchors, Anchors) {
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'));
    let mut defs = Vec::new();
    let mut refs = Vec::new();
    for line in &rc.lines {
        if let (Some(name), Some(r)) = (&line.config, line.config_range)
            && plain(name)
            && text.get(r.start as usize..r.end as usize) == Some(name.as_str())
        {
            defs.push((format!("{CONFIG_KEY}{name}"), r));
        }
        for f in &line.flags {
            if f.name != "--config" {
                continue;
            }
            let Some(v) = f.value.as_deref() else { continue };
            let v_trim = v.trim_end();
            if !plain(v_trim) {
                continue;
            }
            let end = f.range.end - (v.len() - v_trim.len()) as u32;
            let start = end - v_trim.len() as u32;
            if text.get(start as usize..end as usize) == Some(v_trim) {
                refs.push((format!("{CONFIG_KEY}{v_trim}"), TextRange::new(start, end)));
            }
        }
    }
    (defs, refs)
}

/// Config names declared in this file (`build:<config>`), in order of first appearance.
pub fn declared_configs(rc: &RcFile) -> Vec<String> {
    declared_configs_of(rc)
}

#[cfg(test)]
mod tests;
