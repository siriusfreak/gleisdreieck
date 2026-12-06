//! The Bazel flag database (hirschgarten `KnownFlags.kt`, extracted by `xtask gen-flags` into `data/flags.json`).
//!
//! Lookup keys follow hirschgarten `knownFlagNames` (`BazelFlag.kt`): `--<name>` and `--<old_name>`, plus
//! `--no<name>` / `--no<old_name>` for boolean and tri-state flags. As an addition to hirschgarten, a single-letter
//! abbreviation (`-c`, `-k`, …) is found too. The JSON is parsed once, on first use.

use std::collections::HashMap;
use std::sync::OnceLock;

/// The type of a flag's value (hirschgarten `Flag` subclasses).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FlagType {
    Bool,
    TriState,
    Int,
    Double,
    Path,
    Duration,
    Str,
    Label,
    /// The accepted values (parsed from `value_help`, `"a, b or c"`).
    OneOf(Vec<String>),
    Unknown,
}

/// One Bazel option (hirschgarten `@Option`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flag {
    /// Without dashes (`"compilation_mode"`).
    pub name: String,
    pub old_name: Option<String>,
    pub abbrev: Option<char>,
    /// Plain text (hirschgarten applies `trimIndent`; lines are kept).
    pub help: String,
    pub value_help: Option<String>,
    pub default: Option<String>,
    pub ty: FlagType,
    /// Commands the option applies to (`"build"`, `"startup"`, …).
    pub commands: Vec<String>,
    /// `OptionEffectTag` names (`"NO_OP"`, `"LOADING_AND_ANALYSIS"`, …).
    pub effect_tags: Vec<String>,
    /// `OptionMetadataTag` names (`"HIDDEN"`, `"DEPRECATED"`, `"EXPERIMENTAL"`, …).
    pub metadata_tags: Vec<String>,
    pub allow_multiple: bool,
}

/// A lookup result: the flag and how it was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagRef<'a> {
    pub flag: &'a Flag,
    /// Written as `--no<name>`.
    pub negated: bool,
    /// Written with the old name.
    pub via_old_name: bool,
}

impl Flag {
    /// Boolean and tri-state flags have a `--no` form.
    pub fn is_negatable(&self) -> bool {
        matches!(self.ty, FlagType::Bool | FlagType::TriState)
    }

    pub fn has_effect(&self, tag: &str) -> bool {
        self.effect_tags.iter().any(|t| t == tag)
    }

    pub fn has_metadata(&self, tag: &str) -> bool {
        self.metadata_tags.iter().any(|t| t == tag)
    }

    /// `NO_OP` effect tag.
    pub fn is_no_op(&self) -> bool {
        self.has_effect("NO_OP")
    }

    /// `HIDDEN` metadata tag (undocumented).
    pub fn is_hidden(&self) -> bool {
        self.has_metadata("HIDDEN")
    }

    /// `DEPRECATED` metadata tag.
    pub fn is_deprecated(&self) -> bool {
        self.has_metadata("DEPRECATED")
    }

    /// Whether the flag applies to `command`; `common` and `always` apply to every flag.
    pub fn applies_to(&self, command: &str) -> bool {
        command == "common" || command == "always" || self.commands.iter().any(|c| c == command)
    }

    /// The commands' names: `--x` and (negatable) `--nox`, then the old name's forms: `(key, negated, via_old)`.
    pub fn keys(&self) -> Vec<(String, bool, bool)> {
        let mut out = Vec::new();
        let names = std::iter::once((self.name.as_str(), false))
            .chain(self.old_name.as_deref().filter(|o| !o.is_empty()).map(|o| (o, true)));
        for (n, old) in names {
            out.push((format!("--{n}"), false, old));
            if self.is_negatable() {
                out.push((format!("--no{n}"), true, old));
            }
        }
        out
    }

