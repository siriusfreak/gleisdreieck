//! `From` impls between the wire types and the internal gd-index / gd-runtest / gd-bep / gd-core types
//! (docs/DESIGN-v3-daemon.md §4.10), in both directions, so a field change in an internal crate cannot silently change
//! the protocol (it breaks the build here instead).
//!
//! Every conversion is total. Wire → internal maps the `Unknown` catch-all of an enum to the internal value that
//! makes the fewest claims: `ResolutionWire::Unknown` → `Resolution::Unknown`, `DirStateWire::Unknown` →
//! `DirState::Unknown`, `EdgeKindWire::Unknown` → `EdgeKind::Other`, `TreeKindWire::Unknown` → `TreeKind::Other`,
//! `CompletionKindWire::Unknown` → `CompletionKind::Target`, `CompleteModeWire::Unknown` → `CompleteMode::Labels`,
//! `KindFilterWire::Unknown` → `KindFilter::Any`, `SeverityWire::Unknown` → `Severity::Info`; an unknown language name
//! → `Lang::Other`, an unknown summary source → `IndexSource::Query`. The daemon answers `BadParams` for unknown
//! request enums **before** converting (§4.11); these fallbacks only matter for replies from a newer peer.

use crate::types::*;
use gd_bep::diagnostics::BuildDiag;
use gd_bep::junit::{Failure, TestCase, TestSuite};
use gd_core::Severity;
use gd_index::{
    CompleteMode, Completion, CompletionKind, Completions, DirState, EdgeKind, EdgeMask, EdgeRow, IndexSource,
    KindFilter, Lang, NodeKey, Owners, Page as IndexPage, PageReq as IndexPageReq, Resolution, SearchFilter, SearchHit,
    TargetBrief, TargetFlags, TargetSummary, TreeFilter, TreeKind, TreeNode,
};
use gd_runtest::configs::ConfigSpec;

// ------------------------------------------------------------------------------------------------ scalars

/// Wire name of a language (`gd_index::Lang` variant name).
pub fn lang_name(l: Lang) -> &'static str {
    match l {
        Lang::Java => "Java",
        Lang::Kotlin => "Kotlin",
        Lang::Scala => "Scala",
        Lang::Python => "Python",
        Lang::Go => "Go",
        Lang::Cc => "Cc",
        Lang::Proto => "Proto",
        Lang::Shell => "Shell",
        Lang::Other => "Other",
    }
}

/// The language of a wire name (unknown → `Lang::Other`).
pub fn lang_of(name: &str) -> Lang {
    match name {
        "Java" => Lang::Java,
        "Kotlin" => Lang::Kotlin,
        "Scala" => Lang::Scala,
        "Python" => Lang::Python,
        "Go" => Lang::Go,
        "Cc" => Lang::Cc,
        "Proto" => Lang::Proto,
        "Shell" => Lang::Shell,
        _ => Lang::Other,
    }
}

/// Wire name of a summary source (`query` | `aspect`).
pub fn source_name(s: IndexSource) -> &'static str {
    match s {
        IndexSource::Query => "query",
        IndexSource::Aspect => "aspect",
    }
}

/// The summary source of a wire name (unknown → `Query`).
pub fn source_of(name: &str) -> IndexSource {
    if name == "aspect" { IndexSource::Aspect } else { IndexSource::Query }
}

impl From<Severity> for SeverityWire {
    fn from(s: Severity) -> Self {
        match s {
            Severity::Error => SeverityWire::Error,
            Severity::Warning => SeverityWire::Warning,
            Severity::Info => SeverityWire::Info,
            Severity::Hint => SeverityWire::Hint,
        }
    }
}

impl From<SeverityWire> for Severity {
    fn from(s: SeverityWire) -> Self {
        match s {
            SeverityWire::Error => Severity::Error,
            SeverityWire::Warning => Severity::Warning,
            SeverityWire::Info | SeverityWire::Unknown => Severity::Info,
            SeverityWire::Hint => Severity::Hint,
        }
    }
}

// ------------------------------------------------------------------------------------------------ index types

impl From<TargetBrief> for TargetBriefWire {
    fn from(t: TargetBrief) -> Self {
        TargetBriefWire { label: t.label, kind: t.kind, flags: t.flags.0, build_file: t.build_file, line: t.line }
    }
}

