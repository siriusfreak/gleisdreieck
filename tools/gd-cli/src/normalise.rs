//! Path and value normalisation of `gd-cli` outputs (e2e goldens, stage-2 recordings): host paths become the §6.7
//! placeholders (`$WORKSPACE`, `$OUTPUT_BASE`, `$EXEC_ROOT`, `$DATA`, …) in both the `/private/tmp` and `/tmp`
//! spelling (macOS realpath), the root hash becomes `<h>`, the plugin version in the tool tag `<V>`, durations after
//! "after " become `<T>`, and the host and user names become `gd-host` / `gd-user` (whole words only).

/// Replacement table (see the module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Normaliser {
    /// `(from, to)`, longest `from` first.
    pairs: Vec<(String, String)>,
    /// Whole-word replacements.
    words: Vec<(String, String)>,
    /// Replace durations after "after " by `<T>`.
    durations: bool,
}

/// Both macOS spellings of a path (`/private/tmp/x` and `/tmp/x`, `/private/var/x` and `/var/x`).
pub fn spellings(path: &str) -> Vec<String> {
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return Vec::new();
    }
    if let Some(rest) = path.strip_prefix("/private") {
        if rest.starts_with("/tmp/") || rest.starts_with("/var/") || rest == "/tmp" || rest == "/var" {
            return vec![path.to_string(), rest.to_string()];
        }
        return vec![path.to_string()];
    }
    if path.starts_with("/tmp/") || path.starts_with("/var/") || path == "/tmp" || path == "/var" {
        return vec![format!("/private{path}"), path.to_string()];
    }
    vec![path.to_string()]
}

impl Normaliser {
    /// An empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces `path` (both spellings) by `placeholder`.
    pub fn path(&mut self, path: &str, placeholder: &str) -> &mut Self {
        for p in spellings(path) {
            if p.len() > 1 {
                self.literal(&p, placeholder);
            }
        }
        self
    }

    /// Replaces `from` by `to` anywhere.
    pub fn literal(&mut self, from: &str, to: &str) -> &mut Self {
        if !from.is_empty() && !self.pairs.iter().any(|(f, _)| f == from) {
            self.pairs.push((from.to_string(), to.to_string()));
            self.pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        }
        self
    }

    /// Replaces `from` by `to` where it is a whole word (not preceded by `[\w.-]`, not followed by `[\w-]`).
    pub fn word(&mut self, from: &str, to: &str) -> &mut Self {
        if !from.is_empty() {
            self.words.push((from.to_string(), to.to_string()));
        }
        self
    }

    /// Also replace durations after "after " by `<T>`.
    pub fn durations(&mut self, on: bool) -> &mut Self {
        self.durations = on;
        self
    }

