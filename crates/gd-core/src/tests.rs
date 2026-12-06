use super::*;

// ---------------------------------------------------------------- TextRange

#[test]
fn text_range_basics() {
    let r = TextRange::new(3, 7);
    assert_eq!(r.len(), 4);
    assert!(!r.is_empty());
    assert!(r.contains(3) && r.contains(6) && !r.contains(7) && !r.contains(2));
    assert!(r.contains_inclusive(7) && !r.contains_inclusive(8));
    assert_eq!(r.cover(TextRange::new(1, 4)), TextRange::new(1, 7));
    assert_eq!(TextRange::new(7, 3), TextRange::new(3, 7), "inverted bounds are swapped");
    assert!(TextRange::empty(5).is_empty());
    assert!(r.contains_range(TextRange::new(4, 7)) && !r.contains_range(TextRange::new(2, 4)));
    assert_eq!(TextRange { start: 5, end: 2 }.len(), 0);
    let json = serde_json::to_string(&r).unwrap();
    assert_eq!(json, r#"{"start":3,"end":7}"#);
    assert_eq!(serde_json::from_str::<TextRange>(&json).unwrap(), r);
}

// ---------------------------------------------------------------- LineIndex

#[test]
fn line_index_empty_text() {
    let li = LineIndex::new("");
    assert_eq!(li.line_count(), 1);
    assert_eq!(li.line_of(0), 0);
    assert_eq!(li.line_of(10), 0);
    assert_eq!(li.to_pos16("", 5), Pos16 { line: 0, character: 0 });
    assert_eq!(li.from_pos16("", Pos16 { line: 0, character: 3 }), Some(0));
    assert_eq!(li.from_pos16("", Pos16 { line: 1, character: 0 }), None);
}

#[test]
fn line_index_lines_and_starts() {
    let text = "ab\ncd\n\nefg";
    let li = LineIndex::new(text);
    assert_eq!(li.line_count(), 4);
    assert_eq!(li.line_start(0), Some(0));
    assert_eq!(li.line_start(1), Some(3));
    assert_eq!(li.line_start(2), Some(6));
    assert_eq!(li.line_start(3), Some(7));
    assert_eq!(li.line_start(4), None);
    assert_eq!(li.line_of(2), 0, "the newline belongs to its line");
    assert_eq!(li.line_of(3), 1);
    assert_eq!(li.line_of(6), 2);
    assert_eq!(li.line_of(9), 3);
    assert_eq!(li.line_of(999), 3);
    assert_eq!(li.to_pos16(text, 8), Pos16 { line: 3, character: 1 });
    assert_eq!(li.from_pos16(text, Pos16 { line: 3, character: 1 }), Some(8));
    assert_eq!(li.from_pos16(text, Pos16 { line: 3, character: 99 }), Some(10));
    assert_eq!(LineIndex::new("x\n").line_count(), 2);
}

#[test]
fn line_index_utf16_surrogate_pairs() {
    // "a😀b": 'a' 1 byte / 1 unit, '😀' 4 bytes / 2 units, 'b' 1 byte / 1 unit.
    let text = "x\na😀b";
    let li = LineIndex::new(text);
    assert_eq!(li.to_pos16(text, 2), Pos16 { line: 1, character: 0 });
    assert_eq!(li.to_pos16(text, 3), Pos16 { line: 1, character: 1 });
    assert_eq!(li.to_pos16(text, 7), Pos16 { line: 1, character: 3 });
    assert_eq!(li.to_pos16(text, 8), Pos16 { line: 1, character: 4 });
    // Offsets inside the emoji round down to its start.
    assert_eq!(li.to_pos16(text, 5), Pos16 { line: 1, character: 1 });
    assert_eq!(li.from_pos16(text, Pos16 { line: 1, character: 1 }), Some(3));
    assert_eq!(li.from_pos16(text, Pos16 { line: 1, character: 3 }), Some(7));
    // Column inside the surrogate pair rounds down to the char start.
    assert_eq!(li.from_pos16(text, Pos16 { line: 1, character: 2 }), Some(3));
    assert_eq!(li.from_pos16(text, Pos16 { line: 1, character: 4 }), Some(8));
    // BMP non-ASCII: 'é' is 2 bytes / 1 unit.
    let t2 = "é=1";
    let l2 = LineIndex::new(t2);
    assert_eq!(l2.to_pos16(t2, 2), Pos16 { line: 0, character: 1 });
    assert_eq!(l2.from_pos16(t2, Pos16 { line: 0, character: 1 }), Some(2));
}

#[test]
fn line_index_crlf() {
    let text = "ab\r\ncd\r\n";
    let li = LineIndex::new(text);
    assert_eq!(li.line_count(), 3);
    assert_eq!(li.line_start(1), Some(4));
    assert_eq!(li.to_pos16(text, 4), Pos16 { line: 1, character: 0 });
    assert_eq!(li.to_pos16(text, 2), Pos16 { line: 0, character: 2 });
    // A column past the content clamps before "\r\n".
    assert_eq!(li.from_pos16(text, Pos16 { line: 0, character: 10 }), Some(2));
    assert_eq!(li.from_pos16(text, Pos16 { line: 1, character: 2 }), Some(6));
    assert_eq!(li.from_pos16(text, Pos16 { line: 2, character: 0 }), Some(8));
}

#[test]
fn line_index_roundtrip_on_mutations() {
    let base = "def f(x):\r\n    return \"é😀\"\n\tpass\n";
    for (i, text) in testutil::mutate(base, 7, 300).iter().enumerate() {
        let li = LineIndex::new(text);
        for (off, _) in text.char_indices() {
            let off = off as u32;
            let p = li.to_pos16(text, off);
            let back = li.from_pos16(text, p);
            // '\r' / '\n' positions clamp to the content end; everything else round-trips exactly.
            let c = text.get(off as usize..).and_then(|s| s.chars().next());
            if !matches!(c, Some('\r' | '\n')) {
                assert_eq!(back, Some(off), "mutation {i}: offset {off} in {text:?}");
            }
        }
    }
}

// ---------------------------------------------------------------- BazelVersion

#[test]
fn bazel_version_parse() {
    let v = |s| BazelVersion::parse(s);
    assert_eq!(v("8.2.0"), Some(BazelVersion::new(8, 2, 0)));
    assert_eq!(v("release 8.2.0"), Some(BazelVersion::new(8, 2, 0)));
    assert_eq!(v("  release   7.6.1\n"), Some(BazelVersion::new(7, 6, 1)));
    assert_eq!(v("9.0.0rc2"), Some(BazelVersion { major: 9, minor: 0, patch: 0, pre: Some("rc2".into()) }));
    assert_eq!(
        v("8.2.0-pre.20250101.1"),
        Some(BazelVersion { major: 8, minor: 2, patch: 0, pre: Some("pre.20250101.1".into()) })
    );
    assert_eq!(
        v("release 8.2.0-homebrew"),
        Some(BazelVersion { pre: Some("homebrew".into()), ..BazelVersion::new(8, 2, 0) })
    );
    assert_eq!(v("7.4"), Some(BazelVersion::new(7, 4, 0)));
    assert_eq!(v("11"), Some(BazelVersion::new(11, 0, 0)));
    assert_eq!(v("8.2.0 (@non-git)"), Some(BazelVersion::new(8, 2, 0)));
    assert_eq!(v("development version"), None);
    assert_eq!(v("release"), None);
    assert_eq!(v(""), None);
    assert_eq!(v("8.x"), None);
    assert_eq!(v("8.2.0.1"), None);
    assert_eq!(v("99999999999.0.0"), None, "overflow");
}

#[test]
fn bazel_version_order_and_gate() {
    let p = |s| BazelVersion::parse(s).unwrap();
    assert!(p("9.0.0rc2") < p("9.0.0"));
    assert!(p("8.10.0") > p("8.9.9"));
    assert!(p("7.5.0") < p("8.0.0"));
    assert!(p("9.0.0rc1") < p("9.0.0rc2"));
    assert!(p("8.2.0").at_least(8, 2, 0));
    assert!(p("9.0.0rc2").at_least(9, 0, 0), "pre-release ignored by the gate");
    assert!(!p("7.4.1").at_least(7, 5, 0));
    let mut vs = [p("8.2.0"), p("7.5.0"), p("9.0.0rc2"), p("9.0.0")];
    vs.sort();
    assert_eq!(vs.iter().map(ToString::to_string).collect::<Vec<_>>(), ["7.5.0", "8.2.0", "9.0.0-rc2", "9.0.0"]);
    for s in ["8.2.0", "9.0.0rc2", "8.2.0-pre.1"] {
        assert_eq!(BazelVersion::parse(&p(s).to_string()), Some(p(s)), "display round trip of {s}");
    }
    let json = serde_json::to_string(&p("9.0.0rc2")).unwrap();
    assert_eq!(serde_json::from_str::<BazelVersion>(&json).unwrap(), p("9.0.0rc2"));
}

// ---------------------------------------------------------------- paths

#[test]
fn paths_normalize_and_join() {
    use paths::*;
    assert_eq!(normalize("/a/./b/../c//d/"), "/a/c/d");
    assert_eq!(normalize("/../a"), "/a");
    assert_eq!(normalize("/"), "/");
    assert_eq!(normalize("a/../.."), "..");
    assert_eq!(normalize("../x/./y"), "../x/y");
    assert_eq!(normalize("a/.."), ".");
    assert_eq!(normalize(""), ".");
    assert_eq!(join("/ws/pkg", "sub/f.txt"), "/ws/pkg/sub/f.txt");
    assert_eq!(join("/ws/pkg", "../other"), "/ws/other");
    assert_eq!(join("/ws/pkg", "/abs"), "/abs");
    assert_eq!(join("", "x/y"), "x/y");
}

#[test]
fn paths_parent_name_root() {
    use paths::*;
    assert_eq!(parent("/a/b"), Some("/a"));
    assert_eq!(parent("/a/b/"), Some("/a"));
    assert_eq!(parent("/a"), Some("/"));
    assert_eq!(parent("/"), None);
    assert_eq!(parent("a/b"), Some("a"));
    assert_eq!(parent("a"), None);
    assert_eq!(parent(""), None);
    assert_eq!(file_name("/a/b.txt"), "b.txt");
    assert_eq!(file_name("/a/"), "a");
    assert_eq!(file_name("BUILD"), "BUILD");
    assert_eq!(file_name("/"), "");
    assert_eq!(strip_root("/ws", "/ws/a/b"), Some("a/b"));
    assert_eq!(strip_root("/ws/", "/ws/a"), Some("a"));
    assert_eq!(strip_root("/ws", "/ws"), Some(""));
    assert_eq!(strip_root("/ws", "/wsx/a"), None);
    assert_eq!(strip_root("/ws", "/other"), None);
    assert_eq!(strip_root("/", "/a"), Some("a"));
    assert!(is_within("/ws", "/ws/x") && is_within("/ws", "/ws") && !is_within("/ws", "/w"));
}

// ---------------------------------------------------------------- Vfs

#[test]
fn mem_vfs() {
    let vfs = MemVfs::new().with("/ws/BUILD", "x").with("/ws/pkg/BUILD.bazel", "y").with("/ws/pkg/sub/a.txt", "z");
    assert_eq!(vfs.read("/ws/BUILD").as_deref(), Some("x"));
    assert_eq!(vfs.read("/ws/./pkg/../BUILD").as_deref(), Some("x"));
    assert_eq!(vfs.read("/ws/missing"), None);
    assert_eq!(vfs.is_file("/ws/BUILD"), Some(true));
    assert_eq!(vfs.is_file("/ws/pkg"), Some(false));
    assert_eq!(vfs.is_dir("/ws/pkg"), Some(true));
    assert_eq!(vfs.is_dir("/"), Some(true));
    assert_eq!(vfs.is_dir("/ws/BUILD"), Some(false));
    let names: Vec<(String, bool)> = vfs.list_dir("/ws/pkg").unwrap().into_iter().map(|e| (e.name, e.is_dir)).collect();
    assert_eq!(names, [("BUILD.bazel".to_string(), false), ("sub".to_string(), true)]);
    assert_eq!(vfs.list_dir("/ws/nothing"), None);
    let mut v2 = vfs.clone();
    v2.add_dir("/ws/empty");
    assert_eq!(v2.list_dir("/ws/empty"), Some(vec![]));
    v2.remove("/ws/BUILD");
    assert_eq!(v2.is_file("/ws/BUILD"), Some(false));
}

// ---------------------------------------------------------------- hashes

#[test]
fn fnv_and_hex() {
    // Reference values of 64-bit FNV-1a.
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    assert_eq!(hex16(0), "0000000000000000");
    assert_eq!(hex16(0xaf63_dc4c_8601_ec8c), "af63dc4c8601ec8c");
    assert_eq!(hex16(u64::MAX).len(), 16);
}

// ---------------------------------------------------------------- ANSI

#[test]
fn ansi_stripping() {
    assert!(matches!(strip_ansi("plain"), Cow::Borrowed("plain")));
    assert_eq!(strip_ansi("\u{1b}[31mERROR:\u{1b}[0m x"), "ERROR: x");
    assert_eq!(strip_ansi("\u{1b}[1;32mINFO: \u{1b}[0mok"), "INFO: ok");
    assert_eq!(strip_ansi("a\u{1b}[2Kb\u{1b}[1Ac"), "abc");
    assert_eq!(strip_ansi("\u{1b}]0;title\u{7}rest"), "rest");
    assert_eq!(strip_ansi("\u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{1b}\\"), "link");
    assert_eq!(strip_ansi("\u{1b}(Bx"), "x");
    assert_eq!(strip_ansi("x\u{1b}"), "x");
    assert_eq!(strip_ansi("\u{1b}[31"), "");
    assert_eq!(strip_ansi("é\u{1b}[0m😀"), "é😀");
}

// ---------------------------------------------------------------- shell words

#[test]
fn shell_words() {
    let w = |s| split_shell_words(s).unwrap();
    assert_eq!(w(""), Vec::<String>::new());
    assert_eq!(w("  a  b\tc\n"), ["a", "b", "c"]);
    assert_eq!(w("--copt='-DX=1 2' x"), ["--copt=-DX=1 2", "x"]);
    assert_eq!(w(r#""a b" 'c d'"#), ["a b", "c d"]);
    assert_eq!(w(r#""say \"hi\" \$HOME \n""#), [r#"say "hi" $HOME \n"#]);
    assert_eq!(w(r"a\ b c\\d"), ["a b", r"c\d"]);
    assert_eq!(w("'it'\\''s'"), ["it's"]);
    assert_eq!(w("\"\" ''"), ["", ""]);
    assert_eq!(w("a\\\nb"), ["ab"]);
    assert_eq!(w("--test_filter=Foo#bar"), ["--test_filter=Foo#bar"]);
    assert!(split_shell_words("'open").is_err());
    assert!(split_shell_words("\"open").is_err());
    assert!(split_shell_words("x\\").is_err());
}

// ---------------------------------------------------------------- testutil

#[test]
fn lcg_and_mutate_are_deterministic() {
    let mut a = testutil::Lcg::new(42);
    let mut b = testutil::Lcg::new(42);
    let sa: Vec<u32> = (0..100).map(|_| a.next_u32()).collect();
    let sb: Vec<u32> = (0..100).map(|_| b.next_u32()).collect();
    assert_eq!(sa, sb);
    let mut c = testutil::Lcg::new(43);
    assert_ne!(sa, (0..100).map(|_| c.next_u32()).collect::<Vec<_>>());
    assert_eq!(testutil::Lcg::new(1).below(0), 0);

    let text = "load(\"//a:b.bzl\", \"x\")\n\ncc_library(\n    name = \"é😀\",\n)\n";
    let m1 = testutil::mutate(text, 9, 500);
    let m2 = testutil::mutate(text, 9, 500);
    assert_eq!(m1, m2);
    assert_eq!(m1.len(), 500);
    assert_ne!(m1, testutil::mutate(text, 10, 500));
    assert!(m1.iter().any(|m| m != text));
    assert!(testutil::mutate("", 1, 50).len() == 50);
}

// ---------------------------------------------------------------- golden

#[test]
fn golden_matches_existing_file() {
    let path = std::env::temp_dir().join(format!("gd-core-golden-ok-{}.txt", std::process::id()));
    std::fs::write(&path, "line 1\nline 2\n").unwrap();
    golden::assert_golden(path.to_str().unwrap(), "line 1\nline 2\n");
    let _ = std::fs::remove_file(&path);
}

#[test]
#[should_panic(expected = "differs at line 2")]
fn golden_reports_first_difference() {
    if std::env::var("UPDATE_GOLDEN").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        panic!("differs at line 2 (skipped under UPDATE_GOLDEN)");
    }
    let path = std::env::temp_dir().join(format!("gd-core-golden-bad-{}.txt", std::process::id()));
    std::fs::write(&path, "line 1\nline 2\n").unwrap();
    golden::assert_golden(path.to_str().unwrap(), "line 1\nline two\n");
}

// ---------------------------------------------------------------- misc

#[test]
fn diag_constructor() {
    let d = Diag::new(TextRange::new(0, 1), Severity::Warning, "unused", "x is unused");
    assert_eq!(d.code, "unused");
    assert!(d.fixes.is_empty() && !d.unnecessary && !d.deprecated);
}
