//! test-pattern: pure (D) and property (P): the allocation of the pool's tokens is work-conserving, bounded by each job's
//! parallelism, and ordered (priority, dependents, gain); and a pool job's memory cap follows its tokens. Nothing is read
//! and nothing sleeps; every figure is a number the test gives.

use forseti::Priority;
use forseti::alloc::{PoolJob, Room, Shares, pool_cap, share};
use proptest::prelude::*;

fn job(id: &str, p: Priority, dependents: u32, remaining_s: f64, parallel: Option<f64>) -> PoolJob {
    PoolJob {
        id: id.into(),
        priority: p,
        dependents,
        remaining_s,
        parallel,
        unit_mib: 1024,
        frozen: false,
    }
}

fn room(cores: u32) -> Room {
    Room {
        cores,
        mem_mib: 1_000_000,
        waiting_p12_cores: 0,
    }
}

fn bound(j: &PoolJob, r: &Room) -> u32 {
    j.parallel.map_or(r.cores, |p| p.ceil() as u32).max(1)
}

/// [D] pure: a build that two jobs wait for takes the spare tokens before the test that nobody waits for; a P2 job that
/// arrives takes its tokens at once; when the build ends its tokens go to the test, and what no job can use is spare for
/// an admission. The cores are 12, each job's first process included.
#[test]
fn three_jobs_on_a_fake_machine_follow_the_order_and_waste_nothing() {
    let r = room(12);
    let build = job("build", Priority::P4, 2, 600.0, Some(8.0));
    let test = job("test", Priority::P4, 0, 600.0, Some(8.0));
    let lint = job("lint", Priority::P2, 0, 60.0, Some(2.0));
    let s = share(&[build.clone(), test.clone()], &r);
    assert_eq!(s.tokens, vec![8, 4], "the build fills first");
    assert_eq!(s.spare_cores, 0);
    // the P2 job arrives: it is served first, the build keeps its bound, the test gives way
    let s = share(&[build.clone(), test.clone(), lint.clone()], &r);
    assert_eq!(s.tokens, vec![8, 2, 2]);
    // the build ends: the test grows to its bound, and the rest is spare
    let s = share(&[test, lint], &r);
    assert_eq!(s.tokens, vec![8, 2]);
    assert_eq!(s.spare_cores, 2);
}

/// [D] pure: priority comes before the critical path, and the critical path before the gain.
#[test]
fn the_order_is_priority_then_dependents_then_gain() {
    let r = room(3); // two jobs, one extra token
    let low_waited = job("a", Priority::P4, 5, 100.0, Some(4.0));
    let high = job("b", Priority::P2, 0, 100.0, Some(4.0));
    assert_eq!(share(&[low_waited, high], &r).tokens, vec![1, 2]);
    let few = job("a", Priority::P4, 1, 9000.0, Some(4.0));
    let many = job("b", Priority::P4, 3, 10.0, Some(4.0));
    assert_eq!(share(&[few, many], &r).tokens, vec![1, 2]);
    let long = job("a", Priority::P4, 0, 1000.0, Some(8.0));
    let short = job("b", Priority::P4, 0, 100.0, Some(8.0));
    // two extras: the long one takes the first, and still gains more (1000 × 1/6 against 100 × 1/2) for the second
    let r4 = room(4);
    assert_eq!(share(&[long, short], &r4).tokens, vec![3, 1]);
}

/// [D] pure: the memory of an extra token limits the tokens, and a token that one job cannot afford goes to a job that can.
#[test]
fn memory_limits_the_tokens_and_the_spare_is_told() {
    let mut big = job("big", Priority::P4, 0, 100.0, Some(16.0));
    big.unit_mib = 2048;
    let r = Room {
        cores: 16,
        mem_mib: 4096,
        waiting_p12_cores: 0,
    };
    let s = share(std::slice::from_ref(&big), &r);
    assert_eq!(s.tokens, vec![3]);
    assert_eq!((s.spare_cores, s.spare_mib), (13, 0));
    // the first in the order cannot afford its token; the next one can
    let mut small = job("small", Priority::P5, 0, 100.0, Some(16.0));
    small.unit_mib = 512;
    let r = Room {
        cores: 4,
        mem_mib: 1024,
        waiting_p12_cores: 0,
    };
    let mut first = big.clone();
    first.unit_mib = 4096;
    assert_eq!(share(&[first, small], &r).tokens, vec![1, 3]);
}

