//! `xtask check-third-party` (WP0): verifies files copied into `third_party/` against the SHA-256 hashes recorded in
//! the `PROVENANCE.md` files (docs/DESIGN.md §7).
//!
//! # PROVENANCE.md format
//!
//! A `PROVENANCE.md` governs its directory and every sub-directory that has no `PROVENANCE.md` of its own. Hash
//! entries are recognised in two forms; paths are relative to the directory of the `PROVENANCE.md` and may be
//! wrapped in backticks:
//!
//! 1. Markdown table rows of a table whose header has a column named `File` or `Path` (case-insensitive; also
//!    `Copied file`, `Local path`) **and** a column named `SHA-256` (or `sha256`). The hash is the hash of the file
//!    **as committed here** (after any patch listed in `PATCHES.md`). Other columns (source path, upstream hash, …) are
//!    ignored, so a column such as `Upstream SHA-256` can record the pre-patch hash.
//! 2. `sha256sum` output lines: `<64 hex>  <path>` (inside or outside a code block).
//!
//! Tables with other headers (e.g. a list of upstream inputs that are not copied) are not checked.
//!
//! # Checks
//!
//! Errors (exit status 1): a listed file is missing, a hash differs, an entry is malformed (hash not 64 hex digits).
//! Warnings (errors with `--strict`): a file under `third_party/` that is not listed in its governing `PROVENANCE.md`,
//! or a directory with copied files and no governing `PROVENANCE.md`. Files named `LICENSE*`, `NOTICE*`,
//! `README*`, `PATCHES.md`, `PROVENANCE.md` and `.gitkeep` never need an entry.
//!
//! Options: `--strict`, `--root <dir>` (default: the repository root; the checked tree is `<root>/third_party`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let mut strict = false;
    let mut root = root.to_path_buf();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--strict" => strict = true,
            "--root" => root = PathBuf::from(it.next().ok_or("--root needs a directory")?),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let tree = root.join("third_party");
    let report = check_tree(&tree)?;
    for w in &report.warnings {
        eprintln!("{}: {w}", if strict { "error" } else { "warning" });
    }
    for e in &report.errors {
        eprintln!("error: {e}");
    }
    println!(
        "check-third-party: {} PROVENANCE.md file(s), {} verified file(s), {} error(s), {} warning(s)",
        report.provenance_files,
        report.verified,
        report.errors.len(),
        report.warnings.len()
    );
    if !report.errors.is_empty() || (strict && !report.warnings.is_empty()) {
        return Err("third-party verification failed".to_string());
    }
    Ok(())
}

