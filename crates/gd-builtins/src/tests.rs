//! Unit tests (data-independent parts; tests over the shipped data live in `tests/`).

use super::complete::{
    ActiveArg, active_param, argument_candidates, function_candidate, function_candidates, signature,
};
use super::docs::{function_hover, html_to_markdown, param_hover, summary};
use super::*;
use gd_core::{BazelVersion, CompletionKind};

fn param(name: &str, default: Option<&str>, named: bool, positional: bool, required: bool) -> Param {
    Param::from_raw(data::RawParam {
        name: name.to_string(),
        doc: Some(format!("Doc of <code>{name}</code>.")),
        default_value: default.map(str::to_string),
        named,
        positional,
        required,
        aliases: Vec::new(),
    })
}

fn func(name: &str, env: &[Env], params: Vec<Param>, ret: Option<&str>) -> Function {
    Function {
        name: name.to_string(),
        doc_html: Some(format!("<p>The <b>{name}</b> function.</p><p>More.</p>")),
        env: env.iter().copied().collect(),
        params,
        return_type: ret.map(str::to_string),
        origin: Origin::Bazel,
    }
}

fn sample() -> Builtins {
    let lib = func(
        "cc_library",
        &[Env::Build],
        vec![
            param("name", None, true, false, true),
            param("srcs", Some("[]"), true, false, false),
            param("copts", Some("[]"), true, false, false),
            param("linkstatic", Some("False"), true, false, false),
            param("includes", Some("''"), true, false, false),
            param("defines", Some("{}"), true, false, false),
            param("strip", Some("\"\""), true, false, false),
        ],
        None,
    );
    let mut meta = param("package_metadata", Some("None"), true, false, false);
    meta.aliases = vec!["applicable_licenses".to_string()];
    let pkg = func("package", &[Env::Build], vec![meta], None);
    let glob = func(
        "glob",
        &[Env::Build],
        vec![param("include", Some("[]"), true, true, false), param("exclude", Some("[]"), true, true, false)],
        Some("sequence"),
    );
    let len = func("len", &Env::ALL, vec![param("x", None, false, true, true)], Some("int"));
    let print = func(
        "print",
        &Env::ALL,
        vec![param("sep", Some("\" \""), true, false, false), param("*args", None, false, true, false)],
        None,
    );
    let module = func("module", &[Env::Module], vec![param("name", Some("''"), true, false, false)], None);
    let rule = func("rule", &[Env::Bzl], vec![param("implementation", None, true, true, true)], Some("callable"));
    let kw = func(
        "struct",
        &[Env::Bzl],
        vec![param("x", None, false, true, true), param("**kwargs", None, false, false, false)],
        Some("struct"),
    );
    let mut go = func("go_library", &[Env::Build, Env::Bzl], vec![param("name", None, true, false, true)], None);
    go.origin = Origin::RulesGo;
    // Second definition of `len`, only for Bzl (exercises "first env match wins").
    let mut len2 = func("len", &[Env::Bzl], vec![], Some("int"));
    len2.origin = Origin::Synthetic;
    Builtins::from_functions("test", [lib, pkg, glob, len, print, module, rule, kw, go, len2])
}

#[test]
fn env_for_file_names() {
    let cases = [
        ("BUILD", Env::Build),
        ("BUILD.bazel", Env::Build),
        ("BUILD.tools", Env::Bzl),
        ("MODULE.bazel", Env::Module),
        ("deps.MODULE.bazel", Env::Module),
        (".MODULE.bazel", Env::Bzl),
        ("WORKSPACE", Env::Module),
        ("WORKSPACE.bazel", Env::Module),
        ("WORKSPACE.bzlmod", Env::Bzl),
        ("REPO.bazel", Env::Repo),
        ("VENDOR.bazel", Env::Vendor),
        ("defs.bzl", Env::Bzl),
        ("x.star", Env::Bzl),
        ("build", Env::Bzl),
        ("", Env::Bzl),
    ];
    for (name, env) in cases {
        assert_eq!(env_for_file_name(name), env, "{name}");
    }
}

