//! Protobuf text format → JSON in the shape of the patched aspect's output (fallback of `parse_textproto`).
//!
//! Text format does not say which fields are repeated, so the schema of IA `sdk/proto/{ide_info,common}.proto`
//! @7a2dc9bd is encoded here as a set of repeated field names (none of them is a singular field in another message)
//! and the map fields. Enum fields accept numbers and value names. Total and panic-free: nesting is limited to
//! [`MAX_DEPTH`] messages, every error is a `String`.

use serde_json::{Map, Number, Value};

/// Maximum message nesting (the schema needs 5).
const MAX_DEPTH: usize = 64;

/// Every `repeated` field of the IA schema.
const REPEATED: &[&str] = &[
    // TargetIdeInfo, TargetKey
    "deps",
    "srcs",
    "tags",
    "features",
    "env_inherit",
    "aspect_ids",
    // CIdeInfo, CToolchainIdeInfo, CcDebugInfo
    "headers",
    "textual_headers",
    "copts",
    "conlyopts",
    "cxxopts",
    "args",
    "defines",
    "includes",
    "quote_includes",
    "system_includes",
    "direct_headers",
    "arguments",
    "outputs",
    "compile_actions",
    "link_actions",
    "cpp_option",
    "c_option",
    "built_in_include_directory",
    "all_files",
    // Python
    "imports",
    "generated_sources",
    // JVM
    "binary_jars",
    "interface_jars",
    "source_jars",
    "jvm_flags",
    "resources",
    "javac_opts",
    "jars",
    "generated_jars",
    "jdeps",
    "full_compile_jars",
    // Kotlin, Scala
    "plugin_jars",
    "kotlinc_plugin_options",
    "associated_targets",
    "kotlinc_opts",
    "stdlibs",
    "stdlib_jars",
    "kotlinc_plugin_infos",
    "exported_compiler_plugin_targets",
    "scalac_opts",
    "compiler_classpath",
    "scalatest_classpath_targets",
    // Protobuf, Go
    "source_mappings",
    "sources",
    "embed",
];

/// `map<string, string>` fields (text format: repeated `{ key: … value: … }` entries).
const MAPS: &[&str] = &["env", "c_environment", "cpp_environment"];

/// Enum fields and their value names.
const ENUMS: &[(&str, &[(&str, i64)])] = &[
    (
        "dependency_type",
        &[("COMPILE_TIME", 0), ("RUNTIME", 1), ("TOOLCHAIN", 2), ("EXPORTED_COMPILE_TIME", 3), ("TOOL", 4)],
    ),
    ("python_version", &[("UNKNOWN", 0), ("PY2", 1), ("PY3", 2)]),
    (
        "srcs_version",
        &[
            ("SRC_UNKNOWN", 0),
            ("SRC_PY2", 1),
            ("SRC_PY3", 2),
            ("SRC_PY2AND3", 3),
            ("SRC_PY2ONLY", 4),
            ("SRC_PY3ONLY", 5),
        ],
    ),
    ("compilation_mode", &[("FASTBUILD", 0), ("DBG", 1), ("OPT", 2)]),
    ("os", &[("OS_UNKNOWN", 0), ("LINUX", 1), ("MACOS", 2), ("WINDOWS", 3)]),
    ("arch", &[("ARCH_UNKNOWN", 0), ("AMD", 1), ("ARM", 2)]),
];

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(String),
    Str(String),
    Punct(char),
}

/// Parsed text-format value.
#[derive(Debug, Clone, PartialEq)]
enum TpValue {
    Ident(String),
    Num(String),
    Str(String),
    Msg(Vec<(String, TpValue)>),
    List(Vec<TpValue>),
}

