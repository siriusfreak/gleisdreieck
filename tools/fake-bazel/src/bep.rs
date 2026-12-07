//! BEP output: the index over the generator's `bep/sync.json` (cached in the scenario state dir), the BEP JSON writer
//! and the per-build selection of target event groups and named sets (dependency closure, children first), with the
//! aspect info files copied from `infos/` into the execution root as the sets are written.

use crate::ctx::{Ctx, Stop, now_ms};
use crate::exits;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Byte range of one line of `sync.json`.
pub type Range = (u64, u64);

/// One target's events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TargetEntry {
    /// `//pkg:name`.
    pub label: String,
    /// Plain `targetConfigured` / `targetCompleted` lines.
    pub plain: Vec<Range>,
    /// Aspect `targetConfigured` / `targetCompleted` lines.
    pub aspect: Vec<Range>,
    /// Named sets of its `intellij-info` output group.
    pub own_sets: Vec<String>,
    /// Not in `sync.json` (a target the generator's `//...` build did not request, e.g. `manual`-tagged, a
    /// `config_setting` or an external one, but named explicitly in this build): its events are synthesised by
    /// [`write_targets`]. Never cached.
    pub synthetic: bool,
    /// Rule class of a synthetic target (`targetKind` = `"<class> rule"`).
    pub kind: String,
}

/// One named set.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SetEntry {
    /// Line.
    pub range: Range,
    /// Child sets (`fileSets`).
    pub children: Vec<String>,
    /// `//pkg:name` whose info file the set holds (from `<pkg>/<n>.<name>.intellij-info.txt`; `""` = unknown).
    pub owner: String,
}

/// Index of `bep/sync.json`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BepIndex {
    /// Size and mtime of the indexed file (cache key).
    pub key: String,
    /// `configuration` event line.
    pub configuration: Option<Range>,
    /// Targets in file order.
    pub targets: Vec<TargetEntry>,
    /// Named sets by id.
    pub sets: HashMap<String, SetEntry>,
}

