//! `xtask gen-flags` (WP5, docs/DESIGN.md §2.4.7): extracts the `@Option(...)` annotations of hirschgarten's
//! `KnownFlags.kt` (~1 030 Bazel flags) into `crates/gd-bazelrc/data/flags.json`.
//!
//! Usage: `cargo run -p xtask -- gen-flags [--hirschgarten <path>] [--check]`
//! - `--hirschgarten <path>`: hirschgarten checkout (default `<root>/_ref/hirschgarten`).
//! - `--check`: regenerate in memory and fail if the committed file differs (writes nothing).
//!
//! The Kotlin source is not parsed with regexes: a small tokenizer understands exactly the constructs the file uses
//! (regular and raw string literals with `${'$'}` templates, char literals, `[...]` array literals, enum references,
//! booleans). Raw (`"""`) help strings get Kotlin `trimIndent()` semantics, as hirschgarten's documentation renderer
//! applies (`BazelFlagDocumentationTarget.kt`). The flag type comes from the `Flag.<Type>(...)` initialiser that
//! follows each annotation. `OneOf` flags list their values in `valueHelp` (`"a, b or c"`).
//!
//! Output format (one flag object per line, deterministic for identical inputs):
//! `{"source": {upstream, commit, path, sha256, bytes}, "flags": [{name, old_name?, abbrev?, help, value_help?,
//! default?, type, one_of?, commands, effect_tags, metadata_tags, allow_multiple, expands_to?}, ...]}`.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::check_third_party::{hex, sha256};

/// `KnownFlags.kt` inside a hirschgarten checkout.
pub const KNOWN_FLAGS: &str =
    "intellij.bazel.projectview/src/org/jetbrains/bazel/languages/bazelrc/flags/KnownFlags.kt";
const UPSTREAM: &str = "https://github.com/JetBrains/hirschgarten";
/// Output, repository-relative.
pub const OUTPUT: &str = "crates/gd-bazelrc/data/flags.json";

pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let mut hg = root.join("_ref/hirschgarten");
    let mut check = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--hirschgarten" => hg = PathBuf::from(it.next().ok_or("--hirschgarten needs a path")?),
            "--check" => check = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let src_path = hg.join(KNOWN_FLAGS);
    let bytes = fs::read(&src_path).map_err(|e| format!("{}: {e}", src_path.display()))?;
    let text = String::from_utf8(bytes.clone()).map_err(|e| format!("{}: {e}", src_path.display()))?;
    let flags = extract(&text)?;
    let commit = git_head(&hg).unwrap_or_else(|| "unknown".to_string());
    let out = render(&flags, &commit, &hex(&sha256(&bytes)), bytes.len());
    let path = root.join(OUTPUT);
    if check {
        if fs::read(&path).ok().as_deref() != Some(out.as_bytes()) {
            return Err(format!("{OUTPUT} is out of date (run `cargo run -p xtask -- gen-flags`)"));
        }
    } else {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        fs::write(&path, &out).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    println!("gen-flags: {} flags from {KNOWN_FLAGS} @ {commit} -> {OUTPUT}", flags.len());
    Ok(())
}

