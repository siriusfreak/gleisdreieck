//! Socket and state paths (docs/DESIGN-v3-daemon.md §3.2). Pure string functions (no file system, no environment):
//! compiled into the plugin, the daemon and tests. The caller passes `$HOME`, `$XDG_RUNTIME_DIR`, … explicitly; the
//! plugin never reads environment variables and uses the unexpanded `~/` / `$XDG_RUNTIME_DIR/` forms that the host
//! expands (verify-daemon-host §1.2).
//!
//! Names: `w12` = [`hash12`] of the canonical workspace root (`realpath`), `p12` = [`hash12`] of the project root
//! string exactly as the host reports it, `w16` = [`hash16`] of the canonical workspace root (state directory).

/// Fixed run directory relative to `$HOME` (the host's `ipc:` grant matches it textually; never `XDG_CACHE_HOME`).
pub const RUN_DIR_REL: &str = ".cache/gleisdreieck/run";
/// The run directory in the unexpanded form the plugin passes to `ipc.connect` (the host expands `~/`).
pub const RUN_DIR_TILDE: &str = "~/.cache/gleisdreieck/run";
/// The non-local-home run directory (Linux) in the unexpanded form the host expands.
pub const XDG_RUN_DIR_VAR: &str = "$XDG_RUNTIME_DIR/gleisdreieck";
/// Sub-directory of `$XDG_RUNTIME_DIR` used as run directory on non-local homes.
pub const XDG_RUN_SUBDIR: &str = "gleisdreieck";
/// The `ipc:` grant of the manifest (unexpanded `~/` form).
pub const IPC_GRANT: &str = "ipc:~/.cache/gleisdreieck/run/*";
/// The optional second grant for non-local homes (Linux).
pub const IPC_GRANT_XDG: &str = "ipc:$XDG_RUNTIME_DIR/gleisdreieck/*";
/// Longest bound socket path in bytes (`sun_path` 104/108 incl. NUL, with margin; verify-daemon-host §1.2).
pub const MAX_SOCKET_PATH: usize = 96;
/// Socket file suffix.
pub const SOCKET_SUFFIX: &str = ".sock";
/// Lock file suffix (`run/<w12>.lock`, next to the socket).
pub const LOCK_SUFFIX: &str = ".lock";
/// Temporary bind name suffix (`run/<w12>.t`, renamed to `<w12>.sock`; shorter than the final name).
pub const TEMP_BIND_SUFFIX: &str = ".t";
/// Length of [`hash12`] names.
pub const HASH12_LEN: usize = 12;
/// The longest name ever bound in the run directory: `<w12>.sock`.
pub const LONGEST_SOCKET_NAME: usize = HASH12_LEN + SOCKET_SUFFIX.len();

/// The 16 lowercase hex digits of `gd_core` fnv1a64 of `s` (= `gd_engine::persist::root_hash`; `w16`).
pub fn hash16(s: &str) -> String {
    gd_core::hex16(gd_core::fnv1a64(s.as_bytes()))
}

/// First 12 hex chars of `gd_core` fnv1a64 of `s` (`w12` of the canonical workspace root, `p12` of the raw project
/// root string). No normalisation: callers hash exactly the string the design names.
pub fn hash12(s: &str) -> String {
    let mut h = hash16(s);
    h.truncate(HASH12_LEN);
    h
}

/// `<hash>.sock`.
pub fn socket_name(hash: &str) -> String {
    format!("{hash}{SOCKET_SUFFIX}")
}

/// `<w12>.lock`.
pub fn lock_name(w12: &str) -> String {
    format!("{w12}{LOCK_SUFFIX}")
}

/// `<w12>.t` (temporary bind name).
pub fn temp_bind_name(w12: &str) -> String {
    format!("{w12}{TEMP_BIND_SUFFIX}")
}

/// Socket names the plugin tries for a project root, in order: the `$XDG_RUNTIME_DIR` form (Linux only), then
/// `~/.cache/gleisdreieck/run/<p12>.sock` (unexpanded; the host expands `~/`). `p12` hashes `project_root` exactly as
/// given (the host's root string; `ensure` hashes its raw `--project` the same way, U-38).
pub fn socket_candidates(project_root: &str, linux: bool) -> Vec<String> {
    let name = socket_name(&hash12(project_root));
    let mut out = Vec::with_capacity(2);
    if linux {
        out.push(format!("{XDG_RUN_DIR_VAR}/{name}"));
    }
    out.push(format!("{RUN_DIR_TILDE}/{name}"));
    out
}

