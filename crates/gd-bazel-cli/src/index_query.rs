//! T1 index queries of the daemon (docs/DESIGN-v3-daemon.md §5.4.2; WP23): the shard query, the authoritative
//! package list, `INDEX_ATTRS`, shard expressions and the attribution of `--keep_going` errors to packages (S-14).
//!
//! Builders return plain [`Invocation`]s **without** lane options: the daemon's lanes add the `qob` startup options and
//! `--notrack_incremental_state --nokeep_state_after_build` through [`crate::startup::for_lane`], which refuses those
//! two options on the main output base (tested below, §5.3.6).

use crate::{Invocation, QueryOutput};

/// Attributes of a T1 record: the quick-sync set plus `generator_function` (macro grouping), `data` (edges) and
/// `outs`/`out` (declared outputs, so that labels of generated files resolve, S-22).
pub const INDEX_ATTRS: &str = "name,srcs,deps,runtime_deps,exports,tags,testonly,main_class,test_class,main,imports,\
importpath,embed,generator_name,generator_function,data,outs,out";

/// Packages per shard of a full T1 (chosen to give 50 k–100 k targets per shard, §5.4.2).
pub const MAX_SHARD_PACKAGES: usize = 3000;

/// Packages per lazy query (§5.4.2) and per delta batch (§5.5.3 uses ≤ 500).
pub const MAX_LAZY_PACKAGES: usize = 200;

/// Output format of the index query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexFormat {
    /// `--output=streamed_jsonproto` (one JSON target per line).
    #[default]
    Json,
    /// `--output=streamed_proto` (varint-delimited `Target`s, `query_proto::StreamedProtoReader`; WP29).
    Proto,
}

impl IndexFormat {
    /// The query output.
    pub fn output(self) -> QueryOutput {
        match self {
            IndexFormat::Json => QueryOutput::StreamedJsonProto,
            IndexFormat::Proto => QueryOutput::StreamedProto,
        }
    }
}

/// The T1 shard query: `query --query_file=<f> --keep_going --order_output=no --consistent_labels
/// --relative_locations --output=<fmt> --proto:output_rule_attrs=<INDEX_ATTRS> --proto:default_values=false
/// --noproto:rule_inputs_and_outputs`. Write [`index_expression`] to `query_file` first (returned in
/// [`Invocation::pattern_file`] when `expression` is given).
pub fn index_query(query_file: &str, expression: Option<&str>, format: IndexFormat) -> Invocation {
    let extra = [
        "--order_output=no".to_string(),
        "--consistent_labels".to_string(),
        "--relative_locations".to_string(),
        format!("--proto:output_rule_attrs={INDEX_ATTRS}"),
        "--proto:default_values=false".to_string(),
        "--noproto:rule_inputs_and_outputs".to_string(),
    ];
    let mut inv = crate::query(query_file, format.output(), true, false, &extra);
    // `query()` puts `--keep_going` after `--output`; keep the design's order of the remaining options.
    if let Some(e) = expression {
        inv.pattern_file = Some((query_file.to_string(), format!("{e}\n")));
    }
    inv
}

/// The authoritative package list (S-14): `query <pattern> --output=package --keep_going --order_output=no
/// --consistent_labels` (`pattern` = `//...`, `@@canonical//...` or `@apparent//...`). Its stdout is one package per
/// line ([`parse_package_list`]). `--consistent_labels` (Bazel ≥ 7.1; 7.5.0, 8.2.0 and 9.3.3 recorded in
/// `fixtures/recorded/bazel-*/ws-multilang/package_list-*.txt`) makes Bazel print every external package with its
/// canonical name (`@@rules_java+//java`); without it, packages of repositories the root module sees are printed with
/// their apparent name (`@rules_java//java`), even for a `@@rules_java+//...` pattern. Consumers still accept both
/// forms ([`external_packages`]).
pub fn package_list_query(pattern: &str) -> Invocation {
    Invocation {
        startup: Vec::new(),
        args: vec![
            "query".to_string(),
            "--output=package".to_string(),
            "--keep_going".to_string(),
            "--order_output=no".to_string(),
            "--consistent_labels".to_string(),
            "--".to_string(),
            pattern.to_string(),
        ],
        pattern_file: None,
    }
}