fn git_head(repo: &Path) -> Option<String> {
    let out = std::process::Command::new("git").arg("-C").arg(repo).args(["rev-parse", "HEAD"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// One extracted `@Option`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RawFlag {
    pub name: String,
    pub old_name: String,
    pub abbrev: Option<char>,
    pub help: String,
    pub value_help: String,
    pub default: String,
    pub ty: String,
    pub commands: Vec<String>,
    pub effect_tags: Vec<String>,
    pub metadata_tags: Vec<String>,
    pub allow_multiple: bool,
    pub expands_to: Vec<String>,
}

/// Renders the JSON file (one flag per line).
pub fn render(flags: &[RawFlag], commit: &str, sha: &str, bytes: usize) -> String {
    let source = json!({
        "upstream": UPSTREAM,
        "commit": commit,
        "path": KNOWN_FLAGS,
        "sha256": sha,
        "bytes": bytes,
    });
    let mut s = String::from("{\n\"source\": ");
    s.push_str(&source.to_string());
    s.push_str(",\n\"flags\": [\n");
    for (i, f) in flags.iter().enumerate() {
        s.push_str(&to_json(f).to_string());
        s.push_str(if i + 1 < flags.len() { ",\n" } else { "\n" });
    }
    s.push_str("]\n}\n");
    s
}

fn to_json(f: &RawFlag) -> Value {
    let mut m = Map::new();
    m.insert("name".into(), json!(f.name));
    if !f.old_name.is_empty() {
        m.insert("old_name".into(), json!(f.old_name));
    }
    if let Some(c) = f.abbrev {
        m.insert("abbrev".into(), json!(c.to_string()));
    }
    m.insert("help".into(), json!(f.help));
    if !f.value_help.is_empty() {
        m.insert("value_help".into(), json!(f.value_help));
    }
    if !f.default.is_empty() {
        m.insert("default".into(), json!(f.default));
    }
    m.insert("type".into(), json!(f.ty));
    if f.ty == "OneOf" {
        m.insert("one_of".into(), json!(one_of_values(&f.value_help)));
    }
    m.insert("commands".into(), json!(f.commands));
    m.insert("effect_tags".into(), json!(f.effect_tags));
    m.insert("metadata_tags".into(), json!(f.metadata_tags));
    m.insert("allow_multiple".into(), json!(f.allow_multiple));
    if !f.expands_to.is_empty() {
        m.insert("expands_to".into(), json!(f.expands_to));
    }
    Value::Object(m)
}

/// `"off, warning or error"` → `["off", "warning", "error"]`.
pub fn one_of_values(value_help: &str) -> Vec<String> {
    value_help
        .split(',')
        .flat_map(|part| part.split(" or "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// Kotlin tokenizer (just enough for KnownFlags.kt)
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Char(char),
    Punct(char),
}

struct Lexer<'a> {
    s: &'a [u8],
    text: &'a str,
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str, pos: usize) -> Self {
        Self { s: text.as_bytes(), text, pos }
    }

    fn peek(&self, off: usize) -> Option<u8> {
        self.s.get(self.pos + off).copied()
    }

    fn skip_trivia(&mut self) {
        loop {
            match self.peek(0) {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.pos += 1,
                Some(b'/') if self.peek(1) == Some(b'/') => {
                    while let Some(c) = self.peek(0) {
                        if c == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                Some(b'/') if self.peek(1) == Some(b'*') => {
                    self.pos += 2;
                    while self.pos < self.s.len() && !(self.peek(0) == Some(b'*') && self.peek(1) == Some(b'/')) {
                        self.pos += 1;
                    }
                    self.pos += 2;
                }
                _ => return,
            }
        }
    }

    fn next(&mut self) -> Result<Option<Tok>, String> {
        self.skip_trivia();
        let Some(c) = self.peek(0) else { return Ok(None) };
        if c == b'"' {
            if self.peek(1) == Some(b'"') && self.peek(2) == Some(b'"') {
                return self.raw_string().map(Some);
            }
            return self.string().map(Some);
        }
        if c == b'\'' {
            return self.char_lit().map(Some);
        }
        if c.is_ascii_alphanumeric() || c == b'_' {
            let start = self.pos;
            while let Some(c) = self.peek(0) {
                if c.is_ascii_alphanumeric() || c == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            return Ok(Some(Tok::Ident(self.text[start..self.pos].to_string())));
        }
        let ch = self.text[self.pos..].chars().next().ok_or("unexpected end")?;
        self.pos += ch.len_utf8();
        Ok(Some(Tok::Punct(ch)))
    }

    fn err(&self, msg: &str) -> String {
        let line = self.text[..self.pos.min(self.text.len())].matches('\n').count() + 1;
        format!("KnownFlags.kt:{line}: {msg}")
    }

    /// `${'$'}` → `$` (the only template the file uses); anything else is an error.
    fn template(&mut self, out: &mut String) -> Result<(), String> {
        if self.text[self.pos..].starts_with("${'$'}") {
            self.pos += "${'$'}".len();
            out.push('$');
            Ok(())
        } else if self.peek(1).is_some_and(|c| c.is_ascii_alphabetic() || c == b'{') {
            Err(self.err("unsupported string template"))
        } else {
            self.pos += 1;
            out.push('$');
            Ok(())
        }
    }

    fn string(&mut self) -> Result<Tok, String> {
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek(0) else { return Err(self.err("unterminated string")) };
            match c {
                b'"' => {
                    self.pos += 1;
                    return Ok(Tok::Str(out));
                }
                b'\\' => {
                    let e = self.peek(1).ok_or_else(|| self.err("bad escape"))?;
                    self.pos += 2;
                    match e {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'b' => out.push('\u{8}'),
                        b'"' | b'\\' | b'\'' | b'$' => out.push(e as char),
                        b'u' => {
                            let hexs = self.text.get(self.pos..self.pos + 4).ok_or_else(|| self.err("bad \\u"))?;
                            let v = u32::from_str_radix(hexs, 16).map_err(|_| self.err("bad \\u"))?;
                            out.push(char::from_u32(v).ok_or_else(|| self.err("bad \\u"))?);
                            self.pos += 4;
                        }
                        _ => return Err(self.err("unknown escape")),
                    }
                }
                b'$' => self.template(&mut out)?,
                b'\n' => return Err(self.err("newline in string")),
                _ => {
                    let ch = self.text[self.pos..].chars().next().ok_or("eof")?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn raw_string(&mut self) -> Result<Tok, String> {
        self.pos += 3;
        let mut out = String::new();
        loop {
            if self.pos >= self.s.len() {
                return Err(self.err("unterminated raw string"));
            }
            if self.text[self.pos..].starts_with("\"\"\"") {
                // Kotlin: extra quotes before the closing `"""` belong to the content.
                let mut end = self.pos;
                while self.s.get(end + 3) == Some(&b'"') {
                    end += 1;
                }
                out.push_str(&self.text[self.pos..end]);
                self.pos = end + 3;
                return Ok(Tok::Str(trim_indent(&out)));
            }
            if self.peek(0) == Some(b'$') {
                self.template(&mut out)?;
                continue;
            }
            let ch = self.text[self.pos..].chars().next().ok_or("eof")?;
            out.push(ch);
            self.pos += ch.len_utf8();
        }
    }

    fn char_lit(&mut self) -> Result<Tok, String> {
        self.pos += 1;
        let ch = if self.peek(0) == Some(b'\\') {
            let e = self.peek(1).ok_or_else(|| self.err("bad char"))?;
            self.pos += 2;
            match e {
                b'n' => '\n',
                b't' => '\t',
                b'\'' | b'\\' | b'"' | b'$' => e as char,
                _ => return Err(self.err("unknown char escape")),
            }
        } else {
            let ch = self.text[self.pos..].chars().next().ok_or("eof")?;
            self.pos += ch.len_utf8();
            ch
        };
        if self.peek(0) != Some(b'\'') {
            return Err(self.err("unterminated char literal"));
        }
        self.pos += 1;
        Ok(Tok::Char(ch))
    }
}

/// Kotlin `String.trimIndent()`: drop the first and last line when blank, remove the common minimal indentation of
/// the non-blank lines, blank lines become empty.
pub fn trim_indent(s: &str) -> String {
    let mut lines: Vec<&str> = s.split('\n').collect();
    if lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| if l.trim().is_empty() { "" } else { l.get(indent..).unwrap_or("") })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, PartialEq)]
enum Arg {
    Str(String),
    Char(char),
    Bool(bool),
    List(Vec<Arg>),
    Enum(String),
}

fn parse_value(lx: &mut Lexer<'_>) -> Result<Arg, String> {
    match lx.next()? {
        Some(Tok::Str(s)) => Ok(Arg::Str(s)),
        Some(Tok::Char(c)) => Ok(Arg::Char(c)),
        Some(Tok::Ident(i)) if i == "true" || i == "false" => Ok(Arg::Bool(i == "true")),
        Some(Tok::Ident(i)) => {
            // `OptionEffectTag.NO_OP` → "NO_OP"
            let mut last = i;
            loop {
                let save = lx.pos;
                match lx.next()? {
                    Some(Tok::Punct('.')) => match lx.next()? {
                        Some(Tok::Ident(n)) => last = n,
                        _ => return Err(lx.err("expected identifier after '.'")),
                    },
                    _ => {
                        lx.pos = save;
                        return Ok(Arg::Enum(last));
                    }
                }
            }
        }
        Some(Tok::Punct('[')) => {
            let mut items = Vec::new();
            loop {
                let save = lx.pos;
                if let Some(Tok::Punct(']')) = lx.next()? {
                    return Ok(Arg::List(items));
                }
                lx.pos = save;
                items.push(parse_value(lx)?);
                match lx.next()? {
                    Some(Tok::Punct(',')) => {}
                    Some(Tok::Punct(']')) => return Ok(Arg::List(items)),
                    other => return Err(lx.err(&format!("expected ',' or ']' in array, got {other:?}"))),
                }
            }
        }
        other => Err(lx.err(&format!("unexpected value {other:?}"))),
    }
}

fn arg_str(a: &Arg) -> Result<String, String> {
    match a {
        Arg::Str(s) => Ok(s.clone()),
        other => Err(format!("expected a string, got {other:?}")),
    }
}

fn arg_list(a: &Arg) -> Result<Vec<String>, String> {
    match a {
        Arg::List(items) => items
            .iter()
            .map(|i| match i {
                Arg::Str(s) | Arg::Enum(s) => Ok(s.clone()),
                other => Err(format!("unexpected list item {other:?}")),
            })
            .collect(),
        other => Err(format!("expected a list, got {other:?}")),
    }
}

/// Extracts every `@Option(...)` with the type of the `Flag.<Type>(...)` initialiser that follows it.
pub fn extract(text: &str) -> Result<Vec<RawFlag>, String> {
    let mut out = Vec::new();
    let mut search = 0;
    while let Some(rel) = text.get(search..).and_then(|t| t.find("@Option(")) {
        let start = search + rel + "@Option(".len();
        let mut lx = Lexer::new(text, start);
        let mut f = RawFlag::default();
        loop {
            let key = match lx.next()? {
                Some(Tok::Punct(')')) => break,
                Some(Tok::Ident(k)) => k,
                other => return Err(lx.err(&format!("expected an argument name, got {other:?}"))),
            };
            if lx.next()? != Some(Tok::Punct('=')) {
                return Err(lx.err("expected '='"));
            }
            let v = parse_value(&mut lx)?;
            let ctx = |e: String| lx.err(&format!("{key}: {e}"));
            match key.as_str() {
                "name" => f.name = arg_str(&v).map_err(ctx)?,
                "oldName" => f.old_name = arg_str(&v).map_err(ctx)?,
                "help" => f.help = arg_str(&v).map_err(ctx)?,
                "valueHelp" => f.value_help = arg_str(&v).map_err(ctx)?,
                "defaultValue" => f.default = arg_str(&v).map_err(ctx)?,
                "abbrev" => match v {
                    Arg::Char(c) => f.abbrev = Some(c),
                    other => return Err(lx.err(&format!("abbrev: unexpected {other:?}"))),
                },
                "allowMultiple" => match v {
                    Arg::Bool(b) => f.allow_multiple = b,
                    other => return Err(lx.err(&format!("allowMultiple: unexpected {other:?}"))),
                },
                "effectTags" => f.effect_tags = arg_list(&v).map_err(ctx)?,
                "metadataTags" => f.metadata_tags = arg_list(&v).map_err(ctx)?,
                "commands" => f.commands = arg_list(&v).map_err(ctx)?,
                "expandsTo" => f.expands_to = arg_list(&v).map_err(ctx)?,
                other => return Err(lx.err(&format!("unknown @Option argument {other}"))),
            }
            match lx.next()? {
                Some(Tok::Punct(',')) => {}
                Some(Tok::Punct(')')) => break,
                other => return Err(lx.err(&format!("expected ',' or ')', got {other:?}"))),
            }
        }
        let after = lx.pos;
        let ty_rel = text.get(after..).and_then(|t| t.find("Flag.")).ok_or_else(|| lx.err("no Flag.<Type> after"))?;
        let ty_start = after + ty_rel + "Flag.".len();
        let ty: String = text[ty_start..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        f.ty = match ty.as_str() {
            "Boolean" => "Bool",
            "TriState" => "TriState",
            "Integer" => "Int",
            "Double" => "Double",
            "Path" => "Path",
            "Duration" => "Duration",
            "Str" => "Str",
            "Label" => "Label",
            "OneOf" => "OneOf",
            "Unknown" => "Unknown",
            other => return Err(lx.err(&format!("unknown flag type Flag.{other}"))),
        }
        .to_string();
        if f.name.is_empty() {
            return Err(lx.err("@Option without name"));
        }
        out.push(f);
        search = ty_start;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
internal object KnownFlags {
  @Option(
    name = "action_cache",
    defaultValue = "false",
    effectTags = [OptionEffectTag.BAZEL_MONITORING],
    help = "Dump action cache content.",
    valueHelp = "a boolean",
    commands = ["dump"],
  )
  @JvmField
  val actionCache = Flag.Boolean("actionCache")

  @Option(
    name = "compilation_mode",
    abbrev = 'c',
    oldName = "old_mode",
    help = """
      Specify the mode the binary will be built in.
        Indented ${'$'}HOME line.
    """,
    valueHelp = "fastbuild, dbg or opt",
    metadataTags = [OptionMetadataTag.HIDDEN, OptionMetadataTag.DEPRECATED],
    allowMultiple = true,
    expandsTo = ["--a", "--b=c"],
    commands = [
      "build", "test",
    ],
  )
  @JvmField
  val compilationMode = Flag.OneOf("compilationMode")
}
"#;

    #[test]
    fn extracts_options() {
        let flags = extract(SAMPLE).unwrap();
        assert_eq!(flags.len(), 2);
        assert_eq!(flags[0].name, "action_cache");
        assert_eq!(flags[0].ty, "Bool");
        assert_eq!(flags[0].default, "false");
        assert_eq!(flags[0].effect_tags, vec!["BAZEL_MONITORING"]);
        assert_eq!(flags[0].commands, vec!["dump"]);
        let c = &flags[1];
        assert_eq!(c.abbrev, Some('c'));
        assert_eq!(c.old_name, "old_mode");
        assert_eq!(c.help, "Specify the mode the binary will be built in.\n  Indented $HOME line.");
        assert_eq!(c.metadata_tags, vec!["HIDDEN", "DEPRECATED"]);
        assert!(c.allow_multiple);
        assert_eq!(c.expands_to, vec!["--a", "--b=c"]);
        assert_eq!(c.commands, vec!["build", "test"]);
        assert_eq!(c.ty, "OneOf");
        assert_eq!(one_of_values(&c.value_help), vec!["fastbuild", "dbg", "opt"]);
    }

    #[test]
    fn escapes_and_templates() {
        let flags = extract(r#"@Option(name = "x", help = "a \"q\" \\ ${'$'}y \$z") val x = Flag.Str("x")"#).unwrap();
        assert_eq!(flags[0].help, "a \"q\" \\ $y $z");
    }

    #[test]
    fn trim_indent_matches_kotlin() {
        assert_eq!(trim_indent("\n    a\n      b\n\n    c\n  "), "a\n  b\n\nc");
        assert_eq!(trim_indent("single"), "single");
    }

    #[test]
    fn generates_from_ref_checkout_and_matches_committed_output() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf();
        let src = root.join("_ref/hirschgarten").join(KNOWN_FLAGS);
        let Ok(bytes) = fs::read(&src) else {
            eprintln!("skipping: no hirschgarten checkout at {}", src.display());
            return;
        };
        let flags = extract(std::str::from_utf8(&bytes).unwrap()).unwrap();
        assert!(flags.len() >= 1000, "only {} flags", flags.len());
        let committed = fs::read_to_string(root.join(OUTPUT)).unwrap();
        let commit = committed.split("\"commit\":\"").nth(1).and_then(|s| s.split('"').next()).unwrap().to_string();
        assert_eq!(render(&flags, &commit, &hex(&sha256(&bytes)), bytes.len()), committed);
    }
}
