//! Unit tests; most cases are ported from HG `pluginTests/.../server/diagnostics/DiagnosticsServiceTest.kt`
//! (workspace `/user/workspace`; HG's `Position.NONE` results have no file and are dropped here).

use super::*;

const WS: &str = "/user/workspace";
const E: Severity = Severity::Error;
const W: Severity = Severity::Warning;

fn d(path: &str, line: u32, col: u32, severity: Severity, message: &str, label: &str) -> BuildDiag {
    BuildDiag {
        path: path.to_string(),
        line,
        column: Some(col),
        severity,
        message: message.to_string(),
        label: if label.is_empty() { None } else { Some(label.to_string()) },
    }
}

fn extract(output: &str, label: &str) -> Vec<BuildDiag> {
    parse_compiler_output(output, Some(label), WS, "")
}

const SCALA_LABEL: &str = "//project/src/main/scala/com/example/project:project";

#[test]
fn hg_error_in_build_file() {
    let output = "Loading:\n\
        Loading: 0 packages loaded\n\
        Analyzing: target //path/to/package:test (0 packages loaded, 0 targets configured)\n\
        INFO: Analyzed target //path/to/package:test (0 packages loaded, 0 targets configured).\n\
        INFO: Found 1 target...\n\
        [0 / 3] [Prepa] BazelWorkspaceStatusAction stable-status.txt\n\
        ERROR: /user/workspace/path/to/package/BUILD:12:37: in java_test rule //path/to/package:test: target '//path/to/another/package:lib' is not visible from target '//path/to/package:test'. Check the visibility declaration of the former target if you think the dependency is legitimate";
    assert_eq!(
        parse_bazel_messages(output, WS),
        vec![d(
            "/user/workspace/path/to/package/BUILD",
            12,
            37,
            E,
            "in java_test rule //path/to/package:test: target '//path/to/another/package:lib' is not visible from target '//path/to/package:test'. Check the visibility declaration of the former target if you think the dependency is legitimate",
            ""
        )]
    );
}

#[test]
fn hg_visibility_error_with_timestamps() {
    let stderr = "(13:01:31) INFO: Invocation ID: 636008be-6d0e-42d7-b710-6a5f7ab8c5c2\n\
        (13:01:31) INFO: Current date is 2026-11-12\n\
        (13:01:31) ERROR: /home/user/example/src/BUILD.bazel:3:12: in java_binary rule //src:use: Visibility error:\n\
        target '//src/lib:data' is not visible from\n\
        target '//src:use'\n\
        Recommendation: modify the visibility declaration if you think the dependency is legitimate. For more info see https://bazel.build/concepts/visibility";
    assert_eq!(
        parse_bazel_messages(stderr, WS),
        vec![d(
            "/home/user/example/src/BUILD.bazel",
            3,
            12,
            E,
            "in java_binary rule //src:use: Visibility error:\ntarget '//src/lib:data' is not visible from\ntarget '//src:use'\nRecommendation: modify the visibility declaration if you think the dependency is legitimate. For more info see https://bazel.build/concepts/visibility",
            ""
        )]
    );
}

#[test]
fn hg_color_formatted_command_line_output_without_location() {
    let output = "\u{1b}[31m\u{1b}[1mERROR: \u{1b}[0mmodule extension @@googleapis+//:extensions.bzl%switched_rules does not generate repository \"com_google_googleapis_imports\", yet it is imported as \"com_google_googleapis_imports\" in the usage at https://bcr.bazel.build/modules/grpc/1.66.0.bcr.2/MODULE.bazel:39:31\n\
        \u{1b}[31m\u{1b}[1mERROR: \u{1b}[0mResults may be incomplete as 1 extension failed.";
    // HG reports two file-less diagnostics; BuildDiag needs a file.
    assert_eq!(parse_bazel_messages(output, WS), Vec::new());
}

#[test]
fn hg_starlark_traceback_location() {
    let output = "ERROR: Traceback (most recent call last):\n\
        \tFile \"/user/workspace/pkg/BUILD\", line 3, column 10, in <toplevel>\n\
        \t\tfoo()\n\
        \tFile \"/user/workspace/defs.bzl\", line 7, column 9, in foo\n\
        \t\tfail(\"boom\")\n\
        Error in fail: boom";
    let got = parse_bazel_messages(output, WS);
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].path.as_str(), got[0].line, got[0].column), ("/user/workspace/defs.bzl", 7, Some(9)));
    assert!(got[0].message.starts_with("Traceback (most recent call last):\n\tFile"));
    assert!(got[0].message.ends_with("Error in fail: boom"));
}

