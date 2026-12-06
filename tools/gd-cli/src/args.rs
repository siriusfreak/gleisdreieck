//! Command-line parsing of `gd-cli` (no external crates: flags `--name value` / `--name=value`, switches, positionals).

use std::collections::BTreeMap;

/// Parsed arguments of one command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    /// Positional arguments in order.
    pub positional: Vec<String>,
    /// Flag values (repeatable flags keep every value in order).
    pub values: BTreeMap<String, Vec<String>>,
    /// Switches that were given.
    pub switches: Vec<String>,
}

/// Flag specification: names taking a value and switch names (without `--`).
#[derive(Debug, Clone, Copy)]
pub struct Spec<'a> {
    /// Flags with a value.
    pub values: &'a [&'a str],
    /// Switches.
    pub switches: &'a [&'a str],
}

impl Args {
    /// Parses `argv` (after the command word). `--` ends flag parsing.
    pub fn parse(argv: &[String], spec: &Spec<'_>) -> Result<Self, String> {
        let mut a = Args::default();
        let mut it = argv.iter();
        let mut flags_done = false;
        while let Some(arg) = it.next() {
            if flags_done || !arg.starts_with("--") || arg == "-" {
                a.positional.push(arg.clone());
                continue;
            }
            if arg == "--" {
                flags_done = true;
                continue;
            }
            let body = arg.trim_start_matches("--");
            let (name, inline) = match body.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (body, None),
            };
            if spec.switches.contains(&name) {
                if inline.is_some() {
                    return Err(format!("--{name} takes no value"));
                }
                a.switches.push(name.to_string());
            } else if spec.values.contains(&name) {
                let v = match inline {
                    Some(v) => v,
                    None => it.next().cloned().ok_or_else(|| format!("--{name} needs a value"))?,
                };
                a.values.entry(name.to_string()).or_default().push(v);
            } else {
                return Err(format!("unknown option --{name}"));
            }
        }
        Ok(a)
    }

    /// The last value of a flag.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).and_then(|v| v.last()).map(String::as_str)
    }

    /// Every value of a repeatable flag.
    pub fn all(&self, name: &str) -> Vec<String> {
        self.values.get(name).cloned().unwrap_or_default()
    }

    /// Whether a switch was given.
    pub fn has(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }

    /// A flag value parsed as a number of milliseconds.
    pub fn millis(&self, name: &str) -> Result<Option<u64>, String> {
        self.value(name).map(|v| v.parse::<u64>().map_err(|_| format!("--{name}: not a number: {v}"))).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    const SPEC: Spec<'static> = Spec { values: &["out", "startup"], switches: &["build"] };

    #[test]
    fn parses_flags_switches_and_positionals() {
        let a = Args::parse(&v(&["ws", "--out", "o", "--build", "--startup=--a", "--startup", "--b", "//x"]), &SPEC)
            .unwrap();
        assert_eq!(a.positional, v(&["ws", "//x"]));
        assert_eq!(a.value("out"), Some("o"));
        assert_eq!(a.all("startup"), v(&["--a", "--b"]));
        assert!(a.has("build"));
        assert!(!a.has("other"));
    }

    #[test]
    fn rejects_unknown_and_incomplete() {
        assert!(Args::parse(&v(&["--nope"]), &SPEC).is_err());
        assert!(Args::parse(&v(&["--out"]), &SPEC).is_err());
        assert!(Args::parse(&v(&["--build=1"]), &SPEC).is_err());
        let a = Args::parse(&v(&["--", "--build", "-//x/..."]), &SPEC).unwrap();
        assert_eq!(a.positional, v(&["--build", "-//x/..."]));
        assert!(!a.has("build"));
    }

    #[test]
    fn millis() {
        let a = Args::parse(&v(&["--out", "12"]), &SPEC).unwrap();
        assert_eq!(a.millis("out").unwrap(), Some(12));
        assert_eq!(a.millis("startup").unwrap(), None);
        let a = Args::parse(&v(&["--out", "x"]), &SPEC).unwrap();
        assert!(a.millis("out").is_err());
    }
}
