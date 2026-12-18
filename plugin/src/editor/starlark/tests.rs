//! MockHost tests of the Starlark providers (docs/DESIGN.md §5.3 acceptance 3, 13a): every provider on sample
//! documents of `fixtures/ws-multilang` and `fixtures/editor/starlark`, before and after the warm-up, rename across
//! files, the indexer, cache invalidation, the editor commands, mutation robustness and `perf_` timings.

use super::*;
use crate::buildindex;
use gd_core::{BazelVersion, testutil};
use openidea_plugin::mock::MockHost;
use openidea_plugin::{FilesChanged, Location as SdkLocation, Severity, TextMatch, TextQuery, TextSearch};
use std::collections::BTreeMap;
use std::path::Path;

const ROOT: &str = "/project";

struct Fx {
    mock: MockHost,
    p: Gleisdreieck,
    files: BTreeMap<String, String>,
}

fn load_dir(base: &Path, rel: &str, out: &mut BTreeMap<String, String>, dirs: &mut Vec<String>) {
    let dir = if rel.is_empty() { base.to_path_buf() } else { base.join(rel) };
    let mut entries: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        let child = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if name == "expected" || name.starts_with("bazel-") {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            dirs.push(child.clone());
            load_dir(base, &child, out, dirs);
        } else if let Ok(text) = std::fs::read_to_string(e.path()) {
            out.insert(child, text);
        }
    }
}

fn fixtures_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures")
}

/// Whole-word, case-sensitive search over `files` (the host's `search_text` for the include globs used by rename).
fn search(files: &BTreeMap<String, String>, q: &TextQuery) -> TextSearch {
    let mut matches = Vec::new();
    for (rel, text) in files {
        let included = q.include.iter().any(|g| crate::world::tests::glob_match(g, rel));
        if !included {
            continue;
        }
        for (i, line) in text.lines().enumerate() {
            let hit = line.match_indices(&q.pattern).any(|(at, _)| {
                let w = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
                !w(line[..at].chars().next_back()) && !w(line[at + q.pattern.len()..].chars().next())
            });
            if hit {
                matches.push(TextMatch {
                    location: SdkLocation {
                        path: format!("{ROOT}/{rel}"),
                        range: Range::new(Position::new(i as u32, 0), Position::new(i as u32, 0)),
                    },
                    line: line.to_string(),
                });
            }
        }
    }
    TextSearch { matches, limit_hit: false }
}

impl Fx {
    fn new(ws: &str) -> Fx {
        let mock = MockHost::install();
        let mut files = BTreeMap::new();
        let mut dirs = Vec::new();
        if !ws.is_empty() {
            load_dir(&fixtures_dir().join(ws), "", &mut files, &mut dirs);
        }
        for d in &dirs {
            mock.add_dir(d);
        }
        for (rel, text) in &files {
            mock.add_file(rel, text);
        }
        let f = files.clone();
        mock.on_search(move |q, _| Ok(search(&f, q)));
        Fx { mock, p: Gleisdreieck::default(), files }
    }

    fn add(&mut self, rel: &str, text: &str) {
        self.mock.add_file(rel, text);
        let mut d = gd_core::paths::parent(rel);
        while let Some(x) = d.filter(|x| !x.is_empty()) {
            self.mock.add_dir(x);
            d = gd_core::paths::parent(x);
        }
        self.files.insert(rel.to_string(), text.to_string());
        let f = self.files.clone();
        self.mock.on_search(move |q, _| Ok(search(&f, q)));
    }

    fn warm(mut self) -> Fx {
        let mut n = 0;
        while !buildindex::warm(&mut self.p, ROOT) {
            n += 1;
            assert!(n < 10, "warm-up does not finish");
        }
        self
    }

    fn builtins(mut self) -> Fx {
        self.p.builtins_version = Some(gd_builtins::select_version(BazelVersion::parse("8.2.0").as_ref()));
        self
    }

    fn doc(&self, rel: &str) -> Document {
        doc_with(rel, &self.files[rel])
    }
}

fn doc_with(rel: &str, text: &str) -> Document {
    Document { path: format!("{ROOT}/{rel}"), language: "starlark".into(), version: 1, text: text.into() }
}

/// Position of the `nth` byte after the first occurrence of `needle`.
fn pos(text: &str, needle: &str, delta: usize) -> Position {
    let off = text.find(needle).unwrap_or_else(|| panic!("{needle} not in text")) + delta;
    let li = LineIndex::new(text);
    Text::new(text, &li).position(off as u32)
}

fn range_text(text: &str, r: Range) -> &str {
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    &text[t.text_range(r).as_usize()]
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|i| i.label.as_str()).collect()
}

// ------------------------------------------------------------------------------------------------- syntax provider

#[test]
fn syntax_provider_answers_with_sdk_kinds_and_utf8_offsets() {
    let mut fx = Fx::new("");
    let text = std::fs::read_to_string(fixtures_dir().join("editor/starlark/cc.BUILD")).unwrap();
    let hl = highlights(&mut fx.p, &text);
    assert_eq!(hl.len(), gd_starlark_syntax::highlight::highlights(&text).len());
    assert!(hl.windows(2).all(|w| w[0].range.end <= w[1].range.start), "sorted, non-overlapping");
    assert!(hl.iter().any(|t| t.kind == syntax::Highlight::Builtin && &text[t.range.clone()] == "glob"));
    let ol = outline(&mut fx.p, &text);
    let lib = ol.iter().find(|s| s.name == "lib").unwrap();
    assert_eq!(lib.kind, syntax::SymbolKind::Struct);
    assert_eq!(lib.detail.as_deref(), Some("cc_library"));
    let folds = folding(&mut fx.p, &text);
    assert!(folds.iter().any(|f| f.kind == syntax::FoldKind::Imports || f.kind == syntax::FoldKind::Region));
    assert!(folds.iter().all(|f| f.start_line < f.end_line));
}

