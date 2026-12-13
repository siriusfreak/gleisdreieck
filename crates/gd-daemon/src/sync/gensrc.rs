//! The generated-sources materialiser (docs/DESIGN-v4-lsp.md §2.1, D32, D33): the companion aspect's records
//! (`<name>.gd-gensrc.json` of the `gd-gensrc` output group) become directories below `.bazelbsp/gensrc/jvm/<h>/`:
//! srcjars are **unpacked** (entries written as new files), plain generated `.java`/`.kt` files are **hard-linked**
//! (copied when a link is impossible) into their package directory. Both are our own inodes, so `bazel clean` and
//! remote-cache eviction do not remove them (hirschgarten's `intellij-hardlinks` idea).
//!
//! - Content key per target: `(path, size, mtime)` of every input file. An unchanged target is skipped (a no-op
//!   re-sync rewrites nothing). A target is written into a temporary directory and renamed into place in one step.
//! - Directories of targets that are gone are removed after a full sync.
//! - Caps ([`gd_sync::gensrc::Caps`]): a target over the per-target cap, or past the total cap, is not unpacked; it
//!   keeps the built-jar route and is listed in the status (`incomplete(gensrc)`).
//! - Only main-repository targets are materialised (they are the modules; external generated code keeps its jar,
//!   docs/DESIGN-v4-lsp.md §5 question 1).
//!
//! The state (per label: key, directory, counts) is persisted as `<state>/sync/<h>/gensrc.json`.

use super::zip;
use gd_sync::gensrc::{self, Caps, GensrcIndex, GensrcRecord, GensrcTarget};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Largest single entry unpacked from a srcjar.
const MAX_ENTRY_BYTES: usize = 64 << 20;
/// Largest srcjar read.
const MAX_JAR_BYTES: u64 = 512 << 20;
/// File extensions unpacked from srcjars.
const SOURCE_EXT: [&str; 3] = ["java", "kt", "scala"];

/// One materialised target.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Materialised {
    /// Content key of the inputs (`fnv1a64` of path, size and mtime of each).
    pub key: u64,
    /// The model's view of it.
    pub target: GensrcTarget,
    /// Bytes written.
    pub bytes: u64,
}

/// The persisted materialiser state of a root.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Per display label.
    pub targets: BTreeMap<String, Materialised>,
}

impl State {
    /// Loads `<dir>/gensrc.json` (empty when missing).
    pub fn load(dir: &Path) -> State {
        std::fs::read(dir.join("gensrc.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Saves it.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let json = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        crate::lifecycle::write_atomic(&dir.join("gensrc.json"), &json).map_err(|e| e.to_string())
    }

    /// The model's index.
    pub fn index(&self) -> GensrcIndex {
        GensrcIndex { targets: self.targets.iter().map(|(l, m)| (l.clone(), m.target.clone())).collect() }
    }
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Targets (re)written.
    pub written: Vec<String>,
    /// Targets unchanged.
    pub unchanged: usize,
    /// Targets over a cap.
    pub over_cap: Vec<String>,
    /// Targets with missing inputs (not built).
    pub missing: Vec<String>,
    /// Directories of vanished targets removed.
    pub removed: usize,
    /// Problems (one line each).
    pub errors: Vec<String>,
}

impl Report {
    /// Log lines.
    pub fn log_lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "generated sources: {} targets written, {} unchanged, {} over the cap, {} not built, {} removed",
            self.written.len(),
            self.unchanged,
            self.over_cap.len(),
            self.missing.len(),
            self.removed
        )];
        out.extend(self.errors.iter().take(10).cloned());
        out
    }
}

/// Inputs of [`materialise`].
pub struct Inputs<'a> {
    /// Project root (the directories go below `<root>/.bazelbsp/gensrc/`).
    pub root: &'a Path,
    /// `""` or `"sub/"`: the model's paths are workspace-relative.
    pub prefix: &'a str,
    /// Execution root (record paths are relative to it).
    pub exec_root: &'a Path,
    /// Output base (`external/…` paths, the downloaded jars of `bazel-out/…/header_*.jar`).
    pub output_base: &'a Path,
    /// Record files (absolute) of this sync.
    pub records: &'a [String],
    /// A full sync: targets without a record now are removed.
    pub full: bool,
    /// Caps.
    pub caps: Caps,
}

