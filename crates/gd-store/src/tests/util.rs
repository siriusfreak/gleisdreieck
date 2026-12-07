//! Test helpers: temp directories, record builders, a random workspace generator.

use crate::{PackageRecord, PkgState, StoreConfig, TargetRecord};
use gd_core::testutil::Lcg;
use gd_index::{EdgeKind, TargetFlags};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static N: AtomicU64 = AtomicU64::new(0);

/// A fresh, empty directory under the system temp dir.
pub(crate) fn tempdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("gd-store-tests").join(format!(
        "{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A small store config (tiny buffers so external sorts spill).
pub(crate) fn cfg(dir: &std::path::Path) -> StoreConfig {
    let mut c = StoreConfig::new(dir);
    c.block_cache_bytes = 1 << 20;
    c.run_buffer_bytes = 1 << 16;
    c
}

pub(crate) fn target(name: &str, kind: &str) -> TargetRecord {
    let (test, exec) = gd_index::guess_kind(kind);
    let mut f = 0;
    if test {
        f |= TargetFlags::TEST;
    }
    if exec {
        f |= TargetFlags::EXECUTABLE;
    }
    TargetRecord {
        name: name.to_string(),
        kind: kind.to_string(),
        flags: TargetFlags(f),
        line: 1,
        tags: Vec::new(),
        srcs: Vec::new(),
        deps: Vec::new(),
        main_class: None,
        test_class: None,
        main: None,
        importpath: None,
        generator: None,
    }
}

pub(crate) fn package(pkg: &str, targets: Vec<TargetRecord>) -> PackageRecord {
    PackageRecord {
        repo: String::new(),
        pkg: pkg.to_string(),
        build_file: if pkg.is_empty() { "BUILD.bazel".into() } else { format!("{pkg}/BUILD.bazel") },
        build_hash: gd_core::fnv1a64(pkg.as_bytes()),
        state: PkgState::Ok,
        loads: Vec::new(),
        targets,
    }
}

const WORDS: &[&str] =
    &["core", "util", "api", "server", "client", "lib", "Test", "main", "proto", "a", "ab", "data", "io", "net", "x"];
const KINDS: &[&str] = &[
    "java_library",
    "java_test",
    "java_binary",
    "py_library",
    "py_binary",
    "py_test",
    "go_library",
    "cc_test",
    "genrule",
];

/// A random workspace: `n_pkgs` packages with random targets, sources and dependencies (including external labels
/// and labels of nonexistent targets).
pub(crate) fn random_workspace(rng: &mut Lcg, n_pkgs: usize, max_targets: usize) -> Vec<PackageRecord> {
    let mut pkgs: Vec<String> = Vec::new();
    while pkgs.len() < n_pkgs {
        let depth = 1 + rng.below(4);
        let p: Vec<&str> = (0..depth).map(|_| WORDS[rng.below(WORDS.len())]).collect();
        let p = p.join("/");
        if !pkgs.contains(&p) {
            pkgs.push(p);
        }
    }
    if rng.below(3) == 0 {
        pkgs.push(String::new());
    }
    // Names per package first, so dependencies can point at real targets.
    let names: Vec<Vec<String>> = pkgs
        .iter()
        .map(|_| {
            let n = 1 + rng.below(max_targets);
            let mut v: Vec<String> = (0..n)
                .map(|i| format!("{}{}{}", WORDS[rng.below(WORDS.len())], ["_", "-", ""][rng.below(3)], i))
                .collect();
            v.sort();
            v.dedup();
            v
        })
        .collect();
    let mut out = Vec::new();
    for (pi, p) in pkgs.iter().enumerate() {
        let mut targets = Vec::new();
        for n in &names[pi] {
            let kind = KINDS[rng.below(KINDS.len())];
            let mut t = target(n, kind);
            t.line = rng.below(300) as u32;
            if rng.below(10) == 0 {
                t.tags.push("manual".into());
                t.flags = t.flags.with(TargetFlags::MANUAL);
            }
            let dir = if p.is_empty() { String::new() } else { format!("{p}/") };
            for s in 0..rng.below(4) {
                let shared = rng.below(5) == 0;
                t.srcs.push(if shared { format!("{dir}shared{}.java", s) } else { format!("{dir}{n}_{s}.java") });
            }
            if rng.below(15) == 0 {
                t.srcs.push(format!("{}/other.py", pkgs[rng.below(pkgs.len())]));
            }
            if kind.starts_with("py_") && rng.below(2) == 0 {
                t.main = Some(format!("{dir}{n}_main.py"));
            }
            for _ in 0..rng.below(6) {
                let q = rng.below(pkgs.len());
                let dn = &names[q];
                let label = if rng.below(12) == 0 {
                    format!("@@ext{}+//lib:x{}", rng.below(3), rng.below(4))
                } else if rng.below(15) == 0 {
                    format!("//{}:missing{}", pkgs[q], rng.below(3))
                } else {
                    format!("//{}:{}", pkgs[q], dn[rng.below(dn.len())])
                };
                let kind = EdgeKind::ALL[rng.below(5)];
                t.deps.push((label, kind));
            }
            if rng.below(8) == 0 {
                t.main_class = Some(format!("com.x.{n}"));
            }
            if rng.below(9) == 0 {
                t.generator = Some((format!("{n}_gen"), "macro".into()));
            }
            targets.push(t);
        }
        let mut pr = package(p, targets);
        if rng.below(20) == 0 {
            pr.build_file = if p.is_empty() { "BUILD".into() } else { format!("{p}/BUILD") };
        }
        if rng.below(10) == 0 {
            pr.loads.push(format!("//tools:defs{}.bzl", rng.below(3)));
        }
        out.push(pr);
    }
    out
}

/// (RSS, physical footprint) of this process in MiB (`ps`, macOS `footprint`; footprint = RSS elsewhere).
pub(crate) fn mem_mib() -> (f64, f64) {
    let pid = std::process::id().to_string();
    let rss = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok())
        .unwrap_or(0.0)
        / 1024.0;
    let fp = std::process::Command::new("footprint")
        .args(["-p", &pid, "-f", "bytes"])
        .output()
        .ok()
        .and_then(|o| {
            let s = String::from_utf8_lossy(&o.stdout).into_owned();
            let i = s.find("Footprint: ")? + 11;
            let rest = s.get(i..)?;
            rest.split_whitespace().next()?.parse::<f64>().ok()
        })
        .map_or(rss, |b| b / 1048576.0);
    (rss, fp)
}

/// Bytes of the regular files below `p` (recursive; missing entries count 0).
pub(crate) fn tree_bytes(p: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.filter_map(Result::ok)
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => tree_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// Bytes below `p` by file-name stem with digits removed (`pkgs-s0000-000003.run` → `pkgs-s-.run`).
pub(crate) fn tree_breakdown(p: &std::path::Path) -> std::collections::BTreeMap<String, u64> {
    let mut m = std::collections::BTreeMap::new();
    fn walk(p: &std::path::Path, m: &mut std::collections::BTreeMap<String, u64>) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.filter_map(Result::ok) {
            match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path(), m),
                Ok(t) if t.is_file() => {
                    let k: String = e.file_name().to_string_lossy().chars().filter(|c| !c.is_ascii_digit()).collect();
                    *m.entry(k).or_insert(0) += e.metadata().map_or(0, |x| x.len());
                }
                _ => {}
            }
        }
    }
    walk(p, &mut m);
    m
}