#[test]
fn hg_scala_error_in_one_source_file() {
    let output = "path/to/package/Test.scala:3: error: type mismatch;\n \
        found   : String(\"test\")\n \
        required: Int\n  \
        val foo: Int = \"test\"\n                 \
        ^\n\
        one error found\n\
        Build failed\n\
        java.lang.RuntimeException: Build failed\n  \
        at io.bazel.rulesscala.scalac.ScalacWorker.compileScalaSources(ScalacWorker.java:280)\n  \
        at io.bazel.rulesscala.scalac.ScalacWorker.work(ScalacWorker.java:63)";
    assert_eq!(
        extract(output, "//path/to/package:test"),
        vec![d(
            "/user/workspace/path/to/package/Test.scala",
            3,
            18,
            E,
            "type mismatch;\n found   : String(\"test\")\n required: Int\n  val foo: Int = \"test\"\n                 ^",
            "//path/to/package:test"
        )]
    );
}

#[test]
fn hg_scala_errors_in_two_files_and_in_one_file() {
    for (f1, f2) in [("Test1.scala", "Test2.scala"), ("Test.scala", "Test.scala")] {
        let output = format!(
            "path/to/package/{f1}:21: error: type mismatch;\n  found   : Int(42)\n  required: String\n    val x: String = 42\n                    ^\n\
             path/to/package/{f2}:37: error: type mismatch;\n  found   : String(\"test\")\n  required: Int\n    val x: Int = \"test\"\n                 ^\n\
             2 errors\nBuild failed\njava.lang.RuntimeException: Build failed\n  at io.bazel.rulesscala.scalac.ScalacWorker.main(ScalacWorker.java:26)"
        );
        assert_eq!(
            extract(&output, "//path/to/package:test"),
            vec![
                d(
                    &format!("/user/workspace/path/to/package/{f1}"),
                    21,
                    21,
                    E,
                    "type mismatch;\n  found   : Int(42)\n  required: String\n    val x: String = 42\n                    ^",
                    "//path/to/package:test"
                ),
                d(
                    &format!("/user/workspace/path/to/package/{f2}"),
                    37,
                    18,
                    E,
                    "type mismatch;\n  found   : String(\"test\")\n  required: Int\n    val x: Int = \"test\"\n                 ^",
                    "//path/to/package:test"
                ),
            ]
        );
    }
}

#[test]
fn hg_kotlin_errors_deduplicated() {
    let p = "server/src/test/java/org/jetbrains/bazel/server/diagnostics/DiagnosticsServiceTest.kt";
    let output = format!(
        "{p}:12:18: error: type mismatch: inferred type is String but Int was expected\nval int: Int = \"STRING\"\n^\n\
         {p}:13:24: error: the integer literal does not conform to the expected type String\nval string: String = 1\n^\n\
         kwi 13, 2022 12:07:04 PM worker request 0\nSEVERE: Compilation failure: compile phase failed:\n\
         {p}:12:18: error: type mismatch: inferred type is String but Int was expected\nval int: Int = \"STRING\"\n^\n\
         {p}:13:24: error: the integer literal does not conform to the expected type String\nval string: String = 1\n^"
    );
    let label = "//plugin-bazel/src/test/java/org/jetbrains/bazel/server/diagnostics:diagnostics";
    let abs = format!("/user/workspace/{p}");
    assert_eq!(
        extract(&output, label),
        vec![
            d(
                &abs,
                12,
                18,
                E,
                "type mismatch: inferred type is String but Int was expected\nval int: Int = \"STRING\"\n^",
                label
            ),
            d(
                &abs,
                13,
                24,
                E,
                "the integer literal does not conform to the expected type String\nval string: String = 1\n^",
                label
            ),
        ]
    );
}

#[test]
fn hg_scala_errors_with_warnings() {
    let output = "project/src/main/scala/com/example/project/File1.scala:11: error: type mismatch;\n  found   : String(\"sd\")\n  required: Int\n    val x: Int = \"sd\"\n                 ^\n\
        project/src/main/scala/com/example/project/File1.scala:11: warning: local val x in method promote is never used\n  val x: Int = \"sd\"\n      ^\n\
        project/src/main/scala/com/example/project/File2.scala:26: warning: private val versionsWriter in object File2 is never used\n  private implicit val versionsWriter: ConfigWriter[Versions] = deriveWriter[Versions]\n                       ^\n\
        project/src/main/scala/com/example/project/File2.scala:28: warning: private val File2ProtocolWriter in object File2 is never used\nprivate implicit val File2ProtocolWriter: ConfigWriter[File2Protocol] =\n                     ^\n\
        three warnings found\none error found";
    let f1 = "/user/workspace/project/src/main/scala/com/example/project/File1.scala";
    let f2 = "/user/workspace/project/src/main/scala/com/example/project/File2.scala";
    assert_eq!(
        extract(output, SCALA_LABEL),
        vec![
            d(
                f1,
                11,
                18,
                E,
                "type mismatch;\n  found   : String(\"sd\")\n  required: Int\n    val x: Int = \"sd\"\n                 ^",
                SCALA_LABEL
            ),
            d(f1, 11, 7, W, "local val x in method promote is never used\n  val x: Int = \"sd\"\n      ^", SCALA_LABEL),
            d(
                f2,
                26,
                24,
                W,
                "private val versionsWriter in object File2 is never used\n  private implicit val versionsWriter: ConfigWriter[Versions] = deriveWriter[Versions]\n                       ^",
                SCALA_LABEL
            ),
            d(
                f2,
                28,
                22,
                W,
                "private val File2ProtocolWriter in object File2 is never used\nprivate implicit val File2ProtocolWriter: ConfigWriter[File2Protocol] =\n                     ^",
                SCALA_LABEL
            ),
        ]
    );
}