impl From<TargetBriefWire> for TargetBrief {
    fn from(t: TargetBriefWire) -> Self {
        TargetBrief {
            label: t.label,
            kind: t.kind,
            flags: TargetFlags(t.flags),
            build_file: t.build_file,
            line: t.line,
        }
    }
}

impl From<TargetSummary> for TargetSummaryWire {
    fn from(t: TargetSummary) -> Self {
        TargetSummaryWire {
            label: t.label,
            kind: t.kind,
            is_test: t.is_test,
            is_executable: t.is_executable,
            tags: t.tags,
            langs: t.langs.into_iter().map(|l| lang_name(l).to_string()).collect(),
            srcs: t.srcs,
            main_class: t.main_class,
            test_class: t.test_class,
            main_file: t.main_file,
            build_file: t.build_file,
            build_line: t.build_line,
            external: t.external,
            source: source_name(t.source).to_string(),
        }
    }
}

impl From<TargetSummaryWire> for TargetSummary {
    fn from(t: TargetSummaryWire) -> Self {
        TargetSummary {
            label: t.label,
            kind: t.kind,
            is_test: t.is_test,
            is_executable: t.is_executable,
            tags: t.tags,
            langs: t.langs.iter().map(|l| lang_of(l)).collect(),
            srcs: t.srcs,
            main_class: t.main_class,
            test_class: t.test_class,
            main_file: t.main_file,
            build_file: t.build_file,
            build_line: t.build_line,
            external: t.external,
            source: source_of(&t.source),
        }
    }
}

impl From<Resolution> for ResolutionWire {
    fn from(r: Resolution) -> Self {
        match r {
            Resolution::Target { kind, flags } => ResolutionWire::Target { kind, flags: flags.0 },
            Resolution::File => ResolutionWire::File,
            Resolution::Output => ResolutionWire::Output,
            Resolution::Package => ResolutionWire::Package,
            Resolution::Missing => ResolutionWire::Missing,
            Resolution::Unknown => ResolutionWire::Unknown,
        }
    }
}

impl From<ResolutionWire> for Resolution {
    fn from(r: ResolutionWire) -> Self {
        match r {
            ResolutionWire::Target { kind, flags } => Resolution::Target { kind, flags: TargetFlags(flags) },
            ResolutionWire::File => Resolution::File,
            ResolutionWire::Output => Resolution::Output,
            ResolutionWire::Package => Resolution::Package,
            ResolutionWire::Missing => Resolution::Missing,
            ResolutionWire::Unknown => Resolution::Unknown,
        }
    }
}

impl From<DirState> for DirStateWire {
    fn from(d: DirState) -> Self {
        match d {
            DirState::Package { build_file } => DirStateWire::Package { build_file },
            DirState::Dir { has_packages_below } => DirStateWire::Dir { has_packages_below },
            DirState::Missing => DirStateWire::Missing,
            DirState::Unknown => DirStateWire::Unknown,
        }
    }
}

impl From<DirStateWire> for DirState {
    fn from(d: DirStateWire) -> Self {
        match d {
            DirStateWire::Package { build_file } => DirState::Package { build_file },
            DirStateWire::Dir { has_packages_below } => DirState::Dir { has_packages_below },
            DirStateWire::Missing => DirState::Missing,
            DirStateWire::Unknown => DirState::Unknown,
        }
    }
}

impl From<Owners> for OwnersWire {
    fn from(o: Owners) -> Self {
        OwnersWire {
            path: o.path,
            direct: o.direct.into_iter().map(Into::into).collect(),
            executables: o.executables.into_iter().map(Into::into).collect(),
            in_scope: o.in_scope,
            analysed: o.analysed,
        }
    }
}

impl From<OwnersWire> for Owners {
    fn from(o: OwnersWire) -> Self {
        Owners {
            path: o.path,
            direct: o.direct.into_iter().map(Into::into).collect(),
            executables: o.executables.into_iter().map(Into::into).collect(),
            in_scope: o.in_scope,
            analysed: o.analysed,
        }
    }
}