#[test]
fn env_set_ops() {
    let s = EnvSet::from_names(&["BUILD", "BZL", "bogus"]);
    assert!(s.contains(Env::Build) && s.contains(Env::Bzl));
    assert!(!s.contains(Env::Module) && !s.contains(Env::Repo) && !s.contains(Env::Vendor));
    assert_eq!(s.iter().collect::<Vec<_>>(), [Env::Bzl, Env::Build]);
    assert!(EnvSet::EMPTY.is_empty());
    assert_eq!(Env::ALL.into_iter().collect::<EnvSet>(), EnvSet::ALL);
    let mut m = EnvSet::default();
    m.insert(Env::Vendor);
    assert_eq!(m, EnvSet::EMPTY.with(Env::Vendor));
    for e in Env::ALL {
        assert_eq!(Env::parse(e.as_str()), Some(e));
    }
    assert_eq!(Env::parse("build"), None);
}

#[test]
fn version_selection_table() {
    let v = |s: &str| BazelVersion::parse(s);
    let cases: &[(Option<&str>, &str)] = &[
        (Some("7.4.0"), "7.5.0"),
        (Some("7.4"), "7.5.0"),
        (Some("6.1.0"), "7.5.0"),
        (Some("7.5.0"), "7.5.0"),
        (Some("7.6.1"), "7.6.0"),
        (Some("8.3.2"), "8.3.0"),
        (Some("8.4.1"), "8.4.1"),
        (Some("8.4.2"), "8.4.1"),
        (Some("9.0.0rc2"), "9.0.0"),
        (Some("release 9.0.1"), "9.0.1"),
        (Some("10.0.0"), "10.0.0"),
        (Some("11.0"), "10.0.0"),
        (None, "10.0.0"),
    ];
    for (input, want) in cases {
        let parsed = input.and_then(v);
        assert!(input.is_none() || parsed.is_some(), "{input:?} must parse");
        assert_eq!(select_version(parsed.as_ref()), *want, "{input:?}");
    }
    let sorted: Vec<_> = AVAILABLE_VERSIONS.iter().map(|v| triple(v)).collect();
    assert!(sorted.windows(2).all(|w| w[0] < w[1]), "AVAILABLE_VERSIONS ascending");
    assert_eq!(AVAILABLE_VERSIONS.len(), 17);
}

#[test]
fn lookup_and_env_filtering() {
    let b = sample();
    assert_eq!(b.version(), "test");
    assert_eq!(b.get("cc_library", Env::Build).map(|f| f.name.as_str()), Some("cc_library"));
    assert!(b.get("cc_library", Env::Bzl).is_none());
    assert!(b.get("cc_library", Env::Module).is_none());
    assert_eq!(b.get_any("cc_library").map(|f| f.name.as_str()), Some("cc_library"));
    assert!(b.get_any("nope").is_none());
    // First env match wins.
    assert_eq!(b.get("len", Env::Bzl).map(|f| f.origin), Some(Origin::Bazel));
    let bzl: Vec<_> = b.all(Env::Bzl).map(|f| f.name.as_str()).collect();
    assert_eq!(bzl, ["go_library", "len", "print", "rule", "struct"]);
    let module: Vec<_> = b.all(Env::Module).map(|f| f.name.as_str()).collect();
    assert_eq!(module, ["len", "module", "print"]);
    assert_eq!(b.len(), 10);
    assert_eq!(b.iter().count(), 10);
    assert!(!b.is_empty() && Builtins::default().is_empty());
    assert!(b.is_known_global("cc_library") && b.is_known_global("True") && b.is_known_global("native"));
    assert!(!b.is_known_global("my_macro"));
}

#[test]
fn function_shape() {
    let b = sample();
    let lib = b.get_any("cc_library").unwrap();
    assert!(lib.is_statement_like());
    assert_eq!(
        lib.signature_line(),
        "cc_library(name, srcs=[], copts=[], linkstatic=False, includes='', defines={}, strip=\"\")"
    );
    assert!(!b.get_any("glob").unwrap().is_statement_like());
    let mut none = b.get_any("glob").unwrap().clone();
    none.return_type = Some("NoneType".to_string());
    assert!(none.is_statement_like());
    let print = b.get_any("print").unwrap();
    assert_eq!(print.signature_line(), "print(sep=\" \", *args)");
    assert_eq!(print.params[1].kind, ParamKind::VarArgs);
    assert_eq!(print.params[1].bare_name(), "args");
    let st = b.get_any("struct").unwrap();
    assert_eq!(st.params[1].kind, ParamKind::KwArgs);
    assert_eq!(st.params[1].bare_name(), "kwargs");
    let pkg = b.get_any("package").unwrap();
    assert_eq!(pkg.param("applicable_licenses").map(|p| p.name.as_str()), Some("package_metadata"));
    assert_eq!(pkg.param("package_metadata").map(|p| p.name.as_str()), Some("package_metadata"));
    assert!(pkg.param("x").is_none());
}

