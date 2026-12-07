//! `bazel query --output=streamed_proto` decoder (docs/DESIGN-v3-daemon.md §5.4.2, §12 WP29).
//!
//! `streamed_proto` writes Bazel's `build.proto` `Target` messages back to back, each preceded by its length as a
//! base-128 varint (`writeDelimitedTo`). It is the same message `streamed_jsonproto` prints as one JSON line, so this
//! decoder yields **the same [`QueryTarget`]** as [`crate::query_out::parse_streamed_jsonproto_line`] for every
//! record (record-identical, tested on recorded fixtures of Bazel 7.5.0 / 8.2.0 / 9.3.3), at 2.1× fewer bytes and
//! without JSON parsing (scale-millions §1.2: 316 MB instead of 676 MB for 1 M targets).
//!
//! A minimal protobuf wire reader (varint, length-delimited, fixed32/64 skipping; no crate) covers the `Target`,
//! `Rule`, `SourceFile`, `GeneratedFile`, `PackageGroup`, `EnvironmentGroup` and `Attribute` subsets of `build.proto`
//! (field numbers below, from `HG/protobuf/src/proto/protobuf/build.proto`); every other field is skipped by wire type.
//!
//! Two layers:
//! - [`decode_target_view`] borrows: label, rule class, location and an attribute iterator as `&str` into the record
//!   (no allocation; what the daemon's T1 indexer uses at millions of records);
//! - [`decode_target`] / [`TargetView::to_target`] build the owned [`QueryTarget`].
//!
//! [`StreamedProtoReader`] frames a stream fed in arbitrary chunks (Bazel's stdout as it arrives), with the T1 line
//! policy of §5.4.2 (S-11): records up to `max_record` bytes ([`NATIVE_MAX_RECORD`] = 64 MiB) are decoded, longer ones
//! are skipped **without being buffered** and reported as [`ProtoItem::TooLarge`] with the label read from the
//! record's head (so its package can be flagged `PKG_FAILED(too_large)`); a record that does not decode is reported as
//! [`ProtoItem::Invalid`] and the stream continues with the next record. Everything is total: arbitrary bytes never
//! panic (mutation-tested).

use super::CliError;
use crate::query_out::{AttrValue, QueryTarget, TargetKindQ};
use std::collections::BTreeMap;

/// Native per-record limit: 64 MiB (§5.4.2, S-11; the same as the JSON reader's line limit).
pub const NATIVE_MAX_RECORD: usize = 64 << 20;

/// A too-large record's label is read from at most this many leading bytes.
pub const LABEL_HEAD_BYTES: usize = 4096;

// build.proto field numbers.
/// `Target.type`.
const T_TYPE: u32 = 1;
/// `Target.rule` … `Target.environment_group` are fields 2–6, in `Target.Discriminator` order + 1.
const T_RULE: u32 = 2;
const T_ENVIRONMENT_GROUP: u32 = 6;
/// `Rule.name`, `SourceFile.name`, `GeneratedFile.name`, `PackageGroup.name`, `EnvironmentGroup.name`.
const B_NAME: u32 = 1;
/// `Rule.rule_class`.
const R_RULE_CLASS: u32 = 2;
/// `Rule.location`.
const R_LOCATION: u32 = 3;
/// `Rule.attribute`.
const R_ATTRIBUTE: u32 = 4;
/// `SourceFile.location`.
const S_LOCATION: u32 = 2;
/// `GeneratedFile.location`.
const G_LOCATION: u32 = 3;
/// `Attribute.name`, `.type`, `.int_value`, `.string_value`, `.string_list_value`, `.boolean_value`.
const A_NAME: u32 = 1;
const A_TYPE: u32 = 2;
const A_INT: u32 = 3;
const A_STRING: u32 = 5;
const A_STRING_LIST: u32 = 6;
const A_BOOLEAN: u32 = 14;