#[test]
fn the_outline_takes_the_file_kind_of_an_open_document() {
    let mut fx = Fx::new("");
    let text = "def f():\n    pass\n\nx = 1\n";
    let d = doc_with("lib/defs.bzl", text);
    let _ = diagnostics(&mut fx.p, &d);
    let ol = outline(&mut fx.p, text);
    let names: Vec<(&str, syntax::SymbolKind)> = ol.iter().map(|s| (s.name.as_str(), s.kind)).collect();
    assert_eq!(names, [("f", syntax::SymbolKind::Function), ("x", syntax::SymbolKind::Variable)]);
}

// --------------------------------------------------------------------------------------------------------- warm-up

#[test]
fn providers_answer_before_the_warm_up_without_builtins_and_without_panics() {
    let mut fx = Fx::new("ws-multilang");
    for rel in ["python/BUILD", "python/rules/rules.bzl", "MODULE.bazel", "java/BUILD"] {
        let d = fx.doc(rel);
        let ds = diagnostics(&mut fx.p, &d);
        // Nothing that needs builtins or other files: no undefined names, no call validation, no load symbols.
        for x in &ds {
            assert!(
                !matches!(
                    x.code.as_deref(),
                    Some("undefined-variable" | "call-validation" | "unresolved-load-symbol" | "glob-empty")
                ),
                "{rel}: {x:?}"
            );
        }
        let at = Position::new(3, 2);
        let _ = completion(&mut fx.p, &d, at, None);
        let _ = hover(&mut fx.p, &d, at);
        let _ = definition(&mut fx.p, &d, at);
        let _ = signature_help(&mut fx.p, &d, at);
        let _ = document_links(&mut fx.p, &d);
        let _ = semantic_tokens(&mut fx.p, &d);
        let _ = code_actions(&mut fx.p, &d, Range::new(at, at));
    }
    // Statement-position completion offers no builtin functions yet.
    let d = doc_with("x/BUILD", "\n");
    let items = completion(&mut fx.p, &d, Position::new(0, 0), None);
    assert!(!labels(&items).contains(&"cc_library"));
}

#[test]
fn builtins_after_the_warm_up() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let d = doc_with("x/BUILD", "\n");
    let items = completion(&mut fx.p, &d, Position::new(0, 0), None);
    let cc = items.iter().find(|i| i.label == "cc_library").expect("cc_library offered");
    assert!(cc.snippet && cc.insert_text.contains("$0"));
    assert_eq!(cc.kind, Some(openidea_plugin::providers::CompletionKind::Function));
}

// ------------------------------------------------------------------------------------------------------ completion

#[test]
fn label_completion_offers_local_targets_and_package_files() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let text =
        "py_library(\n    name = \"x\",\n    srcs = [\"\"],\n    deps = [\":\"],\n)\n\npy_library(name = \"other\")\n";
    fx.add("python/BUILD", text);
    let d = doc_with("python/BUILD", text);
    let deps = completion(&mut fx.p, &d, pos(text, "[\":", 3), None);
    assert!(labels(&deps).contains(&":other"), "{:?}", labels(&deps));
    let item = deps.iter().find(|i| i.label == ":other").unwrap();
    assert_eq!(range_text(text, item.replace.unwrap()), ":");
    let srcs = completion(&mut fx.p, &d, pos(text, "srcs = [\"", 9), None);
    let names = labels(&srcs);
    assert!(names.contains(&"lib.py") && names.contains(&"bin.py"), "{names:?}");
    // Files of sub-packages are not offered.
    assert!(!names.iter().any(|n| n.starts_with("libs/")), "{names:?}");
}

#[test]
fn load_completion_offers_bzl_labels_and_symbols() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let text = "load(\"//py\", \"\")\n";
    let d = doc_with("x/BUILD.bazel", text);
    let items = completion(&mut fx.p, &d, pos(text, "//py", 4), None);
    assert_eq!(labels(&items), ["//python/rules:rules.bzl"]);
    let text = "load(\"//python/rules:rules.bzl\", \"\")\n";
    let d = doc_with("x/BUILD.bazel", text);
    let items = completion(&mut fx.p, &d, pos(text, ", \"", 3), None);
    let names = labels(&items);
    assert!(names.contains(&"test_codegen_files_py") && !names.iter().any(|n| n.starts_with('_')), "{names:?}");
}

#[test]
fn no_completion_inside_numbers_and_comments() {
    let mut fx = Fx::new("").warm().builtins();
    let text = "x = 12\n# com\n";
    let d = doc_with("a/BUILD", text);
    assert!(completion(&mut fx.p, &d, pos(text, "12", 1), Some("1")).is_empty());
    assert!(completion(&mut fx.p, &d, pos(text, "com", 2), None).is_empty());
}

// ---------------------------------------------------------------------------------------------- navigation, hover

#[test]
fn definition_of_a_label_lands_on_the_name_literal_in_another_build_file() {
    let mut fx = Fx::new("ws-multilang").warm();
    let d = fx.doc("python/main/BUILD");
    let locs = definition(&mut fx.p, &d, pos(&d.text, "//python/generated:generated_files_lib", 25));
    assert_eq!(locs.len(), 1, "{locs:?}");
    assert_eq!(locs[0].path, "/project/python/generated/BUILD");
    let target = &fx.files["python/generated/BUILD"];
    assert_eq!(range_text(target, locs[0].range), "generated_files_lib");
}

