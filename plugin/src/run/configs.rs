//! `ExecutionConfigurations` export: reads `runconfigs-<h>.json` from plugin-dir or memory, never queries bazel
//! (docs/DESIGN.md §4.4.1; 13b).
//!
//! Called with no window, a 2 s budget and only in trusted projects (verify-run-test-ui §1.4). Every entry is checked
//! with `gd_runtest::configs::is_valid` and dropped when invalid: one invalid entry would make the host discard the
//! whole list (C6). The ids returned are remembered per root ([`Exported`]) so launches use a per-target id only when
//! the IDE actually knows it (§4.4.3).
//!
//! Daemon mode (docs/DESIGN-v3-daemon.md §6.6; WP26): the export serves the same cache file, which the root's tick
//! refreshes in the background ([`on_tick`]: `runconfigs.list` pages collected over ticks, ≤ 1 200 entries, written
//! ≤ 4 MiB) whenever the index generation moved (the daemon's `RunConfigsChanged` follows index commits and MRU
//! changes) or [`invalidate`] was called. Only when the file is missing does the export make one `runconfigs.list`
//! RPC (Export class, ≤ 500 ms). Per-target BEP files are named in the daemon's run directory
//! (`launch::remote_config_bep`), where the daemon reads them for `run.bep_poll`.

use std::collections::BTreeMap;

use crate::daemon::Client;
use crate::daemon::conn::{IpcBudget, meter};
use crate::run::launch::remote::{self, Inflight, Polled};
use crate::state::Gleisdreieck;
use gd_proto::methods as m;
use gd_runtest::configs::{self, ConfigSpec};
use openidea_plugin::{OutputMode, PluginExecutionConfiguration, PluginLaunchConfiguration, PluginRunConfiguration};

/// Largest cache file written (§6.7 "Run-config cache file ≤ 4 MiB").
pub const MAX_FILE_BYTES: usize = 4 << 20;
/// Most entries kept from `runconfigs.list` (S-16: top-k ≤ 1 200).
pub const MAX_REMOTE_CONFIGS: usize = 1200;
/// Page size of `runconfigs.list` (§4.9: ≤ 300).
const REMOTE_PAGE: u32 = 300;
/// Least time between two background refreshes of one root's cache file.
pub const REFRESH_EVERY_MS: u64 = 10_000;

/// Background refresh of one daemon-mode root's cache file.
#[derive(Debug, Clone, Default)]
pub struct Refresh {
    /// Index generation of the last complete refresh.
    pub fetched_gen: Option<u64>,
    /// Refresh at the next tick regardless of the generation.
    pub stale: bool,
    /// When the last refresh started (ms since the epoch).
    pub last_ms: u64,
    /// No refresh before this time (ms since the epoch): set when the daemon answered a page with an error
    /// (`NotReady` during T1, `Deadline`/`Busy` under load), so a failing list is asked again at most every
    /// [`REFRESH_EVERY_MS`] instead of on every tick (each attempt recomputes the list on the daemon).
    pub retry_at_ms: u64,
    /// Generation the refresh in progress started on.
    started_gen: u64,
    /// Entries collected so far.
    specs: Vec<ConfigSpec>,
    /// The page in flight.
    inflight: Option<(Inflight, Client)>,
    /// A complete list's file text and hash, waiting for a pause of the editor providers to be written, and since
    /// when (ms).
    deferred: Option<(String, u64, u64)>,
}

impl Refresh {
    /// A page failed: refresh again, but not before [`REFRESH_EVERY_MS`] (no retry storm against a daemon that
    /// cannot answer now).
    fn failed(&mut self, now: u64) {
        self.stale = true;
        self.specs.clear();
        self.retry_at_ms = now.saturating_add(REFRESH_EVERY_MS);
    }
}