/// `Attribute.Discriminator` names by number (`build.proto`); `None` for numbers the enum does not define.
pub fn attr_type_name(n: u64) -> Option<&'static str> {
    Some(match n {
        1 => "INTEGER",
        2 => "STRING",
        3 => "LABEL",
        4 => "OUTPUT",
        5 => "STRING_LIST",
        6 => "LABEL_LIST",
        7 => "OUTPUT_LIST",
        8 => "DISTRIBUTION_SET",
        9 => "LICENSE",
        10 => "STRING_DICT",
        11 => "FILESET_ENTRY_LIST",
        12 => "LABEL_LIST_DICT",
        13 => "STRING_LIST_DICT",
        14 => "BOOLEAN",
        15 => "TRISTATE",
        16 => "INTEGER_LIST",
        17 => "DEPRECATED_STRING_DICT_UNARY",
        18 => "UNKNOWN",
        19 => "LABEL_DICT_UNARY",
        20 => "SELECTOR_LIST",
        21 => "LABEL_KEYED_STRING_DICT",
        _ => return None,
    })
}

/// `Target.Discriminator` names by number.
fn target_type_name(n: u64) -> Option<&'static str> {
    Some(match n {
        1 => "RULE",
        2 => "SOURCE_FILE",
        3 => "GENERATED_FILE",
        4 => "PACKAGE_GROUP",
        5 => "ENVIRONMENT_GROUP",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Wire reader
// ---------------------------------------------------------------------------------------------------------------

/// Why bytes are not a valid message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bad {
    Truncated,
    VarintTooLong,
    Field,
    WireType(u8),
    Group,
    Utf8,
    TooLong,
}

impl Bad {
    fn text(self) -> String {
        match self {
            Bad::Truncated => "truncated protobuf message".to_string(),
            Bad::VarintTooLong => "protobuf varint longer than 10 bytes".to_string(),
            Bad::Field => "invalid protobuf field number".to_string(),
            Bad::WireType(t) => format!("invalid protobuf wire type {t}"),
            Bad::Group => "protobuf groups are not supported".to_string(),
            Bad::Utf8 => "protobuf string is not valid UTF-8".to_string(),
            Bad::TooLong => "protobuf length does not fit in memory".to_string(),
        }
    }
}

impl From<Bad> for CliError {
    fn from(b: Bad) -> Self {
        CliError::Parse(format!("streamed_proto record: {}", b.text()))
    }
}

/// Protobuf wire types.
const WT_VARINT: u8 = 0;
const WT_I64: u8 = 1;
const WT_LEN: u8 = 2;
const WT_I32: u8 = 5;

/// A cursor over one message's bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rd<'a> {
    b: &'a [u8],
}

impl<'a> Rd<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        Rd { b }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.b.is_empty()
    }

    #[inline]
    pub(crate) fn varint(&mut self) -> Result<u64, Bad> {
        if let Some((&b0, rest)) = self.b.split_first()
            && b0 < 0x80
        {
            self.b = rest;
            return Ok(u64::from(b0));
        }
        let (v, n) = varint_prefix(self.b)?;
        self.b = self.b.get(n..).unwrap_or(&[]);
        Ok(v)
    }

    /// `(field number, wire type)`.
    #[inline]
    pub(crate) fn key(&mut self) -> Result<(u32, u8), Bad> {
        let k = self.varint()?;
        let field = u32::try_from(k >> 3).map_err(|_| Bad::Field)?;
        if field == 0 {
            return Err(Bad::Field);
        }
        Ok((field, (k & 7) as u8))
    }

    /// A length-delimited payload.
    #[inline]
    pub(crate) fn len_bytes(&mut self) -> Result<&'a [u8], Bad> {
        let n = usize::try_from(self.varint()?).map_err(|_| Bad::TooLong)?;
        let (a, rest) = self.b.split_at_checked(n).ok_or(Bad::Truncated)?;
        self.b = rest;
        Ok(a)
    }

    fn fixed(&mut self, n: usize) -> Result<(), Bad> {
        self.b = self.b.get(n..).ok_or(Bad::Truncated)?;
        Ok(())
    }

    /// Skips one field's value of wire type `wt`.
    pub(crate) fn skip(&mut self, wt: u8) -> Result<(), Bad> {
        match wt {
            WT_VARINT => self.varint().map(drop),
            WT_I64 => self.fixed(8),
            WT_LEN => self.len_bytes().map(drop),
            WT_I32 => self.fixed(4),
            3 | 4 => Err(Bad::Group),
            t => Err(Bad::WireType(t)),
        }
    }
}

