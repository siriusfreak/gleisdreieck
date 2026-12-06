//! Tests over the shipped data: exact round trip against the raw HG files, provenance, size and memory budgets.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use std::collections::BTreeMap;

use gd_builtins::data::{self, Merged, RawFunction, RawParam};
use gd_builtins::{AVAILABLE_VERSIONS, Env, EnvSet, Function, Origin, ParamKind, builtins};

/// A `Function` back in the raw schema (the env set as sorted upstream names).
fn to_raw(f: &Function) -> RawFunction {
    RawFunction {
        name: f.name.clone(),
        doc: f.doc_html.clone(),
        environment: f.env.iter().map(|e| e.as_str().to_string()).collect(),
        params: f
            .params
            .iter()
            .map(|p| RawParam {
                name: p.name.clone(),
                doc: p.doc_html.clone(),
                default_value: p.default.clone(),
                named: p.named,
                positional: p.positional,
                required: p.required,
                aliases: p.aliases.clone(),
            })
            .collect(),
        return_type: f.return_type.clone(),
    }
}

/// Raw function with its environment normalised to the order of `Env::ALL` (the only lossy part of the model).
fn normalise(mut f: RawFunction) -> RawFunction {
    for e in &f.environment {
        assert!(Env::parse(e).is_some(), "{}: unknown environment {e:?}", f.name);
    }
    let set = EnvSet::from_names(&f.environment);
    let mut names: Vec<String> = f.environment.clone();
    names.dedup();
    assert_eq!(names.len(), set.iter().count(), "{}: duplicate environments", f.name);
    f.environment = set.iter().map(|e| e.as_str().to_string()).collect();
    f
}

fn by_name(v: impl IntoIterator<Item = RawFunction>) -> BTreeMap<String, RawFunction> {
    let mut m = BTreeMap::new();
    for f in v {
        let name = f.name.clone();
        assert!(m.insert(name.clone(), f).is_none(), "duplicate {name}");
    }
    m
}

fn merged() -> Merged {
    Merged::parse(data::BUILTINS_JSON).unwrap()
}

#[test]
fn merged_file_is_consistent() {
    let m = merged();
    assert_eq!(m.format, data::MERGED_FORMAT);
    assert_eq!(m.versions, AVAILABLE_VERSIONS);
    assert_eq!(m.inputs.len(), 19);
    for (i, v) in AVAILABLE_VERSIONS.iter().enumerate() {
        assert_eq!(m.inputs[i].path, format!("builtins/builtins@{v}.json"));
    }
    assert_eq!(m.inputs[17].path, data::RULES_GO_FILE);
    assert_eq!(m.inputs[18].path, data::RULES_KOTLIN_FILE);
    for f in &m.functions {
        assert!(f.doc.is_none_or(|d| (d as usize) < m.docs.len()));
        assert!(f.params.iter().all(|&p| (p as usize) < m.params.len()));
        assert!(!f.versions.is_empty() && f.versions.windows(2).all(|w| w[0] < w[1]));
        assert!(f.versions.iter().all(|&v| (v as usize) < m.versions.len()));
    }
    for p in &m.params {
        assert!(p.doc.is_none_or(|d| (d as usize) < m.docs.len()));
    }
    // Deduplicated: no two entries are equal except for their version lists; one definition per name and version.
    let mut seen = std::collections::BTreeSet::new();
    for f in &m.functions {
        for v in &f.versions {
            assert!(seen.insert((f.name.clone(), *v)), "{} twice in version {v}", f.name);
        }
    }
    // Deterministic serialisation: re-rendering reproduces the committed bytes.
    assert_eq!(data::render_merged(&m), data::BUILTINS_JSON);
}

