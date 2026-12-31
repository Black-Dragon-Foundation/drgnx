//! The store's cases: one per finding of the queue's review (ORG review 2026-11-28) the store's rules answer, and the
//! rules a wait follows (every machine named, an end when only the user can help, the deadline, the card).

use super::phase::{Class, End, Failure, Held, How, Phase, Site, Stop, Why};
use super::render;
use super::store::Store;
use super::testkit::*;
use super::transition::{Ctx, Effect, Event, transition};
use forseti::{Verdict, WaitReason};

fn phase(s: &Store, id: &str) -> Phase {
    s.get(id)
        .map(|j| j.phase.clone())
        .expect("the job is in the store")
}

fn placed(s: &mut Store, id: &str, site: Site, now: u64) {
    s.apply(id, super::testkit::placed(site, 1, now), &ctx(now))
        .unwrap();
}

fn running_on(s: &mut Store, id: &str, runner: &str, now: u64) {
    placed(s, id, Site::Runner(runner.into()), now);
    s.apply(id, Event::Accepted, &ctx(now)).unwrap();
}

// [D] tmpfs file: every commit is `synchronous = FULL` (the writer thread's one connection), and nothing outward follows
// a placing before the writer acknowledged it. So what a runner reports is in the file a restarted hub reads.
#[test]
fn a_placing_is_in_the_file_a_restarted_hub_reads() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xb", &[]), &ctx(100)).unwrap();
        placed(&mut s, "xa", Site::Local, 101);
        placed(&mut s, "xb", Site::Runner("r1".into()), 101);
        s.apply("xb", Event::Accepted, &ctx(102)).unwrap();
        s.edit("xa", |j| j.placed_why = None).unwrap();
        // what the runner reports is in the file a restarted hub reads
        let r = reload(b, t.path());
        assert_eq!(
            r.get("xb")
                .and_then(|j| j.phase.runner().map(str::to_string))
                .as_deref(),
            Some("r1")
        );
    })
    .unwrap();
}

// [D] pure (temp runtime.db; review finding 1): a build on a runner when the hub restarts comes back detached, and
// passes after the restart (its artifact's copy is the artifact store's, `runners::artifact`)
#[test]
fn a_restart_keeps_a_build_detached_and_its_pass_ends_it() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(build("xb", "kkk"), &ctx(100)).unwrap();
        running_on(&mut s, "xb", "r1", 101);
        let mut s = reload(b, t.path());
        s.restart(&|_| GONE, &ctx(200)).unwrap();
        assert!(
            matches!(phase(&s, "xb"), Phase::Detached { ref runner, .. } if runner == "r1"),
            "{:?}",
            s.get("xb")
        );
        s.apply("xb", Event::Reattached { frozen: None }, &ctx(201))
            .unwrap();
        s.apply("xb", Event::verdict(Verdict::Pass), &ctx(202))
            .unwrap();
        assert!(matches!(
            phase(&s, "xb"),
            Phase::Ended(End {
                verdict: Verdict::Pass,
                ..
            })
        ));
    })
    .unwrap();
}

// [D] pure (review finding 2): a need that ends red ends its consumer in the same write, as infra naming it
#[test]
fn a_need_that_fails_ends_its_consumer_in_the_same_write() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xc", &["xa"]), &ctx(100)).unwrap();
        assert_eq!(phase(&s, "xc"), Phase::Held(Held::Needs(vec!["xa".into()])));
        placed(&mut s, "xa", Site::Local, 101);
        let before = s.version();
        s.apply("xa", Event::verdict(Verdict::Red), &ctx(102))
            .unwrap();
        match phase(&s, "xc") {
            Phase::Ended(End {
                verdict: Verdict::Infra(_),
                how: How::Need { job, verdict },
                ..
            }) => assert_eq!((job.as_str(), verdict), ("xa", Verdict::Red)),
            p => panic!("the consumer ends: {p:?}"),
        }
        assert_eq!(s.version(), before + 1, "one write: one version for both");
    })
    .unwrap();
}

// [D] tmpfs file: a paused dependent still hears of its needs' ends, also after a restart (the index of waiting jobs is
// built again from the paused phase), and its resume holds it for the need that is left
#[test]
fn the_store_tells_a_paused_dependent_that_its_needs_ended() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xb", &[]), &ctx(100)).unwrap();
        s.submit(job("xc", &["xa", "xb"]), &ctx(100)).unwrap();
        let paused = s.apply("xc", Event::Paused { by: "you".into() }, &ctx(101));
        assert!(paused.is_ok(), "a dependent can be paused: {paused:?}");
        placed(&mut s, "xa", Site::Local, 102);
        s.apply("xa", Event::verdict(Verdict::Pass), &ctx(103))
            .unwrap();
        assert_eq!(
            phase(&s, "xc"),
            Phase::Held(Held::Paused {
                by: "you".into(),
                at: 101,
                needs: vec!["xb".into()]
            }),
            "the pass of xa leaves the list"
        );
        let mut s = reload(b, t.path());
        let resumed = s.apply("xc", Event::Resumed, &ctx(104));
        assert!(resumed.is_ok(), "{resumed:?}");
        assert_eq!(phase(&s, "xc"), Phase::Held(Held::Needs(vec!["xb".into()])));
        s.apply("xc", Event::Paused { by: "you".into() }, &ctx(105))
            .unwrap();
        let mut s = reload(b, t.path());
        placed(&mut s, "xb", Site::Local, 106);
        s.apply("xb", Event::verdict(Verdict::Red), &ctx(107))
            .unwrap();
        assert!(
            matches!(phase(&s, "xc"), Phase::Ended(End { how: How::Need { ref job, .. }, .. }) if job == "xb"),
            "a failed need ends the paused dependent after a restart: {:?}",
            phase(&s, "xc")
        );
    })
    .unwrap();
}

// [D] pure (review finding 2): a need the store doesn't hold is refused at submit, naming it (never read as met)
#[test]
fn a_need_the_store_does_not_hold_is_refused() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let err = s.submit(job("xc", &["xgone"]), &ctx(100));
        assert!(
            err.as_ref().is_err_and(|e| e.message().contains("xgone")),
            "{err:?}"
        );
        assert!(s.get("xc").is_none());
    })
    .unwrap();
}

// [D] pure (prevention D, the scale check): a read of the store's rows on a marked thread spends one unit of the control
// plane's work meter per row it looks at, so a turn that reads every job counts the jobs
#[test]
fn a_read_of_the_stores_rows_spends_one_unit_per_row() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        for id in ["xa", "xb", "xc", "xd"] {
            s.submit(job(id, &[]), &ctx(100)).unwrap();
        }
        let plane = saman::plane::enter("runners-queue");
        assert_eq!(s.live_arcs().len(), 4);
        let live = saman::plane::turn_spent();
        assert_eq!(s.jobs().len(), 4);
        let all = saman::plane::turn_spent();
        assert!(s.any_busy());
        let busy = saman::plane::turn_spent();
        drop(plane);
        assert_eq!((live, all), (4, 4), "one unit per row");
        assert!(busy >= 1, "{busy}");
    })
    .unwrap();
}

// [D] pure (temp runtime.db; review finding 2): an ended need is kept in the store across a restart: a consumer
// submitted after it reads its pass
#[test]
fn an_ended_need_is_read_after_a_restart() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        placed(&mut s, "xa", Site::Local, 101);
        s.apply("xa", Event::verdict(Verdict::Pass), &ctx(102))
            .unwrap();
        let mut s = reload(b, t.path());
        s.restart(&|_| GONE, &ctx(200)).unwrap();
        s.submit(job("xc", &["xa"]), &ctx(201)).unwrap();
        assert!(
            matches!(phase(&s, "xc"), Phase::Ready { .. }),
            "{:?}",
            s.get("xc")
        );
    })
    .unwrap();
}

