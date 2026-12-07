//! Test helpers: a miniature generator output in the `gen-scale` layout (docs/IFACE-CHANGES.md, WP27), a sandbox per
//! test (output user root, scenario state, log) and a runner for the `bazel` binary.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_bazel");
pub const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// A scratch directory removed on drop.
pub struct Sandbox {
    pub root: PathBuf,
}

impl Sandbox {
    pub fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("fbz-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        Self { root }
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if std::env::var_os("FAKE_BAZEL_KEEP_TEST_DIRS").is_none() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// Shape of the miniature generator output.
#[derive(Debug, Clone)]
pub struct MiniGen {
    /// Main packages `p<i>/sub` with `targets` targets each.
    pub packages: usize,
    pub targets: usize,
    /// Broken packages `broken/b<k>` (in `broken.txt`, absent from `packages.tsv`).
    pub broken: usize,
    /// Targets of the external repository `ext_000` (package `lib`).
    pub ext_targets: usize,
}

impl Default for MiniGen {
    fn default() -> Self {
        Self { packages: 4, targets: 5, broken: 1, ext_targets: 3 }
    }
}

pub fn record(label: &str, class: &str, location: &str, name: &str, deps: &[String]) -> String {
    let deps_json: Vec<String> = deps.iter().map(|d| format!("\"{d}\"")).collect();
    let mut attrs = String::new();
    if !deps.is_empty() {
        let _ = write!(
            attrs,
            "{{\"name\":\"deps\",\"type\":\"LABEL_LIST\",\"stringListValue\":[{}],\"explicitlySpecified\":true,\"nodep\":false}},",
            deps_json.join(",")
        );
    }
    format!(
        "{{\"type\":\"RULE\",\"rule\":{{\"name\":\"{label}\",\"ruleClass\":\"{class}\",\"location\":\"{location}\",\"attribute\":[{attrs}\
         {{\"name\":\"name\",\"type\":\"STRING\",\"stringValue\":\"{name}\",\"explicitlySpecified\":true,\"nodep\":false}},\
         {{\"name\":\"$rule_implementation_hash\",\"type\":\"STRING\",\"stringValue\":\"0123abcd\"}}]}}}}"
    )
}

impl MiniGen {
    pub fn pkg(i: usize) -> String {
        format!("p{i}/sub")
    }

    pub fn class(t: usize) -> &'static str {
        if t % 5 == 4 { "my_test" } else { "lib" }
    }

    /// Writes the layout below `dir`; returns the workspace path.
    pub fn write(&self, dir: &Path) -> PathBuf {
        let ws = dir.join("workspace");
        std::fs::create_dir_all(ws.join("tools")).unwrap();
        std::fs::write(ws.join("MODULE.bazel"), "module(name = \"mini\")\n").unwrap();
        std::fs::write(ws.join(".bazelversion"), "8.2.0\n").unwrap();
        let q = dir.join("query");
        std::fs::create_dir_all(q.join("ext")).unwrap();
        let mut ndjson = String::new();
        let mut tsv = String::new();
        let mut pkgs_txt = String::new();
        let mut bep = String::new();
        let bin = "bazel-out/darwin_arm64-fastbuild/bin";
        let config = "cfg0123";
        let mut ordinal = 0usize;
        let mut set_of: BTreeMap<String, usize> = BTreeMap::new();
        let mut pattern_children = Vec::new();
        let mut groups = String::new();
        for i in 0..self.packages {
            let pkg = Self::pkg(i);
            std::fs::create_dir_all(ws.join(&pkg)).unwrap();
            let mut build = String::from("load(\"//tools:defs.bzl\", \"lib\")\n\n");
            let start = ndjson.len();
            for t in 0..self.targets {
                let name = format!("t{t}");
                let label = format!("@@//{pkg}:{name}");
                let mut deps = Vec::new();
                if t > 0 {
                    deps.push(format!("@@//{pkg}:t{}", t - 1));
                }
                if i > 0 && t == 0 {
                    deps.push(format!("@@//{}:t0", Self::pkg(i - 1)));
                }
                let _ = writeln!(build, "lib(name = \"{name}\")");
                ndjson.push_str(&record(
                    &label,
                    Self::class(t),
                    &format!("{pkg}/BUILD.bazel:{}:4", t + 3),
                    &name,
                    &deps,
                ));
                ndjson.push('\n');
                // BEP group (as gen-scale writes it).
                let short = format!("//{pkg}:{name}");
                let info_rel = format!("{bin}/{pkg}/{}.{name}.intellij-info.txt", 1000 + ordinal);
                let info_path = dir.join("infos").join(&info_rel);
                std::fs::create_dir_all(info_path.parent().unwrap()).unwrap();
                std::fs::write(&info_path, format!("{{\"key\":{{\"label\":\"{short}\"}}}}\n")).unwrap();
                let child_sets: Vec<String> = deps
                    .iter()
                    .filter_map(|d| set_of.get(&d.replace("@@//", "//")))
                    .map(|s| format!("{{\"id\":\"{s}\"}}"))
                    .collect();
                let mut set = format!(
                    "{{\"id\":{{\"namedSet\":{{\"id\":\"{ordinal}\"}}}},\"namedSetOfFiles\":{{\"files\":[{{\"name\":\"{pkg}/{}.{name}.intellij-info.txt\",\"uri\":\"file://$EXEC_ROOT/{info_rel}\",\"pathPrefix\":[\"bazel-out\",\"darwin_arm64-fastbuild\",\"bin\"]}}]",
                    1000 + ordinal
                );
                if !child_sets.is_empty() {
                    let _ = write!(set, ",\"fileSets\":[{}]", child_sets.join(","));
                }
                set.push_str("}}\n");
                groups.push_str(&set);
                let _ = writeln!(
                    groups,
                    "{{\"id\":{{\"targetConfigured\":{{\"label\":\"{short}\"}}}},\"children\":[{{\"targetCompleted\":{{\"label\":\"{short}\",\"configuration\":{{\"id\":\"{config}\"}}}}}}],\"configured\":{{\"targetKind\":\"lib rule\"}}}}"
                );
                let _ = writeln!(
                    groups,
                    "{{\"id\":{{\"targetConfigured\":{{\"label\":\"{short}\",\"aspect\":\"//.bazelbsp/config:aspect.bzl%intellij_aspect\"}}}},\"configured\":{{}}}}"
                );
                let _ = writeln!(
                    groups,
                    "{{\"id\":{{\"targetCompleted\":{{\"label\":\"{short}\",\"configuration\":{{\"id\":\"{config}\"}}}}}},\"completed\":{{\"success\":true}}}}"
                );
                let _ = writeln!(
                    groups,
                    "{{\"id\":{{\"targetCompleted\":{{\"label\":\"{short}\",\"aspect\":\"//.bazelbsp/config:aspect.bzl%intellij_aspect\",\"configuration\":{{\"id\":\"{config}\"}}}}}},\"completed\":{{\"success\":true,\"outputGroup\":[{{\"name\":\"intellij-info\",\"fileSets\":[{{\"id\":\"{ordinal}\"}}]}}]}}}}"
                );
                pattern_children.push(format!("{{\"targetConfigured\":{{\"label\":\"{short}\"}}}}"));
                set_of.insert(short, ordinal);
                ordinal += 1;
            }
            std::fs::write(ws.join(&pkg).join("BUILD.bazel"), build).unwrap();
            let _ = writeln!(tsv, "{pkg}\t{start}\t{}\t{}", ndjson.len() - start, self.targets);
            let _ = writeln!(pkgs_txt, "{pkg}");
        }
        let mut broken_txt = String::new();
        for k in 0..self.broken {
            let pkg = format!("broken/b{k}");
            std::fs::create_dir_all(ws.join(&pkg)).unwrap();
            std::fs::write(
                ws.join(&pkg).join("BUILD.bazel"),
                "load(\"//tools:defs.bzl\", \"lib\")\n\nlib(\n    name = \"broken\",\n    srcs = UNDEFINED_SOURCES,\n)\n",
            )
            .unwrap();
            let _ = writeln!(broken_txt, "{pkg}");
        }
        std::fs::write(ws.join("tools/BUILD.bazel"), "").unwrap();
        std::fs::write(ws.join("tools/defs.bzl"), "def lib(**kw):\n    pass\n").unwrap();
        std::fs::write(q.join("main.ndjson"), &ndjson).unwrap();
        std::fs::write(q.join("packages.tsv"), tsv).unwrap();
        std::fs::write(q.join("packages.txt"), pkgs_txt).unwrap();
        std::fs::write(q.join("broken.txt"), broken_txt).unwrap();
        let mut ext = String::new();
        for t in 0..self.ext_targets {
            ext.push_str(&record(
                &format!("@@ext_000+//lib:e{t}"),
                "lib",
                &format!("lib/BUILD.bazel:{}:4", t + 1),
                &format!("e{t}"),
                &[],
            ));
            ext.push('\n');
        }
        std::fs::write(q.join("ext").join("ext_000.ndjson"), ext).unwrap();
        let _ = writeln!(bep, "{{\"id\":{{\"started\":{{}}}},\"started\":{{\"uuid\":\"u\",\"command\":\"build\"}}}}");
        let _ = writeln!(
            bep,
            "{{\"id\":{{\"pattern\":{{\"pattern\":[\"//...\"]}}}},\"children\":[{}]}}",
            pattern_children.join(",")
        );
        let _ = writeln!(
            bep,
            "{{\"id\":{{\"configuration\":{{\"id\":\"{config}\"}}}},\"configuration\":{{\"mnemonic\":\"darwin_arm64-fastbuild\"}}}}"
        );
        bep.push_str(&groups);
        let _ = writeln!(
            bep,
            "{{\"id\":{{\"buildFinished\":{{}}}},\"finished\":{{\"overallSuccess\":true,\"exitCode\":{{\"name\":\"SUCCESS\"}}}}}}"
        );
        let _ = writeln!(bep, "{{\"id\":{{\"buildMetrics\":{{}}}},\"lastMessage\":true}}");
        std::fs::create_dir_all(dir.join("bep")).unwrap();
        std::fs::write(dir.join("bep/sync.json"), bep).unwrap();
        ws
    }
}

/// A test environment: generator output + workspace + output user root + log.
pub struct Env {
    pub sb: Sandbox,
    pub ws: PathBuf,
    pub gen_dir: PathBuf,
    pub our: PathBuf,
    pub log: PathBuf,
    pub scenario: String,
    pub extra_env: Vec<(String, String)>,
}

impl Env {
    /// MiniGen environment with an inline scenario (`{}` = defaults); `time_scale`, `output_user_root` and
    /// `state_dir` are provided by the test unless the scenario sets them.
    pub fn mini(name: &str, g: &MiniGen, scenario: &str) -> Self {
        let sb = Sandbox::new(name);
        let gen_dir = sb.path("gen");
        let ws = g.write(&gen_dir);
        Self::with_ws(sb, ws, gen_dir, scenario)
    }

