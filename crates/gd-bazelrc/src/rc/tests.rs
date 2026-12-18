#![allow(clippy::string_slice)] // test helpers slice at token boundaries

use super::*;

const TESTDATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/hirschgarten/bazelrc/testdata");

fn read(rel: &str) -> String {
    std::fs::read_to_string(format!("{TESTDATA}/{rel}")).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn apply(text: &str, edits: &[Edit]) -> String {
    let mut edits = edits.to_vec();
    edits.sort_by_key(|e| std::cmp::Reverse(e.range.start));
    let mut s = text.to_string();
    for e in edits {
        s.replace_range(e.range.start as usize..e.range.end as usize, &e.text);
    }
    s
}

/// hirschgarten `pluginTests/testData/bazelrc/parser/*`: our tree prints exactly like the PSI dump.
#[test]
fn hirschgarten_parser_goldens() {
    for name in ["Basic", "Continuations", "Imports", "Quoting", "ValueWithQuoteString"] {
        // ParsingTestCase loads the input trimmed.
        let input = read(&format!("parser/{name}.bazelrc")).trim().to_string();
        let expected = read(&format!("parser/{name}.txt"));
        assert_eq!(debug_tree(&input), expected.trim_end(), "parser/{name}");
    }
}

#[test]
fn parse_model_basic() {
    let rc = parse(&read("parser/Basic.bazelrc"));
    assert!(rc.errors.is_empty());
    assert_eq!(rc.lines.len(), 14);
    let l = &rc.lines[1];
    assert_eq!(l.command, "build");
    assert_eq!(l.config, None);
    assert_eq!(l.flags.len(), 1);
    assert_eq!(l.flags[0].name, "--protocopt");
    assert_eq!(l.flags[0].value.as_deref(), Some("--fatal_warnings"));
    let l = &rc.lines[3];
    assert_eq!((l.command.as_str(), l.config.as_deref()), ("build", Some("batch")));
    assert_eq!(l.flags[0].value.as_deref(), Some("-stderra"));
    let last = &rc.lines[13];
    assert_eq!((last.command.as_str(), last.config.as_deref()), ("unknown", Some("config")));
    assert_eq!(last.flags[0].name, "");
    assert_eq!(last.flags[0].value.as_deref(), Some("flag"));
    assert_eq!(declared_configs(&rc), vec!["batch".to_string(), "config".to_string()]);
}

#[test]
fn parse_model_continuations_and_quotes() {
    let rc = parse(&read("parser/Continuations.bazelrc"));
    assert_eq!(rc.lines.len(), 3);
    let names: Vec<&str> = rc.lines[1].flags.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["--flag_a", "--flag_b", "--flag_c", "--flag_d"]);
    assert_eq!(rc.lines[1].flags[2].value.as_deref(), Some("asdfa"));
    let rc = parse(&read("parser/ValueWithQuoteString.bazelrc"));
    assert_eq!(rc.lines[0].flags[0].value.as_deref(), Some("ij_product=\"intellij-2025.1\""));
    let rc = parse(&read("parser/Quoting.bazelrc"));
    let cmds: Vec<(&str, Option<&str>)> = rc.lines.iter().map(|l| (l.command.as_str(), l.config.as_deref())).collect();
    assert_eq!(
        cmds,
        [
            ("common", None),
            ("build --protocopt=--fatal_warnings", None),
            ("build", None),
            ("build", Some("batch")),
            ("build", Some("batch")),
            ("query", Some("batch --noshow_progress")),
            ("clean ", Some(" b at ch")),
        ]
    );
}

#[test]
fn imports_and_targets() {
    let text = read("parser/Imports.bazelrc");
    let rc = parse(&text);
    assert_eq!(rc.imports.len(), 4);
    assert!(!rc.imports[0].optional && rc.imports[2].optional);
    assert_eq!(rc.imports[0].path, "%workspace%/needed.bazelrc");
    assert_eq!(&text[rc.imports[0].range.start as usize..rc.imports[0].range.end as usize], rc.imports[0].path);
    let msgs: Vec<&str> = rc.errors.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(msgs, ["Unexpected import path"; 3]);
    let targets = import_targets(&rc, "/ws/tools", "/ws");
    assert_eq!(targets[0].1, "/ws/needed.bazelrc");
    assert_eq!(targets[2].1, "/ws/.engflow.bazelrc");
    let rc = parse("import ../a.rc\ntry-import \"/abs/b.rc\"\nimport\n");
    let t: Vec<String> = import_targets(&rc, "/ws/tools", "/ws").into_iter().map(|(_, p)| p).collect();
    assert_eq!(t, ["/ws/a.rc", "/abs/b.rc"]);
    assert_eq!(rc.errors.len(), 1);
    assert_eq!(rc.errors[0].message, "Import path expected");
}