// [D] pure (review finding 5): a stop on a job offered to a runner cancels it there and answers Stopping, never "no
// job"; its end arrives as cancelled
#[test]
fn a_stop_on_a_runner_cancels_it_there() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(build("xb", "kkk"), &ctx(100)).unwrap();
        placed(&mut s, "xb", Site::Runner("r1".into()), 101);
        let stop = Stop {
            by: "you".into(),
            at: 102,
        };
        let fx = s.apply("xb", Event::Stop(stop), &ctx(102)).unwrap();
        assert!(
            fx.contains(&(
                "xb".to_string(),
                Effect::Cancel {
                    runner: "r1".into(),
                    attempt: 1
                }
            )),
            "{fx:?}"
        );
        assert!(
            matches!(phase(&s, "xb"), Phase::Stopping { .. }),
            "{:?}",
            s.get("xb")
        );
        s.apply("xb", Event::verdict(Verdict::Cancelled), &ctx(103))
            .unwrap();
        assert!(matches!(
            phase(&s, "xb"),
            Phase::Ended(End {
                verdict: Verdict::Cancelled,
                ..
            })
        ));
    })
    .unwrap();
}

// [D] pure (temp runtime.db; review findings 6 and 5 of the invariants): a job that ran here when the hub stopped and
// whose unit is gone ends at the restart, and a second restart changes nothing
#[test]
fn a_job_here_whose_unit_is_gone_ends_at_the_restart_once() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xl", &[]), &ctx(100)).unwrap();
        placed(&mut s, "xl", Site::Local, 101);
        // it ran: its start went out
        s.apply("xl", Event::Started, &ctx(101)).unwrap();
        let mut s = reload(b, t.path());
        s.restart(&|_| GONE, &ctx(200)).unwrap();
        let once = phase(&s, "xl");
        assert!(
            matches!(
                once,
                Phase::Ended(End {
                    how: How::ProcessLost(super::phase::Lost::ProcessGone),
                    verdict: Verdict::Infra(_),
                    ..
                })
            ),
            "{once:?}"
        );
        let mut s = reload(b, t.path());
        s.restart(&|_| GONE, &ctx(300)).unwrap();
        assert_eq!(phase(&s, "xl"), once);
    })
    .unwrap();
}

// [D] pure (temp runtime.db; review finding 7): a stop is kept: across a restart the job stays stopping, never placed
// again, and ends cancelled once the stop wait passes
#[test]
fn a_stop_survives_a_restart() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xr", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "xr", "r1", 101);
        let stop = Stop {
            by: "you".into(),
            at: 102,
        };
        s.apply("xr", Event::Stop(stop), &ctx(102)).unwrap();
        let mut s = reload(b, t.path());
        s.restart(&|_| GONE, &ctx(110)).unwrap();
        assert!(
            matches!(phase(&s, "xr"), Phase::Stopping { .. }),
            "{:?}",
            s.get("xr")
        );
        s.apply("xr", Event::Clock, &ctx(200)).unwrap();
        assert!(matches!(
            phase(&s, "xr"),
            Phase::Ended(End {
                verdict: Verdict::Cancelled,
                ..
            })
        ));
    })
    .unwrap();
}

// [D] pure (review finding 9): an ended job keeps where it ran and when it was submitted: the check's row reads them
#[test]
fn an_ended_runner_job_keeps_its_machine() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xr", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "xr", "r1", 101);
        let fx = s
            .apply("xr", Event::verdict(Verdict::Pass), &ctx(150))
            .unwrap();
        let j = s.get("xr").unwrap();
        assert_eq!(j.phase.site(), Some(Site::Runner("r1".into())));
        assert_eq!(j.submitted, 100);
        // review finding 10: its attempt's maps are dropped by the one function
        assert!(
            fx.contains(&("xr".to_string(), Effect::Forget { attempt: 1 })),
            "{fx:?}"
        );
    })
    .unwrap();
}

// [D] pure: a job's frozen inputs (a manifest of thousands of files, megabytes a job) are kept while it lives and go
// in the transaction that ends it: after a run of 20 ended jobs the `job_input` table holds none, where it held 3 MB each
#[test]
fn the_frozen_inputs_of_an_ended_job_go_with_its_end() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let frozen = |key: &str| crate::runners::sync::Frozen {
            worktree: "/w".into(),
            repo: "r".into(),
            commit: "c".into(),
            tree: "t".into(),
            manifest: (0..5_000u32)
                .map(|n| hofr::ManifestEntry::Deleted {
                    path: format!("src/file{n}.rs").into_bytes(),
                })
                .collect(),
            extras: vec![],
            input_key: key.into(),
            blobs: "/b".into(),
            origin_url: None,
            not_on_origin: 0,
            visibility: Default::default(),
            shared_overlay: false,
            tree_bytes: 0,
            optimized: false,
            pack_overlay: vec![],
            fetched: vec![],
        };
        let rows = |s: &Store| -> i64 {
            s.read_sync(|c| {
                c.query_row("select count(*) from job_input", [], |r| r.get(0))
                    .unwrap()
            })
        };
        for n in 0..20u64 {
            let id = format!("xi{n}");
            s.enter(job(&id, &[]), Some(&frozen(&id)), &ctx(100))
                .unwrap();
            assert!(s.input(&id).is_some(), "a live job's inputs are kept");
            running_on(&mut s, &id, "r1", 101);
        }
        assert_eq!(rows(&s), 20);
        for n in 0..20u64 {
            let id = format!("xi{n}");
            s.apply(&id, Event::verdict(Verdict::Pass), &ctx(150))
                .unwrap();
            assert!(s.input(&id).is_none(), "{id}: its inputs went with its end");
        }
        assert_eq!(rows(&s), 0, "the table holds nothing of ended jobs");
    })
    .unwrap();
}

// [D] tmpfs file (the installed hub's start, 2026-12-22: 24 MB of `job_listing` read, none of a live job): a start reads
// the listing of each live job and of no ended one, whose row stays for `jobs green`
#[test]
fn a_start_reads_the_listings_of_live_jobs_only() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let units = |name: &str| {
            vec![forseti::passkey::UnitDef {
                name: name.into(),
                dir: name.into(),
                deps: vec![],
            }]
        };
        for id in ["xlive", "xended"] {
            s.submit(job(id, &[]), &ctx(100)).unwrap();
            running_on(&mut s, id, "r1", 101);
            s.put_listing(id, &units(id)).unwrap();
        }
        s.apply("xended", Event::verdict(Verdict::Pass), &ctx(150))
            .unwrap();
        // a value that no read of the row's text takes: a start that reads it fails
        s.write_rows(Box::new(|c| {
            c.execute(
                "update job_listing set body = x'ff' where job = 'xended'",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
        let kept = |s: &Store| -> i64 {
            s.read_sync(|c| {
                c.query_row("select count(*) from job_listing", [], |r| r.get(0))
                    .unwrap()
            })
        };
        assert_eq!(kept(&s), 2);
        drop(s);
        let r = Store::open(b, &t.path().join("jobs.db"))
            .unwrap_or_else(|e| panic!("the start read an ended job's listing: {}", e.message()));
        assert_eq!(r.listing("xlive"), Some(units("xlive")));
        assert_eq!(r.listing("xended"), None);
        assert_eq!(kept(&r), 2, "the ended job's row stays");
    })
    .unwrap();
}

// [D] pure (the installed hub, 2026-12-21: `job_units` held 1.3 GB, one tree listing of 0.6 MB for each of 2277 jobs,
// and only a live job's is ever read): a unit job's file listing is kept while it lives and goes in the transaction that
// ends it, as its frozen inputs do
#[test]
fn the_file_listing_of_an_ended_unit_job_goes_with_its_end() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let files: Vec<forseti::passkey::TreeFile> = (0..1_000u32)
            .map(|n| forseti::passkey::TreeFile::new(format!("u/f{n}"), 0o100644, format!("b{n}")))
            .collect();
        let rows = |s: &Store| -> i64 {
            s.read_sync(|c| {
                c.query_row("select count(*) from job_units", [], |r| r.get(0))
                    .unwrap()
            })
        };
        for n in 0..5u64 {
            let id = format!("xu{n}");
            let mut j = job(&id, &[]);
            j.place.pack = Some(crate::runners::check::PackJob {
                units: Some(crate::runners::unitcache::UnitCache {
                    files: Some(std::sync::Arc::new(files.clone())),
                    ..Default::default()
                }),
                ..Default::default()
            });
            s.submit(j, &ctx(100)).unwrap();
            assert!(s.unit_files(&id).is_some(), "a live job's listing is kept");
            running_on(&mut s, &id, "r1", 101);
        }
        assert_eq!(rows(&s), 5);
        for n in 0..5u64 {
            let id = format!("xu{n}");
            s.apply(&id, Event::verdict(Verdict::Pass), &ctx(150))
                .unwrap();
            assert!(
                s.unit_files(&id).is_none(),
                "{id}: its listing went with its end"
            );
        }
        assert_eq!(rows(&s), 0, "the table holds no listing of an ended job");
    })
    .unwrap();
}