impl From<CompletionKind> for CompletionKindWire {
    fn from(k: CompletionKind) -> Self {
        match k {
            CompletionKind::Target => CompletionKindWire::Target,
            CompletionKind::Package => CompletionKindWire::Package,
            CompletionKind::Directory => CompletionKindWire::Directory,
            CompletionKind::Repo => CompletionKindWire::Repo,
            CompletionKind::BzlFile => CompletionKindWire::BzlFile,
        }
    }
}

impl From<CompletionKindWire> for CompletionKind {
    fn from(k: CompletionKindWire) -> Self {
        match k {
            CompletionKindWire::Target | CompletionKindWire::Unknown => CompletionKind::Target,
            CompletionKindWire::Package => CompletionKind::Package,
            CompletionKindWire::Directory => CompletionKind::Directory,
            CompletionKindWire::Repo => CompletionKind::Repo,
            CompletionKindWire::BzlFile => CompletionKind::BzlFile,
        }
    }
}

impl From<Completion> for CompletionWire {
    fn from(c: Completion) -> Self {
        CompletionWire { text: c.text, kind: c.kind.into(), detail: c.detail }
    }
}

impl From<CompletionWire> for Completion {
    fn from(c: CompletionWire) -> Self {
        Completion { text: c.text, kind: c.kind.into(), detail: c.detail }
    }
}

impl From<Completions> for CompletionsWire {
    fn from(c: Completions) -> Self {
        CompletionsWire { items: c.items.into_iter().map(Into::into).collect(), complete: c.complete }
    }
}

impl From<CompletionsWire> for Completions {
    fn from(c: CompletionsWire) -> Self {
        Completions { items: c.items.into_iter().map(Into::into).collect(), complete: c.complete }
    }
}

impl From<CompleteMode> for CompleteModeWire {
    fn from(m: CompleteMode) -> Self {
        match m {
            CompleteMode::Labels => CompleteModeWire::Labels,
            CompleteMode::Packages => CompleteModeWire::Packages,
            CompleteMode::Directories => CompleteModeWire::Directories,
            CompleteMode::Bzl => CompleteModeWire::Bzl,
        }
    }
}

impl From<CompleteModeWire> for CompleteMode {
    fn from(m: CompleteModeWire) -> Self {
        match m {
            CompleteModeWire::Labels | CompleteModeWire::Unknown => CompleteMode::Labels,
            CompleteModeWire::Packages => CompleteMode::Packages,
            CompleteModeWire::Directories => CompleteMode::Directories,
            CompleteModeWire::Bzl => CompleteMode::Bzl,
        }
    }
}

impl From<KindFilter> for KindFilterWire {
    fn from(k: KindFilter) -> Self {
        match k {
            KindFilter::Any => KindFilterWire::Any,
            KindFilter::Test => KindFilterWire::Test,
            KindFilter::Executable => KindFilterWire::Executable,
            KindFilter::Runnable => KindFilterWire::Runnable,
            KindFilter::Kind(kind) => KindFilterWire::Kind { kind },
        }
    }
}

impl From<KindFilterWire> for KindFilter {
    fn from(k: KindFilterWire) -> Self {
        match k {
            KindFilterWire::Any | KindFilterWire::Unknown => KindFilter::Any,
            KindFilterWire::Test => KindFilter::Test,
            KindFilterWire::Executable => KindFilter::Executable,
            KindFilterWire::Runnable => KindFilter::Runnable,
            KindFilterWire::Kind { kind } => KindFilter::Kind(kind),
        }
    }
}

impl From<SearchFilter> for SearchFilterWire {
    fn from(f: SearchFilter) -> Self {
        SearchFilterWire { kind: f.kind.into(), repo: f.repo, in_scope_only: f.in_scope_only }
    }
}

impl From<SearchFilterWire> for SearchFilter {
    fn from(f: SearchFilterWire) -> Self {
        SearchFilter { kind: f.kind.into(), repo: f.repo, in_scope_only: f.in_scope_only }
    }
}

impl From<SearchHit> for SearchHitWire {
    fn from(h: SearchHit) -> Self {
        SearchHitWire { target: h.target.into(), score: h.score, matched: h.matched }
    }
}

impl From<SearchHitWire> for SearchHit {
    fn from(h: SearchHitWire) -> Self {
        SearchHit { target: h.target.into(), score: h.score, matched: h.matched }
    }
}

