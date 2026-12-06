//! Golden-file comparison for tests of every package.
//!
//! This module is a test helper compiled into the library (so integration tests of other crates can use it); it uses
//! `std::fs` and fails tests with a panic, both of which are otherwise banned in logic crates. Never call it from
//! non-test code.

use std::path::PathBuf;

fn resolve(path: &str) -> PathBuf {
    // `cargo test` runs with the package root as working directory and also exports CARGO_MANIFEST_DIR.
    match std::env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir).join(path),
        None => PathBuf::from(path),
    }
}

fn update_requested() -> bool {
    std::env::var("UPDATE_GOLDEN").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Compares `actual` with the file at `path` (crate-relative, i.e. relative to the calling package's root; absolute
/// paths are used as is). With `UPDATE_GOLDEN=1` it (re)writes the file instead and passes.
///
/// Panics (failing the test) when the file is missing or differs; the message names the first differing line.
#[allow(clippy::panic)]
pub fn assert_golden(path: &str, actual: &str) {
    let full = resolve(path);
    if update_requested() {
        if let Some(parent) = full.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            panic!("golden {}: cannot create directory: {e}", full.display());
        }
        if let Err(e) = std::fs::write(&full, actual) {
            panic!("golden {}: cannot write: {e}", full.display());
        }
        return;
    }
    let expected = match std::fs::read_to_string(&full) {
        Ok(s) => s,
        Err(e) => panic!("golden {}: {e} (run with UPDATE_GOLDEN=1 to create it)", full.display()),
    };
    if expected == actual {
        return;
    }
    let mut exp_lines = expected.lines();
    let mut act_lines = actual.lines();
    let mut line = 1usize;
    loop {
        match (exp_lines.next(), act_lines.next()) {
            (Some(e), Some(a)) if e == a => line += 1,
            (None, None) => panic!(
                "golden {} differs only in line terminators or the trailing newline (run with UPDATE_GOLDEN=1 to \
                 accept the new output)",
                full.display()
            ),
            (e, a) => {
                panic!(
                    "golden {} differs at line {line}:\n  expected: {}\n  actual:   {}\n(run with UPDATE_GOLDEN=1 to \
                     accept the new output)",
                    full.display(),
                    e.map_or_else(|| "<end of file>".to_string(), |s| format!("{s:?}")),
                    a.map_or_else(|| "<end of output>".to_string(), |s| format!("{s:?}")),
                );
            }
        }
    }
}
