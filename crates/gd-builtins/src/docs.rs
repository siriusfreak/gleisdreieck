//! Documentation rendering: the HTML of the signature files → Markdown for hover / completion docs (OpenIDEA's
//! `hover-provider` takes Markdown ≤ 64 KiB; the largest doc in the data is ≈ 9 KB).
//!
//! HG renders `<pre>name(p1, p2 = default)</pre><hr/>{doc HTML}` (`BazelGlobalFunctionDocumentationTarget`) and the
//! parameter's doc HTML (`BazelGlobalFunctionArgumentDocumentationTarget`); we render the same content as Markdown.

use super::{Function, Param};

/// Signatures longer than this are rendered one parameter per line in hovers.
const WRAP_SIGNATURE_AT: usize = 80;

/// Converts the HTML subset used by Bazel's API docs to CommonMark. Links `"/x"` → `"https://bazel.build/x"`.
///
/// Handles `p div br hr h1-h6 ul ol li dl dt dd pre code tt var em i strong b a table/tr/th/td blockquote sup sub`
/// and entities; unknown tags (e.g. `<name>` used as a placeholder in the source text) are kept as literal text.
/// Total: never panics, output length is linear in the input.
pub fn html_to_markdown(html: &str) -> String {
    let mut c = Converter::default();
    c.run(html);
    c.finish()
}

/// ```` "```starlark\n<signature>\n```\n\n<doc>" ```` (long signatures one parameter per line).
pub fn function_hover(f: &Function) -> String {
    let mut s = String::from("```starlark\n");
    s.push_str(&wrapped_signature(f));
    s.push_str("\n```");
    if let Some(doc) = f.doc_html.as_deref().map(html_to_markdown).filter(|d| !d.is_empty()) {
        s.push_str("\n\n");
        s.push_str(&doc);
    }
    s
}

/// ```` "```starlark\n<param label>\n```\n\n<doc>" ```` plus a note on aliases.
pub fn param_hover(f: &Function, p: &Param) -> String {
    let mut s = String::from("```starlark\n");
    s.push_str(&p.label());
    s.push_str("\n```\n\n");
    s.push_str(&format!("Parameter of `{}`", f.name));
    if p.required {
        s.push_str(" (required)");
    }
    s.push('.');
    if !p.aliases.is_empty() {
        let aliases: Vec<String> = p.aliases.iter().map(|a| format!("`{a}`")).collect();
        s.push_str(&format!(" Alias: {}.", aliases.join(", ")));
    }
    if let Some(doc) = p.doc_html.as_deref().map(html_to_markdown).filter(|d| !d.is_empty()) {
        s.push_str("\n\n");
        s.push_str(&doc);
    }
    s
}

/// The first block (paragraph) of the Markdown of `html`; used for signature help and completion docs.
pub fn summary(html: &str) -> String {
    let md = html_to_markdown(html);
    match md.split_once("\n\n") {
        Some((first, _)) => first.to_string(),
        None => md,
    }
}

fn wrapped_signature(f: &Function) -> String {
    let line = f.signature_line();
    if line.chars().count() <= WRAP_SIGNATURE_AT || f.params.is_empty() {
        return line;
    }
    let mut s = format!("{}(\n", f.name);
    for p in &f.params {
        s.push_str("    ");
        s.push_str(&p.label());
        s.push_str(",\n");
    }
    s.push(')');
    s
}

// ---------------------------------------------------------------------------------------------------------------------
// HTML → Markdown converter

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Bullet,
    Ordered,
}

#[derive(Debug, Default)]
struct Converter {
    /// Finished blocks.
    out: String,
    /// The current paragraph (inline Markdown).
    para: String,
    /// Prefix for the first line of the current paragraph (list marker), consumed on flush.
    marker: Option<String>,
    /// Open lists: kind and next number.
    lists: Vec<(ListKind, u32)>,
    /// Inline code nesting (`<code>`, `<tt>`) and its buffered text.
    code_depth: u32,
    code_buf: String,
    /// Open links: href, and the paragraph length at the link start.
    links: Vec<(Option<String>, usize)>,
    /// Inside `<pre>`: raw text buffer.
    pre: Option<String>,
    /// Table under construction: rows of cells; current cell buffer flag.
    table: Option<Vec<Vec<String>>>,
    in_cell: bool,
    /// Heading level of the open heading.
    heading: Option<usize>,
    /// The last emitted block was a list item's first block.
    last_was_item: bool,
}