#[test]
fn definition_of_a_local_label_and_of_a_loaded_symbol() {
    let mut fx = Fx::new("ws-multilang").warm();
    let d = fx.doc("python/BUILD");
    let locs = definition(&mut fx.p, &d, pos(&d.text, "\":library\"", 3));
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].path, "/project/python/BUILD");
    assert_eq!(range_text(&d.text, locs[0].range), "library");
    let d = fx.doc("python/generated/BUILD");
    let locs = definition(&mut fx.p, &d, pos(&d.text, "test_codegen_files_py(", 2));
    assert_eq!(locs.len(), 1, "{locs:?}");
    assert_eq!(locs[0].path, "/project/python/rules/rules.bzl");
    assert_eq!(range_text(&fx.files["python/rules/rules.bzl"], locs[0].range), "test_codegen_files_py");
}

#[test]
fn hover_and_signature_help_for_builtins() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let text = "cc_library(\n    name = \"x\",\n    licenses = [],\n)\n";
    let d = doc_with("c/BUILD", text);
    let h = hover(&mut fx.p, &d, pos(text, "cc_library", 2)).expect("hover");
    assert!(h.markdown.contains("cc_library"), "{}", h.markdown);
    let s = signature_help(&mut fx.p, &d, pos(text, "licenses", 2)).expect("signature help");
    let sig = &s.signatures[0];
    let openidea_plugin::language_features::ParameterLabel::Offsets((a, b)) =
        sig.parameters[s.active_parameter as usize].label
    else {
        panic!("offsets expected")
    };
    let label16: Vec<u16> = sig.label.encode_utf16().collect();
    assert_eq!(String::from_utf16(&label16[a as usize..b as usize]).unwrap(), "licenses");
}

#[test]
fn document_highlights_links_and_selection() {
    let mut fx = Fx::new("ws-multilang").warm();
    let text = "X = 1\nY = X + X\n";
    let d = doc_with("a/defs.bzl", text);
    let hs = document_highlights(&mut fx.p, &d, Position::new(0, 0));
    let kinds: Vec<&str> = hs.iter().map(|h| h.kind.as_str()).collect();
    assert_eq!(kinds, ["write", "read", "read"]);
    let d = fx.doc("python/BUILD");
    let links = document_links(&mut fx.p, &d);
    assert!(links.iter().any(|l| l.target == "/project/python/lib.py" && range_text(&d.text, l.range) == "lib.py"));
    let sel = selection_ranges(&mut fx.p, &d, pos(&d.text, "lib.py", 1));
    assert!(sel.len() >= 3);
    assert_eq!(range_text(&d.text, sel[0]), "lib.py");
}

// ---------------------------------------------------------------------------------------------- diagnostics, fixes

#[test]
fn diagnostics_after_the_warm_up() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let text = "load(\"//python/rules:rules.bzl\", \"nope\")\n\nfoo(name = \"x\")\n";
    let d = doc_with("python/x/BUILD", text);
    let ds = diagnostics(&mut fx.p, &d);
    let codes: Vec<&str> = ds.iter().filter_map(|x| x.code.as_deref()).collect();
    assert!(codes.contains(&"unresolved-load-symbol"), "{ds:?}");
    assert!(codes.contains(&"undefined-variable"), "{ds:?}");
    let un = ds.iter().find(|x| x.code.as_deref() == Some("undefined-variable")).unwrap();
    assert_eq!(range_text(text, un.range), "foo");
    assert_eq!(un.severity, Severity::Error);
    // The fixture files themselves are clean of errors.
    for rel in ["python/BUILD", "python/main/BUILD", "python/generated/BUILD", "java/BUILD"] {
        let d = fx.doc(rel);
        let errors: Vec<_> = diagnostics(&mut fx.p, &d).into_iter().filter(|x| x.severity == Severity::Error).collect();
        assert!(errors.is_empty(), "{rel}: {errors:?}");
    }
}

#[test]
fn syntax_errors_are_reported() {
    let mut fx = Fx::new("");
    let text = "x = (\n";
    let d = doc_with("a.bzl", text);
    let ds = diagnostics(&mut fx.p, &d);
    assert!(ds.iter().any(|x| x.code.as_deref() == Some("syntax") && x.severity == Severity::Error), "{ds:?}");
}

#[test]
fn glob_empty_and_its_fix() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let text = "filegroup(\n    name = \"g\",\n    srcs = glob([\"*.nothing\"], allow_empty = False),\n)\n";
    let d = doc_with("python/BUILD", text);
    let ds = diagnostics(&mut fx.p, &d);
    let g = ds.iter().find(|x| x.code.as_deref() == Some("glob-empty")).expect("glob-empty");
    let actions = code_actions(&mut fx.p, &d, g.range);
    assert!(!actions.is_empty(), "{actions:?}");
    let a = &actions[0];
    assert_eq!(a.kind.as_deref(), Some("quickfix"));
    assert_eq!(a.edits[0].0, "/project/python/BUILD");
    assert!(!a.edits[0].1.is_empty());
    let resolved = resolve_code_action(&mut fx.p, &d, a.clone()).unwrap();
    assert_eq!(&resolved, a);
}

// ------------------------------------------------------------------------------------- semantic tokens, injections

