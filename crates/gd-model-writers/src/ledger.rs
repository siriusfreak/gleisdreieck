//! The shared ownership ledger on disk, `.bazelbsp/model-files.json`: root-relative path → `hex16(fnv1a64)` of the
//! text a gleisdreieck engine last wrote there. Both engines read it before and update it after every write of the
//! language-server files, next to their own ledgers (the daemon's `RootMeta::written` in its state directory, the
//! in-IDE engine's `meta.written` in the plugin's storage), which neither can read of the other. With it a switch
//! from the in-IDE engine to the daemon (or back) keeps the record of every file the other one wrote, even when that
//! engine's own ledger never reached the other side (0.2.0 lost it, so the daemon kept the in-IDE engine's
//! `.classpath` and `workspace.json` as "the user's").
//!
//! Format: `{"version": 1, "files": {"<rel>": "<hex16>", …}}`, keys sorted, one per line. An unreadable or foreign
//! file reads as empty (the files then fall back to their mark, [`crate::ownership`]).

use std::collections::BTreeMap;

/// Root-relative path of the ledger (inside the plugin's own `.bazelbsp/`).
pub const FILE: &str = ".bazelbsp/model-files.json";
/// Format version.
pub const VERSION: u64 = 1;

/// Parses the ledger; empty for invalid JSON, another version or malformed entries (skipped one by one).
pub fn parse(text: &str) -> BTreeMap<String, u64> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return BTreeMap::new() };
    if v.get("version").and_then(serde_json::Value::as_u64) != Some(VERSION) {
        return BTreeMap::new();
    }
    let Some(files) = v.get("files").and_then(serde_json::Value::as_object) else { return BTreeMap::new() };
    files
        .iter()
        .filter_map(|(k, h)| {
            let h = u64::from_str_radix(h.as_str()?, 16).ok()?;
            (!k.is_empty() && !k.starts_with('/') && !k.split('/').any(|c| c == "..")).then(|| (k.clone(), h))
        })
        .collect()
}

/// The ledger's text (byte-stable: sorted keys, `\n` at the end).
pub fn render(files: &BTreeMap<String, u64>) -> String {
    let mut out = format!("{{\n  \"version\": {VERSION},\n  \"files\": {{");
    for (i, (k, h)) in files.iter().enumerate() {
        out.push_str(if i == 0 { "\n" } else { ",\n" });
        out.push_str(&format!("    {}: \"{}\"", serde_json::Value::String(k.clone()), gd_core::hex16(*h)));
    }
    out.push_str(if files.is_empty() { "}\n}\n" } else { "\n  }\n}\n" });
    out
}

/// Applies a write's outcome to `files`: `owned` paths get their new hash, `released` paths (a merged user
/// `pyrightconfig.json`) lose theirs. Returns whether anything changed.
pub fn apply(files: &mut BTreeMap<String, u64>, owned: &[(String, u64)], released: &[String]) -> bool {
    let mut changed = false;
    for (k, h) in owned {
        changed |= files.insert(k.clone(), *h) != Some(*h);
    }
    for k in released {
        changed |= files.remove(k).is_some();
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_garbage() {
        let m = BTreeMap::from([("workspace.json".to_string(), 7u64), (".classpath".to_string(), u64::MAX)]);
        let t = render(&m);
        assert_eq!(parse(&t), m);
        assert_eq!(render(&parse(&t)), t, "byte-stable");
        assert!(parse(&render(&BTreeMap::new())).is_empty());
        assert!(parse("not json").is_empty());
        assert!(parse(r#"{"version": 2, "files": {"a": "01"}}"#).is_empty());
        assert_eq!(
            parse(r#"{"version": 1, "files": {"a": "zz", "/abs": "01", "../x": "01", "b": "0a"}}"#),
            BTreeMap::from([("b".to_string(), 10)])
        );
    }

    #[test]
    fn apply_owned_and_released() {
        let mut m = BTreeMap::from([("pyrightconfig.json".to_string(), 1u64)]);
        assert!(apply(&mut m, &[(".classpath".into(), 2)], &["pyrightconfig.json".into()]));
        assert_eq!(m, BTreeMap::from([(".classpath".to_string(), 2)]));
        assert!(!apply(&mut m, &[(".classpath".into(), 2)], &[]));
    }
}
