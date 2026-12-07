//! Labels, keys and the record ↔ summary mappings shared by base segments and the overlay.

use crate::TargetRecord;
use gd_bazel_cli::query_out::{AttrValue, QueryTarget, TargetKindQ};
use gd_index::{EdgeKind, IndexSource, Lang, TargetFlags, TargetSummary};

/// Attributes whose labels are dependency edges in the store (v2.1 `DEP_ATTRS` plus `data`, §5.4.2 `INDEX_ATTRS`).
pub(crate) const EDGE_ATTRS: [&str; 5] = ["deps", "runtime_deps", "exports", "embed", "data"];

/// `(repo, pkg, name)` of a label in any form `gd_index::display_label` accepts; `None` for labels without `//`.
pub(crate) fn split_label(label: &str) -> Option<(String, String, String)> {
    let d = gd_index::display_label(label);
    let (repo, rest) = if let Some(rest) = d.strip_prefix("//") {
        (String::new(), rest)
    } else {
        let r = d.trim_start_matches('@');
        let (repo, rest) = r.split_once("//")?;
        (repo.to_string(), rest)
    };
    let (pkg, name) = match rest.rsplit_once(':') {
        Some((p, n)) => (p, n),
        None => (rest, rest.rsplit('/').next().unwrap_or(rest)),
    };
    if name.is_empty() {
        return None;
    }
    Some((repo, pkg.to_string(), name.to_string()))
}

/// Display form of `(repo, pkg, name)`: `//pkg:name` or `@@repo//pkg:name`.
pub(crate) fn display(repo: &str, pkg: &str, name: &str) -> String {
    let mut s = String::with_capacity(repo.len() + pkg.len() + name.len() + 6);
    push_display(&mut s, repo, pkg, name);
    s
}

pub(crate) fn push_display(s: &mut String, repo: &str, pkg: &str, name: &str) {
    if !repo.is_empty() {
        s.push_str("@@");
        s.push_str(repo);
    }
    s.push_str("//");
    s.push_str(pkg);
    s.push(':');
    s.push_str(name);
}

/// Sort key of a label: `repo \0 pkg \0 name \0` (byte order = (repo, package, name) order, §5.6.3).
pub(crate) fn push_key(out: &mut Vec<u8>, repo: &str, pkg: &str, name: &str) {
    out.extend_from_slice(repo.as_bytes());
    out.push(0);
    out.extend_from_slice(pkg.as_bytes());
    out.push(0);
    out.extend_from_slice(name.as_bytes());
    out.push(0);
}

/// `(repo, pkg, name)` of a key written by [`push_key`].
pub(crate) fn parse_key(k: &[u8]) -> (&str, &str, &str) {
    fn s(b: Option<&[u8]>) -> &str {
        std::str::from_utf8(b.unwrap_or(&[])).unwrap_or("")
    }
    let mut it = k.split(|&b| b == 0);
    (s(it.next()), s(it.next()), s(it.next()))
}

/// Display label of a key.
pub(crate) fn key_display(k: &[u8]) -> String {
    let (r, p, n) = parse_key(k);
    display(r, p, n)
}

/// Directory of a package's files: `pkg/` (`""` for the root package).
fn pkg_dir(pkg: &str) -> String {
    if pkg.is_empty() { String::new() } else { format!("{pkg}/") }
}

/// Repository-relative path of a file label of repo `repo` (`//a/b:c/d.txt` → `a/b/c/d.txt`).
fn file_of(label: &str, repo: &str) -> Option<String> {
    let (r, pkg, name) = split_label(label)?;
    if r != repo {
        return None;
    }
    Some(format!("{}{name}", pkg_dir(&pkg)))
}

/// A label written in an attribute of `owner` (package `pkg`, repo `repo`), absolute and in display form.
fn resolve_attr(repo: &str, pkg: &str, l: &str) -> String {
    let l = l.trim();
    if l.contains("//") {
        return gd_index::display_label(l);
    }
    display(repo, pkg, l.strip_prefix(':').unwrap_or(l))
}

