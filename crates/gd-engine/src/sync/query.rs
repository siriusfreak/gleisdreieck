//! The quick-sync query (§4.2.1 / S4): streamed NDJSON → index, one poll at a time, and stderr classification.

use gd_bazel_cli::query_out::{self, QueryTarget};
use gd_index::{TargetIndex, TargetSummary};
use std::collections::{BTreeMap, HashSet};

/// Lines parsed per `from_query` batch (bounded memory: only one batch of raw targets is alive).
const BATCH: usize = 512;
/// A partial NDJSON line longer than this is dropped (no target is that large; bounded memory).
const MAX_LINE: usize = 16 << 20;

/// Accumulates the index of a running `query --output=streamed_jsonproto`.
#[derive(Debug, Default)]
pub(crate) struct QueryAcc {
    workspace: String,
    line: String,
    batch: Vec<QueryTarget>,
    targets: Vec<TargetSummary>,
    deps: BTreeMap<String, Vec<String>>,
    /// Lines that were not valid query JSON.
    pub invalid: u32,
}

impl QueryAcc {
    /// `workspace` turns `location` paths into workspace-relative BUILD files.
    pub fn new(workspace: &str) -> Self {
        Self { workspace: workspace.to_string(), ..Self::default() }
    }

    /// Feeds polled stdout (partial lines are kept).
    pub fn feed(&mut self, stdout: &str) {
        let mut rest = stdout;
        while let Some(i) = rest.find('\n') {
            let (head, tail) = rest.split_at(i);
            self.line.push_str(head);
            let line = std::mem::take(&mut self.line);
            self.push_line(&line);
            rest = tail.get(1..).unwrap_or_default();
        }
        self.line.push_str(rest);
        if self.line.len() > MAX_LINE {
            self.line.clear();
            self.invalid = self.invalid.saturating_add(1);
        }
        self.flush();
    }

    /// Targets parsed so far (complete lines only; the guard of `Limits::max_index_targets`).
    pub fn count(&self) -> usize {
        self.targets.len().saturating_add(self.batch.len())
    }

    fn push_line(&mut self, line: &str) {
        let t = line.trim();
        if t.is_empty() {
            return;
        }
        match query_out::parse_streamed_jsonproto_line(t) {
            Ok(q) => self.batch.push(q),
            Err(_) => self.invalid = self.invalid.saturating_add(1),
        }
        if self.batch.len() >= BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        let idx = TargetIndex::from_query(&self.batch, &self.workspace);
        self.batch.clear();
        self.targets.extend(idx.targets);
        for (k, v) in idx.deps {
            self.deps.insert(k, v);
        }
    }

    /// The finished index. `from_query` decides "rule or file" for `srcs` labels within one batch only; labels of rules
    /// that arrived in another batch are moved from `srcs` to `deps` here, so the result does not depend on chunking.
    pub fn finish(mut self) -> TargetIndex {
        let line = std::mem::take(&mut self.line);
        self.push_line(&line);
        self.flush();
        let mut targets = std::mem::take(&mut self.targets);
        let mut deps = std::mem::take(&mut self.deps);
        move_rule_srcs(&mut targets, &mut deps);
        let mut idx = TargetIndex::default();
        idx.targets = targets;
        idx.deps = deps;
        idx.finish();
        idx
    }
}

/// Moves `srcs` entries that name rule targets into `deps` (see [`QueryAcc::finish`]).
fn move_rule_srcs(targets: &mut [TargetSummary], deps: &mut BTreeMap<String, Vec<String>>) {
    let rules: HashSet<String> = targets.iter().map(|t| t.label.clone()).collect();
    for t in targets.iter_mut() {
        let mut moved: Vec<String> = Vec::new();
        t.srcs.retain(|s| match rule_label_of_file(s, &rules) {
            Some(l) => {
                moved.push(l);
                false
            }
            None => true,
        });
        if !moved.is_empty() {
            let d = deps.entry(t.label.clone()).or_default();
            for l in moved {
                if !d.contains(&l) {
                    d.push(l);
                }
            }
        }
    }
}

/// The rule label a workspace-relative "file" path stands for (`a/b/c` → `//a/b:c`, `//a:b/c` or `//:a/b/c`).
fn rule_label_of_file(file: &str, rules: &HashSet<String>) -> Option<String> {
    let root = format!("//:{file}");
    if rules.contains(&root) {
        return Some(root);
    }
    for (i, _) in file.match_indices('/') {
        let (pkg, name) = (file.get(..i)?, file.get(i + 1..)?);
        let l = format!("//{pkg}:{name}");
        if rules.contains(&l) {
            return Some(l);
        }
    }
    None
}

/// A classified stderr line of a query or build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ErrLine {
    /// `ERROR: Skipping '//<prefix>.bazelbsp/...': no targets found beneath …` before the aspect exists (U-19).
    ExpectedSkip,
    /// An error about a pattern or package: `(subject, message)`.
    Pattern(String, String),
    /// Any other `ERROR:` line (message without the prefix).
    Other(String),
}

