//! Timing tests (`scripts/perf.sh gd-starlark-syntax`): each asserts 3× its budget and prints the measured value.
use crate::{FileKind, folding, highlight, outline, parse, query, selection_ranges};
use gd_core::LineIndex;
use std::time::{Duration, Instant};

/// A realistic BUILD file of at least `lines` lines.
pub(super) fn big_build(lines: usize) -> String {
    let mut s = String::from("load(\"@rules_cc//cc:defs.bzl\", \"cc_library\", \"cc_test\")\n\n");
    let mut i = 0usize;
    while s.lines().count() < lines {
        s.push_str(&format!(
            "cc_library(\n    name = \"lib{i}\",\n    srcs = glob([\"src{i}/**/*.cc\"], exclude = [\"src{i}/**/*_test.cc\"]),\n    hdrs = [\"lib{i}.h\"],\n    copts = [\"-Wall\"] + select({{\":opt\": [\"-O2\"], \"//conditions:default\": []}}),\n    deps = [\n        \":lib{}\",\n        \"//third_party:absl\",\n    ],\n    tags = [\"manual\"],  # comment {i}\n)\n\n",
            i.saturating_sub(1)
        ));
        i += 1;
    }
    s
}

/// Best of `runs` runs.
fn best(runs: usize, mut f: impl FnMut()) -> Duration {
    (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .min()
        .unwrap_or_default()
}

#[test]
#[ignore]
fn perf_parse_5000_line_build() {
    let text = big_build(5000);
    let d = best(5, || {
        let p = parse(&text);
        assert!(p.errors.is_empty());
    });
    println!("perf_parse_5000_line_build: {:.2} ms (budget 20 ms)", d.as_secs_f64() * 1e3);
    assert!(d < Duration::from_millis(60), "{d:?}");
}

#[test]
#[ignore]
fn perf_editor_paths_5000_line_build() {
    let text = big_build(5000);
    let li = LineIndex::new(&text);
    let p = parse(&text);
    type Case<'a> = (&'static str, Box<dyn Fn() + 'a>);
    let cases: [Case<'_>; 5] = [
        ("highlights", Box::new(|| drop(highlight::highlights(&text)))),
        ("outline", Box::new(|| drop(outline::outline(&p, FileKind::Build, &text)))),
        ("folds", Box::new(|| drop(folding::folds(&p, &text, &li)))),
        ("build_targets", Box::new(|| drop(query::build_targets(&p, &text)))),
        ("selection_ranges", Box::new(|| drop(selection_ranges(&p, &text, text.len() as u32 / 2)))),
    ];
    for (name, f) in cases {
        let d = best(5, &*f);
        println!("perf_editor_paths_5000_line_build/{name}: {:.2} ms (budget 10 ms)", d.as_secs_f64() * 1e3);
        assert!(d < Duration::from_millis(30), "{name}: {d:?}");
    }
}
