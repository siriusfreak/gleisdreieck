//! Bazel exit codes (`com.google.devtools.build.lib.util.ExitCode`), their BEP names and the console text the fake
//! prints when a rule scripts an exit without its own `stderr`.

/// BEP `buildFinished.exitCode.name` of an exit code.
pub fn name(code: i32) -> &'static str {
    match code {
        0 => "SUCCESS",
        1 => "BUILD_FAILURE",
        2 => "COMMAND_LINE_ERROR",
        3 => "TESTS_FAILED",
        4 => "NO_TESTS_FOUND",
        6 => "RUN_FAILURE",
        7 => "ANALYSIS_FAILURE",
        8 => "INTERRUPTED",
        9 => "LOCK_HELD_NOBLOCK_FOR_LOCK",
        32 => "REMOTE_ENVIRONMENTAL_ERROR",
        33 => "OOM_ERROR",
        34 => "REMOTE_ERROR",
        36 => "LOCAL_ENVIRONMENTAL_ERROR",
        37 => "BLAZE_INTERNAL_ERROR",
        38 => "TRANSIENT_BUILD_EVENT_SERVICE_UPLOAD_ERROR",
        39 => "REMOTE_CACHE_EVICTED",
        45 => "PERSISTENT_BUILD_EVENT_SERVICE_UPLOAD_ERROR",
        48 => "EXTERNAL_DEPS_ERROR",
        _ => "UNKNOWN",
    }
}

/// Exits after which the server is gone (OOM, crash).
pub fn crashes_server(code: i32) -> bool {
    matches!(code, 33 | 37)
}

/// Console text (stderr) Bazel prints for a failing command with this exit code (as observed with 8.2.0 where the
/// fake could provoke it; the OOM/crash texts follow Bazel's `BugReport` messages).
pub fn default_text(code: i32, command: &str) -> String {
    match code {
        0 => String::new(),
        1 => "ERROR: Build did NOT complete successfully\n".to_string(),
        2 => "ERROR: Unrecognized option: --fake_bazel_scripted_failure\n".to_string(),
        3 if command == "query" => {
            "WARNING: --keep_going specified, ignoring errors. Results may be inaccurate\n".into()
        }
        3 => "ERROR: Build completed, 1 test FAILED, 1 total action\n".to_string(),
        4 => "ERROR: No test targets were found, yet testing was requested\n".to_string(),
        7 if command == "query" => {
            "ERROR: Evaluation of query failed: errors were encountered while computing transitive closure\n".into()
        }
        7 => "ERROR: Analysis of target failed; build aborted\n".to_string(),
        8 => {
            format!("\nBazel caught interrupt signal; cancelling pending invocation.\n\nERROR: {command} interrupted\n")
        }
        9 => "Another command (pid=1) is running. Exiting immediately.\n".to_string(),
        33 => "FATAL: bazel ran out of memory and crashed. Printing stack trace:\n\
               java.lang.OutOfMemoryError: Java heap space\n"
            .to_string(),
        36 => "ERROR: Local environmental error: No space left on device\n".to_string(),
        37 => "FATAL: bazel crashed due to an internal error. Printing stack trace:\n\
               java.lang.RuntimeException: Unrecoverable error while evaluating node (fake-bazel)\n"
            .to_string(),
        39 => "ERROR: Failed to fetch blobs because they do not exist remotely. Build without the Bytes does not work \
               if your remote cache evicts blobs during builds\n"
            .to_string(),
        _ => format!("ERROR: fake-bazel: scripted exit {code}\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_texts() {
        assert_eq!(name(0), "SUCCESS");
        assert_eq!(name(8), "INTERRUPTED");
        assert_eq!(name(33), "OOM_ERROR");
        assert_eq!(name(99), "UNKNOWN");
        assert!(crashes_server(33) && crashes_server(37) && !crashes_server(1));
        assert_eq!(default_text(1, "build"), "ERROR: Build did NOT complete successfully\n");
        assert!(default_text(3, "query").contains("--keep_going"));
        assert!(default_text(33, "build").contains("ran out of memory"));
        assert!(default_text(8, "query").contains("ERROR: query interrupted"));
        assert!(default_text(0, "build").is_empty());
    }
}
