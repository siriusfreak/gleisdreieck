//! Conversions between the SDK-free logic crates and the SDK (docs/DESIGN.md §0.4, §3.1; 13a-1).
//!
//! Logic crates speak UTF-8 byte offsets ([`TextRange`]); the host speaks 0-based lines with **UTF-16** columns
//! ([`Position`]/[`Range`]). Every conversion here is total: offsets past the end clamp to the text, positions on a
//! missing line clamp to the end of the text, and a column inside a surrogate pair rounds down (gd-core
//! [`LineIndex`]). The syntax provider is the exception: it takes UTF-8 offsets directly.

use gd_core::{CompletionCandidate, Diag, Edit, Fix, HoverContent, LineIndex, Pos16, SignatureInfo, TextRange};
use gd_starlark_sema::SemKind;
use gd_starlark_syntax::folding::{Fold as GdFold, FoldKind as GdFoldKind};
use gd_starlark_syntax::highlight::{HlKind, HlToken};
use gd_starlark_syntax::outline::OutlineItem;
use openidea_plugin::hover::Hover;
use openidea_plugin::language_features::{Parameter, ParameterLabel, Signature, SignatureHelp};
use openidea_plugin::providers::{CodeAction, CompletionItem, CompletionKind};
use openidea_plugin::semantic_tokens::{SemanticToken, TokenKind, TokenModifier};
use openidea_plugin::syntax::{self, Highlight, SymbolKind};
use openidea_plugin::{Diagnostic, Position, Range, Severity, TextEdit};