fn attr_strings(q: &QueryTarget, name: &str) -> Vec<String> {
    match q.attrs.get(name) {
        Some(AttrValue::Labels(v) | AttrValue::Strings(v)) => v.clone(),
        Some(AttrValue::Str(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn attr_string(q: &QueryTarget, name: &str) -> Option<String> {
    match q.attrs.get(name) {
        Some(AttrValue::Str(s)) if !s.is_empty() => Some(s.clone()),
        Some(AttrValue::Labels(v) | AttrValue::Strings(v)) => v.first().cloned(),
        _ => None,
    }
}

/// Line of a query `location` (`path:line:col`, absolute or `--relative_locations`).
pub(crate) fn location_line(loc: &str) -> u32 {
    let mut path = loc.trim();
    let mut nums: Vec<u32> = Vec::new();
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((p, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                nums.push(n.parse().unwrap_or(0));
                path = p;
            }
            _ => break,
        }
    }
    match nums.as_slice() {
        [_, line] | [line] => *line,
        _ => 0,
    }
}

/// The workspace-relative BUILD file of a query `location` (`path:line:col`): absolute locations are made relative
/// to `ws` (`/private` ≡ `/` on macOS), `--relative_locations` paths are kept; `None` outside the workspace.
pub fn build_file_of_location(loc: &str, ws: &str) -> Option<String> {
    let mut path = loc.trim();
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((p, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => path = p,
            _ => break,
        }
    }
    if path.is_empty() {
        return None;
    }
    if !path.starts_with('/') {
        return Some(gd_core::paths::normalize(path));
    }
    let path = gd_core::paths::normalize(path);
    let root = gd_core::paths::normalize(ws);
    if root.is_empty() {
        return None;
    }
    let alt = match root.strip_prefix("/private/") {
        Some(r) => format!("/{r}"),
        None => format!("/private{root}"),
    };
    for r in [&root, &alt] {
        if let Some(rel) = gd_core::paths::strip_root(r, &path)
            && !rel.is_empty()
        {
            return Some(rel.to_string());
        }
    }
    None
}

impl TargetRecord {
    /// The record of one streamed query target (`ws` = workspace root, used to make absolute `location`s relative;
    /// `--relative_locations` paths are kept). Only rules are records (`None` otherwise). Flags: `TEST`/`EXECUTABLE`
    /// from the rule class (v2.1 `guess_kind`), `MANUAL`/`NO_IDE` from `tags`, `TESTONLY`, `EXTERNAL`. `srcs` are the
    /// repository-relative paths of the `srcs` labels of the target's own repository; `deps` are the labels of
    /// `deps`, `runtime_deps`, `exports`, `embed` and `data`; `main` is the repository-relative path of the `main`
    /// file label.
    pub fn from_query(t: &QueryTarget, ws: &str) -> Option<Self> {
        let _ = ws;
        if t.kind != TargetKindQ::Rule {
            return None;
        }
        let (repo, pkg, name) = split_label(&t.label)?;
        let kind = t.rule_class.clone().unwrap_or_default();
        let tags = attr_strings(t, "tags");
        let (test, exec) = gd_index::guess_kind(&kind);
        let mut f = 0u16;
        if test {
            f |= TargetFlags::TEST;
        }
        if exec {
            f |= TargetFlags::EXECUTABLE;
        }
        if tags.iter().any(|g| g == "manual") {
            f |= TargetFlags::MANUAL;
        }
        if tags.iter().any(|g| g == "no-ide") {
            f |= TargetFlags::NO_IDE;
        }
        if matches!(t.attrs.get("testonly"), Some(AttrValue::Bool(true))) {
            f |= TargetFlags::TESTONLY;
        }
        if !repo.is_empty() {
            f |= TargetFlags::EXTERNAL;
        }
        let mut srcs: Vec<String> = Vec::new();
        for l in attr_strings(t, "srcs") {
            if let Some(p) = file_of(&resolve_attr(&repo, &pkg, &l), &repo)
                && !srcs.contains(&p)
            {
                srcs.push(p);
            }
        }
        let mut deps: Vec<(String, EdgeKind)> = Vec::new();
        for attr in EDGE_ATTRS {
            let k = EdgeKind::of_attr(attr);
            for l in attr_strings(t, attr) {
                let d = (resolve_attr(&repo, &pkg, &l), k);
                if !deps.contains(&d) {
                    deps.push(d);
                }
            }
        }
        let main = attr_string(t, "main").and_then(|m| file_of(&resolve_attr(&repo, &pkg, &m), &repo));
        let generator = match (attr_string(t, "generator_name"), attr_string(t, "generator_function")) {
            (Some(n), Some(fun)) => Some((n, fun)),
            _ => None,
        };
        Some(TargetRecord {
            name,
            kind,
            flags: TargetFlags(f),
            line: t.location.as_deref().map_or(0, location_line),
            tags,
            srcs,
            deps,
            main_class: attr_string(t, "main_class"),
            test_class: attr_string(t, "test_class"),
            main,
            importpath: attr_string(t, "importpath"),
            generator,
        })
    }
}

/// Languages of a record (v2.1: rule class, else the sources).
pub(crate) fn langs_of(kind: &str, srcs: &[String]) -> Vec<Lang> {
    let l = gd_index::langs_for_kind(kind);
    if !l.is_empty() {
        return l;
    }
    let mut out = Vec::new();
    for x in srcs.iter().filter_map(|f| gd_index::lang_of_file(f)) {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    out
}

/// v2.1 `main_file`: Python runnable main-repository targets: `main`, else `<pkg>/<name>.py`.
pub(crate) fn main_file(repo: &str, pkg: &str, t: &TargetRecord) -> Option<String> {
    let runnable = t.flags.has(TargetFlags::TEST) || t.flags.has(TargetFlags::EXECUTABLE);
    if !repo.is_empty() || !runnable || !langs_of(&t.kind, &t.srcs).contains(&Lang::Python) {
        return None;
    }
    Some(t.main.clone().unwrap_or_else(|| format!("{}{}.py", pkg_dir(pkg), t.name)))
}

/// The files a target owns (`file.owners`): its sources and its v2.1 main file, without duplicates.
pub(crate) fn owned_files(repo: &str, pkg: &str, t: &TargetRecord) -> Vec<String> {
    let mut v: Vec<String> = Vec::with_capacity(t.srcs.len() + 1);
    for s in &t.srcs {
        if !v.contains(s) {
            v.push(s.clone());
        }
    }
    if let Some(m) = main_file(repo, pkg, t)
        && !v.contains(&m)
    {
        v.push(m);
    }
    v
}

/// Deduplicated, display-form edges of a record (as stored in the CSR).
pub(crate) fn edges_of(t: &TargetRecord) -> Vec<(String, EdgeKind)> {
    let mut v: Vec<(String, EdgeKind)> = Vec::with_capacity(t.deps.len());
    for (l, k) in &t.deps {
        let d = (gd_index::display_label(l), *k);
        if !v.contains(&d) {
            v.push(d);
        }
    }
    v
}

/// The v2.1 summary of a record (`build_file` = the package's BUILD file, `""` = unknown).
pub(crate) fn summary_of(repo: &str, pkg: &str, build_file: &str, t: &TargetRecord) -> TargetSummary {
    let label = display(repo, pkg, &t.name);
    let build_file = (!build_file.is_empty()).then(|| build_file.to_string());
    TargetSummary {
        external: !repo.is_empty(),
        kind: t.kind.clone(),
        is_test: t.flags.has(TargetFlags::TEST),
        is_executable: t.flags.has(TargetFlags::EXECUTABLE),
        tags: t.tags.clone(),
        langs: langs_of(&t.kind, &t.srcs),
        srcs: t.srcs.clone(),
        main_class: t.main_class.clone(),
        test_class: t.test_class.clone(),
        main_file: main_file(repo, pkg, t),
        build_line: if build_file.is_some() && t.line > 0 { Some(t.line) } else { None },
        build_file,
        source: IndexSource::Query,
        label,
    }
}

/// The BUILD file of a package as stored (`kind` 1 = `BUILD`, 2 = `BUILD.bazel`, 0 = none, 3 = explicit).
pub(crate) fn build_kind(pkg: &str, build_file: &str) -> u8 {
    if build_file.is_empty() {
        0
    } else if build_file == format!("{}BUILD", pkg_dir(pkg)) {
        1
    } else if build_file == format!("{}BUILD.bazel", pkg_dir(pkg)) {
        2
    } else {
        3
    }
}

/// Inverse of [`build_kind`] for kinds 0–2.
pub(crate) fn build_file_of(pkg: &str, kind: u8) -> String {
    match kind {
        1 => format!("{}BUILD", pkg_dir(pkg)),
        2 => format!("{}BUILD.bazel", pkg_dir(pkg)),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gd_bazel_cli::query_out::parse_streamed_jsonproto_line;

    #[test]
    fn labels_and_keys() {
        assert_eq!(split_label("@@//a/b:c"), Some((String::new(), "a/b".into(), "c".into())));
        assert_eq!(split_label("//a/b"), Some((String::new(), "a/b".into(), "b".into())));
        assert_eq!(split_label("@@r+//:x"), Some(("r+".into(), String::new(), "x".into())));
        assert_eq!(split_label("x"), None);
        assert_eq!(display("r", "a", "b"), "@@r//a:b");
        let mut k = Vec::new();
        push_key(&mut k, "", "a/b", "c/d.txt");
        assert_eq!(parse_key(&k), ("", "a/b", "c/d.txt"));
        assert_eq!(key_display(&k), "//a/b:c/d.txt");
        let mut a = Vec::new();
        push_key(&mut a, "", "a", "z");
        let mut b = Vec::new();
        push_key(&mut b, "", "a/b", "a");
        assert!(a < b, "package `a` sorts before `a/b`, as in id order");
    }

    #[test]
    fn locations() {
        assert_eq!(location_line("a/BUILD.bazel:12:4"), 12);
        assert_eq!(build_file_of_location("a/BUILD.bazel:12:4", "/ws").as_deref(), Some("a/BUILD.bazel"));
        assert_eq!(build_file_of_location("/private/tmp/ws/a/BUILD:3:1", "/tmp/ws").as_deref(), Some("a/BUILD"));
        assert_eq!(build_file_of_location("/elsewhere/BUILD:3:1", "/tmp/ws"), None);
        assert_eq!(build_kind("a", "a/BUILD.bazel"), 2);
        assert_eq!(build_kind("", "BUILD"), 1);
        assert_eq!(build_kind("a", "x/BUILD"), 3);
        assert_eq!(build_file_of("", 2), "BUILD.bazel");
    }

    #[test]
    fn from_query_matches_target_index() {
        let line = r#"{"type":"RULE","rule":{"name":"@@//a/b:t","ruleClass":"py_test","location":"a/b/BUILD.bazel:7:4","attribute":[{"name":"deps","type":"LABEL_LIST","stringListValue":["@@//a/b:lib","@@ext+//p:e"]},{"name":"data","type":"LABEL_LIST","stringListValue":["@@//a/b:d.txt"]},{"name":"srcs","type":"LABEL_LIST","stringListValue":["@@//a/b:t.py","@@//a/b:sub/u.py"]},{"name":"tags","type":"STRING_LIST","stringListValue":["manual"]},{"name":"testonly","type":"BOOLEAN","booleanValue":true},{"name":"main","type":"LABEL","stringValue":"@@//a/b:t.py"}]}}"#;
        let q = parse_streamed_jsonproto_line(line).unwrap();
        let r = TargetRecord::from_query(&q, "/ws").unwrap();
        assert_eq!(r.name, "t");
        assert_eq!(r.line, 7);
        assert_eq!(r.srcs, vec!["a/b/t.py".to_string(), "a/b/sub/u.py".to_string()]);
        assert_eq!(r.main.as_deref(), Some("a/b/t.py"));
        assert!(r.flags.has(TargetFlags::TEST | TargetFlags::MANUAL | TargetFlags::TESTONLY));
        assert_eq!(
            r.deps,
            vec![
                ("//a/b:lib".to_string(), EdgeKind::Compile),
                ("@@ext+//p:e".to_string(), EdgeKind::Compile),
                ("//a/b:d.txt".to_string(), EdgeKind::Data),
            ]
        );
        // The v2.1 summary of the same query target (location absolute there).
        let mut q2 = q.clone();
        q2.location = Some("/ws/a/b/BUILD.bazel:7:4".into());
        let idx = gd_index::TargetIndex::from_query(&[q2], "/ws");
        let want = idx.get("//a/b:t").unwrap().clone();
        let got = summary_of("", "a/b", "a/b/BUILD.bazel", &r);
        assert_eq!(got, want);
        assert_eq!(owned_files("", "a/b", &r), vec!["a/b/t.py".to_string(), "a/b/sub/u.py".to_string()]);
        let file = parse_streamed_jsonproto_line(
            r#"{"type":"SOURCE_FILE","sourceFile":{"name":"@@//a:f.txt","location":"a/BUILD:1:1"}}"#,
        )
        .unwrap();
        assert_eq!(TargetRecord::from_query(&file, "/ws"), None);
    }
}
