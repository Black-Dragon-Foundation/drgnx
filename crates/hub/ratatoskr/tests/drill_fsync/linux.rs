//! What the evidence of a late answer reads of Linux.

use super::*;

/// A row that fails for time says what each thread did at that moment, in the jobs service too, and how long the machine's
/// work waited for the disk: without them nobody can say if the machine or the product was late.
#[test]
fn the_evidence_of_a_late_answer_has_the_threads_of_the_jobs_service_and_the_pressure() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (hub, socket, _ctl, _held) = held_hub(b, &root);
        let said = hub.machine_evidence(b);
        let has = |start: &str, part: &str| {
            assert!(
                said.iter()
                    .any(|l| l.starts_with(start) && l.contains(part)),
                "no line `{start}` with `{part}`: {said:#?}"
            );
        };
        for of in ["cpu", "io", "memory"] {
            has(&format!("pressure {of}: "), "avg10=");
        }
        has("hub (pid ", " state=");
        has("service runners (pid ", " state=");
        release(b, &socket);
        hub.end(b);
    })
    .unwrap();
}
