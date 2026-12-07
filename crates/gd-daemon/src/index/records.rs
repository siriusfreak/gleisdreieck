//! T1 records (docs/DESIGN-v3-daemon.md §5.4.2): the index query's stdout (`streamed_jsonproto` lines or
//! `streamed_proto` records, chunks split anywhere) → [`TargetRecord`]s grouped per package, plus the line policy
//! (S-11: records up to 64 MiB are parsed natively, a longer one marks its package `PKG_FAILED(too_large)`), parse
//! errors (skipped and counted) and the attribution of stderr errors to packages (S-14).
//!
//! Grouping: with `--order_output=no` Bazel prints the targets of one package together (U-34). [`RecordReader`]
//! closes a package when the next record names another one; a package that shows up again after it was closed is
//! reported in [`RecordReader::split`] (the full-T1 driver re-queries those, so a package record is never partial),
//! unless the reader buffers everything ([`RecordReader::buffered`], lazy and delta queries).

use gd_bazel_cli::index_query::IndexFormat;
use gd_bazel_cli::query_proto::{ProtoItem, StreamedProtoReader};
use gd_store::TargetRecord;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// The longest query record parsed natively (S-11).
pub const MAX_RECORD: usize = 64 << 20;

/// The targets of one package from one query.
#[derive(Debug, Clone, PartialEq)]
pub struct PkgTargets {
    /// Canonical repository (`""` = main).
    pub repo: String,
    /// Package path.
    pub pkg: String,
    /// Workspace-relative BUILD file from the records' `location`, when known.
    pub build_file: Option<String>,
    /// Targets.
    pub targets: Vec<TargetRecord>,
}

/// Splits a canonical label: `@@repo//pkg:name` / `@repo//pkg:name` / `//pkg:name` → (repo, pkg, name).
pub fn split_label(label: &str) -> Option<(String, String, String)> {
    let (repo, rest) = if let Some(r) = label.strip_prefix("@@").or_else(|| label.strip_prefix('@')) {
        let (repo, rest) = r.split_once("//")?;
        (repo.to_string(), rest)
    } else {
        (String::new(), label.strip_prefix("//")?)
    };
    let (pkg, name) = rest.split_once(':').unwrap_or((rest, rest.rsplit('/').next().unwrap_or(rest)));
    Some((repo, pkg.to_string(), name.to_string()))
}

/// The label in the first bytes of a JSON target line (`"name":"…"`), for a record too large to parse.
fn json_head_label(head: &[u8]) -> Option<String> {
    let s = String::from_utf8_lossy(head);
    let at = s.find("\"name\":\"")? + "\"name\":\"".len();
    let rest = s.get(at..)?;
    let end = rest.find('"')?;
    Some(rest.get(..end)?.to_string())
}

/// Incremental reader of one query's stdout.
pub struct RecordReader {
    format: IndexFormat,
    ws: String,
    max_record: usize,
    /// JSON: the current partial line.
    line: Vec<u8>,
    /// JSON: skipping an over-long line (bytes so far, head kept for the label).
    skipping: Option<u64>,
    proto: StreamedProtoReader,
    buffer_all: bool,
    cur: Option<PkgTargets>,
    all: BTreeMap<(String, String), PkgTargets>,
    ready: Vec<PkgTargets>,
    closed: HashSet<(String, String)>,
    /// Packages that showed up again after they were closed (U-34 violated): their records are partial.
    pub split: BTreeSet<(String, String)>,
    /// Packages with a record over the limit (`PKG_FAILED(too_large)`), and records whose label was not visible.
    pub too_large: BTreeSet<(String, String)>,
    /// Over-long records without a visible label.
    pub too_large_unknown: u64,
    /// Records that did not parse (skipped).
    pub parse_errors: u64,
    /// Targets read.
    pub targets: u64,
    /// Bytes read.
    pub bytes: u64,
}

impl RecordReader {
    /// A reader that hands out each package as soon as the next one starts.
    pub fn streaming(format: IndexFormat, ws: &str) -> Self {
        Self::new(format, ws, false, MAX_RECORD)
    }

    /// A reader that keeps everything until [`RecordReader::finish`] (merging split packages).
    pub fn buffered(format: IndexFormat, ws: &str) -> Self {
        Self::new(format, ws, true, MAX_RECORD)
    }

