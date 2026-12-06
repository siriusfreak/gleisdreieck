//! FROZEN after WP0 (integrator only): `register_plugin!` and every SDK trait impl of §3.12 as one-line delegations.
//! Sub-packages implement the free functions only: `editor::*` (13a-1/13a-2; per-language dispatch in
//! `editor/mod.rs`), `run::*` and `ui::*` (13b), `commands`/`events` handlers (13c).
//!
//! Trait ↔ kind mapping: `Providers` = completion, definition, code-actions; `LanguageFeatures` = formatting,
//! signature-help, document-links, document-highlights, selection-ranges, gutter-actions; others 1:1.

use crate::state::Gleisdreieck;
use crate::{commands, editor, events, run, ui};
use openidea_plugin::details::{Details, Tab};
use openidea_plugin::diagnostics::DiagnosticsProvider;
use openidea_plugin::hover::{Hover, HoverProvider};
use openidea_plugin::indexing::{self, DocumentIndexer, Edges};
use openidea_plugin::language_features::{
    DocumentLink, FormatOptions, GutterAction, Highlight, Injection, Injections, LanguageFeatures, SignatureHelp,
};
use openidea_plugin::providers::{CodeAction, CompletionItem, Document, PrepareRename, Providers, RenameProvider};
use openidea_plugin::search::{SearchPage, SearchProvider};
use openidea_plugin::semantic_tokens::{SemanticToken, SemanticTokens};
use openidea_plugin::syntax::{self, SyntaxProvider};
use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Context, Diagnostic, Error, Event, ExecutionConfigurations, Invocation, Location, McpProvider, Plugin,
    PluginExecutionConfiguration, PluginTestEvent, Position, Range, RunAnything, RunAnythingItem,
    RunConfigurationCompletion, RunConfigurationCompletionItem, TestResults, TextEdit, register_plugin,
};

register_plugin!(
    Gleisdreieck,
    syntax,
    providers,
    hover,
    diagnostics,
    semantic_tokens,
    language_features,
    rename,
    injections,
    indexing,
    views,
    details,
    execution_configurations,
    test_results,
    run_anything,
    run_configuration_completion,
    search,
    mcp
);

impl Plugin for Gleisdreieck {
    fn activate(&mut self, ctx: &Context) -> Result<(), Error> {
        events::activate(self, ctx)
    }
    fn deactivate(&mut self) {
        events::deactivate(self)
    }
    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        commands::route(self, id, ctx, arg)
    }
    fn handle_events(&mut self, evs: &[Event], ctx: &Invocation) {
        events::route(self, evs, ctx)
    }
}

impl SyntaxProvider for Gleisdreieck {
    fn highlights(&mut self, language: &str, text: &str) -> Vec<syntax::Token> {
        editor::highlights(self, language, text)
    }
    fn outline(&mut self, language: &str, text: &str) -> Vec<syntax::Symbol> {
        editor::outline(self, language, text)
    }
    fn folding(&mut self, language: &str, text: &str) -> Vec<syntax::Fold> {
        editor::folding(self, language, text)
    }
}

impl Providers for Gleisdreieck {
    fn completion(&mut self, doc: &Document, at: Position, trigger: Option<&str>) -> Vec<CompletionItem> {
        editor::completion(self, doc, at, trigger)
    }
    fn code_actions(&mut self, doc: &Document, selection: Range) -> Vec<CodeAction> {
        editor::code_actions(self, doc, selection)
    }
    fn resolve_code_action(&mut self, doc: &Document, action: CodeAction) -> Result<CodeAction, Error> {
        editor::resolve_code_action(self, doc, action)
    }
    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        editor::definition(self, doc, at)
    }
}

impl HoverProvider for Gleisdreieck {
    fn hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        editor::hover(self, doc, at)
    }
}

impl DiagnosticsProvider for Gleisdreieck {
    fn diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> {
        editor::diagnostics(self, doc)
    }
}