/// The run directory for `$HOME` = `home` (no trailing slash in the result).
pub fn run_dir(home: &str) -> String {
    format!("{}/{RUN_DIR_REL}", home.trim_end_matches('/'))
}

/// The run directory on a non-local home (Linux): `$XDG_RUNTIME_DIR/gleisdreieck`.
pub fn xdg_run_dir(xdg_runtime_dir: &str) -> String {
    format!("{}/{XDG_RUN_SUBDIR}", xdg_runtime_dir.trim_end_matches('/'))
}

/// `<run_dir>/<name>`.
pub fn in_run_dir(run_dir: &str, name: &str) -> String {
    format!("{}/{name}", run_dir.trim_end_matches('/'))
}

/// Whether a socket path can be bound on every supported OS (`len ≤` [`MAX_SOCKET_PATH`] bytes).
pub fn socket_path_fits(path: &str) -> bool {
    path.len() <= MAX_SOCKET_PATH
}

/// Longest run directory (bytes, without trailing slash) whose `<w12>.sock` still fits: 96 − 1 − 17 = 78.
pub fn max_run_dir_len() -> usize {
    MAX_SOCKET_PATH - 1 - LONGEST_SOCKET_NAME
}

/// Longest `$HOME` (characters) for which `<home>/.cache/gleisdreieck/run/<w12>.sock` stays ≤ [`MAX_SOCKET_PATH`]:
/// 96 − 42 = 54 (`/.cache/gleisdreieck/run/` is 25 bytes, `<w12>.sock` 17).
pub fn max_home_len() -> usize {
    max_run_dir_len() - 1 - RUN_DIR_REL.len()
}

/// Where the state directory comes from (§3.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StateDirEnv<'a> {
    /// `$GLEISDREIECK_STATE_DIR` (used as is).
    pub override_dir: Option<&'a str>,
    /// `$XDG_CACHE_HOME` (empty = unset).
    pub xdg_cache_home: Option<&'a str>,
    /// `$HOME`.
    pub home: &'a str,
    /// `Some(uid)` when the home directory is not on a local file system (Linux `statfs`): state goes to
    /// `/var/tmp/gleisdreieck-<uid>/`.
    pub non_local_uid: Option<u32>,
}

/// The state directory for the canonical workspace root `workspace` (no trailing slash):
/// `$GLEISDREIECK_STATE_DIR`, else `${XDG_CACHE_HOME:-~/.cache}/gleisdreieck/ws/<w16>`, on non-local homes
/// `/var/tmp/gleisdreieck-<uid>/ws/<w16>`.
pub fn state_dir(env: &StateDirEnv<'_>, workspace: &str) -> String {
    if let Some(d) = env.override_dir.filter(|d| !d.is_empty()) {
        return d.trim_end_matches('/').to_string();
    }
    let w16 = hash16(workspace);
    if let Some(uid) = env.non_local_uid {
        return format!("/var/tmp/gleisdreieck-{uid}/ws/{w16}");
    }
    let cache = match env.xdg_cache_home.filter(|d| !d.is_empty()) {
        Some(c) => c.trim_end_matches('/').to_string(),
        None => format!("{}/.cache", env.home.trim_end_matches('/')),
    };
    format!("{cache}/gleisdreieck/ws/{w16}")
}

/// Per-user registry of live daemons (`~/.cache/gleisdreieck/daemons.json`, S-10).
pub fn registry_path(home: &str) -> String {
    format!("{}/.cache/gleisdreieck/daemons.json", home.trim_end_matches('/'))
}

