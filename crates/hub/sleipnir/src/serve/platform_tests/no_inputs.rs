//! A start of a job that reads a tree, with no inputs synced (empty checkout, 2026-12-20).
//!
//! test-pattern: [D] `serve` driven by hand with the fake platform.

use super::*;

/// [D] A check's stage (a pack job that builds no artifact) runs on its tree's synced inputs (`sync-have`, then the
/// checkout). One that the hub starts with no inputs synced ends `infra: setup` and is never launched: on the attempt's
/// empty source it ran and failed as the project's own error ("could not find `Cargo.toml` in `/work`", three checks on
/// 2026-12-20).
#[test]
fn a_stage_started_with_no_inputs_is_never_launched() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let mut spec = super::super::tests_spec();
        spec.derived.expand = true;
        offer_and_start(b, &mut s, &out, &spec);
        assert!(
            saman::lock(&calls).launched.is_empty(),
            "launched on an empty source"
        );
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        let result = eitri::read_string(
            b,
            std::path::Path::new(&dir.join(RESULT)),
            eitri::SMALL_FILE,
        )
        .unwrap_or_default();
        assert!(
            result.contains("infra: setup"),
            "it ends infra: setup: {result}"
        );
        let log = eitri::read_string(
            b,
            std::path::Path::new(&dir.join(attempts::LOG)),
            eitri::SMALL_FILE,
        )
        .unwrap_or_default();
        assert!(log.contains("no inputs"), "its log says why: {log}");
    })
    .unwrap();
}