/// Decodes a varint at the start of `b`: `(value, bytes used)`. `Truncated` when `b` ends inside it.
#[inline]
pub(crate) fn varint_prefix(b: &[u8]) -> Result<(u64, usize), Bad> {
    let mut v = 0u64;
    for (i, &byte) in b.iter().enumerate() {
        if i >= 10 {
            return Err(Bad::VarintTooLong);
        }
        v |= u64::from(byte & 0x7f) << (7 * i as u32);
        if byte < 0x80 {
            return Ok((v, i + 1));
        }
    }
    if b.len() >= 10 { Err(Bad::VarintTooLong) } else { Err(Bad::Truncated) }
}

#[inline]
fn utf8(b: &[u8]) -> Result<&str, Bad> {
    std::str::from_utf8(b).map_err(|_| Bad::Utf8)
}

/// Protobuf `int32`: the varint is the two's-complement value sign-extended to 64 bits; keep the low 32 bits.
#[inline]
fn int32(v: u64) -> i64 {
    i64::from(v as u32 as i32)
}

// ---------------------------------------------------------------------------------------------------------------
// Target view (borrowed)
// ---------------------------------------------------------------------------------------------------------------

/// One `Target` record, borrowed from the record bytes (no allocation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetView<'a> {
    /// `Target.type` (unknown discriminators are [`TargetKindQ::Other`], as in the JSON path).
    pub kind: TargetKindQ,
    /// Label as printed (`@@//pkg:name` with `--consistent_labels`).
    pub label: &'a str,
    /// `Rule.rule_class` (rules only).
    pub rule_class: Option<&'a str>,
    /// `location` (rules, source and generated files): `<BUILD file>:<line>:<column>`.
    pub location: Option<&'a str>,
    /// The rule body (attributes are decoded lazily from it); empty for other kinds.
    rule: &'a [u8],
    /// Record length in bytes.
    len: usize,
}

impl<'a> TargetView<'a> {
    /// The rule's attributes in record order (all of them, `$`-attributes included; empty for non-rules). Each item
    /// is decoded on demand; a malformed attribute yields an error item.
    pub fn attrs(&self) -> Attrs<'a> {
        Attrs { rd: Rd::new(self.rule) }
    }

    /// The owned [`QueryTarget`], exactly as [`crate::query_out::parse_streamed_jsonproto_line`] builds it from the
    /// JSON form of the same record (`$`-attributes and unnamed attributes dropped, later duplicates win).
    pub fn to_target(&self) -> Result<QueryTarget, CliError> {
        let mut attrs = BTreeMap::new();
        if self.kind == TargetKindQ::Rule {
            for a in self.attrs() {
                let a = a?;
                if a.name.is_empty() || a.name.starts_with('$') {
                    continue;
                }
                attrs.insert(a.name.to_string(), a.value()?);
            }
        }
        Ok(QueryTarget {
            label: self.label.to_string(),
            kind: self.kind,
            rule_class: self.rule_class.map(str::to_string),
            attrs,
            location: self.location.map(str::to_string),
        })
    }
}

/// Iterator over a rule's `Attribute` messages ([`TargetView::attrs`]).
#[derive(Debug, Clone)]
pub struct Attrs<'a> {
    rd: Rd<'a>,
}

impl<'a> Iterator for Attrs<'a> {
    type Item = Result<AttrView<'a>, CliError>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.rd.is_empty() {
            let step = (|| -> Result<Option<&'a [u8]>, Bad> {
                let (f, wt) = self.rd.key()?;
                if f == R_ATTRIBUTE && wt == WT_LEN {
                    return self.rd.len_bytes().map(Some);
                }
                self.rd.skip(wt)?;
                Ok(None)
            })();
            match step {
                Ok(Some(bytes)) => return Some(AttrView::decode(bytes).map_err(CliError::from)),
                Ok(None) => {}
                Err(e) => {
                    self.rd = Rd::new(&[]);
                    return Some(Err(e.into()));
                }
            }
        }
        None
    }
}

/// One `Attribute`, borrowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrView<'a> {
    /// `name` (`""` when absent).
    pub name: &'a str,
    /// `type` (`Attribute.Discriminator` number; see [`attr_type_name`]).
    pub ty: Option<u64>,
    /// `int_value` (int32).
    pub int_value: Option<i64>,
    /// `string_value`.
    pub string_value: Option<&'a str>,
    /// `boolean_value`.
    pub boolean_value: Option<bool>,
    /// The whole attribute message (`string_list_value` is iterated from it).
    raw: &'a [u8],
}

