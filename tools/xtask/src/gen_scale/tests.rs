//! Tests of `xtask gen-scale` (WP27). The `matches_recorded_bazel_*` tests pin the generator to real Bazel output
//! recorded with `scripts/perf-daemon.sh --shape-check` (Bazel 7.5.0, 8.2.0, 9.3.3).

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

/// A fresh directory under the system temp dir (removed by [`Tmp`]'s `Drop`).
struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join("gd-gen-scale-tests").join(format!(
            "{}-{}-{name}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn args(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

fn plan(s: &str) -> Plan {
    Plan::new(Config::parse(&args(&format!("--out /nonexistent {s}"))).unwrap()).unwrap()
}

/// The main-repo NDJSON, generated in memory (no files).
fn ndjson(p: &Plan) -> String {
    let mut out = Vec::new();
    for i in 0..p.n_pkg {
        p.package_ndjson(&p.package(i), &mut out).unwrap();
    }
    let mut s = String::from_utf8(out).unwrap();
    p.tools_ndjson(&mut s);
    s
}

fn generate(dir: &Path, s: &str) -> Plan {
    let p = Plan::new(Config::parse(&args(&format!("--out {} {s}", dir.display()))).unwrap()).unwrap();
    p.generate().unwrap();
    p
}

fn walk(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn rec(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if p.is_dir() {
                rec(base, &p, out);
            } else {
                out.insert(p.strip_prefix(base).unwrap().display().to_string(), fs::read(&p).unwrap());
            }
        }
    }
    let mut m = BTreeMap::new();
    rec(dir, dir, &mut m);
    m
}

fn records(text: &str) -> Vec<serde_json::Value> {
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn attr<'a>(rec: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    rec.pointer("/rule/attribute")?.as_array()?.iter().find(|a| a["name"] == name)
}

fn list(rec: &serde_json::Value, name: &str) -> Vec<String> {
    attr(rec, name)
        .and_then(|a| a.get("stringListValue"))
        .and_then(|v| v.as_array())
        .map(|v| v.iter().map(|s| s.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

/// Parameters of the 1 000-target workspace whose query output was recorded from real Bazel.
const SHAPE_ARGS: &str = "--targets 1000 --profile realistic --huge-package 100 --ext-repos 3 --ext-targets 60 \
                          --broken-packages 1 --seed 7";

// ---------------------------------------------------------------------------------------------------------------

#[test]
fn counts_sum_to_targets_for_many_shapes() {
    for s in [
        "--targets 1",
        "--targets 7 --packages 7",
        "--targets 1000",
        "--targets 1000 --packages 999",
        "--targets 20000 --huge-package 5000",
        "--targets 20000 --huge-package 5000 --broken-packages 3",
        "--targets 100003 --packages 4321 --profile realistic",
    ] {
        let p = plan(s);
        let total: usize = (0..p.n_pkg).map(|i| p.count(i)).sum();
        assert_eq!(total, p.cfg.targets, "{s}");
        assert!((0..p.n_pkg).filter(|i| !p.is_huge(*i)).all(|i| p.count(i) >= 1), "{s}: empty package");
        assert_eq!(*p.offsets.last().unwrap(), p.cfg.targets as u64, "{s}");
    }
}

#[test]
fn package_paths_are_unique_sorted_and_in_depth_range() {
    let p = plan("--targets 200000 --packages 70000 --depth 3..6");
    let paths: Vec<String> = (0..p.n_pkg).map(|i| p.path(i)).collect();
    assert!(paths.windows(2).all(|w| w[0] < w[1]), "index order must equal path order");
    for path in &paths {
        let depth = path.split('/').count();
        assert!((p.levels as usize..=6.max(p.levels as usize)).contains(&depth), "{path}");
        assert!(!path.starts_with("tools") && !path.starts_with("third_party"), "{path}");
    }
    let list = p.package_list();
    assert!(list.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn labels_are_about_label_len_and_names_unique() {
    let p = plan("--targets 20000 --label-len 50");
    let mut total = 0usize;
    let mut n = 0usize;
    for i in 0..p.n_pkg {
        let pkg = p.package(i);
        let names: BTreeSet<&str> = pkg.targets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names.len(), pkg.targets.len(), "duplicate target names in {}", pkg.path);
        for t in &pkg.targets {
            total += 3 + pkg.path.len() + t.name.len();
            n += 1;
            // O(1) addressing agrees with the package model.
            assert_eq!(p.name(i, t.k, pkg.path.len()), t.name);
            assert_eq!(p.kind(i, t.k), t.kind);
        }
    }
    let avg = total as f64 / n as f64;
    assert!((45.0..=58.0).contains(&avg), "average label length {avg}");
}

#[test]
fn ratios_are_roughly_respected() {
    let p = plan("--targets 50000 --profile realistic --huge-package 0 --ext-repos 0");
    let (mut macro_n, mut glob_n, mut sel_n, mut manual_n, mut deps_n, mut total) = (0, 0, 0, 0, 0, 0);
    let mut kinds = [0usize; 3];
    let mut plain_build = 0;
    for i in 0..p.n_pkg {
        let pkg = p.package(i);
        plain_build += usize::from(pkg.build_name == "BUILD");
        for t in &pkg.targets {
            total += 1;
            macro_n += usize::from(t.generator.is_some());
            glob_n += usize::from(t.glob.is_some());
            sel_n += usize::from(t.select.is_some());
            manual_n += usize::from(t.tags.contains(&"manual"));
            deps_n += t.deps.len();
            kinds[t.kind as usize] += 1;
        }
    }
    let f = |x: usize| x as f64 / total as f64;
    assert!((0.15..0.25).contains(&f(macro_n)), "macro {}", f(macro_n));
    assert!((0.45..0.55).contains(&f(glob_n)), "glob {}", f(glob_n));
    assert!((0.07..0.11).contains(&f(sel_n)), "select {}", f(sel_n));
    assert!((0.01..0.03).contains(&f(manual_n)), "manual {}", f(manual_n));
    assert!((4.0..9.0).contains(&(deps_n as f64 / total as f64)), "deps/target {}", deps_n as f64 / total as f64);
    assert!((0.66..0.74).contains(&f(kinds[0])), "lib share {}", f(kinds[0]));
    let plain = plain_build as f64 / p.n_pkg as f64;
    assert!((0.02..0.08).contains(&plain), "plain BUILD share {plain}");
}

#[test]
fn closure_is_bounded_by_component_and_core() {
    // Cross-package deps stay inside the 128-package component or go to the core: no repository-wide chains.
    let p = plan("--targets 60000 --packages 3000 --closure-ratio 0.05");
    for i in (0..p.n_pkg).step_by(37) {
        let pkg = p.package(i);
        let comp = p.component_start(i);
        for t in &pkg.targets {
            for d in t.deps.iter().chain(&t.runtime_deps) {
                let ord = d.ordinal.unwrap();
                let j = p.offsets.partition_point(|o| *o <= ord) - 1;
                assert!(j <= i, "dep to a later package");
                assert!(j >= comp || j < p.n_core, "{} -> package {j} outside component {comp}", pkg.path);
            }
        }
    }
}

#[test]
fn ndjson_is_self_consistent() {
    let p = plan(SHAPE_ARGS);
    let text = ndjson(&p);
    let recs = records(&text);
    let order: Vec<&str> = recs.iter().map(|r| r["rule"]["name"].as_str().unwrap()).collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "records sorted by label, as Bazel prints them");
    let names: BTreeSet<String> = recs.iter().map(|r| r["rule"]["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names.len(), recs.len(), "duplicate records");
    assert_eq!(recs.len(), p.cfg.targets - p.count(p.n_pkg - 1) + 1, "all but the broken package, plus //tools:opt");
    let mut select_seen = false;
    for r in &recs {
        let attrs = r["rule"]["attribute"].as_array().unwrap();
        let order: Vec<&str> = attrs.iter().map(|a| a["name"].as_str().unwrap()).collect();
        let plain: Vec<&str> = order.iter().copied().filter(|n| !n.starts_with('$')).collect();
        let mut sorted = plain.clone();
        sorted.sort_unstable();
        assert_eq!(plain, sorted, "attributes sorted by name");
        assert!(order.iter().position(|n| n.starts_with('$')).is_none_or(|i| i == order.len() - 1));
        let name = r["rule"]["name"].as_str().unwrap();
        let pkg = name.trim_start_matches("@@//").split(':').next().unwrap();
        for d in list(r, "deps").iter().chain(&list(r, "runtime_deps")) {
            if d.starts_with("@@//") {
                assert!(names.contains(d), "{name}: dangling dep {d}");
            } else {
                assert!(d.starts_with("@@ext_"), "{d}");
            }
        }
        let deps = list(r, "deps");
        assert_eq!(deps.iter().collect::<BTreeSet<_>>().len(), deps.len(), "{name}: duplicate deps");
        for f in list(r, "srcs") {
            assert!(f.starts_with(&format!("@@//{pkg}:")), "{name}: src {f} outside the package");
        }
        select_seen |= deps.len() >= 3;
        let loc = r["rule"]["location"].as_str().unwrap();
        assert!(loc.starts_with(&format!("{pkg}/BUILD")), "{loc}");
    }
    assert!(select_seen);
}

#[test]
fn same_seed_same_bytes_independent_of_threads() {
    let a = Tmp::new("a");
    let b = Tmp::new("b");
    let c = Tmp::new("c");
    let common = "--targets 3000 --profile realistic --huge-package 300 --ext-repos 3 --ext-targets 90 \
                  --broken-packages 1 --emit all";
    generate(&a.0, &format!("{common} --threads 1"));
    generate(&b.0, &format!("{common} --threads 6"));
    let (ta, tb) = (walk(&a.0), walk(&b.0));
    assert!(ta.len() > 3000, "files: {}", ta.len());
    assert_eq!(ta.keys().collect::<Vec<_>>(), tb.keys().collect::<Vec<_>>());
    for (k, v) in &ta {
        assert!(tb.get(k) == Some(v), "{k} differs");
    }
    generate(&c.0, &format!("{common} --seed 2"));
    let tc = walk(&c.0);
    assert_ne!(ta.get("query/main.ndjson"), tc.get("query/main.ndjson"));
}

#[test]
fn workspace_matches_ndjson_locations_globs_and_files() {
    let d = Tmp::new("ws");
    let p = generate(&d.0, &format!("{SHAPE_ARGS} --emit workspace,query-ndjson"));
    let ws = d.0.join("workspace");
    let text = fs::read_to_string(d.0.join("query/main.ndjson")).unwrap();
    assert_eq!(text, ndjson(&p), "file output equals in-memory output");
    for r in records(&text) {
        let loc = r["rule"]["location"].as_str().unwrap();
        let mut it = loc.rsplitn(3, ':');
        let col: usize = it.next().unwrap().parse().unwrap();
        let line: usize = it.next().unwrap().parse().unwrap();
        let file = it.next().unwrap();
        let build = fs::read_to_string(ws.join(file)).unwrap();
        let l = build.lines().nth(line - 1).unwrap();
        assert_eq!(l.as_bytes()[col - 1], b'(', "{loc}: {l}");
        let call = &l[..col - 1];
        let class = r["rule"]["ruleClass"].as_str().unwrap();
        assert!(call == class || call == "group" || call == "bulk", "{loc}: {call} vs {class}");
        // Every source label exists on disk (globs need them; realistic profile has sources).
        let pkg = file.rsplit_once('/').unwrap().0;
        for f in list(&r, "srcs") {
            let name = f.rsplit(':').next().unwrap();
            assert!(ws.join(pkg).join(name).is_file(), "{f}");
        }
    }
    // Glob patterns select exactly the target's own sources.
    for i in 0..p.n_pkg {
        let pkg = p.package(i);
        let files: Vec<String> = fs::read_dir(ws.join(&pkg.path))
            .map(|rd| rd.map(|e| e.unwrap().file_name().into_string().unwrap()).collect())
            .unwrap_or_default();
        for t in pkg.targets.iter().filter(|t| t.glob.is_some()) {
            let pat = t.glob.as_ref().unwrap();
            let (pre, suf) = pat.split_once('*').unwrap();
            let mut hit: Vec<String> =
                files.iter().filter(|f| f.starts_with(pre) && f.ends_with(suf) && !f.contains('/')).cloned().collect();
            hit.sort();
            assert_eq!(hit, t.srcs, "{}:{}", pkg.path, t.name);
        }
    }
    let module = fs::read_to_string(ws.join("MODULE.bazel")).unwrap();
    assert!(module.contains("local_path_override(module_name = \"ext_002\""));
    assert!(ws.join("third_party/ext/ext_000/p000/BUILD.bazel").is_file());
    assert_eq!(fs::read_to_string(ws.join(".bazelversion")).unwrap(), "8.2.0\n");
    let pkgs = fs::read_to_string(d.0.join("query/packages.txt")).unwrap();
    assert!(pkgs.lines().any(|l| l == "tools") && !pkgs.lines().any(|l| l.starts_with("tools/bzl")));
    assert_eq!(pkgs.lines().count(), p.n_pkg - 1 + 1);
    assert!(ws.join("tools/bzl/l0/BUILD.bazel").is_file());
    // packages.tsv slices main.ndjson exactly.
    let tsv = fs::read_to_string(d.0.join("query/packages.tsv")).unwrap();
    for row in tsv.lines() {
        let f: Vec<&str> = row.split('\t').collect();
        let (off, len, n): (usize, usize, usize) =
            (f[1].parse().unwrap(), f[2].parse().unwrap(), f[3].parse().unwrap());
        let slice = &text[off..off + len];
        assert_eq!(slice.lines().count(), n);
        assert!(slice.lines().all(|l| l.contains(&format!("\"@@//{}:", f[0]))), "{row}");
    }
}

#[test]
fn bep_and_infos_are_well_formed() {
    let d = Tmp::new("bep");
    let p = generate(&d.0, "--targets 2000 --huge-package 200 --emit bep-json,infos --manual-ratio 0.1");
    let bep = fs::read_to_string(d.0.join("bep/sync.json")).unwrap();
    let mut defined = BTreeSet::new();
    let mut configured = 0;
    let mut pattern_children = 0;
    let lines: Vec<&str> = bep.lines().collect();
    for (n, l) in lines.iter().enumerate() {
        let v: serde_json::Value = serde_json::from_str(l).unwrap();
        let id = v["id"].as_object().unwrap();
        if let Some(ns) = id.get("namedSet") {
            for s in v["namedSetOfFiles"]["fileSets"].as_array().into_iter().flatten() {
                assert!(defined.contains(s["id"].as_str().unwrap()), "fileSet {s} used before definition");
            }
            defined.insert(ns["id"].as_str().unwrap().to_string());
        }
        if id.contains_key("pattern") {
            pattern_children = v["children"].as_array().unwrap().len();
        }
        if let Some(tc) = id.get("targetCompleted")
            && tc.get("aspect").is_some()
        {
            let set = v["completed"]["outputGroup"][0]["fileSets"][0]["id"].as_str().unwrap();
            assert!(defined.contains(set));
            configured += 1;
        }
        assert_eq!(v.get("lastMessage").is_some(), n == lines.len() - 1);
    }
    assert_eq!(defined.len(), p.cfg.targets);
    assert_eq!(configured, pattern_children);
    assert!(configured < p.cfg.targets && configured > p.cfg.targets * 8 / 10);
    let infos = walk(&d.0.join("infos"));
    assert_eq!(infos.len(), p.cfg.targets);
    for (path, bytes) in infos.iter().take(500) {
        let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
        let label = v["key"]["label"].as_str().unwrap();
        assert!(path.ends_with(&format!(".{}.intellij-info.txt", label.rsplit(':').next().unwrap())), "{path}");
        assert!(path.starts_with("bazel-out/darwin_arm64-fastbuild/bin/"));
    }
}

#[test]
fn compare_reports_shape_and_value_differences() {
    let p = plan("--targets 200 --select-ratio 0.3");
    let text = ndjson(&p);
    let d = compare_ndjson(&text, &text).unwrap();
    assert!(d.structural_ok() && d.value.is_empty() && d.matched == d.bazel);
    // The rule hash value is ignored, everything else counts.
    let rehashed = text.replace(&p.rule_hash, &"0".repeat(64));
    assert!(compare_ndjson(&text, &rehashed).unwrap().value.is_empty());
    let changed = text.replacen("\"ruleClass\":\"lib\"", "\"ruleClass\":\"lob\"", 1);
    let d = compare_ndjson(&text, &changed).unwrap();
    assert!(d.structural_ok() && d.value.len() == 1);
    let reshaped = text.replacen("\"explicitlySpecified\":true,", "", 1);
    assert_eq!(compare_ndjson(&text, &reshaped).unwrap().shape.len(), 1);
    let fewer: String = text.lines().skip(1).map(|l| format!("{l}\n")).collect();
    let d = compare_ndjson(&text, &fewer).unwrap();
    assert!(!d.structural_ok() && d.extra.len() == 1);
    assert_eq!(ndjson_digest(&text).unwrap(), ndjson_digest(&rehashed).unwrap());
}

#[test]
fn bazel7_uses_tilde_canonical_names() {
    let text = ndjson(&plan(&format!("{SHAPE_ARGS} --bazel-version 7.5.0")));
    assert!(text.contains("@@ext_000~//") || text.contains("@@ext_001~//") || text.contains("@@ext_002~//"));
    assert!(!text.contains("+//"));
}

#[test]
fn argument_errors() {
    let bad = |s: &str| Config::parse(&args(s)).unwrap_err();
    assert!(bad("--targets 10").contains("--out"));
    assert!(bad("--out x").contains("--targets"));
    assert!(bad("--out x --targets 10 --glob-ratio 0.5").contains("--with-sources"));
    assert!(bad("--out x --targets 10 --kinds lib:0").contains("zero"));
    assert!(bad("--out x --targets 10 --emit nope").contains("nope"));
    assert!(bad("--out x --targets 10 --select-ratio 2").contains("0..=1"));
    assert!(bad("--out x --targets 10 --depth 5..2").contains("--depth"));
    assert!(bad("--out x --targets 10 --frobnicate 1").contains("unknown"));
    let c = Config::parse(&args("--out=x --targets=10 --profile=realistic")).unwrap();
    assert!(c.with_sources && c.huge_package == 100_000 && c.ext_repos == 50);
    let e = Plan::new(Config::parse(&args("--out x --targets 10 --packages 5 --broken-packages 9")).unwrap());
    assert!(e.unwrap_err().contains("broken"));
}

#[test]
fn force_replaces_only_generator_output() {
    let d = Tmp::new("force");
    generate(&d.0, "--targets 50 --emit query-ndjson");
    fs::write(d.0.join("keep.txt"), "x").unwrap();
    let again = Config::parse(&args(&format!("--out {} --targets 50 --emit query-ndjson", d.0.display()))).unwrap();
    assert!(Plan::new(again).unwrap().generate().unwrap_err().contains("--force"));
    generate(&d.0, "--targets 60 --emit query-ndjson --force");
    assert!(d.0.join("keep.txt").is_file());
}

/// `(bazel version, records, digest)` of `bazel query 'kind(rule, //...)'` with the T1 flags on the workspace
/// generated with [`SHAPE_ARGS`] and `--bazel-version <v>`, recorded by `scripts/perf-daemon.sh --shape-check`.
const RECORDED: &[(&str, usize, &str)] = &[
    ("7.5.0", 983, "044861b30f583873efbe9b06e47dd15c"),
    ("8.2.0", 983, "629adf0e5744c4f92590460e4f625e66"),
    ("9.3.3", 983, "629adf0e5744c4f92590460e4f625e66"),
];

#[test]
fn matches_recorded_bazel_query_output() {
    for (version, n, digest) in RECORDED {
        let text = ndjson(&plan(&format!("{SHAPE_ARGS} --bazel-version {version}")));
        let (gn, gd) = ndjson_digest(&text).unwrap();
        assert_eq!((gn, gd.as_str()), (*n, *digest), "Bazel {version}: generator output no longer matches");
    }
}

#[test]
fn java_hash_matches_java() {
    assert_eq!(java_hash(""), 0);
    assert_eq!(java_hash("hello"), 99_162_322);
    assert_eq!(java_hash("//tools:hello"), "//tools:hello".chars().fold(0i32, |h, c| h.wrapping_mul(31) + c as i32));
}

/// R1M generation must take ≤ 60 s (§12.3); 100 k targets of NDJSON in memory ≤ 6 s × 3.
#[test]
#[ignore]
fn perf_gen_scale_ndjson_100k() {
    let p = plan("--targets 100000 --profile realistic --ext-repos 0");
    let t = Instant::now();
    let text = ndjson(&p);
    let secs = t.elapsed().as_secs_f64();
    println!("perf_gen_scale_ndjson_100k: {secs:.2} s, {} bytes", text.len());
    assert!(secs <= 18.0, "{secs} s");
}