struct Lexer<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn peek_byte(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn skip_trivia(&mut self) {
        while let Some(c) = self.peek_byte() {
            if c.is_ascii_whitespace() {
                self.pos += 1;
            } else if c == b'#' {
                while let Some(c) = self.peek_byte() {
                    self.pos += 1;
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn next_tok(&mut self) -> Result<Option<Tok>, String> {
        self.skip_trivia();
        let Some(c) = self.peek_byte() else { return Ok(None) };
        let start = self.pos;
        if c.is_ascii_alphabetic() || c == b'_' {
            while self.peek_byte().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.') {
                self.pos += 1;
            }
            return Ok(Some(Tok::Ident(self.text(start))));
        }
        if c.is_ascii_digit() || c == b'-' || c == b'+' || c == b'.' {
            self.pos += 1;
            while self
                .peek_byte()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'+' || c == b'-' || c == b'_')
            {
                self.pos += 1;
            }
            return Ok(Some(Tok::Num(self.text(start))));
        }
        if c == b'"' || c == b'\'' {
            // Adjacent string literals concatenate.
            let mut bytes = Vec::new();
            loop {
                self.string_literal(&mut bytes)?;
                self.skip_trivia();
                if !matches!(self.peek_byte(), Some(b'"' | b'\'')) {
                    break;
                }
            }
            return Ok(Some(Tok::Str(String::from_utf8_lossy(&bytes).into_owned())));
        }
        if matches!(c, b':' | b'{' | b'}' | b'<' | b'>' | b'[' | b']' | b',' | b';') {
            self.pos += 1;
            return Ok(Some(Tok::Punct(char::from(c))));
        }
        Err(format!("textproto: unexpected character at byte {start}"))
    }

    fn text(&self, start: usize) -> String {
        String::from_utf8_lossy(self.b.get(start..self.pos).unwrap_or_default()).into_owned()
    }

    /// One quoted literal (the opening quote is at `pos`), appended to `out` as bytes.
    fn string_literal(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        let start = self.pos;
        let Some(q) = self.peek_byte() else { return Err("textproto: missing string".to_string()) };
        self.pos += 1;
        loop {
            let Some(c) = self.peek_byte() else {
                return Err(format!("textproto: unterminated string at byte {start}"));
            };
            self.pos += 1;
            match c {
                b'\n' => return Err(format!("textproto: newline in string at byte {start}")),
                c if c == q => return Ok(()),
                b'\\' => self.escape(out)?,
                c => out.push(c),
            }
        }
    }

    fn escape(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        let Some(c) = self.peek_byte() else { return Err("textproto: dangling escape".to_string()) };
        self.pos += 1;
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'v' => out.push(0x0b),
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                for _ in 0..2 {
                    match self.peek_byte() {
                        Some(d @ b'0'..=b'7') => {
                            v = v * 8 + u32::from(d - b'0');
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                out.push(u8::try_from(v & 0xff).unwrap_or(b'?'));
            }
            b'x' | b'X' => {
                let v = self.hex_digits(2);
                if v.1 == 0 {
                    return Err("textproto: bad \\x escape".to_string());
                }
                out.push(u8::try_from(v.0 & 0xff).unwrap_or(b'?'));
            }
            b'u' | b'U' => {
                let n = if c == b'u' { 4 } else { 8 };
                let (v, digits) = self.hex_digits(n);
                if digits != n {
                    return Err("textproto: bad unicode escape".to_string());
                }
                let ch = char::from_u32(v).unwrap_or(char::REPLACEMENT_CHARACTER);
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
            other => out.push(other),
        }
        Ok(())
    }

    fn hex_digits(&mut self, max: usize) -> (u32, usize) {
        let mut v = 0u32;
        let mut n = 0usize;
        while n < max {
            let Some(d) = self.peek_byte().and_then(|c| char::from(c).to_digit(16)) else { break };
            v = v.wrapping_mul(16).wrapping_add(d);
            self.pos += 1;
            n += 1;
        }
        (v, n)
    }
}

struct Parser<'a> {
    lx: Lexer<'a>,
    la: Option<Tok>,
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> Result<Option<&Tok>, String> {
        if self.la.is_none() {
            self.la = self.lx.next_tok()?;
        }
        Ok(self.la.as_ref())
    }

    fn bump(&mut self) -> Result<Option<Tok>, String> {
        if self.la.is_none() {
            self.la = self.lx.next_tok()?;
        }
        Ok(self.la.take())
    }

    fn eat_punct(&mut self, c: char) -> Result<bool, String> {
        if self.peek()? == Some(&Tok::Punct(c)) {
            self.la = None;
            return Ok(true);
        }
        Ok(false)
    }

    /// Fields until `close` (or the end of input when `close` is `None`).
    fn message(&mut self, close: Option<char>, depth: usize) -> Result<Vec<(String, TpValue)>, String> {
        if depth > MAX_DEPTH {
            return Err("textproto: nested too deeply".to_string());
        }
        let mut fields = Vec::new();
        loop {
            match self.bump()? {
                None if close.is_none() => return Ok(fields),
                None => return Err("textproto: unexpected end of input".to_string()),
                Some(Tok::Punct(c)) if Some(c) == close => return Ok(fields),
                Some(Tok::Punct('[')) => {
                    // Extension or Any type URL: `[name] { … }`; the name is skipped.
                    while !matches!(self.bump()?, Some(Tok::Punct(']')) | None) {}
                    let v = self.field_value(depth)?;
                    fields.push((String::new(), v));
                }
                Some(Tok::Ident(name)) => {
                    let v = self.field_value(depth)?;
                    fields.push((name, v));
                }
                Some(t) => return Err(format!("textproto: expected a field name, found {t:?}")),
            }
            // Optional separator.
            if !self.eat_punct(',')? {
                self.eat_punct(';')?;
            }
        }
    }

    fn field_value(&mut self, depth: usize) -> Result<TpValue, String> {
        let colon = self.eat_punct(':')?;
        match self.peek()? {
            Some(Tok::Punct('{')) => {
                self.la = None;
                Ok(TpValue::Msg(self.message(Some('}'), depth + 1)?))
            }
            Some(Tok::Punct('<')) => {
                self.la = None;
                Ok(TpValue::Msg(self.message(Some('>'), depth + 1)?))
            }
            _ if !colon => Err("textproto: expected ':' or a message".to_string()),
            Some(Tok::Punct('[')) => {
                self.la = None;
                let mut items = Vec::new();
                if self.eat_punct(']')? {
                    return Ok(TpValue::List(items));
                }
                loop {
                    items.push(self.scalar_or_message(depth)?);
                    if self.eat_punct(']')? {
                        return Ok(TpValue::List(items));
                    }
                    if !self.eat_punct(',')? {
                        return Err("textproto: expected ',' or ']'".to_string());
                    }
                }
            }
            _ => self.scalar_or_message(depth),
        }
    }

    fn scalar_or_message(&mut self, depth: usize) -> Result<TpValue, String> {
        match self.bump()? {
            Some(Tok::Ident(s)) => Ok(TpValue::Ident(s)),
            Some(Tok::Num(s)) => Ok(TpValue::Num(s)),
            Some(Tok::Str(s)) => Ok(TpValue::Str(s)),
            Some(Tok::Punct('{')) => Ok(TpValue::Msg(self.message(Some('}'), depth + 1)?)),
            Some(Tok::Punct('<')) => Ok(TpValue::Msg(self.message(Some('>'), depth + 1)?)),
            Some(t) => Err(format!("textproto: expected a value, found {t:?}")),
            None => Err("textproto: unexpected end of input".to_string()),
        }
    }
}

/// Parses `text` and converts it to the JSON shape of the patched aspect.
pub(super) fn to_json(text: &str) -> Result<Value, String> {
    let mut p = Parser { lx: Lexer { b: text.as_bytes(), pos: 0 }, la: None };
    let fields = p.message(None, 0)?;
    Ok(Value::Object(message_to_json(fields)))
}

fn message_to_json(fields: Vec<(String, TpValue)>) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, v) in fields {
        if name.is_empty() {
            continue;
        }
        if MAPS.contains(&name.as_str()) {
            let entry = map_entry(v);
            let obj = out.entry(name).or_insert_with(|| Value::Object(Map::new()));
            if let (Value::Object(m), Some((k, val))) = (obj, entry) {
                m.insert(k, val);
            }
            continue;
        }
        let values: Vec<TpValue> = match v {
            TpValue::List(items) => items,
            other => vec![other],
        };
        if REPEATED.contains(&name.as_str()) {
            let slot = out.entry(name.clone()).or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(a) = slot {
                a.extend(values.into_iter().map(|x| scalar_to_json(&name, x)));
            }
        } else if let Some(last) = values.into_iter().last() {
            // Singular field: the last occurrence wins (protobuf text-format semantics for scalars).
            let j = scalar_to_json(&name, last);
            out.insert(name, j);
        }
    }
    out
}

fn map_entry(v: TpValue) -> Option<(String, Value)> {
    let TpValue::Msg(fields) = v else { return None };
    let mut key = None;
    let mut value = Value::String(String::new());
    for (n, x) in fields {
        match (n.as_str(), x) {
            ("key", TpValue::Str(s) | TpValue::Ident(s) | TpValue::Num(s)) => key = Some(s),
            ("value", TpValue::Str(s)) => value = Value::String(s),
            ("value", other) => value = scalar_to_json("value", other),
            _ => {}
        }
    }
    key.map(|k| (k, value))
}

fn scalar_to_json(field: &str, v: TpValue) -> Value {
    match v {
        TpValue::Str(s) => Value::String(s),
        TpValue::Msg(fields) => Value::Object(message_to_json(fields)),
        TpValue::List(items) => Value::Array(items.into_iter().map(|x| scalar_to_json(field, x)).collect()),
        TpValue::Num(s) => number(&s).map_or(Value::String(s), Value::Number),
        TpValue::Ident(s) => match s.as_str() {
            "true" | "True" | "t" => Value::Bool(true),
            "false" | "False" | "f" => Value::Bool(false),
            _ => enum_value(field, &s).map_or(Value::String(s), |n| Value::Number(n.into())),
        },
    }
}

fn enum_value(field: &str, name: &str) -> Option<i64> {
    let (_, values) = ENUMS.iter().find(|(f, _)| *f == field)?;
    values.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

fn number(s: &str) -> Option<Number> {
    let t = s.strip_prefix('+').unwrap_or(s);
    if let Ok(i) = t.parse::<i64>() {
        return Some(i.into());
    }
    if let Ok(u) = t.parse::<u64>() {
        return Some(u.into());
    }
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t),
    };
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
        && let Ok(v) = i64::from_str_radix(hex, 16)
    {
        return Some(if neg { (-v).into() } else { v.into() });
    }
    let f = t.trim_end_matches(['f', 'F']).parse::<f64>().ok()?;
    Number::from_f64(f)
}