// [D] pure (the switch's proof run, 2026-12-06): a job id is content-keyed, so a job the user submits again is the same
// id. Its attempt number never goes back: a runner keeps the folder of every attempt it ran, and an offer of attempt 1
// again was refused there ("already holds that job's attempt from another placement") twice a second.
#[test]
fn a_job_submitted_again_never_reuses_an_attempt_number() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xs", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "xs", "r1", 101);
        s.apply("xs", Event::verdict(Verdict::Pass), &ctx(150))
            .unwrap();
        assert_eq!(s.get("xs").unwrap().attempt, 1);
        s.submit(job("xs", &[]), &ctx(200)).unwrap();
        assert_eq!(
            s.get("xs").unwrap().attempt,
            1,
            "the next placement is attempt 2, never 1 again"
        );
        // and a restart reads the same
        drop(s);
        let again = reload(b, t.path());
        assert_eq!(again.get("xs").unwrap().attempt, 1);
    })
    .unwrap();
}

// [D] pure (review finding 11): when every machine refuses until the user acts (a bench) or for good (a pin
// elsewhere), the job ends at once, naming each machine with its command
#[test]
fn every_machine_needing_the_user_ends_the_job_naming_each() {
    let j = job("xp", &[]);
    let each = vec![
        refusal(
            "r1",
            WaitReason::Benched,
            Class::NeedsUser("drgnx runner unbench r1".into()),
        ),
        refusal("local", WaitReason::Pinned("local".into()), Class::Never),
    ];
    let (p, fx) = transition(&j, &Event::Waits(Why::Machines(each)), &ctx(101)).unwrap();
    assert!(
        matches!(
            p,
            Phase::Ended(End {
                how: How::NoMachine(_),
                ..
            })
        ),
        "{p:?}"
    );
    assert!(fx.iter().any(|e| matches!(e, Effect::Ended(_))), "{fx:?}");
    let text = render::phase(&p);
    for want in ["r1", "drgnx runner unbench r1", "local"] {
        assert!(text.contains(want), "{want} in {text:?}");
    }
}

// [D] pure (the manager's bound): a wait on machines that may still take the job ends at its deadline, naming each
// machine with when it was last heard from
#[test]
fn a_wait_on_machines_ends_at_its_deadline_naming_each() {
    let j = job("xw", &[]);
    let mut away = refusal(
        "r1",
        WaitReason::DesktopUnreachable { since: 90 },
        Class::Transient,
    );
    away.last_seen = Some(90);
    let (p, _) = transition(&j, &Event::Waits(Why::Machines(vec![away])), &ctx(101)).unwrap();
    let Phase::Ready { deadline, .. } = &p else {
        panic!("it waits: {p:?}");
    };
    assert_eq!(*deadline, Some(100 + LIMIT_S));
    let waiting = super::phase::Job { phase: p, ..j };
    let (p, _) = transition(&waiting, &Event::Clock, &ctx(102 + LIMIT_S)).unwrap();
    assert!(
        matches!(
            p,
            Phase::Ended(End {
                how: How::WaitedPast { .. },
                ..
            })
        ),
        "{p:?}"
    );
    let text = render::phase(&p);
    assert!(
        text.contains("r1") && text.contains("last heard"),
        "{text:?}"
    );
}

// [D] pure (the manager's decision, 2026-11-28): a job queued behind a long one (this machine's room, held by it) has
// no deadline: it waits past `jobs.wait-limit` and runs once the long one ends; a wait on machines that may never take
// it gets its deadline back from then
#[test]
fn a_job_behind_a_long_one_waits_past_the_limit_and_runs() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        s.submit(job("xlong", &[]), &ctx(100)).unwrap();
        placed(&mut s, "xlong", Site::Local, 100);
        s.submit(job("xq", &[]), &ctx(100)).unwrap();
        s.apply("xq", Event::Waits(Why::Machines(vec![full()])), &ctx(101))
            .unwrap();
        assert!(
            matches!(phase(&s, "xq"), Phase::Ready { deadline: None, .. }),
            "{:?}",
            phase(&s, "xq")
        );
        let late = 101 + 10 * LIMIT_S;
        s.apply("xq", Event::Clock, &ctx(late)).unwrap();
        assert!(
            matches!(phase(&s, "xq"), Phase::Ready { .. }),
            "{:?}",
            phase(&s, "xq")
        );
        s.apply("xlong", Event::verdict(Verdict::Pass), &ctx(late))
            .unwrap();
        placed(&mut s, "xq", Site::Local, late + 1);
        assert!(phase(&s, "xq").here(), "{:?}", phase(&s, "xq"));
        // a wait that may never be met counts from its own start
        let away = refusal(
            "r1",
            WaitReason::DesktopUnreachable { since: 0 },
            Class::Transient,
        );
        let j = job("xa", &[]);
        let (p, _) = transition(&j, &Event::Waits(Why::Machines(vec![full()])), &ctx(200)).unwrap();
        let waiting = super::phase::Job { phase: p, ..j };
        let (p, _) = transition(
            &waiting,
            &Event::Waits(Why::Machines(vec![away])),
            &ctx(300),
        )
        .unwrap();
        assert!(
            matches!(p, Phase::Ready { deadline: Some(d), .. } if d == 300 + LIMIT_S),
            "{p:?}"
        );
    })
    .unwrap();
}

/// This machine full (its room held by jobs ahead).
fn full() -> super::phase::Refusal {
    refusal(
        "local",
        WaitReason::NoRoom {
            need_mib: 64,
            free_mib: 0,
        },
        Class::Transient,
    )
}

// [D] pure: a card waits for the user's answer with no deadline; a denial ends the job
#[test]
fn a_card_waits_without_a_deadline() {
    let j = job("xn", &[]);
    let card = WaitReason::NotAllowed(vec![forseti::AllowNeed {
        project: "p".into(),
        class: "image".into(),
        value: "sha256:aa".into(),
        text: "drgnx jobs allow p image sha256:aa".into(),
    }]);
    let (p, _) = transition(&j, &Event::Waits(Why::Card(card)), &ctx(101)).unwrap();
    assert!(matches!(p, Phase::Ready { deadline: None, .. }), "{p:?}");
    let waiting = super::phase::Job { phase: p, ..j };
    let (p, _) = transition(&waiting, &Event::Clock, &ctx(101 + 100 * LIMIT_S)).unwrap();
    assert!(matches!(p, Phase::Ready { .. }), "{p:?}");
    let (p, _) = transition(&waiting, &Event::CardAnswered(false), &ctx(102)).unwrap();
    assert!(
        matches!(
            p,
            Phase::Ended(End {
                how: How::Denied(_),
                ..
            })
        ),
        "{p:?}"
    );
}

// [D] pure (review finding 4): a wait is always rendered from its reason: every machine, never a made-up "waits for
// room"
#[test]
fn a_wait_names_every_machine() {
    let p = Phase::Ready {
        why: Why::Machines(vec![
            refusal(
                "local",
                WaitReason::NotRegistered("register it".into()),
                Class::Never,
            ),
            refusal(
                "r1",
                WaitReason::DesktopUnreachable { since: 0 },
                Class::Transient,
            ),
        ]),
        since: 100,
        deadline: Some(100 + LIMIT_S),
    };
    let text = render::phase(&p);
    assert!(
        text.contains("local") && text.contains("r1") && !text.contains("waits for room"),
        "{text:?}"
    );
}