impl<'a> AttrView<'a> {
    fn decode(raw: &'a [u8]) -> Result<Self, Bad> {
        let mut a = AttrView { name: "", ty: None, int_value: None, string_value: None, boolean_value: None, raw };
        let mut rd = Rd::new(raw);
        while !rd.is_empty() {
            match rd.key()? {
                (A_NAME, WT_LEN) => a.name = utf8(rd.len_bytes()?)?,
                (A_TYPE, WT_VARINT) => a.ty = Some(rd.varint()?),
                (A_INT, WT_VARINT) => a.int_value = Some(int32(rd.varint()?)),
                (A_STRING, WT_LEN) => a.string_value = Some(utf8(rd.len_bytes()?)?),
                (A_BOOLEAN, WT_VARINT) => a.boolean_value = Some(rd.varint()? != 0),
                (_, wt) => rd.skip(wt)?,
            }
        }
        Ok(a)
    }

    /// `type` as its `Attribute.Discriminator` name (`""` when absent or unknown).
    pub fn type_name(&self) -> &'static str {
        self.ty.and_then(attr_type_name).unwrap_or("")
    }

    /// `string_value_list` items in order (`select()` values are already flattened by Bazel).
    pub fn strings(&self) -> StringList<'a> {
        StringList { rd: Rd::new(self.raw) }
    }

    /// The value as the JSON path maps it (`query_out::attr_value`): by type name, `""`/`0`/`false`/`[]` for absent
    /// values, [`AttrValue::Other`] for dicts, selector lists and unknown types.
    pub fn value(&self) -> Result<AttrValue, CliError> {
        let list = || self.strings().map(|s| s.map(str::to_string)).collect::<Result<Vec<_>, _>>();
        Ok(match self.type_name() {
            "STRING" | "LABEL" | "OUTPUT" | "LICENSE" => AttrValue::Str(self.string_value.unwrap_or("").to_string()),
            "LABEL_LIST" | "OUTPUT_LIST" => AttrValue::Labels(list()?),
            "STRING_LIST" | "DISTRIBUTION_SET" => AttrValue::Strings(list()?),
            "BOOLEAN" => AttrValue::Bool(self.boolean_value.or(self.int_value.map(|i| i != 0)).unwrap_or(false)),
            "INTEGER" | "TRISTATE" => AttrValue::Int(self.int_value.unwrap_or(0)),
            _ => AttrValue::Other,
        })
    }
}

/// Iterator over an attribute's `string_list_value` ([`AttrView::strings`]).
#[derive(Debug, Clone)]
pub struct StringList<'a> {
    rd: Rd<'a>,
}

impl<'a> Iterator for StringList<'a> {
    type Item = Result<&'a str, CliError>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.rd.is_empty() {
            let step = (|| -> Result<Option<&'a str>, Bad> {
                let (f, wt) = self.rd.key()?;
                if f == A_STRING_LIST && wt == WT_LEN {
                    return utf8(self.rd.len_bytes()?).map(Some);
                }
                self.rd.skip(wt)?;
                Ok(None)
            })();
            match step {
                Ok(Some(s)) => return Some(Ok(s)),
                Ok(None) => {}
                Err(e) => {
                    self.rd = Rd::new(&[]);
                    return Some(Err(e.into()));
                }
            }
        }
        None
    }
}