const SCALA3_BLOCK: &str = "\u{1b}[31m\u{1b}[31m-- [E007] Type Mismatch Error: Hello.scala:{LINE}:20 -------------------------------\u{1b}[0m\u{1b}[0m\n\
    \u{1b}[31m{LINE} |\u{1b}[0m  \u{1b}[33mdef\u{1b}[0m \u{1b}[36mhello4\u{1b}[0m: \u{1b}[35mInt\u{1b}[0m = \u{1b}[31m\"Hello\"\u{1b}[0m\n\
    \u{1b}[31m\u{1b}[31m   |\u{1b}[0m                    ^^^^^^^\u{1b}[0m\n\
    \u{1b}[31m   |\u{1b}[0m                    Found:    (\u{1b}[32m\"Hello\"\u{1b}[0m : String)\n\
    \u{1b}[31m   |\u{1b}[0m                    Required: Int\n\
    \u{1b}[31m   |\u{1b}[0m\n\
    \u{1b}[31m   |\u{1b}[0m longer explanation available when compiling with `-explain`\n";

const SCALA3_MSG: &str = "Type Mismatch Error\nFound:    (\"Hello\" : String)\nRequired: Int\n\nlonger explanation available when compiling with `-explain`";

#[test]
fn hg_scala3_error_and_multiple_errors() {
    let tail = "2 errors found\nBuild failed\njava.lang.RuntimeException: Build failed\n\tat io.bazel.rulesscala.scalac.ScalacInvoker.invokeCompiler(ScalacInvoker3.java:43)\n";
    let one = format!("{}{tail}", SCALA3_BLOCK.replace("{LINE}", "19"));
    assert_eq!(extract(&one, SCALA_LABEL), vec![d("/user/workspace/Hello.scala", 19, 20, E, SCALA3_MSG, SCALA_LABEL)]);
    let two = format!("{}{}{tail}", SCALA3_BLOCK.replace("{LINE}", "18"), SCALA3_BLOCK.replace("{LINE}", "19"));
    assert_eq!(
        extract(&two, SCALA_LABEL),
        vec![
            d("/user/workspace/Hello.scala", 18, 20, E, SCALA3_MSG, SCALA_LABEL),
            d("/user/workspace/Hello.scala", 19, 20, E, SCALA3_MSG, SCALA_LABEL),
        ]
    );
}

#[test]
fn hg_another_scala3_multiple_errors() {
    let output = "-- [E006] Not Found Error: drd/messaging/src/main/scala/bots/Bot.scala:143:26 \n\
        143 |        val messageJson = makeMessage(sendPkt.data)\n\
        |                         ^^^^^^^^^^^\n\
        |                          Not found: makeMessage\n\
        |\n\
        | longer explanation available when compiling with `-explain`\n\
        -- [E006] Not Found Error: drd/messaging/src/main/scala/bots/Bot.scala:153:22 \n\
        153 |        client.expect[Message](request)\n\
        |                      ^^^^^^^\n\
        |                      Not found: type Message\n\
        |\n\
        | longer explanation available when compiling with `-explain`\n\
        2 errors found\nBuild failed\n";
    let f = "/user/workspace/drd/messaging/src/main/scala/bots/Bot.scala";
    assert_eq!(
        extract(output, SCALA_LABEL),
        vec![
            d(
                f,
                143,
                26,
                E,
                "Not Found Error\nNot found: makeMessage\n\nlonger explanation available when compiling with `-explain`",
                SCALA_LABEL
            ),
            d(
                f,
                153,
                22,
                E,
                "Not Found Error\nNot found: type Message\n\nlonger explanation available when compiling with `-explain`",
                SCALA_LABEL
            ),
        ]
    );
}

#[test]
fn hg_scala3_without_explanation_id() {
    let output = "-- Error: path/to/file.scala:27:10 \n\
        27 |  verride type Env = MyEnv\n   |          ^^^^\n   |          end of statement expected but 'type' found\n\
        -- Warning: path/to/file.scala:13:24 \n\
        13 |import scala.concurrent.ExecutionContext\n   |                        ^^^^^^^^^^^^^^^^\n   |                        unused import";
    let f = "/user/workspace/path/to/file.scala";
    assert_eq!(
        extract(output, SCALA_LABEL),
        vec![
            d(f, 27, 10, E, "Error\nend of statement expected but 'type' found", SCALA_LABEL),
            d(f, 13, 24, W, "Warning\nunused import", SCALA_LABEL),
        ]
    );
}