// [D] pure (runners rebuild, item 6; the restart story of a canary): a health check's canary is worth no reattach. A
// hub that starts again ends it, whatever its runner says, and the runner's next check makes a new one; every other job
// there goes on detached
#[test]
fn a_canary_ends_at_a_restart_and_a_command_there_is_adopted() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let mut canary = job("xc0", &[]);
        canary.kind = super::phase::Kind::Canary;
        s.submit(canary, &ctx(100)).unwrap();
        s.submit(job("xj0", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "xc0", "r1", 101);
        running_on(&mut s, "xj0", "r1", 101);
        let mut s = reload(b, t.path());
        s.restart(&|_| ALIVE, &ctx(200)).unwrap();
        let end = phase(&s, "xc0");
        assert!(
            matches!(
                end,
                Phase::Ended(End {
                    verdict: Verdict::Infra(_),
                    ..
                })
            ),
            "{end:?}"
        );
        assert!(matches!(phase(&s, "xj0"), Phase::Detached { .. }));
        // a second restart changes nothing
        let before = s.jobs();
        s.restart(&|_| ALIVE, &ctx(201)).unwrap();
        assert_eq!(s.jobs(), before);
    })
    .unwrap();
}

/// An `oom` of the job's attempt ATTEMPT that ran with CAP_MIB and JOBS, under MODE (up to MAX re-runs); the machine
/// gives at most CEILING_MIB.
fn oom(
    cap_mib: u64,
    jobs: u32,
    mode: forseti::RerunMode,
    max: u32,
    ceiling_mib: u64,
) -> super::transition::OomRun {
    super::transition::OomRun {
        grant: forseti::OomGrant { cap_mib, jobs },
        ceiling_mib,
        peak_mib: 0,
        most_mib: None,
        mode,
        max,
        protected: false,
    }
}

// [D] pure (a file; the allocator design 5.3.7): an `oom` goes back to the queue with its own reason, the grants kept in
// the job's row (a restart keeps them), and apart from the attempt counter, which counts every attempt
#[test]
fn an_oom_goes_back_larger_and_the_grants_survive_a_restart() {
    saman::entry(|b| {
        use forseti::RerunMode::Smart;
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xj0", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "xj0", "r1", 101);
        let fx = s
            .apply("xj0", Event::Oom(oom(4096, 8, Smart, 3, 20_000)), &ctx(110))
            .unwrap();
        assert!(
            matches!(
                phase(&s, "xj0"),
                Phase::Ready {
                    why: Why::New(Some(super::phase::Requeue::Oom)),
                    ..
                }
            ),
            "{:?}",
            phase(&s, "xj0")
        );
        assert!(
            fx.iter().all(|(_, e)| !matches!(e, Effect::Ended(_))),
            "{fx:?}"
        );
        let mut s = reload(b, t.path());
        let j = s.get("xj0").unwrap();
        assert_eq!(j.oom_grants.len(), 1, "{:?}", j.oom_grants);
        assert_eq!(j.attempt, 1, "the attempt counter is its own");
        // the next attempt (2) ends `oom` too, at a larger cap: back again, two grants, two attempts
        s.apply(
            "xj0",
            super::testkit::placed(Site::Runner("r1".into()), 2, 120),
            &ctx(120),
        )
        .unwrap();
        s.apply("xj0", Event::Accepted, &ctx(121)).unwrap();
        s.apply("xj0", Event::Oom(oom(5200, 8, Smart, 3, 20_000)), &ctx(130))
            .unwrap();
        let j = s.get("xj0").unwrap();
        assert_eq!(j.oom_grants.len(), 2);
        assert_eq!(j.attempt, 2);
        assert!(matches!(j.phase, Phase::Ready { .. }));
    })
    .unwrap();
}

// [D] pure (a file; the allocator design 5.3.7): when the `smart` re-runs are used the job ends `oom` with
// `NeedsMoreThanTheMachine`; when the user's `off` or `once` allows no more it ends with `OomRerunsUsed`
#[test]
fn an_oom_that_cannot_grow_ends_with_its_reason() {
    saman::entry(|b| {
        use forseti::RerunMode::{Off, Smart};
        let end_of = |ev: Event, id: &str| {
            let t = tempfile::tempdir().unwrap();
            let mut s = store(b, t.path());
            s.submit(job(id, &[]), &ctx(100)).unwrap();
            running_on(&mut s, id, "r1", 101);
            s.apply(id, ev, &ctx(110)).unwrap();
            match phase(&s, id) {
                Phase::Ended(End {
                    verdict: Verdict::Oom,
                    how: How::Oom(why),
                    ..
                }) => why,
                other => panic!("{other:?}"),
            }
        };
        // the machine's re-runs are used (none left)
        let why = end_of(Event::Oom(oom(20_000, 1, Smart, 0, 20_000)), "xa0");
        assert!(
            matches!(
                why,
                forseti::OomEnd::NeedsMoreThanTheMachine {
                    peak_mib: None,
                    jobs: 1,
                    ceiling_mib: 20_000,
                    ..
                }
            ),
            "{why:?}"
        );
        // the mode `off`: the first `oom` is the end
        let why = end_of(Event::Oom(oom(4096, 8, Off, 3, 20_000)), "xb0");
        assert_eq!(why, forseti::OomEnd::OomRerunsUsed { attempts: 1 });
        // a stop wins over a re-run
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xc0", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "xc0", "r1", 101);
        s.apply(
            "xc0",
            Event::Stop(Stop {
                by: "you".into(),
                at: 105,
            }),
            &ctx(105),
        )
        .unwrap();
        s.apply("xc0", Event::Oom(oom(4096, 8, Smart, 3, 20_000)), &ctx(106))
            .unwrap();
        assert!(matches!(
            phase(&s, "xc0"),
            Phase::Ended(End {
                verdict: Verdict::Cancelled,
                ..
            })
        ));
    })
    .unwrap();
}

// [D] pure (a file; the proof run 10f: the toolchain image's build hung 20 minutes on a download that stood still, and the
// run ended with no result): an artifact's build whose attempt the progress guard stopped as `stuck (stall)` goes back to
// the queue once, with its reason and no end (the jobs that need it keep waiting), the count in the store; the second
// stall ends it `infra`. A job that is no build ends at its first stall.
#[test]
fn a_stalled_builds_attempt_runs_once_more_and_the_second_stall_ends_it() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(build("xb", "kkk"), &ctx(100)).unwrap();
        s.submit(job("xc", &["xb"]), &ctx(100)).unwrap();
        s.submit(job("xd", &[]), &ctx(100)).unwrap();
        let stalled =
            || Event::verdict(Verdict::Infra(forseti::classify::infra::STUCK_STALL.into()));
        running_on(&mut s, "xb", "r1", 101);
        let fx = s.apply("xb", stalled(), &ctx(110)).unwrap();
        assert!(
            matches!(
                phase(&s, "xb"),
                Phase::Ready {
                    why: Why::New(Some(super::phase::Requeue::Stalled)),
                    ..
                }
            ),
            "{:?}",
            phase(&s, "xb")
        );
        assert!(
            fx.iter().all(|(_, e)| !matches!(e, Effect::Ended(_))),
            "a stall that runs again is no end: {fx:?}"
        );
        assert!(render::phase(&phase(&s, "xb")).contains("stalled"));
        assert_eq!(s.get("xb").unwrap().stalls, 1);
        let mut s = reload(b, t.path());
        assert_eq!(
            s.get("xb").unwrap().stalls,
            1,
            "the count survives a restart"
        );
        // the second stall ends it, `infra`, and the job that needs it is told
        s.apply(
            "xb",
            super::testkit::placed(Site::Runner("r1".into()), 2, 120),
            &ctx(120),
        )
        .unwrap();
        s.apply("xb", Event::Accepted, &ctx(121)).unwrap();
        s.apply("xb", stalled(), &ctx(130)).unwrap();
        assert!(
            matches!(
                phase(&s, "xb"),
                Phase::Ended(End {
                    verdict: Verdict::Infra(_),
                    ..
                })
            ),
            "{:?}",
            phase(&s, "xb")
        );
        // a job that is no build ends at its first stall
        running_on(&mut s, "xd", "r1", 140);
        s.apply("xd", stalled(), &ctx(150)).unwrap();
        assert!(
            matches!(phase(&s, "xd"), Phase::Ended(_)),
            "{:?}",
            phase(&s, "xd")
        );
        assert_eq!(s.get("xd").unwrap().stalls, 0);
    })
    .unwrap();
}