/// Packages of an `--output=package` stdout: trimmed, `@@//`/`//` prefixes removed for the main repository
/// (`@@repo//pkg` kept for others), sorted and deduplicated. Bazel prints the main repository's root package as an
/// **empty line**, so an empty line is the root package `""` (an empty stdout is no package at all).
pub fn parse_package_list(stdout: &str) -> Vec<String> {
    let mut v: Vec<String> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("Loading:") && !l.starts_with("INFO:"))
        .map(|l| {
            let l = l.strip_prefix("@@//").or_else(|| l.strip_prefix("@//")).unwrap_or(l);
            l.strip_prefix("//").unwrap_or(l).to_string()
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The packages of one external repository's package list (after [`parse_package_list`]; the query named one
/// repository, `@@canonical//...` or `@apparent//...`, so every non-main entry belongs to it, whatever form Bazel printed)
/// and the canonical name the list shows: the repository of the first `@@canonical//pkg` entry, `None` when the list
/// names the repository by its apparent name only (`@apparent//pkg`, Bazel without `--consistent_labels`). Entries of
/// the main repository (`pkg`, `@@//pkg`, `@//pkg`, which [`parse_package_list`] already reduced to `pkg`) are skipped.
pub fn external_packages(entries: &[String]) -> (Option<String>, Vec<String>) {
    let mut canonical: Option<String> = None;
    let mut pkgs: Vec<String> = Vec::new();
    for e in entries {
        let Some(rest) = e.strip_prefix('@') else { continue };
        let (is_canonical, rest) = match rest.strip_prefix('@') {
            Some(r) => (true, r),
            None => (false, rest),
        };
        let Some((repo, pkg)) = rest.split_once("//") else { continue };
        if repo.is_empty() {
            continue;
        }
        if is_canonical && canonical.is_none() {
            canonical = Some(repo.to_string());
        }
        pkgs.push(pkg.trim_end_matches('/').to_string());
    }
    pkgs.sort();
    pkgs.dedup();
    (canonical, pkgs)
}

/// A query word, quoted when it contains characters the query lexer does not accept unquoted.
fn word(w: &str) -> String {
    let plain = !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"/@.-_:$~[]*+=,".contains(&b));
    if plain { w.to_string() } else { format!("\"{}\"", w.replace('\\', "\\\\").replace('"', "\\\"")) }
}

/// `kind(rule, set(//a:all //b:all …))` over `packages` of `repo` (`""` = main; canonical name otherwise, written
/// `@@repo//pkg:all`). An empty package list yields `kind(rule, set())`.
pub fn index_expression(repo: &str, packages: &[String]) -> String {
    let mut s = String::with_capacity(packages.iter().map(|p| p.len() + 8).sum::<usize>() + 24);
    s.push_str("kind(rule, set(");
    for (i, p) in packages.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        let label = if repo.is_empty() { format!("//{p}:all") } else { format!("@@{repo}//{p}:all") };
        s.push_str(&word(&label));
    }
    s.push_str("))");
    s
}