impl SemanticTokens for Gleisdreieck {
    fn semantic_tokens(&mut self, doc: &Document) -> Vec<SemanticToken> {
        editor::semantic_tokens(self, doc)
    }
}

impl LanguageFeatures for Gleisdreieck {
    fn format(&mut self, doc: &Document, range: Option<Range>, options: FormatOptions) -> Result<Vec<TextEdit>, Error> {
        editor::format::format(self, doc, range, options)
    }
    fn signature_help(&mut self, doc: &Document, at: Position) -> Option<SignatureHelp> {
        editor::signature_help(self, doc, at)
    }
    fn document_highlights(&mut self, doc: &Document, at: Position) -> Vec<Highlight> {
        editor::document_highlights(self, doc, at)
    }
    fn document_links(&mut self, doc: &Document) -> Vec<DocumentLink> {
        editor::document_links(self, doc)
    }
    fn selection_ranges(&mut self, doc: &Document, at: Position) -> Vec<Range> {
        editor::selection_ranges(self, doc, at)
    }
    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        run::gutter::actions(self, doc)
    }
}

impl RenameProvider for Gleisdreieck {
    fn prepare_rename(&mut self, doc: &Document, at: Position) -> Option<PrepareRename> {
        editor::prepare_rename(self, doc, at)
    }
    fn rename(&mut self, doc: &Document, at: Position, new_name: &str) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
        editor::rename(self, doc, at, new_name)
    }
}

impl Injections for Gleisdreieck {
    fn injections(&mut self, doc: &Document) -> Vec<Injection> {
        editor::injections(self, doc)
    }
}

impl DocumentIndexer for Gleisdreieck {
    fn index(&mut self, doc: &indexing::Document) -> Edges {
        editor::index(self, doc)
    }
}

impl Views for Gleisdreieck {
    fn render(&mut self, view: &str, viewport: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> {
        ui::targets::render(self, view, viewport, ctx)
    }
    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        ui::targets::handle(self, view, event, ctx)
    }
}

impl Details for Gleisdreieck {
    fn detail(&mut self, view: &str, key: &str, ctx: &Invocation) -> Result<Vec<Tab>, Error> {
        ui::targets::detail(self, view, key, ctx)
    }
}

impl ExecutionConfigurations for Gleisdreieck {
    fn execution_configurations(&mut self, project_root: &str) -> Vec<PluginExecutionConfiguration> {
        run::configs::execution_configurations(self, project_root)
    }
}

impl TestResults for Gleisdreieck {
    fn parse(&mut self, config: &str, chunk: &str) -> Vec<PluginTestEvent> {
        run::tests::parse(self, config, chunk)
    }
    fn select_tests(&mut self, config: &str, tests: &[Vec<String>]) -> Option<Vec<String>> {
        run::tests::select_tests(self, config, tests)
    }
}

impl RunAnything for Gleisdreieck {
    fn suggest(&mut self, project: &str, prefix: &str, text: &str) -> Vec<RunAnythingItem> {
        run::anything::suggest(self, project, prefix, text)
    }
    fn run(&mut self, project: &str, prefix: &str, line: &str) -> bool {
        run::anything::run(self, project, prefix, line)
    }
}

impl RunConfigurationCompletion for Gleisdreieck {
    fn complete(
        &mut self,
        project: &str,
        config: &str,
        field: &str,
        text: &str,
        caret: u32,
    ) -> Vec<RunConfigurationCompletionItem> {
        run::anything::complete(self, project, config, field, text, caret)
    }
}

impl SearchProvider for Gleisdreieck {
    fn search(&mut self, category: &str, query: &str, limit: u32, ctx: &Invocation) -> Result<SearchPage, Error> {
        ui::search::search(self, category, query, limit, ctx)
    }
}

impl McpProvider for Gleisdreieck {
    fn call(&mut self, tool: &str, arguments: &str, ctx: &Invocation) -> Result<String, Error> {
        ui::mcp::call(self, tool, arguments, ctx)
    }
}