// [D] pure (a file; `jobs.sizing.stall-max` and `infra-setup-max`): the context's counts are the bounds. With `stall-max`
// 2 a build runs again after two stalls and its third ends it; with 0 its first stall ends it. With `infra-setup-max` 0
// the first `infra: setup` end is the job's end.
#[test]
fn the_retry_counts_of_the_context_are_the_bounds() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let (more, none) = (
            |n| Ctx {
                stall_max: 2,
                ..ctx(n)
            },
            |n| Ctx {
                stall_max: 0,
                infra_setup_max: 0,
                ..ctx(n)
            },
        );
        s.submit(build("xb", "kkk"), &ctx(100)).unwrap();
        s.submit(build("xe", "kke"), &ctx(100)).unwrap();
        s.submit(job("xf", &[]), &ctx(100)).unwrap();
        let stalled =
            || Event::verdict(Verdict::Infra(forseti::classify::infra::STUCK_STALL.into()));
        running_on(&mut s, "xb", "r1", 101);
        let mut at = 110;
        for n in 1..=2u32 {
            s.apply("xb", stalled(), &more(at)).unwrap();
            assert!(phase(&s, "xb").queued(), "stall {n} runs again");
            assert_eq!(s.get("xb").unwrap().stalls, n);
            at += 10;
            s.apply(
                "xb",
                super::testkit::placed(Site::Runner("r1".into()), n + 1, at),
                &more(at),
            )
            .unwrap();
            s.apply("xb", Event::Accepted, &more(at + 1)).unwrap();
            at += 10;
        }
        s.apply("xb", stalled(), &more(at)).unwrap();
        assert!(
            matches!(phase(&s, "xb"), Phase::Ended(_)),
            "the third stall ends it: {:?}",
            phase(&s, "xb")
        );
        running_on(&mut s, "xe", "r1", 300);
        s.apply("xe", stalled(), &none(310)).unwrap();
        assert!(
            matches!(phase(&s, "xe"), Phase::Ended(_)),
            "no stall runs again: {:?}",
            phase(&s, "xe")
        );
        running_on(&mut s, "xf", "r1", 320);
        let setup = Event::verdict(Verdict::Infra(forseti::classify::infra::SETUP.into()));
        s.apply("xf", setup, &none(330)).unwrap();
        assert!(
            matches!(phase(&s, "xf"), Phase::Ended(_)),
            "no send runs again: {:?}",
            phase(&s, "xf")
        );
    })
    .unwrap();
}

// [D] pure (a file; the proof run ipf11: a healthy runner's attempt ended `infra: setup`, "podman took longer than 60s"
// under load, and the job and every job that needed it failed): an attempt that could not start goes back to the queue
// with its reason and no end, so the jobs that need it keep waiting, counted in the store; after `infra_setup_max` such
// sends the next such end fails the job `infra`, and the job that needs it is told. A restart keeps the count.
#[test]
fn an_attempt_that_could_not_start_runs_again_up_to_the_bound_then_fails_typed() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xc", &["xa"]), &ctx(100)).unwrap();
        let setup = || Event::verdict(Verdict::Infra(forseti::classify::infra::SETUP.into()));
        running_on(&mut s, "xa", "r1", 101);
        let mut at = 110;
        let max = ctx(0).infra_setup_max;
        for sent in 1..=max {
            let fx = s.apply("xa", setup(), &ctx(at)).unwrap();
            assert!(
                matches!(
                    phase(&s, "xa"),
                    Phase::Ready {
                        why: Why::New(Some(super::phase::Requeue::Setup)),
                        ..
                    }
                ),
                "send {sent}: {:?}",
                phase(&s, "xa")
            );
            assert!(
                fx.iter().all(|(_, e)| !matches!(e, Effect::Ended(_))),
                "an attempt that runs again is no end: {fx:?}"
            );
            assert_eq!(s.get("xa").unwrap().infra_requeues, sent);
            at += 10;
            s.apply(
                "xa",
                super::testkit::placed(Site::Runner("r1".into()), sent + 1, at),
                &ctx(at),
            )
            .unwrap();
            s.apply("xa", Event::Accepted, &ctx(at + 1)).unwrap();
            at += 10;
        }
        let mut s = reload(b, t.path());
        assert_eq!(
            s.get("xa").unwrap().infra_requeues,
            max,
            "the count survives a restart"
        );
        // the next such end fails it, `infra: setup`, and the job that needs it is told
        s.apply("xa", setup(), &ctx(at)).unwrap();
        assert!(
            matches!(
                phase(&s, "xa"),
                Phase::Ended(End {
                    verdict: Verdict::Infra(_),
                    ..
                })
            ),
            "{:?}",
            phase(&s, "xa")
        );
        // another infra end is not sent back, nor a job that wrote more than its own `disk_gib`
        s.submit(job("xd", &[]), &ctx(at)).unwrap();
        running_on(&mut s, "xd", "r1", at + 1);
        s.apply(
            "xd",
            Event::verdict(Verdict::Infra("disk: over the job's disk_gib".into())),
            &ctx(at + 2),
        )
        .unwrap();
        assert!(matches!(phase(&s, "xd"), Phase::Ended(_)));
        assert_eq!(s.get("xd").unwrap().infra_requeues, 0);
    })
    .unwrap();
}

// [D] pure: a job that its runner stopped because the disk was full of what other jobs need goes back to the queue, and the
// jobs that need it keep waiting; one that fills the disk each time ends after the count
#[test]
fn a_job_stopped_for_a_full_disk_waits_for_space() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xc", &["xa"]), &ctx(100)).unwrap();
        let full = || Event::verdict(Verdict::Infra(forseti::classify::infra::DISK.into()));
        let read = |wrote_gib: u64| {
            Event::DiskFull(forseti::disk::hold::Full {
                free_mib: 15 * 1024,
                stop_mib: 20 * 1024,
                wrote_mib: wrote_gib * 1024,
            })
        };
        running_on(&mut s, "xa", "r1", 101);
        let mut at = 110;
        for sent in 1..=ctx(0).infra_setup_max {
            // a run that was stopped sooner does not lower the need
            s.apply("xa", read(8 - u64::from(sent)), &ctx(at)).unwrap();
            assert_eq!(s.get("xa").unwrap().disk_need_mib(), 7 * 1024);
            s.apply("xa", full(), &ctx(at)).unwrap();
            assert!(
                matches!(
                    phase(&s, "xa"),
                    Phase::Ready {
                        why: Why::New(Some(super::phase::Requeue::DiskFull)),
                        ..
                    }
                ),
                "send {sent}: {:?}",
                phase(&s, "xa")
            );
            assert!(matches!(phase(&s, "xc"), Phase::Held(_)));
            assert_eq!(s.get("xa").unwrap().infra_requeues, sent);
            let again = super::testkit::placed(Site::Runner("r1".into()), sent + 1, at);
            s.apply("xa", again, &ctx(at + 1)).unwrap();
            s.apply("xa", Event::Accepted, &ctx(at + 2)).unwrap();
            at += 10;
        }
        s.apply("xa", full(), &ctx(at)).unwrap();
        let Phase::Ended(end) = phase(&s, "xa") else {
            panic!("{:?}", phase(&s, "xa"));
        };
        let said = format!("{:?}", end.failure);
        for word in [
            "ran again 2 times",
            "15.0 GB was free",
            "floor is 20.0 GB",
            "written 7.0 GB",
        ] {
            assert!(said.contains(word), "{word}: {said}");
        }
    })
    .unwrap();
}

// [D] pure (the check ts-full2, 2026-12-20: the `hub-grammars` build's attempt was killed on the runner, `infra: killed`,
// and the job that needed it ended "input hub-grammars failed: killed", although the build passed when it ran again): a
// restartable build whose attempt the runner side killed (`killed`, `killed from outside: …`, `oomd/killed`) goes back to
// the queue with no end, counted with the attempts that could not start; a job that is no build ends at the kill.
#[test]
fn a_killed_builds_attempt_runs_again_and_a_killed_command_ends() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let killed = [
            forseti::classify::infra::KILLED.to_string(),
            format!(
                "{}: podman kill of c",
                forseti::classify::infra::KILLED_OUTSIDE
            ),
            forseti::classify::infra::OOMD_KILLED.to_string(),
        ];
        for (n, why) in killed.iter().enumerate() {
            let (xb, xc, xd) = (format!("xb{n}"), format!("xc{n}"), format!("xd{n}"));
            s.submit(build(&xb, &format!("k{n}")), &ctx(100)).unwrap();
            s.submit(job(&xc, &[xb.as_str()]), &ctx(100)).unwrap();
            s.submit(job(&xd, &[]), &ctx(100)).unwrap();
            running_on(&mut s, &xb, "r1", 101);
            let fx = s
                .apply(&xb, Event::verdict(Verdict::Infra(why.clone())), &ctx(110))
                .unwrap();
            assert!(
                matches!(phase(&s, &xb), Phase::Ready { .. }),
                "{why}: {:?}",
                phase(&s, &xb)
            );
            assert!(
                fx.iter().all(|(_, e)| !matches!(e, Effect::Ended(_))),
                "{why}: a killed build that runs again is no end: {fx:?}"
            );
            assert_eq!(s.get(&xb).unwrap().infra_requeues, 1, "{why}");
            assert!(s.get(&xc).unwrap().phase.ended().is_none(), "{why}");
            running_on(&mut s, &xd, "r1", 111);
            s.apply(&xd, Event::verdict(Verdict::Infra(why.clone())), &ctx(112))
                .unwrap();
            assert!(matches!(phase(&s, &xd), Phase::Ended(_)), "{why}");
        }
    })
    .unwrap();
}