/// Ids last returned by the export, per root, with their argv (for `extra_args` and `select_tests`).
#[derive(Debug, Clone, Default)]
pub struct Exported {
    roots: BTreeMap<String, ExportedRoot>,
    /// Daemon mode: cache-file refreshes per root.
    refresh: BTreeMap<String, Refresh>,
    /// Daemon mode: what each root's cache file holds as this instance last wrote or read it (`None`: no valid list),
    /// so an unchanged list is not written again; a root not in the map is read before it is written. Kept when the
    /// project closes (gate G4-5: a reopened project rewrote its unchanged file, 25 ms).
    files: BTreeMap<String, Option<u64>>,
}

/// One root's last export.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportedRoot {
    /// Program the entries were exported with.
    pub program: String,
    /// Config id → argv (after the program).
    pub args: BTreeMap<String, Vec<String>>,
}

impl Exported {
    /// The last export of `root`.
    pub fn get(&self, root: &str) -> Option<&ExportedRoot> {
        self.roots.get(root)
    }

    /// Whether `id` was in the last list returned for `root`.
    pub fn has(&self, root: &str, id: &str) -> bool {
        self.roots.get(root).is_some_and(|r| r.args.contains_key(id))
    }

    /// The argv of an exported config (any root when `root` is `None`), with its root.
    pub fn args_of(&self, root: Option<&str>, id: &str) -> Option<(&str, &[String])> {
        self.roots
            .iter()
            .filter(|(r, _)| root.is_none_or(|x| x == r.as_str()))
            .find_map(|(r, e)| e.args.get(id).map(|a| (r.as_str(), a.as_slice())))
    }

    /// The roots whose last export lists `id`.
    pub fn roots_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.roots.iter().filter(move |(_, e)| e.args.contains_key(id)).map(|(r, _)| r.as_str())
    }

    /// Records a list returned to the host.
    pub fn record(&mut self, root: &str, program: &str, specs: &[ConfigSpec]) {
        let args = specs.iter().map(|s| (s.id.clone(), s.args.clone())).collect();
        self.roots.insert(root.to_string(), ExportedRoot { program: program.to_string(), args });
    }

    /// Forgets a root (project closed).
    pub fn forget(&mut self, root: &str) {
        self.roots.remove(root);
        if let Some(r) = self.refresh.remove(root)
            && let Some((inf, c)) = r.inflight
            && let Ok(mut core) = c.0.try_borrow_mut()
        {
            inf.abandon(&mut core);
        }
    }

    /// The background refresh state of `root` (daemon mode).
    pub fn refresh_of(&self, root: &str) -> Option<&Refresh> {
        self.refresh.get(root)
    }
}

/// Asks the next tick to refresh `root`'s cache file (MRU changed, export found no file).
pub fn invalidate(p: &mut Gleisdreieck, root: &str) {
    p.exported.refresh.entry(root.to_string()).or_default().stale = true;
}

/// The export (§4.4.1).
pub fn execution_configurations(p: &mut Gleisdreieck, project_root: &str) -> Vec<PluginExecutionConfiguration> {
    let root = super::norm_root(project_root);
    let _m = meter::enter("export");
    let Some(program) = super::program(p, &super::settings(p, &root)) else {
        p.exported.forget(&root);
        return Vec::new();
    };
    let specs = specs_for(p, &root);
    let valid: Vec<ConfigSpec> = specs.into_iter().filter(configs::is_valid).take(configs::MAX_ENTRIES).collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut valid: Vec<ConfigSpec> = valid.into_iter().filter(|s| seen.insert(s.id.clone())).collect();
    let h = gd_engine::persist::root_hash(&root);
    let runs_dir = remote::runs_dir(p, &root);
    for s in &mut valid {
        match &runs_dir {
            Some(dir) => remote_bep_file(dir, &root, &s.id, &mut s.args),
            None => root_bep_file(&h, &s.id, &mut s.args),
        }
    }
    p.exported.record(&root, program, &valid);
    valid.iter().map(|s| to_sdk(s, program)).collect()
}