#[test]
fn hg_scala_warnings_followed_by_bazel_info() {
    let output = "intellij/release-tool/src/main/scala/com/intellij/releasetool/PluginResolver.scala:14: warning: match may not be exhaustive.\n\
        It would fail on the following inputs: Bundled(_), Empty()\n    key match {\n    ^\n\
        intellij/release-tool/src/main/scala/com/intellij/releasetool/Json.scala:29: warning: trait ScalaObjectMapper in package scala is deprecated (since 2.12.1)\n    val m = new ObjectMapper() with ScalaObjectMapper\n                                    ^\n\
        four warnings found\nINFO: Elapsed time: 35,391s, Critical Path: 17,41s\nINFO: 2 processes: 1 disk cache hit, 1 internal.\n\
        INFO: Build Event Protocol files produced successfully.\nINFO: Build completed successfully, 2 total actions";
    let label = "//intellij/release-tool/src/main/scala/com/intellij/releasetool:releasetool";
    let base = "/user/workspace/intellij/release-tool/src/main/scala/com/intellij/releasetool";
    assert_eq!(
        extract(output, label),
        vec![
            d(
                &format!("{base}/PluginResolver.scala"),
                14,
                5,
                W,
                "match may not be exhaustive.\nIt would fail on the following inputs: Bundled(_), Empty()\n    key match {\n    ^",
                label
            ),
            d(
                &format!("{base}/Json.scala"),
                29,
                37,
                W,
                "trait ScalaObjectMapper in package scala is deprecated (since 2.12.1)\n    val m = new ObjectMapper() with ScalaObjectMapper\n                                    ^",
                label
            ),
        ]
    );
}

#[test]
fn hg_java_messy_errors() {
    let output = "server/src/main/java/org/jetbrains/bazel/server/sync/ProjectResolver.java:20: error: symbol not found org.jetbrains.bazel.server.bsp.config.ProjectViewProvider\n\
        import org.jetbrains.bazel.server.bsp.config.ProjectViewProvider;\n       ^\n\
        server/src/main/java/org/jetbrains/bazel/server/sync/ProjectResolver.java:37: error: could not resolve ProjectViewProvider\n      ProjectViewProvider projectViewProvider,\n      ^";
    let f = "/user/workspace/server/src/main/java/org/jetbrains/bazel/server/sync/ProjectResolver.java";
    assert_eq!(
        extract(output, SCALA_LABEL),
        vec![
            d(
                f,
                20,
                8,
                E,
                "symbol not found org.jetbrains.bazel.server.bsp.config.ProjectViewProvider\nimport org.jetbrains.bazel.server.bsp.config.ProjectViewProvider;\n       ^",
                SCALA_LABEL
            ),
            d(
                f,
                37,
                7,
                E,
                "could not resolve ProjectViewProvider\n      ProjectViewProvider projectViewProvider,\n      ^",
                SCALA_LABEL
            ),
        ]
    );
}

#[test]
fn hg_java_symbol_not_found() {
    let output = "server/src/main/java/org/jetbrains/bazel/server/bep/BepServer.java:55: error: cannot find symbol\n    \
        return new BepStreamObserver(thi, responseObserver);\n                                 ^\n  \
        symbol:   variable thi\n  location: class BepServer";
    assert_eq!(
        extract(output, SCALA_LABEL),
        vec![d(
            "/user/workspace/server/src/main/java/org/jetbrains/bazel/server/bep/BepServer.java",
            55,
            34,
            E,
            "cannot find symbol\n    return new BepStreamObserver(thi, responseObserver);\n                                 ^\n  symbol:   variable thi\n  location: class BepServer",
            SCALA_LABEL
        )]
    );
}

#[test]
fn hg_multi_line_errors() {
    let p = "server/server/src/main/kotlin/org/jetbrains/bazel/server/diagnostics/CompilerDiagnosticParser.kt";
    let candidates = "fun <T> Pair<T, T>.toList(): List<T>\nfun <T> Triple<T, T, T>.toList(): List<T>\nfun ByteArray.toList(): List<Byte>\nfun CharSequence.toList(): List<Char>";
    let output = format!(
        "SEVERE: Compilation failure: compile phase failed:\n{p}:10:1: error: example error.\n\
         {p}:57:12: error: none of the following candidates is applicable:\n{candidates}\n          .toList()\n           ^^^^^^\n\
         INFO: Build succeeded for only 179 of 366 top-level targets"
    );
    let abs = format!("/user/workspace/{p}");
    assert_eq!(
        extract(&output, SCALA_LABEL),
        vec![
            d(&abs, 10, 1, E, "example error.", SCALA_LABEL),
            d(
                &abs,
                57,
                12,
                E,
                &format!(
                    "none of the following candidates is applicable:\n{candidates}\n          .toList()\n           ^^^^^^"
                ),
                SCALA_LABEL
            ),
        ]
    );
}