// [D] pure (a file; the switch proof of 2026-12-12: the runner's ladder evicted the toolchain image's build, and every job
// that needed the image ended "needed job failed"): an attempt its runner's ladder evicted is the machine's, not the
// job's. A job that may run again goes back to the queue with its reason and no end, so the jobs that need it keep
// waiting; one that may not run again ends `evicted`.
#[test]
fn an_attempt_the_ladder_evicted_goes_back_to_the_queue_and_holds_no_end() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xb", &["xa"]), &ctx(100)).unwrap();
        running_on(&mut s, "xa", "r1", 101);
        let evicted = || {
            Event::Evicted(super::transition::EvictRun {
                max: 2,
                state: "the machine had 900 MiB of memory available".into(),
            })
        };
        let fx = s.apply("xa", evicted(), &ctx(110)).unwrap();
        assert!(
            matches!(
                phase(&s, "xa"),
                Phase::Ready {
                    why: Why::New(Some(super::phase::Requeue::Shed)),
                    ..
                }
            ),
            "{:?}",
            phase(&s, "xa")
        );
        assert!(
            fx.iter().all(|(_, e)| !matches!(e, Effect::Ended(_))),
            "an eviction is no end, so no job that needs it is told one: {fx:?}"
        );
        assert!(
            render::phase(&phase(&s, "xa")).contains("shed it for memory"),
            "`jobs why` names the cause"
        );
        // the count is the job's, in the store: a restarted hub reads it
        assert_eq!(s.get("xa").unwrap().evictions, 1);
        let mut s = reload(b, t.path());
        assert_eq!(
            s.get("xa").unwrap().evictions,
            1,
            "the count survives a restart"
        );
        // the `evict-max`th eviction (2) goes back too: its next attempt is the probe, which reserves its whole cap
        // (design §5.5); the eviction of the probe itself ends it `evicted`, naming the count and what the machine had
        s.apply(
            "xa",
            super::testkit::placed(Site::Runner("r1".into()), 2, 120),
            &ctx(120),
        )
        .unwrap();
        s.apply("xa", Event::Accepted, &ctx(121)).unwrap();
        s.apply("xa", evicted(), &ctx(130)).unwrap();
        assert!(
            matches!(
                phase(&s, "xa"),
                Phase::Ready {
                    why: Why::New(Some(super::phase::Requeue::Shed)),
                    ..
                }
            ),
            "{:?}",
            phase(&s, "xa")
        );
        assert_eq!(s.get("xa").unwrap().evictions, 2);
        s.apply(
            "xa",
            super::testkit::placed(Site::Runner("r1".into()), 3, 140),
            &ctx(140),
        )
        .unwrap();
        s.apply("xa", Event::Accepted, &ctx(141)).unwrap();
        s.apply("xa", evicted(), &ctx(150)).unwrap();
        match phase(&s, "xa") {
            Phase::Ended(End {
                verdict: Verdict::Shed,
                failure: Some(Failure::Infra { class, detail }),
                ..
            }) => {
                assert_eq!(class, "evicted");
                assert!(detail.contains("3 times"), "{detail}");
                assert!(detail.contains("evict-max 2"), "{detail}");
                assert!(detail.contains("900 MiB of memory available"), "{detail}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(s.get("xa").unwrap().evictions, 3);
        // a job that may not run again ends at the first: nothing puts it back
        s.submit(job("xc", &[]), &ctx(100)).unwrap();
        s.edit("xc", |j| j.spec.restartable = false).unwrap();
        running_on(&mut s, "xc", "r1", 111);
        s.apply("xc", evicted(), &ctx(140)).unwrap();
        assert!(
            matches!(
                phase(&s, "xc"),
                Phase::Ended(End {
                    verdict: Verdict::Shed,
                    ..
                })
            ),
            "{:?}",
            phase(&s, "xc")
        );
    })
    .unwrap();
}

// [D] pure (a file; D1): the typed failure of a fetch job is kept in its end and read back after a restart
#[test]
fn a_failed_fetch_job_keeps_its_typed_reason() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(build("xf", "fff"), &ctx(100)).unwrap();
        running_on(&mut s, "xf", "r1", 101);
        let failure = Failure::Fetch {
            hosts: vec!["github.com:443".into()],
            step: 1,
            steps: 1,
            exit: Some(6),
            tail: vec!["curl: (6) could not resolve host".into()],
        };
        s.apply(
            "xf",
            Event::Verdict {
                verdict: Verdict::Red,
                attempt: Verdict::Red,
                ran_on: None,
                failure: Some(failure.clone()),
                cache: None,
                phases: vec![],
            },
            &ctx(102),
        )
        .unwrap();
        let r = reload(b, t.path());
        let end = r
            .get("xf")
            .and_then(|j| j.phase.ended().cloned())
            .expect("the job ended");
        assert_eq!(end.failure, Some(failure));
    })
    .unwrap();
}

// [D] pure (D1): a phase row an older hub wrote, with no `failure`, still decodes, and its end has none
#[test]
fn an_old_end_row_without_a_failure_still_reads() {
    let old = r#"{"Ended":{"verdict":"Red","at":5,"how":{"Ran":"Local"}}}"#;
    let phase: Phase = serde_json::from_str(old).expect("the old row decodes");
    let end = phase.ended().expect("ended");
    assert_eq!((end.at, end.failure.as_ref()), (5, None));
    // a detached row of an older hub has no `since`, and the grace that the attempt holds now
    let old = r#"{"Detached":{"runner":"r1","attempt":1,"grace_until":9}}"#;
    let phase: Phase = serde_json::from_str(old).expect("the old detached row decodes");
    assert!(
        matches!(phase, Phase::Detached { since: 0, .. }),
        "{phase:?}"
    );
}

// [D] pure (temp runtime.db; artifact placement spec §5.3 step 4, §12): a job placement holds for its inputs stays held on
// its machine across a restart, its waits change as inputs arrive, the clock ends nothing, a stop ends it, and once its
// inputs are present it is placed again
#[test]
fn a_job_held_for_inputs_keeps_its_machine_and_is_placed_again() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xb", &[]), &ctx(100)).unwrap();
        for id in ["xa", "xb"] {
            s.apply(
                id,
                Event::HoldInputs {
                    machine: "r1".into(),
                    waits: vec!["tool".into(), "img".into()],
                },
                &ctx(101),
            )
            .unwrap();
        }
        let held = |waits: &[&str]| {
            Phase::Held(Held::Inputs {
                machine: "r1".into(),
                waits: waits.iter().map(|w| w.to_string()).collect(),
            })
        };
        assert_eq!(phase(&s, "xa"), held(&["tool", "img"]));
        // the hub restarts: the held job keeps its machine and its waits
        let mut s = reload(b, t.path());
        s.restart(&|_| GONE, &ctx(200)).unwrap();
        assert_eq!(phase(&s, "xa"), held(&["tool", "img"]));
        s.apply(
            "xa",
            Event::HoldInputs {
                machine: "r1".into(),
                waits: vec!["img".into()],
            },
            &ctx(201),
        )
        .unwrap();
        assert_eq!(phase(&s, "xa"), held(&["img"]));
        // no deadline runs while it is held: the clock ends nothing
        s.apply("xa", Event::Clock, &ctx(200 + 10 * LIMIT_S))
            .unwrap();
        assert_eq!(phase(&s, "xa"), held(&["img"]));
        s.apply("xa", Event::InputsReady, &ctx(300)).unwrap();
        assert!(
            matches!(
                phase(&s, "xa"),
                Phase::Ready {
                    why: Why::New(None),
                    ..
                }
            ),
            "{:?}",
            phase(&s, "xa")
        );
        // a stop ends a held job
        s.apply(
            "xb",
            Event::Stop(Stop {
                by: "you".into(),
                at: 301,
            }),
            &ctx(301),
        )
        .unwrap();
        assert!(phase(&s, "xb").ended().is_some());
        // only a held job's inputs come ready
        assert!(!tried(&mut s, "xa", Event::InputsReady, &ctx(302)));
    })
    .unwrap();
}