/// Daemon mode: names a config's BEP file in the daemon's run directory (`launch::remote_config_bep`), so the daemon
/// can read it for `run.bep_poll` (§6.6). Entries without a BEP flag (ad-hoc) are kept.
pub fn remote_bep_file(runs_dir: &str, root: &str, id: &str, args: &mut [String]) {
    const FLAG: &str = "--build_event_json_file=";
    for a in args.iter_mut().take_while(|a| a.as_str() != "--") {
        if a.starts_with(FLAG) {
            *a = format!("{FLAG}{}", super::launch::remote_config_bep(runs_dir, root, id));
        }
    }
}

/// Gives a per-target config's BEP file a per-root name: `<dir>/bep-run-<hex16 of id>.json` →
/// `<dir>/bep-run-<h>-<hex16 of id>.json`. Config ids hash only the label and the plugin data dir is shared by every
/// window, so two projects (worktrees of one repository) exporting the same label would otherwise write one BEP file
/// and read each other's results (§4.4.1: concurrent runs never share one). Other names (ad-hoc, already per-root)
/// are kept.
pub fn root_bep_file(h: &str, id: &str, args: &mut [String]) {
    const FLAG: &str = "--build_event_json_file=";
    let plain = gd_runtest::ids::bep_file_for(id);
    let Some(tail) = plain.strip_prefix("bep-run-") else { return };
    for a in args.iter_mut().take_while(|a| a.as_str() != "--") {
        if let Some(path) = a.strip_prefix(FLAG)
            && let Some(dir) = path.strip_suffix(plain.as_str()).filter(|d| d.is_empty() || d.ends_with('/'))
        {
            *a = format!("{FLAG}{dir}bep-run-{h}-{tail}");
        }
    }
}

/// The cache file of `root` (`runconfigs-<h>.json` in the plugin data dir).
fn cache_path(root: &str) -> Option<String> {
    let h = gd_engine::persist::root_hash(root);
    super::data_dir().map(|dir| gd_engine::persist::data_path(&dir, &gd_engine::persist::names::runconfigs(&h)))
}

/// The cached specs of `root` and the file's hash, if the file exists and parses. Read as bytes: the host's text read
/// would detect the encoding of up to 4 MiB first.
fn read_cache(root: &str) -> Option<(Vec<ConfigSpec>, u64)> {
    let path = cache_path(root)?;
    crate::prof::host_read();
    let bytes = openidea_plugin::host::fs::read_bytes(&path).ok()?;
    let specs = serde_json::from_slice::<Vec<ConfigSpec>>(&bytes).ok().filter(|v| !v.is_empty())?;
    Some((specs, gd_core::fnv1a64(&bytes)))
}

/// The specs of `root`: `runconfigs-<h>.json` (written by the engine at every sync and on settings/MRU changes;
/// daemon mode: by [`on_tick`]), else computed from the in-memory index (fallback) or one `runconfigs.list` RPC
/// (daemon), else the three ad-hoc entries.
pub fn specs_for(p: &mut Gleisdreieck, root: &str) -> Vec<ConfigSpec> {
    if let Some((specs, h)) = read_cache(root) {
        if remote::is_daemon(p, root) {
            p.exported.files.insert(root.to_string(), Some(h));
        }
        return specs;
    }
    if remote::is_daemon(p, root) {
        invalidate(p, root);
        // The file is missing or unreadable: the next refresh writes it even if the list did not change.
        p.exported.files.insert(root.to_string(), None);
        let Some(c) = remote::client(p, root) else { return configs::adhoc() };
        let mut budget = IpcBudget::of_class(gd_proto::CallClass::Export);
        let params = m::RunconfigsListParams {
            root: root.to_string(),
            page: gd_proto::PageReq { cursor: None, limit: REMOTE_PAGE },
        };
        return match remote::call::<m::RunconfigsList>(&c, &params, &mut budget) {
            Ok(page) if !page.items.is_empty() => page.items.into_iter().map(Into::into).collect(),
            _ => configs::adhoc(),
        };
    }
    // Fallback only: the in-IDE engine computes the list from its whole index (≤ 40 000 targets, §7.1).
    match super::index(p, root) {
        Some(index) if !index.targets.is_empty() => {
            let s = super::settings(p, root);
            let prefs = configs::Prefs {
                max: s.max_run_configs,
                recent: super::launch::recent(root),
                bep_dir: super::data_dir().unwrap_or_default(),
                test_output: gd_runtest::argv::TestOutput::parse(&s.test_output).unwrap_or_default(),
                version: super::bazel_version(p, root),
            };
            configs::export(index, &super::common(p, root, true), &prefs)
        }
        _ => configs::adhoc(),
    }
}