/// Result of checking one tree.
#[derive(Debug, Default)]
pub struct Report {
    pub provenance_files: usize,
    pub verified: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Checks `tree` (normally `<repo>/third_party`); a missing tree is fine (nothing copied yet).
pub fn check_tree(tree: &Path) -> Result<Report, String> {
    let mut report = Report::default();
    if !tree.exists() {
        return Ok(report);
    }
    let mut files = Vec::new();
    walk(tree, &mut files).map_err(|e| format!("{}: {e}", tree.display()))?;
    files.sort();

    // PROVENANCE.md directory → listed files (absolute) → expected hash.
    let mut provenance: BTreeMap<PathBuf, BTreeMap<PathBuf, String>> = BTreeMap::new();
    for f in &files {
        if f.file_name().is_some_and(|n| n == "PROVENANCE.md") {
            let dir = f.parent().unwrap_or(tree).to_path_buf();
            let text = fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
            let (entries, errors) = parse_provenance(&text);
            report.provenance_files += 1;
            for e in errors {
                report.errors.push(format!("{}: {e}", rel(tree, f)));
            }
            let mut map = BTreeMap::new();
            for (path, hash) in entries {
                map.insert(normalize(&dir.join(path)), hash);
            }
            provenance.insert(dir, map);
        }
    }

    // Verify every listed file.
    let mut listed: BTreeSet<PathBuf> = BTreeSet::new();
    for (dir, map) in &provenance {
        for (path, expected) in map {
            listed.insert(path.clone());
            if !path.starts_with(dir) {
                report.errors.push(format!("{}: entry outside its directory", rel(tree, path)));
                continue;
            }
            match fs::read(path) {
                Ok(bytes) => {
                    let actual = hex(&sha256(&bytes));
                    if &actual == expected {
                        report.verified += 1;
                    } else {
                        report.errors.push(format!(
                            "{}: SHA-256 mismatch (PROVENANCE {expected}, file {actual})",
                            rel(tree, path)
                        ));
                    }
                }
                Err(e) => {
                    report.errors.push(format!("{}: listed in PROVENANCE.md but unreadable: {e}", rel(tree, path)))
                }
            }
        }
    }

    // Unlisted files and ungoverned directories.
    let mut ungoverned_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for f in &files {
        if exempt(f) || listed.contains(&normalize(f)) {
            continue;
        }
        let governing = f.ancestors().skip(1).take_while(|d| d.starts_with(tree)).find(|d| provenance.contains_key(*d));
        match governing {
            Some(d) => {
                report.warnings.push(format!("{}: not listed in {}", rel(tree, f), rel(tree, &d.join("PROVENANCE.md"))))
            }
            None => {
                let top = top_dir(tree, f);
                if ungoverned_dirs.insert(top.clone()) {
                    report.warnings.push(format!("{}: copied files without a PROVENANCE.md", rel(tree, &top)));
                }
            }
        }
    }
    Ok(report)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            walk(&path, out)?;
        } else if ty.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn exempt(f: &Path) -> bool {
    let Some(name) = f.file_name().and_then(|n| n.to_str()) else { return false };
    name.starts_with("LICENSE")
        || name.starts_with("NOTICE")
        || name.starts_with("README")
        || matches!(name, "PATCHES.md" | "PROVENANCE.md" | ".gitkeep" | ".DS_Store")
}

/// The first directory below `tree` on the way to `f` (a third-party package such as `intellij-aspect`), or the
/// second level for `hirschgarten/<area>`.
fn top_dir(tree: &Path, f: &Path) -> PathBuf {
    let rel_path = f.strip_prefix(tree).unwrap_or(f);
    let comps: Vec<_> = rel_path.components().collect();
    let depth = if comps.first().is_some_and(|c| c.as_os_str() == "hirschgarten") { 2 } else { 1 };
    let mut p = tree.to_path_buf();
    for c in comps.iter().take(depth.min(comps.len().saturating_sub(1)).max(1)) {
        p.push(c);
    }
    p
}

fn rel(tree: &Path, p: &Path) -> String {
    let base = tree.parent().unwrap_or(tree);
    p.strip_prefix(base).unwrap_or(p).display().to_string()
}

/// Lexical normalisation (`.`/`..`), so `./a` and `a` compare equal.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn clean_cell(s: &str) -> &str {
    s.trim().trim_matches('`').trim()
}

/// Entries `(relative path, lowercase hash)` and malformed-entry errors of one PROVENANCE.md.
pub fn parse_provenance(text: &str) -> (Vec<(String, String)>, Vec<String>) {
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    // Current table: (path column, hash column) when its header qualifies.
    let mut table: Option<Option<(usize, usize)>> = None;
    let mut expect_separator = false;
    for (n, line) in text.lines().enumerate() {
        let t = line.trim();
        if t.starts_with('|') {
            let cells: Vec<&str> = t.trim_matches('|').split('|').map(clean_cell).collect();
            match table {
                None => {
                    let find =
                        |names: &[&str]| cells.iter().position(|c| names.iter().any(|n| c.eq_ignore_ascii_case(n)));
                    let path_col = find(&["file", "path", "copied file", "local path"]);
                    let hash_col = find(&["sha-256", "sha256"]);
                    table = Some(path_col.zip(hash_col));
                    expect_separator = true;
                }
                Some(cols) => {
                    if expect_separator && cells.iter().all(|c| c.chars().all(|ch| matches!(ch, '-' | ':' | ' '))) {
                        expect_separator = false;
                        continue;
                    }
                    expect_separator = false;
                    if let Some((pc, hc)) = cols {
                        let path = cells.get(pc).copied().unwrap_or("");
                        let hash = cells.get(hc).copied().unwrap_or("");
                        if path.is_empty() && hash.is_empty() {
                            continue;
                        }
                        if !is_hex64(hash) {
                            errors.push(format!("line {}: malformed SHA-256 {hash:?} for {path:?}", n + 1));
                        } else if path.is_empty() {
                            errors.push(format!("line {}: hash without a path", n + 1));
                        } else {
                            entries.push((path.to_string(), hash.to_ascii_lowercase()));
                        }
                    }
                }
            }
            continue;
        }
        table = None;
        expect_separator = false;
        // sha256sum form: "<hash>  <path>" or "<hash> *<path>".
        let mut parts = t.splitn(2, char::is_whitespace);
        if let (Some(h), Some(rest)) = (parts.next(), parts.next())
            && is_hex64(h)
        {
            let path = clean_cell(rest.trim_start().trim_start_matches('*'));
            if !path.is_empty() {
                entries.push((path.to_string(), h.to_ascii_lowercase()));
            }
        }
    }
    (entries, errors)
}