/// Decodes one `Target` message (without its length prefix) into a borrowed view. Errors (as in the JSON path):
/// missing `type`, missing body for the type, missing or empty name; plus malformed protobuf at the target and body
/// level (attributes are checked when iterated).
pub fn decode_target_view(record: &[u8]) -> Result<TargetView<'_>, CliError> {
    let mut ty = None;
    let mut bodies: [Option<&[u8]>; 5] = [None; 5];
    let mut rd = Rd::new(record);
    while !rd.is_empty() {
        match rd.key()? {
            (T_TYPE, WT_VARINT) => ty = Some(rd.varint()?),
            (f @ T_RULE..=T_ENVIRONMENT_GROUP, WT_LEN) => {
                let body = rd.len_bytes()?;
                if let Some(slot) = bodies.get_mut((f - T_RULE) as usize) {
                    *slot = Some(body);
                }
            }
            (_, wt) => rd.skip(wt)?,
        }
    }
    let ty = ty.ok_or_else(|| CliError::Parse("query target without `type`".to_string()))?;
    let (kind, slot) = match ty {
        1 => (TargetKindQ::Rule, 0),
        2 => (TargetKindQ::SourceFile, 1),
        3 => (TargetKindQ::GeneratedFile, 2),
        4 => (TargetKindQ::PackageGroup, 3),
        _ => (TargetKindQ::Other, 4),
    };
    let body = bodies.get(slot).copied().flatten().ok_or_else(|| {
        let name = target_type_name(ty).map_or_else(|| ty.to_string(), str::to_string);
        CliError::Parse(format!("query target of type {name} without its body"))
    })?;
    let location_field = match kind {
        TargetKindQ::Rule => Some(R_LOCATION),
        TargetKindQ::SourceFile => Some(S_LOCATION),
        TargetKindQ::GeneratedFile => Some(G_LOCATION),
        TargetKindQ::PackageGroup | TargetKindQ::Other => None,
    };
    let is_rule = kind == TargetKindQ::Rule;
    let mut label = None;
    let mut rule_class = None;
    let mut location = None;
    let mut rd = Rd::new(body);
    while !rd.is_empty() {
        let (f, wt) = rd.key()?;
        if wt != WT_LEN {
            rd.skip(wt)?;
            continue;
        }
        let bytes = rd.len_bytes()?;
        if f == B_NAME {
            label = Some(utf8(bytes)?);
        } else if is_rule && f == R_RULE_CLASS {
            rule_class = Some(utf8(bytes)?);
        } else if Some(f) == location_field {
            location = Some(utf8(bytes)?);
        }
    }
    let label = label.filter(|l| !l.is_empty()).ok_or_else(|| CliError::Parse("query target without name".into()))?;
    Ok(TargetView { kind, label, rule_class, location, rule: if is_rule { body } else { &[] }, len: record.len() })
}

/// Decodes one `Target` message (without its length prefix) into the owned [`QueryTarget`] (record-identical to the
/// JSON path).
pub fn decode_target(record: &[u8]) -> Result<QueryTarget, CliError> {
    decode_target_view(record)?.to_target()
}

/// The label of a (possibly truncated) record head: `Target.<body>.name` if it lies completely inside `head`.
pub fn peek_label(head: &[u8]) -> Option<String> {
    let mut rd = Rd::new(head);
    while !rd.is_empty() {
        let (f, wt) = rd.key().ok()?;
        if (T_RULE..=T_ENVIRONMENT_GROUP).contains(&f) && wt == WT_LEN {
            let n = usize::try_from(rd.varint().ok()?).ok()?;
            let body = rd.b.get(..n).unwrap_or(rd.b);
            let mut b = Rd::new(body);
            while !b.is_empty() {
                let (bf, bwt) = b.key().ok()?;
                if bf == B_NAME && bwt == WT_LEN {
                    let name = b.len_bytes().ok()?;
                    return std::str::from_utf8(name).ok().filter(|s| !s.is_empty()).map(str::to_string);
                }
                b.skip(bwt).ok()?;
            }
            return None;
        }
        rd.skip(wt).ok()?;
    }
    None
}

// ---------------------------------------------------------------------------------------------------------------
// Encoder (tests, fake-bazel)
// ---------------------------------------------------------------------------------------------------------------

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_key(out: &mut Vec<u8>, field: u32, wt: u8) {
    put_varint(out, (u64::from(field) << 3) | u64::from(wt));
}

fn put_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    put_key(out, field, WT_LEN);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn put_uint(out: &mut Vec<u8>, field: u32, v: u64) {
    put_key(out, field, WT_VARINT);
    put_varint(out, v);
}