/// The package an error line of a `--keep_going` query names, if any (S-14), workspace-relative (`@@repo//pkg` for
/// external packages). Recognised (Bazel 7.5–9.3 texts): `ERROR: <ws>/<pkg>/BUILD[.bazel]:<l>:<c>: …`,
/// `ERROR: package contains errors: <pkg>[: …]`, `no such package '<pkg>'`, `no such target '//<pkg>:<n>'`,
/// `error loading package '<pkg>'`, and `Skipping '//<pkg>:all'` / `'//<pkg>'`. `workspace` is the absolute root
/// (also matched with and without macOS' `/private`).
pub fn package_of_error(line: &str, workspace: &str) -> Option<String> {
    let l = line.trim();
    let rest = l.strip_prefix("ERROR: ").or_else(|| l.strip_prefix("WARNING: "))?;
    if let Some(p) = rest.strip_prefix("package contains errors: ") {
        let pkg = p.split(": ").next().unwrap_or(p).trim();
        return Some(norm_pkg(pkg));
    }
    for (marker, label) in [
        ("no such package '", false),
        ("error loading package '", false),
        ("no such target '", true),
        ("errors encountered while loading package '", false),
    ] {
        if let Some(i) = rest.find(marker) {
            let after = rest.get(i + marker.len()..)?;
            let name = after.split('\'').next()?;
            if name.is_empty() {
                return None;
            }
            let pkg = if label { name.rsplit_once(':').map_or(name, |(p, _)| p) } else { name };
            return Some(norm_pkg(pkg));
        }
    }
    // `<abs>/<pkg>/BUILD[.bazel]:l:c: …`
    let path = rest.split(": ").next()?;
    let path = path.split(':').next()?;
    let file = path.rsplit('/').next()?;
    if file != "BUILD" && file != "BUILD.bazel" {
        return None;
    }
    let dir = path.get(..path.len() - file.len())?.trim_end_matches('/');
    let ws = workspace.trim_end_matches('/');
    let alt = match ws.strip_prefix("/private") {
        Some(r) => r.to_string(),
        None => format!("/private{ws}"),
    };
    for root in [ws, alt.as_str()] {
        if dir == root {
            return Some(String::new());
        }
        if let Some(r) = dir.strip_prefix(root).and_then(|r| r.strip_prefix('/')) {
            return Some(r.to_string());
        }
    }
    if !dir.starts_with('/') && !dir.is_empty() {
        return Some(dir.to_string());
    }
    None
}

/// `//a/b` / `@//a/b` / `@@//a/b` / `a/b` → `a/b`; `@@repo//a` and `@repo//a` stay (as `@@repo//a`).
fn norm_pkg(p: &str) -> String {
    let p = p.trim();
    if let Some(r) = p.strip_prefix("@@//").or_else(|| p.strip_prefix("@//")).or_else(|| p.strip_prefix("//")) {
        return r.to_string();
    }
    if let Some(r) = p.strip_prefix("@@").or_else(|| p.strip_prefix('@')) {
        return format!("@@{r}");
    }
    p.to_string()
}

