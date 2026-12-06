//! `xtask gen-builtins` (WP3, docs/DESIGN.md §2.4.4): merges hirschgarten's 17 `builtins@<ver>.json` into
//! `crates/gd-builtins/data/builtins.json` (each distinct function definition once, with its version list; params and
//! docs pooled), copies the rules_go / rules_kotlin stardoc files verbatim to `crates/gd-builtins/data/stardoc/`, and
//! records the SHA-256 of all 19 raw inputs in the merged file and in `third_party/hirschgarten/builtins/PROVENANCE.md`.
//!
//! Usage: `cargo run -p xtask -- gen-builtins [--hirschgarten <path>] [--check]`
//! - `--hirschgarten <path>`: hirschgarten checkout (default `<root>/_ref/hirschgarten`).
//! - `--check`: regenerate in memory and fail if any committed output differs (writes nothing).
//!
//! Output is deterministic for identical inputs (no timestamps; the upstream commit comes from `git rev-parse HEAD`).

use std::fs;
use std::path::{Path, PathBuf};

use gd_builtins::data::{self, MergedInput, MergedSource, RawFunction};

use crate::check_third_party::{hex, sha256};

/// Signature directory inside a hirschgarten checkout.
const SIG_DIR: &str = "intellij.bazel.core/resources/bazelSignatures";
const UPSTREAM: &str = "https://github.com/JetBrains/hirschgarten";

pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let mut hg = root.join("_ref/hirschgarten");
    let mut check = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--hirschgarten" => hg = PathBuf::from(it.next().ok_or("--hirschgarten needs a path")?),
            "--check" => check = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let outputs = generate(&hg)?;
    let mut stale = Vec::new();
    for (rel, content) in &outputs.files {
        let path = root.join(rel);
        if check {
            if fs::read(&path).ok().as_deref() != Some(content.as_slice()) {
                stale.push(rel.clone());
            }
        } else {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            fs::write(&path, content).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    println!("{}", outputs.summary);
    if !stale.is_empty() {
        return Err(format!("out of date (run `cargo run -p xtask -- gen-builtins`): {}", stale.join(", ")));
    }
    Ok(())
}

/// Generated files (repository-relative path → content) and a one-line summary.
pub struct Outputs {
    pub files: Vec<(String, Vec<u8>)>,
    pub summary: String,
}

/// Reads the raw inputs from the hirschgarten checkout `hg` and produces every output file.
pub fn generate(hg: &Path) -> Result<Outputs, String> {
    let sig = hg.join(SIG_DIR);
    if !sig.is_dir() {
        return Err(format!("{} not found (pass --hirschgarten <checkout>)", sig.display()));
    }
    let mut inputs = Vec::new();
    let mut per_version: Vec<Vec<RawFunction>> = Vec::new();
    for v in gd_builtins::AVAILABLE_VERSIONS {
        let rel = format!("builtins/builtins@{v}.json");
        let (bytes, input) = read_input(&sig, &rel)?;
        let text = String::from_utf8(bytes).map_err(|e| format!("{rel}: {e}"))?;
        per_version.push(data::parse_raw(&text).map_err(|e| format!("{rel}: {e}"))?);
        inputs.push(input);
    }
    let mut files = Vec::new();
    for name in [data::RULES_GO_FILE, data::RULES_KOTLIN_FILE] {
        let (bytes, input) = read_input(&sig, name)?;
        let text = std::str::from_utf8(&bytes).map_err(|e| format!("{name}: {e}"))?;
        data::parse_raw(text).map_err(|e| format!("{name}: {e}"))?;
        inputs.push(input);
        files.push((format!("crates/gd-builtins/data/stardoc/{name}"), bytes));
    }
    let source = MergedSource {
        repository: UPSTREAM.to_string(),
        commit: git_head(hg).unwrap_or_else(|| "unknown".to_string()),
        directory: SIG_DIR.to_string(),
    };
    let merged = data::merge(source, gd_builtins::AVAILABLE_VERSIONS, &per_version, inputs);
    let json = data::render_merged(&merged);
    let summary = format!(
        "gen-builtins: {} versions, {} distinct functions, {} params, {} docs; builtins.json {} bytes",
        merged.versions.len(),
        merged.functions.len(),
        merged.params.len(),
        merged.docs.len(),
        json.len()
    );
    files.insert(0, ("crates/gd-builtins/data/builtins.json".to_string(), json.into_bytes()));
    files.push(("third_party/hirschgarten/builtins/PROVENANCE.md".to_string(), provenance(&merged).into_bytes()));
    Ok(Outputs { files, summary })
}

fn read_input(sig: &Path, rel: &str) -> Result<(Vec<u8>, MergedInput), String> {
    let path = sig.join(rel);
    let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let input = MergedInput { path: rel.to_string(), sha256: hex(&sha256(&bytes)), bytes: bytes.len() as u64 };
    Ok((bytes, input))
}

fn git_head(repo: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .ok()?;
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && s.len() == 40).then_some(s)
}