#[test]
fn hg_intellij_kotlin_errors() {
    let output = "Kotlinc Runner: Error: Unresolved reference 'foo'.\n  /Users/user/path/to/project/src/Foo.kt:25:90\n\
        Kotlinc Runner: Error: Unresolved reference 'bar'.\n  /Users/user/path/to/project/src/Foo.kt:44:33\n\
        Kotlinc Runner: Error: None of the following candidates is applicable:\nfun <T> Array<out T>.toList(): List<T>\nfun ByteArray.toList(): List<Byte>\n\
        \t/Users/user/path/to/project/src/package/Zoo.kt:31:3";
    let label = "//plugin-bazel/src/test/java/org/jetbrains/bazel/server/diagnostics:diagnostics";
    assert_eq!(
        extract(output, label),
        vec![
            d("/Users/user/path/to/project/src/Foo.kt", 25, 90, E, "Unresolved reference 'foo'.", label),
            d("/Users/user/path/to/project/src/Foo.kt", 44, 33, E, "Unresolved reference 'bar'.", label),
            d(
                "/Users/user/path/to/project/src/package/Zoo.kt",
                31,
                3,
                E,
                "None of the following candidates is applicable:\nfun <T> Array<out T>.toList(): List<T>\nfun ByteArray.toList(): List<Byte>",
                label
            ),
        ]
    );
}

#[test]
fn hg_intellij_java_errors_with_special_characters() {
    let seg = "path with #!@$%^&(){}[]+=-_";
    let output = format!(
        "Javac Runner: Error: cannot find symbol\n  symbol:   variable bar\n  location: class Bar\n  /Users/user/{seg}/to/project/src/Foo.java:106:26\n  code: \"bar\"\n\
         Javac Runner: Error: reference to foo is ambiguous\n  both method foo(java.lang.Integer) in Foo and method foo(java.lang.Double) in Foo match\n  /Users/user/{seg}/to/project/src/Foo.java:110:37\n  code: \"Foo.foo\"\n\
         Javac Runner: Warning: something odd\n  /Users/user/{seg}/to/project/src/Foo.java:1:1\n\
         Kotlinc Runner: Error: Unresolved reference 'foo'.\n  /Users/user/{seg}/to/project/src/Foo.kt:25:90"
    );
    let label = "//a:b";
    let java = format!("/Users/user/{seg}/to/project/src/Foo.java");
    assert_eq!(
        extract(&output, label),
        vec![
            d(&java, 106, 26, E, "cannot find symbol\n  symbol:   variable bar\n  location: class Bar", label),
            d(
                &java,
                110,
                37,
                E,
                "reference to foo is ambiguous\n  both method foo(java.lang.Integer) in Foo and method foo(java.lang.Double) in Foo match",
                label
            ),
            d(&java, 1, 1, W, "something odd", label),
            d(&format!("/Users/user/{seg}/to/project/src/Foo.kt"), 25, 90, E, "Unresolved reference 'foo'.", label),
        ]
    );
}

#[test]
fn intellij_runner_unknown_severity_and_missing_location_are_skipped() {
    assert_eq!(extract("Kotlinc Runner: Info: hello\n  /a/b.kt:1:2", "//a:b"), Vec::new());
    assert_eq!(extract("Kotlinc Runner: Error: no location follows\nmore text", "//a:b"), Vec::new());
}

// ------------------------------------------------------------------------------------------------------------
// Extensions and path mapping

#[test]
fn go_errors_without_level_and_unknown_levels() {
    let output = "goerr/bad.go:3:8: \"fmt\" imported and not used\ngoerr/bad.go:6:13: undefined: undefinedThing\n\
        compilepkg: error running subcommand external/go_sdk/pkg/tool/compile: exit status 2";
    assert_eq!(
        extract(output, "//goerr:bad"),
        vec![
            d("/user/workspace/goerr/bad.go", 3, 8, E, "\"fmt\" imported and not used", "//goerr:bad"),
            d("/user/workspace/goerr/bad.go", 6, 13, E, "undefined: undefinedThing", "//goerr:bad"),
        ]
    );
}

#[test]
fn levels() {
    assert_eq!(level_severity("warning", "x"), (W, "x".to_string()));
    assert_eq!(level_severity("fatal error", "x"), (E, "x".to_string()));
    assert_eq!(level_severity("note", "x"), (Severity::Info, "x".to_string()));
    assert_eq!(level_severity("help", "x"), (Severity::Hint, "x".to_string()));
    assert_eq!(level_severity("error[E0308]", "mismatched types"), (E, "mismatched types [E0308]".to_string()));
    assert_eq!(level_severity("undefined", "foo"), (E, "undefined: foo".to_string()));
    assert_eq!(level_severity("DeprecationWarning", "x"), (W, "DeprecationWarning: x".to_string()));
}