/// Splits `packages` (in the order given) into shards of at most `max` packages.
pub fn shard_packages(packages: &[String], max: usize) -> Vec<Vec<String>> {
    packages.chunks(max.max(1)).map(<[String]>::to_vec).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QUICK_SYNC_ATTRS;
    use crate::startup::{Lane, LaneError, LaneOptions, QOB_COMMAND_OPTIONS, QobStartup, check, for_lane};

    #[test]
    fn index_attrs_extend_quick_sync() {
        assert_eq!(INDEX_ATTRS, format!("{QUICK_SYNC_ATTRS},generator_function,data,outs,out"));
    }

    #[test]
    fn index_query_argv() {
        let inv = index_query("/st/shards/q-1.txt", Some("kind(rule, set(//a:all))"), IndexFormat::Json);
        assert_eq!(
            inv.argv(),
            vec![
                "query",
                "--query_file=/st/shards/q-1.txt",
                "--output=streamed_jsonproto",
                "--keep_going",
                "--order_output=no",
                "--consistent_labels",
                "--relative_locations",
                &format!("--proto:output_rule_attrs={INDEX_ATTRS}"),
                "--proto:default_values=false",
                "--noproto:rule_inputs_and_outputs",
            ]
        );
        assert_eq!(inv.pattern_file, Some(("/st/shards/q-1.txt".into(), "kind(rule, set(//a:all))\n".into())));
        let p = index_query("/q", None, IndexFormat::Proto);
        assert!(p.args.contains(&"--output=streamed_proto".to_string()));
        assert_eq!(p.pattern_file, None);
    }

    /// §5.3.6: the `qob` command options are never combined with the main output base.
    #[test]
    fn qob_options_never_with_the_main_output_base() {
        let inv = index_query("/q", None, IndexFormat::Json);
        // Through the lanes' composer: main gets none of them, qob gets both.
        let main = for_lane(inv.clone(), &LaneOptions { lane: Lane::Main, qob: None, noblock: true }).unwrap();
        assert!(!main.argv().iter().any(|a| QOB_COMMAND_OPTIONS.contains(&a.as_str())));
        assert!(main.startup.contains(&"--noblock_for_lock".to_string()));
        let qob = QobStartup::new("/st/qob", 2048);
        let q = for_lane(inv.clone(), &LaneOptions { lane: Lane::Qob, qob: Some(qob), noblock: false }).unwrap();
        for o in QOB_COMMAND_OPTIONS {
            assert!(q.args.contains(&o.to_string()), "{o}");
        }
        // A main-lane command carrying them fails, wherever they are.
        for o in QOB_COMMAND_OPTIONS {
            let mut bad = inv.clone();
            bad.args.push(o.to_string());
            assert!(matches!(check(Lane::Main, &bad), Err(LaneError::QobOptionOnMain(_))), "{o}");
            assert!(for_lane(bad, &LaneOptions { lane: Lane::Main, qob: None, noblock: false }).is_err());
        }
        // The package list composes the same way.
        let pl = for_lane(package_list_query("//..."), &LaneOptions { lane: Lane::Main, qob: None, noblock: true });
        assert!(pl.is_ok());
    }

    #[test]
    fn package_list() {
        let inv = package_list_query("//...");
        assert_eq!(
            inv.argv(),
            vec![
                "query",
                "--output=package",
                "--keep_going",
                "--order_output=no",
                "--consistent_labels",
                "--",
                "//..."
            ]
        );
        assert_eq!(
            parse_package_list("b\na/x\n//c\n@@//d\n@@ext+//e\na/x\nLoading: 3 packages\n"),
            vec!["@@ext+//e", "a/x", "b", "c", "d"]
        );
        assert!(parse_package_list("").is_empty());
        // The root package is an empty line (Bazel 7–9, `od -c` of ws-minimal: "\nlib\n…"), wherever it is printed.
        assert_eq!(parse_package_list("\nlib\ntests\n"), vec!["", "lib", "tests"]);
        assert_eq!(parse_package_list("lib\n\ntests\n"), vec!["", "lib", "tests"]);
        assert_eq!(parse_package_list("\n"), vec![""]);
        assert_eq!(parse_package_list("//\n@@//\n"), vec![""]);
        assert_eq!(parse_package_list("@@ext+//\n"), vec!["@@ext+//"]);
    }

    fn recorded(version: &str, file: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/recorded")
            .join(format!("bazel-{version}/ws-multilang/{file}"));
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    /// Post-release: in daemon mode every external repository was indexed with 0 packages. Bazel 7.5–9.3 print the
    /// packages of a repository the root module sees with its apparent name unless `--consistent_labels` is given,
    /// also for a `@@canonical//...` pattern; the indexer only accepted `@@canonical//pkg`. Recorded outputs of
    /// `@rules_java//...` with and without the option.
    #[test]
    fn external_package_lists_of_every_version() {
        for (version, canonical) in [("7.5.0", "rules_java~"), ("8.2.0", "rules_java+"), ("9.3.3", "rules_java+")] {
            let plain = parse_package_list(&recorded(version, "package_list-rules_java.txt"));
            assert!(plain.iter().all(|p| p.starts_with("@rules_java//")), "{version}: {plain:?}");
            let consistent = parse_package_list(&recorded(version, "package_list-rules_java-consistent.txt"));
            let prefix = format!("@@{canonical}//");
            assert!(consistent.iter().all(|p| p.starts_with(&prefix)), "{version}: {consistent:?}");
            let (shown, pkgs) = external_packages(&consistent);
            assert_eq!(shown.as_deref(), Some(canonical), "{version}");
            assert!(pkgs.len() > 10, "{version}: {pkgs:?}");
            assert!(pkgs.contains(&String::new()) && pkgs.contains(&"java".to_string()), "{version}: {pkgs:?}");
            // Without the option the packages are the same; the canonical name is not shown.
            let (none, same) = external_packages(&plain);
            assert_eq!(none, None, "{version}");
            assert_eq!(same, pkgs, "{version}");
            // The main repository's list with the option: `@@//pkg`, reduced to `pkg`; no external entries.
            let main = parse_package_list(&recorded(version, "package_list-main-consistent.txt"));
            assert!(!main.is_empty() && main.iter().all(|p| !p.starts_with('@')), "{version}: {main:?}");
            assert!(main.contains(&"cpp".to_string()), "{version}: {main:?}");
            assert_eq!(external_packages(&main), (None, Vec::new()));
        }
        assert_eq!(
            external_packages(&["@@x+//a/".into(), "@x//b".into(), "c".into(), "@@//d".into(), "@bad".into()]),
            (Some("x+".into()), vec!["a".to_string(), "b".to_string()])
        );
    }

    #[test]
    fn expressions() {
        assert_eq!(
            index_expression("", &["a".into(), "".into(), "b/c".into()]),
            "kind(rule, set(//a:all //:all //b/c:all))"
        );
        assert_eq!(index_expression("ext+", &["p".into()]), "kind(rule, set(@@ext+//p:all))");
        assert_eq!(index_expression("", &["we ird".into()]), "kind(rule, set(\"//we ird:all\"))");
        assert_eq!(index_expression("", &[]), "kind(rule, set())");
    }

    #[test]
    fn error_attribution() {
        let ws = "/Users/me/ws";
        let cases = [
            ("ERROR: /Users/me/ws/a/b/BUILD.bazel:3:10: name 'UNDEFINED_SOURCES' is not defined", Some("a/b")),
            ("ERROR: /private/Users/me/ws/a/BUILD:1:1: x", Some("a")),
            ("ERROR: /Users/me/ws/BUILD:1:1: x", Some("")),
            ("ERROR: package contains errors: a/b", Some("a/b")),
            ("ERROR: package contains errors: a/b: name 'X' is not defined", Some("a/b")),
            (
                "ERROR: Skipping '//q:all': no such package 'q': BUILD file not found in any of the following directories.",
                Some("q"),
            ),
            ("ERROR: no such package '@@ext+//p': x", Some("@@ext+//p")),
            ("ERROR: no such target '//a/b:c': target 'c' not declared in package 'a/b'", Some("a/b")),
            ("ERROR: error loading package 'x/y': cannot load '//tools:defs.bzl'", Some("x/y")),
            ("ERROR: /Users/me/ws/tools/defs.bzl:3:1: syntax error", None),
            ("ERROR: Evaluation of query \"kind(rule, set(//a:all))\" failed", None),
            ("INFO: Elapsed time: 1s", None),
            ("ERROR: /elsewhere/x/BUILD:1:1: x", None),
            ("", None),
        ];
        for (line, want) in cases {
            assert_eq!(package_of_error(line, ws).as_deref(), want, "{line}");
        }
    }

    #[test]
    fn shards() {
        let p: Vec<String> = (0..7).map(|i| format!("p{i}")).collect();
        let s = shard_packages(&p, 3);
        assert_eq!(s.len(), 3);
        assert_eq!(s[2], vec!["p6".to_string()]);
        assert_eq!(shard_packages(&p, 0).len(), 7);
    }
}
