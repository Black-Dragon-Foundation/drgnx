//! The command of a debug job: the stage's own command (it builds what is debugged, its output in the log), then the
//! debug adapter in its place, on the container's stdio, which is the debug stream ([`crate::serve::stream`]).
//!
//! test-pattern: [D] the script run by the test machine's `sh`.

/// WORD as `sh` reads it, one word.
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// STAGE's command wrapped to run ADAPTER after it. The adapter's program is looked for first, so a job whose image has
/// none fails at once and says so. The stage's command reads nothing and writes to the log. No braces in the script: a
/// pack job's words are expanded after this.
pub(super) fn wrap(adapter: &[String], stage: Vec<String>) -> Vec<String> {
    let program = quoted(adapter.first().map_or("", String::as_str));
    let exec: Vec<String> = adapter.iter().map(|w| quoted(w)).collect();
    let script = format!(
        "if ! command -v {program} >/dev/null 2>&1; then echo \"drgnx: the job's image has no debug adapter \"{program} >&2; exit 127; fi\n\
         \"$@\" </dev/null >&2 || exit $?\n\
         exec {}",
        exec.join(" ")
    );
    let mut words = vec!["sh".into(), "-c".into(), script, "drgnx-debug".into()];
    words.extend(stage);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(b: &saman::Blocking, words: &[String]) -> (Option<i32>, String, String) {
        let out = draugr::run(
            b,
            draugr::Spec {
                program: words[0].clone().into(),
                args: words[1..].iter().map(Into::into).collect(),
                env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                cwd: None,
                stdin_null: true,
                pass_fds: vec![],
                new_session: false,
            },
            std::time::Duration::from_secs(30),
        )
        .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    // [D] The stage's command runs first with its output on stderr, then the adapter has stdout to itself.
    #[test]
    fn the_stage_runs_first_then_the_adapter_has_stdout() {
        saman::entry(|b| {
            let argv = wrap(
                &words(&["echo", "it's the adapter"]),
                words(&["echo", "built"]),
            );
            let (code, out, err) = run(b, &argv);
            assert_eq!(code, Some(0));
            assert_eq!(out, "it's the adapter\n");
            assert!(err.contains("built"), "{err}");
        })
        .unwrap();
    }

    // [D] A stage that fails starts no adapter; an image with no adapter says so and runs no stage.
    #[test]
    fn a_failed_stage_and_a_missing_adapter_start_nothing() {
        saman::entry(|b| {
            let argv = wrap(&words(&["echo", "adapter"]), words(&["false"]));
            let (code, out, _) = run(b, &argv);
            assert_eq!((code, out.as_str()), (Some(1), ""));
            let argv = wrap(&words(&["no-such-adapter"]), words(&["echo", "built"]));
            let (code, out, err) = run(b, &argv);
            assert_eq!(code, Some(127));
            assert_eq!(out, "");
            assert!(err.contains("no debug adapter"), "{err}");
            assert!(!err.contains("built"), "the stage did not run: {err}");
        })
        .unwrap();
    }
}
