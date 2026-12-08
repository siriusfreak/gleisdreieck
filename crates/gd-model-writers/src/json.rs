//! A small order-preserving JSON value (the workspace's `serde_json` has no `preserve_order`, and a merged user file
//! must keep its key order) with a JSONC reader (comments, trailing commas: what pyright accepts) and a byte-stable
//! pretty printer (2-space indent, one value per line, trailing newline).

/// Maximum nesting depth accepted by [`parse_jsonc`] (deeper input is an error, never a stack overflow).
const MAX_DEPTH: usize = 256;

/// An ordered JSON value. Numbers keep their source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(Object),
}

/// An object with keys in insertion order (a later duplicate key replaces the value in place, as JSON parsers do).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Object(Vec<(String, Json)>);

impl Object {
    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// The keys in order.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(k, _)| k.as_str())
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Sets `key`, keeping its position when it exists.
    pub(crate) fn set(&mut self, key: &str, value: Json) {
        match self.get_mut(key) {
            Some(v) => *v = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    /// Appends the `items` missing from the string array `key` (created when absent).
    pub(crate) fn merge_strings(&mut self, key: &str, items: &[String]) -> Result<(), String> {
        let Some(v) = self.get_mut(key) else {
            let mut uniq: Vec<String> = Vec::new();
            for i in items {
                if !uniq.contains(i) {
                    uniq.push(i.clone());
                }
            }
            self.set(key, Json::strings(&uniq));
            return Ok(());
        };
        let Json::Array(arr) = v else { return Err(format!("`{key}` is not an array")) };
        if arr.iter().any(|e| !matches!(e, Json::String(_))) {
            return Err(format!("`{key}` is not an array of strings"));
        }
        for i in items {
            if !arr.iter().any(|e| matches!(e, Json::String(s) if s == i)) {
                arr.push(Json::String(i.clone()));
            }
        }
        Ok(())
    }
}

impl Json {
    pub(crate) fn strings<S: AsRef<str>>(items: &[S]) -> Json {
        Json::Array(items.iter().map(|s| Json::String(s.as_ref().to_string())).collect())
    }

    /// Pretty text with a trailing newline.
    pub(crate) fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0);
        out.push('\n');
        out
    }

    fn write(&self, out: &mut String, indent: usize) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(n) => out.push_str(n),
            Json::String(s) => write_string(out, s),
            Json::Array(items) if items.is_empty() => out.push_str("[]"),
            Json::Array(items) => {
                out.push_str("[\n");
                for (i, v) in items.iter().enumerate() {
                    push_indent(out, indent + 1);
                    v.write(out, indent + 1);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                push_indent(out, indent);
                out.push(']');
            }
            Json::Object(o) if o.0.is_empty() => out.push_str("{}"),
            Json::Object(o) => {
                out.push_str("{\n");
                for (i, (k, v)) in o.0.iter().enumerate() {
                    push_indent(out, indent + 1);
                    write_string(out, k);
                    out.push_str(": ");
                    v.write(out, indent + 1);
                    out.push_str(if i + 1 < o.0.len() { ",\n" } else { "\n" });
                }
                push_indent(out, indent);
                out.push('}');
            }
        }
    }
}

fn push_indent(out: &mut String, n: usize) {
    for _ in 0..n {
        out.push_str("  ");
    }
}

fn write_string(out: &mut String, s: &str) {
    match serde_json::to_string(s) {
        Ok(q) => out.push_str(&q),
        Err(_) => out.push_str("\"\""), // serialising a &str cannot fail
    }
}

/// Parses JSON with JSONC extensions (`//` and `/* */` comments, trailing commas in arrays and objects).
pub(crate) fn parse_jsonc(text: &str) -> Result<Json, String> {
    let mut p = Parser { chars: text.chars().collect(), pos: 0 };
    p.skip_ws()?;
    let v = p.value(0)?;
    p.skip_ws()?;
    if p.pos < p.chars.len() {
        return Err(format!("unexpected text at character {}", p.pos));
    }
    Ok(v)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at character {}", self.pos))
    }

    fn skip_ws(&mut self) -> Result<(), String> {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() || c == '\u{feff}' => self.pos += 1,
                Some('/') => match self.chars.get(self.pos + 1) {
                    Some('/') => {
                        while self.peek().is_some_and(|c| c != '\n') {
                            self.pos += 1;
                        }
                    }
                    Some('*') => {
                        self.pos += 2;
                        loop {
                            match self.bump() {
                                Some('*') if self.peek() == Some('/') => {
                                    self.pos += 1;
                                    break;
                                }
                                Some(_) => {}
                                None => return self.err("unterminated comment"),
                            }
                        }
                    }
                    _ => return self.err("unexpected `/`"),
                },
                _ => return Ok(()),
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return self.err("nesting too deep");
        }
        match self.peek() {
            Some('{') => self.object(depth),
            Some('[') => self.array(depth),
            Some('"') => Ok(Json::String(self.string()?)),
            Some('t') => self.word("true", Json::Bool(true)),
            Some('f') => self.word("false", Json::Bool(false)),
            Some('n') => self.word("null", Json::Null),
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(),
            Some(_) => self.err("unexpected character"),
            None => self.err("unexpected end of input"),
        }
    }

    fn word(&mut self, w: &str, v: Json) -> Result<Json, String> {
        for expected in w.chars() {
            if self.bump() != Some(expected) {
                return self.err("invalid literal");
            }
        }
        Ok(v)
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')) {
            self.pos += 1;
        }
        let raw: String = self.chars.get(start..self.pos).unwrap_or_default().iter().collect();
        match serde_json::from_str::<serde_json::Number>(&raw) {
            Ok(_) => Ok(Json::Number(raw)),
            Err(_) => self.err("invalid number"),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.pos += 1; // opening quote
        loop {
            match self.bump() {
                Some('"') => break,
                Some('\\') => {
                    if self.bump().is_none() {
                        return self.err("unterminated string");
                    }
                }
                Some(c) if (c as u32) < 0x20 => return self.err("control character in string"),
                Some(_) => {}
                None => return self.err("unterminated string"),
            }
        }
        let raw: String = self.chars.get(start..self.pos).unwrap_or_default().iter().collect();
        serde_json::from_str::<String>(&raw).map_err(|e| format!("invalid string at character {start}: {e}"))
    }

    fn array(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws()?;
            if self.peek() == Some(']') {
                self.pos += 1;
                return Ok(Json::Array(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_ws()?;
            match self.bump() {
                Some(',') => {}
                Some(']') => return Ok(Json::Array(items)),
                _ => return self.err("expected `,` or `]`"),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1;
        let mut obj = Object::default();
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some('}') => {
                    self.pos += 1;
                    return Ok(Json::Object(obj));
                }
                Some('"') => {}
                _ => return self.err("expected a key"),
            }
            let key = self.string()?;
            self.skip_ws()?;
            if self.bump() != Some(':') {
                return self.err("expected `:`");
            }
            self.skip_ws()?;
            let v = self.value(depth + 1)?;
            obj.set(&key, v);
            self.skip_ws()?;
            match self.bump() {
                Some(',') => {}
                Some('}') => return Ok(Json::Object(obj)),
                _ => return self.err("expected `,` or `}`"),
            }
        }
    }
}