#[test]
fn function_completion_statement_vs_expression() {
    let b = sample();
    let stmt: Vec<_> = function_candidates(&b, Env::Build, true).into_iter().map(|c| c.label).collect();
    assert_eq!(stmt, ["cc_library", "glob", "go_library", "len", "package", "print"]);
    let expr: Vec<_> = function_candidates(&b, Env::Build, false).into_iter().map(|c| c.label).collect();
    assert_eq!(expr, ["glob", "len"]);
    let c = function_candidates(&b, Env::Build, true);
    let glob = c.iter().find(|c| c.label == "glob").unwrap();
    assert_eq!(glob.insert, "glob([\"$0\"])");
    assert!(glob.snippet);
    assert_eq!(glob.kind, CompletionKind::Function);
    assert_eq!(glob.detail.as_deref(), Some("-> sequence"));
    let lib = c.iter().find(|c| c.label == "cc_library").unwrap();
    assert_eq!(lib.insert, "cc_library($0)");
    assert_eq!(lib.detail, None);
    assert!(lib.doc_markdown.as_deref().unwrap().starts_with("```starlark\ncc_library(name, srcs=[]"));
    assert!(lib.doc_markdown.as_deref().unwrap().ends_with("```\n\nThe **cc_library** function."));
    let go = c.iter().find(|c| c.label == "go_library").unwrap();
    assert_eq!(go.detail.as_deref(), Some("rules_go"));
    for name in ["exports_files", "licenses"] {
        let f = func(name, &[Env::Build], vec![], None);
        assert_eq!(function_candidate(&f).insert, format!("{name}([\"$0\"])"));
    }
}

#[test]
fn argument_completion() {
    let b = sample();
    let lib = b.get_any("cc_library").unwrap();
    let all = argument_candidates(lib, &[]);
    let inserts: Vec<_> = all.iter().map(|c| (c.label.as_str(), c.insert.as_str())).collect();
    assert_eq!(
        inserts,
        [
            ("name", "name = $0,"),
            ("srcs", "srcs = [$0],"),
            ("copts", "copts = [$0],"),
            ("linkstatic", "linkstatic = $0,"),
            ("includes", "includes = '$0',"),
            ("defines", "defines = {$0},"),
            ("strip", "strip = \"$0\","),
        ]
    );
    assert!(all.iter().all(|c| c.snippet && c.kind == CompletionKind::Property));
    assert_eq!(all[0].detail.as_deref(), Some("required"));
    assert_eq!(all[1].detail.as_deref(), Some("= []"));
    assert_eq!(all[1].doc_markdown.as_deref(), Some("Doc of `srcs`."));
    let sorts: Vec<_> = all.iter().map(|c| c.sort.clone().unwrap()).collect();
    let mut sorted = sorts.clone();
    sorted.sort();
    assert_eq!(sorts, sorted, "declaration order");
    assert!(sorts.iter().all(|s| s.starts_with(complete::ARGUMENT_SORT_PREFIX)));
    let rest: Vec<_> = argument_candidates(lib, &["name", "srcs"]).into_iter().map(|c| c.label).collect();
    assert_eq!(rest, ["copts", "linkstatic", "includes", "defines", "strip"]);
    // Alias counts as passed.
    let pkg = b.get_any("package").unwrap();
    assert!(argument_candidates(pkg, &["applicable_licenses"]).is_empty());
    // Positional-only param: bare name, no snippet; *args / **kwargs skipped.
    let len = b.get_any("len").unwrap();
    let c = argument_candidates(len, &[]);
    assert_eq!((c[0].insert.as_str(), c[0].snippet), ("x", false));
    let print = b.get_any("print").unwrap();
    assert_eq!(argument_candidates(print, &[]).len(), 1);
    let st = b.get_any("struct").unwrap();
    assert_eq!(argument_candidates(st, &[]).iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["x"]);
}