    pub fn with_ws(sb: Sandbox, ws: PathBuf, gen_dir: PathBuf, scenario: &str) -> Self {
        let our = sb.path("our");
        let log = sb.path("log.jsonl");
        Self { sb, ws, gen_dir, our, log, scenario: scenario.to_string(), extra_env: Vec::new() }
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args)
            .current_dir(&self.ws)
            .env("FAKE_BAZEL_SCENARIO", &self.scenario)
            .env("FAKE_BAZEL_LOG", &self.log)
            .env("FAKE_BAZEL_GENERATOR", &self.gen_dir)
            .env_remove("USE_BAZEL_VERSION")
            .env_remove("FAKE_BAZEL_WORKER")
            .env_remove("FAKE_BAZEL_NO_RELAY")
            .env("TMPDIR", self.sb.path("tmp"));
        let _ = std::fs::create_dir_all(self.sb.path("tmp"));
        for (k, v) in &self.extra_env {
            c.env(k, v);
        }
        c
    }

    /// Runs with `--output_user_root=<our>` prepended.
    pub fn run(&self, args: &[&str]) -> Out {
        let our = format!("--output_user_root={}", self.our.display());
        let mut full = vec![our.as_str()];
        full.extend_from_slice(args);
        let t = Instant::now();
        let o = self.command(&full).output().unwrap();
        Out::of(o, t.elapsed())
    }