/// Appends `t` as one length-delimited `Target` record (the `streamed_proto` framing), such that
/// [`decode_target`] returns `t` again. Attribute types: `Str` → `STRING`, `Int` → `INTEGER`, `Bool` → `BOOLEAN`,
/// `Labels` → `LABEL_LIST`, `Strings` → `STRING_LIST`, `Other` → `STRING_DICT` without entries. For test doubles
/// (fake Bazel, fixtures); Bazel itself writes the record.
pub fn encode_target(t: &QueryTarget, out: &mut Vec<u8>) {
    let mut body = Vec::new();
    put_bytes(&mut body, B_NAME, t.label.as_bytes());
    let (ty, field, loc_field) = match t.kind {
        TargetKindQ::Rule => (1, T_RULE, Some(R_LOCATION)),
        TargetKindQ::SourceFile => (2, 3, Some(S_LOCATION)),
        TargetKindQ::GeneratedFile => (3, 4, Some(G_LOCATION)),
        TargetKindQ::PackageGroup => (4, 5, None),
        TargetKindQ::Other => (5, T_ENVIRONMENT_GROUP, None),
    };
    if t.kind == TargetKindQ::Rule {
        if let Some(c) = &t.rule_class {
            put_bytes(&mut body, R_RULE_CLASS, c.as_bytes());
        }
    } else if t.kind == TargetKindQ::GeneratedFile {
        put_bytes(&mut body, 2, b""); // generating_rule (required in build.proto)
    }
    if let (Some(f), Some(l)) = (loc_field, &t.location) {
        put_bytes(&mut body, f, l.as_bytes());
    }
    if t.kind == TargetKindQ::Rule {
        let mut a = Vec::new();
        for (name, v) in &t.attrs {
            a.clear();
            put_bytes(&mut a, A_NAME, name.as_bytes());
            match v {
                AttrValue::Str(s) => {
                    put_uint(&mut a, A_TYPE, 2);
                    put_bytes(&mut a, A_STRING, s.as_bytes());
                }
                AttrValue::Int(i) => {
                    put_uint(&mut a, A_TYPE, 1);
                    put_uint(&mut a, A_INT, *i as i32 as i64 as u64);
                }
                AttrValue::Bool(b) => {
                    put_uint(&mut a, A_TYPE, 14);
                    put_uint(&mut a, A_INT, u64::from(*b));
                    put_uint(&mut a, A_BOOLEAN, u64::from(*b));
                }
                AttrValue::Labels(l) | AttrValue::Strings(l) => {
                    put_uint(&mut a, A_TYPE, if matches!(v, AttrValue::Labels(_)) { 6 } else { 5 });
                    for s in l {
                        put_bytes(&mut a, A_STRING_LIST, s.as_bytes());
                    }
                }
                AttrValue::Other => put_uint(&mut a, A_TYPE, 10),
            }
            put_bytes(&mut body, R_ATTRIBUTE, &a);
        }
    }
    let mut rec = Vec::with_capacity(body.len() + 8);
    put_uint(&mut rec, T_TYPE, ty);
    put_bytes(&mut rec, field, &body);
    put_varint(out, rec.len() as u64);
    out.extend_from_slice(&rec);
}

// ---------------------------------------------------------------------------------------------------------------
// Streaming reader
// ---------------------------------------------------------------------------------------------------------------

/// One record of a `streamed_proto` stream, borrowed ([`StreamedProtoReader::feed_views`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoRecord<'a> {
    /// A decoded target.
    Target(TargetView<'a>),
    /// A record that is not a valid `Target` (skipped; the stream continues). `bytes` = record length.
    Invalid {
        /// What was wrong.
        error: String,
        /// Record length in bytes (without the prefix).
        bytes: u64,
    },
    /// A record longer than `max_record`, skipped without buffering (`PKG_FAILED(too_large)` for its package).
    TooLarge {
        /// The label, when the record's first [`LABEL_HEAD_BYTES`] bytes show it.
        label: Option<String>,
        /// Record length in bytes.
        bytes: u64,
    },
}

/// One record of a `streamed_proto` stream, owned ([`StreamedProtoReader::feed`], [`parse_streamed_proto`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoItem {
    /// A decoded target.
    Target(QueryTarget),
    /// A record that is not a valid `Target`; the stream continues.
    Invalid {
        /// What was wrong.
        error: String,
        /// Record length in bytes.
        bytes: u64,
    },
    /// A record longer than `max_record`, skipped without buffering.
    TooLarge {
        /// The label, when the record head shows it.
        label: Option<String>,
        /// Record length in bytes.
        bytes: u64,
    },
}

impl ProtoItem {
    fn from_record(r: ProtoRecord<'_>) -> Self {
        match r {
            ProtoRecord::Target(v) => match v.to_target() {
                Ok(t) => ProtoItem::Target(t),
                Err(e) => ProtoItem::Invalid { error: e.to_string(), bytes: v.record_len() as u64 },
            },
            ProtoRecord::Invalid { error, bytes } => ProtoItem::Invalid { error, bytes },
            ProtoRecord::TooLarge { label, bytes } => ProtoItem::TooLarge { label, bytes },
        }
    }
}