/// [D] pure: the cores a waiting P1 or P2 job needs are left for it, and every job keeps its own first process even when
/// the room is smaller than the jobs.
#[test]
fn waiting_p12_jobs_keep_their_cores_and_every_job_keeps_one_token() {
    let j = job("a", Priority::P4, 0, 100.0, Some(16.0));
    let r = Room {
        cores: 8,
        mem_mib: 1_000_000,
        waiting_p12_cores: 4,
    };
    assert_eq!(share(std::slice::from_ref(&j), &r).tokens, vec![4]);
    let many = [j.clone(), j.clone(), j];
    assert_eq!(share(&many, &room(1)).tokens, vec![1, 1, 1]);
}

/// [D] pure (the allocator design, 5.3.5: a freeze takes back the job's tokens): a frozen job holds no token, not even its
/// first process's, and its share goes to the jobs that run.
#[test]
fn a_frozen_job_has_no_token() {
    let mut cold = job("frozen", Priority::P2, 0, 100.0, Some(8.0));
    cold.frozen = true;
    let warm = job("runs", Priority::P4, 0, 100.0, Some(8.0));
    let s = share(&[cold, warm], &room(6));
    assert_eq!(s.tokens, vec![0, 6]);
    assert_eq!(s.spare_cores, 0);
}

#[derive(Debug, Clone)]
struct Spec {
    p: u8,
    dependents: u32,
    remaining: u32,
    parallel: Option<u32>,
    unit: u64,
}

fn priority(n: u8) -> Priority {
    Priority::ALL[usize::from(n % 5)]
}

fn jobs_of(specs: &[Spec]) -> Vec<PoolJob> {
    specs
        .iter()
        .enumerate()
        .map(|(i, s)| PoolJob {
            id: format!("j{i}"),
            priority: priority(s.p),
            dependents: s.dependents,
            remaining_s: f64::from(s.remaining),
            parallel: s.parallel.map(f64::from),
            unit_mib: s.unit,
            frozen: false,
        })
        .collect()
}

fn spec() -> impl Strategy<Value = Spec> {
    (
        0u8..5,
        0u32..5,
        1u32..1000,
        proptest::option::of(1u32..17),
        256u64..4096,
    )
        .prop_map(|(p, dependents, remaining, parallel, unit)| Spec {
            p,
            dependents,
            remaining,
            parallel,
            unit,
        })
}

fn total(r: &Room, n: usize) -> u32 {
    r.cores
        .saturating_sub(r.waiting_p12_cores)
        .max(u32::try_from(n).unwrap_or(u32::MAX))
}

