#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)] // test helpers

use super::*;
use crate::query_out::parse_streamed_jsonproto_line;
use gd_core::testutil::Lcg;

/// Raw protobuf builder for hand-made records (field by field, any order, any wire type).
#[derive(Default, Clone)]
struct Msg(Vec<u8>);

impl Msg {
    fn new() -> Self {
        Msg(Vec::new())
    }
    fn uint(mut self, f: u32, v: u64) -> Self {
        put_uint(&mut self.0, f, v);
        self
    }
    fn str(mut self, f: u32, s: &str) -> Self {
        put_bytes(&mut self.0, f, s.as_bytes());
        self
    }
    fn bytes(mut self, f: u32, b: &[u8]) -> Self {
        put_bytes(&mut self.0, f, b);
        self
    }
    fn msg(self, f: u32, m: Msg) -> Self {
        self.bytes(f, &m.0)
    }
    fn fixed64(mut self, f: u32, v: u64) -> Self {
        put_key(&mut self.0, f, WT_I64);
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn fixed32(mut self, f: u32, v: u32) -> Self {
        put_key(&mut self.0, f, WT_I32);
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn framed(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.0.len() as u64);
        out.extend_from_slice(&self.0);
        out
    }
}

fn attr(name: &str, ty: u64) -> Msg {
    Msg::new().str(1, name).uint(2, ty)
}

fn rule(name: &str, class: &str, attrs: Vec<Msg>) -> Msg {
    let mut body = Msg::new().str(1, name).str(2, class).str(3, "/ws/p/BUILD.bazel:3:10");
    for a in attrs {
        body = body.msg(4, a);
    }
    Msg::new().uint(1, 1).msg(2, body)
}

fn target(t: &QueryTarget) -> Vec<u8> {
    let mut out = Vec::new();
    encode_target(t, &mut out);
    out
}

fn sample_targets() -> Vec<QueryTarget> {
    let mut attrs = BTreeMap::new();
    attrs.insert("name".to_string(), AttrValue::Str("lib".into()));
    attrs.insert("srcs".to_string(), AttrValue::Labels(vec!["@@//p:a.java".into(), "@@//p:b.java".into()]));
    attrs.insert("tags".to_string(), AttrValue::Strings(vec!["manual".into(), "ünïcode".into()]));
    attrs.insert("testonly".to_string(), AttrValue::Bool(true));
    attrs.insert("shard_count".to_string(), AttrValue::Int(-1));
    attrs.insert("big".to_string(), AttrValue::Int(i64::from(i32::MAX)));
    attrs.insert("env".to_string(), AttrValue::Other);
    attrs.insert("empty".to_string(), AttrValue::Labels(vec![]));
    vec![
        QueryTarget {
            label: "@@//p:lib".into(),
            kind: TargetKindQ::Rule,
            rule_class: Some("java_library".into()),
            attrs,
            location: Some("p/BUILD.bazel:1:13".into()),
        },
        QueryTarget {
            label: "@@//p:a.java".into(),
            kind: TargetKindQ::SourceFile,
            rule_class: None,
            attrs: BTreeMap::new(),
            location: Some("p/BUILD.bazel:1:1".into()),
        },
        QueryTarget {
            label: "@@//p:out.txt".into(),
            kind: TargetKindQ::GeneratedFile,
            rule_class: None,
            attrs: BTreeMap::new(),
            location: None,
        },
        QueryTarget {
            label: "@@//p:group".into(),
            kind: TargetKindQ::PackageGroup,
            rule_class: None,
            attrs: BTreeMap::new(),
            location: None,
        },
        QueryTarget {
            label: "@@//p:env".into(),
            kind: TargetKindQ::Other,
            rule_class: None,
            attrs: BTreeMap::new(),
            location: None,
        },
        QueryTarget {
            label: "@@//q:bare".into(),
            kind: TargetKindQ::Rule,
            rule_class: None,
            attrs: BTreeMap::new(),
            location: None,
        },
    ]
}

#[test]
fn encode_decode_roundtrip() {
    for t in sample_targets() {
        let framed = target(&t);
        let (len, n) = varint_prefix(&framed).unwrap();
        assert_eq!(len as usize + n, framed.len());
        assert_eq!(decode_target(&framed[n..]).unwrap(), t);
        let items = parse_streamed_proto(&framed);
        assert_eq!(items, vec![ProtoItem::Target(t)]);
    }
}

#[test]
fn view_borrows_and_iterates_attributes() {
    let rec = rule(
        "@@//p:x",
        "genrule",
        vec![
            attr("name", 2).str(5, "x"),
            attr("$rule_implementation_hash", 2).str(5, "abc"),
            attr("outs", 7).str(6, "@@//p:x.out").str(6, "@@//p:y.out"),
        ],
    );
    let v = decode_target_view(&rec.0).unwrap();
    assert_eq!((v.kind, v.label, v.rule_class), (TargetKindQ::Rule, "@@//p:x", Some("genrule")));
    assert_eq!(v.location, Some("/ws/p/BUILD.bazel:3:10"));
    assert_eq!(v.record_len(), rec.0.len());
    let attrs: Vec<_> = v.attrs().map(Result::unwrap).collect();
    assert_eq!(attrs.iter().map(|a| a.name).collect::<Vec<_>>(), ["name", "$rule_implementation_hash", "outs"]);
    assert_eq!(attrs[2].type_name(), "OUTPUT_LIST");
    assert_eq!(attrs[2].strings().map(Result::unwrap).collect::<Vec<_>>(), ["@@//p:x.out", "@@//p:y.out"]);
    let t = v.to_target().unwrap();
    assert_eq!(t.attrs.keys().collect::<Vec<_>>(), ["name", "outs"]);
    assert_eq!(t.attrs["outs"], AttrValue::Labels(vec!["@@//p:x.out".into(), "@@//p:y.out".into()]));
}

/// The same record as JSON (Bazel's `streamed_jsonproto` shape) and as binary → the same `QueryTarget`.
#[test]
fn json_and_binary_agree_on_every_attribute_type() {
    let json = r#"{"type":"RULE","rule":{"name":"@@//p:x","ruleClass":"my_rule","location":"/ws/p/BUILD.bazel:3:10","attribute":[
        {"name":"s","type":"STRING","stringValue":"v","explicitlySpecified":true,"nodep":false},
        {"name":"s0","type":"STRING"},
        {"name":"l","type":"LABEL","stringValue":"@@//p:y"},
        {"name":"o","type":"OUTPUT","stringValue":"@@//p:o.txt"},
        {"name":"lic","type":"LICENSE","license":{"licenseType":["notice"]}},
        {"name":"ll","type":"LABEL_LIST","stringListValue":["@@//a:b","@@//c:d"]},
        {"name":"ol","type":"OUTPUT_LIST","stringListValue":["@@//p:1"]},
        {"name":"sl","type":"STRING_LIST","stringListValue":["a","b","a"]},
        {"name":"sl0","type":"STRING_LIST"},
        {"name":"ds","type":"DISTRIBUTION_SET","stringListValue":["x"]},
        {"name":"b","type":"BOOLEAN","intValue":1,"stringValue":"true","booleanValue":true},
        {"name":"bi","type":"BOOLEAN","intValue":1},
        {"name":"b0","type":"BOOLEAN"},
        {"name":"i","type":"INTEGER","intValue":-7},
        {"name":"t","type":"TRISTATE","intValue":-1,"tristateValue":"AUTO"},
        {"name":"d","type":"STRING_DICT","stringDictValue":[{"key":"k","value":"v"}]},
        {"name":"lld","type":"LABEL_LIST_DICT","labelListDictValue":[{"key":"k","value":["@@//a:b"]}]},
        {"name":"il","type":"INTEGER_LIST","intListValue":[1,2]},
        {"name":"sel","type":"SELECTOR_LIST","selectorList":{"type":"STRING","elements":[]}},
        {"name":"u","type":"UNKNOWN"},
        {"name":"lksd","type":"LABEL_KEYED_STRING_DICT"},
        {"name":"$hidden","type":"STRING","stringValue":"h"},
        {"name":"","type":"STRING","stringValue":"anon"},
        {"type":"STRING","stringValue":"noname"},
        {"name":"notype","stringValue":"z"},
        {"name":"dup","type":"STRING","stringValue":"first"},
        {"name":"dup","type":"STRING","stringValue":"second"}]}}"#;
    let entry = |k: &str, v: &str| Msg::new().str(1, k).str(2, v);
    let bin = rule(
        "@@//p:x",
        "my_rule",
        vec![
            attr("s", 2).str(5, "v").uint(13, 1).uint(20, 0),
            attr("s0", 2),
            attr("l", 3).str(5, "@@//p:y"),
            attr("o", 4).str(5, "@@//p:o.txt"),
            attr("lic", 9).msg(7, Msg::new().str(1, "notice")),
            attr("ll", 6).str(6, "@@//a:b").str(6, "@@//c:d"),
            attr("ol", 7).str(6, "@@//p:1"),
            attr("sl", 5).str(6, "a").str(6, "b").str(6, "a"),
            attr("sl0", 5),
            attr("ds", 8).str(6, "x"),
            attr("b", 14).uint(3, 1).str(5, "true").uint(14, 1),
            attr("bi", 14).uint(3, 1),
            attr("b0", 14),
            attr("i", 1).uint(3, (-7i64) as u64),
            attr("t", 15).uint(3, (-1i64) as u64).uint(15, 2),
            attr("d", 10).msg(8, entry("k", "v")),
            attr("lld", 12).msg(10, Msg::new().str(1, "k").str(2, "@@//a:b")),
            attr("il", 16).uint(17, 1).uint(17, 2),
            attr("sel", 20).msg(21, Msg::new().uint(1, 2)),
            attr("u", 18),
            attr("lksd", 21),
            attr("$hidden", 2).str(5, "h"),
            attr("", 2).str(5, "anon"),
            Msg::new().uint(2, 2).str(5, "noname"),
            Msg::new().str(1, "notype").str(5, "z"),
            attr("dup", 2).str(5, "first"),
            attr("dup", 2).str(5, "second"),
        ],
    );
    let from_json = parse_streamed_jsonproto_line(&json.replace('\n', "")).unwrap();
    let from_bin = decode_target(&bin.0).unwrap();
    assert_eq!(from_bin, from_json);
    assert_eq!(from_bin.attrs["i"], AttrValue::Int(-7));
    assert_eq!(from_bin.attrs["t"], AttrValue::Int(-1));
    assert_eq!(from_bin.attrs["bi"], AttrValue::Bool(true));
    assert_eq!(from_bin.attrs["b0"], AttrValue::Bool(false));
    assert_eq!(from_bin.attrs["lic"], AttrValue::Str(String::new()));
    assert_eq!(from_bin.attrs["dup"], AttrValue::Str("second".into()));
    assert_eq!(from_bin.attrs["notype"], AttrValue::Other);
    assert!(!from_bin.attrs.contains_key("$hidden") && !from_bin.attrs.contains_key(""));
}