impl TargetView<'_> {
    /// Length of the record this view was decoded from, in bytes.
    pub fn record_len(&self) -> usize {
        self.len
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum St {
    /// Reading a length prefix (`buf` holds its first bytes when it was split).
    Len,
    /// Collecting a record of `len` bytes into `buf`.
    Body { len: usize },
    /// Skipping a too-large record: `remaining` bytes still to skip; `buf` holds its head.
    Drop { remaining: u64, total: u64 },
    /// A length prefix was not a varint: the framing is lost, the rest of the stream is ignored.
    Broken,
}

/// Incremental `streamed_proto` framer and decoder: feed stdout chunks as they arrive (any split), get records.
#[derive(Debug, Clone)]
pub struct StreamedProtoReader {
    max_record: usize,
    offset: u64,
    st: St,
    buf: Vec<u8>,
    targets: u64,
    invalid: u64,
    too_large: u64,
    ignored: u64,
}

/// After a record, a buffer whose capacity grew beyond this is released (steady memory stays small).
const KEEP_CAPACITY: usize = 1 << 20;

impl StreamedProtoReader {
    /// A reader that decodes records up to `max_record` bytes.
    pub fn new(max_record: usize) -> Self {
        StreamedProtoReader {
            max_record,
            offset: 0,
            st: St::Len,
            buf: Vec::new(),
            targets: 0,
            invalid: 0,
            too_large: 0,
            ignored: 0,
        }
    }

    /// [`NATIVE_MAX_RECORD`].
    pub fn native() -> Self {
        Self::new(NATIVE_MAX_RECORD)
    }

    /// Bytes fed so far.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Records decoded as targets so far.
    pub fn targets(&self) -> u64 {
        self.targets
    }

    /// Records reported as [`ProtoRecord::Invalid`] so far.
    pub fn invalid(&self) -> u64 {
        self.invalid
    }

    /// Records reported as [`ProtoRecord::TooLarge`] so far.
    pub fn too_large(&self) -> u64 {
        self.too_large
    }

    /// Bytes ignored after the framing was lost (a length prefix that is not a varint).
    pub fn ignored_bytes(&self) -> u64 {
        self.ignored
    }

    /// Whether the framing was lost (the rest of the stream is ignored).
    pub fn is_broken(&self) -> bool {
        self.st == St::Broken
    }

    /// Feeds the next chunk; owned items are appended to `out` in stream order.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<ProtoItem>) {
        self.feed_views(bytes, &mut |r| out.push(ProtoItem::from_record(r)));
    }

    /// End of stream: a partial record (or length prefix) left over is reported as [`ProtoItem::Invalid`].
    pub fn finish(&mut self, out: &mut Vec<ProtoItem>) {
        self.finish_views(&mut |r| out.push(ProtoItem::from_record(r)));
    }

    /// Feeds the next chunk; each record is passed to `f` as a borrowed [`ProtoRecord`] (no allocation for records
    /// that lie inside one chunk).
    pub fn feed_views(&mut self, bytes: &[u8], f: &mut dyn FnMut(ProtoRecord<'_>)) {
        self.offset = self.offset.saturating_add(bytes.len() as u64);
        let mut rest = bytes;
        while !rest.is_empty() {
            match self.st {
                St::Broken => {
                    self.ignored = self.ignored.saturating_add(rest.len() as u64);
                    return;
                }
                St::Len if self.buf.is_empty() => {
                    // Fast path: whole records straight from the chunk.
                    match varint_prefix(rest) {
                        Ok((len, n)) => {
                            rest = rest.get(n..).unwrap_or(&[]);
                            match usize::try_from(len).ok().filter(|&l| l <= self.max_record) {
                                Some(len) => match rest.split_at_checked(len) {
                                    Some((rec, after)) => {
                                        self.emit(rec, f);
                                        rest = after;
                                    }
                                    None => {
                                        self.buf.extend_from_slice(rest);
                                        self.st = St::Body { len };
                                        return;
                                    }
                                },
                                None => self.st = St::Drop { remaining: len, total: len },
                            }
                        }
                        Err(Bad::Truncated) => {
                            self.buf.extend_from_slice(rest);
                            return;
                        }
                        // `rest` (bad prefix included) is counted by the `Broken` arm next.
                        Err(_) => self.broken(0, f),
                    }
                }
                St::Len => {
                    // A split length prefix: complete it byte by byte (at most 10 bytes).
                    let Some((&b, after)) = rest.split_first() else { return };
                    rest = after;
                    self.buf.push(b);
                    match varint_prefix(&self.buf) {
                        Ok((len, _)) => {
                            self.buf.clear();
                            self.st = match usize::try_from(len).ok().filter(|&l| l <= self.max_record) {
                                Some(0) => {
                                    self.emit(&[], f);
                                    St::Len
                                }
                                Some(len) => St::Body { len },
                                None => St::Drop { remaining: len, total: len },
                            };
                        }
                        Err(Bad::Truncated) => {}
                        Err(_) => {
                            let prefix = self.buf.len();
                            self.buf.clear();
                            self.broken(prefix, f);
                        }
                    }
                }
                St::Body { len } => {
                    let need = len.saturating_sub(self.buf.len());
                    let (part, after) = rest.split_at_checked(need).unwrap_or((rest, &[]));
                    self.buf.extend_from_slice(part);
                    rest = after;
                    if self.buf.len() >= len {
                        let rec = std::mem::take(&mut self.buf);
                        self.emit(&rec, f);
                        self.buf = rec;
                        self.reset_buf();
                        self.st = St::Len;
                    }
                }
                St::Drop { remaining, total } => {
                    let take = usize::try_from(remaining).map_or(rest.len(), |r| r.min(rest.len()));
                    let (part, after) = rest.split_at_checked(take).unwrap_or((rest, &[]));
                    let room = LABEL_HEAD_BYTES.saturating_sub(self.buf.len());
                    self.buf.extend_from_slice(part.get(..room.min(part.len())).unwrap_or(&[]));
                    rest = after;
                    let remaining = remaining.saturating_sub(take as u64);
                    if remaining == 0 {
                        let label = peek_label(&self.buf);
                        self.buf.clear();
                        self.st = St::Len;
                        self.too_large += 1;
                        f(ProtoRecord::TooLarge { label, bytes: total });
                    } else {
                        self.st = St::Drop { remaining, total };
                    }
                }
            }
        }
    }

    /// End of stream for [`Self::feed_views`].
    pub fn finish_views(&mut self, f: &mut dyn FnMut(ProtoRecord<'_>)) {
        let pending = match &self.st {
            St::Len => self.buf.len() as u64,
            St::Body { .. } => self.buf.len() as u64,
            St::Drop { remaining, total } => total.saturating_sub(*remaining),
            St::Broken => 0,
        };
        if pending > 0 {
            self.invalid += 1;
            f(ProtoRecord::Invalid { error: "streamed_proto stream ends inside a record".to_string(), bytes: pending });
        }
        self.buf = Vec::new();
        if self.st != St::Broken {
            self.st = St::Len;
        }
    }

    /// Framing lost. `consumed`: bytes of the bad prefix already taken out of the chunk (a split prefix); the rest of
    /// the chunk is counted by the `Broken` arm of [`Self::feed_views`] (counting it here too doubled the count).
    fn broken(&mut self, consumed: usize, f: &mut dyn FnMut(ProtoRecord<'_>)) {
        self.st = St::Broken;
        self.invalid += 1;
        self.ignored = self.ignored.saturating_add(consumed as u64);
        f(ProtoRecord::Invalid { error: "streamed_proto length prefix is not a varint".to_string(), bytes: 0 });
    }

    fn reset_buf(&mut self) {
        self.buf.clear();
        if self.buf.capacity() > KEEP_CAPACITY {
            self.buf = Vec::new();
        }
    }

    fn emit(&mut self, rec: &[u8], f: &mut dyn FnMut(ProtoRecord<'_>)) {
        match decode_target_view(rec) {
            Ok(v) => {
                self.targets += 1;
                f(ProtoRecord::Target(v));
            }
            Err(e) => {
                self.invalid += 1;
                f(ProtoRecord::Invalid { error: e.to_string(), bytes: rec.len() as u64 });
            }
        }
    }
}

/// Decodes a whole `streamed_proto` output (e.g. a captured stdout); a trailing partial record is reported as
/// [`ProtoItem::Invalid`].
pub fn parse_streamed_proto(stream: &[u8]) -> Vec<ProtoItem> {
    let mut r = StreamedProtoReader::native();
    let mut out = Vec::new();
    r.feed(stream, &mut out);
    r.finish(&mut out);
    out
}

#[cfg(test)]
mod tests;