#[test]
fn semantic_tokens_use_sdk_enums_one_line_each() {
    use openidea_plugin::semantic_tokens::{TokenKind, TokenModifier};
    let mut fx = Fx::new("").builtins();
    let text = "load(\":defs.bzl\", \"my_macro\")\n\ncc_library(name = \"x\")\nmy_macro(name = \"y\")\n";
    let d = doc_with("a/BUILD", text);
    let toks = semantic_tokens(&mut fx.p, &d);
    let find = |s: &str| toks.iter().find(|t| range_text(text, t.range) == s && t.range.start.line > 0).unwrap();
    let cc = find("cc_library");
    assert_eq!((cc.kind, cc.modifiers.as_slice()), (TokenKind::Function, &[TokenModifier::DefaultLibrary][..]));
    assert_eq!(find("my_macro").kind, TokenKind::Macro);
    assert!(toks.iter().any(|t| t.kind == TokenKind::Parameter && range_text(text, t.range).starts_with("name")));
    assert!(toks.iter().all(|t| t.range.start.line == t.range.end.line));
}

#[test]
fn genrule_commands_are_shell_injections() {
    let mut fx = Fx::new("");
    let text = "genrule(\n    name = \"g\",\n    outs = [\"o\"],\n    cmd = \"echo hi > $@\",\n)\n";
    let d = doc_with("a/BUILD", text);
    let inj = injections(&mut fx.p, &d);
    assert_eq!(inj.len(), 1);
    assert_eq!(inj[0].language, "shellscript");
    assert_eq!(range_text(text, inj[0].range), "echo hi > $@");
}

// -------------------------------------------------------------------------------------------------------- rename

fn apply(text: &str, edits: &[TextEdit]) -> String {
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let mut es: Vec<(TextRange, &str)> = edits.iter().map(|e| (t.text_range(e.range), e.text.as_str())).collect();
    es.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = text.to_string();
    for (r, s) in es {
        out.replace_range(r.as_usize(), s);
    }
    out
}

#[test]
fn rename_a_local_variable() {
    let mut fx = Fx::new("").warm();
    let text = "def f(a):\n    b = a\n    return b\n";
    let d = doc_with("defs.bzl", text);
    let at = pos(text, "b = a", 0);
    let prep = prepare_rename(&mut fx.p, &d, at).unwrap();
    assert_eq!(prep.placeholder.as_deref(), Some("b"));
    let edits = rename(&mut fx.p, &d, at, "c").unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(apply(text, &edits[0].1), "def f(a):\n    c = a\n    return c\n");
    assert!(matches!(rename(&mut fx.p, &d, at, "not valid"), Err(Error::Invalid(_))));
    assert!(prepare_rename(&mut fx.p, &d, Position::new(0, 0)).is_none(), "`def` keyword");
}

/// The provider's rename with the cross-file search (what it answers when the host's index does not cover the
/// project, [`host_index_covers`]).
fn rename_across_files(
    p: &mut Gleisdreieck,
    d: &Document,
    at: Position,
    new_name: &str,
) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
    with_world(p, d, Budget::LONG, |e, w, fs| super::rename::rename(e, w, fs, &d.path, at, new_name, true))
}

#[test]
fn with_the_host_index_covering_the_project_rename_answers_in_file_edits_only() {
    let mut fx = Fx::new("ws-multilang").warm();
    assert!(host_index_covers(&fx.p, "/project"), "a small, fully globbed project");
    let d = fx.doc("python/libs/my_lib/BUILD");
    let at = pos(&d.text, "\"my_lib\"", 2);
    let out = rename(&mut fx.p, &d, at, "my_lib_renamed").unwrap();
    let files: Vec<&str> = out.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(files, ["/project/python/libs/my_lib/BUILD"], "the host renames the other files from its index");
}

#[test]
fn rename_a_build_target_updates_labels_in_other_files() {
    let mut fx = Fx::new("ws-multilang").warm();
    let d = fx.doc("python/libs/my_lib/BUILD");
    let at = pos(&d.text, "\"my_lib\"", 2);
    assert_eq!(prepare_rename(&mut fx.p, &d, at).unwrap().placeholder.as_deref(), Some("my_lib"));
    let user =
        "py_binary(\n    name = \"u\",\n    deps = [\"//python/libs/my_lib\", \"//python/libs/my_lib:my_lib\"],\n)\n";
    fx.add("python/user/BUILD", user);
    let out = rename_across_files(&mut fx.p, &d, at, "my_lib_renamed").unwrap();
    let by: BTreeMap<&str, &Vec<TextEdit>> = out.iter().map(|(p, e)| (p.as_str(), e)).collect();
    assert!(apply(&d.text, by["/project/python/libs/my_lib/BUILD"]).contains("name = \"my_lib_renamed\""));
    let other = apply(user, by["/project/python/user/BUILD"]);
    assert_eq!(
        other,
        "py_binary(\n    name = \"u\",\n    deps = [\"//python/libs/my_lib:my_lib_renamed\", \"//python/libs/my_lib:my_lib_renamed\"],\n)\n"
    );
    // my_lib2 depends on my_lib through the implicit form.
    assert!(
        apply(&fx.files["python/libs/my_lib2/BUILD"], by["/project/python/libs/my_lib2/BUILD"])
            .contains("deps = [\"//python/libs/my_lib:my_lib_renamed\"]")
    );
}

