//! test-pattern: pure (D) and property (P): the allocation of the pool's tokens is work-conserving, serves each job's
//! measured parallelism first, and is ordered (priority, dependents, gain). Memory is no term of it (the allocator design, 5.3.3). Nothing
//! is read and nothing sleeps; every figure is a number the test gives.

use forseti::Priority;
use forseti::alloc::{PoolJob, Shares, share};
use proptest::prelude::*;

fn job(id: &str, p: Priority, dependents: u32, remaining_s: f64, parallel: Option<f64>) -> PoolJob {
    PoolJob {
        id: id.into(),
        priority: p,
        dependents,
        remaining_s,
        parallel,
        frozen: false,
    }
}

fn bound(j: &PoolJob, total: u32) -> u32 {
    j.parallel.map_or(total, |p| p.ceil() as u32).max(1)
}

/// [D] pure: a build that two jobs wait for takes the spare tokens before the test that nobody waits for; a P2 job that
/// arrives takes its tokens at once; when the build ends its tokens go to the test, and what is past the measures is
/// spread.
/// The total is 12, each job's first process included.
#[test]
fn three_jobs_on_a_fake_machine_follow_the_order_and_waste_nothing() {
    let build = job("build", Priority::P4, 2, 600.0, Some(8.0));
    let test = job("test", Priority::P4, 0, 600.0, Some(8.0));
    let lint = job("lint", Priority::P2, 0, 60.0, Some(2.0));
    let s = share(&[build.clone(), test.clone()], 12);
    assert_eq!(s.tokens, vec![8, 4], "the build fills first");
    assert_eq!(s.spare_cores, 0);
    // the P2 job arrives: it is served first, the build keeps its bound, the test gives way
    let s = share(&[build.clone(), test.clone(), lint.clone()], 12);
    assert_eq!(s.tokens, vec![8, 2, 2]);
    // the build ends: the test grows to its measure, and the two tokens left go one to each job
    let s = share(&[test, lint], 12);
    assert_eq!(s.tokens, vec![9, 3]);
    assert_eq!(s.spare_cores, 0);
}

/// [D] pure: priority comes before the critical path, and the critical path before the gain.
#[test]
fn the_order_is_priority_then_dependents_then_gain() {
    // two jobs, one extra token
    let low_waited = job("a", Priority::P4, 5, 100.0, Some(4.0));
    let high = job("b", Priority::P2, 0, 100.0, Some(4.0));
    assert_eq!(share(&[low_waited, high], 3).tokens, vec![1, 2]);
    let few = job("a", Priority::P4, 1, 9000.0, Some(4.0));
    let many = job("b", Priority::P4, 3, 10.0, Some(4.0));
    assert_eq!(share(&[few, many], 3).tokens, vec![1, 2]);
    let long = job("a", Priority::P4, 0, 1000.0, Some(8.0));
    let short = job("b", Priority::P4, 0, 100.0, Some(8.0));
    // two extras: the long one takes the first, and still gains more (1000 × 1/6 against 100 × 1/2) for the second
    assert_eq!(share(&[long, short], 4).tokens, vec![3, 1]);
}

/// [D] pure (H1 of the 2026-12-21 audit): a job with no measured parallelism takes every token of the total, as many as
/// a big build can use; no memory figure takes any away.
#[test]
fn an_unbounded_job_takes_the_whole_total() {
    let build = job("build", Priority::P4, 2, 600.0, None);
    assert_eq!(share(std::slice::from_ref(&build), 24).tokens, vec![24]);
}

/// [D] pure (the desktop, 2026-12-24: a build ran on one token of 24 for hours, because the passes before it had one): the
/// measured parallelism is a job's first share and no limit. A build measured at 1, alone, holds the whole total, so its
/// next pass can show more.
#[test]
fn a_lone_job_holds_every_token_whatever_its_measured_parallelism() {
    let build = job("build", Priority::P4, 2, 600.0, Some(1.0));
    let s = share(std::slice::from_ref(&build), 24);
    assert_eq!(s.tokens, vec![24]);
    assert_eq!(s.spare_cores, 0);
}