    /// hirschgarten `Flag.title()`: `[no]name` for booleans, else the name.
    pub fn title(&self) -> String {
        if self.ty == FlagType::Bool { format!("[no]{}", self.name) } else { self.name.clone() }
    }
}

#[derive(serde::Deserialize)]
struct RawFile {
    flags: Vec<RawFlag>,
}

#[derive(serde::Deserialize)]
struct RawFlag {
    name: String,
    #[serde(default)]
    old_name: Option<String>,
    #[serde(default)]
    abbrev: Option<String>,
    #[serde(default)]
    help: String,
    #[serde(default)]
    value_help: Option<String>,
    #[serde(default)]
    default: Option<String>,
    #[serde(rename = "type")]
    ty: String,
    #[serde(default)]
    one_of: Vec<String>,
    #[serde(default)]
    commands: Vec<String>,
    #[serde(default)]
    effect_tags: Vec<String>,
    #[serde(default)]
    metadata_tags: Vec<String>,
    #[serde(default)]
    allow_multiple: bool,
    #[serde(default)]
    expands_to: Vec<String>,
}

struct Db {
    flags: Vec<Flag>,
    expands_to: Vec<Vec<String>>,
    by_key: HashMap<String, (usize, bool, bool)>,
    by_abbrev: HashMap<char, usize>,
    by_name: HashMap<String, usize>,
}

/// The generated database (see `xtask gen-flags`).
pub const FLAGS_JSON: &str = include_str!("../data/flags.json");

fn db() -> &'static Db {
    static DB: OnceLock<Db> = OnceLock::new();
    DB.get_or_init(|| build(FLAGS_JSON))
}

fn build(json: &str) -> Db {
    let raw: RawFile = serde_json::from_str(json).unwrap_or(RawFile { flags: Vec::new() });
    let mut db = Db {
        flags: Vec::with_capacity(raw.flags.len()),
        expands_to: Vec::with_capacity(raw.flags.len()),
        by_key: HashMap::new(),
        by_abbrev: HashMap::new(),
        by_name: HashMap::new(),
    };
    for r in raw.flags {
        let ty = match r.ty.as_str() {
            "Bool" => FlagType::Bool,
            "TriState" => FlagType::TriState,
            "Int" => FlagType::Int,
            "Double" => FlagType::Double,
            "Path" => FlagType::Path,
            "Duration" => FlagType::Duration,
            "Str" => FlagType::Str,
            "Label" => FlagType::Label,
            "OneOf" => FlagType::OneOf(r.one_of),
            _ => FlagType::Unknown,
        };
        let flag = Flag {
            name: r.name,
            old_name: r.old_name.filter(|o| !o.is_empty()),
            abbrev: r.abbrev.and_then(|a| a.chars().next()),
            help: r.help,
            value_help: r.value_help.filter(|v| !v.is_empty()),
            default: r.default,
            ty,
            commands: r.commands,
            effect_tags: r.effect_tags,
            metadata_tags: r.metadata_tags,
            allow_multiple: r.allow_multiple,
        };
        let idx = db.flags.len();
        for (key, negated, old) in flag.keys() {
            // hirschgarten builds the map with `toMap()`: a later flag with the same key wins.
            db.by_key.insert(key, (idx, negated, old));
        }
        if let Some(a) = flag.abbrev {
            db.by_abbrev.entry(a).or_insert(idx);
        }
        db.by_name.insert(flag.name.clone(), idx);
        db.flags.push(flag);
        db.expands_to.push(r.expands_to);
    }
    db
}

/// Every known flag, in name order.
pub fn all() -> &'static [Flag] {
    &db().flags
}

/// The flag named `name` (without dashes).
pub fn by_name(name: &str) -> Option<&'static Flag> {
    let db = db();
    db.by_name.get(name).and_then(|&i| db.flags.get(i))
}

