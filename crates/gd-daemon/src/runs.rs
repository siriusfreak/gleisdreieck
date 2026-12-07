//! `run.bep_poll` and `output.read` (docs/DESIGN-v3-daemon.md §4.9 #37–#38, §6.6, §8.6; WP24b).
//!
//! Plugin runs (host `start_run`) write their BEP into the daemon's runs directory (`<state>/runs`, announced as
//! `hello.daemon.runs_dir`); the plugin polls `run.bep_poll{path, after}` from its ticks. Each poll reads the complete
//! lines after `after` (stateless: `next` is the offset after the last complete line read), decodes them with the BEP
//! tail (`pattern`/`progress`/command-line events skipped without being materialised), parses every `test.xml` of a
//! `testResult` in the daemon (`gd_bep::junit`) and returns the results plus compiler diagnostics of failed actions,
//! bounded by the reply size. `output.read` pages a file under the output base, execution root or `bazel-testlogs`
//! (test logs; paths are canonicalised and must stay inside those trees).

use crate::security::validate;
use gd_bep::tail::{BepTail, TailItem};
use gd_bep::{BepFile, BepModel, Payload};
use gd_proto::{ErrorCode, FileDiags, RpcError, RunBepPage, TestResultWire, TextPage};
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

/// Bytes read per poll.
pub const POLL_READ: usize = 16 << 20;
/// Serialised results per page (the reply limit is 256 KiB).
pub const PAGE_BUDGET: usize = 192 << 10;
/// Largest `test.xml` parsed.
pub const MAX_XML: u64 = 16 << 20;

/// `<state>/runs`.
pub fn runs_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("runs")
}

/// Creates the runs directory (0700).
pub fn ensure_runs_dir(state_dir: &Path) -> std::io::Result<PathBuf> {
    let d = runs_dir(state_dir);
    std::fs::create_dir_all(&d)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
    Ok(d)
}

fn bad(msg: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::BadParams, msg)
}

/// The test results of one `TestResult` event (test.xml parsed; `None` when missing or unparsable).
fn result_of(p: &Payload, exec_root: &str) -> Option<TestResultWire> {
    let Payload::TestResult { label, run, shard, attempt, status, outputs, .. } = p else { return None };
    let xml = outputs
        .iter()
        .filter(|f| f.name == "test.xml")
        .find_map(|f| gd_bep::file_path(f, exec_root))
        .filter(|path| std::fs::metadata(path).is_ok_and(|m| m.len() <= MAX_XML))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|t| gd_bep::junit::parse(&t).ok())
        .map(gd_proto::convert::suites_wire);
    Some(TestResultWire {
        label: label.clone(),
        status: status.bep_name().to_string(),
        shard: *shard,
        run: *run,
        attempt: *attempt,
        xml,
    })
}

/// One poll of a run's BEP (see the module docs). `runs`: the runs directory; `workspace`/`exec_root`: for
/// diagnostics paths and execroot-relative files (empty when unknown). The page is bounded by [`PAGE_BUDGET`].
pub fn bep_poll(runs: &Path, path: &str, after: u64, workspace: &str, exec_root: &str) -> Result<RunBepPage, RpcError> {
    bep_poll_within(runs, path, after, workspace, exec_root, PAGE_BUDGET)
}

/// Where the next line starts at or after `from` (`None` = no `'\n'` before the end of the file yet). Used to step
/// over a line longer than [`POLL_READ`] without materialising it (a `pattern`/`expanded` event at 1 M targets).
fn next_line_start(f: &mut std::fs::File, from: u64) -> Option<u64> {
    f.seek(std::io::SeekFrom::Start(from)).ok()?;
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = from;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        if let Some(i) = buf.get(..n).and_then(|b| b.iter().position(|c| *c == b'\n')) {
            return Some(pos + i as u64 + 1);
        }
        pos += n as u64;
    }
}

