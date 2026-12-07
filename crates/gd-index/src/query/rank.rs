//! The one search ranking shared by fallback and daemon mode (docs/DESIGN-v3-daemon.md §5.6.6, E-20; WP21): exactly
//! the v2.1 `TargetIndex::search` order. Case-insensitive substring match on the short name and the label, ranked
//! 0 exact name (or label) > 1 name prefix > 2 name substring > 3 label prefix > 4 label substring; ties: main
//! repository first, shorter label (not for the empty query), then label bytes.
//!
//! The comparison is ASCII case-insensitive without allocating when the label and name are ASCII, and falls back to
//! Unicode `to_lowercase` (the v2.1 behaviour) otherwise, so both paths give the v2.1 answer.

/// The sort key of one hit: derived `Ord` = the v2.1 order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RankKey<'a> {
    /// 0 exact name or label, 1 name prefix, 2 name substring, 3 label prefix, 4 label substring.
    pub class: u8,
    /// Not in the main repository.
    pub external: bool,
    /// Label length in bytes (0 for the empty query: no length tie-break).
    pub len: usize,
    /// The label (last tie-break).
    pub label: &'a str,
}

/// The query as [`rank`] expects it: trimmed, `@@//x` / `@//x` → `//x`, lowercased (v2.1 `TargetIndex::search`).
pub fn normalize_query(q: &str) -> String {
    let q = q.trim();
    q.strip_prefix("@@//").or_else(|| q.strip_prefix("@//")).map_or(q.to_string(), |r| format!("//{r}")).to_lowercase()
}

/// ASCII case-insensitive `hay.starts_with(needle)` (`needle` lowercase).
fn ci_starts(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay.iter().zip(needle).all(|(h, n)| h.to_ascii_lowercase() == *n)
}

/// ASCII case-insensitive `hay.contains(needle)` (`needle` lowercase), as the first byte offset.
pub fn ci_find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| ci_starts(hay.get(i..).unwrap_or(&[]), needle))
}

/// The rank class of `label`/`name` for the normalized query `q`; `None` = no match. The empty query matches
/// everything with class 0.
pub fn rank_class(q: &str, label: &str, name: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(0);
    }
    if label.is_ascii() && name.is_ascii() {
        let (qb, lb, nb) = (q.as_bytes(), label.as_bytes(), name.as_bytes());
        let name_eq = nb.len() == qb.len() && ci_starts(nb, qb);
        let label_eq = lb.len() == qb.len() && ci_starts(lb, qb);
        return if name_eq || label_eq {
            Some(0)
        } else if ci_starts(nb, qb) {
            Some(1)
        } else if ci_find(nb, qb).is_some() {
            Some(2)
        } else if ci_starts(lb, qb) {
            Some(3)
        } else if ci_find(lb, qb).is_some() {
            Some(4)
        } else {
            None
        };
    }
    let label = label.to_lowercase();
    let name = name.to_lowercase();
    if name == q || label == q {
        Some(0)
    } else if name.starts_with(q) {
        Some(1)
    } else if name.contains(q) {
        Some(2)
    } else if label.starts_with(q) {
        Some(3)
    } else if label.contains(q) {
        Some(4)
    } else {
        None
    }
}

/// The rank of one target for the normalized query `q` (see [`normalize_query`]): `None` when it does not match.
/// `repo` is the target's repository (`""` = main).
pub fn rank<'a>(q: &str, label: &'a str, name: &str, repo: &str) -> Option<RankKey<'a>> {
    let class = rank_class(q, label, name)?;
    Some(RankKey { class, external: !repo.is_empty(), len: if q.is_empty() { 0 } else { label.len() }, label })
}