// [D] pure (temp jobs.db; the `Starting` phase of the stage 2 design): a placing is stored as starting, with the start
// row's id as its unit, before its launch or its offer; `Started` makes it running here or offered there, and a second
// `Started` changes nothing.
#[test]
fn a_placing_is_stored_starting_and_its_start_makes_it_run() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xa", &[]), &ctx(100)).unwrap();
        s.submit(job("xb", &[]), &ctx(100)).unwrap();
        placed(&mut s, "xa", Site::Local, 101);
        placed(&mut s, "xb", Site::Runner("r1".into()), 101);
        assert_eq!(
            phase(&s, "xa"),
            Phase::Starting {
                site: Site::Local,
                attempt: 1,
                since: 101,
                unit: "xa.1".into()
            }
        );
        assert!(phase(&s, "xa").here(), "a start here holds its room");
        assert_eq!(phase(&s, "xb").runner(), Some("r1"));
        s.apply("xa", Event::Started, &ctx(102)).unwrap();
        s.apply("xb", Event::Started, &ctx(102)).unwrap();
        assert!(matches!(
            phase(&s, "xa"),
            Phase::Running {
                site: Site::Local,
                attempt: 1
            }
        ));
        assert!(
            matches!(phase(&s, "xb"), Phase::Offered { ref runner, attempt: 1 } if runner == "r1")
        );
        let before = s.jobs();
        s.apply("xb", Event::Started, &ctx(103)).unwrap();
        assert_eq!(s.jobs(), before, "a second start changes nothing");
    })
    .unwrap();
}

// [D] pure (temp jobs.db; the restart table of the `Starting` phase, test 11's store half): a start on a runner comes
// back detached, for the runner's `hello` to reconcile; a start here is adopted when its unit lives, else it goes back
// to the queue: it never ran, and one process runs at most. A second restart changes nothing.
#[test]
fn a_restart_takes_each_starting_job_by_its_table() {
    saman::entry(|b| {
    let t = tempfile::tempdir().unwrap();
    let mut s = store(b, t.path());
    for id in ["xr", "xl", "xg"] {
        s.submit(job(id, &[]), &ctx(100)).unwrap();
    }
    placed(&mut s, "xr", Site::Runner("r1".into()), 101);
    placed(&mut s, "xl", Site::Local, 101);
    placed(&mut s, "xg", Site::Local, 101);
    let mut s = reload(b, t.path());
    s.restart(&|j: &super::phase::Job| if j.id == "xl" { ALIVE } else { GONE }, &ctx(200)).unwrap();
    assert!(
        matches!(phase(&s, "xr"), Phase::Detached { ref runner, attempt: 1, .. } if runner == "r1"),
        "{:?}",
        phase(&s, "xr")
    );
    assert!(
        matches!(
            phase(&s, "xl"),
            Phase::Running {
                site: Site::Local,
                attempt: 1
            }
        ),
        "a live unit is adopted: {:?}",
        phase(&s, "xl")
    );
    assert!(
        matches!(
            phase(&s, "xg"),
            Phase::Ready {
                why: Why::New(Some(super::phase::Requeue::NotStarted)),
                ..
            }
        ),
        "no process of it lives: back to the queue: {:?}",
        phase(&s, "xg")
    );
    assert!(s.get("xg").unwrap().room.is_none(), "it holds no room");
    let once = s.jobs();
    s.restart(&|j: &super::phase::Job| if j.id == "xl" { ALIVE } else { GONE }, &ctx(201)).unwrap();
    assert_eq!(s.jobs(), once, "a second restart changes nothing");
}).unwrap();
}

// [D] pure (temp jobs.db): a stop takes a starting job as it takes the phase its start leads to: a cancel on its runner,
// a kill here.
#[test]
fn a_stop_takes_a_starting_job() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xr", &[]), &ctx(100)).unwrap();
        s.submit(job("xl", &[]), &ctx(100)).unwrap();
        placed(&mut s, "xr", Site::Runner("r1".into()), 101);
        placed(&mut s, "xl", Site::Local, 101);
        let stop = Stop {
            by: "you".into(),
            at: 102,
        };
        let fx = s.apply("xr", Event::Stop(stop.clone()), &ctx(102)).unwrap();
        assert!(fx.contains(&(
            "xr".into(),
            Effect::Cancel {
                runner: "r1".into(),
                attempt: 1
            }
        )));
        let fx = s.apply("xl", Event::Stop(stop), &ctx(102)).unwrap();
        assert!(fx.contains(&("xl".into(), Effect::Kill)));
        assert!(matches!(
            phase(&s, "xl"),
            Phase::Stopping {
                site: Site::Local,
                ..
            }
        ));
    })
    .unwrap();
}

fn red() -> Event {
    Event::verdict(Verdict::Red)
}

// [D] pure: a build's record keeps the last red end of each tree, oldest first, and no more than `RED_ENDS` of them
#[test]
fn a_builds_red_ends_are_one_for_each_tree_and_bounded() {
    let mut j = job("art", &[]);
    j.kind = super::phase::Kind::Build;
    let mut ends_red = |tree: usize, error: &str| {
        j.input = Some(format!("t{tree}"));
        j.phase = Phase::Ended(End {
            verdict: Verdict::Red,
            at: 100,
            how: How::Ran(Site::Runner("r1".into())),
            failure: Some(Failure::Step {
                step: 1,
                steps: 1,
                exit: Some(101),
                signal: None,
                tail: vec![error.into(), " ".into()],
            }),
            cache: None,
            phases: vec![],
        });
        j.reds = j.red_ends();
        let of = |r: &super::phase::RedEnd| (r.input.clone().unwrap_or_default(), r.error.clone());
        j.reds.iter().map(of).collect::<Vec<_>>()
    };
    let end = |tree: usize, error: &str| (format!("t{tree}"), error.to_string());
    assert_eq!(ends_red(0, "one"), [end(0, "one")]);
    assert_eq!(ends_red(1, "two"), [end(0, "one"), end(1, "two")]);
    assert_eq!(ends_red(0, "three"), [end(1, "two"), end(0, "three")]);
    let max = super::phase::RED_ENDS;
    let mut last = vec![];
    for tree in 2..max + 2 {
        last = ends_red(tree, "e");
    }
    assert_eq!(last.len(), max);
    assert_eq!(last.first(), Some(&end(2, "e")), "the oldest went");
}

/// Job xz, which may start again, runs on r1 as attempt 1, which the runner's controller froze and let go on.
fn thawed(b: &saman::Blocking, dir: &std::path::Path) -> Store {
    let mut s = store(b, dir);
    let mut j = job("xz", &[]);
    j.spec.restartable = true;
    s.submit(j, &ctx(100)).unwrap();
    running_on(&mut s, "xz", "r1", 101);
    let why = super::phase::FrozenWhy::Control {
        need_mib: 4000,
        signal: Some(forseti::control::Signal::MemSomeUser),
        pct: 5,
        disk_mbs: None,
    };
    let deadline = 5000;
    s.apply("xz", Event::Froze { why, deadline }, &ctx(110))
        .unwrap();
    s.apply("xz", Event::Thawed, &ctx(170)).unwrap();
    s
}