#[test]
fn rustc_human_and_short_formats() {
    let output = "error[E0308]: mismatched types\n --> src/main.rs:2:18\n  |\n2 |     let x: i32 = \"a\";\n  |            ---   ^^^ expected `i32`, found `&str`\n  |\n\
        warning: unused variable: `y`\n --> src/lib.rs:5:9\n  |\n5 |     let y = 1;\n  |         ^ help: prefix it with an underscore\n  = note: `#[warn(unused_variables)]` on by default\n\
        error: aborting due to 1 previous error\n\
        src/main.rs:7:1: error[E0425]: cannot find value `z` in this scope";
    assert_eq!(
        extract(output, "//r:r"),
        vec![
            d("/user/workspace/src/main.rs", 2, 18, E, "mismatched types [E0308]", "//r:r"),
            d("/user/workspace/src/lib.rs", 5, 9, W, "unused variable: `y`", "//r:r"),
            d("/user/workspace/src/main.rs", 7, 1, E, "cannot find value `z` in this scope [E0425]", "//r:r"),
        ]
    );
}

#[test]
fn caret_lookahead_stops_at_next_header() {
    // HG tryCollectLinesTillErrorMarker: lines before the next header are taken when a caret follows later.
    let output = "a.c:1: error: first\nnot indented context\na.c:2: error: second\n    x\n    ^";
    assert_eq!(
        extract(output, "//a:a"),
        vec![
            d("/user/workspace/a.c", 1, 1, E, "first\nnot indented context", "//a:a").with_column(None),
            d("/user/workspace/a.c", 2, 5, E, "second\n    x\n    ^", "//a:a"),
        ]
    );
    // No caret within 30 lines: header only.
    let mut long = String::from("a.c:1: error: lonely\n");
    for i in 0..31 {
        long.push_str(&format!("line {i}\n"));
    }
    long.push_str("^\n");
    assert_eq!(extract(&long, "//a:a"), vec![d("/user/workspace/a.c", 1, 1, E, "lonely", "//a:a").with_column(None)]);
}

impl BuildDiag {
    fn with_column(mut self, c: Option<u32>) -> Self {
        self.column = c;
        self
    }
}

#[test]
fn path_mapping() {
    let ws = "/ws";
    let er = "/ob/execroot/_main";
    assert_eq!(map_path("src/a.c", ws, er).as_deref(), Some("/ws/src/a.c"));
    assert_eq!(map_path("./src/a.c", ws, er).as_deref(), Some("/ws/src/a.c"));
    assert_eq!(map_path("/abs/x.c", ws, er).as_deref(), Some("/abs/x.c"));
    assert_eq!(map_path("/ob/execroot/_main/src/a.c", ws, er).as_deref(), Some("/ws/src/a.c"));
    assert_eq!(map_path("/proc/self/cwd/src/a.c", ws, er).as_deref(), Some("/ws/src/a.c"));
    assert_eq!(map_path("external/foo+/x.h", ws, er).as_deref(), Some("/ob/external/foo+/x.h"));
    assert_eq!(map_path("external/foo+/x.h", ws, "/weird").as_deref(), Some("/weird/external/foo+/x.h"));
    assert_eq!(map_path("/proc/self/cwd/external/foo+/x.h", ws, er).as_deref(), Some("/ob/external/foo+/x.h"));
    assert_eq!(map_path("bazel-out/darwin-fastbuild/bin/x.pb.h", ws, er), None);
    assert_eq!(map_path("/ob/execroot/_main/bazel-out/k8-fastbuild/bin/x.h", ws, er), None);
    assert_eq!(
        map_path("/ob/sandbox/darwin-sandbox/18/execroot/_main/src/a.c", ws, er).as_deref(),
        Some("/ws/src/a.c")
    );
    assert_eq!(map_path("C:/w/a.c", ws, er).as_deref(), Some("C:/w/a.c"));
    assert_eq!(map_path("  ", ws, er), None);
    assert_eq!(map_path(".", ws, er), None);
    assert_eq!(map_path("a.c", "", "").as_deref(), Some("a.c"));
}

