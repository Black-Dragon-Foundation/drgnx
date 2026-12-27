//! The runner model's invariants (prevention D; batch D2 holds I1 and I3, `docs/develop/testing.md`, "The runner model").

use super::super::*;
use super::world::{Snapshot, World};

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

/// I7 (after every step): no job waits, detached, for an attempt that nothing will end: the attempt protocol holds it open,
/// or its log is being read.
pub fn detached_are_held(w: &World) {
    let left =
        w.q.core(|st| -> Vec<String> { Queue::unheld(st).iter().map(|j| j.id.clone()).collect() });
    assert!(
        left.is_empty(),
        "I7: detached, and nothing will end the wait: {left:?}\n{}",
        w.trace.join("\n")
    );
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

/// I8 (after every step): no runner has two attempts of a job that have not ended, by the runner's own records. The one
/// exception: the hub offered the next one after its whole wait for the end of the stopped one ([`World::let_go`]).
pub fn one_attempt_there(b: &saman::Blocking, w: &World) {
    for (i, r) in w.runners.iter().enumerate() {
        for (job, ns) in w.live(b, i) {
            let newest = ns.last().copied();
            let beside: Vec<u32> = ns
                .into_iter()
                .filter(|n| Some(*n) != newest && !w.let_go.contains(&(r.name, job.clone(), *n)))
                .collect();
            assert!(
                beside.is_empty(),
                "I8: {} has the attempts {beside:?} of {job} beside {newest:?}\n{}",
                r.name,
                w.trace.join("\n")
            );
        }
    }
}

/// I2 (at the end of the calm suffix, every runner dialled and the network drained): each runner is in rotation, or out
/// of it with a reason that names what lifts it; none is left unlinked.
pub fn runners_end(w: &World) {
    use runstav::methods::runners::RunnerStatus as S;
    for r in &w.runners {
        let row = w.q.runner_on_owner(r.name);
        let ok = match row.as_ref().map(|r| &r.state) {
            Some(S::Ready) => true,
            Some(S::Benched { reason, .. }) => !reason.is_empty(),
            Some(
                S::Unproven { .. } | S::OldProtocol { .. } | S::NeedsLogin { .. } | S::NeedsKeys,
            ) => true,
            _ => false,
        };
        assert!(
            ok,
            "I2: runner {} ended the calm suffix as {:?}\n{}",
            r.name,
            row.map(|r| r.state),
            w.trace.join("\n")
        );
    }
}

/// I4 (on a restart of WHAT, a `serve` or the hub): a second restart at once changes no job's phase on the hub and no
/// attempt record on any runner (ONCE: after the first, TWICE: after the second).
pub fn same_after_restart(w: &World, what: &str, once: &Snapshot, twice: &Snapshot) {
    assert_eq!(
        once.0,
        twice.0,
        "I4: a second {what} restart changed a job's phase\n{}",
        w.trace.join("\n")
    );
    assert_eq!(
        once.1,
        twice.1,
        "I4: a second {what} restart changed an attempt record\n{}",
        w.trace.join("\n")
    );
}

/// I6 (at the end of the calm suffix, where the user resumed every job and each thaw works): no job's processes stand
/// still, so no thaw that the hub decided was lost.
pub fn none_frozen(w: &World) {
    for r in &w.runners {
        let frozen = saman::lock(&r.calls).frozen.clone();
        assert!(
            frozen.is_empty(),
            "I6: {frozen:?} stand still on {} after every job was resumed\n{}",
            r.name,
            w.trace.join("\n")
        );
    }
}
