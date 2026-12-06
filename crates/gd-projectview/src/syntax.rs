//! Lexer and parser: ports of hirschgarten `ProjectViewLexerBase.kt` and `ProjectViewParser.kt`
//! (`intellij.bazel.projectview/src/org/jetbrains/bazel/languages/projectview/{lexer,parser}`), on top of the
//! `PsiBuilder` port in `gd_bazelrc::psi`.

use gd_bazelrc::psi::{Builder, Child, LeafName, Node, NodeKind, Token};
use gd_core::{Diag, Severity, TextRange};

use crate::{PvFile, Section};

/// `ProjectViewTokenType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Tk {
    Newline,
    Whitespace,
    Indent,
    Colon,
    Comment,
    Identifier,
    SectionKeyword,
    ImportKeyword,
    TryImportKeyword,
}

impl Tk {
    fn is_trivia(self) -> bool {
        matches!(self, Tk::Whitespace | Tk::Comment)
    }

    fn debug_name(self) -> &'static str {
        match self {
            Tk::Newline => "newline",
            Tk::Whitespace => "whitespace",
            Tk::Indent => "indent",
            Tk::Colon => "colon",
            Tk::Comment => "comment",
            Tk::Identifier => "identifier",
            Tk::SectionKeyword => "section_keyword",
            Tk::ImportKeyword => "import_keyword",
            Tk::TryImportKeyword => "try_import_keyword",
        }
    }
}

/// `ProjectViewElementTypes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Nk {
    File,
    Section,
    SectionName,
    SectionItem,
    Import,
    TryImport,
    ImportItem,
}

