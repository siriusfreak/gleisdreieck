//! Compiler output samples (`tests/data/compiler/*.txt`; `*-bazel.txt` are real action stderr files from Bazel 8.2.0,
//! the others hand-written in the tools' formats) → exact diagnostics, with the full result as JSON golden
//! (`tests/data/compiler/*.expected.json`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use gd_bep::diagnostics::{BuildDiag, parse_compiler_output};
use gd_core::Severity::{self, Error, Info, Warning};

const WS: &str = "/WS";
const EXEC_ROOT: &str = "/OB/execroot/_main";
const LABEL: &str = "//pkg:target";

fn sample(name: &str) -> Vec<BuildDiag> {
    let path = format!("{}/tests/data/compiler/{name}.txt", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap();
    let diags = parse_compiler_output(&text, Some(LABEL), WS, EXEC_ROOT);
    let json = serde_json::to_string_pretty(&diags).unwrap() + "\n";
    gd_core::golden::assert_golden(&format!("tests/data/compiler/{name}.expected.json"), &json);
    assert!(diags.iter().all(|d| d.label.as_deref() == Some(LABEL)));
    diags
}

/// `(path, line, column, severity, message)`.
fn tuples(d: &[BuildDiag]) -> Vec<(&str, u32, Option<u32>, Severity, &str)> {
    d.iter().map(|d| (d.path.as_str(), d.line, d.column, d.severity, d.message.as_str())).collect()
}

#[test]
fn javac() {
    let d = sample("javac-bazel");
    let f = "/WS/src/main/java/com/example/Calc.java";
    assert_eq!(
        tuples(&d),
        vec![
            (
                f,
                12,
                Some(85),
                Warning,
                "[unchecked] unchecked call to add(E) as a member of the raw type List\n  public static void usesOld() { java.util.List l = new java.util.ArrayList(); l.add(\"x\"); }\n                                                                                    ^\n  where E is a type-variable:\n    E extends Object declared in interface List"
            ),
            (
                f,
                5,
                Some(18),
                Error,
                "incompatible types: int cannot be converted to String\n    String s = a + b;\n                 ^"
            ),
            (
                f,
                6,
                Some(12),
                Error,
                "cannot find symbol\n    return undefinedVar;\n           ^\n  symbol:   variable undefinedVar\n  location: class Calc"
            ),
        ]
    );
}

#[test]
fn clang_with_ansi_colors() {
    let d = sample("clang-bazel");
    let f = "/WS/ccerr/bad.cc";
    assert_eq!(
        tuples(&d),
        vec![
            (f, 5, Some(10), Error, "use of undeclared identifier 'y'\n    5 |   return y + x;\n      |          ^"),
            (
                f,
                9,
                Some(3),
                Error,
                "no matching function for call to 'helper'\n    9 |   helper(\"str\");\n      |   ^~~~~~"
            ),
            (
                f,
                3,
                Some(5),
                Info,
                "candidate function not viable: no known conversion from 'const char[4]' to 'int' for 1st argument\n    3 | int helper(int x) {\n      |     ^      ~~~~~"
            ),
        ]
    );
}

#[test]
fn gcc() {
    let d = sample("gcc");
    assert_eq!(
        tuples(&d),
        vec![
            (
                "/WS/src/util.h",
                5,
                Some(10),
                Error,
                "missing.h: No such file or directory\n    5 | #include \"missing.h\"\n      |          ^~~~~~~~~~~"
            ),
            (
                "/WS/src/main.c",
                7,
                Some(5),
                Error,
                "'y' undeclared (first use in this function)\n    7 |     y = 1;\n      |     ^"
            ),
            (
                "/WS/src/main.c",
                7,
                Some(5),
                Info,
                "each undeclared identifier is reported only once for each function it appears in"
            ),
            (
                "/WS/src/main.c",
                6,
                Some(9),
                Warning,
                "unused variable 'x' [-Wunused-variable]\n    6 |     int x;\n      |         ^"
            ),
            ("/WS/src/other.c", 3, Some(1), Error, "expected ';' before '}' token"),
        ]
    );
}

#[test]
fn go() {
    let d = sample("go-bazel");
    let f = "/WS/goerr/bad.go";
    assert_eq!(
        tuples(&d),
        vec![
            (f, 3, Some(8), Error, "\"fmt\" imported and not used"),
            (f, 6, Some(13), Error, "undefined: undefinedThing"),
            (f, 10, Some(17), Error, "cannot use 5 (untyped int constant) as string value in variable declaration"),
            (f, 11, Some(9), Error, "cannot use s (variable of type string) as int value in return statement"),
        ]
    );
}

#[test]
fn kotlinc() {
    let d = sample("kotlinc");
    assert_eq!(
        tuples(&d),
        vec![
            (
                "/WS/src/main/kotlin/com/example/App.kt",
                5,
                Some(16),
                Error,
                "unresolved reference 'undefinedThing'.\n        return undefinedThing + 1\n               ^^^^^^^^^^^^^^"
            ),
            (
                "/WS/src/main/kotlin/com/example/App.kt",
                9,
                Some(9),
                Warning,
                "variable 'unused' is never used\n    val unused = 3\n        ^^^^^^"
            ),
            (
                "/WS/src/main/kotlin/com/example/Util.kt",
                12,
                Some(18),
                Error,
                // HG `tryCollectLinesTillErrorMarker`: a caret within 30 lines makes the lines before the next
                // header part of this message.
                "type mismatch: inferred type is String but Int was expected\nSEVERE: Compilation failure: compile phase failed:"
            ),
        ]
    );
}

#[test]
fn rustc_like() {
    let d = sample("rustc");
    assert_eq!(
        tuples(&d),
        vec![
            ("/WS/src/main.rs", 2, Some(18), Error, "mismatched types [E0308]"),
            ("/WS/src/lib.rs", 5, Some(9), Warning, "unused variable: `y`"),
            ("/WS/src/short.rs", 7, Some(1), Error, "cannot find value `z` in this scope [E0425]"),
            ("/WS/src/short.rs", 8, Some(5), Warning, "unused import: `std::fmt`"),
        ]
    );
}

#[test]
fn scalac() {
    let d = sample("scalac");
    let f = "/WS/src/main/scala/com/example/Main.scala";
    assert_eq!(
        tuples(&d),
        vec![
            (
                f,
                11,
                Some(18),
                Error,
                "type mismatch;\n  found   : String(\"sd\")\n  required: Int\n    val x: Int = \"sd\"\n                 ^"
            ),
            (f, 11, Some(7), Warning, "local val x in method promote is never used\n  val x: Int = \"sd\"\n      ^"),
        ]
    );
}

#[test]
fn intellij_runners() {
    let d = sample("javac-runner");
    assert_eq!(
        tuples(&d),
        vec![
            (
                "/WS/src/Foo.java",
                106,
                Some(26),
                Error,
                "cannot find symbol\n  symbol:   variable bar\n  location: class Bar"
            ),
            ("/WS/src/Foo.kt", 3, Some(7), Warning, "deprecated API"),
        ]
    );
}