/// Root tick (daemon mode): refreshes the cache file in the background — one `runconfigs.list` page per tick, sent
/// without waiting and claimed by a later tick; the complete list replaces the file (in a pause of the editor
/// providers). Returns whether a refresh or its write is in progress.
pub fn on_tick(p: &mut Gleisdreieck, root: &str) -> bool {
    let Some(c) = remote::client(p, root) else {
        // Without the daemon the in-IDE engine may rewrite the file: compare with the file again next time.
        p.exported.files.remove(root);
        return false;
    };
    let generation = c.with(|core| core.meta.g);
    let now = crate::daemon::sys::now_ms();
    let Exported { refresh, files, .. } = &mut p.exported;
    let r = refresh.entry(root.to_string()).or_default();
    if let Some((_, _, since)) = &r.deferred {
        if !crate::daemon::bootstrap::deferred_write_due(*since) {
            return true;
        }
        if let Some((text, h, _)) = r.deferred.take() {
            write_cache(root, &text, h, files);
        }
    }
    let busy = r.inflight.is_some();
    let due = !busy
        && (r.stale || r.fetched_gen != Some(generation))
        && now >= r.retry_at_ms
        && (r.stale || now.saturating_sub(r.last_ms) >= REFRESH_EVERY_MS || r.fetched_gen.is_none());
    if !busy && !due {
        return false;
    }
    let _m = meter::enter("configs_tick");
    let mut b = IpcBudget::none();
    if due {
        r.stale = false;
        r.last_ms = now;
        r.started_gen = generation;
        r.specs.clear();
        let params = m::RunconfigsListParams {
            root: root.to_string(),
            page: gd_proto::PageReq { cursor: None, limit: REMOTE_PAGE },
        };
        match c.with(|core| Inflight::send::<m::RunconfigsList>(core, &params, &mut b)) {
            Ok(inf) => r.inflight = Some((inf, c.clone())),
            Err(_) => r.failed(now),
        }
        return r.inflight.is_some();
    }
    let Some((inf, client)) = r.inflight.clone() else { return false };
    let polled = client.with(|core| {
        remote::collect_now(core);
        let _s = crate::prof::span("configs.decode");
        inf.poll::<m::RunconfigsList>(core)
    });
    match polled {
        Polled::Waiting => true,
        Polled::Gone => {
            r.inflight = None;
            r.stale = true;
            false
        }
        Polled::Done(Err(_)) => {
            r.inflight = None;
            r.failed(now);
            false
        }
        Polled::Done(Ok(page)) => {
            r.inflight = None;
            r.specs.extend(page.items.into_iter().map(Into::into));
            if let Some(cursor) = page.next.filter(|_| r.specs.len() < MAX_REMOTE_CONFIGS && !page.restarted) {
                let params = m::RunconfigsListParams {
                    root: root.to_string(),
                    page: gd_proto::PageReq { cursor: Some(cursor), limit: REMOTE_PAGE },
                };
                match client.with(|core| Inflight::send::<m::RunconfigsList>(core, &params, &mut b)) {
                    Ok(inf) => r.inflight = Some((inf, client.clone())),
                    Err(_) => r.failed(now),
                }
                return r.inflight.is_some();
            }
            if page.restarted {
                // The index moved under the pages (T2 commits): start over, debounced like a new generation.
                r.stale = true;
                r.retry_at_ms = now.saturating_add(REFRESH_EVERY_MS);
                return false;
            }
            let mut specs = std::mem::take(&mut r.specs);
            specs.truncate(MAX_REMOTE_CONFIGS);
            r.fetched_gen = Some(r.started_gen);
            r.retry_at_ms = 0;
            let (text, h) = file_text(specs);
            if files.get(root) == Some(&Some(h)) {
                return false;
            }
            // The write (up to 4 MiB, one host call: 86 ms seen at R1M while T2 ran, gate G3-4) waits for a pause of
            // the editor providers, at most `STORE_MAX_DEFER_MS`, and keeps `WRITE_SPACING_MS` from other deferred
            // host writes.
            if crate::daemon::bootstrap::deferred_write_due(now) {
                write_cache(root, &text, h, files);
                false
            } else {
                r.deferred = Some((text, h, now));
                true
            }
        }
    }
}