fn file_key(path: &Path) -> String {
    let m = std::fs::metadata(path).ok();
    let size = m.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = m
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}|{size}|{mtime}", path.display())
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl BepIndex {
    /// Loads the cached index of `sync` from `cache_dir`, or builds and caches it.
    pub fn load(sync: &Path, cache_dir: &Path) -> Result<Self, String> {
        let key = file_key(sync);
        let cache = cache_dir.join(format!("bep-index-v2-{:016x}.tsv", fnv(&key)));
        if let Ok(text) = std::fs::read_to_string(&cache)
            && let Some(idx) = Self::parse_tsv(&text)
            && idx.key == key
        {
            return Ok(idx);
        }
        let idx = Self::build(sync, key)?;
        let _ = std::fs::create_dir_all(cache_dir);
        let tmp = cache_dir.join(format!("bep-index-{}.tmp", std::process::id()));
        if std::fs::write(&tmp, idx.to_tsv()).is_ok() {
            let _ = std::fs::rename(&tmp, &cache);
        }
        Ok(idx)
    }

    /// Cache format (one record per line, tab-separated; parsing it is ~10× faster than JSON in debug builds):
    /// `K key` · `C off len` · `T label sets plain aspect` · `S id off len children owner`; lists are comma-separated,
    /// ranges `off:len`.
    pub fn to_tsv(&self) -> String {
        fn ranges(v: &[Range]) -> String {
            v.iter().map(|(o, l)| format!("{o}:{l}")).collect::<Vec<_>>().join(",")
        }
        let mut out = String::with_capacity(self.targets.len() * 120 + self.sets.len() * 40);
        out.push_str(&format!("K\t{}\n", self.key));
        if let Some((o, l)) = self.configuration {
            out.push_str(&format!("C\t{o}\t{l}\n"));
        }
        for t in self.targets.iter().filter(|t| !t.synthetic) {
            out.push_str(&format!(
                "T\t{}\t{}\t{}\t{}\n",
                t.label,
                t.own_sets.join(","),
                ranges(&t.plain),
                ranges(&t.aspect)
            ));
        }
        let mut ids: Vec<&String> = self.sets.keys().collect();
        ids.sort();
        for id in ids {
            if let Some(s) = self.sets.get(id) {
                out.push_str(&format!(
                    "S\t{id}\t{}\t{}\t{}\t{}\n",
                    s.range.0,
                    s.range.1,
                    s.children.join(","),
                    s.owner
                ));
            }
        }
        out
    }

    /// Parses [`BepIndex::to_tsv`]; `None` when malformed.
    pub fn parse_tsv(text: &str) -> Option<Self> {
        fn list(s: &str) -> Vec<String> {
            if s.is_empty() { Vec::new() } else { s.split(',').map(str::to_string).collect() }
        }
        fn ranges(s: &str) -> Option<Vec<Range>> {
            if s.is_empty() {
                return Some(Vec::new());
            }
            s.split(',')
                .map(|r| {
                    let (o, l) = r.split_once(':')?;
                    Some((o.parse().ok()?, l.parse().ok()?))
                })
                .collect()
        }
        let mut idx = BepIndex::default();
        for line in text.lines() {
            let mut f = line.split('\t');
            match f.next()? {
                "K" => idx.key = f.next()?.to_string(),
                "C" => idx.configuration = Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?)),
                "T" => idx.targets.push(TargetEntry {
                    label: f.next()?.to_string(),
                    own_sets: list(f.next()?),
                    plain: ranges(f.next()?)?,
                    aspect: ranges(f.next()?)?,
                    ..TargetEntry::default()
                }),
                "S" => {
                    let id = f.next()?.to_string();
                    let range = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
                    let children = list(f.next().unwrap_or_default());
                    let owner = f.next().unwrap_or_default().to_string();
                    idx.sets.insert(id, SetEntry { range, children, owner });
                }
                _ => return None,
            }
        }
        Some(idx)
    }

    fn build(sync: &Path, key: String) -> Result<Self, String> {
        let f = File::open(sync).map_err(|e| format!("{}: {e}", sync.display()))?;
        let mut r = BufReader::with_capacity(1 << 20, f);
        let mut idx = BepIndex { key, ..BepIndex::default() };
        let mut by_label: HashMap<String, usize> = HashMap::new();
        let mut off: u64 = 0;
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = r.read_until(b'\n', &mut line).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            let range = (off, line.strip_suffix(b"\n").map(<[u8]>::len).unwrap_or(n) as u64);
            off += n as u64;
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else { continue };
            let Some(id) = v.get("id").and_then(serde_json::Value::as_object) else { continue };
            let Some((kind, body)) = id.iter().next() else { continue };
            match kind.as_str() {
                "configuration" => idx.configuration = Some(range),
                "namedSet" => {
                    let sid = body.get("id").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
                    let children = v
                        .pointer("/namedSetOfFiles/fileSets")
                        .and_then(serde_json::Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|s| s.get("id").and_then(serde_json::Value::as_str))
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let owner = v
                        .pointer("/namedSetOfFiles/files")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|f| f.get("name").and_then(serde_json::Value::as_str))
                        .find_map(info_owner)
                        .unwrap_or_default();
                    idx.sets.insert(sid, SetEntry { range, children, owner });
                }
                "targetConfigured" | "targetCompleted" => {
                    let label = body.get("label").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
                    let aspect = body.get("aspect").is_some();
                    let i = *by_label.entry(label.clone()).or_insert_with(|| {
                        idx.targets.push(TargetEntry { label, ..TargetEntry::default() });
                        idx.targets.len() - 1
                    });
                    if let Some(t) = idx.targets.get_mut(i) {
                        if aspect {
                            t.aspect.push(range);
                        } else {
                            t.plain.push(range);
                        }
                        if let Some(groups) = v.pointer("/completed/outputGroup").and_then(serde_json::Value::as_array)
                        {
                            for g in groups {
                                for s in g.get("fileSets").and_then(serde_json::Value::as_array).into_iter().flatten() {
                                    if let Some(sid) = s.get("id").and_then(serde_json::Value::as_str) {
                                        t.own_sets.push(sid.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(idx)
    }
}

/// `<pkg>/<n>.<name>.intellij-info.txt` (the aspect's info file name, relative to `bin`) → `//pkg:name`.
pub fn info_owner(file: &str) -> Option<String> {
    let stem = file.strip_suffix(".intellij-info.txt")?;
    let (pkg, base) = stem.rsplit_once('/').unwrap_or(("", stem));
    let (_, name) = base.split_once('.')?;
    (!name.is_empty()).then(|| format!("//{pkg}:{name}"))
}

/// Random-access reader of `sync.json` lines.
pub struct Lines {
    file: File,
}

impl Lines {
    /// Opens the file.
    pub fn open(path: &Path) -> std::io::Result<Self> {
        Ok(Self { file: File::open(path)? })
    }

    /// The line at `r` (without `\n`).
    pub fn get(&mut self, r: Range) -> std::io::Result<String> {
        self.file.seek(SeekFrom::Start(r.0))?;
        let mut buf = vec![0u8; r.1 as usize];
        self.file.read_exact(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

/// A JSON object with its keys in the given order (Bazel writes `id` first, then `children`, `lastMessage`; readers
/// such as `gd_bep::tail` classify a line from its head). `serde_json::Value` would sort the keys.
pub fn ordered(fields: &[(&str, serde_json::Value)]) -> String {
    let mut s = String::from("{");
    for (i, (k, v)) in fields.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&serde_json::Value::from(*k).to_string());
        s.push(':');
        s.push_str(&v.to_string());
    }
    s.push('}');
    s
}

/// Writes a BEP JSON file event by event.
pub struct BepWriter {
    out: Option<BufWriter<File>>,
    /// Events written.
    pub events: u64,
    finished: bool,
}

impl BepWriter {
    /// Creates (truncates) `path`; `None` = no BEP requested.
    pub fn create(path: Option<PathBuf>) -> Self {
        let out = path.as_ref().and_then(|p| {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            File::create(p).ok().map(|f| BufWriter::with_capacity(1 << 20, f))
        });
        Self { out, events: 0, finished: false }
    }

    /// Appends one event line.
    pub fn event(&mut self, line: &str) -> Result<(), Stop> {
        if let Some(o) = self.out.as_mut() {
            o.write_all(line.as_bytes())?;
            o.write_all(b"\n")?;
            self.events += 1;
        }
        Ok(())
    }

    /// Flushes to disk (readers tailing the file see complete lines).
    pub fn flush(&mut self) -> Result<(), Stop> {
        if let Some(o) = self.out.as_mut() {
            o.flush()?;
        }
        Ok(())
    }

    /// `buildFinished` + `buildMetrics` (`lastMessage`), then flush.
    pub fn finish(&mut self, exit: i32, targets: u64) -> Result<(), Stop> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let mut code = serde_json::json!({"name": exits::name(exit)});
        if exit != 0 {
            code["code"] = exit.into();
        }
        let fin = ordered(&[
            ("id", serde_json::json!({"buildFinished": {}})),
            ("children", serde_json::json!([{"buildMetrics": {}}])),
            (
                "finished",
                serde_json::json!({"overallSuccess": exit == 0, "finishTimeMillis": now_ms().to_string(), "exitCode": code}),
            ),
        ]);
        self.event(&fin)?;
        let metrics = ordered(&[
            ("id", serde_json::json!({"buildMetrics": {}})),
            ("lastMessage", serde_json::json!(true)),
            ("buildMetrics", serde_json::json!({"targetMetrics": {"targetsConfigured": targets.to_string()}})),
        ]);
        self.event(&metrics)?;
        self.flush()
    }

    /// Leaves the stream without `buildFinished` (server crash).
    pub fn abandon(&mut self) {
        self.finished = true;
        let _ = self.flush();
    }
}

/// `started` + `optionsParsed` + `pattern` events of a build.
pub fn header(
    ctx: &Ctx,
    w: &mut BepWriter,
    patterns: &[String],
    labels: &[String],
    server_pid: u32,
) -> Result<(), Stop> {
    let ws = ctx.workspace.to_string_lossy().to_string();
    let started = ordered(&[
        ("id", serde_json::json!({"started": {}})),
        (
            "children",
            serde_json::json!([{"progress": {}}, {"optionsParsed": {}}, {"pattern": {"pattern": patterns}}, {"buildFinished": {}}]),
        ),
        (
            "started",
            serde_json::json!({
                "uuid": format!("fa4eba2e-{:04x}-4000-8000-{:012x}", ctx.client_pid & 0xffff, ctx.started_ms & 0xffff_ffff_ffff),
                "startTimeMillis": ctx.started_ms.to_string(),
                "buildToolVersion": ctx.version,
                "optionsDescription": ctx.inv.options.join(" "),
                "command": ctx.inv.command,
                "workingDirectory": ws,
                "workspaceDirectory": ws,
                "serverPid": server_pid.to_string(),
            }),
        ),
    ]);
    w.event(&started)?;
    let tool_tag = ctx.inv.opt("tool_tag").unwrap_or_default();
    let opts = ordered(&[
        ("id", serde_json::json!({"optionsParsed": {}})),
        (
            "optionsParsed",
            serde_json::json!({
                "startupOptions": ctx.startup,
                "explicitStartupOptions": ctx.inv.startup,
                "cmdLine": ctx.inv.options,
                "explicitCmdLine": ctx.inv.options,
                "toolTag": tool_tag,
            }),
        ),
    ]);
    w.event(&opts)?;
    let children: Vec<serde_json::Value> =
        labels.iter().map(|l| serde_json::json!({"targetConfigured": {"label": l}})).collect();
    let pattern = ordered(&[
        ("id", serde_json::json!({"pattern": {"pattern": patterns}})),
        ("children", serde_json::Value::Array(children)),
    ]);
    w.event(&pattern)
}

/// Selected work of a generator build.
pub struct Plan<'a> {
    /// The index.
    pub idx: &'a BepIndex,
    /// Indices into `idx.targets`, in file order.
    pub targets: Vec<usize>,
    /// Write aspect events, named sets and info files.
    pub aspects: bool,
}

/// Writes the target events (and sets/infos for aspect builds) with pacing; returns the number of targets written.
pub fn write_targets(
    ctx: &mut Ctx,
    w: &mut BepWriter,
    plan: &Plan<'_>,
    sync: &Path,
    infos: &Path,
) -> Result<u64, Stop> {
    let mut lines = Lines::open(sync)?;
    let in_place = ctx.loaded.scenario.infos.as_deref() == Some("in-place");
    let infos_uri = format!("file://{}/", infos.display());
    let exec_root = ctx.exec_root().to_string_lossy().to_string();
    let ws = ctx.workspace.to_string_lossy().to_string();
    let subst = |s: String| s.replace("$EXEC_ROOT", &exec_root).replace("$WORKSPACE", &ws);
    let mut config_id = String::new();
    if let Some(c) = plan.idx.configuration {
        let line = lines.get(c)?;
        config_id = serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .and_then(|v| v.pointer("/id/configuration/id").and_then(serde_json::Value::as_str).map(str::to_string))
            .unwrap_or_default();
        w.event(&subst(line))?;
    }
    // Aspect name of synthesised events: as the recorded events name it, else as given on the command line.
    let mut aspect_name: Option<String> = None;
    let pacing = ctx.pacing();
    let stop_after = ctx.rule.as_ref().and_then(|(_, r)| r.then.stop_after);
    let mut emitted: HashSet<String> = HashSet::new();
    let mut copied: u64 = 0;
    let mut done: u64 = 0;
    for &ti in &plan.targets {
        ctx.check()?;
        if stop_after.is_some_and(|n| done >= n) {
            w.flush()?;
            return Err(Stop::Limit);
        }
        let Some(t) = plan.idx.targets.get(ti) else { continue };
        if plan.aspects {
            // Children first (post-order), iteratively.
            let mut stack: Vec<(String, bool)> = t.own_sets.iter().rev().map(|s| (s.clone(), false)).collect();
            while let Some((sid, expanded)) = stack.pop() {
                if emitted.contains(&sid) {
                    continue;
                }
                let Some(set) = plan.idx.sets.get(&sid) else { continue };
                if !expanded {
                    stack.push((sid.clone(), true));
                    for c in set.children.iter().rev() {
                        if !emitted.contains(c) {
                            stack.push((c.clone(), false));
                        }
                    }
                    continue;
                }
                emitted.insert(sid);
                let line = lines.get(set.range)?;
                if in_place {
                    w.event(&subst(line.replace("file://$EXEC_ROOT/", &infos_uri)))?;
                } else {
                    copied += copy_infos(&line, infos, &ctx.exec_root());
                    w.event(&subst(line))?;
                }
            }
        }
        if t.synthetic {
            let aspect = if plan.aspects {
                if aspect_name.is_none() {
                    aspect_name =
                        Some(recorded_aspect(plan.idx, &mut lines).unwrap_or_else(|| {
                            ctx.inv.opts("aspects").first().map(|a| a.to_string()).unwrap_or_default()
                        }));
                }
                aspect_name.as_deref()
            } else {
                None
            };
            for e in synthetic_events(t, &config_id, aspect) {
                w.event(&e)?;
            }
        } else {
            for r in t.plain.iter().chain(if plan.aspects { t.aspect.iter() } else { [].iter() }) {
                w.event(&subst(lines.get(*r)?))?;
            }
        }
        done += 1;
        ctx.units = done;
        if pacing.build_chunk_targets > 0 && done.is_multiple_of(pacing.build_chunk_targets) {
            w.flush()?;
            ctx.sleep(pacing.build_chunk_ms)?;
        }
    }
    w.flush()?;
    ctx.note("info_files", copied);
    ctx.note("named_sets", emitted.len() as u64);
    Ok(done)
}

/// The `aspect` of the first recorded aspect event in the index.
fn recorded_aspect(idx: &BepIndex, lines: &mut Lines) -> Option<String> {
    let r = idx.targets.iter().find_map(|t| t.aspect.first())?;
    let v: serde_json::Value = serde_json::from_str(&lines.get(*r).ok()?).ok()?;
    let id = v.get("id")?.as_object()?.values().next()?;
    id.get("aspect")?.as_str().map(str::to_string)
}

/// The events of a target that is not in `sync.json`, in the generator's order (plain and aspect `targetConfigured`,
/// then plain and aspect `targetCompleted`; the aspect one names the target's own set, if the index knows one).
pub fn synthetic_events(t: &TargetEntry, config_id: &str, aspect: Option<&str>) -> Vec<String> {
    use serde_json::json;
    let l = t.label.as_str();
    let cfg = json!({"id": config_id});
    let kind = if t.kind.is_empty() { "rule".to_string() } else { format!("{} rule", t.kind) };
    let mut out = vec![ordered(&[
        ("id", json!({"targetConfigured": {"label": l}})),
        ("children", json!([{"targetCompleted": {"label": l, "configuration": cfg}}])),
        ("configured", json!({"targetKind": kind})),
    ])];
    if let Some(a) = aspect {
        out.push(ordered(&[
            ("id", json!({"targetConfigured": {"label": l, "aspect": a}})),
            ("children", json!([{"targetCompleted": {"label": l, "aspect": a, "configuration": cfg}}])),
            ("configured", json!({})),
        ]));
    }
    out.push(ordered(&[
        ("id", json!({"targetCompleted": {"label": l, "configuration": cfg}})),
        ("completed", json!({"success": true})),
    ]));
    if let Some(a) = aspect {
        let mut completed = json!({"success": true});
        if !t.own_sets.is_empty() {
            let sets: Vec<serde_json::Value> = t.own_sets.iter().map(|s| json!({"id": s})).collect();
            completed["outputGroup"] = json!([{"name": "intellij-info", "fileSets": sets}]);
        }
        out.push(ordered(&[
            ("id", json!({"targetCompleted": {"label": l, "aspect": a, "configuration": cfg}})),
            ("completed", completed),
        ]));
    }
    out
}

/// Copies the info files of one `namedSetOfFiles` line from `infos/` into the execution root; returns the count.
fn copy_infos(line: &str, infos: &Path, exec_root: &Path) -> u64 {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { return 0 };
    let mut n = 0;
    for f in v.pointer("/namedSetOfFiles/files").and_then(serde_json::Value::as_array).into_iter().flatten() {
        let Some(uri) = f.get("uri").and_then(serde_json::Value::as_str) else { continue };
        let Some(rel) = uri.strip_prefix("file://$EXEC_ROOT/") else { continue };
        let src = infos.join(rel);
        let dst = exec_root.join(rel);
        if dst.exists() {
            n += 1;
            continue;
        }
        if let Some(d) = dst.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::hard_link(&src, &dst).is_ok() || std::fs::copy(&src, &dst).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_tsv_round_trip() {
        let mut idx = BepIndex { key: "k|1|2".into(), configuration: Some((5, 6)), ..BepIndex::default() };
        idx.targets.push(TargetEntry {
            label: "//a:b".into(),
            plain: vec![(1, 2), (3, 4)],
            aspect: vec![],
            own_sets: vec!["0".into()],
            ..TargetEntry::default()
        });
        idx.targets.push(TargetEntry { label: "//a:c".into(), ..TargetEntry::default() });
        idx.sets.insert(
            "0".into(),
            SetEntry { range: (7, 8), children: vec!["1".into(), "2".into()], owner: "//a:b".into() },
        );
        idx.sets.insert("1".into(), SetEntry { range: (9, 10), children: vec![], owner: String::new() });
        assert_eq!(BepIndex::parse_tsv(&idx.to_tsv()), Some(idx.clone()));
        // Synthetic entries are never cached.
        let mut with_synthetic = idx.clone();
        with_synthetic.targets.push(TargetEntry { label: "//a:m".into(), synthetic: true, ..TargetEntry::default() });
        assert_eq!(BepIndex::parse_tsv(&with_synthetic.to_tsv()), Some(idx));
        assert_eq!(BepIndex::parse_tsv("X\tnope\n"), None);
    }

    #[test]
    fn info_owner_and_synthetic_events() {
        assert_eq!(info_owner("a/b/1270844027.x_8.intellij-info.txt").as_deref(), Some("//a/b:x_8"));
        assert_eq!(info_owner("12.root.intellij-info.txt").as_deref(), Some("//:root"));
        assert_eq!(info_owner("a/1.n.v2.intellij-info.txt").as_deref(), Some("//a:n.v2"));
        assert_eq!(info_owner("a/b.jar"), None);
        let t = TargetEntry {
            label: "//a:m".into(),
            own_sets: vec!["7".into()],
            synthetic: true,
            kind: "lib".into(),
            ..TargetEntry::default()
        };
        let ev: Vec<serde_json::Value> =
            synthetic_events(&t, "cfg", Some("//x:a.bzl%a")).iter().map(|e| serde_json::from_str(e).unwrap()).collect();
        assert_eq!(ev.len(), 4);
        assert_eq!(ev[0]["configured"]["targetKind"], "lib rule");
        assert_eq!(ev[1]["id"]["targetConfigured"]["aspect"], "//x:a.bzl%a");
        assert_eq!(ev[2]["id"]["targetCompleted"]["configuration"]["id"], "cfg");
        assert_eq!(ev[3]["completed"]["outputGroup"][0]["fileSets"][0]["id"], "7");
        assert!(synthetic_events(&t, "cfg", None).iter().all(|e| !e.contains("aspect")));
    }

    #[test]
    fn ordered_keeps_key_order() {
        assert_eq!(
            ordered(&[("id", serde_json::json!({"x": {}})), ("a", serde_json::json!(1))]),
            r#"{"id":{"x":{}},"a":1}"#
        );
    }
}