impl From<TreeKind> for TreeKindWire {
    fn from(k: TreeKind) -> Self {
        match k {
            TreeKind::Repo => TreeKindWire::Repo,
            TreeKind::Dir => TreeKindWire::Dir,
            TreeKind::Package => TreeKindWire::Package,
            TreeKind::Test => TreeKindWire::Test,
            TreeKind::Binary => TreeKindWire::Binary,
            TreeKind::Other => TreeKindWire::Other,
            TreeKind::More => TreeKindWire::More,
        }
    }
}

impl From<TreeKindWire> for TreeKind {
    fn from(k: TreeKindWire) -> Self {
        match k {
            TreeKindWire::Repo => TreeKind::Repo,
            TreeKindWire::Dir => TreeKind::Dir,
            TreeKindWire::Package => TreeKind::Package,
            TreeKindWire::Test => TreeKind::Test,
            TreeKindWire::Binary => TreeKind::Binary,
            TreeKindWire::Other | TreeKindWire::Unknown => TreeKind::Other,
            TreeKindWire::More => TreeKind::More,
        }
    }
}

impl From<TreeNode> for TreeNodeWire {
    fn from(n: TreeNode) -> Self {
        TreeNodeWire {
            key: n.key.0,
            label: n.label,
            kind: n.kind.into(),
            expandable: n.expandable,
            count: n.count,
            flags: n.flags.0,
        }
    }
}

impl From<TreeNodeWire> for TreeNode {
    fn from(n: TreeNodeWire) -> Self {
        TreeNode {
            key: NodeKey(n.key),
            label: n.label,
            kind: n.kind.into(),
            expandable: n.expandable,
            count: n.count,
            flags: TargetFlags(n.flags),
        }
    }
}

impl From<TreeFilter> for TreeFilterWire {
    fn from(f: TreeFilter) -> Self {
        TreeFilterWire { kind: f.kind.into(), scope_only: f.scope_only }
    }
}

impl From<TreeFilterWire> for TreeFilter {
    fn from(f: TreeFilterWire) -> Self {
        TreeFilter { kind: f.kind.into(), scope_only: f.scope_only }
    }
}

impl From<IndexPageReq> for PageReq {
    fn from(p: IndexPageReq) -> Self {
        PageReq { cursor: p.cursor, limit: p.limit }
    }
}

impl From<PageReq> for IndexPageReq {
    fn from(p: PageReq) -> Self {
        IndexPageReq { cursor: p.cursor, limit: p.limit }
    }
}

impl<T, U: From<T>> From<IndexPage<T>> for Page<U> {
    fn from(p: IndexPage<T>) -> Self {
        Page {
            items: p.items.into_iter().map(U::from).collect(),
            next: p.next,
            total: p.total,
            generation: p.generation,
            restarted: p.restarted,
            truncated: p.truncated,
        }
    }
}

impl<T, U: From<T>> From<Page<T>> for IndexPage<U> {
    fn from(p: Page<T>) -> Self {
        IndexPage {
            items: p.items.into_iter().map(U::from).collect(),
            next: p.next,
            total: p.total,
            generation: p.generation,
            restarted: p.restarted,
            truncated: p.truncated,
        }
    }
}

impl From<EdgeKind> for EdgeKindWire {
    fn from(k: EdgeKind) -> Self {
        match k {
            EdgeKind::Compile => EdgeKindWire::Compile,
            EdgeKind::Runtime => EdgeKindWire::Runtime,
            EdgeKind::Data => EdgeKindWire::Data,
            EdgeKind::Exports => EdgeKindWire::Exports,
            EdgeKind::Other => EdgeKindWire::Other,
        }
    }
}

impl From<EdgeKindWire> for EdgeKind {
    fn from(k: EdgeKindWire) -> Self {
        match k {
            EdgeKindWire::Compile => EdgeKind::Compile,
            EdgeKindWire::Runtime => EdgeKind::Runtime,
            EdgeKindWire::Data => EdgeKind::Data,
            EdgeKindWire::Exports => EdgeKind::Exports,
            EdgeKindWire::Other | EdgeKindWire::Unknown => EdgeKind::Other,
        }
    }
}

impl From<EdgeRow> for EdgeRowWire {
    fn from(r: EdgeRow) -> Self {
        EdgeRowWire { from: r.from, to: r.to, depth: r.depth, kind: r.kind.into() }
    }
}