/// The cache file's text for `specs` (≤ [`MAX_FILE_BYTES`]: entries are dropped from the end until it fits) and its
/// hash.
fn file_text(mut specs: Vec<ConfigSpec>) -> (String, u64) {
    loop {
        let text = serde_json::to_string(&specs).unwrap_or_else(|_| "[]".to_string());
        if text.len() <= MAX_FILE_BYTES || specs.is_empty() {
            let h = gd_core::fnv1a64(text.as_bytes());
            return (text, h);
        }
        let keep = specs.len() * MAX_FILE_BYTES / text.len();
        specs.truncate(keep.min(specs.len() - 1));
    }
}

/// Writes the cache file of `root` with `text` (hash `h`), unless `files` knows it holds that text already. The write
/// is one host call of up to 4 MiB on a root tick (gate G3-4: 25–58 ms seen while T2 ran), so:
/// - a file this instance has not written or read yet is read first, and not written when it holds `text` already (a
///   rebuilt instance or a reopened project mostly finds its unchanged list; a read is cheaper than the host's
///   replace-and-sync);
/// - it is written as bytes: the host's text write would first read the old file and detect its encoding.
fn write_cache(root: &str, text: &str, h: u64, files: &mut BTreeMap<String, Option<u64>>) {
    let _s = crate::prof::span("configs.write_cache");
    let Some(path) = cache_path(root) else { return };
    crate::daemon::bootstrap::note_deferred_write();
    if !files.contains_key(root)
        && let Ok(bytes) = openidea_plugin::host::fs::read_bytes(&path)
    {
        // (A missing file fails at once; only a file that was there is counted as a read.)
        crate::prof::host_read();
        if gd_core::fnv1a64(&bytes) == h {
            files.insert(root.to_string(), Some(h));
            return;
        }
    }
    crate::prof::host_write();
    let written = openidea_plugin::host::fs::write_bytes(&path, text.as_bytes()).is_ok();
    files.insert(root.to_string(), written.then_some(h));
}

/// SDK form of one entry: program = the chosen Bazel program, `cwd = None` (project root), no env, `Pipes`.
pub fn to_sdk(s: &ConfigSpec, program: &str) -> PluginExecutionConfiguration {
    PluginExecutionConfiguration {
        launch: PluginLaunchConfiguration {
            config: PluginRunConfiguration {
                id: s.id.clone(),
                name: s.name.clone(),
                program: program.to_string(),
                args: s.args.clone(),
                cwd: None,
                test: s.test,
                framework: s.plugin_tests.then(|| "plugin".to_string()),
            },
            env: Vec::new(),
            debugger: None,
        },
        output_mode: OutputMode::Pipes,
    }
}

#[cfg(test)]
mod tests;
