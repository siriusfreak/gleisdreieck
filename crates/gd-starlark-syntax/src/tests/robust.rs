//! Acceptance (3) and D12: no panic, bounded output and bounded recursion on any input.
use super::corpus::testdata;
use crate::ast::{self, Visitor};
use crate::{FileKind, folding, highlight, outline, parse, query, selection_ranges};
use gd_core::{LineIndex, TextRange};

/// Every `.bzl` input of the copied HG test data plus the editor fixtures.
pub(super) fn corpus() -> Vec<String> {
    let mut files = Vec::new();
    let mut dirs =
        vec![testdata(), std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/editor/starlark")];
    while let Some(d) = dirs.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "bzl" || x == "bazel")
                || p.file_name().is_some_and(|n| n == "BUILD")
            {
                files.push(p);
            }
        }
    }
    files.sort();
    files.into_iter().map(|p| std::fs::read_to_string(p).unwrap()).collect()
}

struct Count(usize);
impl Visitor for Count {
    fn visit_stmt(&mut self, _s: &ast::Stmt) {
        self.0 += 1;
    }
    fn visit_expr(&mut self, _e: &ast::Expr) {
        self.0 += 1;
    }
}

/// Runs every entry point on `text` and checks the output invariants.
pub(super) fn exercise(text: &str) {
    let len = text.len() as u32;
    let within = |r: TextRange| r.start <= r.end && r.end <= len;
    let p = parse(text);
    assert!(p.errors.len() <= text.len() + 1, "unbounded errors");
    for e in &p.errors {
        assert!(within(e.range), "error range {:?} outside the text", e.range);
    }
    let mut count = Count(0);
    ast::walk_file(&p.file, &mut count);
    assert!(count.0 <= 2 * text.len() + 2, "unbounded tree: {} nodes for {} bytes", count.0, text.len());
    for s in &p.file.stmts {
        assert!(within(s.range()), "stmt range {:?}", s.range());
    }
    let hl = highlight::highlights(text);
    let mut end = 0;
    for h in &hl {
        assert!(h.range.start >= end && h.range.end > h.range.start && h.range.end <= len, "bad highlight {h:?}");
        assert!(text.is_char_boundary(h.range.start as usize) && text.is_char_boundary(h.range.end as usize));
        end = h.range.end;
    }
    let li = LineIndex::new(text);
    for f in folding::folds(&p, text, &li) {
        assert!(f.start_line < f.end_line && f.end_line < li.line_count(), "bad fold {f:?}");
    }
    for kind in [FileKind::Build, FileKind::Extension] {
        for o in outline::outline(&p, kind, text) {
            assert!(within(o.range) && within(o.name_range));
        }
    }
    let _ = query::build_targets(&p, text);
    let _ = query::top_level_calls(&p.file);
    for off in [0, len / 3, len / 2, len] {
        let path = query::path_at(&p.file, off);
        for w in path.windows(2) {
            assert!(w[0].range().contains_range(w[1].range()), "path not nested");
        }
        let sel = selection_ranges(&p, text, off);
        for w in sel.windows(2) {
            assert!(w[1].contains_range(w[0]) && w[1] != w[0], "selection not strictly growing: {sel:?}");
        }
    }
}

#[test]
fn parse_never_panics_on_10000_corpus_mutations() {
    let corpus = corpus();
    assert!(corpus.len() >= 100, "corpus has {} files", corpus.len());
    let per = 10_000usize.div_ceil(corpus.len());
    let mut n = 0;
    for (i, text) in corpus.iter().enumerate() {
        for m in gd_core::testutil::mutate(text, 0x5eed + i as u64, per) {
            exercise(&m);
            n += 1;
        }
    }
    assert!(n >= 10_000);
}

#[test]
fn unmutated_corpus_is_fine() {
    for text in corpus() {
        exercise(&text);
    }
}

/// Pathological nesting and chain lengths on a 1 MiB stack (the wasm default is 1 MiB; native debug frames are
/// larger than wasm release frames).
#[test]
fn deep_nesting_is_bounded() {
    let mut inputs: Vec<String> = vec![
        "(".repeat(100_000),
        "[".repeat(100_000),
        "{".repeat(100_000),
        "f(".repeat(50_000),
        "x = ".to_string() + &"-".repeat(100_000) + "x",
        "not ".repeat(50_000) + "x",
        "*".repeat(50_000),
        "a".to_string() + &".b".repeat(100_000),
        "a".to_string() + &" + a".repeat(100_000),
        "a".to_string() + &"[0]".repeat(50_000),
        "f".to_string() + &"()".repeat(50_000),
        "lambda: ".repeat(20_000) + "x",
        "a if b else ".repeat(20_000) + "c",
        "[x for x in ".repeat(20_000),
        "x = 1".to_string() + &" ** 1".repeat(50_000),
        "a < ".repeat(50_000) + "b",
        "a, ".repeat(100_000),
        "\"\"\"".repeat(10_000),
    ];
    let mut indented = String::new();
    for i in 0..3000 {
        indented.push_str(&" ".repeat(i));
        indented.push_str("if x:\n");
    }
    inputs.push(indented);
    let mut defs = String::new();
    for i in 0..3000 {
        defs.push_str(&"    ".repeat(i));
        defs.push_str("def f():\n");
    }
    inputs.push(defs);
    let handle = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            for text in &inputs {
                exercise(text);
            }
            inputs
        })
        .unwrap();
    let inputs = handle.join().unwrap();
    // Derived `Clone`/`PartialEq` have much larger frames in debug builds than in release builds.
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            for text in &inputs {
                let p = parse(text);
                let cloned = p.clone();
                assert!(cloned == p);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn too_deep_input_reports_one_error_and_keeps_earlier_statements() {
    let text = format!("x = 1\ny = {}0\n", "(".repeat(1000));
    let p = parse(&text);
    assert!(matches!(p.file.stmts[0], ast::Stmt::Assign(_)));
    assert!(p.errors.iter().any(|e| e.message == "Code is nested too deeply"));
    let last = p.file.stmts.last().unwrap();
    assert!(matches!(last, ast::Stmt::Error(e) if e.range.end as usize == text.len()));
    // Realistic nesting is far below the limit.
    let ok = format!("y = {}0{}\n", "(".repeat(30), ")".repeat(30));
    assert!(parse(&ok).errors.is_empty());
    let chain = format!("y = {}\n", vec!["\"a\""; 500].join(" + "));
    assert!(parse(&chain).errors.is_empty());
}