#[test]
fn generated_file_diagnostics_are_dropped() {
    let output = "bazel-out/k8-fastbuild/bin/gen.h:3:1: error: bad\nsrc/ok.c:1:1: error: good";
    let got = parse_compiler_output(output, None, "/ws", "/ob/execroot/_main");
    assert_eq!(got, vec![d("/ws/src/ok.c", 1, 1, E, "good", "")]);
    // Only generated-file diagnostics: nothing would be reported, so the action keeps its failure note.
    assert!(!has_compiler_diagnostics("bazel-out/k8-fastbuild/bin/gen.h:3:1: error: bad"));
    assert!(!has_compiler_diagnostics("/proc/self/cwd/bazel-out/k8-fastbuild/bin/gen.h:3:1: error: bad"));
    assert!(!has_compiler_diagnostics("/ob/execroot/_main/bazel-out/k8-fastbuild/bin/gen.h:3:1: error: bad"));
    assert!(has_compiler_diagnostics(output));
    assert!(!has_compiler_diagnostics("Use --sandbox_debug to see verbose messages"));
}

#[test]
fn dedup_keeps_first() {
    let mut v = vec![
        d("/a", 1, 1, E, "m", "//x:a"),
        d("/a", 1, 1, W, "m", "//x:b"),
        d("/a", 1, 2, E, "m", ""),
        d("/a", 1, 1, E, "n", ""),
    ];
    dedup(&mut v);
    assert_eq!(v.len(), 3);
    assert_eq!(v[0].label.as_deref(), Some("//x:a"));
}

// ------------------------------------------------------------------------------------------------------------
// StreamParser

const BUILD_STDERR: &str = "Computing main repo mapping: \nLoading: \nAnalyzing: 5 targets (1 packages loaded, 0 targets configured)\n\n\
ERROR: no such package 'nope': BUILD file not found in any of the following directories.\n - nope\n\
ERROR: /ws/broken/BUILD.bazel:22:8: no such package 'nope': BUILD file not found.\n - nope and referenced by '//broken:missing_dep'\n\
INFO: Analyzed 5 targets (1 packages loaded, 4 targets configured).\n\
ERROR: /ws/broken/BUILD.bazel:2:8: Executing genrule //broken:compile_err failed: (Exit 1): bash failed: error executing Genrule command\n\n\
Use --sandbox_debug to see verbose messages from the sandbox and retain the sandbox build root for debugging\n\
broken/src.c:3:5: error: use of undeclared identifier 'y'\n    y = 1;\n    ^\n\
broken/src.c:4:1: warning: unused variable\n\
WARNING: errors encountered while analyzing target '//broken:missing_dep', it will not be built.\n\
ERROR: /ws/java/BUILD.bazel:2:13: Building libcalc.jar (1 source file) failed: (Exit 1): java failed\n\
src/main/java/com/example/Calc.java:6: error: cannot find symbol\n    return undefinedVar;\n           ^\n  symbol:   variable undefinedVar\n  location: class Calc\n\
INFO: Found 1 target...\nTarget //:calc failed to build\n";

fn expected_stream() -> Vec<BuildDiag> {
    vec![
        d(
            "/ws/broken/BUILD.bazel",
            22,
            8,
            E,
            "no such package 'nope': BUILD file not found.\n - nope and referenced by '//broken:missing_dep'",
            "",
        ),
        d(
            "/ws/broken/BUILD.bazel",
            2,
            8,
            E,
            "Executing genrule //broken:compile_err failed: (Exit 1): bash failed: error executing Genrule command",
            "",
        ),
        d("/ws/broken/src.c", 3, 5, E, "use of undeclared identifier 'y'\n    y = 1;\n    ^", ""),
        d("/ws/broken/src.c", 4, 1, W, "unused variable", ""),
        d("/ws/java/BUILD.bazel", 2, 13, E, "Building libcalc.jar (1 source file) failed: (Exit 1): java failed", ""),
        d(
            "/ws/src/main/java/com/example/Calc.java",
            6,
            12,
            E,
            "cannot find symbol\n    return undefinedVar;\n           ^\n  symbol:   variable undefinedVar\n  location: class Calc",
            "",
        ),
    ]
}

#[test]
fn stream_parser_whole_text() {
    let mut p = StreamParser::new("/ws", "/ob/execroot/_main");
    let mut got = p.feed(BUILD_STDERR);
    got.extend(p.finish());
    assert_eq!(got, expected_stream());
}

#[test]
fn stream_parser_is_chunking_independent() {
    let expected = expected_stream();
    for chunk in [1usize, 2, 3, 7, 13, 64, 1000] {
        let mut p = StreamParser::new("/ws", "/ob/execroot/_main");
        let mut got = Vec::new();
        let bytes = BUILD_STDERR.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let mut end = (i + chunk).min(bytes.len());
            while !BUILD_STDERR.is_char_boundary(end) {
                end += 1;
            }
            got.extend(p.feed(BUILD_STDERR.get(i..end).unwrap()));
            i = end;
        }
        got.extend(p.finish());
        assert_eq!(got, expected, "chunk size {chunk}");
    }
}