#[test]
fn signature_help() {
    let b = sample();
    let lib = b.get_any("cc_library").unwrap();
    let s = signature(lib, ActiveArg::Named("srcs".to_string()));
    assert_eq!(s.label, lib.signature_line());
    assert_eq!(s.active_param, Some(1));
    assert_eq!(s.params.len(), 7);
    assert_eq!(s.params[1], ("srcs=[]".to_string(), Some("Doc of `srcs`.".to_string())));
    for (label, _) in &s.params {
        assert!(s.label.contains(label.as_str()));
    }
    assert_eq!(s.doc_markdown.as_deref(), Some("The **cc_library** function."));
    assert_eq!(signature(lib, ActiveArg::None).active_param, None);
    assert_eq!(signature(lib, ActiveArg::Positional(0)).active_param, None, "rules take no positional args");
    assert_eq!(signature(lib, ActiveArg::Named("bogus".to_string())).active_param, None);
    let print = b.get_any("print").unwrap();
    assert_eq!(active_param(print, &ActiveArg::Positional(0)), Some(1), "*args");
    assert_eq!(active_param(print, &ActiveArg::Positional(7)), Some(1));
    assert_eq!(active_param(print, &ActiveArg::Named("sep".to_string())), Some(0));
    assert_eq!(active_param(print, &ActiveArg::Named("args".to_string())), None);
    let st = b.get_any("struct").unwrap();
    assert_eq!(active_param(st, &ActiveArg::Positional(0)), Some(0));
    assert_eq!(active_param(st, &ActiveArg::Positional(1)), None);
    assert_eq!(active_param(st, &ActiveArg::Named("anything".to_string())), Some(1), "**kwargs");
    let pkg = b.get_any("package").unwrap();
    assert_eq!(active_param(pkg, &ActiveArg::Named("applicable_licenses".to_string())), Some(0));
    let glob = b.get_any("glob").unwrap();
    assert_eq!(active_param(glob, &ActiveArg::Positional(1)), Some(1));
}

#[test]
fn hovers() {
    let b = sample();
    let lib = b.get_any("cc_library").unwrap();
    let h = function_hover(lib);
    assert!(h.starts_with("```starlark\ncc_library(\n    name,\n    srcs=[],\n"), "{h}");
    assert!(h.ends_with("```\n\nThe **cc_library** function.\n\nMore."), "{h}");
    let len = b.get_any("len").unwrap();
    assert_eq!(function_hover(len), "```starlark\nlen(x)\n```\n\nThe **len** function.\n\nMore.");
    let mut bare = len.clone();
    bare.doc_html = None;
    assert_eq!(function_hover(&bare), "```starlark\nlen(x)\n```");
    let pkg = b.get_any("package").unwrap();
    assert_eq!(
        param_hover(pkg, &pkg.params[0]),
        "```starlark\npackage_metadata=None\n```\n\nParameter of `package`. Alias: `applicable_licenses`.\n\n\
         Doc of `package_metadata`."
    );
    assert_eq!(
        param_hover(len, &len.params[0]),
        "```starlark\nx\n```\n\nParameter of `len` (required).\n\nDoc of `x`."
    );
}

#[test]
fn markdown_inline() {
    let cases: &[(&str, &str)] = &[
        ("plain text", "plain text"),
        ("  lots   of\n\n white\tspace  ", "lots of white space"),
        ("<code>x</code> and <tt>y</tt>", "`x` and `y`"),
        ("<code><var>name</var>.stripped</code>", "`name.stripped`"),
        ("<code>&lt;<var>name</var>&gt;_deploy.jar</code>", "`<name>_deploy.jar`"),
        ("<code>a`b</code>", "``a`b``"),
        ("<code>`x`</code>", "`` `x` ``"),
        ("<code>  </code>z", "z"),
        ("<em>e</em> <i>i</i> <var>v</var>", "*e* *i* *v*"),
        ("<b>b</b> <strong>s</strong>", "**b** **s**"),
        ("2<sup>20</sup> bytes", "2^20 bytes"),
        (
            "a &lt; b &amp;&amp; c &gt; d &quot;q&quot; &#47; &#x41; &ndash; &mdash;",
            "a \\< b && c > d \"q\" / A \u{2013} \u{2014}",
        ),
        ("&bogus; & &#xZZ; &;", "&bogus; & &#xZZ; &;"),
        ("a * b [c] `d` \\e", "a \\* b \\[c\\] \\`d\\` \\\\e"),
        ("lib<name>.so and <test> x", "lib\\<name>.so and \\<test> x"),
        ("a < b", "a \\< b"),
        // `_` only escaped at word boundaries (else `__init__.py` renders as bold "init").
        ("foo_bar __init__.py _x_ a_", "foo_bar \\_\\_init\\_\\_.py \\_x\\_ a\\_"),
        ("unterminated <code", "unterminated \\<code"),
        ("x<!-- comment -->y", "xy"),
        ("x<!-- unterminated", "x"),
        ("line<br>break<br/>again", "line  \nbreak  \nagain"),
        ("<a href=\"/concepts/labels\">labels</a>", "[labels](https://bazel.build/concepts/labels)"),
        ("<a href='https://x.y/z'>z</a>", "[z](https://x.y/z)"),
        ("<a href=https://x.y/z>z</a>", "[z](https://x.y/z)"),
        ("<a href=\"#common.tags\">tags</a>", "tags"),
        ("<a href=\"relative.html\">rel</a>", "rel"),
        ("<a name=\"anchor\"></a>Text", "Text"),
        ("<A HREF=\"/x\"><code>c</code></A>", "[`c`](https://bazel.build/x)"),
        ("<span class=\"x\">s</span>", "s"),
        ("# not a heading", "\\# not a heading"),
        ("- not a list", "\\- not a list"),
        ("1. not a list", "1\\. not a list"),
        ("", ""),
    ];
    for (html, md) in cases {
        assert_eq!(html_to_markdown(html), *md, "{html:?}");
    }
}