    /// Applies the table.
    pub fn apply(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (f, t) in &self.pairs {
            if out.contains(f.as_str()) {
                out = out.replace(f.as_str(), t);
            }
        }
        for (f, t) in &self.words {
            out = replace_word(&out, f, t);
        }
        if self.durations {
            out = durations(&out);
        }
        out
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whole-word replacement (see [`Normaliser::word`]).
pub fn replace_word(s: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let mut prev: Option<u8> = None;
    while let Some(i) = rest.find(from) {
        let before = if i == 0 { prev } else { rest.as_bytes().get(i - 1).copied() };
        let after = rest.as_bytes().get(i + from.len()).copied();
        let ok_before = before.is_none_or(|b| !(is_word_byte(b) || b == b'.' || b == b'-'));
        let ok_after = after.is_none_or(|b| !(is_word_byte(b) || b == b'-'));
        let (head, tail) = rest.split_at(i + from.len());
        if ok_before && ok_after {
            out.push_str(head.get(..i).unwrap_or_default());
            out.push_str(to);
        } else {
            out.push_str(head);
        }
        prev = head.as_bytes().last().copied();
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Words after which a duration follows in engine texts (`exit 0 (Success) after 1.2 s`, `quick sync ran 1 s ago`).
const DURATION_MARKERS: &[&str] = &["after ", "ran "];

/// Replaces the duration after every [`DURATION_MARKERS`] word (`after 1.2 s`, `after 340 ms`, `ran 2 min 5 s ago`) by
/// `<T>`: digits, `.`, unit letters, a `,` before a digit and a space before a letter or digit.
pub fn durations(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let next = DURATION_MARKERS
            .iter()
            .filter_map(|m| rest.find(m).map(|i| (i, m.len())))
            .filter(|(i, l)| rest.get(i + l..).is_some_and(|t| t.starts_with(|c: char| c.is_ascii_digit())))
            .min();
        let Some((i, l)) = next else { break };
        let (head, tail) = rest.split_at(i + l);
        out.push_str(head);
        let next_is = |j: usize, f: fn(char) -> bool| tail.get(j + 1..).and_then(|t| t.chars().next()).is_some_and(f);
        let end = tail
            .char_indices()
            .find(|&(j, c)| {
                let keep = c.is_ascii_alphanumeric()
                    || c == '.'
                    || (c == ',' && next_is(j, |n| n.is_ascii_digit()))
                    || (c == ' ' && next_is(j, |n| n.is_ascii_alphanumeric()));
                !keep
            })
            .map_or(tail.len(), |(j, _)| j);
        out.push_str("<T>");
        rest = tail.get(end..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// The machine's host names (full and short) for [`Normaliser::word`], from `hostname`.
pub fn host_names() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(o) = std::process::Command::new("hostname").output() {
        let full = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !full.is_empty() {
            if let Some((short, _)) = full.split_once('.') {
                out.push(short.to_string());
            }
            out.insert(0, full);
        }
    }
    out
}

/// The user name (`$USER`, else `id -un`).
pub fn user_name() -> Option<String> {
    std::env::var("USER").ok().filter(|u| !u.is_empty()).or_else(|| {
        std::process::Command::new("id")
            .arg("-un")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|u| !u.is_empty())
    })
}

/// macOS per-user temp/cache root (`getconf DARWIN_USER_TEMP_DIR`/..), if any.
pub fn darwin_user_dir() -> Option<String> {
    let o = std::process::Command::new("getconf").arg("DARWIN_USER_TEMP_DIR").output().ok()?;
    let t = String::from_utf8_lossy(&o.stdout).trim().trim_end_matches('/').to_string();
    gd_engine::gd_core::paths::parent(&t).map(str::to_string).filter(|p| p.len() > 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_cover_private_tmp() {
        assert_eq!(spellings("/private/tmp/x/"), vec!["/private/tmp/x", "/tmp/x"]);
        assert_eq!(spellings("/tmp/x"), vec!["/private/tmp/x", "/tmp/x"]);
        assert_eq!(spellings("/private/var/folders/a"), vec!["/private/var/folders/a", "/var/folders/a"]);
        assert_eq!(spellings("/Users/u/ws"), vec!["/Users/u/ws"]);
        assert!(spellings("").is_empty());
    }

    #[test]
    fn most_specific_path_wins() {
        let mut n = Normaliser::new();
        n.path("/tmp/our", "$OUTPUT_USER_ROOT")
            .path("/private/tmp/our/abc", "$OUTPUT_BASE")
            .path("/private/tmp/our/abc/execroot/_main", "$EXEC_ROOT");
        assert_eq!(
            n.apply("/private/tmp/our/abc/execroot/_main/bazel-out /tmp/our/abc/external /tmp/our/install"),
            "$EXEC_ROOT/bazel-out $OUTPUT_BASE/external $OUTPUT_USER_ROOT/install"
        );
    }

    #[test]
    fn words_only_replace_whole_words() {
        assert_eq!(
            replace_word("host=box box. xbox box-1 box_ .box box", "box", "gd-host"),
            "host=gd-host gd-host. xbox box-1 box_ .box gd-host"
        );
        assert_eq!(replace_word("box", "box", "h"), "h");
        assert_eq!(replace_word("boxbox box", "box", "h"), "boxbox h");
    }

    #[test]
    fn durations_become_t() {
        assert_eq!(durations("exit 0 (Success) after 1.4 s\n"), "exit 0 (Success) after <T>\n");
        assert_eq!(durations("after 340 ms (x)"), "after <T> (x)");
        assert_eq!(durations("after 2m 3s, done"), "after <T>, done");
        assert_eq!(durations("after 2 min 5 s\n"), "after <T>\n");
        assert_eq!(durations("after the build"), "after the build");
        assert_eq!(durations("quick sync ran 1 s ago: S4 skipped"), "quick sync ran <T>: S4 skipped");
        assert_eq!(durations("ran 1,234 ms"), "ran <T>");
        let mut n = Normaliser::new();
        n.durations(true).literal("abc", "<h>");
        assert_eq!(n.apply("bep-abc.json after 3 s"), "bep-<h>.json after <T>");
    }
}