#[test]
fn stream_parser_emits_early_and_once() {
    let mut p = StreamParser::new("/ws", "");
    // The header's details are unknown until the next line arrives.
    assert_eq!(p.feed("a.c:1:2: error: x\n"), Vec::new());
    assert_eq!(p.feed("INFO: next\n").len(), 1);
    // The same diagnostic again (e.g. a retried action) is not repeated.
    assert_eq!(p.feed("a.c:1:2: error: x\nINFO: next\n"), Vec::new());
    assert_eq!(p.finish(), Vec::new());
}

#[test]
fn stream_parser_handles_ansi_crlf_and_timestamps() {
    let mut p = StreamParser::new("/ws", "");
    let mut got = p.feed("\u{1b}[31m\u{1b}[1m(12:00:01) ERROR: \u{1b}[0m/ws/BUILD:3:1: bad thing\r\n\r\n");
    got.extend(p.feed("\u{1b}[1ma.cc:5:10: \u{1b}[0;1;31merror: \u{1b}[0mboom\r\n"));
    got.extend(p.finish());
    assert_eq!(got, vec![d("/ws/BUILD", 3, 1, E, "bad thing", ""), d("/ws/a.cc", 5, 10, E, "boom", "")]);
}

#[test]
fn stream_parser_bounded_buffer() {
    let mut p = StreamParser::new("/ws", "");
    p.feed("Kotlinc Runner: Error: waits for a location\n");
    let filler = "filler line without location\n".repeat(1000);
    for _ in 0..3 {
        p.feed(&filler);
    }
    assert!(p.lines.len() <= MAX_LOOKAHEAD + 2, "{}", p.lines.len());
    let huge = "x".repeat(MAX_PARTIAL + 10);
    p.feed(&huge);
    assert!(p.line_buf.is_empty());
    assert!(p.lines.iter().all(|l| l.text.len() <= MAX_LINE));
    p.finish();
}

// ------------------------------------------------------------------------------------------------------------
// The hand-written header matchers agree with the HG regexes.

fn corpus_lines() -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for dir in ["compiler", "console"] {
        let d = format!("{}/tests/data/{dir}", env!("CARGO_MANIFEST_DIR"));
        for e in std::fs::read_dir(d).unwrap() {
            let text = std::fs::read_to_string(e.unwrap().path()).unwrap();
            let text = gd_core::strip_ansi(&text).into_owned();
            for m in std::iter::once(text.clone()).chain(gd_core::testutil::mutate(&text, 11, 20)) {
                lines.extend(m.lines().map(str::to_string));
            }
        }
    }
    for l in [
        "C:/w/a.c:3:4: error: x",
        "C:\\w\\a.c:3: warning: y",
        "C:/:3: error: x",
        "a:/b:3: error: x",
        "_:/b:3: error: x",
        "a.c:3:4:x",
        "a.c:3:4: : x",
        "a.c:3:4: error[E1]: x",
        "a.c:3:4: error[]: x",
        "a.c:3:4: error[E1: x",
        "a.c:3: error:x",
        "a.c:3:4: error: ",
        "a.c:3:4: ",
        "a.c:3:4: x",
        "a.c:3::4: error: x",
        "a\rb.c:1:2: error: x",
        ":1:2: error: x",
        "a.c:12345678901234567890:1: error: x",
        "(12:00:01) INFO: x",
        "(12:00:01)\tERROR: x",
        "(12:00:01)INFO: x",
        "[1 / 2] x",
        "[1,000/2.000]",
        "[ 1 / 2]",
        "[1 / 2 ]",
        "[1 / ] x",
        "[/] x",
        "SUBCOMMAND: x",
        "INFO x",
    ] {
        lines.push(l.to_string());
    }
    lines
}

#[test]
fn hand_written_matchers_agree_with_regexes() {
    let header = re_header().unwrap();
    let nolevel = re_header_nolevel().unwrap();
    let record = re_bazel_record().unwrap();
    for l in corpus_lines() {
        let expected = header.captures(&l).map(|c| {
            (
                c.get(1).unwrap().as_str().to_string(),
                c.get(2).unwrap().as_str().to_string(),
                c.get(3).map(|m| m.as_str().to_string()),
                c.get(4).unwrap().as_str().to_string(),
                c.get(5).unwrap().as_str().to_string(),
            )
        });
        let got = match_header(&l).map(|(p, li, co, le, m)| {
            (p.to_string(), li.to_string(), co.map(str::to_string), le.to_string(), m.to_string())
        });
        assert_eq!(got, expected, "header {l:?}");
        let expected =
            nolevel.captures(&l).map(|c| (1..=4).map(|i| c.get(i).unwrap().as_str().to_string()).collect::<Vec<_>>());
        let got = match_header_nolevel(&l).map(|(a, b, c, d)| vec![a.into(), b.into(), c.into(), d.into()]);
        assert_eq!(got, expected, "nolevel {l:?}");
        assert_eq!(is_bazel_record(&l), record.is_match(&l), "record {l:?}");
    }
}
