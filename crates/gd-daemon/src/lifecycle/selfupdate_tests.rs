use super::*;

const TEST_KEY: &str = include_str!("selfupdate_testdata/test-key.pub");
const SUMS: &[u8] = include_bytes!("selfupdate_testdata/SHA256SUMS");
const SIG: &str = include_str!("selfupdate_testdata/SHA256SUMS.sig");
/// The tarball the test SHA256SUMS lists for 9.9.9 / aarch64-apple-darwin.
const TARBALL: &[u8] = b"fake tarball\n";

fn env(home: &str) -> Env {
    Env { home: home.into(), ..Env::default() }
}

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gd-selfupdate-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

#[test]
fn versions_compare() {
    let v = |s: &str| Version::parse(s).unwrap();
    assert_eq!(v("daemon-v0.2.2").text(), "0.2.2");
    assert_eq!(v("v1.10.0").nums, [1, 10, 0]);
    assert!(v("0.2.10") > v("0.2.9"));
    assert!(v("0.3.0-rc.1") < v("0.3.0"));
    assert!(v("0.3.0-rc.2") > v("0.3.0-rc.1"));
    assert!(v("1.0.0") > v("0.99.99"));
    for bad in ["", "0.2", "0.2.2.1", "a.b.c", "0.2.x", "0.2.2-", "0.2.2-r c", "../0.2.2", "0.2.2/x"] {
        assert!(Version::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn sha256_vectors() {
    assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(sha256_hex(&vec![b'a'; 1_000_000]), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
}

#[test]
fn signature_and_hash_are_verified() {
    let name = "gleisdreieck-daemon-9.9.9-aarch64-apple-darwin.tar.gz";
    assert_eq!(verify_release(SUMS, SIG, TEST_KEY, "9.9.9", "aarch64-apple-darwin", TARBALL).as_deref(), Ok(name));
    // Bad signature: one byte of SHA256SUMS changed.
    let mut sums = SUMS.to_vec();
    sums[0] ^= 1;
    assert!(
        verify_release(&sums, SIG, TEST_KEY, "9.9.9", "aarch64-apple-darwin", TARBALL)
            .unwrap_err()
            .contains("signature")
    );
    // Another key (the real release key) does not verify the test signature.
    assert!(verify_signature(SUMS, SIG, PUBLIC_KEY).is_err());
    // A garbage signature file.
    assert!(verify_signature(SUMS, "untrusted comment: x\nAAAA\n", TEST_KEY).is_err());
    // Bad hash: the tarball differs from the signed sum.
    let e = verify_release(SUMS, SIG, TEST_KEY, "9.9.9", "aarch64-apple-darwin", b"evil").unwrap_err();
    assert!(e.contains("does not match the signed SHA256SUMS"), "{e}");
    // Wrong triple / version: not listed.
    let e = verify_release(SUMS, SIG, TEST_KEY, "9.9.9", "x86_64-unknown-linux-gnu", TARBALL).unwrap_err();
    assert!(e.contains("not listed"), "{e}");
    assert!(verify_release(SUMS, SIG, TEST_KEY, "9.9.8", "aarch64-apple-darwin", TARBALL).is_err());
    assert_eq!(sum_of("abc  x\n", "x"), None, "only 64-hex sums");
    // The compiled-in release key is a well-formed minisign key.
    assert!(minisign_verify::PublicKey::decode(PUBLIC_KEY).is_ok());
}

#[test]
fn layouts() {
    let e = env("/home/u");
    assert_eq!(
        layout(Path::new("/opt/homebrew/Cellar/gleisdreieck-daemon/0.2.1/libexec/gleisdreieckd"), None, &e),
        Layout::Homebrew
    );
    assert_eq!(layout(Path::new("/home/linuxbrew/.linuxbrew/bin/gleisdreieckd"), None, &e), Layout::Homebrew);
    assert_eq!(layout(Path::new("/home/u/.cargo/bin/gleisdreieckd"), None, &e), Layout::Cargo);
    let d = temp("layout");
    std::fs::write(d.join("gleisdreieck-daemon"), "l").unwrap();
    std::fs::write(d.join("gleisdreieckd"), "e").unwrap();
    assert_eq!(
        layout(&d.join("gleisdreieckd"), Some(&d.join("gleisdreieck-daemon")), &e),
        Layout::Local { dir: d.clone(), launcher: d.join("gleisdreieck-daemon") }
    );
    // A launcher elsewhere (a symlink into another directory, libexec layouts): not ours to change.
    let other = temp("layout-other");
    std::fs::write(other.join("gleisdreieck-daemon"), "l").unwrap();
    assert!(matches!(
        layout(&d.join("gleisdreieckd"), Some(&other.join("gleisdreieck-daemon")), &e),
        Layout::Unknown(_)
    ));
    assert!(safe_dir(&d).is_ok());
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(safe_dir(&d).unwrap_err().contains("writable"));
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&other);
}

#[test]
fn update_decisions_without_download() {
    let e = env("/home/u");
    let a = |to: &str| Args { to: to.into(), ..Args::default() };
    // Homebrew / cargo: never touched, the command instead.
    let brew = update(&e, &a("0.2.2"), Path::new("/opt/homebrew/Cellar/x/gleisdreieckd"), None, "0.2.1", TRIPLE);
    assert_eq!((brew.ok, brew.status.as_str(), brew.managed_by.as_str()), (false, "managed", "homebrew"));
    assert_eq!(brew.command, BREW_COMMAND);
    let cargo = update(&e, &a("0.2.2"), Path::new("/home/u/.cargo/bin/gleisdreieckd"), None, "0.2.1", TRIPLE);
    assert!(cargo.command.contains("--tag daemon-v0.2.2 gd-daemon"), "{cargo:?}");
    let d = temp("decide");
    std::fs::write(d.join("gleisdreieck-daemon"), "l").unwrap();
    std::fs::write(d.join("gleisdreieckd"), "e").unwrap();
    let (eng, lau) = (d.join("gleisdreieckd"), d.join("gleisdreieck-daemon"));
    let run = |args: &Args, cur: &str| update(&e, args, &eng, Some(&lau), cur, TRIPLE);
    assert_eq!(run(&a("0.2.1"), "0.2.1").status, "up_to_date");
    let down = run(&a("0.2.0"), "0.2.1");
    assert_eq!((down.ok, down.status.as_str()), (false, "downgrade_refused"));
    assert_eq!(run(&a("nope"), "0.2.1").status, "bad_version");
    let check = run(&Args { to: "0.2.2".into(), check: true, allow_downgrade: false }, "0.2.1");
    assert_eq!((check.ok, check.status.as_str(), check.managed_by.as_str()), (true, "update_available", "local"));
    let line = check.line();
    assert!(
        line.starts_with("{\"ok\":true,\"status\":\"update_available\",\"from\":\"0.2.1\",\"to\":\"0.2.2\""),
        "{line}"
    );
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(run(&a("0.2.2"), "0.2.1").status, "unsafe_dir");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn atomic_install_replaces_the_file() {
    let d = temp("atomic");
    std::fs::write(d.join("new"), "new engine").unwrap();
    std::fs::write(d.join("gleisdreieckd"), "old").unwrap();
    install_atomic(&d.join("new"), &d.join("gleisdreieckd")).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("gleisdreieckd")).unwrap(), "new engine");
    assert_eq!(std::fs::metadata(d.join("gleisdreieckd")).unwrap().permissions().mode() & 0o777, 0o755);
    let left: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(Result::ok).map(|e| e.file_name()).collect();
    assert_eq!(left.len(), 2, "no temporary file left: {left:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn commands() {
    assert_eq!(
        install_command("0.2.2"),
        "curl -fsSL https://github.com/siriusfreak/gleisdreieck/releases/download/daemon-v0.2.2/install.sh | sh -s -- \
         --version 0.2.2"
    );
}