/// [D] pure: the tokens past the measured parallelism go to the jobs evenly, so one high-priority job that cannot use
/// them does not keep them from a build; and a job that can use them all takes them back.
#[test]
fn the_tokens_past_the_measures_are_spread_and_given_back() {
    let build = job("build", Priority::P4, 2, 600.0, Some(1.0));
    let lint = job("lint", Priority::P2, 0, 60.0, Some(2.0));
    let s = share(&[build.clone(), lint], 13);
    assert_eq!(s.tokens, vec![6, 7]);
    let wide = job("wide", Priority::P4, 0, 600.0, None);
    assert_eq!(share(&[build, wide], 24).tokens, vec![1, 23]);
}

/// [D] pure: every job keeps its own first process even when the total is smaller than the jobs.
#[test]
fn every_job_keeps_one_token() {
    let j = job("a", Priority::P4, 0, 100.0, Some(16.0));
    let many = [j.clone(), j.clone(), j];
    assert_eq!(share(&many, 1).tokens, vec![1, 1, 1]);
}

/// [D] pure (the allocator design, 5.3.5: a freeze takes back the job's tokens): a frozen job holds no token, not even its
/// first process's, and its share goes to the jobs that run.
#[test]
fn a_frozen_job_has_no_token() {
    let mut cold = job("frozen", Priority::P2, 0, 100.0, Some(8.0));
    cold.frozen = true;
    let warm = job("runs", Priority::P4, 0, 100.0, Some(8.0));
    let s = share(&[cold, warm], 6);
    assert_eq!(s.tokens, vec![0, 6]);
    assert_eq!(s.spare_cores, 0);
}

#[derive(Debug, Clone)]
struct Spec {
    p: u8,
    dependents: u32,
    remaining: u32,
    parallel: Option<u32>,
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
            frozen: false,
        })
        .collect()
}

fn spec() -> impl Strategy<Value = Spec> {
    (0u8..5, 0u32..5, 1u32..1000, proptest::option::of(1u32..17)).prop_map(
        |(p, dependents, remaining, parallel)| Spec {
            p,
            dependents,
            remaining,
            parallel,
        },
    )
}

proptest! {
    /// [P] For any jobs and total: each job has at least its own process; the total is never passed; the answer is the
    /// same for the same input; no token is left; and a job has more than its measure only when every job has its own,
    /// with the tokens past the measures spread evenly.
    #[test]
    fn shares_are_work_conserving_measured_first_and_deterministic(
        specs in proptest::collection::vec(spec(), 1..6),
        total in 1u32..40,
    ) {
        let jobs = jobs_of(&specs);
        let s: Shares = share(&jobs, total);
        prop_assert_eq!(&s, &share(&jobs, total));
        prop_assert_eq!(s.tokens.len(), jobs.len());
        let cap = total.max(u32::try_from(jobs.len()).unwrap_or(u32::MAX));
        let used: u32 = s.tokens.iter().sum();
        prop_assert_eq!(used, cap, "no token is left: {:?}", s);
        prop_assert_eq!(s.spare_cores, 0);
        prop_assert!(s.tokens.iter().all(|t| *t >= 1), "{:?}", s);
        // how far each job is past its measure (under it: negative)
        let past: Vec<i64> = jobs
            .iter()
            .zip(&s.tokens)
            .map(|(j, t)| i64::from(*t) - i64::from(bound(j, total)))
            .collect();
        let (least, most) = (past.iter().min().unwrap(), past.iter().max().unwrap());
        prop_assert!(*most <= 0 || (*least >= 0 && most - least <= 1), "{:?}: {:?}", past, s);
    }

    /// [P] With one extra token, the token goes to the first job in the order (priority, dependents, gain, then the
    /// earlier one) among those under their measure, or among all when each has its own.
    #[test]
    fn the_one_spare_token_goes_first_in_the_order(
        specs in proptest::collection::vec(spec(), 1..6),
    ) {
        let jobs = jobs_of(&specs);
        let total = u32::try_from(jobs.len()).unwrap() + 1;
        let s = share(&jobs, total);
        let mut best: Option<usize> = None;
        let none_under = jobs.iter().all(|j| bound(j, total) < 2);
        for (i, j) in jobs.iter().enumerate() {
            if bound(j, total) < 2 && !none_under {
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
        prop_assert_eq!(s.tokens[best.unwrap()], 2, "{:?}", s);
    }
}