/// `None` for lines that are not Bazel `ERROR:` (or `FATAL:`) lines.
pub(crate) fn classify_error(line: &str, prefix: &str) -> Option<ErrLine> {
    let clean = gd_core::strip_ansi(line);
    let t = clean.trim();
    let t = match t.strip_prefix('(') {
        Some(rest) if rest.find(") ").is_some_and(|i| i <= 9) => rest.split_once(") ").map_or(t, |(_, r)| r),
        _ => t,
    };
    let msg = t.strip_prefix("ERROR:").or_else(|| t.strip_prefix("FATAL:"))?.trim().to_string();
    if gd_bazel_cli::is_expected_bazelbsp_skip(t, prefix) {
        return Some(ErrLine::ExpectedSkip);
    }
    for marker in ["Skipping '", "no such package '", "no such target '"] {
        if let Some(i) = msg.find(marker)
            && let Some(rest) = msg.get(i + marker.len()..)
            && let Some(end) = rest.find('\'')
            && let Some(subject) = rest.get(..end)
        {
            let subject = subject.trim_start_matches('@').to_string();
            return Some(ErrLine::Pattern(subject, msg.clone()));
        }
    }
    Some(ErrLine::Other(msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/w";

    fn rule(label: &str, kind: &str, srcs: &[&str]) -> String {
        let list: Vec<String> = srcs.iter().map(|s| format!("\"{s}\"")).collect();
        format!(
            r#"{{"type":"RULE","rule":{{"name":"{label}","ruleClass":"{kind}","location":"/w/pkg/BUILD.bazel:1:1","attribute":[{{"name":"srcs","type":"LABEL_LIST","stringListValue":[{}],"explicitlySpecified":true}}]}}}}"#,
            list.join(",")
        )
    }

    #[test]
    fn chunked_feed_equals_whole_feed() {
        let text = [
            rule("//pkg:gen", "genrule", &["//pkg:in.txt"]),
            rule("//pkg:lib", "java_library", &["//pkg:A.java", "//pkg:gen"]),
            rule("//pkg:other", "java_library", &["//pkg:B.java"]),
        ]
        .join("\n")
            + "\n";
        let mut whole = QueryAcc::new(ROOT);
        whole.feed(&text);
        let whole = whole.finish();
        for cut in [1, 10, 200, text.len() / 2, text.len() - 1] {
            let mut acc = QueryAcc::new(ROOT);
            let (a, b) = text.split_at(cut);
            acc.feed(a);
            acc.feed(b);
            assert_eq!(acc.finish(), whole, "cut at {cut}");
        }
        assert_eq!(whole.targets.len(), 3);
        // The generated `srcs` entry is a dependency, not a source file.
        let lib = whole.get("//pkg:lib").unwrap();
        assert_eq!(lib.srcs, vec!["pkg/A.java"]);
        assert!(whole.deps_of("//pkg:lib").contains(&"//pkg:gen".to_string()));
    }

    #[test]
    fn rule_srcs_across_batches_become_deps() {
        // One target per batch: from_query cannot see the rule in the other batch.
        let mut targets = vec![TargetSummary::new("//a:gen", "genrule", gd_index::IndexSource::Query), {
            let mut t = TargetSummary::new("//b:lib", "java_library", gd_index::IndexSource::Query);
            t.srcs = vec!["a/gen".into(), "b/X.java".into()];
            t
        }];
        let mut deps = BTreeMap::new();
        move_rule_srcs(&mut targets, &mut deps);
        assert_eq!(targets[1].srcs, vec!["b/X.java"]);
        assert_eq!(deps["//b:lib"], vec!["//a:gen"]);
    }

    #[test]
    fn invalid_and_oversized_lines_are_counted() {
        let mut acc = QueryAcc::new(ROOT);
        acc.feed("not json\n\n");
        assert_eq!(acc.invalid, 1);
        assert!(acc.finish().targets.is_empty());
    }

    #[test]
    fn error_lines() {
        assert_eq!(
            classify_error("ERROR: Skipping '//.bazelbsp/...': no targets found beneath '.bazelbsp'", ""),
            Some(ErrLine::ExpectedSkip)
        );
        assert_eq!(
            classify_error("ERROR: Skipping '//sub/.bazelbsp/...': no targets found beneath 'sub/.bazelbsp'", "sub/"),
            Some(ErrLine::ExpectedSkip)
        );
        match classify_error("\x1b[31mERROR:\x1b[0m Skipping '//nope/...': no targets found beneath 'nope'", "") {
            Some(ErrLine::Pattern(s, m)) => {
                assert_eq!(s, "//nope/...");
                assert!(m.starts_with("Skipping"));
            }
            other => panic!("{other:?}"),
        }
        match classify_error("(12:01:02) ERROR: no such package 'x/y': BUILD file not found", "") {
            Some(ErrLine::Pattern(s, _)) => assert_eq!(s, "x/y"),
            other => panic!("{other:?}"),
        }
        assert_eq!(classify_error("ERROR: something", ""), Some(ErrLine::Other("something".into())));
        assert_eq!(classify_error("FATAL: crash", ""), Some(ErrLine::Other("crash".into())));
        assert_eq!(classify_error("INFO: fine", ""), None);
    }
}
