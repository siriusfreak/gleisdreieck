//! A minimal port of IntelliJ's `PsiBuilder` (markers over a token stream with whitespace/comment tokens hidden from
//! the parser) and of `DebugUtil.psiToString` (the tree dump used by hirschgarten's parser goldens).
//!
//! The WP5 parsers (`.bazelrc` here, `.bazelproject` in `gd-projectview`) are line-by-line ports of hirschgarten's
//! `PsiBuilder` parsers, so they need the same edge semantics: a node never starts or ends with a trivia token (the
//! default left/right whitespace binders), trivia between children belongs to the innermost enclosing node, and the
//! root node covers the whole token stream. With these rules the trees print byte-identical to hirschgarten's
//! `testData/**/parser/*.txt` goldens.

use gd_core::TextRange;

/// A lexer token: kind and UTF-8 byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<K> {
    pub kind: K,
    pub range: TextRange,
}

/// The kind of a composite node: a grammar node or an error element with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind<N> {
    Node(N),
    Error(String),
}

/// A child of a node: a token (index into the token list) or a nested node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Child<N> {
    Token(usize),
    Node(Node<N>),
}

/// A composite node. `range` spans its first to its last token (empty nodes have an empty range at their position).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node<N> {
    pub kind: NodeKind<N>,
    pub range: TextRange,
    pub children: Vec<Child<N>>,
}

impl<N> Node<N> {
    /// Indices of all tokens below this node, in order.
    pub fn tokens(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect_tokens(&mut out);
        out
    }

    fn collect_tokens(&self, out: &mut Vec<usize>) {
        for c in &self.children {
            match c {
                Child::Token(i) => out.push(*i),
                Child::Node(n) => n.collect_tokens(out),
            }
        }
    }

    /// Direct child nodes.
    pub fn nodes(&self) -> impl Iterator<Item = &Node<N>> {
        self.children.iter().filter_map(|c| match c {
            Child::Node(n) => Some(n),
            Child::Token(_) => None,
        })
    }
}

/// A started marker (see [`Builder::mark`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marker(usize);

#[derive(Debug, Clone)]
enum Event<N> {
    Start { kind: Option<NodeKind<N>>, pos: usize, end: usize, done: bool, dropped: bool },
    Finish { start_event: usize },
}

/// The parser-facing token cursor. Trivia (whitespace and comments) is skipped transparently.
pub struct Builder<'a, K, N> {
    tokens: &'a [Token<K>],
    is_trivia: &'a dyn Fn(K) -> bool,
    pos: usize,
    events: Vec<Event<N>>,
}

impl<'a, K: Copy + PartialEq, N: Clone> Builder<'a, K, N> {
    pub fn new(tokens: &'a [Token<K>], is_trivia: &'a dyn Fn(K) -> bool) -> Self {
        Self { tokens, is_trivia, pos: 0, events: Vec::new() }
    }