fn rel_dir(label: &str) -> String {
    format!("{}/jvm/{}", gensrc::GENSRC_DIR, gensrc::target_dir_name(label))
}

fn mtime_ns(m: &std::fs::Metadata) -> i128 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(0))
}

/// A path inside an archive that is safe to write below a directory: relative, no `..`, no empty or `.` segments.
fn safe_rel(name: &str) -> Option<&str> {
    let n = name.trim_start_matches("./");
    if n.is_empty() || n.starts_with('/') || n.contains('\\') || n.contains('\0') {
        return None;
    }
    n.split('/').all(|s| !s.is_empty() && s != "." && s != "..").then_some(n)
}

fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, e)| e)
}

/// The package directory of a Java/Kotlin source (`a/b` of `package a.b`), `""` for the default package.
fn package_dir(text: &str) -> String {
    super::model::package_decl(text).map(|p| p.replace('.', "/")).unwrap_or_default()
}

/// Writes the inputs of one target into `dir` (which exists and is empty). Returns `(files, bytes)`.
/// Why a target was not materialised.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FillError {
    /// Over a cap: the target keeps its built jar and is listed as over the cap.
    Cap,
    /// An input could not be read or written: the previous directory is kept.
    Io(String),
}

fn io(e: impl std::fmt::Display, what: &Path) -> FillError {
    FillError::Io(format!("{}: {e}", what.display()))
}

fn fill(dir: &Path, inputs: &[PathBuf], caps: &Caps, errors: &mut Vec<String>) -> Result<(u32, u64), FillError> {
    let mut files = 0u32;
    let mut bytes = 0u64;
    let mut written: BTreeSet<String> = BTreeSet::new();
    for input in inputs {
        let name = input.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let ext = extension(&name);
        if ext == "jar" || ext == "srcjar" {
            let meta = std::fs::metadata(input).map_err(|e| io(e, input))?;
            if meta.len() > MAX_JAR_BYTES {
                return Err(FillError::Cap);
            }
            let data = std::fs::read(input).map_err(|e| io(e, input))?;
            let entries = zip::entries(&data).map_err(|e| io(e, input))?;
            for e in entries.iter().filter(|e| !e.is_dir()) {
                let Some(rel) = safe_rel(&e.name) else { continue };
                if rel.starts_with("META-INF/") || !SOURCE_EXT.contains(&extension(rel)) {
                    continue;
                }
                if files >= caps.max_files_per_target {
                    return Err(FillError::Cap);
                }
                let content = match zip::read(&data, e, MAX_ENTRY_BYTES) {
                    Ok(c) => c,
                    Err(err) => {
                        errors.push(format!("{}: {err}", input.display()));
                        continue;
                    }
                };
                // Some generators store entries below their own output path (grpc-kotlin:
                // `bazel-out/…/ktgrpc/com/x/Y.kt`): a source file goes to the directory of its package.
                let file = rel.rsplit('/').next().unwrap_or(rel);
                let pkg = package_dir(&String::from_utf8_lossy(&content));
                let placed = if pkg.is_empty() { file.to_string() } else { format!("{pkg}/{file}") };
                let rel = if safe_rel(&placed).is_none() { rel.to_string() } else { placed };
                if !written.insert(rel.clone()) {
                    continue;
                }
                let out = dir.join(&rel);
                if let Some(p) = out.parent() {
                    std::fs::create_dir_all(p).map_err(|e| io(e, p))?;
                }
                std::fs::write(&out, &content).map_err(|e| io(e, &out))?;
                files += 1;
                bytes += content.len() as u64;
            }
        } else if SOURCE_EXT.contains(&ext) {
            let text = std::fs::read_to_string(input).map_err(|e| io(e, input))?;
            let pkg = package_dir(&text);
            let rel = if pkg.is_empty() { name.clone() } else { format!("{pkg}/{name}") };
            if safe_rel(&rel).is_none() || !written.insert(rel.clone()) {
                continue;
            }
            if files >= caps.max_files_per_target {
                return Err(FillError::Cap);
            }
            let out = dir.join(&rel);
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p).map_err(|e| io(e, p))?;
            }
            // Our own inode: a hard link (of the file itself: an output may be a symlink into the output base)
            // survives `bazel clean`; a copy when linking is impossible (another file system, EXDEV).
            let real = std::fs::canonicalize(input).unwrap_or_else(|_| input.clone());
            if std::fs::hard_link(&real, &out).is_err() {
                std::fs::write(&out, text.as_bytes()).map_err(|e| io(e, &out))?;
            }
            files += 1;
            bytes += text.len() as u64;
        }
    }
    Ok((files, bytes))
}

