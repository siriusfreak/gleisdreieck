//! Build peaks (§1.4 memory and disk rows; F-5 of the v3 release gate): a base commit gives each run file back as
//! soon as it has consumed it, so the package runs, the files and edges runs and the new segments never all exist at
//! once; a commit that consumed its runs is never resumed from them; a build directory of an older run format is not
//! resumed either.

use super::util::{cfg, random_workspace, tempdir};
use crate::fsutil::{TRACE_HOOK, fp};
use crate::*;
use gd_core::testutil::Lcg;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Run files by kind (`pkgs`, `files`, `edges`).
type Runs = BTreeMap<&'static str, usize>;

/// Run files of the build directories below `dir`.
fn runs(dir: &Path) -> Runs {
    let mut m = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
        if !e.file_name().to_string_lossy().starts_with("build-") {
            continue;
        }
        for f in std::fs::read_dir(e.path()).unwrap().filter_map(Result::ok) {
            let n = f.file_name().to_string_lossy().into_owned();
            if !(n.ends_with(".run") || n.ends_with(".tmp")) {
                continue;
            }
            for k in ["pkgs", "files", "edges"] {
                if n.starts_with(k) {
                    *m.entry(k).or_insert(0) += 1;
                }
            }
        }
    }
    m
}

fn build(dir: &Path, seed: u64) -> (Store, BaseBuilder, usize) {
    let s = Store::open(cfg(dir)).unwrap();
    let mut b = s.begin_base(BaseMeta::default(), None).unwrap();
    let pkgs = random_workspace(&mut Lcg::new(seed), 300, 40);
    let n: usize = pkgs.iter().map(|p| p.targets.len()).sum();
    for (i, sh) in pkgs.chunks(50).enumerate() {
        for p in sh {
            b.add_package(p.clone(), i as u32, 0, 1 + i as u64).unwrap();
        }
        b.shard_done(i as u32, 0).unwrap();
    }
    (s, b, n)
}

#[test]
fn a_commit_gives_back_each_run_once_consumed() {
    let dir = tempdir("peak-release");
    let (mut s, b, n) = build(&dir, 11);
    let seen: Rc<RefCell<Vec<(String, Runs)>>> = Rc::default();
    let (d, log) = (dir.clone(), seen.clone());
    TRACE_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(move |phase| log.borrow_mut().push((phase.into(), runs(&d))))));
    let r = s.commit_base(b);
    TRACE_HOOK.with(|h| *h.borrow_mut() = None);
    r.unwrap();
    assert_eq!(s.snapshot().stats().targets, n as u64);
    let seen = seen.borrow();
    let at = |phase: &str| -> &Runs {
        &seen.iter().find(|(p, _)| p == phase).unwrap_or_else(|| panic!("no phase {phase}: {seen:?}")).1
    };
    let count = |phase: &str, k: &str| at(phase).get(k).copied().unwrap_or(0);
    assert!(count("write: start", "pkgs") >= 6, "{seen:?}");
    // The package pass consumed (and deleted) every package run; the files and edges sorts spilled runs of their own.
    assert_eq!(count("write: packages done", "pkgs"), 0, "{seen:?}");
    assert!(count("write: packages done", "files") >= 2 && count("write: packages done", "edges") >= 2, "{seen:?}");
    assert_eq!(count("finish: files written", "files"), 0, "{seen:?}");
    assert_eq!(count("finish: edges joined", "edges"), 0, "{seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_commit_that_consumed_its_runs_is_not_resumed() {
    let dir = tempdir("peak-noresume");
    let (mut s, b, n) = build(&dir, 12);
    let resume = b.resume_point();
    assert_eq!(resume.done.len(), 6);
    let old_dir: PathBuf = dir.join(format!("build-{}", resume.generation));
    // A crash after the segments were written: the package runs are gone.
    fp::arm("commit.segments", 0);
    assert!(s.commit_base(b).is_err());
    fp::disarm();
    drop(s);
    let mut s = Store::open(cfg(&dir)).unwrap();
    let b = s.begin_base(BaseMeta::default(), Some(resume.clone())).unwrap();
    let r = b.resume_point();
    assert!(r.done.is_empty(), "resumed from consumed runs: {r:?}");
    assert_ne!(r.generation, resume.generation);
    assert!(!old_dir.exists(), "the consumed build directory is removed");
    drop(b);
    // The daemon then re-runs every shard.
    let mut b = s.begin_base(BaseMeta::default(), Some(r)).unwrap();
    let pkgs = random_workspace(&mut Lcg::new(12), 300, 40);
    for p in pkgs {
        b.add_package(p, 0, 0, 1).unwrap();
    }
    b.shard_done(0, 0).unwrap();
    s.commit_base(b).unwrap();
    assert_eq!(s.snapshot().stats().targets, n as u64);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_build_of_another_run_format_is_not_resumed() {
    let dir = tempdir("peak-format");
    let (s, b, _) = build(&dir, 13);
    let resume = b.resume_point();
    drop(b);
    // As written by a v3.0 daemon: no `runs` field.
    let bj = dir.join(format!("build-{}", resume.generation)).join("build.json");
    let mut j: serde_json::Value = serde_json::from_slice(&std::fs::read(&bj).unwrap()).unwrap();
    assert_eq!(j["runs"], 2);
    j.as_object_mut().unwrap().remove("runs");
    std::fs::write(&bj, serde_json::to_vec(&j).unwrap()).unwrap();
    let b = s.begin_base(BaseMeta::default(), Some(resume.clone())).unwrap();
    assert!(b.resume_point().done.is_empty());
    assert!(!bj.exists());
    drop(b);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