    fn skip_trivia(&mut self) {
        while let Some(t) = self.tokens.get(self.pos) {
            if (self.is_trivia)(t.kind) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// The current non-trivia token kind, `None` at the end.
    pub fn token_type(&mut self) -> Option<K> {
        self.skip_trivia();
        self.tokens.get(self.pos).map(|t| t.kind)
    }

    /// The current non-trivia token.
    pub fn token(&mut self) -> Option<Token<K>> {
        self.skip_trivia();
        self.tokens.get(self.pos).copied()
    }

    pub fn eof(&mut self) -> bool {
        self.token_type().is_none()
    }

    /// Consumes the current non-trivia token.
    pub fn advance(&mut self) {
        self.skip_trivia();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
    }

    /// Raw (trivia included) token kind at `self.pos + offset` after skipping trivia (`offset` may be negative).
    pub fn raw_lookup(&mut self, offset: isize) -> Option<Token<K>> {
        self.skip_trivia();
        let idx = self.pos.checked_add_signed(offset)?;
        self.tokens.get(idx).copied()
    }

    /// The `n`-th non-trivia token kind from the current one (`0` = current).
    pub fn look_ahead(&mut self, n: usize) -> Option<K> {
        self.skip_trivia();
        self.tokens.iter().skip(self.pos).filter(|t| !(self.is_trivia)(t.kind)).nth(n).map(|t| t.kind)
    }

    /// Start offset of the current token (end of text at the end).
    pub fn current_offset(&mut self) -> u32 {
        self.skip_trivia();
        match self.tokens.get(self.pos) {
            Some(t) => t.range.start,
            None => self.tokens.last().map_or(0, |t| t.range.end),
        }
    }

    /// Starts a node at the current (non-trivia) token.
    pub fn mark(&mut self) -> Marker {
        self.skip_trivia();
        self.events.push(Event::Start { kind: None, pos: self.pos, end: self.pos, done: false, dropped: false });
        Marker(self.events.len() - 1)
    }

    fn trimmed_end(&self, start: usize) -> usize {
        let mut end = self.pos;
        while end > start && self.tokens.get(end - 1).is_some_and(|t| (self.is_trivia)(t.kind)) {
            end -= 1;
        }
        end.max(start)
    }

    fn finish(&mut self, m: Marker, kind: NodeKind<N>) {
        let Some(Event::Start { pos: start, .. }) = self.events.get(m.0) else { return };
        let end = self.trimmed_end(*start);
        if let Some(Event::Start { kind: k, end: e, done, .. }) = self.events.get_mut(m.0) {
            *k = Some(kind);
            *e = end;
            *done = true;
        }
        self.events.push(Event::Finish { start_event: m.0 });
    }

    /// Completes `m` as a node of kind `kind`.
    pub fn done(&mut self, m: Marker, kind: N) {
        self.finish(m, NodeKind::Node(kind));
    }

    /// Completes `m` as an error element.
    pub fn error_marker(&mut self, m: Marker, message: &str) {
        self.finish(m, NodeKind::Error(message.to_string()));
    }

    /// An empty error element at the current position.
    pub fn error(&mut self, message: &str) {
        let m = self.mark();
        self.error_marker(m, message);
    }

    /// Forgets `m` (its tokens belong to the parent).
    pub fn drop_marker(&mut self, m: Marker) {
        if let Some(Event::Start { dropped, .. }) = self.events.get_mut(m.0) {
            *dropped = true;
        }
    }

    /// Builds the tree; the root (`root`) covers every token, trivia included.
    pub fn build(self, root: N, text_len: u32) -> Node<N> {
        let mut stack: Vec<Node<N>> =
            vec![Node { kind: NodeKind::Node(root), range: TextRange::new(0, text_len), children: Vec::new() }];
        let mut ends: Vec<usize> = vec![self.tokens.len()];
        let mut cursor = 0usize;
        let tokens = self.tokens;
        let emit_until = |stack: &mut Vec<Node<N>>, cursor: &mut usize, upto: usize| {
            while *cursor < upto {
                if let Some(top) = stack.last_mut() {
                    top.children.push(Child::Token(*cursor));
                }
                *cursor += 1;
            }
        };
        for ev in &self.events {
            match ev {
                Event::Start { kind: Some(kind), pos, end, done: true, dropped: false } => {
                    emit_until(&mut stack, &mut cursor, *pos);
                    let start_off = tokens.get(*pos).map_or(text_len, |t| t.range.start);
                    stack.push(Node {
                        kind: kind.clone(),
                        range: TextRange::new(start_off, start_off),
                        children: Vec::new(),
                    });
                    ends.push(*end);
                }
                Event::Finish { start_event } => {
                    let live = matches!(
                        self.events.get(*start_event),
                        Some(Event::Start { kind: Some(_), done: true, dropped: false, .. })
                    );
                    if !live || stack.len() < 2 {
                        continue;
                    }
                    let end = ends.pop().unwrap_or(cursor);
                    emit_until(&mut stack, &mut cursor, end);
                    if let Some(mut node) = stack.pop() {
                        if end > 0
                            && let Some(last) = tokens.get(end - 1)
                            && node.range.start <= last.range.end
                            && !node.children.is_empty()
                        {
                            node.range = TextRange::new(node.range.start, last.range.end);
                        }
                        if let Some(parent) = stack.last_mut() {
                            parent.children.push(Child::Node(node));
                        }
                    }
                }
                _ => {}
            }
        }
        // Unbalanced markers (a parser bug) are closed at the end rather than lost.
        while stack.len() > 1 {
            emit_until(&mut stack, &mut cursor, tokens.len());
            if let Some(node) = stack.pop()
                && let Some(parent) = stack.last_mut()
            {
                parent.children.push(Child::Node(node));
            }
        }
        emit_until(&mut stack, &mut cursor, tokens.len());
        stack.pop().unwrap_or(Node {
            kind: NodeKind::Error(String::new()),
            range: TextRange::new(0, 0),
            children: vec![],
        })
    }
}

/// How a token prints in [`dump`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeafName {
    /// `PsiWhiteSpace('…')`
    Whitespace,
    /// `PsiComment(<name>)('…')`
    Comment(String),
    /// `PsiElement(<name>)('…')`
    Element(String),
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// `DebugUtil.psiToString` (without trailing newline): two spaces of indentation per level; token text escapes only
/// `\n`, `\r` and `\t` (a backslash prints as is).
pub fn dump<K: Copy, N>(
    root: &Node<N>,
    text: &str,
    tokens: &[Token<K>],
    node_name: &dyn Fn(&N) -> String,
    leaf_name: &dyn Fn(K) -> LeafName,
) -> String {
    let mut out = String::new();
    dump_node(root, 0, text, tokens, node_name, leaf_name, &mut out);
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

fn dump_node<K: Copy, N>(
    node: &Node<N>,
    depth: usize,
    text: &str,
    tokens: &[Token<K>],
    node_name: &dyn Fn(&N) -> String,
    leaf_name: &dyn Fn(K) -> LeafName,
    out: &mut String,
) {
    let pad = "  ".repeat(depth);
    match &node.kind {
        NodeKind::Node(n) => out.push_str(&format!("{pad}{}\n", node_name(n))),
        NodeKind::Error(m) => out.push_str(&format!("{pad}PsiErrorElement:{m}\n")),
    }
    for c in &node.children {
        match c {
            Child::Node(n) => dump_node(n, depth + 1, text, tokens, node_name, leaf_name, out),
            Child::Token(i) => {
                let Some(t) = tokens.get(*i) else { continue };
                let s = escape(text.get(t.range.start as usize..t.range.end as usize).unwrap_or(""));
                let pad = "  ".repeat(depth + 1);
                match leaf_name(t.kind) {
                    LeafName::Whitespace => out.push_str(&format!("{pad}PsiWhiteSpace('{s}')\n")),
                    LeafName::Comment(n) => out.push_str(&format!("{pad}PsiComment({n})('{s}')\n")),
                    LeafName::Element(n) => out.push_str(&format!("{pad}PsiElement({n})('{s}')\n")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum K {
        Word,
        Ws,
    }

    fn toks(spec: &[(K, u32, u32)]) -> Vec<Token<K>> {
        spec.iter().map(|&(kind, s, e)| Token { kind, range: TextRange::new(s, e) }).collect()
    }

    #[test]
    fn nodes_exclude_edge_trivia() {
        // "a b  c" : Word Ws Word Ws Word
        let t = toks(&[(K::Word, 0, 1), (K::Ws, 1, 2), (K::Word, 2, 3), (K::Ws, 3, 5), (K::Word, 5, 6)]);
        let triv = |k: K| k == K::Ws;
        let mut b: Builder<'_, K, &'static str> = Builder::new(&t, &triv);
        b.advance();
        let m = b.mark();
        b.advance();
        b.done(m, "N");
        b.advance();
        let tree = b.build("ROOT", 6);
        assert_eq!(tree.children.len(), 5);
        let Child::Node(n) = &tree.children[2] else { panic!("expected node: {:?}", tree.children) };
        assert_eq!(n.range, TextRange::new(2, 3));
        assert_eq!(n.children, vec![Child::Token(2)]);
        let dumped = dump(&tree, "a b  c", &t, &|n: &&str| n.to_string(), &|k| match k {
            K::Ws => LeafName::Whitespace,
            K::Word => LeafName::Element("W".into()),
        });
        assert_eq!(
            dumped,
            "ROOT\n  PsiElement(W)('a')\n  PsiWhiteSpace(' ')\n  N\n    PsiElement(W)('b')\n  PsiWhiteSpace('  ')\n  PsiElement(W)('c')"
        );
    }

    #[test]
    fn empty_error_and_unbalanced_markers_do_not_lose_tokens() {
        let t = toks(&[(K::Word, 0, 1), (K::Word, 1, 2)]);
        let triv = |k: K| k == K::Ws;
        let mut b: Builder<'_, K, &'static str> = Builder::new(&t, &triv);
        let _open = b.mark();
        b.error("oops");
        b.advance();
        b.advance();
        let tree = b.build("ROOT", 2);
        assert_eq!(tree.tokens(), vec![0, 1]);
    }
}