#[test]
fn json_and_binary_agree_on_target_kinds_and_errors() {
    let cases: Vec<(&str, Msg)> = vec![
        (
            r#"{"type":"SOURCE_FILE","sourceFile":{"name":"@@//p:a.txt","location":"/ws/p/BUILD:1:1","visibilityLabel":["//visibility:public"]}}"#,
            Msg::new()
                .uint(1, 2)
                .msg(3, Msg::new().str(1, "@@//p:a.txt").str(2, "/ws/p/BUILD:1:1").str(5, "//visibility:public")),
        ),
        (
            r#"{"type":"GENERATED_FILE","generatedFile":{"name":"@@//p:o","generatingRule":"@@//p:g","location":"/ws/p/BUILD:2:1"}}"#,
            Msg::new().uint(1, 3).msg(4, Msg::new().str(1, "@@//p:o").str(2, "@@//p:g").str(3, "/ws/p/BUILD:2:1")),
        ),
        (
            r#"{"type":"PACKAGE_GROUP","packageGroup":{"name":"@@//p:pg","containedPackage":["//p/..."]}}"#,
            Msg::new().uint(1, 4).msg(5, Msg::new().str(1, "@@//p:pg").str(2, "//p/...")),
        ),
        (
            r#"{"type":"ENVIRONMENT_GROUP","environmentGroup":{"name":"@@//p:eg","environment":["@@//p:e"]}}"#,
            Msg::new().uint(1, 5).msg(6, Msg::new().str(1, "@@//p:eg").str(2, "@@//p:e")),
        ),
        // A rule body's ruleClass is not read for other kinds (the JSON body of a source file has none).
        (
            r#"{"type":"SOURCE_FILE","sourceFile":{"name":"@@//p:b"}}"#,
            Msg::new().uint(1, 2).msg(3, Msg::new().str(1, "@@//p:b")),
        ),
    ];
    for (json, bin) in &cases {
        assert_eq!(decode_target(&bin.0).unwrap(), parse_streamed_jsonproto_line(json).unwrap(), "{json}");
    }
    // Errors in both paths.
    let errors: Vec<(&str, Msg)> = vec![
        (r#"{"rule":{"name":"@@//p:x"}}"#, Msg::new().msg(2, Msg::new().str(1, "@@//p:x"))),
        (r#"{"type":"RULE"}"#, Msg::new().uint(1, 1)),
        (r#"{"type":"RULE","sourceFile":{"name":"@@//p:x"}}"#, Msg::new().uint(1, 1).msg(3, Msg::new().str(1, "x"))),
        (r#"{"type":"RULE","rule":{"ruleClass":"r"}}"#, Msg::new().uint(1, 1).msg(2, Msg::new().str(2, "r"))),
        (r#"{"type":"RULE","rule":{"name":""}}"#, Msg::new().uint(1, 1).msg(2, Msg::new().str(1, ""))),
    ];
    for (json, bin) in &errors {
        assert!(parse_streamed_jsonproto_line(json).is_err(), "{json}");
        assert!(matches!(decode_target(&bin.0), Err(CliError::Parse(_))), "{json}");
    }
    // An unknown discriminator falls back to the environment-group body, as the JSON path does.
    let unknown = Msg::new().uint(1, 9).msg(6, Msg::new().str(1, "@@//p:z"));
    let t = decode_target(&unknown.0).unwrap();
    assert_eq!((t.kind, t.label.as_str()), (TargetKindQ::Other, "@@//p:z"));
    let msg = decode_target(&Msg::new().uint(1, 9).0).unwrap_err().to_string();
    assert!(msg.contains("type 9 without its body"), "{msg}");
}

#[test]
fn unknown_fields_of_every_wire_type_are_skipped() {
    let body = Msg::new()
        .fixed64(99, 7)
        .str(1, "@@//p:x")
        .fixed32(98, 1)
        .uint(9, 1)
        .str(2, "cc_library")
        .str(13, "stack")
        .msg(4, attr("name", 2).fixed64(50, 1).fixed32(51, 2).uint(52, 3).str(5, "x").str(53, "?"));
    let rec = Msg::new().fixed32(100, 5).uint(1, 1).fixed64(101, 6).msg(2, body).str(102, "trailer");
    let t = decode_target(&rec.0).unwrap();
    assert_eq!(t.label, "@@//p:x");
    assert_eq!(t.rule_class.as_deref(), Some("cc_library"));
    assert_eq!(t.attrs["name"], AttrValue::Str("x".into()));
    // A field with an unexpected wire type is skipped like an unknown field (here: `name` as a varint).
    let odd = Msg::new().uint(1, 1).msg(2, Msg::new().uint(1, 5).str(1, "@@//p:y").uint(2, 3));
    let t = decode_target(&odd.0).unwrap();
    assert_eq!((t.label.as_str(), t.rule_class.as_deref()), ("@@//p:y", None));
}

#[test]
fn malformed_protobuf_is_an_error() {
    let good = rule("@@//p:x", "r", vec![attr("name", 2).str(5, "x")]).0;
    // Truncated anywhere → error, never a panic.
    for cut in 0..good.len() {
        assert!(decode_target(&good[..cut]).is_err(), "cut {cut}");
    }
    let bad: Vec<Vec<u8>> = vec![
        vec![0x08],                                                                   // type without value
        vec![0x0b, 0x01],                                                             // start group
        vec![0x0e, 0x01],                                                             // wire type 6
        vec![0x00, 0x01],                                                             // field 0
        vec![0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01], // 11-byte varint
        vec![0x12, 0xff, 0xff, 0xff, 0xff, 0x0f],                                     // huge length
        Msg::new().uint(1, 1).msg(2, Msg::new().bytes(1, &[0xff, 0xfe])).0,           // invalid UTF-8 name
    ];
    for b in &bad {
        assert!(matches!(decode_target(b), Err(CliError::Parse(_))), "{b:?}");
    }
    // An attribute with invalid UTF-8 or bad framing fails the record in the owned path and yields an error item in
    // the view's iterator.
    let rec = rule("@@//p:x", "r", vec![attr("s", 5).bytes(6, &[0xc3])]).0;
    assert!(decode_target(&rec).is_err());
    let v = decode_target_view(&rec).unwrap();
    let a = v.attrs().next().unwrap().unwrap();
    assert!(a.strings().next().unwrap().is_err());
    let rec = rule("@@//p:x", "r", vec![Msg(vec![0x0e])]).0;
    let v = decode_target_view(&rec).unwrap();
    let mut it = v.attrs();
    assert!(it.next().unwrap().is_err());
    assert!(it.next().is_none());
}

#[test]
fn varints() {
    assert_eq!(varint_prefix(&[0x00]), Ok((0, 1)));
    assert_eq!(varint_prefix(&[0x96, 0x01]), Ok((150, 2)));
    assert_eq!(varint_prefix(&[0x96]), Err(Bad::Truncated));
    assert_eq!(varint_prefix(&[]), Err(Bad::Truncated));
    let mut max = Vec::new();
    put_varint(&mut max, u64::MAX);
    assert_eq!(max.len(), 10);
    assert_eq!(varint_prefix(&max), Ok((u64::MAX, 10)));
    assert_eq!(varint_prefix(&[0x80; 10]), Err(Bad::VarintTooLong));
    assert_eq!(varint_prefix(&[0x80; 11]), Err(Bad::VarintTooLong));
    assert_eq!(int32((-1i64) as u64), -1);
    assert_eq!(int32(u64::from(u32::MAX)), -1);
    assert_eq!(int32(5), 5);
}

fn stream_of(targets: &[QueryTarget]) -> Vec<u8> {
    let mut out = Vec::new();
    for t in targets {
        encode_target(t, &mut out);
    }
    out
}

#[test]
fn streaming_reader_handles_every_split() {
    let targets = sample_targets();
    let stream = stream_of(&targets);
    let expected: Vec<_> = targets.iter().cloned().map(ProtoItem::Target).collect();
    assert_eq!(parse_streamed_proto(&stream), expected);
    for split in 0..=stream.len() {
        let mut r = StreamedProtoReader::native();
        let mut out = Vec::new();
        r.feed(&stream[..split], &mut out);
        r.feed(&stream[split..], &mut out);
        r.finish(&mut out);
        assert_eq!(out, expected, "split {split}");
        assert_eq!(r.offset(), stream.len() as u64);
        assert_eq!(r.targets(), targets.len() as u64);
    }
    // Byte by byte.
    let mut r = StreamedProtoReader::native();
    let mut out = Vec::new();
    for b in &stream {
        r.feed(std::slice::from_ref(b), &mut out);
    }
    r.finish(&mut out);
    assert_eq!(out, expected);
}

#[test]
fn too_large_records_are_skipped_with_their_label() {
    let mut big = sample_targets()[0].clone();
    big.attrs.insert("srcs".into(), AttrValue::Labels((0..2000).map(|i| format!("@@//p:file{i}.java")).collect()));
    let small = sample_targets()[1].clone();
    let stream = stream_of(&[small.clone(), big.clone(), small.clone()]);
    let big_len = {
        let mut b = Vec::new();
        encode_target(&big, &mut b);
        let (len, _) = varint_prefix(&b).unwrap();
        len
    };
    for chunk in [1usize, 7, 100, 4096, stream.len()] {
        let mut r = StreamedProtoReader::new(1000);
        let mut out = Vec::new();
        for c in stream.chunks(chunk) {
            r.feed(c, &mut out);
        }
        r.finish(&mut out);
        assert_eq!(
            out,
            vec![
                ProtoItem::Target(small.clone()),
                ProtoItem::TooLarge { label: Some("@@//p:lib".into()), bytes: big_len },
                ProtoItem::Target(small.clone()),
            ],
            "chunk {chunk}"
        );
        assert_eq!((r.too_large(), r.targets()), (1, 2));
        assert!(r.buf.capacity() <= LABEL_HEAD_BYTES.max(1000), "{}", r.buf.capacity());
    }
    // A head that does not show the name → `label: None`.
    let rec = Msg::new().uint(1, 1).msg(2, Msg::new().str(2, &"x".repeat(5000)).str(1, "@@//p:late"));
    let mut r = StreamedProtoReader::new(100);
    let mut out = Vec::new();
    r.feed(&rec.framed(), &mut out);
    assert_eq!(out, vec![ProtoItem::TooLarge { label: None, bytes: rec.0.len() as u64 }]);
    assert_eq!(peek_label(&rec.0), Some("@@//p:late".into()));
    assert_eq!(peek_label(&rec.0[..20]), None);
    assert_eq!(peek_label(&[]), None);
}

#[test]
fn invalid_records_do_not_stop_the_stream() {
    let t = sample_targets()[1].clone();
    let mut stream = Vec::new();
    encode_target(&t, &mut stream);
    stream.extend(Msg::new().uint(1, 1).framed()); // no body
    stream.extend(Msg(vec![0x0e, 0x01]).framed()); // bad wire type
    stream.push(0); // empty record
    encode_target(&t, &mut stream);
    let items = parse_streamed_proto(&stream);
    assert_eq!(items.len(), 5);
    assert_eq!(items[0], ProtoItem::Target(t.clone()));
    assert!(matches!(&items[1], ProtoItem::Invalid { error, bytes: 2 } if error.contains("without its body")));
    assert!(matches!(&items[2], ProtoItem::Invalid { bytes: 2, .. }));
    assert!(matches!(&items[3], ProtoItem::Invalid { error, bytes: 0 } if error.contains("without `type`")));
    assert_eq!(items[4], ProtoItem::Target(t.clone()));
    // An attribute that fails only in the owned conversion is an Invalid item too.
    let mut s = Vec::new();
    s.extend(rule("@@//p:x", "r", vec![attr("s", 5).bytes(6, &[0xc3])]).framed());
    assert!(matches!(&parse_streamed_proto(&s)[..], [ProtoItem::Invalid { .. }]));
}

#[test]
fn truncated_stream_and_lost_framing() {
    let t = sample_targets()[0].clone();
    let mut stream = Vec::new();
    encode_target(&t, &mut stream);
    let full = stream.len();
    encode_target(&t, &mut stream);
    // Ends inside the second record.
    let items = parse_streamed_proto(&stream[..full + 5]);
    assert_eq!(items.len(), 2);
    assert!(matches!(&items[1], ProtoItem::Invalid { bytes: 3, .. }), "{items:?}");
    // Ends inside a split length prefix.
    let mut big = Vec::new();
    put_varint(&mut big, 300);
    let items = parse_streamed_proto(&big[..1]);
    assert!(matches!(&items[..], [ProtoItem::Invalid { bytes: 1, .. }]));
    // Ends inside a too-large record.
    let mut r = StreamedProtoReader::new(10);
    let mut out = Vec::new();
    r.feed(&stream[..full + 30], &mut out);
    r.finish(&mut out);
    assert!(matches!(&out[..], [ProtoItem::TooLarge { .. }, ProtoItem::Invalid { bytes: 28, .. }]), "{out:?}");
    // A length prefix of 11 bytes: framing lost, the rest is ignored (both via the fast path and a split prefix).
    for split in [0usize, 3] {
        let mut s = Vec::new();
        encode_target(&t, &mut s);
        s.extend([0xff; 11]);
        encode_target(&t, &mut s);
        let cut = full + split;
        let mut r = StreamedProtoReader::native();
        let mut out = Vec::new();
        r.feed(&s[..cut], &mut out);
        r.feed(&s[cut..], &mut out);
        r.finish(&mut out);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(matches!(&out[1], ProtoItem::Invalid { error, .. } if error.contains("not a varint")));
        assert!(r.is_broken());
        // Everything from the bad prefix on is ignored, counted once.
        assert_eq!(r.ignored_bytes(), (s.len() - full) as u64);
        let mut more = Vec::new();
        r.feed(&s, &mut more);
        assert!(more.is_empty());
    }
}

#[test]
fn feed_views_borrow_records_without_copy() {
    let targets = sample_targets();
    let stream = stream_of(&targets);
    let mut r = StreamedProtoReader::native();
    let mut labels = Vec::new();
    r.feed_views(&stream, &mut |rec| match rec {
        ProtoRecord::Target(v) => labels.push(v.label.to_string()),
        other => panic!("{other:?}"),
    });
    r.finish_views(&mut |rec| panic!("{rec:?}"));
    assert_eq!(labels, targets.iter().map(|t| t.label.clone()).collect::<Vec<_>>());
}

#[test]
fn mutated_streams_never_panic() {
    let targets = sample_targets();
    let stream = stream_of(&targets);
    let mut rng = Lcg::new(29);
    for round in 0..3000 {
        let mut m = stream.clone();
        for _ in 0..1 + rng.below(6) {
            let i = rng.below(m.len());
            match rng.below(4) {
                0 => m[i] = rng.next_u32() as u8,
                1 => m[i] ^= 0x80,
                2 => {
                    m.remove(i);
                }
                _ => m.insert(i, rng.next_u32() as u8),
            }
        }
        let mut r = StreamedProtoReader::new(1 + rng.below(2000));
        let mut out = Vec::new();
        let split = rng.below(m.len() + 1);
        r.feed(&m[..split], &mut out);
        r.feed(&m[split..], &mut out);
        r.finish(&mut out);
        // Output is bounded by the input.
        let strings: usize = out
            .iter()
            .map(|i| match i {
                ProtoItem::Target(t) => {
                    t.label.len()
                        + t.attrs
                            .iter()
                            .map(|(k, v)| {
                                k.len()
                                    + match v {
                                        AttrValue::Str(s) => s.len(),
                                        AttrValue::Labels(l) | AttrValue::Strings(l) => l.iter().map(String::len).sum(),
                                        _ => 0,
                                    }
                            })
                            .sum::<usize>()
                }
                ProtoItem::TooLarge { label, .. } => label.as_ref().map_or(0, String::len),
                ProtoItem::Invalid { .. } => 0,
            })
            .sum();
        assert!(strings <= m.len(), "round {round}");
        // Random bytes decode to an error or a target, never a panic.
        let _ = decode_target(&m);
        let _ = peek_label(&m);
    }
}