    /// A reader with an explicit record limit (tests).
    pub fn new(format: IndexFormat, ws: &str, buffer_all: bool, max_record: usize) -> Self {
        RecordReader {
            format,
            ws: ws.to_string(),
            max_record,
            line: Vec::new(),
            skipping: None,
            proto: StreamedProtoReader::new(max_record),
            buffer_all,
            cur: None,
            all: BTreeMap::new(),
            ready: Vec::new(),
            closed: HashSet::new(),
            split: BTreeSet::new(),
            too_large: BTreeSet::new(),
            too_large_unknown: 0,
            parse_errors: 0,
            targets: 0,
            bytes: 0,
        }
    }

    /// Feeds a stdout chunk.
    pub fn feed(&mut self, chunk: &[u8]) {
        self.bytes += chunk.len() as u64;
        match self.format {
            IndexFormat::Json => self.feed_json(chunk),
            IndexFormat::Proto => {
                let mut items = Vec::new();
                self.proto.feed(chunk, &mut items);
                for i in items {
                    self.item(i);
                }
            }
        }
    }

    fn feed_json(&mut self, mut chunk: &[u8]) {
        while !chunk.is_empty() {
            let nl = memchr_nl(chunk);
            let (part, rest, complete) = match nl {
                Some(i) => (chunk.get(..i).unwrap_or_default(), chunk.get(i + 1..).unwrap_or_default(), true),
                None => (chunk, &[][..], false),
            };
            chunk = rest;
            if let Some(n) = self.skipping.as_mut() {
                *n += part.len() as u64;
                if complete {
                    self.skipping = None;
                }
                continue;
            }
            if self.line.len() + part.len() > self.max_record {
                // Over the limit: keep the head for the label, drop the rest of the line unbuffered.
                let head_len = self.line.len().min(4096);
                let mut head = self.line.get(..head_len).unwrap_or_default().to_vec();
                if head.len() < 4096 {
                    head.extend_from_slice(part.get(..(4096 - head.len()).min(part.len())).unwrap_or_default());
                }
                let label = json_head_label(&head);
                self.too_large_label(label);
                self.line = Vec::new();
                if !complete {
                    self.skipping = Some(part.len() as u64);
                }
                continue;
            }
            self.line.extend_from_slice(part);
            if complete {
                let line = std::mem::take(&mut self.line);
                self.json_line(&line);
                if self.line.capacity() < (1 << 20) {
                    self.line = Vec::with_capacity(line.capacity().min(1 << 20));
                }
            }
        }
    }

    fn json_line(&mut self, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        if text.trim().is_empty() {
            return;
        }
        match gd_bazel_cli::query_out::parse_streamed_jsonproto_line(&text) {
            Ok(t) => self.target(&t),
            Err(_) => self.parse_errors += 1,
        }
    }

    fn item(&mut self, i: ProtoItem) {
        match i {
            ProtoItem::Target(t) => self.target(&t),
            ProtoItem::Invalid { .. } => self.parse_errors += 1,
            ProtoItem::TooLarge { label, .. } => self.too_large_label(label),
        }
    }

    fn too_large_label(&mut self, label: Option<String>) {
        match label.as_deref().and_then(split_label) {
            Some((repo, pkg, _)) => {
                self.too_large.insert((repo, pkg));
            }
            None => self.too_large_unknown += 1,
        }
    }

    fn target(&mut self, t: &gd_bazel_cli::query_out::QueryTarget) {
        let Some((repo, pkg, _)) = split_label(&t.label) else {
            self.parse_errors += 1;
            return;
        };
        let Some(rec) = TargetRecord::from_query(t, &self.ws) else { return };
        self.targets += 1;
        let build_file = t.location.as_deref().and_then(|l| gd_store::build_file_of_location(l, &self.ws));
        let key = (repo, pkg);
        if self.buffer_all {
            let e = self.all.entry(key.clone()).or_insert_with(|| PkgTargets {
                repo: key.0.clone(),
                pkg: key.1.clone(),
                build_file: None,
                targets: Vec::new(),
            });
            if e.build_file.is_none() {
                e.build_file = build_file;
            }
            e.targets.push(rec);
            return;
        }
        let same = self.cur.as_ref().is_some_and(|c| c.repo == key.0 && c.pkg == key.1);
        if !same {
            if let Some(mut c) = self.cur.take() {
                self.closed.insert((c.repo.clone(), c.pkg.clone()));
                rule_srcs_to_deps(&mut c);
                self.ready.push(c);
            }
            if self.closed.contains(&key) {
                self.split.insert(key.clone());
            }
            self.cur = Some(PkgTargets { repo: key.0, pkg: key.1, build_file: None, targets: Vec::new() });
        }
        if let Some(c) = self.cur.as_mut() {
            if c.build_file.is_none() {
                c.build_file = build_file;
            }
            c.targets.push(rec);
        }
    }