#[test]
fn rename_a_bzl_symbol_updates_its_loaders() {
    let mut fx = Fx::new("ws-multilang").warm();
    let d = fx.doc("python/rules/rules.bzl");
    let at = pos(&d.text, "test_codegen_files_py = ", 0);
    let out = rename_across_files(&mut fx.p, &d, at, "codegen_files").unwrap();
    let by: BTreeMap<&str, &Vec<TextEdit>> = out.iter().map(|(p, e)| (p.as_str(), e)).collect();
    let loader = &fx.files["python/generated/BUILD"];
    let new_loader = apply(loader, by["/project/python/generated/BUILD"]);
    assert!(
        new_loader.starts_with(
            "load(\"//python/rules:rules.bzl\", \"test_codegen_directory_py\", test_codegen_files_py = \"codegen_files\")"
        ),
        "{new_loader}"
    );
    assert!(apply(&d.text, by["/project/python/rules/rules.bzl"]).contains("codegen_files = "));
}

// -------------------------------------------------------------------------------------------------------- indexer

fn index_doc(path: &str, text: &str) -> indexing::Document {
    indexing::Document { path: path.into(), text: text.into(), symbols: Vec::new() }
}

#[test]
fn the_indexer_keys_targets_files_and_symbols() {
    let mut fx = Fx::new("ws-multilang");
    fx.add("python/generated/BUILD.bazel", &fx.files["python/generated/BUILD"].clone());
    // The BUILD index is loaded by the first indexer call (no warm-up yet).
    let text = fx.files["python/generated/BUILD.bazel"].clone();
    let e = index(&mut fx.p, &index_doc("/project/python/generated/BUILD.bazel", &text));
    let defs: Vec<&str> = e.definitions.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(defs, ["@@//python/generated:generated_directory_lib", "@@//python/generated:generated_files_lib"]);
    let refs: Vec<&str> = e.references.iter().map(|a| a.key.as_str()).collect();
    assert!(refs.contains(&"@@//python/rules:rules.bzl"), "{refs:?}");
    assert!(refs.contains(&"@@//python/rules:rules.bzl#test_codegen_files_py"), "{refs:?}");
    let name = e.definitions.iter().find(|a| a.key.ends_with(":generated_files_lib")).unwrap();
    assert_eq!(range_text(&text, name.range), "generated_files_lib");

    let rules = fx.files["python/rules/rules.bzl"].clone();
    let e = index(&mut fx.p, &index_doc("/project/python/rules/rules.bzl", &rules));
    let defs: Vec<&str> = e.definitions.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(defs[0], "@@//python/rules:rules.bzl");
    assert!(defs.contains(&"@@//python/rules:rules.bzl#test_codegen_files_py"), "{defs:?}");
    // Extensionless BUILD files are indexed since API 1.24 (`filenames`); files outside every project are not.
    let e = index(&mut fx.p, &index_doc("/project/python/BUILD", "x(name = \"y\")"));
    assert_eq!(e.definitions.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["@@//python:y"]);
    let e = index(&mut fx.p, &index_doc("/project/WORKSPACE", "load(\"//python/rules:rules.bzl\", \"x\")\n"));
    assert!(e.references.iter().any(|a| a.key == "@@//python/rules:rules.bzl"), "{:?}", e.references);
    // A .bazelrc: config declarations and uses.
    let rc = "build:ci --jobs=4\ntest --config=ci\n";
    let e = crate::editor::index(&mut fx.p, &index_doc("/project/.bazelrc", rc));
    assert_eq!(e.definitions.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["bazelrc-config:ci"]);
    assert_eq!(e.references.iter().map(|a| range_text(rc, a.range)).collect::<Vec<_>>(), ["ci"]);
    assert!(index(&mut fx.p, &index_doc("/project/notes/BUILD.md", "x")).definitions.is_empty());
    assert!(index(&mut fx.p, &index_doc("/elsewhere/a.bzl", "X = 1")).definitions.is_empty());
}

// ------------------------------------------------------------------------------------------------------- events

#[test]
fn files_changed_invalidates_parsed_files_and_the_build_index() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let text = "load(\"//python/rules:rules.bzl\", \"new_symbol\")\n";
    let d = doc_with("python/x/BUILD", text);
    let has_unresolved =
        |fx: &mut Fx| diagnostics(&mut fx.p, &d).iter().any(|x| x.code.as_deref() == Some("unresolved-load-symbol"));
    assert!(has_unresolved(&mut fx));
    let rules = format!("{}\nnew_symbol = 1\n", fx.files["python/rules/rules.bzl"]);
    fx.add("python/rules/rules.bzl", &rules);
    assert!(has_unresolved(&mut fx), "still cached");
    let fc = FilesChanged {
        project: Some(ROOT.into()),
        generation: Some(7),
        created: vec!["/project/python/x/BUILD".into()],
        modified: vec!["python/rules/rules.bzl".into()],
        removed: vec!["/project/python/main/BUILD".into()],
    };
    crate::editor::on_files_changed(&mut fx.p, &fc);
    assert!(!has_unresolved(&mut fx));
    let r = fx.p.build_index.get(ROOT).unwrap();
    assert_eq!(r.build_file_in("/project/python/x").1, Some("BUILD"));
    assert_eq!(r.build_file_in("/project/python/main").0, crate::buildindex::Known::No);
}

// ------------------------------------------------------------------------------------------------------ commands

