//! Serde lint (docs/DESIGN-v3-daemon.md §4.11): every wire type follows the compatibility rules. Two layers:
//! a source scan of the wire-type modules (catches new types automatically) and a behavioural check of every type
//! (registry below; kept equal to the scan, so a new type must be registered).

use crate::ensure::{EnsureCode, EnsureLine};
use crate::events::*;
use crate::methods::*;
use crate::types::*;
use crate::{ErrorCode, ProtoVersion, RpcError};
use std::collections::BTreeSet;

/// Wire-type sources (name, text).
const SOURCES: &[(&str, &str)] = &[
    ("lib.rs", include_str!("../lib.rs")),
    ("types.rs", include_str!("../types.rs")),
    ("events.rs", include_str!("../events.rs")),
    ("methods.rs", include_str!("../methods.rs")),
    ("ensure.rs", include_str!("../ensure.rs")),
];

/// Envelopes: `m`/`p` of a request are required by design (a request without a method is not a request).
const ENVELOPES: &[&str] = &["WireRequest", "WireResponse"];

#[derive(Debug, Default)]
struct Scan {
    structs: BTreeSet<String>,
    string_enums: BTreeSet<String>,
    tagged_enums: BTreeSet<String>,
    problems: Vec<String>,
}

fn item_name(line: &str) -> String {
    let rest = line.trim_start_matches("pub ").trim_start_matches("struct ").trim_start_matches("enum ");
    rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()
}

fn scan() -> Scan {
    scan_sources(SOURCES)
}

fn scan_sources(sources: &[(&str, &str)]) -> Scan {
    let mut s = Scan::default();
    for (file, text) in sources {
        for l in text.lines().map(str::trim_start).filter(|l| l.starts_with("#[")) {
            if l.contains("deny_unknown_fields") || l.contains("untagged") {
                s.problems.push(format!("{file}: forbidden attribute {l}"));
            }
        }
        let lines: Vec<&str> = text.lines().collect();
        let mut attrs: Vec<&str> = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i];
            let t = line.trim_start();
            if line.starts_with("#[") {
                attrs.push(line);
                i += 1;
                continue;
            }
            if line.starts_with("///") || line.starts_with("//") {
                i += 1;
                continue;
            }
            let is_struct = line.starts_with("pub struct ");
            let is_enum = line.starts_with("pub enum ");
            let de = attrs.iter().any(|a| a.starts_with("#[derive") && a.contains("Deserialize"));
            if (is_struct || is_enum) && de {
                let name = item_name(line);
                let has = |x: &str| attrs.iter().any(|a| a.contains(x));
                if is_struct {
                    s.structs.insert(name.clone());
                    if !line.trim_end().ends_with(';')
                        && !has("serde(default")
                        && !has("serde(transparent)")
                        && !ENVELOPES.contains(&name.as_str())
                    {
                        s.problems.push(format!("{file}: struct {name} lacks #[serde(default)]"));
                    }
                } else {
                    // Enum body up to the closing brace at column 0.
                    let mut body = Vec::new();
                    let mut j = i + 1;
                    while j < lines.len() && lines[j] != "}" {
                        body.push(lines[j]);
                        j += 1;
                    }
                    let other_ok = body.windows(3).any(|w| {
                        w[2].trim() == "Unknown,"
                            && (w[1].trim() == "#[serde(other)]" || w[0].trim() == "#[serde(other)]")
                    });
                    if !other_ok {
                        s.problems.push(format!("{file}: enum {name} lacks `#[serde(other)] Unknown`"));
                    }
                    if has(r#"serde(tag = "t")"#) {
                        s.tagged_enums.insert(name.clone());
                        // Every struct-variant field carries #[serde(default)] (fields of newer variants may be
                        // missing from older peers).
                        for (k, l) in body.iter().enumerate() {
                            let is_field = l.starts_with("        ")
                                && !l.starts_with("         ")
                                && !l.trim_start().starts_with("//")
                                && !l.trim_start().starts_with("#[")
                                && l.contains(':')
                                && l.trim_end().ends_with(',');
                            if !is_field {
                                continue;
                            }
                            let mut ok = false;
                            let mut b = k;
                            while b > 0 {
                                b -= 1;
                                let prev = body[b].trim_start();
                                if prev.starts_with("#[serde(default)]") {
                                    ok = true;
                                }
                                if !(prev.starts_with("#[") || prev.starts_with("///")) {
                                    break;
                                }
                            }
                            if !ok {
                                s.problems
                                    .push(format!("{file}: {name}: field `{}` lacks #[serde(default)]", l.trim()));
                            }
                        }
                    } else if has("rename_all") {
                        s.string_enums.insert(name.clone());
                        if body.iter().any(|l| {
                            let l = l.trim();
                            !l.starts_with("//") && !l.starts_with("#[") && (l.contains('{') || l.contains('('))
                        }) {
                            s.problems.push(format!("{file}: string enum {name} has data variants"));
                        }
                    } else {
                        s.problems.push(format!("{file}: enum {name} is neither a string enum nor tagged \"t\""));
                    }
                }
            }
            if !t.is_empty() {
                attrs.clear();
            }
            i += 1;
        }
    }
    s
}

