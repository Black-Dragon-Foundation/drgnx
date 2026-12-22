//! Where the parallelism a job in the jobserver had is recorded.
//!
//! test-pattern: [D] `serve` driven by hand on the fake platform.

use super::*;

/// [D] (the proof run ipf11: no cargo job's `result.json` had `parallel`, though serve put it in the `finished` frame) The
/// parallelism a job in the jobserver had is in the attempt's `result.json` too, the file a proof reads on the runner.
#[test]
fn a_job_in_the_jobserver_has_its_parallelism_in_its_result_file() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let mut spec = super::super::tests_spec();
        spec.derived.jobserver = true;
        offer_and_start(b, &mut s, &out, &spec);
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        out.take();
        saman::lock(&calls).rustc = 4;
        s.ready(b);
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            br#"{"verdict":"Pass"}"#,
        )
        .unwrap();
        saman::lock(&up).clear();
        assert!(s.pump(b, true) == Next::Go);
        let text = eitri::read_string(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            eitri::SMALL_FILE,
        )
        .unwrap();
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(file["verdict"], "Pass", "{text}");
        assert_eq!(file["parallel"]["peak_rustc"], 4, "{text}");
        s.cleanup(b);
    })
    .unwrap();
}

/// [D] (desktop, 2026-12-22: "no frame for 45 s: the link is lost" while the end of another attempt released its pool
/// folders for 58 s; the loop stood still in an event from its first second) The end of an attempt writes no file on the
/// loop: the write of `result.json` syncs, and a sync waits behind every other write of the disk (a release, a merge).
/// It goes in the end's call; the loop, marked as the control plane in strict mode, only sends.
#[test]
fn the_end_of_an_attempt_writes_its_result_file_off_the_loop() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let mut spec = super::super::tests_spec();
        spec.derived.jobserver = true;
        offer_and_start(b, &mut s, &out, &spec);
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        eitri::fs::remove_file(b, dir.join(RESULT)).unwrap();
        out.take();
        saman::lock(&calls).rustc = 4;
        s.ready(b);
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            br#"{"verdict":"Pass"}"#,
        )
        .unwrap();
        saman::lock(&up).clear();
        saman::plane::strict(true);
        let ended = {
            let _plane = saman::plane::enter("serve-loop");
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.pump(b, true) == Next::Go))
        };
        saman::plane::strict(false);
        assert!(
            matches!(ended, Ok(true)),
            "a blocking call on the loop at the end of an attempt"
        );
        let text = eitri::read_string(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            eitri::SMALL_FILE,
        )
        .unwrap();
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(file["parallel"]["peak_rustc"], 4, "{text}");
        s.cleanup(b);
    })
    .unwrap();
}
