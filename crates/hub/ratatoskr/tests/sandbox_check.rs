//! `ratatoskr sandbox check` and the doctor's `sandbox` section through the real binary, in the reduced tier (the
//! container has no bwrap that works; the full tier's real run is the row `linux/works`, Task 14).
// Linux only: the reduced tier is Linux's (Android: no backend; fails closed).
#![cfg(target_os = "linux")]

use ratatoskr::proc::Output;
use std::process::Stdio;

const RATATOSKR: &str = env!("CARGO_BIN_EXE_ratatoskr");

fn abi_9(test: &str) -> bool {
    let abi = gleipnir::landlock::kernel_abi();
    if abi < 9 {
        annall::err_line(&format!(
            "SKIP {test}: the kernel's Landlock ABI is {abi}, the reduced tier needs 9"
        ));
    }
    abi >= 9
}

fn run(b: &saman::Blocking, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    ratatoskr::proc::Command::new(RATATOSKR)
        .args(args)
        .env_clear()
        .env(stig::HOME_VAR, home.path())
        .env(stig::Xdg::State.var(), home.path().join("s"))
        .env(stig::SYSTEM_RUNTIME_VAR, home.path().join("r"))
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .output(b)
        .unwrap()
}

#[test]
fn the_reduced_tier_passes_the_real_probe() {
    saman::entry(|b| {
        if !abi_9("the_reduced_tier_passes_the_real_probe") {
            return;
        }
        let out = run(b, &["sandbox", "check", "--tier", "reduced", "--json"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {} {stderr}", String::from_utf8_lossy(&out.stdout)));
        assert_eq!(v["ok"], true, "{v} {stderr}");
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(v["backend"], "reduced");
        assert_eq!(v["reason"], serde_json::Value::Null);
        assert_eq!(v["layers"]["landlock"], "enforced", "{v}");
        assert_eq!(v["layers"]["seccomp"], true);
        assert!(v["landlock_abi"].as_u64().unwrap() >= 9);

        assert_eq!(
            v["pins_note"],
            ratatoskr::sandbox_settings::REDUCED_CANNOT_PIN
        );

        // the backend's line, then the note on what the reduced tier cannot pin (design §13)
        let out = run(b, &["sandbox", "check", "--tier", "reduced"]);
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.lines();
        let first = lines.next().unwrap_or_default();
        assert!(
            first.starts_with("backend reduced: ok (Landlock ABI "),
            "{text}"
        );
        assert!(first.ends_with(", seccomp)"), "{text}");
        assert_eq!(
            lines.collect::<Vec<_>>(),
            [ratatoskr::sandbox_settings::REDUCED_CANNOT_PIN],
            "{text}"
        );
    })
    .unwrap();
}

/// The probe leaves nothing behind in the temp dir.
#[test]
fn the_probe_dir_is_removed() {
    saman::entry(|b| {
        if !abi_9("the_probe_dir_is_removed") {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let out = ratatoskr::proc::Command::new(RATATOSKR)
            .args(["sandbox", "check", "--tier", "reduced"])
            .env_clear()
            .env("TMPDIR", tmp.path())
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .output(b)
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{:?}", out);
        assert_eq!(eitri::fs::read_dir(b, tmp.path()).unwrap().count(), 0);
    })
    .unwrap();
}

#[test]
fn doctor_json_has_the_sandbox_section() {
    saman::entry(|b| {
        let out = run(b, &["doctor", "--json"]);
        assert_eq!(out.status.code(), Some(0));
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let s = &v["sandbox"];
        for key in [
            "backend",
            "version",
            "ok",
            "reason",
            "fix",
            "landlock_abi",
            "in_use",
        ] {
            assert!(s.get(key).is_some(), "{key} in {s}");
        }
        assert_eq!(s["in_use"], true);
        // full tier here: ok, or a reason (the container comes first); never both
        assert_eq!(s["reason"].is_null(), s["ok"] == true, "{s}");
        let text = String::from_utf8(run(b, &["doctor"]).stdout).unwrap();
        assert!(text.contains("job sandbox backend: "), "{text}");
    })
    .unwrap();
}

/// The editor waits 2 s for `doctor --json`. A start that fails at once (bwrap in a container cannot mount /proc) must
/// not wait out the kill grace for a child nobody has reaped. A timing test: the elapsed time is the assertion.
#[test]
#[ignore = "timing: doctor answers within the editor's wait"]
fn doctor_json_answers_within_the_editors_wait() {
    saman::entry(|b| {
        let start = stund::real::instant();
        let out = run(b, &["doctor", "--json"]);
        assert!(
            start.elapsed() < std::time::Duration::from_millis(2500),
            "doctor took {:?}",
            start.elapsed()
        );
        assert_eq!(out.status.code(), Some(0));
    })
    .unwrap();
}

/// A bwrap that is not there: the full tier is refused with a reason (and the exit says so), never the reduced tier.
#[cfg(feature = "test-hooks")]
#[test]
fn the_full_tier_without_a_trusted_bwrap_says_why() {
    saman::entry(|b| {
        let out = run(b, &["sandbox", "check", "--bwrap", "/nonexistent/bwrap"]);
        assert_eq!(out.status.code(), Some(1));
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.starts_with("not available: "), "{text}");
        let out = run(
            b,
            &[
                "sandbox",
                "check",
                "--bwrap",
                "/nonexistent/bwrap",
                "--json",
            ],
        );
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["backend"], "none");
        assert!(v["reason"].as_str().is_some_and(|r| !r.is_empty()), "{v}");
    })
    .unwrap();
}