#[test]
fn markdown_blocks() {
    let html = "<p>First para.</p>\n<p>Second\n para.</p><h4 id=\"x\">Heading</h4>\n<ul>\n<li>one</li>\n<li>two \
                <code>c</code></li>\n</ul><ol><li>a</li><li>b<ul><li>nested</li></ul></li></ol><hr/>End";
    assert_eq!(
        html_to_markdown(html),
        "First para.\n\nSecond para.\n\n#### Heading\n\n- one\n- two `c`\n\n1. a\n2. b\n   - nested\n\n---\n\nEnd"
    );
    let pre = "<p>Example:</p>\n<pre class=\"code\">\n    cc_library(\n        name = \"x\",  &lt;-- here\n    )\n</pre>after";
    assert_eq!(html_to_markdown(pre), "Example:\n\n```\ncc_library(\n    name = \"x\",  <-- here\n)\n```\n\nafter");
    let pre_bt = "<pre>a ``` b<br>c</pre>";
    assert_eq!(html_to_markdown(pre_bt), "````\na ``` b\nc\n````");
    let in_list = "<ul><li>item<pre>code</pre></li></ul>";
    assert_eq!(html_to_markdown(in_list), "- item\n\n  ```\n  code\n  ```");
    let table = "<table>\n<thead><tr><th>Name</th><th>Desc</th></tr></thead>\n<tbody><tr><td><code>a</code></td>\
                 <td>x | y<br>z</td></tr><tr><td>only</td></tr></tbody></table>";
    assert_eq!(html_to_markdown(table), "| Name | Desc |\n| --- | --- |\n| `a` | x \\| y z |\n| only |  |");
    let dl = "<dl><dt>term</dt><dd>definition</dd></dl>";
    assert_eq!(html_to_markdown(dl), "term\n\ndefinition");
    // Unclosed structures are flushed at the end.
    assert_eq!(html_to_markdown("<pre>open"), "```\nopen\n```");
    assert_eq!(html_to_markdown("<table><tr><td>c"), "c");
    assert_eq!(html_to_markdown("<code>open"), "`open`");
    assert_eq!(html_to_markdown("</code></ul></a></td>x"), "x");
}

#[test]
fn markdown_summary() {
    assert_eq!(summary("<p>One.</p><p>Two.</p>"), "One.");
    assert_eq!(summary("Only"), "Only");
    assert_eq!(summary(""), "");
}

#[test]
fn markdown_is_total_on_mutations() {
    let seed = "<p>A <code>x</code> &amp; <a href=\"/y\">y</a></p><ul><li>i<pre>p &lt;</pre></li></ul>\
                <table><tr><td>c</td></tr></table><h4>h</h4>&#x1F600; é";
    for (i, m) in gd_core::testutil::mutate(seed, 7, 400).into_iter().enumerate() {
        let out = html_to_markdown(&m);
        assert!(out.len() <= 4 * m.len() + 64, "mutation {i}: output too long for {m:?}");
    }
}

#[test]
fn type_check_functions_are_separate() {
    let tc = type_check_functions();
    let names: Vec<_> = tc.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["cast", "isinstance"]);
    assert!(tc.iter().all(|f| f.origin == Origin::Synthetic && f.env == EnvSet::EMPTY.with(Env::Bzl)));
    assert_eq!(tc[0].signature_line(), "cast(type, value)");
    assert_eq!(tc[1].signature_line(), "isinstance(value, type)");
    assert_eq!(function_candidate(&tc[1]).detail.as_deref(), Some("-> bool"));
    assert!(!tc[0].is_statement_like());
}