#[test]
fn project_view_directory_commands_edit_the_active_view() {
    let mut fx = Fx::new("ws-multilang");
    let ctx = fx.mock.invocation();
    fx.mock.select_paths(&["/project/java"]);
    let r = crate::editor::run_command(&mut fx.p, "pv-exclude-dir", &ctx, None).unwrap();
    assert_eq!(r.as_deref(), Some(".bazelproject"));
    let ctx = fx.mock.invocation();
    let view = openidea_plugin::host::invoking_project().unwrap().read_file(".bazelproject").unwrap();
    assert!(view.contains("-java"), "{view}");
    // Excluding again changes nothing and says so.
    let r = crate::editor::run_command(&mut fx.p, "pv-exclude-dir", &ctx, None).unwrap();
    assert_eq!(r, None);
    assert!(fx.mock.notifications().iter().any(|n| n.body.contains("already excluded")));
    let r = crate::editor::run_command(&mut fx.p, "pv-add-dir", &ctx, None).unwrap();
    assert!(r.is_some());
    assert!(matches!(crate::editor::run_command(&mut fx.p, "pv-nope", &ctx, None), Err(Error::NotFound(_))));
}

#[test]
fn new_package_creates_a_build_file() {
    let mut fx = Fx::new("ws-multilang");
    fx.mock.select_paths(&["/project/python"]);
    fx.mock.answer_next_prompt(Some(&["newpkg/sub"]));
    let ctx = fx.mock.invocation();
    let r = crate::editor::run_command(&mut fx.p, "new-package", &ctx, None).unwrap();
    assert_eq!(r.as_deref(), Some("/project/python/newpkg/sub/BUILD.bazel"));
    let project = openidea_plugin::host::invoking_project().unwrap();
    assert_eq!(project.read_file("python/newpkg/sub/BUILD.bazel").unwrap(), "");
    // An existing package is refused.
    fx.mock.answer_next_prompt(Some(&["libs/my_lib"]));
    let r = crate::editor::run_command(&mut fx.p, "new-package", &ctx, None).unwrap();
    assert_eq!(r, None);
    // Dismissed prompt.
    fx.mock.answer_next_prompt(None);
    assert_eq!(crate::editor::run_command(&mut fx.p, "new-package", &ctx, None).unwrap(), None);
}

// ---------------------------------------------------------------------------------------- robustness and timing

fn sample_documents() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let editor = fixtures_dir().join("editor/starlark");
    for name in ["broken.bzl", "cc.BUILD", "defs.bzl"] {
        let text = std::fs::read_to_string(editor.join(name)).unwrap();
        let rel = if name == "cc.BUILD" { "cc/BUILD".to_string() } else { format!("cc/{name}") };
        out.push((rel, text));
    }
    let mut files = BTreeMap::new();
    let mut dirs = Vec::new();
    load_dir(&fixtures_dir().join("ws-multilang"), "", &mut files, &mut dirs);
    for (rel, text) in files {
        let name = gd_core::paths::file_name(&rel);
        if name == "BUILD" || name.ends_with(".bazel") || name.ends_with(".bzl") {
            out.push((rel, text));
        }
    }
    out
}

/// Runs every provider at a few positions; returns nothing (panics are the failure).
fn exercise(p: &mut Gleisdreieck, rel: &str, text: &str, version: u64) {
    let mut d = doc_with(rel, text);
    d.version = version;
    let li = LineIndex::new(text);
    let t = Text::new(text, &li);
    let _ = highlights(p, text);
    let _ = outline(p, text);
    let _ = folding(p, text);
    let _ = diagnostics(p, &d);
    let _ = semantic_tokens(p, &d);
    let _ = document_links(p, &d);
    let _ = injections(p, &d);
    let len = text.len() as u32;
    for off in [0, len / 3, len / 2, len.saturating_sub(1), len] {
        let at = t.position(off);
        let _ = completion(p, &d, at, None);
        let _ = hover(p, &d, at);
        let _ = definition(p, &d, at);
        let _ = signature_help(p, &d, at);
        let _ = document_highlights(p, &d, at);
        let _ = selection_ranges(p, &d, at);
        let _ = prepare_rename(p, &d, at);
        let _ = code_actions(p, &d, Range::new(at, t.position(len)));
    }
}

#[test]
fn mutated_documents_never_panic() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let mut version = 1;
    for (i, (rel, text)) in sample_documents().into_iter().enumerate() {
        for m in testutil::mutate(&text, 0x5eed + i as u64, 40) {
            version += 1;
            exercise(&mut fx.p, &rel, &m, version);
            let _ = index(&mut fx.p, &index_doc(&format!("{ROOT}/{rel}.bzl"), &m));
        }
    }
    // Positions past the end and on missing lines clamp.
    let d = doc_with("x.bzl", "x = 1");
    let _ = completion(&mut fx.p, &d, Position::new(99, 99), None);
    let _ = rename(&mut fx.p, &d, Position::new(99, 99), "y");
}

