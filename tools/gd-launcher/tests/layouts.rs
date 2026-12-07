//! The launcher binary in the install layouts of §3.1 (cargo, install.sh, release tarball, Homebrew with symlinked
//! `bin/`, a launcher symlinked from elsewhere): it finds the engine, `exec`s it (same pid, same argv) and tells it
//! where the launcher is; without an engine it prints the frozen `engine_missing` line and exits 3. Debug launchers
//! honour `$GLEISDREIECK_ENGINE`, release launchers ignore it (run `cargo test --release -p gd-launcher` for that half).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

const LAUNCHER: &str = env!("CARGO_BIN_EXE_gleisdreieck-daemon");

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gdl-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn engine(p: &Path, tag: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, format!("#!/bin/sh\necho \"{tag} pid=$$ launcher=$GLEISDREIECK_LAUNCHER args=$*\"\n")).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn install_launcher(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::copy(LAUNCHER, p).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Runs `launcher ensure --project /x --json`; returns (stdout, exit code, child pid).
fn run(launcher: &Path, env: &[(&str, &Path)]) -> (String, i32, u32) {
    let mut cmd = Command::new(launcher);
    cmd.args(["ensure", "--project", "/x y", "--json"]).env_remove("GLEISDREIECK_ENGINE");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let child = cmd.stdout(std::process::Stdio::piped()).spawn().unwrap();
    let pid = child.id();
    let out = child.wait_with_output().unwrap();
    (String::from_utf8(out.stdout).unwrap(), out.status.code().unwrap_or(-1), pid)
}

#[test]
fn cargo_and_install_sh_layout() {
    let d = tmp("flat");
    let l = d.join("bin/gleisdreieck-daemon");
    install_launcher(&l);
    engine(&d.join("bin/gleisdreieckd"), "flat");
    let (out, code, pid) = run(&l, &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.trim(), format!("flat pid={pid} launcher={} args=ensure --project /x y --json", l.display()));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn tarball_layout() {
    let d = tmp("tar");
    let l = d.join("gleisdreieck-3.0.0/bin/gleisdreieck-daemon");
    install_launcher(&l);
    engine(&d.join("gleisdreieck-3.0.0/libexec/gleisdreieck/gleisdreieckd"), "tarball");
    let (out, code, _) = run(&l, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("tarball pid="), "{out}");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn homebrew_symlinked_bin_layout() {
    let d = tmp("brew");
    let cellar_l = d.join("Cellar/gleisdreieck-daemon/1.0/bin/gleisdreieck-daemon");
    install_launcher(&cellar_l);
    let cellar_e = d.join("Cellar/gleisdreieck/3.0.0/bin/gleisdreieckd");
    engine(&cellar_e, "brew");
    std::fs::create_dir_all(d.join("bin")).unwrap();
    symlink("../Cellar/gleisdreieck-daemon/1.0/bin/gleisdreieck-daemon", d.join("bin/gleisdreieck-daemon")).unwrap();
    symlink("../Cellar/gleisdreieck/3.0.0/bin/gleisdreieckd", d.join("bin/gleisdreieckd")).unwrap();
    // The host spawns the pinned path with only its parent canonicalised: D = <prefix>/bin.
    let (out, code, _) = run(&d.join("bin/gleisdreieck-daemon"), &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("brew pid="), "{out}");
    assert!(out.contains(&format!("launcher={}/bin/gleisdreieck-daemon", d.display())), "{out}");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn launcher_symlinked_from_elsewhere() {
    let d = tmp("elsewhere");
    let real = d.join("opt/gd/bin/gleisdreieck-daemon");
    install_launcher(&real);
    engine(&d.join("opt/gd/libexec/gleisdreieck/gleisdreieckd"), "real-libexec");
    std::fs::create_dir_all(d.join("home/bin")).unwrap();
    symlink(&real, d.join("home/bin/gleisdreieck-daemon")).unwrap();
    let (out, code, _) = run(&d.join("home/bin/gleisdreieck-daemon"), &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("real-libexec pid="), "{out}");
    // D wins over R.
    engine(&d.join("home/bin/gleisdreieckd"), "next-to-link");
    let (out, _, _) = run(&d.join("home/bin/gleisdreieck-daemon"), &[]);
    assert!(out.starts_with("next-to-link pid="), "{out}");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn engine_missing_and_unsafe_engine() {
    let d = tmp("missing");
    let l = d.join("bin/gleisdreieck-daemon");
    install_launcher(&l);
    let (out, code, _) = run(&l, &[]);
    assert_eq!(code, 3);
    let line: serde_like::Line = serde_like::parse(&out);
    assert_eq!(line.code, "engine_missing");
    assert!(!line.ok);
    // A group-writable engine is refused like a missing one.
    let e = d.join("bin/gleisdreieckd");
    engine(&e, "gw");
    std::fs::set_permissions(&e, std::fs::Permissions::from_mode(0o775)).unwrap();
    let (out, code, _) = run(&l, &[]);
    assert_eq!(code, 3, "{out}");
    assert!(out.contains("\"code\":\"engine_missing\""), "{out}");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn debug_engine_env_only_in_debug_builds() {
    let d = tmp("dbgenv");
    let l = d.join("bin/gleisdreieck-daemon");
    install_launcher(&l);
    let e = d.join("elsewhere/gleisdreieckd");
    engine(&e, "from-env");
    let (out, code, _) = run(&l, &[("GLEISDREIECK_ENGINE", &e)]);
    if cfg!(debug_assertions) {
        assert_eq!(code, 0, "{out}");
        assert!(out.starts_with("from-env pid="), "{out}");
    } else {
        assert_eq!(code, 3, "release launchers ignore $GLEISDREIECK_ENGINE: {out}");
        assert!(out.contains("engine_missing"), "{out}");
    }
    // A found engine always wins over the variable.
    engine(&d.join("bin/gleisdreieckd"), "next-to-launcher");
    let (out, _, _) = run(&l, &[("GLEISDREIECK_ENGINE", &e)]);
    assert!(out.starts_with("next-to-launcher pid="), "{out}");
    std::fs::remove_dir_all(&d).unwrap();
}

/// A tiny parser for the one-line JSON (the launcher has no serde; neither does this test).
mod serde_like {
    pub struct Line {
        pub ok: bool,
        pub code: String,
    }
    pub fn parse(s: &str) -> Line {
        let s = s.trim();
        assert!(s.starts_with('{') && s.ends_with('}') && s.lines().count() == 1, "{s}");
        let code = s.split("\"code\":\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or_default().to_string();
        Line { ok: s.contains("\"ok\":true"), code }
    }
}