#[test]
fn synthetic_load_shape() {
    let l = synthetic_load();
    assert_eq!(l.signature_line(), "load(label, *symbols, **aliases)");
    assert!(l.env.contains(Env::Build) && l.env.contains(Env::Bzl) && !l.env.contains(Env::Module));
    assert_eq!(
        l.params.iter().map(|p| p.kind).collect::<Vec<_>>(),
        [ParamKind::Normal, ParamKind::VarArgs, ParamKind::KwArgs]
    );
}

#[test]
fn merge_and_unmerge_round_trip() {
    let raw = |name: &str, doc: &str, ret: Option<&str>| data::RawFunction {
        name: name.to_string(),
        doc: Some(doc.to_string()),
        environment: vec!["BUILD".to_string()],
        params: vec![data::RawParam {
            name: "p".to_string(),
            doc: Some("shared".to_string()),
            default_value: Some("[]".to_string()),
            named: true,
            positional: false,
            required: false,
            aliases: vec![],
        }],
        return_type: ret.map(str::to_string),
    };
    let v1 = vec![raw("b", "B", None), raw("a", "A", Some("int"))];
    let v2 = vec![raw("a", "A", Some("int")), raw("b", "B2", None), raw("c", "shared", None)];
    let m = data::merge(data::MergedSource::default(), &["1.0.0", "2.0.0"], &[v1.clone(), v2.clone()], vec![]);
    assert_eq!(
        m.functions.iter().map(|f| (f.name.as_str(), f.versions.clone())).collect::<Vec<_>>(),
        [("a", vec![0, 1]), ("b", vec![0]), ("b", vec![1]), ("c", vec![1])]
    );
    assert_eq!(m.params.len(), 1, "param pooled");
    assert_eq!(m.docs, ["A", "shared", "B", "B2"], "docs pooled in first-use order");
    let sorted = |mut v: Vec<data::RawFunction>| {
        v.sort();
        v
    };
    assert_eq!(sorted(m.raw_functions(0)), sorted(v1));
    assert_eq!(sorted(m.raw_functions(1)), sorted(v2));
    assert!(m.raw_functions(2).is_empty());
    let text = data::render_merged(&m);
    assert_eq!(data::Merged::parse(&text).unwrap(), m);
    assert!(text.lines().count() > 10, "one element per line");
    let empty = data::merge(data::MergedSource::default(), &[], &[], vec![]);
    assert_eq!(data::Merged::parse(&data::render_merged(&empty)).unwrap(), empty);
    assert!(data::Merged::parse("{").is_err());
    assert!(data::parse_raw("[{\"name\": 1}]").is_err());
}

#[test]
fn unknown_version_strings_map_through_select_version() {
    // Pointer identity: the same cached instance.
    assert!(std::ptr::eq(builtins("8.3.2"), builtins("8.3.0")));
    assert!(std::ptr::eq(builtins("garbage"), builtins("10.0.0")));
    assert!(std::ptr::eq(builtins("6.0.0"), builtins("7.5.0")));
    assert_eq!(builtins("8.3.2").version(), "8.3.0");
}

#[test]
fn param_ranges_are_sequential_not_first_occurrence() {
    use super::complete::param_ranges;
    let f = func(
        "rule_x",
        &[Env::Build],
        vec![
            param("applicable_licenses", None, true, false, false),
            param("licenses", None, true, false, false),
            param("x", None, true, false, false),
        ],
        None,
    );
    let info = signature(&f, ActiveArg::None);
    assert_eq!(info.label, "rule_x(applicable_licenses, licenses, x)");
    // The host's first-occurrence lookup would put `licenses` inside `applicable_licenses` and `x` inside `rule_x`.
    assert_eq!(info.label.find("licenses"), Some(18));
    let ranges = param_ranges(&info);
    assert_eq!(ranges, [Some((7, 26)), Some((28, 36)), Some((38, 39))]);
    for ((label, _), r) in info.params.iter().zip(&ranges) {
        let (a, b) = r.unwrap();
        assert_eq!(info.label.get(a..b), Some(label.as_str()));
    }
    let broken = gd_core::SignatureInfo {
        label: "f(a)".to_string(),
        params: vec![("a".to_string(), None), ("zz".to_string(), None)],
        ..Default::default()
    };
    assert_eq!(param_ranges(&broken), [Some((2, 3)), None]);
}
