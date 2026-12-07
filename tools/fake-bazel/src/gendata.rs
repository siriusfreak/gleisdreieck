//! Read access to the generator output (`cargo xtask gen-scale --out <dir>`, layout in docs/IFACE-CHANGES.md, WP27):
//! `query/packages.tsv` slices of `query/main.ndjson`, `query/broken.txt`, `query/ext/<repo>.ndjson`.

use crate::ctx::Stop;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// One package's slice of `main.ndjson`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slice {
    /// Byte offset.
    pub off: u64,
    /// Byte length.
    pub len: u64,
    /// Records.
    pub records: u64,
}

/// The generator output.
#[derive(Debug, Clone)]
pub struct Gen {
    /// `--out` directory.
    pub root: PathBuf,
    /// Main-repository packages with targets.
    pub pkgs: BTreeMap<String, Slice>,
    /// Broken packages (`broken.txt`).
    pub broken: BTreeSet<String>,
}

/// An external repository's records grouped by package.
#[derive(Debug, Clone, Default)]
pub struct ExtRepo {
    /// Canonical name (`ext_000+`).
    pub canonical: String,
    /// Package → record lines.
    pub pkgs: BTreeMap<String, Vec<String>>,
}

/// Whether `dir` looks like a generator output directory.
pub fn is_gen_dir(dir: &Path) -> bool {
    dir.join("query").join("packages.tsv").is_file()
}

impl Gen {
    /// Opens `root`.
    pub fn open(root: &Path) -> Result<Self, String> {
        let q = root.join("query");
        let tsv = std::fs::read_to_string(q.join("packages.tsv"))
            .map_err(|e| format!("{}: {e}", q.join("packages.tsv").display()))?;
        let mut pkgs = BTreeMap::new();
        for (i, line) in tsv.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            let num = |k: usize| f.get(k).and_then(|v| v.parse::<u64>().ok());
            match (f.first(), num(1), num(2), num(3)) {
                (Some(p), Some(off), Some(len), Some(records)) => {
                    pkgs.insert((*p).to_string(), Slice { off, len, records });
                }
                _ => return Err(format!("packages.tsv:{}: malformed line {line:?}", i + 1)),
            }
        }
        let broken = std::fs::read_to_string(q.join("broken.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        Ok(Self { root: root.to_path_buf(), pkgs, broken })
    }

    /// `query/main.ndjson`.
    pub fn ndjson(&self) -> PathBuf {
        self.root.join("query").join("main.ndjson")
    }

    /// Calls `f` with every record line (without `\n`) of main-repository package `pkg`.
    pub fn for_each_line(&self, pkg: &str, f: &mut dyn FnMut(&[u8]) -> Result<(), Stop>) -> Result<(), Stop> {
        let Some(s) = self.pkgs.get(pkg) else { return Ok(()) };
        let mut file = File::open(self.ndjson())?;
        file.seek(SeekFrom::Start(s.off))?;
        let mut r = BufReader::with_capacity(1 << 20, file.take(s.len));
        let mut line = Vec::new();
        loop {
            line.clear();
            if r.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if !line.is_empty() {
                f(&line)?;
            }
        }
    }

    /// Loads external repository `name` (apparent or canonical, with or without `@`); `None` when unknown.
    pub fn ext_repo(&self, name: &str) -> Option<ExtRepo> {
        let base = name.trim_start_matches('@').trim_end_matches(['+', '~']);
        let path = self.root.join("query").join("ext").join(format!("{base}.ndjson"));
        let text = std::fs::read_to_string(path).ok()?;
        let mut repo = ExtRepo::default();
        for line in text.lines().filter(|l| !l.is_empty()) {
            let Some(label) = record_label(line.as_bytes()) else { continue };
            let Some((r, pkg, _)) = split_label(label) else { continue };
            if repo.canonical.is_empty() {
                repo.canonical = r.to_string();
            }
            repo.pkgs.entry(pkg.to_string()).or_default().push(line.to_string());
        }
        if repo.canonical.is_empty() {
            repo.canonical = format!("{base}+");
        }
        Some(repo)
    }
}

fn field<'a>(line: &'a [u8], key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\":\"");
    let pat = pat.as_bytes();
    let start = line.windows(pat.len()).position(|w| w == pat)? + pat.len();
    let rest = line.get(start..)?;
    let end = rest.iter().position(|b| *b == b'"')?;
    std::str::from_utf8(rest.get(..end)?).ok()
}

/// The label (`rule.name`) of a `streamed_jsonproto` record line.
pub fn record_label(line: &[u8]) -> Option<&str> {
    field(line, "name")
}

/// The rule class of a record line.
pub fn record_class(line: &[u8]) -> Option<&str> {
    field(line, "ruleClass")
}

/// `@@repo//pkg:name` → (`repo`, `pkg`, `name`); the main repository is `""`.
pub fn split_label(label: &str) -> Option<(&str, &str, &str)> {
    let l = label.trim_start_matches('@');
    let (repo, rest) = l.split_once("//")?;
    let (pkg, name) = match rest.split_once(':') {
        Some((p, n)) => (p, n),
        None => (rest, rest.rsplit('/').next().unwrap_or(rest)),
    };
    Some((repo, pkg, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_fields() {
        let line =
            br#"{"type":"RULE","rule":{"name":"@@//a/b:c_1","ruleClass":"lib","location":"a/b/BUILD.bazel:1:1"}}"#;
        assert_eq!(record_label(line), Some("@@//a/b:c_1"));
        assert_eq!(record_class(line), Some("lib"));
        assert_eq!(split_label("@@//a/b:c"), Some(("", "a/b", "c")));
        assert_eq!(split_label("@@ext_000+//p:x"), Some(("ext_000+", "p", "x")));
        assert_eq!(split_label("//a/b"), Some(("", "a/b", "b")));
        assert_eq!(split_label("nolabel"), None);
    }
}