    /// Packages completed so far (streaming mode).
    pub fn take_ready(&mut self) -> Vec<PkgTargets> {
        std::mem::take(&mut self.ready)
    }

    /// Ends the stream: a trailing partial line is parsed; every remaining package is returned.
    pub fn finish(&mut self) -> Vec<PkgTargets> {
        match self.format {
            IndexFormat::Json => {
                if self.skipping.take().is_none() && !self.line.is_empty() {
                    let line = std::mem::take(&mut self.line);
                    self.json_line(&line);
                }
            }
            IndexFormat::Proto => {
                let mut items = Vec::new();
                self.proto.finish(&mut items);
                for i in items {
                    self.item(i);
                }
            }
        }
        let mut out = std::mem::take(&mut self.ready);
        if let Some(mut c) = self.cur.take() {
            self.closed.insert((c.repo.clone(), c.pkg.clone()));
            rule_srcs_to_deps(&mut c);
            out.push(c);
        }
        out.extend(std::mem::take(&mut self.all).into_values().map(|mut p| {
            rule_srcs_to_deps(&mut p);
            p
        }));
        out
    }
}

/// v2.1 `TargetIndex::from_query`: a `srcs` label that names a rule is a dependency, not a file.
/// [`TargetRecord::from_query`] sees one target at a time and turns every `srcs` label into a path; with the whole
/// package at hand, a path equal to `<pkg>/<rule name>` of the same package is moved back to `deps`
/// ([`EdgeKind::Other`](gd_index::EdgeKind::Other), ahead of the attribute edges as in v2.1). Rules of other packages
/// named in `srcs` need the store's cross-package join (WP21).
pub fn rule_srcs_to_deps(p: &mut PkgTargets) {
    let dir = if p.pkg.is_empty() { String::new() } else { format!("{}/", p.pkg) };
    let rules: HashSet<String> = p.targets.iter().map(|t| format!("{dir}{}", t.name)).collect();
    if !p.targets.iter().any(|t| t.srcs.iter().any(|s| rules.contains(s))) {
        return;
    }
    let repo = if p.repo.is_empty() { String::new() } else { format!("@@{}", p.repo) };
    for t in &mut p.targets {
        if !t.srcs.iter().any(|s| rules.contains(s)) {
            continue;
        }
        let mut moved: Vec<(String, gd_index::EdgeKind)> = Vec::new();
        t.srcs.retain(|s| {
            if !rules.contains(s) {
                return true;
            }
            let name = s.get(dir.len()..).unwrap_or(s);
            let label = format!("{repo}//{}:{name}", p.pkg);
            if !moved.iter().any(|(l, _)| *l == label) && !t.deps.iter().any(|(l, _)| *l == label) {
                moved.push((label, gd_index::EdgeKind::Other));
            }
            false
        });
        moved.append(&mut t.deps);
        t.deps = moved;
    }
}

fn memchr_nl(s: &[u8]) -> Option<usize> {
    s.iter().position(|&b| b == b'\n')
}

/// stderr of one index query: packages named by errors (S-14) and whether any error could not be attributed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ErrScan {
    /// Packages named by error lines (`@@repo//pkg` for external ones).
    pub failed: BTreeSet<String>,
    /// `ERROR:` lines that name no package.
    pub unattributed: u64,
    /// The first few error lines (status tooltip).
    pub sample: Vec<String>,
}

impl ErrScan {
    /// Scans one stderr line.
    pub fn line(&mut self, line: &str, ws: &str) {
        let l = line.trim();
        if !l.starts_with("ERROR:") {
            return;
        }
        if self.sample.len() < 8 {
            self.sample.push(l.chars().take(300).collect());
        }
        match gd_bazel_cli::index_query::package_of_error(l, ws) {
            Some(p) => {
                self.failed.insert(p);
            }
            None if is_summary_error(l) => {}
            None => self.unattributed += 1,
        }
    }
}

