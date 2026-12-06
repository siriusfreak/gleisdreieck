#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Run/test mapping (docs/DESIGN.md §2.4.12, WP10): source → target → test filter, run-configuration ids and argv,
//! test output → test tree, rerun, `--script_path` parser.

pub mod ids {
    /// = `runConfigTypes.matchConfigPrefix`.
    pub const PREFIX: &str = "bz-";
    pub const ADHOC_TEST: &str = "bz-adhoc-test";
    pub const ADHOC_RUN: &str = "bz-adhoc-run";
    pub const ADHOC_BUILD: &str = "bz-adhoc-build";

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ConfigKind {
        Test,
        Run,
    }

    /// `"bz-t-<hex16>"` / `"bz-r-<hex16>"`; matches `[a-z0-9][a-z0-9._-]{0,63}`.
    pub fn config_id(kind: ConfigKind, label: &str) -> String {
        todo!()
    }

    pub fn is_valid_id(id: &str) -> bool {
        todo!()
    }

    /// `"bep-run-<hex16 of id>.json"`: one BEP file per config.
    pub fn bep_file_for(config_id: &str) -> String {
        todo!()
    }
}

pub mod detect {
    pub use gd_index::Lang;

    pub fn lang_for_path(path: &str) -> Lang {
        todo!()
    }

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub enum EntryKind {
        TestClass { fqcn: String },
        TestMethod { fqcn: String, method: String },
        GoTest { name: String },
        GoSubtest { path: Vec<String> },
        PyTestFunc { class: Option<String>, func: String },
        PyTestClass { class: String },
        Gtest { suite: String, name: Option<String> },
        Main,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub struct Entry {
        /// 0-based.
        pub line: u32,
        pub kind: EntryKind,
    }

    /// Regex/line scanners (§4.5.2); gtest entries record TEST/TEST_F/TEST_P/TYPED_TEST/TYPED_TEST_P.
    pub fn scan(lang: Lang, text: &str) -> Vec<Entry> {
        todo!()
    }

    /// HG `JvmEntryPointMatcher`: does `fqcn` (binary name) match the target's `test_class`/`main_class`, or — when
    /// unset — the class derived the rules_java way (`_java_segments`: java/, javatests/, src/main/java/, …, + target
    /// name) or the rules_kotlin way? `None` = cannot tell.
    pub fn entry_class_matches(t: &gd_index::TargetSummary, fqcn: &str) -> Option<bool> {
        todo!()
    }

    /// Candidates for one gutter entry: targets answering `Some(true)` win; if none does, all are kept (HG). Python
    /// `Main` entries only in a target's `main_file` (HG `PythonBazelRunUtils.kt:33-81`).
    pub fn filter_candidates<'a>(
        cands: Vec<&'a gd_index::TargetSummary>,
        entry: &EntryKind,
        ws_rel_path: &str,
    ) -> Vec<&'a gd_index::TargetSummary> {
        todo!()
    }
}

pub mod filter {
    use super::detect;
    use gd_index::Lang;

    #[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
    pub struct FilterArgs {
        pub test_filter: Option<String>,
        pub test_args: Vec<String>,
        pub test_env: Vec<(String, String)>,
    }

    /// hirschgarten-run-ui.md §4.3 with two corrections: Go anchors **each level** (`^TestX$/^sub$`, regex-escaped,
    /// spaces → `_`); gtest uses `*/Suite.Name/*` for TEST_P, `Suite/*.Name` for TYPED_TEST, `*/Suite/*.Name` for
    /// TYPED_TEST_P (CIDR patterns, joined with `:`).
    pub fn for_entry(lang: Lang, e: &detect::EntryKind, ws_rel_path: &str) -> FilterArgs {
        todo!()
    }

    /// `A.b$|C.d$`, `^A$|^B$`, `^A$/^s$`, `Suite.T:Suite.U`, pytest ids.
    pub fn for_rerun(lang: Lang, failed: &[Vec<String>]) -> FilterArgs {
        todo!()
    }

    /// Go: `GO_TEST_WRAP_TESTV=1`; Python: `PYTEST_ADDOPTS` junitxml (HG).
    pub fn lang_env(lang: Lang) -> Vec<(String, String)> {
        todo!()
    }
}