/// `"--foo"`, `"--nofoo"`, `"--foo=bar"`, `"--old"`, `"-c"`: the flag and how it was written. Starlark flags
/// (`--//x:y`, `--@r//:z`) are never found.
pub fn lookup(text: &str) -> Option<FlagRef<'static>> {
    let db = db();
    let t = text.trim();
    let key = t.split_once('=').map_or(t, |(k, _)| k);
    if let Some(&(i, negated, via_old_name)) = db.by_key.get(key) {
        return db.flags.get(i).map(|flag| FlagRef { flag, negated, via_old_name });
    }
    let mut chars = key.chars();
    if chars.next() == Some('-')
        && let (Some(c), None) = (chars.next(), chars.next())
        && c != '-'
    {
        return db.by_abbrev.get(&c).and_then(|&i| db.flags.get(i)).map(|flag| FlagRef {
            flag,
            negated: false,
            via_old_name: false,
        });
    }
    None
}

/// Flags applicable to `cmd` (`common`/`always`: all flags).
pub fn for_command(cmd: &str) -> impl Iterator<Item = &'static Flag> {
    let cmd = cmd.to_string();
    all().iter().filter(move |f| f.applies_to(&cmd))
}

/// hirschgarten `isLabel`: `^(--|--(no)?[@/].*)$` — the bare `--` separator and Starlark build settings.
pub fn is_starlark_flag(text: &str) -> bool {
    text == "--"
        || text.starts_with("--@")
        || text.starts_with("--/")
        || text.starts_with("--no@")
        || text.starts_with("--no/")
}

/// The expansion of an expansion flag (`--config`-like aliases such as `--expunge_async`).
pub fn expands_to(flag: &Flag) -> &'static [String] {
    let db = db();
    db.by_name.get(&flag.name).and_then(|&i| db.expands_to.get(i)).map_or(&[], Vec::as_slice)
}

/// Marks `--flags` in help text as code (hirschgarten `Flag.help()`): a whitespace-preceded `--x` or `'--x'` followed
/// by whitespace, `.` or the end.
fn help_markdown(help: &str) -> String {
    let mut out = String::with_capacity(help.len() + 16);
    let b = help.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let prev_ws = i > 0 && b.get(i - 1).is_some_and(u8::is_ascii_whitespace);
        let quoted = b.get(i) == Some(&b'\'');
        let dash_at = if quoted { i + 1 } else { i };
        if prev_ws && b.get(dash_at) == Some(&b'-') && b.get(dash_at + 1) == Some(&b'-') {
            let mut j = dash_at + 2;
            while j < b.len() && !b.get(j).is_some_and(u8::is_ascii_whitespace) && (!quoted || b.get(j) != Some(&b'\''))
            {
                j += 1;
            }
            if quoted && b.get(j) == Some(&b'\'') {
                j += 1;
            }
            // Trailing '.' is not part of the flag.
            let mut end = j;
            while end > dash_at + 2 && b.get(end - 1) == Some(&b'.') {
                end -= 1;
            }
            if end > dash_at + 2
                && let Some(tok) = help.get(i..end)
            {
                out.push('`');
                out.push_str(tok);
                out.push('`');
                i = end;
                continue;
            }
        }
        let ch = help.get(i..).and_then(|s| s.chars().next()).unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    out
}