/// §5.3 acceptance 3 (13a): each provider call < 10 ms native release on the fixtures (3× asserted).
#[test]
#[ignore]
fn perf_providers_on_fixtures() {
    let mut fx = Fx::new("ws-multilang").warm().builtins();
    let docs = sample_documents();
    // Warm the world caches (other files read through the per-call budget).
    for _ in 0..8 {
        for (rel, text) in &docs {
            exercise(&mut fx.p, rel, text, 1);
        }
    }
    let mut worst: BTreeMap<&str, (f64, String)> = BTreeMap::new();
    let mut record = |name: &'static str, rel: &str, start: std::time::Instant| {
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let e = worst.entry(name).or_insert((0.0, String::new()));
        if ms > e.0 {
            *e = (ms, rel.to_string());
        }
    };
    for (i, (rel, text)) in docs.iter().enumerate() {
        // A new version: every call below includes parsing and analysing the document once.
        let version = 100 + i as u64;
        let mut d = doc_with(rel, text);
        d.version = version;
        let li = LineIndex::new(text);
        let mid = Text::new(text, &li).position(text.len() as u32 / 2);
        macro_rules! time {
            ($name:literal, $e:expr) => {{
                fx.p.docs.forget(&d.path);
                let s = std::time::Instant::now();
                let _ = $e;
                record($name, rel, s);
            }};
        }
        time!("highlights", highlights(&mut fx.p, text));
        time!("outline", outline(&mut fx.p, &format!("{text} ")));
        time!("folding", folding(&mut fx.p, &format!("{text}  ")));
        time!("diagnostics", diagnostics(&mut fx.p, &d));
        time!("semantic_tokens", semantic_tokens(&mut fx.p, &d));
        time!("completion", completion(&mut fx.p, &d, mid, None));
        time!("hover", hover(&mut fx.p, &d, mid));
        time!("definition", definition(&mut fx.p, &d, mid));
        time!("signature_help", signature_help(&mut fx.p, &d, mid));
        time!("document_links", document_links(&mut fx.p, &d));
        time!("document_highlights", document_highlights(&mut fx.p, &d, mid));
        time!("selection_ranges", selection_ranges(&mut fx.p, &d, mid));
        time!("code_actions", code_actions(&mut fx.p, &d, Range::new(Position::new(0, 0), mid)));
        time!("injections", injections(&mut fx.p, &d));
        time!("prepare_rename", prepare_rename(&mut fx.p, &d, mid));
        time!("index", index(&mut fx.p, &index_doc(&format!("{ROOT}/{rel}.bzl"), text)));
    }
    for (name, (ms, rel)) in &worst {
        println!("perf_providers_on_fixtures: {name:<20} worst {ms:>7.3} ms ({rel})");
        assert!(*ms < 30.0, "{name} took {ms} ms on {rel} (budget 10 ms, 3x asserted)");
    }
}

// ------------------------------------------------------------------------------------------- engine target index

/// Loads `index` into the plugin's engine for `root` the way a session start does (`Engine::preload` of a committed
/// snapshot).
fn preload_index(p: &mut Gleisdreieck, root: &str, index: &gd_index::TargetIndex) {
    use gd_engine::persist::{Meta, SnapshotCommit, root_hash};
    let mut io = gd_engine::fake::FakeIo::new();
    let mut c = SnapshotCommit::new(&root_hash(root));
    c.write_shard(&mut io, "{}").unwrap();
    c.write_index(&mut io, index).unwrap();
    c.write_runconfigs(&mut io, "[]").unwrap();
    let mut meta = Meta::new(root);
    c.commit(&mut io, &mut meta, 1, gd_sync::snapshot::Outcome::Complete).unwrap();
    assert!(p.engine.preload(&mut io, root, u32::MAX));
    assert!(!p.engine.project(root).unwrap().index.targets.is_empty());
}

fn index_of(labels: &[(&str, &str, &str)]) -> gd_index::TargetIndex {
    let mut idx = gd_index::TargetIndex::default();
    for (label, kind, build_file) in labels {
        let mut t = gd_index::TargetSummary::new(label, kind, gd_index::IndexSource::Query);
        t.build_file = Some((*build_file).to_string());
        idx.targets.push(t);
    }
    idx.finish();
    idx
}

#[test]
fn targets_of_the_engine_index_are_completed_and_seed_the_build_index() {
    let mut fx = Fx::new("ws-multilang");
    let idx = index_of(&[
        ("//java:library", "java_library", "java/BUILD"),
        ("//java:test", "java_test", "java/BUILD"),
        ("//python:library", "py_library", "python/BUILD"),
    ]);
    preload_index(&mut fx.p, ROOT, &idx);
    // Before the globs ran, the warm-up's first step already knows the index's packages.
    assert!(!fx.p.build_index.warm_step(ROOT, &crate::world::NullFs, Some((ROOT, &idx))));
    assert_eq!(
        fx.p.build_index.get(ROOT).unwrap().build_file_in("/project/java"),
        (crate::buildindex::Known::Yes, Some("BUILD"))
    );
    let mut fx = fx.warm();
    let text = "java_library(\n    name = \"x\",\n    deps = [\"//ja\"],\n)\n";
    let d = doc_with("python/x/BUILD", text);
    let items = completion(&mut fx.p, &d, pos(text, "//ja", 4), None);
    assert_eq!(labels(&items), ["//java:library", "//java:test"]);
    assert_eq!(items[1].detail.as_deref(), Some("java_test"));
    // Same-package targets of the index are offered relative.
    let d = doc_with("java/BUILD", text);
    let items = completion(&mut fx.p, &d, pos(text, "[\"", 2), None);
    assert!(labels(&items).starts_with(&[":library", ":test"]), "{:?}", labels(&items));
}

fn big_build(n: usize) -> String {
    let mut s = String::from("load(\"@rules_cc//cc:defs.bzl\", \"cc_library\")\n\n");
    for i in 0..n {
        s.push_str(&format!(
            "cc_library(\n    name = \"lib{i}\",\n    srcs = [\"lib{i}.cc\"],\n    deps = [\":lib{}\"],\n)\n\n",
            i.saturating_sub(1)
        ));
        // Native rules called without load() (call validation against the builtins on every call).
        if i % 4 == 0 {
            s.push_str(&format!(
                "genrule(\n    name = \"gen{i}\",\n    srcs = [\":lib{i}\"],\n    outs = [\"gen{i}.txt\"],\n    cmd = \"cat $< > $@\",\n)\n\n"
            ));
        }
    }
    s
}