/// Optional daemon configuration (`~/.config/gleisdreieck/daemon.toml`; never written by the daemon).
pub fn config_path(home: &str) -> String {
    format!("{}/.config/gleisdreieck/daemon.toml", home.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_match_the_v2_root_hash() {
        // gd_engine::persist::root_hash("") == "cbf29ce484222325" (fnv1a64 offset basis).
        assert_eq!(hash16(""), "cbf29ce484222325");
        assert_eq!(hash12(""), "cbf29ce48422");
        let h = hash12("/src/mono");
        assert_eq!(h.len(), 12);
        assert!(h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(hash16("/src/mono").starts_with(&h));
        // No normalisation: the raw host string and its canonical form hash differently (aliases exist for that).
        assert_ne!(hash12("/src/mono/"), hash12("/src/mono"));
        assert_eq!(hash12("/src/mono"), hash12("/src/mono"));
    }

    #[test]
    fn candidates_in_order() {
        let p12 = hash12("/Users/u/proj");
        assert_eq!(socket_candidates("/Users/u/proj", false), vec![format!("~/.cache/gleisdreieck/run/{p12}.sock")]);
        assert_eq!(
            socket_candidates("/Users/u/proj", true),
            vec![format!("$XDG_RUNTIME_DIR/gleisdreieck/{p12}.sock"), format!("~/.cache/gleisdreieck/run/{p12}.sock")]
        );
        // Every candidate lies in a directory the manifest grants (textual parent match, verify-daemon-host §1.2).
        for c in socket_candidates("/x", true) {
            let parent = c.rsplit_once('/').unwrap().0;
            let grants = [IPC_GRANT, IPC_GRANT_XDG].map(|g| g.trim_start_matches("ipc:").trim_end_matches("/*"));
            assert!(grants.contains(&parent), "{c}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(socket_name("1a2b3c4d5e6f"), "1a2b3c4d5e6f.sock");
        assert_eq!(lock_name("1a2b3c4d5e6f"), "1a2b3c4d5e6f.lock");
        assert_eq!(temp_bind_name("1a2b3c4d5e6f"), "1a2b3c4d5e6f.t");
        assert!(temp_bind_name("1a2b3c4d5e6f").len() < socket_name("1a2b3c4d5e6f").len());
        assert_eq!(LONGEST_SOCKET_NAME, 17);
        assert_eq!(run_dir("/Users/u/"), "/Users/u/.cache/gleisdreieck/run");
        assert_eq!(xdg_run_dir("/run/user/1000"), "/run/user/1000/gleisdreieck");
        assert_eq!(in_run_dir("/r/", "a.sock"), "/r/a.sock");
        assert_eq!(registry_path("/h"), "/h/.cache/gleisdreieck/daemons.json");
        assert_eq!(config_path("/h"), "/h/.config/gleisdreieck/daemon.toml");
    }

    #[test]
    fn max_home_len_is_54() {
        assert_eq!(max_home_len(), 54);
        assert_eq!(max_run_dir_len(), 78);
        let w12 = hash12("/w");
        let home = "/".to_string() + &"h".repeat(53);
        assert_eq!(home.len(), 54);
        let sock = in_run_dir(&run_dir(&home), &socket_name(&w12));
        assert_eq!(sock.len(), MAX_SOCKET_PATH);
        assert!(socket_path_fits(&sock));
        let longer = in_run_dir(&run_dir(&(home + "x")), &socket_name(&w12));
        assert!(!socket_path_fits(&longer));
    }

    /// The 96-byte limit binds on this OS (macOS `sun_path` 104, Linux 108, both incl. the NUL).
    #[cfg(unix)]
    #[test]
    fn longest_socket_path_binds() {
        use std::os::unix::net::UnixListener;
        let base = std::env::temp_dir().join(format!("gdp-{}", std::process::id()));
        let base = base.to_str().unwrap().trim_end_matches('/').to_string();
        // Pad a directory name so that `<dir>/<w12>.sock` is exactly MAX_SOCKET_PATH bytes.
        let pad = MAX_SOCKET_PATH - base.len() - 1 - 1 - LONGEST_SOCKET_NAME;
        if base.len() + 2 + LONGEST_SOCKET_NAME > MAX_SOCKET_PATH {
            return; // exotic TMPDIR; nothing to test
        }
        let dir = format!("{base}/{}", "d".repeat(pad));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = in_run_dir(&dir, &socket_name(&hash12("/w")));
        assert_eq!(sock.len(), MAX_SOCKET_PATH);
        let l = UnixListener::bind(&sock).unwrap();
        drop(l);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn state_dirs() {
        let ws = "/src/mono";
        let w16 = hash16(ws);
        let mut env = StateDirEnv { home: "/home/u", ..Default::default() };
        assert_eq!(state_dir(&env, ws), format!("/home/u/.cache/gleisdreieck/ws/{w16}"));
        env.xdg_cache_home = Some("");
        assert_eq!(state_dir(&env, ws), format!("/home/u/.cache/gleisdreieck/ws/{w16}"));
        env.xdg_cache_home = Some("/c/");
        assert_eq!(state_dir(&env, ws), format!("/c/gleisdreieck/ws/{w16}"));
        env.non_local_uid = Some(1000);
        assert_eq!(state_dir(&env, ws), format!("/var/tmp/gleisdreieck-1000/ws/{w16}"));
        env.override_dir = Some("/s/");
        assert_eq!(state_dir(&env, ws), "/s");
    }
}