#[derive(Debug, PartialEq)]
struct Expected {
    range: TextRange,
    severity: Severity,
    message: String,
}

/// Strips `<info descr="…">…</info>` (and warning/weak_warning/error) markup.
fn strip_markup(marked: &str) -> (String, Vec<Expected>) {
    let mut out = String::new();
    let mut expected = Vec::new();
    let mut rest = marked;
    let mut open: Vec<(usize, Severity, String)> = Vec::new();
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('<') {
            if let Some(close) = r.strip_prefix('/') {
                let end = close.find('>').unwrap();
                let (start, severity, message) = open.pop().unwrap();
                expected.push(Expected { range: TextRange::new(start as u32, out.len() as u32), severity, message });
                rest = &close[end + 1..];
                continue;
            }
            let tag_end = r.find(' ').unwrap_or(0);
            let tag = &r[..tag_end];
            let severity = match tag {
                "info" => Some(Severity::Info),
                "warning" => Some(Severity::Warning),
                "weak_warning" => Some(Severity::Info),
                "error" => Some(Severity::Error),
                _ => None,
            };
            if let Some(severity) = severity {
                let d = r.find("descr=\"").unwrap() + 7;
                let dend = d + r[d..].find('"').unwrap();
                let message = r[d..dend].to_string();
                let gt = dend + r[dend..].find('>').unwrap();
                open.push((out.len(), severity, message));
                rest = &r[gt + 1..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    (out, expected)
}

/// hirschgarten `BazelrcAnnotationTest` (`testData/bazelrc/annotation/*.bazelrc`, `checkHighlighting(true, true, true)`).
#[test]
fn hirschgarten_annotation_testdata() {
    for name in ["LabelFlagsTestData", "OldFlagsTestData", "TargetFlagsTestData"] {
        let (text, expected) = strip_markup(&read(&format!("annotation/{name}.bazelrc")));
        let actual: Vec<Expected> = diagnostics(&parse(&text))
            .into_iter()
            .map(|d| Expected { range: d.range, severity: d.severity, message: d.message })
            .collect();
        assert_eq!(actual, expected, "{name}");
    }
}

/// hirschgarten `BazelrcQuickFixTest`.
#[test]
fn hirschgarten_quickfix_testdata() {
    for (name, title) in [
        ("DeleteNoOpFlag", "Delete NO_OP flag use"),
        ("ReplaceDeprecatedFlag", "Replace with incompatible_allow_tags_propagation variant"),
        ("ReplaceNegatedDeprecatedFlag", "Replace with incompatible_allow_tags_propagation variant"),
    ] {
        let marked = read(&format!("quickfix/{name}.bazelrc"));
        let caret = marked.find("<caret>").unwrap() as u32;
        let text = marked.replace("<caret>", "");
        let fixes = code_actions(&text, TextRange::new(caret, caret));
        let fix = fixes.iter().find(|f| f.title == title).unwrap_or_else(|| panic!("{name}: {fixes:?}"));
        assert_eq!(apply(&text, &fix.edits), read(&format!("quickfix/{name}Result.bazelrc")), "{name}");
    }
}

#[test]
fn diagnostics_kinds() {
    let text = "build --nosuch_flag_xyz --announce --keep_going --autodetect_server_javabase\nstartup --watchfs\nbuild --watchfs\n\
                common --//my:setting=1 -c opt --experimental_allow_tags_propagation\nbuild:x --";
    let rc = parse(text);
    let ds = diagnostics(&rc);
    let got: Vec<(&str, &str)> =
        ds.iter().map(|d| (&text[d.range.start as usize..d.range.end as usize], d.code.as_str())).collect();
    assert!(got.contains(&("--nosuch_flag_xyz", codes::UNKNOWN_FLAG)), "{got:?}");
    assert!(got.contains(&("--announce", codes::NOOP_FLAG)), "{got:?}");
    assert!(got.contains(&("--autodetect_server_javabase", codes::FLAG_NOT_APPLICABLE)), "{got:?}");
    assert!(got.contains(&("--experimental_allow_tags_propagation", codes::OLD_FLAG_NAME)), "{got:?}");
    assert!(!got.iter().any(|(t, _)| *t == "--keep_going" || *t == "--//my:setting" || *t == "-c" || *t == "--"));
    // watchfs is deprecated only as a startup option
    let watch: Vec<&str> = got.iter().filter(|(t, _)| *t == "--watchfs").map(|(_, c)| *c).collect();
    assert!(watch.contains(&codes::DEPRECATED_FLAG), "{got:?}");
    let startup_watchfs = text.find("startup --watchfs").unwrap() as u32 + 8;
    let deprecated: Vec<u32> = ds.iter().filter(|d| d.code == codes::DEPRECATED_FLAG).map(|d| d.range.start).collect();
    assert_eq!(deprecated, [startup_watchfs], "{ds:?}");
    let noop = ds.iter().find(|d| d.code == codes::NOOP_FLAG).unwrap();
    assert!(noop.unnecessary && noop.fixes.len() == 1);
}

#[test]
fn hidden_flag_is_undocumented() {
    let hidden = crate::flags::all().iter().find(|f| f.is_hidden() && !f.is_no_op() && !f.commands.is_empty()).unwrap();
    let text = format!("{} --{}", hidden.commands[0], hidden.name);
    let ds = diagnostics(&parse(&text));
    assert_eq!(ds.len(), 1);
    assert_eq!(ds[0].code, codes::UNDOCUMENTED_FLAG);
}

fn labels(c: &[CompletionCandidate]) -> Vec<&str> {
    c.iter().map(|c| c.label.as_str()).collect()
}

/// hirschgarten `BazelrcCommandCompletionTest`, `BazelrcImportsCompletionTest`, `BazelrcConfigCompletionTest`,
/// `BazelrcFlagCompletionTest`.
#[test]
fn completion_contexts() {
    for (text, off) in [("", 0), ("in", 2), ("\"", 1), ("''", 1), ("build --x\nim", 12)] {
        let c = completions(text, off, &[]);
        let l = labels(&c);
        for (cmd, _) in COMMANDS {
            assert!(l.contains(cmd), "{text:?}: {cmd}");
        }
        assert!(l.contains(&"import") && l.contains(&"try-import"), "{text:?}");
    }
    let c = completions("\"", 1, &[]);
    assert_eq!(c[0].replace, Some(TextRange::new(1, 1)));

    let t = "info flag\ncommon flag\ndebug flag\n\ninfo: flag";
    assert!(completions(t, t.len() as u32 - 5, &[]).is_empty());
    let t = "info:config1 flag\ncommon:config1 flag\ndebug:config2 flag\n\ninfo: flag";
    assert_eq!(labels(&completions(t, t.len() as u32 - 5, &[])), ["config1", "config2"]);
    let t = "import .immediate.bazelrc\n\ninfo:";
    assert_eq!(
        labels(&completions(t, t.len() as u32, &["immediate".into(), "deep-config".into()])),
        ["deep-config", "immediate"]
    );

    let c = completions("common ", 7, &[]);
    assert!(!c.is_empty());
    let l = labels(&c);
    for want in ["--action_cache", "--noaction_cache", "--cache_test_results", "--nocache_test_results"] {
        assert!(l.contains(&want), "{want}");
    }
    assert!(!l.contains(&"--experimental_allow_unresolved_symlinks"), "old names are not offered");
    assert!(!l.contains(&"--announce"), "no-op flags are not offered");
    assert!(!completions("common asdfa", 7, &[]).is_empty());
    let l2 = completions("startup ", 8, &[]);
    let l = labels(&l2);
    assert!(l.contains(&"--install_base") && l.contains(&"--workspace_rc"));
    assert!(!l.contains(&"--inject_repository") && !l.contains(&"--experimental_explicit_aspects"));
    let c = completions("build --compilation_mode=o", 26, &[]);
    assert_eq!(labels(&c), ["fastbuild", "dbg", "opt"]);
    assert_eq!(c[0].replace, Some(TextRange::new(25, 26)));
    assert!(completions("build //foo", 11, &[]).is_empty());
    assert!(completions("import foo", 10, &[]).is_empty());
    // inside comments: nothing
    assert!(completions("build --a # x ", 14, &[]).is_empty());
    assert!(completions("# bu", 4, &[]).is_empty());
    assert!(completions("#", 1, &[]).is_empty());
}

#[test]
fn hover_on_flag_and_command() {
    let text = "build --keep_going";
    let h = hover(text, 9).unwrap();
    assert!(h.markdown.starts_with("**[no]keep_going**"));
    assert_eq!(h.range, Some(TextRange::new(6, 18)));
    let h = hover(text, 2).unwrap();
    assert!(h.markdown.contains("Builds the specified targets."));
    assert!(hover("build //x", 7).is_none());
    assert!(hover("try-import x", 1).unwrap().markdown.contains("optional"));
}

#[test]
fn highlight_kinds() {
    let text = "# c\nbuild:opt --foo=bar //x\nimport a";
    let h = highlights(text);
    let kinds: Vec<(&str, &str)> = h.iter().map(|(r, k)| (&text[r.start as usize..r.end as usize], *k)).collect();
    assert_eq!(
        kinds,
        [
            ("# c", "comment"),
            ("build", "keyword"),
            (":", "punctuation"),
            ("opt", "label"),
            ("--foo", "attribute"),
            ("=", "operator"),
            ("bar", "string"),
            ("//x", "string"),
            ("import", "keyword"),
            ("a", "string"),
        ]
    );
}

#[test]
fn mutation_robustness() {
    let mut inputs: Vec<String> = ["Basic", "Continuations", "Imports", "Quoting", "ValueWithQuoteString"]
        .iter()
        .map(|n| read(&format!("parser/{n}.bazelrc")))
        .collect();
    inputs.push("build \"--a=b c\" '--d' \\\r\n  --e=\"x\\\"y\" # c\n'".to_string());
    for (k, input) in inputs.iter().enumerate() {
        for (j, m) in gd_core::testutil::mutate(input, k as u64 * 7919 + 1, 60).iter().enumerate() {
            let rc = parse(m);
            let ds = diagnostics(&rc);
            for d in &ds {
                assert!(d.range.start <= d.range.end && d.range.end as usize <= m.len(), "{k}/{j}");
            }
            for (r, _) in highlights(m) {
                assert!(r.end as usize <= m.len());
            }
            let tree = parse_tree(m);
            assert_eq!(tree.tree.tokens().len(), tree.tokens.len(), "every token is in the tree");
            for off in [0, m.len() / 3, m.len() / 2, m.len()] {
                let off = off as u32;
                let _ = completions(m, off, &[]);
                let _ = hover(m, off);
                let _ = code_actions(m, TextRange::new(0, off));
            }
            let (defs, refs) = index_edges(&rc, m);
            for (_, r) in defs.iter().chain(&refs) {
                assert!(r.start <= r.end && r.end as usize <= m.len(), "{k}/{j}");
            }
        }
    }
}

#[test]
fn index_edges_declare_configs_and_reference_them() {
    let text = "build:ci --jobs=8\ntest:ci --config=remote\nbuild --config ci\nbuild:'q x' --config=\"ci\"\n";
    let rc = parse(text);
    let (defs, refs) = index_edges(&rc, text);
    let at = |r: TextRange| &text[r.start as usize..r.end as usize];
    let d: Vec<(&str, &str)> = defs.iter().map(|(k, r)| (k.as_str(), at(*r))).collect();
    assert_eq!(d, [("bazelrc-config:ci", "ci"), ("bazelrc-config:ci", "ci")]);
    let r: Vec<(&str, &str)> = refs.iter().map(|(k, r)| (k.as_str(), at(*r))).collect();
    assert_eq!(r, [("bazelrc-config:remote", "remote"), ("bazelrc-config:ci", "ci")]);
}