fn to32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// `ProjectViewLexerBase.tokenize`. A leading byte-order mark is a whitespace token (hirschgarten strips it when it
/// reads the file) and does not stop the first identifier from being at the start of a line.
pub(crate) fn tokenize(text: &str) -> Vec<Token<Tk>> {
    let b = text.as_bytes();
    let mut out: Vec<Token<Tk>> = Vec::new();
    let push = |out: &mut Vec<Token<Tk>>, kind: Tk, s: usize, e: usize| {
        out.push(Token { kind, range: TextRange::new(to32(s), to32(e)) });
    };
    let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
    if bom > 0 {
        push(&mut out, Tk::Whitespace, 0, bom);
    }
    let is_hws = |c: u8| c == b' ' || c == b'\t' || c == b'\r';
    let mut pos = bom;
    let mut ident_start: Option<usize> = None;
    let mut after_non_ws = false;

    let ident_kind = |start: usize, end: usize| -> Tk {
        match text.get(start..end) {
            Some("import") => Tk::ImportKeyword,
            Some("try_import") => Tk::TryImportKeyword,
            _ => {
                let at_line_start = start == bom || b.get(start.wrapping_sub(1)) == Some(&b'\n');
                if at_line_start && b.get(end) == Some(&b':') { Tk::SectionKeyword } else { Tk::Identifier }
            }
        }
    };
    let flush = |out: &mut Vec<Token<Tk>>, ident_start: &mut Option<usize>, end: usize| {
        if let Some(s) = ident_start.take() {
            out.push(Token { kind: ident_kind(s, end), range: TextRange::new(to32(s), to32(end)) });
        }
    };

    while pos < b.len() {
        let c = b.get(pos).copied().unwrap_or(0);
        pos += 1;
        if c == b'\n' {
            flush(&mut out, &mut ident_start, pos - 1);
            push(&mut out, Tk::Newline, pos - 1, pos);
            after_non_ws = false;
        } else if is_hws(c) {
            flush(&mut out, &mut ident_start, pos - 1);
            // Whitespace followed by a comment or a newline (or after content) is plain whitespace, else indent.
            let old = pos - 1;
            let mut kind = Tk::Whitespace;
            while let Some(&n) = b.get(pos) {
                if is_hws(n) {
                    pos += 1;
                    continue;
                }
                if !(after_non_ws || n == b'#' || n == b'\n') {
                    kind = Tk::Indent;
                }
                break;
            }
            push(&mut out, kind, old, pos);
        } else if c == b':' {
            flush(&mut out, &mut ident_start, pos - 1);
            push(&mut out, Tk::Colon, pos - 1, pos);
        } else if c == b'#' && !after_non_ws {
            flush(&mut out, &mut ident_start, pos - 1);
            let start = pos - 1;
            while b.get(pos).is_some_and(|&n| n != b'\n') {
                pos += 1;
            }
            push(&mut out, Tk::Comment, start, pos);
        } else {
            after_non_ws = true;
            if ident_start.is_none() {
                ident_start = Some(pos - 1);
            }
        }
    }
    flush(&mut out, &mut ident_start, pos);
    out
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

const BLOCK_HEADERS: [Tk; 4] = [Tk::Identifier, Tk::ImportKeyword, Tk::TryImportKeyword, Tk::SectionKeyword];

impl Parser<'_, '_> {
    fn matches(&mut self, k: Tk) -> bool {
        if self.b.token_type() == Some(k) {
            self.b.advance();
            true
        } else {
            false
        }
    }

    fn parse_file(&mut self) {
        while !self.b.eof() {
            if self.matches(Tk::Newline) {
                continue;
            }
            self.parse_block();
        }
    }

    fn parse_block(&mut self) {
        let m = self.b.mark();
        match self.b.token_type() {
            Some(Tk::SectionKeyword) => {
                let name = self.b.mark();
                self.b.advance();
                self.b.done(name, Nk::SectionName);
                if !self.matches(Tk::Colon) {
                    self.b.error("ProjectView:colon expected");
                }
                if !self.matches(Tk::Newline) {
                    self.parse_item(Nk::SectionItem);
                }
                self.parse_list_items();
                self.b.done(m, Nk::Section);
                return;
            }
            Some(k @ (Tk::ImportKeyword | Tk::TryImportKeyword)) => {
                self.b.advance();
                self.parse_item(Nk::ImportItem);
                self.b.advance();
                self.b.done(m, if k == Tk::ImportKeyword { Nk::Import } else { Nk::TryImport });
                return;
            }
            _ => {}
        }
        if self.matches(Tk::Indent) {
            self.skip_block_and_error(m, "Indented lines must be items of a list section.");
        } else if self.matches(Tk::Colon) {
            self.skip_block_and_error(m, "A line cannot begin with a colon.");
        } else {
            let t = self.b.token().map(|t| t.range).unwrap_or_default();
            let word = self.text.get(t.start as usize..t.end as usize).unwrap_or("").to_string();
            self.skip_block_and_error(m, &format!("Unrecognized keyword: {word}"));
        }
    }

    fn parse_list_items(&mut self) {
        while !self.b.eof() {
            if self.matches(Tk::Newline) {
                continue;
            }
            if !self.matches(Tk::Indent) {
                return;
            }
            self.parse_item(Nk::SectionItem);
        }
    }

    fn parse_item(&mut self, kind: Nk) {
        let m = self.b.mark();
        while !self.b.eof() {
            if self.b.token_type() == Some(Tk::Newline) {
                break;
            }
            self.b.advance();
        }
        self.b.done(m, kind);
    }

    fn skip_block_and_error(&mut self, m: gd_bazelrc::psi::Marker, msg: &str) {
        while !self.b.eof() {
            if self.b.look_ahead(0) == Some(Tk::Newline)
                && self.b.look_ahead(1).is_some_and(|k| BLOCK_HEADERS.contains(&k))
            {
                self.b.advance();
                break;
            }
            self.b.advance();
        }
        self.b.error_marker(m, msg);
    }
}

pub(crate) fn parse_tree(text: &str) -> Parsed {
    let tokens = tokenize(text);
    let tree = {
        let mut p = Parser { b: Builder::new(&tokens, &trivia), text };
        p.parse_file();
        p.b.build(Nk::File, to32(text.len()))
    };
    Parsed { tokens, tree }
}

pub(crate) fn slice(text: &str, r: TextRange) -> &str {
    text.get(r.start as usize..r.end as usize).unwrap_or("")
}

/// A top-level block of the file with its parts.
pub(crate) enum Block<'p> {
    Section { node: &'p Node<Nk>, name: Option<&'p Node<Nk>>, items: Vec<&'p Node<Nk>> },
    Import { node: &'p Node<Nk>, optional: bool, keyword: TextRange, item: Option<&'p Node<Nk>> },
    Error,
}

impl Parsed {
    pub fn blocks(&self) -> Vec<Block<'_>> {
        self.tree
            .nodes()
            .filter_map(|n| match &n.kind {
                NodeKind::Node(Nk::Section) => Some(Block::Section {
                    node: n,
                    name: n.nodes().find(|c| c.kind == NodeKind::Node(Nk::SectionName)),
                    items: n
                        .nodes()
                        .filter(|c| c.kind == NodeKind::Node(Nk::SectionItem) && !c.children.is_empty())
                        .collect(),
                }),
                NodeKind::Node(k @ (Nk::Import | Nk::TryImport)) => {
                    let keyword = n
                        .children
                        .iter()
                        .find_map(|c| match c {
                            Child::Token(i) => self.tokens.get(*i).map(|t| t.range),
                            Child::Node(_) => None,
                        })
                        .unwrap_or(n.range);
                    Some(Block::Import {
                        node: n,
                        optional: *k == Nk::TryImport,
                        keyword,
                        item: n.nodes().find(|c| c.kind == NodeKind::Node(Nk::ImportItem) && !c.children.is_empty()),
                    })
                }
                NodeKind::Error(_) => Some(Block::Error),
                _ => None,
            })
            .collect()
    }

    /// Index of the token starting at `offset`.
    pub fn token_at_start(&self, offset: u32) -> Option<usize> {
        self.tokens.binary_search_by_key(&offset, |t| t.range.start).ok()
    }
}