/// Replaces `final_dir` by `tmp` (rename; the old directory is moved aside first and removed afterwards).
fn swap_in(tmp: &Path, final_dir: &Path) -> Result<(), String> {
    let old = final_dir.with_extension("old");
    let _ = std::fs::remove_dir_all(&old);
    if final_dir.exists() {
        std::fs::rename(final_dir, &old).map_err(|e| format!("{}: {e}", final_dir.display()))?;
    }
    if let Some(p) = final_dir.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    std::fs::rename(tmp, final_dir).map_err(|e| format!("{}: {e}", final_dir.display()))?;
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Reads the records, materialises every changed main-repository target and updates `state`.
pub fn materialise(inp: &Inputs<'_>, state: &mut State) -> Report {
    let mut rep = Report::default();
    // Records by label (the last one wins; a label analysed in two configurations has one record per configuration
    // with the same files modulo the configuration directory).
    let mut records: BTreeMap<String, GensrcRecord> = BTreeMap::new();
    for path in inp.records {
        match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| gensrc::parse_record(&t)) {
            Ok(r) => {
                records.insert(r.label.clone(), r);
            }
            Err(e) => rep.errors.push(format!("{path}: {e}")),
        }
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    let tmp_root = inp.root.join(gensrc::GENSRC_DIR).join(".tmp");
    for (label, rec) in &records {
        seen.insert(label.clone());
        let api = rec.gd_kotlin.as_ref().and_then(|k| k.api_version.clone());
        let lang = rec.gd_kotlin.as_ref().and_then(|k| k.language_version.clone());
        let main_repo = label.starts_with("//");
        if rec.files.is_empty() || !main_repo {
            // Kotlin toolchain data only (or an external target): nothing to unpack.
            let prev_dir = state.targets.remove(label).and_then(|m| m.target.dir);
            if let Some(d) = prev_dir {
                let _ = std::fs::remove_dir_all(inp.root.join(project_rel(&d, inp.prefix)));
            }
            if api.is_some() || lang.is_some() {
                let target =
                    GensrcTarget { kotlin_api_version: api, kotlin_language_version: lang, ..GensrcTarget::default() };
                state.targets.insert(label.clone(), Materialised { key: 0, target, bytes: 0 });
            }
            continue;
        }
        let inputs: Vec<PathBuf> = rec.files.iter().map(|f| inp.exec_root.join(f)).collect();
        let classpath = classpath_of(rec, inp);
        let metas: Vec<Option<std::fs::Metadata>> = inputs.iter().map(|p| std::fs::metadata(p).ok()).collect();
        let missing = metas.iter().any(Option::is_none);
        let mut key_text = String::new();
        for (p, m) in inputs.iter().zip(&metas) {
            let (size, mt) = m.as_ref().map_or((0, 0), |m| (m.len(), mtime_ns(m)));
            key_text.push_str(&format!("{}\u{0}{size}\u{0}{mt}\u{1}", p.display()));
        }
        let key = gd_core::fnv1a64(key_text.as_bytes());
        let ws_dir = format!("{}{}", inp.prefix, rel_dir(label));
        let abs_dir = inp.root.join(rel_dir(label));
        let prev = state.targets.get(label).cloned();
        if missing {
            // Not built (a failed generator, or an analysis without the group): keep what is there.
            rep.missing.push(label.clone());
            let mut m = prev.unwrap_or_default();
            m.target.missing = true;
            m.target.classpath = classpath;
            m.target.kotlin_api_version = api;
            m.target.kotlin_language_version = lang;
            if !abs_dir.exists() {
                m.target.dir = None;
            }
            state.targets.insert(label.clone(), m);
            continue;
        }
        if let Some(p) = prev.as_ref().filter(|p| p.key == key && !p.target.over_cap && abs_dir.is_dir()) {
            total_files += u64::from(p.target.files);
            total_bytes += p.bytes;
            let mut m = p.clone();
            m.target.missing = false;
            m.target.classpath = classpath;
            m.target.kotlin_api_version = api;
            m.target.kotlin_language_version = lang;
            state.targets.insert(label.clone(), m);
            rep.unchanged += 1;
            continue;
        }
        let over_total = total_files >= u64::from(inp.caps.max_files_total) || total_bytes >= inp.caps.max_bytes_total;
        let tmp = tmp_root.join(gensrc::target_dir_name(label));
        let _ = std::fs::remove_dir_all(&tmp);
        let filled = if over_total {
            Err(FillError::Cap)
        } else {
            std::fs::create_dir_all(&tmp)
                .map_err(|e| io(e, &tmp))
                .and_then(|()| fill(&tmp, &inputs, &inp.caps, &mut rep.errors))
        };
        match filled {
            Ok((files, bytes)) if total_files + u64::from(files) <= u64::from(inp.caps.max_files_total) => {
                match swap_in(&tmp, &abs_dir) {
                    Ok(()) => {
                        total_files += u64::from(files);
                        total_bytes += bytes;
                        let target = GensrcTarget {
                            dir: (files > 0).then(|| ws_dir.clone()),
                            over_cap: false,
                            files,
                            kotlin_api_version: api,
                            kotlin_language_version: lang,
                            missing: false,
                            classpath,
                        };
                        state.targets.insert(label.clone(), Materialised { key, target, bytes });
                        rep.written.push(label.clone());
                    }
                    Err(e) => rep.errors.push(format!("{label}: {e}")),
                }
            }
            Err(FillError::Io(e)) => {
                // Keep what an earlier sync unpacked.
                let _ = std::fs::remove_dir_all(&tmp);
                rep.errors.push(format!("{label}: {e}"));
                let mut m = prev.unwrap_or_default();
                m.target.kotlin_api_version = api;
                m.target.kotlin_language_version = lang;
                if !abs_dir.exists() {
                    m.target.dir = None;
                }
                state.targets.insert(label.clone(), m);
            }
            Ok(_) | Err(FillError::Cap) => {
                let _ = std::fs::remove_dir_all(&tmp);
                let _ = std::fs::remove_dir_all(&abs_dir);
                let target = GensrcTarget {
                    dir: None,
                    over_cap: true,
                    files: 0,
                    kotlin_api_version: api,
                    kotlin_language_version: lang,
                    missing: false,
                    classpath: Vec::new(),
                };
                state.targets.insert(label.clone(), Materialised { key, target, bytes: 0 });
                rep.over_cap.push(label.clone());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&tmp_root);
    if inp.full {
        let gone: Vec<String> = state.targets.keys().filter(|l| !seen.contains(*l)).cloned().collect();
        for l in gone {
            if let Some(m) = state.targets.remove(&l)
                && m.target.dir.is_some()
            {
                let _ = std::fs::remove_dir_all(inp.root.join(rel_dir(&l)));
                rep.removed += 1;
            }
        }
        // Directories nobody owns (an interrupted run, a state file that was lost).
        let owned: BTreeSet<String> = state.targets.keys().map(|l| gensrc::target_dir_name(l)).collect();
        if let Ok(rd) = std::fs::read_dir(inp.root.join(gensrc::GENSRC_DIR).join("jvm")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !owned.contains(&name) {
                    let _ = std::fs::remove_dir_all(e.path());
                    rep.removed += 1;
                }
            }
        }
    }
    rep
}

/// The jars of a record's classpath that exist without a build: `bazel-out/…/header_x.jar` of a downloaded
/// repository jar is replaced by the downloaded jar (`gd_sync::model::raw_repository_jar`); built jars that do not
/// exist are left out (the language servers would report a broken classpath).
fn classpath_of(rec: &GensrcRecord, inp: &Inputs<'_>) -> Vec<String> {
    let resolver = gd_sync::paths::PathResolver {
        output_base: inp.output_base.to_string_lossy().to_string(),
        exec_root: inp.exec_root.to_string_lossy().to_string(),
        ..gd_sync::paths::PathResolver::default()
    };
    let mut out: Vec<String> = Vec::new();
    for p in &rec.classpath {
        let abs = if p.starts_with("external/") { inp.output_base.join(p) } else { inp.exec_root.join(p) };
        let abs = abs.to_string_lossy().to_string();
        let jar = gd_sync::model::raw_repository_jar(&abs, &resolver).unwrap_or(abs);
        if Path::new(&jar).is_file() && !out.contains(&jar) {
            out.push(jar);
        }
    }
    out
}

/// Most labels [`missing_for_file`] returns.
const MAX_MISSING: usize = 16;

/// The labels among the owners of a root-relative file and their direct compile dependencies whose generated code
/// is not built (docs/DESIGN-v4-lsp.md §2.1 "Targeted build"): a materialised target over the cap or whose
/// generated files are missing, or a target with annotation-processing/KSP output (`generated_jars`) whose jar does
/// not exist. Sorted, at most [`MAX_MISSING`].
pub fn missing_for_file(ctx: &super::Ctx, root: &str, workspace_rel: &str, rel: &str) -> Vec<String> {
    let Some(snap) = ctx.index.snapshot() else { return Vec::new() };
    let ws_rel = format!("{workspace_rel}{rel}");
    let t = gd_store::CancelToken::new();
    let owners: Vec<String> =
        snap.owners(&ws_rel, &t).unwrap_or_default().into_iter().filter_map(|id| snap.label(id)).collect();
    let state = State::load(&ctx.cfg.root_dir(root));
    let mut candidates: BTreeSet<String> = BTreeSet::new();
    for o in &owners {
        let o = gd_index::display_label(o);
        if let Ok(Some(s)) = snap.aspect(&o) {
            for d in s.deps.iter().filter(|d| d.kind.is_compile()) {
                candidates.insert(d.label.clone());
            }
        }
        candidates.insert(o);
    }
    let mut out = Vec::new();
    for label in candidates {
        // Over the cap is not offered: building does not change the cap (the status lists those targets).
        let gensrc_missing = state.targets.get(&label).is_some_and(|m| m.target.missing);
        let apt_missing = snap.aspect(&label).ok().flatten().is_some_and(|s| {
            s.jvm.as_ref().is_some_and(|j| {
                !j.generated_jars.is_empty()
                    && !j
                        .generated_jars
                        .iter()
                        .any(|g| [&g.class_jar, &g.interface_jar].into_iter().flatten().any(|p| Path::new(p).exists()))
            })
        });
        if gensrc_missing || apt_missing {
            out.push(label);
            if out.len() >= MAX_MISSING {
                break;
            }
        }
    }
    out
}

/// A workspace-relative path relative to the project root (`prefix` = `""` or `"sub/"`).
fn project_rel(ws_rel: &str, prefix: &str) -> String {
    ws_rel.strip_prefix(prefix).unwrap_or(ws_rel).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gd-gensrc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample_jar() -> Vec<u8> {
        let hex = include_str!("zip_sample.hex");
        let digits: Vec<u8> = hex.bytes().filter(u8::is_ascii_hexdigit).collect();
        digits.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()).collect()
    }

    #[test]
    fn unpacks_links_skips_unchanged_and_removes_vanished() {
        let d = temp("m");
        let root = d.join("root");
        let exec = d.join("exec");
        std::fs::create_dir_all(exec.join("bazel-out/bin/p")).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(exec.join("bazel-out/bin/p/x-src.jar"), sample_jar()).unwrap();
        std::fs::write(exec.join("bazel-out/bin/p/Gen.java"), "package com.gen;\nclass Gen {}\n").unwrap();
        let rec = |label: &str, files: &[&str]| {
            serde_json::json!({"label": label, "kind": "java_proto_library", "files": files}).to_string()
        };
        std::fs::write(d.join("a.json"), rec("@@//p:x", &["bazel-out/bin/p/x-src.jar", "bazel-out/bin/p/Gen.java"]))
            .unwrap();
        std::fs::write(
            d.join("k.json"),
            serde_json::json!({"label": "//k:k", "kind": "kt_jvm_library", "files": [], "gd_kotlin": {"api_version": "1.9"}})
                .to_string(),
        )
        .unwrap();
        let records =
            vec![d.join("a.json").to_string_lossy().to_string(), d.join("k.json").to_string_lossy().to_string()];
        let mut st = State::default();
        let inp = Inputs {
            root: &root,
            prefix: "",
            exec_root: &exec,
            output_base: &exec,
            records: &records,
            full: true,
            caps: Caps::default(),
        };
        let rep = materialise(&inp, &mut st);
        assert_eq!(rep.written, vec!["//p:x".to_string()], "{rep:?}");
        let dir = root.join(rel_dir("//p:x"));
        assert!(dir.join("a/B.java").is_file());
        assert!(dir.join("a/C.kt").is_file());
        assert!(!dir.join("META-INF").exists());
        assert!(dir.join("com/gen/Gen.java").is_file(), "placed by package");
        let idx = st.index();
        assert_eq!(idx.dir_of("//p:x"), Some(rel_dir("//p:x").as_str()));
        assert_eq!(idx.targets["//p:x"].files, 3);
        assert_eq!(idx.kotlin_api_version("//k:k"), Some("1.9"));
        // Again: nothing rewritten.
        let rep = materialise(&inp, &mut st);
        assert!(rep.written.is_empty() && rep.unchanged == 1, "{rep:?}");
        // The output base loses the files (bazel clean): our copies stay; the target is "missing" but keeps its dir.
        std::fs::remove_dir_all(exec.join("bazel-out")).unwrap();
        assert!(dir.join("com/gen/Gen.java").is_file(), "hard link survives");
        let rep = materialise(&inp, &mut st);
        assert_eq!(rep.missing, vec!["//p:x".to_string()]);
        assert_eq!(st.index().dir_of("//p:x"), Some(rel_dir("//p:x").as_str()));
        // A full sync without the record: removed.
        let none: Vec<String> = Vec::new();
        let inp2 = Inputs { records: &none, ..inp };
        let rep = materialise(&inp2, &mut st);
        assert_eq!(rep.removed, 1);
        assert!(!dir.exists());
        assert!(st.targets.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn caps_and_paths() {
        let d = temp("c");
        let root = d.join("root");
        let exec = d.join("exec");
        std::fs::create_dir_all(&exec).unwrap();
        std::fs::write(exec.join("x-src.jar"), sample_jar()).unwrap();
        std::fs::write(d.join("a.json"), r#"{"label":"//p:x","files":["x-src.jar"]}"#).unwrap();
        let records = vec![d.join("a.json").to_string_lossy().to_string()];
        let caps = Caps { max_files_per_target: 1, ..Caps::default() };
        let mut st = State::default();
        let inp = Inputs {
            root: &root,
            prefix: "sub/",
            exec_root: &exec,
            output_base: &exec,
            records: &records,
            full: true,
            caps,
        };
        let rep = materialise(&inp, &mut st);
        assert_eq!(rep.over_cap, vec!["//p:x".to_string()]);
        assert_eq!(st.index().over_cap(), vec!["//p:x"]);
        assert_eq!(st.index().dir_of("//p:x"), None);
        // Under the cap, the model path carries the prefix.
        let inp = Inputs { caps: Caps::default(), ..inp };
        materialise(&inp, &mut st);
        assert_eq!(st.index().dir_of("//p:x").unwrap(), format!("sub/{}", rel_dir("//p:x")));
        assert_eq!(safe_rel("../x"), None);
        assert_eq!(safe_rel("/x"), None);
        assert_eq!(safe_rel("a/./b"), None);
        assert_eq!(safe_rel("a/b.java"), Some("a/b.java"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