impl Converter {
    fn run(&mut self, html: &str) {
        let mut rest = html;
        while !rest.is_empty() {
            match rest.find('<') {
                None => {
                    self.text(rest);
                    break;
                }
                Some(i) => {
                    let (before, after) = rest.split_at(i);
                    self.text(before);
                    rest = self.tag(after);
                }
            }
        }
    }

    /// Handles the markup at the start of `s` (which starts with `<`); returns the remainder.
    fn tag<'a>(&mut self, s: &'a str) -> &'a str {
        let body = s.get(1..).unwrap_or("");
        if let Some(comment) = body.strip_prefix("!--") {
            return comment.find("-->").and_then(|e| comment.get(e + 3..)).unwrap_or("");
        }
        let closing = body.starts_with('/');
        let name_start = if closing { body.get(1..).unwrap_or("") } else { body };
        let name_len = name_start.bytes().take_while(|b| b.is_ascii_alphanumeric()).count();
        let name = name_start.get(..name_len).unwrap_or("").to_ascii_lowercase();
        let end = body.find('>');
        let (Some(end), true) = (end, is_known_tag(&name)) else {
            // Not markup we understand (e.g. `a < b` or a `<name>` placeholder): literal text.
            self.text_literal("<");
            return body;
        };
        let attrs = name_start.get(name_len..end.saturating_sub(usize::from(closing))).unwrap_or("");
        let rest = body.get(end + 1..).unwrap_or("");
        if let Some(pre) = &mut self.pre {
            if name == "pre" && closing {
                let text = std::mem::take(pre);
                self.pre = None;
                self.emit_pre(&text);
            } else if name == "br" {
                pre.push('\n');
            }
            return rest;
        }
        if closing {
            self.close(&name);
        } else {
            self.open(&name, attrs);
            if attrs.trim_end().ends_with('/') {
                // Self-closing form such as `<a/>`: nothing to close for void tags; close others.
                if !matches!(name.as_str(), "br" | "hr" | "img") {
                    self.close(&name);
                }
            }
        }
        rest
    }

    fn open(&mut self, name: &str, attrs: &str) {
        match name {
            "p" | "div" | "blockquote" | "dl" => self.flush(),
            "br" => {
                if self.code_depth > 0 {
                    self.code_buf.push(' ');
                } else if self.in_cell {
                    self.para.push(' ');
                } else if !self.para.trim().is_empty() {
                    trim_end_spaces(&mut self.para);
                    self.para.push_str("  \n");
                }
            }
            "hr" => {
                self.flush();
                self.push_block("---");
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.heading = name.get(1..).and_then(|n| n.parse().ok());
            }
            "ul" | "ol" => {
                self.flush();
                self.lists.push((if name == "ol" { ListKind::Ordered } else { ListKind::Bullet }, 1));
            }
            "li" => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some((ListKind::Ordered, n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => "- ".to_string(),
                };
                self.marker = Some(marker);
            }
            "dt" | "dd" => self.flush(),
            "pre" => {
                self.flush();
                self.pre = Some(String::new());
            }
            "code" | "tt" => {
                if self.code_depth == 0 {
                    self.code_buf.clear();
                }
                self.code_depth += 1;
            }
            "em" | "i" | "var" => self.inline_mark("*"),
            "strong" | "b" => self.inline_mark("**"),
            "sup" => self.inline_mark("^"),
            "a" => {
                let href = attr(attrs, "href");
                self.links.push((href, self.para.len()));
            }
            "table" => {
                self.flush();
                self.table = Some(Vec::new());
            }
            "tr" => {
                if let Some(t) = &mut self.table {
                    t.push(Vec::new());
                }
            }
            "td" | "th" => {
                self.para.clear();
                self.in_cell = self.table.is_some();
            }
            _ => {}
        }
    }

    fn close(&mut self, name: &str) {
        match name {
            "p" | "div" | "blockquote" | "dl" | "dt" | "dd" | "li" => self.flush(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.flush(),
            "ul" | "ol" => {
                self.flush();
                self.lists.pop();
                // The next block (even another list) starts after a blank line.
                self.last_was_item = false;
            }
            "code" | "tt" => {
                if self.code_depth == 0 {
                    return;
                }
                self.code_depth -= 1;
                if self.code_depth == 0 {
                    let code = std::mem::take(&mut self.code_buf);
                    self.push_code_span(&code);
                }
            }
            "em" | "i" | "var" => self.inline_mark("*"),
            "strong" | "b" => self.inline_mark("**"),
            "sup" => {}
            "a" => {
                if let Some((href, start)) = self.links.pop() {
                    let text = self.para.get(start..).unwrap_or("").trim().to_string();
                    if let Some(url) = href.and_then(|h| absolute_url(&h))
                        && !text.is_empty()
                    {
                        self.para.truncate(start);
                        self.para.push_str(&format!("[{text}]({url})"));
                    }
                }
            }
            "td" | "th" => {
                if self.in_cell {
                    let cell = std::mem::take(&mut self.para).trim().replace('|', "\\|").replace('\n', " ");
                    if let Some(row) = self.table.as_mut().and_then(|t| t.last_mut()) {
                        row.push(cell);
                    }
                    self.in_cell = false;
                }
            }
            "table" => {
                if let Some(rows) = self.table.take() {
                    self.emit_table(rows);
                }
            }
            _ => {}
        }
    }

    fn inline_mark(&mut self, mark: &str) {
        if self.code_depth > 0 {
            return;
        }
        self.para.push_str(mark);
    }

    fn push_code_span(&mut self, code: &str) {
        let code = collapse_ws(code);
        let code = code.trim();
        if code.is_empty() {
            return;
        }
        let fence = if code.contains('`') { "``" } else { "`" };
        let pad = if code.starts_with('`') || code.ends_with('`') { " " } else { "" };
        self.para.push_str(&format!("{fence}{pad}{code}{pad}{fence}"));
    }

    fn text(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let decoded = decode_entities(raw);
        if let Some(pre) = &mut self.pre {
            pre.push_str(&decoded);
            return;
        }
        if self.code_depth > 0 {
            self.code_buf.push_str(&decoded);
            return;
        }
        if self.table.is_some() && !self.in_cell {
            return; // whitespace between table tags
        }
        let collapsed = collapse_ws(&decoded);
        let at_line_start = self.para.is_empty() || self.para.ends_with('\n');
        let piece = if at_line_start { collapsed.trim_start() } else { &collapsed };
        let piece = if self.para.ends_with(' ') { piece.trim_start() } else { piece };
        self.para.push_str(&escape_md(piece));
    }

    fn text_literal(&mut self, s: &str) {
        if let Some(pre) = &mut self.pre {
            pre.push_str(s);
        } else if self.code_depth > 0 {
            self.code_buf.push_str(s);
        } else {
            self.para.push_str(&escape_md(s));
        }
    }

    /// Indentation of continuation lines inside the open lists.
    fn indent(&self) -> String {
        self.lists.iter().map(|(k, _)| if *k == ListKind::Ordered { "   " } else { "  " }).collect()
    }

    /// Indentation of a list item's marker line (the enclosing lists, not the innermost).
    fn marker_indent(&self) -> String {
        let n = self.lists.len().saturating_sub(1);
        self.lists.iter().take(n).map(|(k, _)| if *k == ListKind::Ordered { "   " } else { "  " }).collect()
    }

    fn flush(&mut self) {
        if self.code_depth > 0 {
            let code = std::mem::take(&mut self.code_buf);
            self.code_depth = 0;
            self.push_code_span(&code);
        }
        let text = std::mem::take(&mut self.para);
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let mut block = String::new();
        if let Some(level) = self.heading.take() {
            block.push_str(&"#".repeat(level.clamp(1, 6)));
            block.push(' ');
            block.push_str(text);
            self.push_block(&block);
            return;
        }
        let text = escape_block_start(text);
        let (first_prefix, cont_prefix) = match self.marker.take() {
            Some(m) => (format!("{}{}", self.marker_indent(), m), self.indent()),
            None => (self.indent(), self.indent()),
        };
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                block.push('\n');
                block.push_str(&cont_prefix);
            } else {
                block.push_str(&first_prefix);
            }
            block.push_str(line);
        }
        let is_item = first_prefix != cont_prefix;
        self.push_block_raw(&block, is_item);
    }

    fn push_block(&mut self, block: &str) {
        self.push_block_raw(block, false);
    }

    /// Appends a block. Consecutive list items are separated by a single newline (tight list), every other block by a
    /// blank line.
    fn push_block_raw(&mut self, block: &str, list_item: bool) {
        if !self.out.is_empty() {
            self.out.push_str(if list_item && self.last_was_item { "\n" } else { "\n\n" });
        }
        self.out.push_str(block);
        self.last_was_item = list_item;
    }

    fn emit_pre(&mut self, text: &str) {
        let text = text.trim_matches('\n');
        let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
        // Dedent by the common leading whitespace.
        let common =
            lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
        let mut longest_backticks = 0;
        for l in &lines {
            let mut run = 0;
            for ch in l.chars() {
                run = if ch == '`' { run + 1 } else { 0 };
                longest_backticks = longest_backticks.max(run);
            }
        }
        let fence = "`".repeat(longest_backticks.max(2) + 1);
        let indent = self.indent();
        let mut block = format!("{indent}{fence}");
        for l in &lines {
            block.push('\n');
            if !l.trim().is_empty() {
                block.push_str(&indent);
            }
            block.push_str(l.get(common.min(l.len())..).unwrap_or(l.trim_start()));
        }
        block.push('\n');
        block.push_str(&indent);
        block.push_str(&fence);
        self.push_block(&block);
    }

    fn emit_table(&mut self, rows: Vec<Vec<String>>) {
        let rows: Vec<Vec<String>> = rows.into_iter().filter(|r| !r.is_empty()).collect();
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let line = |r: &[String]| {
            let mut s = String::from("|");
            for i in 0..cols {
                s.push(' ');
                s.push_str(r.get(i).map(String::as_str).unwrap_or(""));
                s.push_str(" |");
            }
            s
        };
        let mut block = String::new();
        for (i, r) in rows.iter().enumerate() {
            if i > 0 {
                block.push('\n');
            }
            block.push_str(&line(r));
            if i == 0 {
                block.push('\n');
                block.push('|');
                block.push_str(&" --- |".repeat(cols));
            }
        }
        self.push_block(&block);
    }

    fn finish(mut self) -> String {
        if let Some(pre) = self.pre.take() {
            self.emit_pre(&pre);
        }
        if let Some(rows) = self.table.take() {
            self.emit_table(rows);
        }
        self.flush();
        self.out
    }
}