/// Bazel's closing lines that only summarise errors already reported per package.
fn is_summary_error(l: &str) -> bool {
    l.contains("Evaluation of query")
        || l.contains("errors were encountered while computing")
        || l.contains("Query evaluation failed")
        || l.contains("command succeeded, but there were errors")
        || l.contains("command succeeded, but there were loading phase errors")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(label: &str, size: usize) -> String {
        let pad = "x".repeat(size);
        format!(
            "{{\"type\":\"RULE\",\"rule\":{{\"name\":\"{label}\",\"ruleClass\":\"lib\",\"location\":\"a/BUILD.bazel:3:4\",\"attribute\":[{{\"name\":\"tags\",\"type\":\"STRING_LIST\",\"stringListValue\":[\"{pad}\"]}}]}}}}\n"
        )
    }

    #[test]
    fn labels() {
        assert_eq!(split_label("@@//a/b:c"), Some((String::new(), "a/b".into(), "c".into())));
        assert_eq!(split_label("//:c"), Some((String::new(), String::new(), "c".into())));
        assert_eq!(split_label("@@ext+//p:q"), Some(("ext+".into(), "p".into(), "q".into())));
        assert_eq!(split_label("nolabel"), None);
    }

    #[test]
    fn streaming_groups_and_detects_splits() {
        let mut r = RecordReader::streaming(IndexFormat::Json, "/ws");
        let text = [rec("@@//a:x", 1), rec("@@//a:y", 1), rec("@@//b:z", 1), rec("@@//a:w", 1)].concat();
        // Feed in odd chunk sizes.
        for c in text.as_bytes().chunks(7) {
            r.feed(c);
        }
        let ready = r.take_ready();
        assert_eq!(ready.len(), 2);
        assert_eq!(ready[0].pkg, "a");
        assert_eq!(ready[0].targets.len(), 2);
        assert_eq!(ready[0].build_file.as_deref(), Some("a/BUILD.bazel"));
        let rest = r.finish();
        assert_eq!(rest.len(), 1);
        assert!(r.split.contains(&(String::new(), "a".to_string())));
        assert_eq!(r.targets, 4);
    }

    #[test]
    fn buffered_merges() {
        let mut r = RecordReader::buffered(IndexFormat::Json, "/ws");
        r.feed([rec("@@//a:x", 1), rec("@@//b:z", 1), rec("@@//a:w", 1)].concat().as_bytes());
        let out = r.finish();
        assert_eq!(out.len(), 2);
        assert_eq!(out.iter().find(|p| p.pkg == "a").map(|p| p.targets.len()), Some(2));
        assert!(r.split.is_empty());
    }

    /// S-11: a 3 MiB record is parsed, a 65 MiB one marks its package `too_large`; the stream continues.
    #[test]
    fn line_policy_3_and_65_mib() {
        let mut r = RecordReader::streaming(IndexFormat::Json, "/ws");
        let big = rec("@@//big:three", 3 << 20);
        let huge = rec("@@//huge:sixtyfive", 65 << 20);
        for c in big.as_bytes().chunks(1 << 16) {
            r.feed(c);
        }
        for c in huge.as_bytes().chunks(1 << 20) {
            r.feed(c);
        }
        r.feed(rec("@@//after:ok", 1).as_bytes());
        let mut out = r.take_ready();
        out.extend(r.finish());
        let pkgs: Vec<&str> = out.iter().map(|p| p.pkg.as_str()).collect();
        assert_eq!(pkgs, vec!["big", "after"]);
        assert_eq!(out[0].targets[0].tags[0].len(), 3 << 20);
        assert!(r.too_large.contains(&(String::new(), "huge".to_string())));
        assert_eq!(r.parse_errors, 0);
    }

    #[test]
    fn too_large_without_newline_at_end_and_parse_errors() {
        let mut r = RecordReader::new(IndexFormat::Json, "/ws", false, 1024);
        r.feed(b"not json\n");
        r.feed(rec("@@//p:q", 2000).trim_end().as_bytes());
        let out = r.finish();
        assert!(out.is_empty());
        assert_eq!(r.parse_errors, 1);
        assert!(r.too_large.contains(&(String::new(), "p".to_string())));
    }

    #[test]
    fn proto_records() {
        use gd_bazel_cli::query_out::parse_streamed_jsonproto_line;
        let mut bytes = Vec::new();
        for l in [rec("@@//a:x", 1), rec("@@//a:y", 1), rec("@@ext+//e:z", 1)] {
            let t = parse_streamed_jsonproto_line(&l).unwrap();
            gd_bazel_cli::query_proto::encode_target(&t, &mut bytes);
        }
        let mut r = RecordReader::streaming(IndexFormat::Proto, "/ws");
        for c in bytes.chunks(5) {
            r.feed(c);
        }
        let mut out = r.take_ready();
        out.extend(r.finish());
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].repo, "ext+");
        assert_eq!(r.targets, 3);
    }

    fn rule_with(label: &str, srcs: &[&str], deps: &[&str]) -> String {
        let list = |v: &[&str]| v.iter().map(|x| format!("\"{x}\"")).collect::<Vec<_>>().join(",");
        format!(
            "{{\"type\":\"RULE\",\"rule\":{{\"name\":\"{label}\",\"ruleClass\":\"filegroup\",\"attribute\":[\
             {{\"name\":\"srcs\",\"type\":\"LABEL_LIST\",\"stringListValue\":[{}]}},\
             {{\"name\":\"deps\",\"type\":\"LABEL_LIST\",\"stringListValue\":[{}]}}]}}}}\n",
            list(srcs),
            list(deps)
        )
    }

    /// v2.1 parity (ws-minimal `//lib:greetings`, `srcs = [":greetings_0", ":greetings_1"]`): `srcs` naming rules of
    /// the package are deps, not files; real files and other packages' labels stay files.
    #[test]
    fn rule_srcs_become_deps_streaming_and_buffered() {
        let text = [
            rule_with("@@//lib:greetings", &["@@//lib:greetings_0", ":greetings_1", "a.txt", "//other:x"], &["//d:d"]),
            rule_with("@@//lib:greetings_0", &["g0.txt"], &[]),
            rule_with("@@//lib:greetings_1", &[], &[]),
            rule_with("@@//:root", &[":lib_gen", "root.txt"], &["//:lib_gen"]),
            rule_with("@@//:lib_gen", &[], &[]),
            rule_with("@@ext+//p:e", &[":f", "@@ext+//p:g.c"], &[]),
            rule_with("@@ext+//p:f", &[], &[]),
        ]
        .concat();
        for buffered in [false, true] {
            let mut r = if buffered {
                RecordReader::buffered(IndexFormat::Json, "/ws")
            } else {
                RecordReader::streaming(IndexFormat::Json, "/ws")
            };
            for c in text.as_bytes().chunks(11) {
                r.feed(c);
            }
            let mut out = r.take_ready();
            out.extend(r.finish());
            let t = |pkg: &str, name: &str| {
                out.iter()
                    .find(|p| p.pkg == pkg)
                    .and_then(|p| p.targets.iter().find(|t| t.name == name))
                    .cloned()
                    .unwrap()
            };
            let g = t("lib", "greetings");
            assert_eq!(g.srcs, vec!["lib/a.txt".to_string(), "other/x".to_string()], "buffered={buffered}");
            let deps: Vec<(&str, gd_index::EdgeKind)> = g.deps.iter().map(|(l, k)| (l.as_str(), *k)).collect();
            assert_eq!(
                deps,
                vec![
                    ("//lib:greetings_0", gd_index::EdgeKind::Other),
                    ("//lib:greetings_1", gd_index::EdgeKind::Other),
                    ("//d:d", gd_index::EdgeKind::Compile),
                ]
            );
            assert_eq!(t("lib", "greetings_0").srcs, vec!["lib/g0.txt".to_string()]);
            // Root package; a label already in `deps` is not duplicated.
            let root = t("", "root");
            assert_eq!(root.srcs, vec!["root.txt".to_string()]);
            assert_eq!(root.deps.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>(), vec!["//:lib_gen"]);
            // External repository.
            let e = t("p", "e");
            assert_eq!(e.srcs, vec!["p/g.c".to_string()]);
            assert_eq!(e.deps, vec![("@@ext+//p:f".to_string(), gd_index::EdgeKind::Other)]);
        }
    }

    #[test]
    fn stderr_attribution() {
        let mut e = ErrScan::default();
        for l in [
            "Loading: 3 packages",
            "ERROR: /ws/a/BUILD.bazel:1:1: name 'X' is not defined",
            "ERROR: package contains errors: a",
            "ERROR: no such package 'gone': BUILD file not found",
            "ERROR: Evaluation of query \"x\" failed: errors were encountered while computing transitive closure",
            "ERROR: something went wrong",
        ] {
            e.line(l, "/ws");
        }
        assert_eq!(e.failed, ["a".to_string(), "gone".to_string()].into_iter().collect());
        assert_eq!(e.unattributed, 1);
    }
}