proptest! {
    /// [P] For any jobs and room: each job has at least its own process and at most its bound; the cores and the memory
    /// of the room are never passed; the answer is the same for the same input; and it is work-conserving: a core is
    /// left only when every job is at its bound or cannot afford its next token.
    #[test]
    fn shares_are_bounded_work_conserving_and_deterministic(
        specs in proptest::collection::vec(spec(), 1..6),
        cores in 1u32..40,
        mem in 0u64..30_000,
        waiting in 0u32..8,
    ) {
        let jobs = jobs_of(&specs);
        let r = Room { cores, mem_mib: mem, waiting_p12_cores: waiting };
        let s: Shares = share(&jobs, &r);
        prop_assert_eq!(&s, &share(&jobs, &r));
        prop_assert_eq!(s.tokens.len(), jobs.len());
        let cap = total(&r, jobs.len());
        let used_cores: u32 = s.tokens.iter().sum();
        prop_assert!(used_cores <= cap, "{:?} cap {}", s, cap);
        let used_mem: u64 = jobs
            .iter()
            .zip(&s.tokens)
            .map(|(j, t)| u64::from(t - 1) * j.unit_mib)
            .sum();
        prop_assert!(used_mem <= mem);
        for (j, t) in jobs.iter().zip(&s.tokens) {
            prop_assert!(*t >= 1 && *t <= bound(j, &r).max(1), "{:?} {}", j, t);
        }
        prop_assert_eq!(s.spare_mib, mem - used_mem);
        prop_assert_eq!(s.spare_cores, r.cores.saturating_sub(r.waiting_p12_cores).saturating_sub(used_cores));
        if used_cores < cap {
            for (j, t) in jobs.iter().zip(&s.tokens) {
                prop_assert!(
                    *t == bound(j, &r).max(1) || j.unit_mib > mem - used_mem,
                    "a core is free while {:?} (tokens {}) could use it: {:?}", j, t, s
                );
            }
        }
    }

    /// [P] With one extra token and room for it, the token goes to the first job in the order (priority, dependents, gain,
    /// then the earlier one) among those that can still use one.
    #[test]
    fn the_one_spare_token_goes_first_in_the_order(
        specs in proptest::collection::vec(spec(), 1..6),
    ) {
        let jobs = jobs_of(&specs);
        let r = room(u32::try_from(jobs.len()).unwrap() + 1);
        let s = share(&jobs, &r);
        let mut best: Option<usize> = None;
        for (i, j) in jobs.iter().enumerate() {
            if bound(j, &r) < 2 {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => {
                    let o = &jobs[b];
                    // the gain of the first extra token is half the time left: the time left orders it
                    let (gj, go) = (j.remaining_s as u64, o.remaining_s as u64);
                    (j.priority.number(), std::cmp::Reverse(j.dependents), std::cmp::Reverse(gj))
                        < (o.priority.number(), std::cmp::Reverse(o.dependents), std::cmp::Reverse(go))
                }
            };
            if better {
                best = Some(i);
            }
        }
        match best {
            Some(b) => prop_assert_eq!(s.tokens[b], 2, "{:?}", s),
            None => prop_assert_eq!(s.tokens.iter().sum::<u32>(), u32::try_from(jobs.len()).unwrap()),
        }
    }

    /// [P] A pool job's cap is at least its base, grows with its tokens and never passes the machine's room (unless the
    /// base itself does).
    #[test]
    fn the_cap_follows_the_tokens_and_stays_in_the_room(
        base in 512u64..8000,
        tokens in 1u32..40,
        units in proptest::collection::vec(256u64..4000, 0..6),
        unit in 256u64..4000,
        hard in 512u64..60_000,
    ) {
        let mut named: Vec<(String, u64)> = units.iter().map(|u| (String::new(), *u)).collect();
        named.sort_by_key(|u| std::cmp::Reverse(u.1));
        let cap = pool_cap(base, tokens, &named, unit, hard);
        prop_assert!(cap >= base);
        prop_assert!(cap <= hard.max(base));
        prop_assert!(pool_cap(base, tokens + 1, &named, unit, hard) >= cap);
        prop_assert_eq!(pool_cap(base, 1, &named, unit, hard), base);
        // an extra token costs memory while the room has it (the stub passed this property without this line)
        if tokens > 1 && hard > base {
            prop_assert!(cap > base);
        }
    }
}

/// [D] pure: one token is the base; each extra token adds the biggest measured unit peaks, then the unit figure; the room
/// of the machine is the top; the base is the floor.
#[test]
fn a_pool_jobs_cap_is_the_base_plus_the_units_of_its_extra_tokens() {
    let units = vec![
        ("a".to_string(), 900),
        ("b".to_string(), 800),
        ("c".to_string(), 700),
    ];
    assert_eq!(pool_cap(4000, 1, &units, 500, 100_000), 4000);
    assert_eq!(pool_cap(4000, 4, &units, 500, 100_000), 6400);
    // past the list a token counts the smaller of the last peak and the unit figure
    assert_eq!(pool_cap(4000, 6, &units, 500, 100_000), 7400);
    assert_eq!(pool_cap(4000, 6, &units, 500, 5000), 5000);
    assert_eq!(
        pool_cap(4000, 6, &units, 500, 3000),
        4000,
        "never under the base"
    );
}