/// The matched byte range in `label` for a hit of class `class` (the name occurrence for name classes, else the
/// first label occurrence); `None` for the empty query.
pub fn match_range(q: &str, label: &str, name: &str, class: u8) -> Option<(usize, usize)> {
    if q.is_empty() {
        return None;
    }
    let (label_l, name_l) = (label.to_lowercase(), name.to_lowercase());
    let name_start = label_l.len().saturating_sub(name_l.len());
    let at = if class <= 2 { name_l.find(q).map(|i| i + name_start) } else { label_l.find(q) };
    at.map(|i| (i, i + q.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        let q = normalize_query(" Foo ");
        assert_eq!(q, "foo");
        assert_eq!(rank_class(&q, "//a:foo", "foo"), Some(0));
        assert_eq!(rank_class(&q, "//a:foobar", "foobar"), Some(1));
        assert_eq!(rank_class(&q, "//a:barfoo", "barfoo"), Some(2));
        assert_eq!(rank_class(&q, "//foo/a:x", "x"), Some(4));
        assert_eq!(rank_class("//foo", "//foo/a:x", "x"), Some(3));
        assert_eq!(rank_class("//a:x", "//a:x", "x"), Some(0));
        assert_eq!(rank_class(&q, "//a:x", "x"), None);
        assert_eq!(rank_class("", "//a:x", "x"), Some(0));
        assert_eq!(normalize_query("@@//A:B"), "//a:b");
        // Unicode path = v2.1 behaviour.
        assert_eq!(rank_class("äb", "//a:ÄB", "ÄB"), Some(0));
        assert_eq!(rank_class("ab", "//a:ÄAB", "ÄAB"), Some(2));
    }

    #[test]
    fn order() {
        let q = "ab";
        let mut v = [
            rank(q, "@@r//x:ab", "ab", "r").unwrap(),
            rank(q, "//long/pkg:abc", "abc", "").unwrap(),
            rank(q, "//p:ab", "ab", "").unwrap(),
            rank(q, "//p:abc", "abc", "").unwrap(),
            rank(q, "//ab:x", "x", "").unwrap(),
        ];
        v.sort();
        let labels: Vec<&str> = v.iter().map(|k| k.label).collect();
        assert_eq!(labels, ["//p:ab", "@@r//x:ab", "//p:abc", "//long/pkg:abc", "//ab:x"]);
        assert_eq!(match_range(q, "//p:xab", "xab", 2), Some((5, 7)));
        assert_eq!(match_range(q, "//ab:x", "x", 4), Some((2, 4)));
    }

    /// The v2.1 `TargetIndex::search` body, verbatim (before the refactor onto `rank`).
    fn v21_search<'a>(index: &'a crate::TargetIndex, query: &str, limit: usize) -> Vec<&'a crate::TargetSummary> {
        let q = query.trim();
        let q = q.strip_prefix("@@//").or_else(|| q.strip_prefix("@//")).map_or(q.to_string(), |r| format!("//{r}"));
        let q = q.to_lowercase();
        let mut hits: Vec<(u8, &crate::TargetSummary)> = index
            .targets
            .iter()
            .filter_map(|t| {
                if q.is_empty() {
                    return Some((0, t));
                }
                let label = t.label.to_lowercase();
                let name = t.name().to_lowercase();
                let rank = if name == q || label == q {
                    0
                } else if name.starts_with(&q) {
                    1
                } else if name.contains(&q) {
                    2
                } else if label.starts_with(&q) {
                    3
                } else if label.contains(&q) {
                    4
                } else {
                    return None;
                };
                Some((rank, t))
            })
            .collect();
        hits.sort_by(|(ra, a), (rb, b)| {
            ra.cmp(rb)
                .then(a.external.cmp(&b.external))
                .then(if q.is_empty() { std::cmp::Ordering::Equal } else { a.label.len().cmp(&b.label.len()) })
                .then(a.label.cmp(&b.label))
        });
        hits.into_iter().take(limit).map(|(_, t)| t).collect()
    }

    #[test]
    fn target_index_search_is_unchanged() {
        let words = ["ab", "Abc", "x", "lib", "LIB_test", "äb", "ÄB", "b/c", "a"];
        let mut rng = gd_core::testutil::Lcg::new(11);
        for round in 0..60 {
            let mut index = crate::TargetIndex::default();
            for i in 0..(20 + rng.below(200)) {
                let pkg = (0..1 + rng.below(3)).map(|_| words[rng.below(words.len())]).collect::<Vec<_>>().join("/");
                let name = format!("{}{}", words[rng.below(words.len())], if rng.below(2) == 0 { "" } else { "_x" });
                let label =
                    if rng.below(5) == 0 { format!("@@r{}//{pkg}:{name}", i % 3) } else { format!("//{pkg}:{name}") };
                index.targets.push(crate::TargetSummary::new(&label, "lib", crate::IndexSource::Query));
            }
            if round % 2 == 0 {
                index.finish();
            }
            for q in ["", "a", "AB", "ab", "b", "x", "//a", "@@//ab", ":ab", "lib", "äb", "/c", "zz", " ab "] {
                let want: Vec<&str> = v21_search(&index, q, 50).iter().map(|t| t.label.as_str()).collect();
                let got: Vec<&str> = index.search(q, 50).iter().map(|t| t.label.as_str()).collect();
                assert_eq!(got, want, "round {round} query {q:?}");
            }
        }
    }
}