/// `third_party/hirschgarten/builtins/PROVENANCE.md`. The input table deliberately has no `File`/`Path` column: the
/// raw inputs are not copied into `third_party/` (check-third-party would otherwise look for them); the gd-builtins
/// test `provenance` checks this table against the hashes recorded in `builtins.json` and the stardoc copies.
pub fn provenance(m: &data::Merged) -> String {
    let mut s = String::new();
    s.push_str("# Provenance of the gd-builtins data (WP3)\n\n");
    s.push_str("Generated by `cargo run -p xtask -- gen-builtins` (`tools/xtask/src/gen_builtins.rs`); do not edit by hand.\n\n");
    s.push_str("| Item | Value |\n|---|---|\n");
    s.push_str(&format!("| Upstream | {} |\n", m.source.repository));
    s.push_str(&format!("| Commit | `{}` |\n", m.source.commit));
    s.push_str(&format!("| Directory | `{}` |\n", m.source.directory));
    s.push_str("| License | Apache-2.0 (`../LICENSE`); the builtins docs are Bazel's own (Apache-2.0), the stardoc docs come from rules_go / rules_kotlin (Apache-2.0) |\n");
    s.push_str("| Derived outputs | `crates/gd-builtins/data/builtins.json` (merged, deduplicated: every distinct function definition once with its version list; parameter definitions and doc strings pooled), `crates/gd-builtins/data/stardoc/*.json` (verbatim copies) |\n\n");
    s.push_str("Nothing is copied into this directory. The raw inputs (all 19) and their SHA-256:\n\n");
    s.push_str("| Upstream input | Bytes | SHA-256 |\n|---|---|---|\n");
    for i in &m.inputs {
        s.push_str(&format!("| `{}` | {} | `{}` |\n", i.path, i.bytes, i.sha256));
    }
    s.push_str(
        "\nThe two stardoc inputs are byte-identical to `crates/gd-builtins/data/stardoc/` (checked by the gd-builtins \
         test `provenance`, together with the hashes recorded in `builtins.json`).\n",
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_from_ref_checkout_and_matches_committed_outputs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf();
        let hg = root.join("_ref/hirschgarten");
        if !hg.join(SIG_DIR).is_dir() {
            eprintln!("skipped: no hirschgarten checkout at {}", hg.display());
            return;
        }
        let out = generate(&hg).unwrap();
        assert_eq!(out.files.len(), 4);
        for (rel, content) in &out.files {
            let committed = fs::read(root.join(rel)).unwrap();
            assert!(committed == *content, "{rel} is out of date: run `cargo run -p xtask -- gen-builtins`");
        }
        // Deterministic.
        let again = generate(&hg).unwrap();
        assert!(out.files == again.files);
        assert!(out.summary.contains("17 versions"));
    }

    #[test]
    fn missing_checkout_is_an_error() {
        let e = generate(Path::new("/nonexistent/hg")).err().unwrap();
        assert!(e.contains("not found"));
        let e = run(Path::new("/nonexistent"), &["--bogus".to_string()]).err().unwrap();
        assert!(e.contains("unknown argument"));
    }
}