fn collect_errors(n: &Node<Nk>, out: &mut Vec<Diag>) {
    if let NodeKind::Error(msg) = &n.kind {
        out.push(Diag::new(n.range, Severity::Error, "syntax", msg.clone()));
    }
    for c in n.nodes() {
        collect_errors(c, out);
    }
}

pub(crate) fn to_file(text: &str, p: &Parsed) -> PvFile {
    let mut f = PvFile::default();
    for b in p.blocks() {
        match b {
            Block::Section { node, name, items } => {
                let name_range = name.map_or(TextRange::new(node.range.start, node.range.start), |n| n.range);
                f.sections.push(Section {
                    name: slice(text, name_range).to_string(),
                    name_range,
                    items: items.iter().map(|i| (slice(text, i.range).trim().to_string(), i.range)).collect(),
                    range: node.range,
                });
            }
            Block::Import { optional, keyword, item, .. } => {
                let (path, range) = match item {
                    Some(i) => (slice(text, i.range).trim().to_string(), i.range),
                    None => (String::new(), keyword),
                };
                f.imports.push((optional, path, range));
            }
            Block::Error => {}
        }
    }
    collect_errors(&p.tree, &mut f.errors);
    f
}

/// hirschgarten `DebugUtil.psiToString` of the project-view PSI (`testData/projectview/parser/sections/*.txt`).
pub fn debug_tree(text: &str) -> String {
    let p = parse_tree(text);
    gd_bazelrc::psi::dump(
        &p.tree,
        text,
        &p.tokens,
        &|n: &Nk| {
            match n {
                Nk::File => "FILE",
                Nk::Section => "ProjectViewPsiSection(section)",
                Nk::SectionName => "ProjectViewPsiSectionName(section_name)",
                Nk::SectionItem => "ProjectViewPsiSectionItem(section_item)",
                Nk::Import => "ProjectViewPsiImport(import)",
                Nk::TryImport => "ProjectViewPsiTryImport(try_import)",
                Nk::ImportItem => "ProjectViewPsiImportItem(import_item)",
            }
            .to_string()
        },
        &|k: Tk| match k {
            Tk::Whitespace => LeafName::Whitespace,
            Tk::Comment => LeafName::Comment("ProjectView:comment".to_string()),
            k => LeafName::Element(format!("ProjectView:{}", k.debug_name())),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<&'static str> {
        tokenize(text).iter().map(|t| t.kind.debug_name()).collect()
    }

    /// hirschgarten `ProjectViewLexerTest`.
    #[test]
    fn hirschgarten_lexer_cases() {
        assert_eq!(
            kinds("import /pathA\ntry_import /pathB"),
            ["import_keyword", "whitespace", "identifier", "newline", "try_import_keyword", "whitespace", "identifier"]
        );
        assert_eq!(
            kinds("# comment here\ntargets:\n  //java/com/google/work:target"),
            [
                "comment",
                "newline",
                "section_keyword",
                "colon",
                "newline",
                "indent",
                "identifier",
                "colon",
                "identifier"
            ]
        );
        assert_eq!(
            kinds("    # this comment is preceded and followed by whitespace           "),
            ["whitespace", "comment"]
        );
        assert_eq!(
            kinds(
                "directories:\n  src/kotlin/app\n  src/kotlin/utils\n\ntargets:\n  //src/kotlin/app/...:all\n  //src/kotlin/utils/...:all"
            ),
            [
                "section_keyword",
                "colon",
                "newline",
                "indent",
                "identifier",
                "newline",
                "indent",
                "identifier",
                "newline",
                "newline",
                "section_keyword",
                "colon",
                "newline",
                "indent",
                "identifier",
                "colon",
                "identifier",
                "newline",
                "indent",
                "identifier",
                "colon",
                "identifier"
            ]
        );
        // Section keywords of the `ProjectViewLexerTest` scalar/list templates.
        assert_eq!(kinds("shard_sync: value"), ["section_keyword", "colon", "whitespace", "identifier"]);
        assert_eq!(kinds("targets:\n  value"), ["section_keyword", "colon", "newline", "indent", "identifier"]);
    }

    #[test]
    fn hash_after_content_is_not_a_comment() {
        assert_eq!(
            kinds("  //a:b # x"),
            ["indent", "identifier", "colon", "identifier", "whitespace", "identifier", "whitespace", "identifier"]
        );
        assert_eq!(kinds("\u{feff}targets: x")[..3], ["whitespace", "section_keyword", "colon"]);
    }
}