/// [`bep_poll`] with an explicit byte budget for the serialised results and diagnostics (the reply limit minus the
/// envelope). The page always makes progress: a line longer than [`POLL_READ`] is skipped, and a single result
/// larger than the budget is returned without its parsed `test.xml` (the plugin falls back to reading the file).
pub fn bep_poll_within(
    runs: &Path,
    path: &str,
    after: u64,
    workspace: &str,
    exec_root: &str,
    budget: usize,
) -> Result<RunBepPage, RpcError> {
    let p = validate::direct_child(path, runs).map_err(|e| bad(e.0))?;
    let mut f = match std::fs::File::open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RunBepPage { next: after, ..Default::default() });
        }
        Err(e) => return Err(RpcError::new(ErrorCode::NotFound, format!("{path}: {e}"))),
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    // A rewritten (shorter) file restarts at 0.
    let after = if after > len { 0 } else { after };
    f.seek(std::io::SeekFrom::Start(after)).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    let mut buf = Vec::new();
    (&mut f)
        .take(POLL_READ as u64)
        .read_to_end(&mut buf)
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    let complete = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut page = RunBepPage { next: after, ..Default::default() };
    if complete == 0 && buf.len() >= POLL_READ {
        // One line longer than a poll: step over it (it is never a test result).
        drop(buf);
        if let Some(next) = next_line_start(&mut f, after + POLL_READ as u64) {
            page.next = next;
        }
        return Ok(page);
    }
    let mut model = BepModel::new();
    let mut used = 0usize;
    let mut tail = BepTail::native();
    // Line by line so that the page can stop at the budget with an exact `next`.
    let mut start = 0usize;
    'lines: while start < complete {
        let end = buf
            .get(start..complete)
            .and_then(|b| b.iter().position(|c| *c == b'\n'))
            .map_or(complete, |i| start + i + 1);
        let mut items = Vec::new();
        tail.feed(buf.get(start..end).unwrap_or_default(), &mut items);
        let mut results = Vec::new();
        let mut finished = false;
        for it in &items {
            match it {
                TailItem::Event(e) => {
                    if let Some(r) = result_of(&e.payload, exec_root) {
                        results.push(r);
                    }
                }
                TailItem::Finished => finished = true,
                TailItem::Skipped { .. } | TailItem::TooLarge { .. } => {}
            }
        }
        for mut r in results {
            let mut n = serde_json::to_vec(&r).map_or(0, |v| v.len());
            if used + n > budget {
                if !page.results.is_empty() {
                    // The rest (this line included) comes with the next poll.
                    break 'lines;
                }
                r.xml = None;
                n = serde_json::to_vec(&r).map_or(0, |v| v.len());
            }
            used += n;
            page.results.push(r);
        }
        for it in items {
            if let TailItem::Event(e) = it {
                model.apply(&e);
            }
        }
        page.finished |= finished;
        start = end;
        page.next = after + start as u64;
    }
    if page.next < after + complete as u64 {
        page.finished = false;
    }
    let read = |f: &BepFile| -> Option<String> {
        let p = gd_bep::file_path(f, exec_root)?;
        if std::fs::metadata(&p).ok()?.len() > MAX_XML {
            return None;
        }
        std::fs::read_to_string(p).ok()
    };
    let diags = model.action_diagnostics(&read, workspace, exec_root);
    let mut by: std::collections::BTreeMap<String, FileDiags> = std::collections::BTreeMap::new();
    for d in diags {
        by.entry(d.path.clone())
            .or_insert_with(|| FileDiags { path: d.path.clone(), diags: Vec::new() })
            .diags
            .push(d.into());
    }
    // Diagnostics share the budget (the reply must fit its limit, else the poll would fail forever).
    for fd in by.into_values() {
        let n = serde_json::to_vec(&fd).map_or(0, |v| v.len());
        if used + n > budget {
            break;
        }
        used += n;
        page.diags.push(fd);
    }
    Ok(page)
}