    pub fn spawn(&self, args: &[&str]) -> Child {
        let our = format!("--output_user_root={}", self.our.display());
        let mut full = vec![our.as_str()];
        full.extend_from_slice(args);
        self.command(&full).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    }

    pub fn file(&self, rel: &str, text: &str) -> String {
        let p = self.sb.path(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p.display().to_string()
    }

    /// Log records (`event` = start|end).
    pub fn log(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    pub fn ends(&self) -> Vec<serde_json::Value> {
        self.log().into_iter().filter(|v| v["event"] == "end").collect()
    }

    /// The main output base (md5 of the workspace path).
    pub fn main_ob(&self) -> PathBuf {
        let o = self.run(&["info", "output_base"]);
        PathBuf::from(o.stdout.trim())
    }
}

#[derive(Debug)]
pub struct Out {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
}

impl Out {
    pub fn of(o: Output, elapsed: Duration) -> Self {
        Self {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            elapsed,
        }
    }

    pub fn wait(c: Child, start: Instant) -> Self {
        let o = c.wait_with_output().unwrap();
        Self::of(o, start.elapsed())
    }

    pub fn lines(&self) -> Vec<&str> {
        self.stdout.lines().collect()
    }
}

/// Sends a signal to a pid with `/bin/kill`.
pub fn kill(sig: &str, pid: u32) {
    let _ = Command::new("/bin/kill").args([&format!("-{sig}"), &pid.to_string()]).status();
}

/// Waits until `f()` or the timeout.
pub fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}

/// Copies a fixture workspace (`fixtures/<name>`) without its goldens.
pub fn copy_fixture(name: &str, dest: &Path) {
    let src = Path::new(REPO).join("fixtures").join(name);
    copy_tree(&src, dest, true);
}

fn copy_tree(src: &Path, dest: &Path, top: bool) {
    std::fs::create_dir_all(dest).unwrap();
    for e in std::fs::read_dir(src).unwrap().filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if top && (name == "expected" || name.starts_with("bazel-") || name == ".bazelbsp") {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            copy_tree(&p, &dest.join(&name), false);
        } else {
            std::fs::copy(&p, dest.join(&name)).unwrap();
        }
    }
}
