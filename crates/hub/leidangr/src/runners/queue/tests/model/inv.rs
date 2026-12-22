//! The runner model's invariants (prevention D; batch D2 holds I1 and I3, `docs/develop/testing.md`, "The runner model").

use super::super::*;
use super::world::World;

/// I1 (after every step): every job that has not ended has a typed reason. A wait names each machine's refusal, never an
/// empty list; a hold names what it waits for.
pub fn reasons(w: &World) {
    for (id, _) in &w.jobs {
        let Some(j) = w.q.job_on_owner(id) else {
            panic!("I1: job {id} is not in the queue\n{}", w.trace.join("\n"));
        };
        let empty = match &j.phase {
            Phase::Ready {
                why: jb::Why::Machines(each),
                ..
            } => each.is_empty(),
            Phase::Held(jb::Held::Needs(n)) => n.is_empty(),
            Phase::Held(jb::Held::Inputs { waits, .. }) => waits.is_empty(),
            _ => false,
        };
        assert!(
            !empty,
            "I1: job {id} waits with no reason: {:?}\n{}",
            j.phase,
            w.trace.join("\n")
        );
    }
}

/// I3 (at the end of the calm suffix): a job the user stopped is ended, and no unit of it is up on any runner.
pub fn stopped(w: &World) {
    for (id, stopped) in &w.jobs {
        if !stopped {
            continue;
        }
        let ended =
            w.q.job_on_owner(id)
                .is_some_and(|j| j.phase.ended().is_some());
        assert!(
            ended,
            "I3: stopped job {id} did not end: {:?}\n{}",
            w.q.job_on_owner(id).map(|j| j.phase),
            w.trace.join("\n")
        );
        for r in &w.runners {
            let up = saman::lock(&r.up).clone();
            assert!(
                !up.iter().any(|u| u.contains(id.as_str())),
                "I3: a unit of stopped job {id} is up on {}: {up:?}\n{}",
                r.name,
                w.trace.join("\n")
            );
        }
    }
}