// [D] the attempt that was frozen passed, and a row of an attempt before it did not: the job is red, and it does not run once
// more for the freeze, which hurt nothing
#[test]
fn a_pass_after_a_freeze_does_not_rerun_for_an_earlier_red_row() {
    use super::{Evidence, Verdicts};
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = thawed(b, t.path());
        let verdicts = Verdicts {
            attempt: Verdict::Pass,
            job: Verdict::Red,
        };
        let ev = Evidence::default();
        assert!(!s.goes_back("xz", verdicts.clone(), &ev, None, &ctx(200)));
        s.apply_ended("xz", verdicts, &ev, None, &ctx(200)).unwrap();
        assert!(
            matches!(phase(&s, "xz").ended(), Some(e) if e.verdict == Verdict::Red),
            "{:?}",
            phase(&s, "xz")
        );
    })
    .unwrap();
}

// [D] the store's last guard: a pass whose rows say that one did not pass is written as red, with what failed, and no unit
// of it gets a pass record; with no such row it is a pass with its record
#[test]
fn a_pass_with_a_failed_row_is_written_as_red() {
    use super::{Evidence, RowCounts, StageRef, UnitResult};
    saman::entry(|b| {
        for (failed, want, records) in [(0, Verdict::Pass, 1), (1, Verdict::Red, 0)] {
            let t = tempfile::tempdir().unwrap();
            let mut s = store(b, t.path());
            let mut j = job("x1", &[]);
            j.stage = Some(StageRef {
                digest: "d".into(),
                tree: "t".into(),
            });
            s.submit(j, &ctx(100)).unwrap();
            running_on(&mut s, "x1", "r1", 101);
            let ev = Evidence {
                rows: RowCounts { ran: 3, failed },
                units: vec![UnitResult {
                    unit: "u1".into(),
                    key: "k".into(),
                    passed: true,
                    tests: 3,
                    empty: false,
                }],
                ..Evidence::default()
            };
            s.apply_ended("x1", Verdict::Pass, &ev, None, &ctx(103))
                .unwrap();
            let end = phase(&s, "x1").ended().cloned().expect("the job ended");
            assert_eq!(
                (&end.verdict, s.pass_count()),
                (&want, records),
                "{failed} failed"
            );
            let tests = Failure::Tests {
                ran: 3,
                failed: 1,
                first: vec![],
            };
            assert_eq!(end.failure, (failed > 0).then_some(tests));
        }
    })
    .unwrap();
}

// [D] pure (allocator design, 5.3.5): a fail of the attempt a runner's controller froze runs the job once more, with its
// own reason and counted as no fail (a restart keeps the count); a second fail, of an attempt not frozen, ends it red
#[test]
fn a_fail_after_a_freeze_reruns_once_exempt() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = thawed(b, t.path());
        let fx = s.apply("xz", red(), &ctx(200)).unwrap();
        assert!(
            matches!(
                phase(&s, "xz"),
                Phase::Ready {
                    why: Why::New(Some(super::phase::Requeue::AfterFreeze)),
                    ..
                }
            ),
            "{:?}",
            phase(&s, "xz")
        );
        assert!(
            fx.iter().all(|(_, e)| !matches!(e, Effect::Ended(_))),
            "{fx:?}"
        );
        let mut s = reload(b, t.path());
        assert_eq!(s.get("xz").unwrap().freeze_reruns, 1);
        s.apply(
            "xz",
            super::testkit::placed(Site::Runner("r1".into()), 2, 210),
            &ctx(210),
        )
        .unwrap();
        s.apply("xz", Event::Accepted, &ctx(211)).unwrap();
        s.apply("xz", red(), &ctx(300)).unwrap();
        assert!(
            matches!(phase(&s, "xz").ended(), Some(e) if e.verdict == Verdict::Red),
            "{:?}",
            phase(&s, "xz")
        );
    })
    .unwrap();
}

// [D] pure (allocator design, 5.3.5): the `oom` of a protected job (past `evict-max` sheds) ends it at once as needing
// more than the machine, with no re-run, whatever the re-run mode allows
#[test]
fn a_protected_oom_needs_more_than_the_machine() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("xo", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "xo", "r1", 101);
        let mut run = oom(4096, 8, forseti::RerunMode::Smart, 3, 20_000);
        run.protected = true;
        s.apply("xo", Event::Oom(run), &ctx(110)).unwrap();
        assert!(
            matches!(
                phase(&s, "xo").ended(),
                Some(End {
                    how: How::Oom(forseti::OomEnd::NeedsMoreThanTheMachine { .. }),
                    ..
                })
            ),
            "{:?}",
            phase(&s, "xo")
        );
    })
    .unwrap();
}

/// The end of a job that ran at SITE and ended with VERDICT, as the store's transition writes it.
fn ended_at(b: &saman::Blocking, site: Site, verdict: Verdict) -> End {
    let t = tempfile::tempdir().unwrap();
    let mut s = store(b, t.path());
    s.submit(job("x1", &[]), &ctx(100)).unwrap();
    match site {
        Site::Runner(r) => running_on(&mut s, "x1", &r, 101),
        Site::Local => placed(&mut s, "x1", Site::Local, 101),
    }
    s.apply("x1", Event::verdict(verdict), &ctx(103)).unwrap();
    match phase(&s, "x1") {
        Phase::Ended(e) => e,
        p => panic!("no end: {p:?}"),
    }
}

// [D] (a run of 2026-12-23 that a cancel ended read as a failed step): a job that ran and ended cancelled with no stop in
// the store reads as stopped, by whom the store knows; a red end stays a failed step
#[test]
fn an_end_that_a_cancel_made_reads_as_stopped() {
    use super::reason::end_reason;
    use runstav::methods::runners::EndReason;
    saman::entry(|b| {
        let stopped = |by: &str| EndReason::Stopped { by: by.into() };
        assert_eq!(
            end_reason(&ended_at(b, Site::Runner("r1".into()), Verdict::Cancelled)),
            stopped("runner r1 (the hub has no record of a stop)")
        );
        assert_eq!(
            end_reason(&ended_at(b, Site::Local, Verdict::Cancelled)),
            stopped("the hub")
        );
        assert!(matches!(
            end_reason(&ended_at(b, Site::Runner("r1".into()), Verdict::Red)),
            EndReason::StepFailed { .. }
        ));
    })
    .unwrap();
}

// [D] a stop of the user stays the user's, also when the runner's `cancelled` verdict makes the end
#[test]
fn a_stop_of_the_user_reads_as_the_users() {
    use super::reason::end_reason;
    use runstav::methods::runners::EndReason;
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        s.submit(job("x1", &[]), &ctx(100)).unwrap();
        running_on(&mut s, "x1", "r1", 101);
        let stop = Stop {
            by: "you".into(),
            at: 102,
        };
        s.apply("x1", Event::Stop(stop), &ctx(102)).unwrap();
        s.apply("x1", Event::verdict(Verdict::Cancelled), &ctx(103))
            .unwrap();
        let Phase::Ended(e) = phase(&s, "x1") else {
            panic!("no end");
        };
        assert_eq!(end_reason(&e), EndReason::Stopped { by: "you".into() });
    })
    .unwrap();
}

/// The wake sweep's question (the runners' memory, 2026-12-25: the whole job list was over the link's 16 MiB, so the sweep
/// never ran): the ended jobs that a session started, by id, in pages, ids and sessions only.
#[test]
fn the_ended_jobs_with_a_session_come_in_pages() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(b, t.path());
        let sessions = [
            ("xa", Some("s1")),
            ("xb", None),
            ("xc", Some("s2")),
            ("xd", Some("s1")),
            ("xe", Some("s2")),
        ];
        for (id, session) in sessions {
            let mut j = job(id, &[]);
            j.session = session.map(Into::into);
            s.submit(j, &ctx(100)).unwrap();
        }
        // `xe` stays in the queue
        for id in ["xa", "xb", "xc", "xd"] {
            let stop = Stop {
                by: "you".into(),
                at: 101,
            };
            s.apply(id, Event::Stop(stop), &ctx(101)).unwrap();
        }
        let of = |id: &str, sid: &str| (id.to_string(), sid.to_string());
        let check = |s: &Store| {
            assert_eq!(
                s.ended_sessions(None, 2),
                (vec![of("xa", "s1"), of("xc", "s2")], true)
            );
            assert_eq!(
                s.ended_sessions(Some("xc"), 2),
                (vec![of("xd", "s1")], false)
            );
        };
        check(&s);
        // a hub that started again holds the ended jobs apart from the live ones
        check(&reload(b, t.path()));
    })
    .unwrap();
}