/// Large inputs: a 1 038-target (6 200-line) BUILD file (208 native `genrule`s without `load`) and a 50 000-target
/// index. Prints the per-call times;
/// asserts the hard limit of an editor call with the wasm slowdown in mind (500 ms / 5 = 100 ms native).
#[test]
#[ignore]
fn perf_providers_on_large_inputs() {
    let mut fx = Fx::new("ws-multilang");
    let labels: Vec<(String, String, String)> = (0..50_000)
        .map(|i| (format!("//pkg{}:t{i}", i / 50), "java_library".to_string(), format!("pkg{}/BUILD", i / 50)))
        .collect();
    let refs: Vec<(&str, &str, &str)> = labels.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
    preload_index(&mut fx.p, ROOT, &index_of(&refs));
    let mut fx = fx.warm().builtins();
    let text = big_build(830);
    fx.add("big/BUILD", &text);
    let d = doc_with("big/BUILD", &text);
    let li = LineIndex::new(&text);
    let mid = Text::new(&text, &li).position(text.find("\":lib400\"").unwrap() as u32 + 2);
    let mut worst = 0.0f64;
    let mut run = |name: &str, f: &mut dyn FnMut(&mut Gleisdreieck)| {
        fx.p.docs.forget(&d.path);
        let s = std::time::Instant::now();
        f(&mut fx.p);
        let ms = s.elapsed().as_secs_f64() * 1000.0;
        println!("perf_providers_on_large_inputs: {name:<20} {ms:>8.3} ms");
        worst = worst.max(ms);
    };
    run("highlights", &mut |p| drop(highlights(p, &text)));
    run("outline", &mut |p| drop(outline(p, &text)));
    run("folding", &mut |p| drop(folding(p, &format!("{text} "))));
    run("diagnostics", &mut |p| drop(diagnostics(p, &d)));
    run("semantic_tokens", &mut |p| drop(semantic_tokens(p, &d)));
    run("completion", &mut |p| drop(completion(p, &d, mid, None)));
    run("completion //pkg1", &mut |p| {
        let t = "x(deps = [\"//pkg1\"])\n";
        drop(completion(p, &doc_with("big/BUILD", t), pos(t, "//pkg1", 6), None))
    });
    run("definition", &mut |p| drop(definition(p, &d, mid)));
    run("hover", &mut |p| drop(hover(p, &d, mid)));
    run("document_links", &mut |p| drop(document_links(p, &d)));
    run("document_highlights", &mut |p| drop(document_highlights(p, &d, mid)));
    run("selection_ranges", &mut |p| drop(selection_ranges(p, &d, mid)));
    run("code_actions", &mut |p| drop(code_actions(p, &d, Range::new(Position::new(0, 0), mid))));
    run("index", &mut |p| drop(index(p, &index_doc("/project/big/BUILD.bazel", &text))));
    assert!(worst < 100.0, "worst editor call {worst} ms");
}

#[test]
fn external_repositories_are_read_with_an_fs_grant_and_answers_converge_over_calls() {
    let mock = MockHost::install().with_capabilities(&["project.read", "fs.read:/ob"]);
    mock.add_file("MODULE.bazel", "");
    mock.add_file("BUILD.bazel", "");
    mock.add_external_file("/ob/external/rules_x+/BUILD.bazel", "");
    mock.add_external_file("/ob/external/rules_x+/defs.bzl", "X = 1\n");
    let mut mapping = gd_label::RepoMapping::main_only(ROOT);
    mapping.mode = gd_label::RepoMode::Bzlmod;
    mapping.apparent_to_canonical.insert("rules_x".into(), "rules_x+".into());
    let mut p = Gleisdreieck::default();
    while !buildindex::warm(&mut p, ROOT) {}
    let text = "load(\"@rules_x//:defs.bzl\", \"X\", \"Y\")\n";
    let path = "/project/BUILD.bazel";
    let fs = crate::world::ProjectFs::of_path(path).unwrap();
    let parse = gd_starlark_syntax::parse(text);
    let a = sema::analyze(&parse, gd_starlark_syntax::FileKind::Build);
    let mut found = None;
    for call in 0..6 {
        let Gleisdreieck { docs, world_cache, build_index, .. } = &mut p;
        let facts = Facts { mapping: Some(&mapping), output_base: Some("/ob"), ..Facts::default() };
        let shared = Shared { docs, build_index, cache: world_cache, builtins: empty_builtins() };
        let w = SdkWorld::new(path, text, facts, shared, &fs, Budget::PROVIDER);
        let ds = sema::diagnostics(&parse, &a, &w);
        if let Some(d) = ds.iter().find(|d| d.code == "unresolved-load-symbol") {
            found = Some((call, text[d.range.as_usize()].to_string()));
            break;
        }
    }
    let (call, sym) = found.expect("the unresolved symbol is reported once the files are cached");
    assert!(call > 0, "a single call cannot resolve and read an external file within the budget");
    assert_eq!(sym, "\"Y\"");
    // Without the grant the external repository stays unknown: nothing is reported.
    let _mock = MockHost::install().with_capabilities(&["project.read"]);
    let mut p = Gleisdreieck::default();
    let fs = crate::world::ProjectFs::of_path(path).unwrap();
    for _ in 0..6 {
        let Gleisdreieck { docs, world_cache, build_index, .. } = &mut p;
        let facts = Facts { mapping: Some(&mapping), output_base: Some("/ob"), ..Facts::default() };
        let shared = Shared { docs, build_index, cache: world_cache, builtins: empty_builtins() };
        let w = SdkWorld::new(path, text, facts, shared, &fs, Budget::PROVIDER);
        assert!(sema::diagnostics(&parse, &a, &w).iter().all(|d| d.code != "unresolved-load-symbol"));
    }
}