fn is_known_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "span"
            | "br"
            | "hr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "pre"
            | "code"
            | "tt"
            | "var"
            | "em"
            | "i"
            | "strong"
            | "b"
            | "a"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "th"
            | "td"
            | "blockquote"
            | "sup"
            | "sub"
            | "img"
            | "small"
            | "u"
            | "colgroup"
            | "col"
            | "caption"
    )
}

/// Value of attribute `name` (`name="v"`, `name='v'`, `name=v`), entity-decoded.
fn attr(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower.get(from..).and_then(|s| s.find(name)).map(|i| i + from) {
        from = i + name.len();
        let before_ok = i == 0 || lower.as_bytes().get(i - 1).is_some_and(|b| b.is_ascii_whitespace());
        let after = attrs.get(i + name.len()..).unwrap_or("").trim_start();
        let (true, Some(value)) = (before_ok, after.strip_prefix('=')) else { continue };
        let value = value.trim_start();
        let v = if let Some(q) = value.strip_prefix('"') {
            q.split('"').next().unwrap_or("")
        } else if let Some(q) = value.strip_prefix('\'') {
            q.split('\'').next().unwrap_or("")
        } else {
            value.split(|c: char| c.is_ascii_whitespace() || c == '>').next().unwrap_or("")
        };
        return Some(decode_entities(v));
    }
    None
}