#[test]
fn every_version_round_trips_against_the_raw_files() {
    let Some(sig) = common::hg_signatures() else {
        eprintln!("skipped: no _ref/hirschgarten checkout (provenance test covers the recorded hashes)");
        return;
    };
    let m = merged();
    for (i, v) in AVAILABLE_VERSIONS.iter().enumerate() {
        let bytes = std::fs::read(sig.join(format!("builtins/builtins@{v}.json"))).unwrap();
        assert_eq!(common::sha256_hex(&bytes), m.inputs[i].sha256, "{v}: input hash");
        let raw = data::parse_raw(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let expected = by_name(raw.into_iter().map(normalise));
        let b = builtins(v);
        assert_eq!(b.version(), *v);
        let actual = by_name(
            b.iter().filter(|f| matches!(f.origin, Origin::Bazel | Origin::Synthetic)).map(|f| normalise(to_raw(f))),
        );
        assert_eq!(actual.len(), expected.len(), "{v}: function count");
        for (name, e) in &expected {
            let a = actual.get(name).unwrap_or_else(|| panic!("{v}: {name} missing"));
            assert_eq!(a, e, "{v}: {name} differs");
        }
        // Kinds derived from names.
        for f in b.iter() {
            for p in &f.params {
                let want = if p.name.starts_with("**") {
                    ParamKind::KwArgs
                } else if p.name.starts_with('*') {
                    ParamKind::VarArgs
                } else {
                    ParamKind::Normal
                };
                assert_eq!(p.kind, want, "{v}: {}.{}", f.name, p.name);
            }
        }
    }
}

#[test]
fn stardoc_round_trips_and_is_in_every_version() {
    let go = data::parse_raw(data::RULES_GO_JSON).unwrap();
    let kt = data::parse_raw(data::RULES_KOTLIN_JSON).unwrap();
    assert_eq!(go.len(), 7);
    assert_eq!(kt.len(), 15);
    for v in AVAILABLE_VERSIONS {
        let b = builtins(v);
        for (raw, origin) in [(&go, Origin::RulesGo), (&kt, Origin::RulesKotlin)] {
            for r in raw {
                let f = b
                    .iter()
                    .find(|f| f.name == r.name && f.origin == origin)
                    .unwrap_or_else(|| panic!("{v}: {} missing", r.name));
                assert_eq!(normalise(to_raw(f)), normalise(r.clone()));
                // No overlap with Bazel's own names (HG's last-provider-wins never matters).
                assert_eq!(b.iter().filter(|g| g.name == r.name).count(), 1, "{v}: {} overlaps", r.name);
            }
        }
        assert_eq!(
            b.len(),
            merged().raw_functions(AVAILABLE_VERSIONS.iter().position(|x| x == v).unwrap() as u32).len() + 22
        );
    }
    if let Some(sig) = common::hg_signatures() {
        for name in [data::RULES_GO_FILE, data::RULES_KOTLIN_FILE] {
            let upstream = std::fs::read(sig.join(name)).unwrap();
            let copy = std::fs::read(common::crate_dir().join("data/stardoc").join(name)).unwrap();
            assert!(upstream == copy, "{name}: stardoc copy is not verbatim");
        }
    }
}

#[test]
fn provenance_lists_the_recorded_input_hashes() {
    let text = std::fs::read_to_string(common::repo_root().join("third_party/hirschgarten/builtins/PROVENANCE.md"))
        .expect("PROVENANCE.md");
    let mut listed = Vec::new();
    for line in text.lines() {
        let cells: Vec<&str> = line.trim().trim_matches('|').split('|').map(|c| c.trim().trim_matches('`')).collect();
        if cells.len() == 3 && cells[2].len() == 64 && cells[2].bytes().all(|b| b.is_ascii_hexdigit()) {
            listed.push((cells[0].to_string(), cells[1].parse::<u64>().unwrap(), cells[2].to_string()));
        }
    }
    let m = merged();
    let recorded: Vec<_> = m.inputs.iter().map(|i| (i.path.clone(), i.bytes, i.sha256.clone())).collect();
    assert_eq!(listed, recorded, "PROVENANCE.md and builtins.json disagree; rerun xtask gen-builtins");
    assert!(text.contains(&format!("`{}`", m.source.commit)));
    // The stardoc copies are the recorded inputs.
    for (name, text) in [(data::RULES_GO_FILE, data::RULES_GO_JSON), (data::RULES_KOTLIN_FILE, data::RULES_KOTLIN_JSON)]
    {
        let input = m.inputs.iter().find(|i| i.path == name).unwrap();
        assert_eq!(common::sha256_hex(text.as_bytes()), input.sha256, "{name}");
        assert_eq!(text.len() as u64, input.bytes);
    }
}

#[test]
fn generated_data_is_below_6_mib() {
    let dir = common::crate_dir().join("data");
    let mut total = 0u64;
    for name in ["builtins.json", "stardoc/rules_go@v0.61.1.json", "stardoc/rules_kotlin@v2.4.0.json"] {
        total += std::fs::metadata(dir.join(name)).unwrap().len();
    }
    eprintln!("data size: {total} bytes");
    assert!(total < 6 * 1024 * 1024, "{total}");
}

/// Rough heap estimate of one version (string/vec payloads + struct sizes); budget 40 MB (DESIGN §2.4.4).
#[test]
fn one_version_fits_the_heap_budget() {
    fn s(x: &str) -> usize {
        x.len()
    }
    let b = builtins("9.3.0");
    let mut bytes = 0usize;
    for f in b.iter() {
        bytes += std::mem::size_of::<Function>() + s(&f.name) + f.doc_html.as_deref().map_or(0, s);
        bytes += f.return_type.as_deref().map_or(0, s);
        for p in &f.params {
            bytes += std::mem::size_of::<gd_builtins::Param>() + s(&p.name);
            bytes += p.doc_html.as_deref().map_or(0, s) + p.default.as_deref().map_or(0, s);
            bytes += p.aliases.iter().map(|a| s(a) + 24).sum::<usize>();
        }
    }
    eprintln!("9.3.0 estimated heap: {bytes} bytes");
    assert!(bytes < 40_000_000 / 4, "{bytes}");
}

#[test]
fn shipped_versions_have_the_expected_shape() {
    // Per-version counts by environment: a compact golden of the data.
    let mut out = String::from("version  total  BZL  BUILD  MODULE  REPO  VENDOR\n");
    for v in AVAILABLE_VERSIONS {
        let b = builtins(v);
        let n = |e| b.all(e).count();
        out.push_str(&format!(
            "{v:<8} {:>5} {:>4} {:>6} {:>7} {:>5} {:>7}\n",
            b.len(),
            n(Env::Bzl),
            n(Env::Build),
            n(Env::Module),
            n(Env::Repo),
            n(Env::Vendor)
        ));
        // Core expectations for every version.
        for (name, env) in [
            ("load", Env::Build),
            ("glob", Env::Build),
            ("genrule", Env::Build),
            ("len", Env::Module),
            ("module", Env::Module),
            ("bazel_dep", Env::Module),
            ("rule", Env::Bzl),
            ("repo", Env::Repo),
            ("kt_jvm_library", Env::Build),
            ("go_library", Env::Bzl),
        ] {
            assert!(b.get(name, env).is_some(), "{v}: {name} in {env:?}");
        }
        assert_eq!(b.get_any("load").map(|f| f.origin), Some(Origin::Synthetic));
        assert!(b.get("glob", Env::Bzl).is_none());
        assert!(b.get("cast", Env::Bzl).is_none(), "type-check functions are separate");
        assert!(b.is_known_global("True") && b.is_known_global("native") && b.is_known_global("select"));
    }
    gd_core::golden::assert_golden("tests/goldens/versions.txt", &out);
}

#[test]
fn all_docs_convert_without_leaking_html() {
    let m = merged();
    let mut docs: Vec<&str> = m.docs.iter().map(String::as_str).collect();
    let stardoc: Vec<RawFunction> = data::parse_raw(data::RULES_GO_JSON)
        .unwrap()
        .into_iter()
        .chain(data::parse_raw(data::RULES_KOTLIN_JSON).unwrap())
        .collect();
    for f in &stardoc {
        docs.extend(f.doc.as_deref());
        docs.extend(f.params.iter().filter_map(|p| p.doc.as_deref()));
    }
    let mut max = 0;
    for d in docs {
        let md = gd_builtins::docs::html_to_markdown(d);
        max = max.max(md.len());
        for tag in [
            "<p>", "</p>", "<code>", "</code>", "<li>", "<ul>", "<pre>", "<pre ", "</pre>", "<a href", "</a>", "<h4",
            "<td",
        ] {
            assert!(!md.contains(tag), "{tag} leaked:\n{d}\n---\n{md}");
        }
        assert!(md.len() <= 2 * d.len() + 64, "unbounded output for {d}");
        assert_eq!(md.trim(), md, "untrimmed output for {d:?}");
    }
    assert!(max < 64 * 1024, "hover markdown limit");
}

#[test]
fn rendering_is_total_on_mutated_real_docs() {
    let b = builtins("9.3.0");
    for (seed, name) in [(1u64, "genrule"), (2, "int"), (3, "cc_binary"), (4, "glob")] {
        let f = b.get_any(name).unwrap();
        let html = f.doc_html.clone().unwrap_or_default();
        for m in gd_core::testutil::mutate(&html, seed, 150) {
            let md = gd_builtins::docs::html_to_markdown(&m);
            assert!(md.len() <= 4 * m.len() + 64);
            let mut g = f.clone();
            g.doc_html = Some(m);
            let _ = gd_builtins::docs::function_hover(&g);
            let _ = gd_builtins::complete::function_candidate(&g);
            let _ = gd_builtins::complete::signature(&g, gd_builtins::complete::ActiveArg::Positional(3));
        }
    }
}

#[test]
fn signature_param_ranges_cover_every_parameter() {
    // Every parameter label is found, in order, at its own position (DESIGN §4.7.3 signature help).
    let mut ambiguous = 0;
    for v in AVAILABLE_VERSIONS {
        for f in builtins(v).iter() {
            let info = gd_builtins::complete::signature(f, gd_builtins::complete::ActiveArg::None);
            let ranges = gd_builtins::complete::param_ranges(&info);
            assert_eq!(ranges.len(), f.params.len());
            let mut prev_end = f.name.len();
            for ((label, _), r) in info.params.iter().zip(&ranges) {
                let (a, b) = r.unwrap_or_else(|| panic!("{v}: {}: {label} not found", f.name));
                assert!(a > prev_end, "{v}: {}: {label} out of order", f.name);
                assert_eq!(info.label.get(a..b), Some(label.as_str()));
                if info.label.find(label.as_str()) != Some(a) {
                    ambiguous += 1;
                }
                prev_end = b;
            }
        }
    }
    // The reason the ranges exist: text labels would be resolved to the wrong (first) occurrence.
    assert!(ambiguous > 0);
}