impl From<EdgeRowWire> for EdgeRow {
    fn from(r: EdgeRowWire) -> Self {
        EdgeRow { from: r.from, to: r.to, depth: r.depth, kind: r.kind.into() }
    }
}

/// `graph.edges` `kinds` field of an edge mask (`0` = all on the wire).
pub fn edge_mask_wire(m: EdgeMask) -> u8 {
    if m.0 & EdgeMask::ALL.0 == EdgeMask::ALL.0 { 0 } else { m.0 }
}

/// The edge mask of a `graph.edges` `kinds` field (`0` = all; unknown bits are dropped).
pub fn edge_mask_of(kinds: u8) -> EdgeMask {
    if kinds == 0 { EdgeMask::ALL } else { EdgeMask(kinds & EdgeMask::ALL.0) }
}

// ------------------------------------------------------------------------------------------------ runs and tests

impl From<ConfigSpec> for ConfigSpecWire {
    fn from(c: ConfigSpec) -> Self {
        ConfigSpecWire { id: c.id, name: c.name, args: c.args, test: c.test, plugin_tests: c.plugin_tests }
    }
}

impl From<ConfigSpecWire> for ConfigSpec {
    fn from(c: ConfigSpecWire) -> Self {
        ConfigSpec { id: c.id, name: c.name, args: c.args, test: c.test, plugin_tests: c.plugin_tests }
    }
}

impl From<Failure> for FailureWire {
    fn from(f: Failure) -> Self {
        FailureWire { message: f.message, kind: f.kind, details: f.details, is_error: f.is_error }
    }
}

impl From<FailureWire> for Failure {
    fn from(f: FailureWire) -> Self {
        Failure { message: f.message, kind: f.kind, details: f.details, is_error: f.is_error }
    }
}

impl From<TestCase> for TestCaseWire {
    fn from(c: TestCase) -> Self {
        TestCaseWire {
            name: c.name,
            class_name: c.class_name,
            time_s: c.time_s,
            failure: c.failure.map(Into::into),
            skipped: c.skipped,
            stdout: c.stdout,
            file: c.file,
            line: c.line,
        }
    }
}

impl From<TestCaseWire> for TestCase {
    fn from(c: TestCaseWire) -> Self {
        TestCase {
            name: c.name,
            class_name: c.class_name,
            time_s: c.time_s,
            failure: c.failure.map(Into::into),
            skipped: c.skipped,
            stdout: c.stdout,
            file: c.file,
            line: c.line,
        }
    }
}

impl From<TestSuite> for TestSuiteWire {
    fn from(s: TestSuite) -> Self {
        TestSuiteWire {
            name: s.name,
            cases: s.cases.into_iter().map(Into::into).collect(),
            suites: s.suites.into_iter().map(Into::into).collect(),
            time_s: s.time_s,
        }
    }
}

impl From<TestSuiteWire> for TestSuite {
    fn from(s: TestSuiteWire) -> Self {
        TestSuite {
            name: s.name,
            cases: s.cases.into_iter().map(Into::into).collect(),
            suites: s.suites.into_iter().map(Into::into).collect(),
            time_s: s.time_s,
        }
    }
}

/// Wire copy of the top-level suites `gd_bep::junit::parse` returns.
pub fn suites_wire(suites: Vec<TestSuite>) -> SuitesWire {
    suites.into_iter().map(Into::into).collect()
}

/// The `gd_bep::junit` suites of a wire copy.
pub fn suites_of(suites: SuitesWire) -> Vec<TestSuite> {
    suites.into_iter().map(Into::into).collect()
}

impl From<BuildDiag> for BuildDiagWire {
    fn from(d: BuildDiag) -> Self {
        BuildDiagWire {
            path: d.path,
            line: d.line,
            column: d.column,
            severity: d.severity.into(),
            message: d.message,
            label: d.label,
        }
    }
}

impl From<BuildDiagWire> for BuildDiag {
    fn from(d: BuildDiagWire) -> Self {
        BuildDiag {
            path: d.path,
            line: d.line,
            column: d.column,
            severity: d.severity.into(),
            message: d.message,
            label: d.label,
        }
    }
}