/// Absolute URL for a doc link: `/x` → `https://bazel.build/x`; absolute URLs as is; fragment-only or other relative
/// links have no target outside the generated docs (`None`: the link text is kept without a link).
fn absolute_url(href: &str) -> Option<String> {
    let href = href.trim();
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("mailto:") {
        Some(href.replace(' ', "%20").replace(')', "%29"))
    } else if href.starts_with("//") {
        Some(format!("https:{href}"))
    } else if href.starts_with('/') {
        Some(format!("https://bazel.build{}", href.replace(' ', "%20").replace(')', "%29")))
    } else {
        None
    }
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() && ch != '\u{a0}' {
            if !ws {
                out.push(' ');
            }
            ws = true;
        } else {
            out.push(ch);
            ws = false;
        }
    }
    out
}

fn trim_end_spaces(s: &mut String) {
    let n = s.trim_end_matches(' ').len();
    s.truncate(n);
}

/// Escapes Markdown punctuation that would otherwise change the rendering of plain text. `_` is escaped only at a word
/// boundary (CommonMark never opens or closes `_` emphasis inside a word), so `foo_bar` stays readable while
/// `__init__.py` does not turn into bold `init`.
fn escape_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev: Option<char> = None;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        let escape = match ch {
            '\\' | '`' | '*' | '[' | ']' | '<' => true,
            '_' => {
                let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
                !word(prev) || !word(chars.peek().copied())
            }
            _ => false,
        };
        if escape {
            out.push('\\');
        }
        out.push(ch);
        prev = Some(ch);
    }
    out
}