/// hirschgarten `flagToDocumentationMarkdownText` with the title (`**[no]name**`) as heading.
pub fn doc_markdown(flag: &Flag) -> String {
    let mut parts: Vec<String> = vec![format!("**{}**", flag.title())];
    if let Some(v) = &flag.value_help {
        parts.push(format!("**type**: `{v}`"));
    }
    if let Some(d) = flag.default.as_deref().filter(|d| !d.is_empty()) {
        parts.push(format!("**default**: `{}`", d.replace('\n', "")));
    }
    if let Some(o) = &flag.old_name {
        parts.push(format!("**old name**: `{o}`"));
    }
    if flag.allow_multiple {
        parts.push("**can be used multiples times**".to_string());
    }
    if !flag.help.is_empty() {
        parts.push(help_markdown(&flag.help));
    }
    let exp = expands_to(flag);
    if !exp.is_empty() {
        parts.push(format!("**Expands to**:\n```commandline\n{}\n```", exp.join(" ")));
    }
    if !flag.effect_tags.is_empty() {
        let tags: Vec<String> = flag.effect_tags.iter().map(|t| format!("_{}_", t.to_lowercase())).collect();
        parts.push(format!("**Effects**: {}", tags.join(", ")));
    }
    if !flag.metadata_tags.is_empty() {
        let tags: Vec<String> = flag.metadata_tags.iter().map(|t| format!("_{}_", t.to_lowercase())).collect();
        parts.push(format!("**Metadata tags**: {}", tags.join(", ")));
    }
    if !flag.commands.is_empty() {
        parts.push(format!("**Commands**: `{}`", flag.commands.join(", ")));
    }
    parts.join("\n\n")
}

/// One-line summary of the help (first sentence, at most 120 characters) for completion details.
pub fn short_help(flag: &Flag) -> String {
    let one_line: String = flag.help.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = match one_line.find(". ") {
        Some(i) => one_line.get(..=i).unwrap_or(&one_line).to_string(),
        None => one_line,
    };
    if first.chars().count() > 120 {
        let mut s: String = first.chars().take(117).collect();
        s.push_str("...");
        s
    } else {
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_is_complete() {
        assert!(all().len() >= 1000, "{}", all().len());
        assert!(all().iter().all(|f| !f.name.is_empty()));
        assert!(all().iter().any(|f| matches!(&f.ty, FlagType::OneOf(v) if v.len() >= 2)));
    }

    #[test]
    fn lookup_forms() {
        let r = lookup("--keep_going").unwrap();
        assert_eq!(r.flag.name, "keep_going");
        assert!(!r.negated && !r.via_old_name);
        let r = lookup("--nokeep_going").unwrap();
        assert!(r.negated);
        let r = lookup("--compilation_mode=opt").unwrap();
        assert_eq!(r.flag.name, "compilation_mode");
        let r = lookup("-c").unwrap();
        assert_eq!(r.flag.name, "compilation_mode");
        let r = lookup("--experimental_allow_unresolved_symlinks").unwrap();
        assert_eq!(r.flag.name, "allow_unresolved_symlinks");
        assert!(r.via_old_name && !r.negated);
        let r = lookup("--noexperimental_allow_unresolved_symlinks").unwrap();
        assert!(r.via_old_name && r.negated);
        assert!(lookup("--nocompilation_mode").is_none(), "only booleans have --no");
        assert!(lookup("--definitely_not_a_flag").is_none());
        assert!(lookup("--").is_none());
        assert!(lookup("-").is_none());
    }

    #[test]
    fn starlark_flags() {
        for s in ["--", "--//a:b", "--@r//:x=1", "--no//a:b", "--no@r//:x"] {
            assert!(is_starlark_flag(s), "{s}");
        }
        for s in ["--foo", "-c", "--nofoo", "---"] {
            assert!(!is_starlark_flag(s), "{s}");
        }
    }

    #[test]
    fn commands_filter() {
        let build: Vec<_> = for_command("build").collect();
        assert!(build.iter().any(|f| f.name == "keep_going"));
        assert!(!build.iter().any(|f| f.commands == ["startup"]));
        assert_eq!(for_command("common").count(), all().len());
        assert!(for_command("startup").all(|f| f.commands.iter().any(|c| c == "startup")));
    }

    #[test]
    fn docs_render() {
        let f = by_name("keep_going").unwrap();
        let md = doc_markdown(f);
        assert!(md.starts_with("**[no]keep_going**"), "{md}");
        assert!(md.contains("**Commands**: `"), "{md}");
        assert_eq!(help_markdown("use --foo. or '--bar' now"), "use `--foo`. or `'--bar'` now");
        assert!(short_help(f).len() <= 120);
    }
}