#[test]
fn source_scan_detects_violations() {
    let bad = r#"
#[derive(Serialize, Deserialize)]
pub struct NoDefault {
    pub a: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Strict {
    pub a: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoOther {
    A,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum FieldNoDefault {
    A {
        /// doc
        x: u32,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize)]
pub enum External {
    A(u32),
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StringWithData {
    A(u32),
    #[serde(other)]
    Unknown,
}

#[derive(Serialize)]
pub struct SerializeOnly {
    pub a: u32,
}
"#;
    let s = scan_sources(&[("bad.rs", bad)]);
    let p = s.problems.join("\n");
    for needle in [
        "struct NoDefault lacks",
        "deny_unknown_fields",
        "enum NoOther lacks",
        "FieldNoDefault: field `x: u32,` lacks",
        "enum External is neither",
        "string enum StringWithData has data variants",
    ] {
        assert!(p.contains(needle), "missing `{needle}` in:\n{p}");
    }
    assert!(!p.contains("SerializeOnly"));
    assert_eq!(s.problems.len(), 6, "{p}");
}

#[test]
fn source_scan_finds_no_violations() {
    let s = scan();
    assert!(s.problems.is_empty(), "serde rule violations (§4.11):\n{}", s.problems.join("\n"));
    assert!(s.structs.len() > 90, "scan found too few structs: {}", s.structs.len());
    assert!(s.string_enums.len() >= 20 && s.tagged_enums.len() >= 12);
}

/// Every struct decodes from `{}` (all fields defaultable) and from an object with only unknown fields.
macro_rules! structs {
    ($($t:ty),* $(,)?) => {{
        let mut names = BTreeSet::new();
        $(
            let name = stringify!($t).split('<').next().unwrap().trim().to_string();
            let v: $t = serde_json::from_str("{}").unwrap_or_else(|e| panic!("{name} from {{}}: {e}"));
            let _ = v;
            let v: $t = serde_json::from_str(r#"{"zz_future": {"x": [1, 2]}, "zz_other": null}"#)
                .unwrap_or_else(|e| panic!("{name} with unknown fields: {e}"));
            let _ = v;
            names.insert(name);
        )*
        names
    }};
}

/// Every string enum maps an unknown string to `Unknown`.
macro_rules! string_enums {
    ($($t:ident),* $(,)?) => {{
        let mut names = BTreeSet::new();
        $(
            let v: $t = serde_json::from_str(r#""zz_future_variant""#).unwrap();
            assert!(matches!(v, $t::Unknown), "{}: {v:?}", stringify!($t));
            names.insert(stringify!($t).to_string());
        )*
        names
    }};
}

/// Every tagged enum maps an unknown tag (with arbitrary fields) to `Unknown`.
macro_rules! tagged_enums {
    ($($t:ident),* $(,)?) => {{
        let mut names = BTreeSet::new();
        $(
            let v: $t = serde_json::from_str(r#"{"t":"ZzFuture","done":"x","nested":{"t":"Q"}}"#).unwrap();
            assert!(matches!(v, $t::Unknown), "{}: {v:?}", stringify!($t));
            let v: $t = serde_json::from_str(r#"{"t":"ZzFuture"}"#).unwrap();
            assert!(matches!(v, $t::Unknown), "{}: {v:?}", stringify!($t));
            names.insert(stringify!($t).to_string());
        )*
        names
    }};
}

#[test]
fn every_wire_type_tolerates_unknown_and_missing_fields() {
    let structs = structs![
        ProtoVersion,
        RpcError,
        Hello,
        ClientInfo,
        Resume,
        HelloReply,
        DaemonInfo,
        WireLimits,
        RootOpen,
        Grants,
        WireSettings,
        RootState,
        BazelProgram,
        WorkspaceStatus,
        IndexStats,
        BazelState,
        QobState,
        DaemonHealth,
        ClassLatency,
        JobInfo,
        UiAction,
        FileDiags,
        BuildDiagWire,
        TargetBriefWire,
        TargetSummaryWire,
        TargetWire,
        OwnersWire,
        CompletionWire,
        CompletionsWire,
        SearchFilterWire,
        SearchHitWire,
        TreeNodeWire,
        TreeFilterWire,
        PageReq,
        Page<SearchHitWire>,
        EdgeRowWire,
        BuildFileFacts,
        HintReply,
        FileChange,
        FilesChangedReply,
        QueryResult,
        TextPage,
        ConfigSpecWire,
        RunBepPage,
        TestResultWire,
        TestSuiteWire,
        TestCaseWire,
        FailureWire,
        WriteReport,
        GeneratedFile,
        WrittenFile,
        ScopeSuggestion,
        LspStatusWire,
        EventFrame,
        EventsPoll,
        EventsPage,
        NoParams,
        Pong,
        RootRef,
        RootAliasParams,
        AliasReply,
        CancelParams,
        ShutdownParams,
        LogParams,
        LabelsParams,
        ResolveParams,
        CompleteParams,
        DirsParams,
        PackageTargetsParams,
        PathParams,
        OwnersParams,
        ExecutablesParams,
        SearchParams,
        TreeChildrenParams,
        TreeRevealParams,
        GraphEdgesParams,
        SyncStartParams,
        AnalysisEnableParams,
        AnalysisHintParams,
        FilesChangedParams,
        BuildStartParams,
        BuildStageParams,
        BazelCommandParams,
        BazelQueryParams,
        JobListParams,
        JobRef,
        JobOutputParams,
        RunconfigsListParams,
        ForTargetParams,
        BepPollParams,
        OutputReadParams,
        ModelWriteParams,
        IndexRepoParams,
        DiagnosticsGetParams,
        ScopeSuggestParams,
        RootPathParams,
        LabelsRootParams,
        SelfCheckParams,
        BazelLockHolder,
        BazelInterruptParams,
        EnsureLine,
    ];
    let strings = string_enums![
        ErrorCode,
        ClientKind,
        ShutdownReason,
        JobKind,
        Priority,
        Level,
        DiagSet,
        SeverityWire,
        CompletionKindWire,
        CompleteModeWire,
        TreeKindWire,
        EdgeKindWire,
        DepsMode,
        HintReason,
        ChangeKind,
        Channel,
        QueryOutput,
        ModelFile,
        GraphDir,
        EnsureCode,
    ];
    let tagged = tagged_enums![
        Phase,
        SyncStatusWire,
        Outcome,
        ResolutionWire,
        DirStateWire,
        KindFilterWire,
        SyncMode,
        ReindexScope,
        ScopeFrom,
        RevealTarget,
        Event,
        ChangeScope,
    ];
    // The registry covers exactly what the source scan finds (a new type must be added above).
    let s = scan();
    let scanned: BTreeSet<String> = s.structs.iter().filter(|n| !ENVELOPES.contains(&n.as_str())).cloned().collect();
    assert_eq!(structs, scanned, "struct registry differs from the source scan");
    assert_eq!(strings, s.string_enums, "string enum registry differs from the source scan");
    assert_eq!(tagged, s.tagged_enums, "tagged enum registry differs from the source scan");
}

#[test]
fn tagged_variants_decode_from_the_tag_alone() {
    // A newer peer may omit fields that an older version had (and vice versa): every variant field defaults.
    let p: Phase = serde_json::from_str(r#"{"t":"Indexing"}"#).unwrap();
    assert_eq!(p, Phase::Indexing { done: 0, total: None });
    let e: Event = serde_json::from_str(r#"{"t":"Notify","title":"x"}"#).unwrap();
    assert!(matches!(e, Event::Notify { ref title, ref actions, .. } if title == "x" && actions.is_empty()));
    let r: ResolutionWire = serde_json::from_str(r#"{"t":"Target"}"#).unwrap();
    assert_eq!(r, ResolutionWire::Target { kind: String::new(), flags: 0 });
    let s: SyncMode = serde_json::from_str(r#"{"t":"Reindex"}"#).unwrap();
    assert_eq!(s, SyncMode::Reindex { scope: ReindexScope::All });
    // Unknown nested values inside a known variant.
    let e: Event =
        serde_json::from_str(r#"{"t":"Status","phase":{"t":"Hyperdrive","warp":9},"busy":true,"x":1}"#).unwrap();
    assert!(matches!(e, Event::Status { phase: Phase::Unknown, busy: true, .. }));
    let e: Event = serde_json::from_str(r#"{"t":"JobFinished","kind":"teleport","outcome":{"t":"Exploded"}}"#).unwrap();
    assert!(matches!(e, Event::JobFinished { kind: JobKind::Unknown, outcome: Outcome::Unknown, .. }));
}

#[test]
fn wire_json_shapes() {
    // String enums are snake_case, tagged enums use "t", reserved `gen` keeps its wire name.
    assert_eq!(serde_json::to_string(&ErrorCode::UnknownMethod).unwrap(), r#""unknown_method""#);
    assert_eq!(serde_json::to_string(&Priority::P0Interactive).unwrap(), r#""p0_interactive""#);
    assert_eq!(
        serde_json::to_string(&Phase::Syncing { shard: 1, shards: 2 }).unwrap(),
        r#"{"t":"Syncing","shard":1,"shards":2}"#
    );
    assert_eq!(serde_json::to_string(&Phase::Ready).unwrap(), r#"{"t":"Ready"}"#);
    let p: Page<u32> = Page { generation: 5, ..Default::default() };
    assert!(serde_json::to_string(&p).unwrap().contains(r#""gen":5"#));
    let ev = Event::IndexChanged { generation: 3, scope: ChangeScope::All };
    assert_eq!(serde_json::to_string(&ev).unwrap(), r#"{"t":"IndexChanged","gen":3,"scope":{"t":"All"}}"#);
    // `()` replies are `null`.
    assert_eq!(serde_json::to_string(&()).unwrap(), "null");
}