/// `output.read`: a page of a file under one of `roots` (canonicalised), cut at a UTF-8 boundary.
pub fn output_read(path: &str, roots: &[&Path], offset: u64, max: usize) -> Result<TextPage, RpcError> {
    let p = validate::abs_under(path, roots).map_err(|e| RpcError::new(ErrorCode::Denied, e.0))?;
    let mut f = std::fs::File::open(&p).map_err(|e| RpcError::new(ErrorCode::NotFound, format!("{path}: {e}")))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let offset = offset.min(len);
    f.seek(std::io::SeekFrom::Start(offset)).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    let mut buf = Vec::new();
    f.take(max as u64).read_to_end(&mut buf).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    let cut = match std::str::from_utf8(&buf) {
        Ok(_) => buf.len(),
        Err(e) if e.error_len().is_none() && e.valid_up_to() > 0 => e.valid_up_to(),
        Err(_) => buf.len(),
    };
    let text = String::from_utf8_lossy(buf.get(..cut).unwrap_or_default()).into_owned();
    let next = offset + cut as u64;
    Ok(TextPage { text, next, eof: next >= len })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gd24b-runs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    #[test]
    fn polls_test_results_incrementally() {
        let d = temp("poll");
        let runs = d.join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        let xml = d.join("test.xml");
        std::fs::write(
            &xml,
            r#"<testsuites><testsuite name="s"><testcase name="t" classname="C"/></testsuite></testsuites>"#,
        )
        .unwrap();
        let started = r#"{"id":{"started":{}},"started":{"uuid":"u","command":"test"}}"#;
        let result = format!(
            r#"{{"id":{{"testResult":{{"label":"//t:x","run":1,"shard":1,"attempt":1}}}},"testResult":{{"status":"PASSED","testActionOutput":[{{"name":"test.xml","uri":"file://{}"}}]}}}}"#,
            xml.display()
        );
        let done = r#"{"id":{"buildFinished":{}},"finished":{"exitCode":{"name":"SUCCESS"}},"lastMessage":true}"#;
        let bep = runs.join("r.json");
        std::fs::write(&bep, format!("{started}\n{result}\n{}", done.get(..20).unwrap())).unwrap();
        let p = bep.to_string_lossy().to_string();
        let a = bep_poll(&runs, &p, 0, "/w", "/e").unwrap();
        assert_eq!(a.results.len(), 1, "{a:?}");
        assert_eq!(a.results[0].status, "PASSED");
        assert_eq!(a.results[0].xml.as_ref().unwrap()[0].cases.len(), 1);
        assert!(!a.finished);
        std::fs::write(&bep, format!("{started}\n{result}\n{done}\n")).unwrap();
        let b = bep_poll(&runs, &p, a.next, "/w", "/e").unwrap();
        assert!(b.results.is_empty());
        assert!(b.finished);
        // Only files directly under the runs directory.
        assert!(bep_poll(&runs, &xml.to_string_lossy(), 0, "/w", "/e").is_err());
        let missing = bep_poll(&runs, &runs.join("none.json").to_string_lossy(), 0, "/w", "/e").unwrap();
        assert_eq!(missing.next, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn result_line(label: &str, xml: &Path) -> String {
        format!(
            r#"{{"id":{{"testResult":{{"label":"{label}","run":1,"shard":1,"attempt":1}}}},"testResult":{{"status":"PASSED","testActionOutput":[{{"name":"test.xml","uri":"file://{}"}}]}}}}"#,
            xml.display()
        )
    }

    #[test]
    fn a_line_longer_than_a_poll_is_skipped_not_stuck() {
        let d = temp("long");
        let runs = d.join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        let xml = d.join("test.xml");
        std::fs::write(&xml, r#"<testsuites><testsuite name="s"><testcase name="t"/></testsuite></testsuites>"#)
            .unwrap();
        // A `pattern` event of > 16 MiB (one line), then a test result.
        let mut big = String::from(r#"{"id":{"pattern":{"pattern":["//..."]}},"children":["#);
        while big.len() <= POLL_READ + 1024 {
            big.push_str(r#"{"targetConfigured":{"label":"//a/very/long/package/path:target_name"}},"#);
        }
        big.push_str(r#"{}]}"#);
        let bep = runs.join("r.json");
        std::fs::write(&bep, format!("{big}\n{}\n", result_line("//t:x", &xml))).unwrap();
        let p = bep.to_string_lossy().to_string();
        let a = bep_poll(&runs, &p, 0, "/w", "/e").unwrap();
        assert_eq!(a.next, big.len() as u64 + 1, "stepped over the long line");
        assert!(a.results.is_empty());
        let b = bep_poll(&runs, &p, a.next, "/w", "/e").unwrap();
        assert_eq!(b.results.len(), 1);
        // A long line still being written: no progress yet, no error.
        std::fs::write(&bep, &big).unwrap();
        assert_eq!(bep_poll(&runs, &p, 0, "/w", "/e").unwrap().next, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pages_stay_within_the_budget_and_always_progress() {
        let d = temp("budget");
        let runs = d.join("runs");
        std::fs::create_dir_all(&runs).unwrap();
        // A test.xml whose parsed suites alone exceed the budget.
        let mut x = String::from(r#"<testsuites><testsuite name="s">"#);
        for i in 0..3_000 {
            x.push_str(&format!(r#"<testcase name="case_number_{i}" classname="com.example.SomeLongTestClass"/>"#));
        }
        x.push_str("</testsuite></testsuites>");
        let big_xml = d.join("big.xml");
        std::fs::write(&big_xml, &x).unwrap();
        let small_xml = d.join("small.xml");
        std::fs::write(&small_xml, r#"<testsuites><testsuite name="s"><testcase name="t"/></testsuite></testsuites>"#)
            .unwrap();
        let bep = runs.join("r.json");
        let lines =
            [result_line("//t:a", &small_xml), result_line("//t:big", &big_xml), result_line("//t:b", &small_xml)];
        std::fs::write(&bep, format!("{}\n", lines.join("\n"))).unwrap();
        let p = bep.to_string_lossy().to_string();
        let budget = 32 << 10;
        let mut after = 0;
        let mut seen = Vec::new();
        for _ in 0..10 {
            let page = bep_poll_within(&runs, &p, after, "/w", "/e", budget).unwrap();
            let size: usize = page.results.iter().map(|r| serde_json::to_vec(r).unwrap().len()).sum();
            assert!(size <= budget, "{size}");
            assert!(page.next > after || page.results.is_empty());
            seen.extend(page.results.into_iter().map(|r| (r.label, r.xml.is_some())));
            if page.next == after {
                break;
            }
            after = page.next;
        }
        assert_eq!(
            seen,
            vec![("//t:a".to_string(), true), ("//t:big".to_string(), false), ("//t:b".to_string(), true)],
            "the oversized result comes alone, without its parsed XML"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn output_read_pages_inside_roots_only() {
        let d = temp("out");
        let ob = d.join("ob");
        std::fs::create_dir_all(&ob).unwrap();
        std::fs::write(ob.join("test.log"), "héllo world").unwrap();
        let p = ob.join("test.log").to_string_lossy().to_string();
        let a = output_read(&p, &[&ob], 0, 2).unwrap();
        assert_eq!(a.text, "h");
        let b = output_read(&p, &[&ob], a.next, 100).unwrap();
        assert_eq!(b.text, "éllo world");
        assert!(b.eof);
        std::fs::write(d.join("secret"), "x").unwrap();
        let e = output_read(&d.join("secret").to_string_lossy(), &[&ob], 0, 10).unwrap_err();
        assert_eq!(e.code, ErrorCode::Denied);
        let _ = std::fs::remove_dir_all(&d);
    }
}