/// A text together with its line index: the unit every range conversion needs.
#[derive(Clone, Copy)]
pub struct Text<'a> {
    /// The document text.
    pub text: &'a str,
    /// Its line index.
    pub li: &'a LineIndex,
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl<'a> Text<'a> {
    /// Pairs a text with its line index.
    pub fn new(text: &'a str, li: &'a LineIndex) -> Self {
        Self { text, li }
    }

    /// UTF-8 offset of an SDK position (clamped into the text; a missing line maps to the end of the text).
    pub fn offset(&self, at: Position) -> u32 {
        self.li
            .from_pos16(self.text, Pos16 { line: at.line, character: at.character })
            .unwrap_or_else(|| to_u32(self.text.len()))
    }

    /// SDK position of a UTF-8 offset (clamped to the text and to a char boundary).
    pub fn position(&self, offset: u32) -> Position {
        let p = self.li.to_pos16(self.text, offset);
        Position { line: p.line, character: p.character }
    }

    /// SDK range of a byte range.
    pub fn range(&self, r: TextRange) -> Range {
        let (s, e) = if r.start <= r.end { (r.start, r.end) } else { (r.end, r.start) };
        Range { start: self.position(s), end: self.position(e) }
    }

    /// Byte range of an SDK range (ordered).
    pub fn text_range(&self, r: Range) -> TextRange {
        let s = self.offset(r.start);
        let e = self.offset(r.end);
        if s <= e { TextRange::new(s, e) } else { TextRange::new(e, s) }
    }

    /// An SDK edit.
    pub fn edit(&self, e: &Edit) -> TextEdit {
        TextEdit { range: self.range(e.range), text: e.text.clone() }
    }

    /// Splits a range into one range per line (semantic tokens must not span lines, §4.7.8). Empty pieces are
    /// dropped; line terminators are not part of any piece.
    pub fn line_pieces(&self, r: TextRange) -> Vec<TextRange> {
        let len = to_u32(self.text.len());
        let (start, end) = (r.start.min(len), r.end.min(len));
        if start >= end {
            return Vec::new();
        }
        let first = self.li.line_of(start);
        let last = self.li.line_of(end);
        let mut out = Vec::new();
        for line in first..=last {
            let ls = self.li.line_start(line).unwrap_or(0).max(start);
            let next = self.li.line_start(line.saturating_add(1)).unwrap_or(len);
            // The content of the line ends before "\n" / "\r\n".
            let mut le = next;
            let bytes = self.text.as_bytes();
            while le > ls && matches!(bytes.get(le as usize - 1), Some(b'\n' | b'\r')) {
                le -= 1;
            }
            let pe = le.min(end);
            if pe > ls {
                out.push(TextRange::new(ls, pe));
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------------------- severity

/// SDK severity of a gd-core severity.
pub fn severity(s: gd_core::Severity) -> Severity {
    match s {
        gd_core::Severity::Error => Severity::Error,
        gd_core::Severity::Warning => Severity::Warning,
        gd_core::Severity::Info => Severity::Info,
        gd_core::Severity::Hint => Severity::Hint,
    }
}

/// An SDK diagnostic (code = the inspection id, §4.7.4).
pub fn diagnostic(t: &Text<'_>, d: &Diag) -> Diagnostic {
    let mut out = Diagnostic::new(t.range(d.range), severity(d.severity), d.message.clone());
    if !d.code.is_empty() {
        out.code = Some(d.code.clone());
    }
    out.unnecessary = d.unnecessary;
    out.deprecated = d.deprecated;
    out
}

/// A quick fix as an SDK code action on the document `path` (kind `quickfix`; code actions must carry edits, §4.7.5).
pub fn code_action(t: &Text<'_>, path: &str, fix: &Fix) -> CodeAction {
    CodeAction {
        title: fix.title.clone(),
        kind: Some("quickfix".to_string()),
        preferred: fix.preferred,
        edits: vec![(path.to_string(), fix.edits.iter().map(|e| t.edit(e)).collect())],
        data: None,
    }
}

// -------------------------------------------------------------------------------------------------------- completion

/// SDK completion kind.
pub fn completion_kind(k: gd_core::CompletionKind) -> CompletionKind {
    match k {
        gd_core::CompletionKind::Function => CompletionKind::Function,
        gd_core::CompletionKind::Keyword => CompletionKind::Keyword,
        gd_core::CompletionKind::Variable => CompletionKind::Variable,
        gd_core::CompletionKind::Field => CompletionKind::Field,
        gd_core::CompletionKind::Module => CompletionKind::Module,
        gd_core::CompletionKind::File => CompletionKind::File,
        gd_core::CompletionKind::Folder => CompletionKind::Folder,
        gd_core::CompletionKind::Value => CompletionKind::Value,
        gd_core::CompletionKind::Property => CompletionKind::Property,
        gd_core::CompletionKind::Snippet => CompletionKind::Snippet,
        gd_core::CompletionKind::Text => CompletionKind::Text,
    }
}

/// An SDK completion item.
pub fn completion_item(t: &Text<'_>, c: &CompletionCandidate) -> CompletionItem {
    CompletionItem {
        label: c.label.clone(),
        detail: c.detail.clone(),
        kind: Some(completion_kind(c.kind)),
        insert_text: c.insert.clone(),
        snippet: c.snippet,
        replace: c.replace.map(|r| t.range(r)),
        sort_text: c.sort.clone(),
        filter_text: c.filter.clone(),
        documentation: c.doc_markdown.clone(),
        additional_edits: Vec::new(),
    }
}

// ------------------------------------------------------------------------------------------- hover, signature help

/// An SDK hover.
pub fn hover(t: &Text<'_>, h: HoverContent) -> Hover {
    Hover { markdown: h.markdown, range: h.range.map(|r| t.range(r)) }
}

/// UTF-16 length of a prefix of `s` given in bytes (clamped to a char boundary).
fn utf16_len(s: &str, bytes: usize) -> u32 {
    let mut end = bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    to_u32(s.get(..end).map_or(0, |p| p.encode_utf16().count()))
}

/// SDK signature help. Parameter labels are sent as **UTF-16 offsets** into the signature label
/// (`gd_builtins::complete::param_ranges`): the host resolves text labels to their first occurrence, which highlights
/// the wrong parameter for e.g. `licenses` after `applicable_licenses` (docs/IFACE-CHANGES.md, WP3 verifier).
pub fn signature_help(s: &SignatureInfo) -> SignatureHelp {
    let ranges = gd_builtins::complete::param_ranges(s);
    let parameters = s
        .params
        .iter()
        .enumerate()
        .map(|(i, (label, doc))| {
            let label = match ranges.get(i).copied().flatten() {
                Some((a, b)) => ParameterLabel::Offsets((utf16_len(&s.label, a), utf16_len(&s.label, b))),
                None => ParameterLabel::Text(label.clone()),
            };
            Parameter { label, documentation: doc.clone() }
        })
        .collect();
    SignatureHelp {
        signatures: vec![Signature { label: s.label.clone(), documentation: s.doc_markdown.clone(), parameters }],
        active_signature: 0,
        active_parameter: s.active_param.unwrap_or(0),
    }
}

// ---------------------------------------------------------------------------------------------------- syntax provider

/// SDK highlight category of a lexical highlight kind.
pub fn highlight_kind(k: HlKind) -> Highlight {
    match k {
        HlKind::Keyword => Highlight::Keyword,
        HlKind::String => Highlight::String,
        HlKind::StringSpecial => Highlight::StringSpecial,
        HlKind::Escape => Highlight::Escape,
        HlKind::Number => Highlight::Number,
        HlKind::Constant => Highlight::Constant,
        HlKind::Comment => Highlight::Comment,
        HlKind::DocComment => Highlight::DocComment,
        HlKind::Function => Highlight::Function,
        HlKind::FunctionCall => Highlight::FunctionCall,
        HlKind::Builtin => Highlight::Builtin,
        HlKind::Variable => Highlight::Variable,
        HlKind::Property => Highlight::Property,
        HlKind::Attribute => Highlight::Attribute,
        HlKind::Operator => Highlight::Operator,
        HlKind::Punctuation => Highlight::Punctuation,
    }
}

/// A syntax-provider token (UTF-8 offsets).
pub fn token(t: &HlToken) -> syntax::Token {
    syntax::Token { range: t.range.as_usize(), kind: highlight_kind(t.kind) }
}

/// SDK symbol kind of an outline kind string (`gd_starlark_syntax::outline`); unknown names become `variable`.
pub fn symbol_kind(kind: &str) -> SymbolKind {
    match kind {
        "module" => SymbolKind::Module,
        "namespace" => SymbolKind::Namespace,
        "package" => SymbolKind::Package,
        "class" => SymbolKind::Class,
        "interface" => SymbolKind::Interface,
        "struct" => SymbolKind::Struct,
        "enum" => SymbolKind::Enum,
        "enum-member" => SymbolKind::EnumMember,
        "trait" => SymbolKind::Trait,
        "function" => SymbolKind::Function,
        "method" => SymbolKind::Method,
        "constructor" => SymbolKind::Constructor,
        "field" => SymbolKind::Field,
        "property" => SymbolKind::Property,
        "constant" => SymbolKind::Constant,
        "type-parameter" => SymbolKind::TypeParameter,
        "type-alias" => SymbolKind::TypeAlias,
        "macro" => SymbolKind::Macro,
        "event" => SymbolKind::Event,
        "operator" => SymbolKind::Operator,
        "key" => SymbolKind::Key,
        _ => SymbolKind::Variable,
    }
}

/// A structure-view symbol (UTF-8 offsets). A parent index that does not point to an earlier symbol is dropped (the
/// host would turn the symbol into a root anyway).
pub fn symbol(index: usize, o: &OutlineItem) -> syntax::Symbol {
    syntax::Symbol {
        name: o.name.clone(),
        detail: o.detail.clone(),
        kind: symbol_kind(o.kind),
        range: o.range.as_usize(),
        name_range: o.name_range.as_usize(),
        parent: o.parent.filter(|&p| p < index),
    }
}

/// A syntax-provider fold.
pub fn fold(f: &GdFold) -> syntax::Fold {
    let kind = match f.kind {
        GdFoldKind::Region => syntax::FoldKind::Region,
        GdFoldKind::Comment => syntax::FoldKind::Comment,
        GdFoldKind::Imports => syntax::FoldKind::Imports,
    };
    syntax::Fold { start_line: f.start_line, end_line: f.end_line, kind }
}

// --------------------------------------------------------------------------------------------------- semantic tokens

/// SDK token kind + modifiers of a semantic kind (§4.7.8; SDK enums only, never hand-written strings).
/// `builtin` says whether a `BuildCallee` names a builtin (default library) or a macro/loaded rule.
pub fn semantic_kind(k: SemKind, builtin: bool) -> (TokenKind, Vec<TokenModifier>) {
    match k {
        SemKind::NamedArgument => (TokenKind::Parameter, Vec::new()),
        SemKind::FunctionDeclaration => (TokenKind::Function, vec![TokenModifier::Declaration]),
        SemKind::BuildCallee if builtin => (TokenKind::Function, vec![TokenModifier::DefaultLibrary]),
        SemKind::BuildCallee => (TokenKind::Macro, Vec::new()),
        SemKind::TypeParameter => (TokenKind::TypeParameter, Vec::new()),
        SemKind::TypeKeyword => (TokenKind::Keyword, Vec::new()),
        // sema reports a parameter's binding and its uses with the same kind, so no `declaration` modifier here:
        // it would mark every use as a declaration (runtime finding install-m1).
        SemKind::Parameter => (TokenKind::Parameter, Vec::new()),
        SemKind::LoadedSymbol => (TokenKind::Function, Vec::new()),
    }
}

/// SDK semantic tokens for one range: one token per line.
pub fn semantic_tokens(t: &Text<'_>, r: TextRange, k: SemKind, builtin: bool) -> Vec<SemanticToken> {
    let (kind, modifiers) = semantic_kind(k, builtin);
    t.line_pieces(r)
        .into_iter()
        .map(|piece| SemanticToken { range: t.range(piece), kind, modifiers: modifiers.clone() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> (String, LineIndex) {
        (s.to_string(), LineIndex::new(s))
    }

    #[test]
    fn positions_round_trip_with_utf16_columns() {
        let (s, li) = text("a = \"😀x\"\r\nb = 1\n");
        let t = Text::new(&s, &li);
        // "😀" is 4 bytes / 2 UTF-16 units: the 'x' after it is at byte 9, column 7.
        let x = s.find('x').unwrap() as u32;
        assert_eq!(t.position(x), Position::new(0, 7));
        assert_eq!(t.offset(Position::new(0, 7)), x);
        // A column inside the surrogate pair rounds down to the char start.
        assert_eq!(t.offset(Position::new(0, 6)), x - 4);
        // Past the end of a line clamps before "\r\n"; a missing line clamps to the end of the text.
        assert_eq!(t.offset(Position::new(0, 99)), s.find('\r').unwrap() as u32);
        assert_eq!(t.offset(Position::new(9, 0)), s.len() as u32);
        assert_eq!(t.position(10_000), Position::new(2, 0));
    }

    #[test]
    fn ranges_are_ordered() {
        let (s, li) = text("abc\ndef");
        let t = Text::new(&s, &li);
        let r = t.text_range(Range::new(Position::new(1, 2), Position::new(0, 1)));
        assert_eq!(r, TextRange::new(1, 6));
        assert_eq!(t.range(TextRange::new(6, 1)), Range::new(Position::new(0, 1), Position::new(1, 2)));
        assert_eq!(t.range(TextRange::new(1, 6)), Range::new(Position::new(0, 1), Position::new(1, 2)));
    }

    #[test]
    fn line_pieces_split_multi_line_ranges() {
        let (s, li) = text("ab\r\ncd\n\nef");
        let t = Text::new(&s, &li);
        let pieces = t.line_pieces(TextRange::new(1, s.len() as u32));
        let got: Vec<&str> = pieces.iter().map(|r| s.get(r.as_usize()).unwrap()).collect();
        assert_eq!(got, ["b", "cd", "ef"]);
        assert!(t.line_pieces(TextRange::new(3, 3)).is_empty());
        assert!(t.line_pieces(TextRange::new(50, 60)).is_empty());
    }

    #[test]
    fn diagnostics_keep_code_and_tags() {
        let (s, li) = text("x = 1\n");
        let t = Text::new(&s, &li);
        let mut d = Diag::new(TextRange::new(0, 1), gd_core::Severity::Hint, "unused-declaration", "Unused x");
        d.unnecessary = true;
        let out = diagnostic(&t, &d);
        assert_eq!(out.code.as_deref(), Some("unused-declaration"));
        assert_eq!(out.severity, Severity::Hint);
        assert!(out.unnecessary && !out.deprecated);
        assert_eq!(out.range, Range::new(Position::new(0, 0), Position::new(0, 1)));
    }

    #[test]
    fn signature_parameters_are_utf16_offsets_of_the_right_occurrence() {
        let s = SignatureInfo {
            label: "f(applicable_licenses, licenses, ö=1, x)".to_string(),
            doc_markdown: None,
            params: vec![
                ("applicable_licenses".to_string(), None),
                ("licenses".to_string(), Some("doc".to_string())),
                ("ö=1".to_string(), None),
                ("x".to_string(), None),
            ],
            active_param: Some(1),
        };
        let h = signature_help(&s);
        let sig = &h.signatures[0];
        let offs: Vec<(u32, u32)> = sig
            .parameters
            .iter()
            .map(|p| match &p.label {
                ParameterLabel::Offsets(o) => *o,
                ParameterLabel::Text(t) => panic!("text label {t}"),
            })
            .collect();
        // "licenses" is the second occurrence, not the one inside "applicable_licenses".
        assert_eq!(offs[1], (23, 31));
        // After "ö" (2 bytes, 1 UTF-16 unit) the offsets are in UTF-16 units.
        assert_eq!(offs[2], (33, 36));
        assert_eq!(offs[3], (38, 39));
        assert_eq!(h.active_parameter, 1);
        assert_eq!(sig.parameters[1].documentation.as_deref(), Some("doc"));
    }

    #[test]
    fn semantic_mapping_uses_sdk_enums() {
        assert_eq!(
            semantic_kind(SemKind::BuildCallee, true),
            (TokenKind::Function, vec![TokenModifier::DefaultLibrary])
        );
        assert_eq!(semantic_kind(SemKind::BuildCallee, false), (TokenKind::Macro, vec![]));
        assert_eq!(semantic_kind(SemKind::TypeParameter, false).0.as_str(), "type-parameter");
        assert_eq!(semantic_kind(SemKind::FunctionDeclaration, false).1[0].as_str(), "declaration");
    }

    /// Runtime finding (install-m1): every use of a parameter came back as `parameter+declaration`. sema reports the
    /// binding and its references with the same `SemKind::Parameter`, so the mapping must not claim `declaration`.
    #[test]
    fn parameter_references_are_not_tagged_as_declarations() {
        let src = "def _impl(ctx):\n    out = ctx.actions\n    return ctx\n";
        let (s, li) = text(src);
        let t = Text::new(&s, &li);
        let parse = gd_starlark_syntax::parse(&s);
        let a = gd_starlark_sema::analyze(&parse, gd_starlark_syntax::FileKind::Extension);
        let toks: Vec<SemanticToken> =
            gd_starlark_sema::semantic_tokens(&parse, &a, gd_starlark_syntax::FileKind::Extension)
                .into_iter()
                .filter(|&(_, k)| k == SemKind::Parameter)
                .flat_map(|(r, k)| semantic_tokens(&t, r, k, false))
                .collect();
        // The declaration at 0:10 plus the two uses.
        let starts: Vec<(u32, u32)> = toks.iter().map(|k| (k.range.start.line, k.range.start.character)).collect();
        assert_eq!(starts, vec![(0, 10), (1, 10), (2, 11)]);
        for tok in &toks {
            assert_eq!(tok.kind, TokenKind::Parameter);
            assert!(!tok.modifiers.contains(&TokenModifier::Declaration), "{tok:?}");
        }
    }

    #[test]
    fn symbols_drop_forward_parents() {
        let o = OutlineItem {
            name: "x".into(),
            detail: None,
            kind: "struct",
            range: TextRange::new(0, 3),
            name_range: TextRange::new(0, 1),
            parent: Some(4),
        };
        let s = symbol(2, &o);
        assert_eq!(s.parent, None);
        assert_eq!(s.kind, SymbolKind::Struct);
        assert_eq!(symbol_kind("nonsense"), SymbolKind::Variable);
    }
}