/// SHA-256 (FIPS 180-4).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million_a = vec![b'a'; 1_000_000];
        assert_eq!(hex(&sha256(&million_a)), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        // Lengths around the padding boundary.
        assert_eq!(hex(&sha256(&[b'x'; 55])).len(), 64);
        assert_ne!(sha256(&[b'x'; 55]), sha256(&[b'x'; 56]));
    }

    const H1: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn provenance_parsing() {
        let text = format!(
            "# Provenance\n\nSource: x @ abc\n\n| File | Upstream path | SHA-256 |\n|---|:--|---|\n| `a/b.bzl` | `x/a/b.bzl` | {H1} |\n\
             | c.txt | c.txt | {} |\n\n| Input | SHA-256 |\n|---|---|\n| raw.json | {H1} |\n\n```\n{H1}  d/e.txt\n```\n\
             | File | SHA-256 |\n|---|---|\n| bad | 1234 |\n",
            H1.to_uppercase()
        );
        let (entries, errors) = parse_provenance(&text);
        assert_eq!(
            entries,
            [
                ("a/b.bzl".to_string(), H1.to_string()),
                ("c.txt".to_string(), H1.to_string()),
                ("d/e.txt".to_string(), H1.to_string()),
            ]
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn tree_check() {
        let dir = std::env::temp_dir().join(format!("gd-xtask-ctp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let tree = dir.join("third_party");
        fs::create_dir_all(tree.join("pkg/sub")).unwrap();
        fs::create_dir_all(tree.join("hirschgarten/area")).unwrap();
        fs::create_dir_all(tree.join("loose")).unwrap();
        fs::write(tree.join("pkg/LICENSE"), "license").unwrap();
        fs::write(tree.join("pkg/sub/empty.txt"), "").unwrap();
        fs::write(tree.join("pkg/x.txt"), "abc").unwrap();
        fs::write(tree.join("pkg/unlisted.txt"), "u").unwrap();
        fs::write(tree.join("hirschgarten/LICENSE"), "l").unwrap();
        fs::write(tree.join("hirschgarten/area/.gitkeep"), "").unwrap();
        fs::write(tree.join("loose/f.txt"), "f").unwrap();
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        fs::write(
            tree.join("pkg/PROVENANCE.md"),
            format!(
                "| File | SHA-256 |\n|---|---|\n| sub/empty.txt | {H1} |\n| x.txt | {good} |\n| gone.txt | {H1} |\n"
            ),
        )
        .unwrap();
        let r = check_tree(&tree).unwrap();
        assert_eq!(r.provenance_files, 1);
        assert_eq!(r.verified, 2);
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert!(r.errors[0].contains("gone.txt"));
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        assert!(r.warnings.iter().any(|w| w.contains("unlisted.txt")));
        assert!(r.warnings.iter().any(|w| w.contains("loose") && w.contains("without a PROVENANCE.md")));

        fs::write(tree.join("pkg/x.txt"), "abd").unwrap();
        let r = check_tree(&tree).unwrap();
        assert!(r.errors.iter().any(|e| e.contains("x.txt") && e.contains("mismatch")));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(check_tree(&dir.join("nothing")).unwrap().errors.len(), 0);
    }
}
