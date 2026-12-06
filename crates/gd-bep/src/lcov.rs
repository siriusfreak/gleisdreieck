//! LCOV tracefiles (`bazel coverage --combined_report=lcov` → `_coverage/_coverage_report.dat`, per-test
//! `coverage.dat`): `SF:<path>` … `DA:<line>,<hits>[,<checksum>]` … `end_of_record`. Other record types
//! (`FN`, `FNDA`, `BRDA`, `LH`, `LF`, …) are ignored.

use std::collections::BTreeMap;

/// Line coverage of one source file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileCoverage {
    /// As written after `SF:` (Bazel writes execroot-relative source paths).
    pub path: String,
    /// `(1-based line, hits)`, sorted by line, each line once.
    pub lines: Vec<(u32, u64)>,
}

/// Files in order of first appearance; records of the same file are merged (hits summed). Malformed `DA` lines and
/// `DA` lines outside a record are skipped; a missing final `end_of_record` is tolerated.
pub fn parse(text: &str) -> Vec<FileCoverage> {
    let mut order: Vec<String> = Vec::new();
    let mut files: BTreeMap<String, BTreeMap<u32, u64>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(path) = line.strip_prefix("SF:") {
            let path = path.trim().to_string();
            if !files.contains_key(&path) {
                order.push(path.clone());
                files.insert(path.clone(), BTreeMap::new());
            }
            current = Some(path);
        } else if line == "end_of_record" {
            current = None;
        } else if let Some(da) = line.strip_prefix("DA:") {
            let Some(path) = current.as_ref() else { continue };
            let mut parts = da.split(',');
            let (Some(l), Some(h)) = (parts.next(), parts.next()) else { continue };
            let (Ok(l), Some(h)) = (l.trim().parse::<u32>(), parse_hits(h.trim())) else { continue };
            if l == 0 {
                continue;
            }
            if let Some(m) = files.get_mut(path) {
                let e = m.entry(l).or_insert(0);
                *e = e.saturating_add(h);
            }
        }
    }
    order
        .into_iter()
        .map(|path| {
            let lines = files.remove(&path).map(|m| m.into_iter().collect()).unwrap_or_default();
            FileCoverage { path, lines }
        })
        .collect()
}

/// Hit counts are non-negative integers; some tools write them as floats (`1.0`) or negative (`-1` = not
/// instrumented, treated as 0).
fn parse_hits(s: &str) -> Option<u64> {
    if let Ok(v) = s.parse::<u64>() {
        return Some(v);
    }
    if let Ok(v) = s.parse::<i64>() {
        return Some(if v < 0 { 0 } else { v as u64 });
    }
    let f: f64 = s.parse().ok()?;
    if !f.is_finite() {
        return None;
    }
    Some(if f <= 0.0 {
        0
    } else if f >= u64::MAX as f64 {
        u64::MAX
    } else {
        f as u64
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_merges() {
        let text = "TN:\nSF:src/a.cc\nFN:3,f\nFNDA:1,f\nDA:3,1\nDA:4,0\nDA:5,2,abc\nLH:2\nLF:3\nend_of_record\n\
                    SF:src/b.py\nDA:1,1\nend_of_record\nSF:src/a.cc\nDA:4,3\nDA:9,1\nend_of_record\n";
        assert_eq!(
            parse(text),
            vec![
                FileCoverage { path: "src/a.cc".into(), lines: vec![(3, 1), (4, 3), (5, 2), (9, 1)] },
                FileCoverage { path: "src/b.py".into(), lines: vec![(1, 1)] },
            ]
        );
    }

    #[test]
    fn tolerates_garbage() {
        let text = "DA:1,1\nSF:x\nDA:a,1\nDA:2\nDA:0,4\nDA:3,-1\nDA:4,2.0\nDA:5,18446744073709551615\nDA:5,9";
        assert_eq!(parse(text), vec![FileCoverage { path: "x".into(), lines: vec![(3, 0), (4, 2), (5, u64::MAX)] }]);
        assert_eq!(parse(""), Vec::new());
    }
}