/// A paragraph starting with a block marker (`#`, `>`, `-`, `+`, `1.`) is escaped so it stays a paragraph.
fn escape_block_start(text: &str) -> String {
    let starts_marker = text.starts_with('#')
        || text.starts_with('>')
        || text.starts_with("- ")
        || text.starts_with("+ ")
        || text.starts_with("= ")
        || {
            let digits = text.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && matches!(text.as_bytes().get(digits), Some(b'.' | b')'))
        };
    if !starts_marker {
        return text.to_string();
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let (num, rest) = text.split_at(digits);
        format!("{num}\\{rest}")
    } else {
        format!("\\{text}")
    }
}

/// Decodes HTML character references (named subset used by the docs, decimal and hex numeric).
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        let (before, after) = rest.split_at(i);
        out.push_str(before);
        let body = after.get(1..).unwrap_or("");
        let end = body.find(';').filter(|&e| e <= 10);
        let decoded = end.and_then(|e| body.get(..e)).and_then(|name| {
            if let Some(num) = name.strip_prefix('#') {
                let code = match num.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => num.parse::<u32>().ok(),
                };
                code.and_then(char::from_u32).map(String::from)
            } else {
                named_entity(name).map(String::from)
            }
        });
        match (decoded, end) {
            (Some(d), Some(e)) => {
                out.push_str(&d);
                rest = body.get(e + 1..).unwrap_or("");
            }
            _ => {
                out.push('&');
                rest = body;
            }
        }
    }
    out.push_str(rest);
    out
}

fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "lt" => "<",
        "gt" => ">",
        "amp" => "&",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "ndash" => "\u{2013}",
        "mdash" => "\u{2014}",
        "hellip" => "\u{2026}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "ldquo" => "\u{201c}",
        "rdquo" => "\u{201d}",
        "laquo" => "\u{ab}",
        "raquo" => "\u{bb}",
        "copy" => "\u{a9}",
        "reg" => "\u{ae}",
        "trade" => "\u{2122}",
        "times" => "\u{d7}",
        "rarr" => "\u{2192}",
        "larr" => "\u{2190}",
        "le" => "\u{2264}",
        "ge" => "\u{2265}",
        "middot" => "\u{b7}",
        "bull" => "\u{2022}",
        _ => return None,
    })
}
