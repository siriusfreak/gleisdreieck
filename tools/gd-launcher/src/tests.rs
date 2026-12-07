//! Unit tests of the engine lookup (§3.1).

use super::*;
use std::os::unix::fs::PermissionsExt;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gdl-unit-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn exe(p: &Path, mode: u32) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn candidate_order() {
    let c = candidates(Path::new("/opt/homebrew/bin/gleisdreieck-daemon"), Some(Path::new("/c/x/bin/l")));
    let c: Vec<_> = c.iter().map(|p| p.to_string_lossy().to_string()).collect();
    assert_eq!(
        c,
        [
            "/opt/homebrew/bin/gleisdreieckd",
            "/opt/homebrew/bin/../libexec/gleisdreieck/gleisdreieckd",
            "/c/x/bin/gleisdreieckd",
            "/c/x/bin/../libexec/gleisdreieck/gleisdreieckd",
        ]
    );
    assert_eq!(candidates(Path::new("/a/l"), None).len(), 2);
}

#[test]
fn trust_rules() {
    let d = tmp("trust");
    let uid = sys::getuid();
    let ok = d.join("ok/gleisdreieckd");
    exe(&ok, 0o755);
    assert!(lookup::trusted(&ok, uid));
    // Owned by somebody else (neither us nor root).
    assert!(!lookup::trusted(&ok, uid + 1));
    let gw = d.join("gw/gleisdreieckd");
    exe(&gw, 0o775);
    assert!(!lookup::trusted(&gw, uid));
    let ww = d.join("ww/gleisdreieckd");
    exe(&ww, 0o757);
    assert!(!lookup::trusted(&ww, uid));
    let noexec = d.join("nx/gleisdreieckd");
    exe(&noexec, 0o644);
    assert!(!lookup::trusted(&noexec, uid));
    let dir = d.join("gwdir/gleisdreieckd");
    exe(&dir, 0o755);
    std::fs::set_permissions(d.join("gwdir"), std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(!lookup::trusted(&dir, uid));
    std::fs::create_dir_all(d.join("isdir/gleisdreieckd")).unwrap();
    assert!(!lookup::trusted(&d.join("isdir/gleisdreieckd"), uid));
    assert!(!lookup::trusted(&d.join("missing/gleisdreieckd"), uid));
    // A safe link into an unsafe directory is refused (the realpath's directory counts too).
    let link = d.join("ok/linked");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert!(!lookup::trusted(&link, uid));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn find_engine_order_and_debug_env() {
    let d = tmp("find");
    let uid = sys::getuid();
    let launcher = d.join("bin/gleisdreieck-daemon");
    exe(&launcher, 0o755);
    let tarball = d.join("libexec/gleisdreieck/gleisdreieckd");
    exe(&tarball, 0o755);
    assert_eq!(lookup::find_engine(&launcher, None, uid), Some(d.join("bin/../libexec/gleisdreieck/gleisdreieckd")));
    let flat = d.join("bin/gleisdreieckd");
    exe(&flat, 0o755);
    assert_eq!(lookup::find_engine(&launcher, None, uid), Some(flat.clone()));
    std::fs::remove_file(&flat).unwrap();
    std::fs::remove_dir_all(d.join("libexec")).unwrap();
    assert_eq!(lookup::find_engine(&launcher, None, uid), None);
    let dbg = d.join("dbg/gleisdreieckd");
    exe(&dbg, 0o755);
    assert_eq!(lookup::find_engine(&launcher, Some(&dbg), uid), Some(dbg.clone()));
    // Relative debug paths are ignored.
    assert_eq!(lookup::find_engine(&launcher, Some(Path::new("dbg/gleisdreieckd")), uid), None);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn json_escaping() {
    assert_eq!(json_str("a\"b\\c\n"), r#""a\"b\\c\u000a""#);
    assert_eq!(json_str("ü"), "\"ü\"");
}

/// §10.1: the crate denies `unsafe` (only the `sys` module is allowed it), and so does the daemon binary's root.
#[test]
fn unsafe_is_denied_at_the_crate_roots() {
    let launcher = include_str!("main.rs");
    assert!(launcher.contains("\n#![deny(unsafe_code)]"), "gd-launcher main.rs lost #![deny(unsafe_code)]");
    assert_eq!(launcher.matches("#[allow(unsafe_code)]").count(), 1, "only `mod sys` may allow unsafe");
    let daemon = include_str!("../../../crates/gd-daemon/src/main.rs");
    assert!(daemon.contains("\n#![deny(unsafe_code)]"), "gleisdreieckd main.rs lost #![deny(unsafe_code)]");
}
