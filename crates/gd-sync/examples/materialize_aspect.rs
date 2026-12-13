//! Writes the aspect produced by `gd_sync::aspect::materialize` into a workspace (used by `scripts/aspect-smoke.sh`,
//! DESIGN.md §5.2 WP8a acceptance "A1 (live)"; native tool, not part of the plugin).
//!
//! ```text
//! materialize_aspect --workspace DIR --bazel-version 8.2.0 [--dir .bazelbsp] [--package-prefix sub/]
//!                    [--rules R,R] [--builtin R,R] [--map R=@@repo] [--attr-aspects a,b] [--drop-no-ide]
//!                    [--os NAME] [--print-label] [--gensrc]
//! ```
//! `R` are IA `Rules` names (`JAVA`, `KOTLIN`, `SCALA`, `PYTHON`, `GO`, `PROTO`, `LEGACY_RULES_PROTO`, `CC`,
//! `FOREIGN_CC`; `PLATFORMS` is accepted and ignored). `--rules R` without `--map`/`--builtin` loads the rule set
//! from its default repository (`@rules_java`, …). Files are written only when their content differs (IA
//! `writeFileIfContentDiffers`, keeps Bazel's analysis cache); stale files in the generated sub-directories are
//! removed. `--gensrc` also writes the companion aspect `gd_gensrc.bzl` (`gd_sync::gensrc::materialize`,
//! docs/DESIGN-v4-lsp.md §2.1) and, with `--print-label`, prints its label on a second line. Exit 0 = ok, 2 = usage,
//! 1 = I/O error.

#[cfg(target_family = "wasm")]
compile_error!("native only");

use gd_sync::aspect::{AspectConfig, Binding, RuleSet, aspect_label, java_os_name, materialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

struct Args {
    workspace: PathBuf,
    cfg: AspectConfig,
    print_label: bool,
    gensrc: bool,
}

fn rule_sets(list: &str) -> Result<Vec<RuleSet>, String> {
    let mut out = Vec::new();
    for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match RuleSet::from_ia_name(name) {
            Some(r) => out.push(r),
            None if name == "PLATFORMS" => {
                eprintln!("materialize_aspect: PLATFORMS is not a gd-sync rule set; ignored")
            }
            None => return Err(format!("unknown rule set {name}")),
        }
    }
    Ok(out)
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let mut workspace = None;
    let mut version = None;
    let mut dir = gd_sync::aspect::DIR_NAME.to_string();
    let mut prefix = String::new();
    let mut os = java_os_name(std::env::consts::OS);
    let mut bindings: BTreeMap<RuleSet, Binding> = BTreeMap::new();
    let mut attr_aspects = None;
    let mut drop_no_ide = false;
    let mut print_label = false;
    let mut gensrc = false;
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--workspace" => workspace = Some(PathBuf::from(value()?)),
            "--bazel-version" => {
                let v = value()?;
                version = Some(gd_core::BazelVersion::parse(&v).ok_or_else(|| format!("bad version {v}"))?);
            }
            "--dir" => dir = value()?,
            "--package-prefix" => prefix = value()?,
            "--os" => os = value()?,
            "--rules" => {
                for r in rule_sets(&value()?)? {
                    bindings.entry(r).or_insert_with(|| Binding::Apparent(r.default_repo().to_string()));
                }
            }
            "--builtin" => {
                for r in rule_sets(&value()?)? {
                    bindings.insert(r, Binding::Builtin);
                }
            }
            "--map" => {
                let v = value()?;
                let (r, repo) = v.split_once('=').ok_or_else(|| format!("--map wants R=@@repo, got {v}"))?;
                for r in rule_sets(r)? {
                    let b = if repo.starts_with("@@") {
                        Binding::Canonical(repo.to_string())
                    } else {
                        Binding::Apparent(repo.to_string())
                    };
                    bindings.insert(r, b);
                }
            }
            "--attr-aspects" => {
                attr_aspects = Some(value()?.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect())
            }
            "--drop-no-ide" => drop_no_ide = true,
            "--print-label" => print_label = true,
            "--gensrc" => gensrc = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let workspace = workspace.ok_or("--workspace is required")?;
    let bazel_version = version.ok_or("--bazel-version is required")?;
    let cfg = AspectConfig { dir, package_prefix: prefix, bazel_version, os, bindings, attr_aspects, drop_no_ide };
    Ok(Args { workspace, cfg, print_label, gensrc })
}

/// Files below `dir` (recursively).
fn files_below(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            files_below(&e.path(), out)?;
        } else {
            out.push(e.path());
        }
    }
    Ok(())
}

fn write_tree(workspace: &Path, cfg: &AspectConfig, gensrc: bool) -> std::io::Result<(usize, usize, usize)> {
    let mut tree = materialize(cfg);
    if gensrc {
        tree.extend(gd_sync::gensrc::materialize(cfg));
    }
    let mut written = 0;
    let mut wanted: BTreeSet<PathBuf> = BTreeSet::new();
    for (rel, contents) in &tree {
        let path = workspace.join(rel);
        wanted.insert(path.clone());
        if path.is_dir() {
            std::fs::remove_dir_all(&path)?;
        }
        if std::fs::read_to_string(&path).is_ok_and(|old| old == *contents) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, contents)?;
        written += 1;
    }
    // Stale files of an older materialisation in the generated sub-directories (never the project view etc.).
    // The root is taken from materialize()'s own output, so `--dir ""` (= `.bazelbsp`) never selects the workspace.
    let mut removed = 0;
    let Some(root) = tree
        .iter()
        .find_map(|(rel, _)| rel.strip_suffix("/config/BUILD"))
        .map(|dir| workspace.join(dir))
        .filter(|root| root != workspace)
    else {
        return Ok((tree.len(), written, removed));
    };
    for sub in ["common", "intellij", "modules", "config"] {
        let mut existing = Vec::new();
        files_below(&root.join(sub), &mut existing)?;
        for f in existing.into_iter().filter(|f| !wanted.contains(f)) {
            std::fs::remove_file(f)?;
            removed += 1;
        }
    }
    Ok((tree.len(), written, removed))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("materialize_aspect: {e}");
            return ExitCode::from(2);
        }
    };
    if args.print_label {
        println!("{}", aspect_label(&args.cfg));
        if args.gensrc {
            println!("{}", gd_sync::gensrc::aspect_label(&args.cfg));
        }
        return ExitCode::SUCCESS;
    }
    match write_tree(&args.workspace, &args.cfg, args.gensrc) {
        Ok((total, written, removed)) => {
            eprintln!(
                "materialize_aspect: {total} files in {}/{} ({written} written, {removed} stale removed), bindings {:?}",
                args.workspace.display(),
                args.cfg.dir,
                args.cfg.bindings
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("materialize_aspect: {e}");
            ExitCode::from(1)
        }
    }
}