pub mod argv {
    use super::filter;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Mode {
        Build,
        Test,
        Run,
        Coverage,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
    pub enum TestOutput {
        #[default]
        All,
        Errors,
        Streamed,
        Summary,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Request {
        pub mode: Mode,
        pub labels: Vec<String>,
        pub filter: filter::FilterArgs,
        pub bazel_flags: Vec<String>,
        pub program_args: Vec<String>,
        /// User env (run-config `env` param, HG `HasEnv`): run → client env of the process; test → `--test_env=K=V`;
        /// build → `--action_env=K=V` (HG warning: changes can invalidate Bazel caches).
        pub env: Vec<(String, String)>,
        pub bep_json: Option<String>,
        pub test_output: TestOutput,
        pub debug: Option<Debug>,
        /// ≥ 7: test configs add `--remote_download_regex` for test.{log,xml,lcov}.
        pub version: Option<gd_core::BazelVersion>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum Debug {
        JavaTest { port: u16 },
        JavaBinary { port: u16 },
    }

    /// Canonical shape: `[cmd, labels…, flags…, (-- program args)]`.
    pub fn args(req: &Request, common: &gd_bazel_cli::Common) -> Vec<String> {
        todo!()
    }

    /// Tests: removes every `--test_output=*`, never uses `--java_debug` (fixed port 5005, KnownFlags.kt:12285), and
    /// adds before any `--`: `--test_arg=--wrapper_script_flag=--debug=<p> --test_output=streamed
    /// --test_strategy=exclusive --test_timeout=9999 --nocache_test_results --test_sharding_strategy=disabled`.
    /// Binaries: inserts `--wrapper_script_flag=--debug=<p>` immediately after `--` (creating `--`), HG
    /// `JvmRunHandler.kt:120-130`.
    pub fn debug_patch(args: &[String], d: &Debug) -> Vec<String> {
        todo!()
    }
}

pub mod configs {
    use super::argv;

    #[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    pub struct ConfigSpec {
        pub id: String,
        pub name: String,
        pub args: Vec<String>,
        pub test: bool,
        pub plugin_tests: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct Prefs {
        pub max: usize,
        pub recent: Vec<String>,
        pub bep_dir: String,
        pub test_output: argv::TestOutput,
    }

    /// Each per-target config gets its own BEP file `<bep_dir>/ids::bep_file_for(id)` (static args, no slot
    /// sharing); ad-hoc configs first, then recent, then tests/binaries by label; ≤ prefs.max; all ids valid (§4.4.1).
    pub fn export(index: &gd_index::TargetIndex, common: &gd_bazel_cli::Common, prefs: &Prefs) -> Vec<ConfigSpec> {
        todo!()
    }
}

pub mod testtree {
    use gd_index::Lang;

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    pub enum TestEvent {
        SuiteStarted {
            id: String,
            parent: Option<String>,
            name: String,
            location: Option<(String, u32)>,
        },
        TestStarted {
            id: String,
            parent: Option<String>,
            name: String,
            location: Option<(String, u32)>,
        },
        Passed {
            id: String,
            duration_ms: Option<u32>,
        },
        Failed {
            id: String,
            duration_ms: Option<u32>,
            message: String,
            expected: Option<String>,
            actual: Option<String>,
        },
        Skipped {
            id: String,
            reason: Option<String>,
        },
        Output {
            id: String,
            text: String,
        },
    }

    /// `test_xml` answers from an in-memory map the plugin fills from the run's BEP (`BepModel::test_xml_locations`,
    /// read in the root's tick, §4.4.4), falling back to the `bazel-testlogs` path guess; it never reads BEP itself.
    pub trait TargetLookup {
        fn lang_of(&self, label: &str) -> Option<Lang>;
        /// XML text ≤ 1 MiB.
        fn test_xml(&mut self, label: &str, shard: u32, run: u32) -> Option<String>;
    }

    /// Partial line, current target block, emitted ids.
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct TestStreamParser {
        partial_line: String,
        current_label: Option<String>,
        emitted: std::collections::BTreeSet<String>,
    }

    impl TestStreamParser {
        pub fn new() -> Self {
            todo!()
        }

        /// Parents always before children.
        pub fn feed(&mut self, chunk: &str, lookup: &mut dyn TargetLookup) -> Vec<TestEvent> {
            todo!()
        }

        pub fn finish(&mut self, lookup: &mut dyn TargetLookup) -> Vec<TestEvent> {
            todo!()
        }
    }

    pub fn select_tests(
        base_args: &[String],
        paths: &[Vec<String>],
        lang_of: &dyn Fn(&str) -> Option<Lang>,
    ) -> Option<Vec<String>> {
        todo!()
    }

    pub mod text {
        //! Per-language console parsers → TestEvent.

        pub trait TextParser {
            fn feed_line(&mut self, label: &str, line: &str) -> Vec<super::TestEvent>;
            fn finish(&mut self, label: &str) -> Vec<super::TestEvent>;
        }

        /// go -v, gtest, junit4 text, pytest -v, unittest -v.
        pub fn parser_for(lang: super::super::detect::Lang) -> Box<dyn TextParser> {
            todo!()
        }
    }
}

pub mod script {
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct ExecutableInfo {
        pub cwd: String,
        pub env: Vec<(String, String)>,
        pub unset: Vec<String>,
        pub argv: Vec<String>,
        pub is_test: bool,
    }

    /// HG `ExecutableInfo.fromBazelRunScript` (bash form).
    pub fn parse_run_script(text: &str) -> Result<ExecutableInfo, String> {
        todo!()
    }
}
