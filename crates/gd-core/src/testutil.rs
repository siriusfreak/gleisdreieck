//! Deterministic randomness for tests of every package (no `rand` dependency).

/// A 64-bit linear congruential generator (Knuth MMIX constants). Same seed → same sequence on every platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lcg(u64);

impl Lcg {
    /// A generator for `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    /// The next 32 pseudo-random bits.
    pub fn next_u32(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }

    /// A value in `0..n` (0 when `n == 0`).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { self.next_u32() as usize % n }
    }
}

/// Fragments that tend to break parsers (brackets, quotes, indentation, non-ASCII, control characters).
const SNIPPETS: &[&str] = &[
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "\"",
    "'",
    "\"\"\"",
    "'''",
    "\\",
    "\n",
    "\r\n",
    "\r",
    "\t",
    " ",
    "    ",
    "#",
    ":",
    ",",
    "=",
    "@",
    "@@",
    "//",
    ":all",
    "...",
    "*",
    "**",
    "-",
    "%",
    "def ",
    "load(",
    "if ",
    "lambda",
    "é",
    "😀",
    "\u{0}",
    "\u{1b}[31m",
    "\u{feff}",
    "\u{2028}",
    "0x",
    "1e",
    "--",
    "try-import ",
    "import ",
    "%workspace%",
];

fn floor_boundary(s: &str, pos: usize) -> usize {
    let mut p = pos.min(s.len());
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

/// `n` mutated copies of `text` (1–3 operations each: deleting a byte range, inserting a parser-hostile snippet or a
/// random ASCII character, truncating, duplicating a slice). Every result is valid UTF-8 (operations work on char
/// boundaries) and the output depends only on `(text, seed, n)`.
pub fn mutate(text: &str, seed: u64, n: usize) -> Vec<String> {
    let mut rng = Lcg::new(seed);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let mut s = text.to_string();
        let ops = 1 + rng.below(3);
        for _ in 0..ops {
            let pos = floor_boundary(&s, rng.below(s.len() + 1));
            match rng.below(5) {
                0 => {
                    let end = floor_boundary(&s, pos + 1 + rng.below(8));
                    if end > pos {
                        s.replace_range(pos..end, "");
                    }
                }
                1 => {
                    if let Some(snippet) = SNIPPETS.get(rng.below(SNIPPETS.len())) {
                        s.insert_str(pos, snippet);
                    }
                }
                2 => s.truncate(pos),
                3 => {
                    let end = floor_boundary(&s, pos + 1 + rng.below(16));
                    if let Some(slice) = s.get(pos..end).map(str::to_owned) {
                        let at = floor_boundary(&s, rng.below(s.len() + 1));
                        s.insert_str(at, &slice);
                    }
                }
                _ => {
                    let c = char::from((rng.next_u32() % 0x80) as u8);
                    s.insert(pos, c);
                }
            }
        }
        out.push(s);
    }
    out
}
