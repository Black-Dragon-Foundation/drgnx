use super::state_hold::bench;
use super::*;
use forseti::Verdict;

// [D] pure: a row-selected rerun of one nextest row, named as the junit parser names it (`classname::name`), selects
// exactly that row by the group the parser reported (the binary id, which may hold `::` or `/`), never by splitting
// the name: a lib row, an integration binary's row and a bin row
#[test]
fn a_junit_row_reruns_by_its_reported_class_and_test() {
    let mut spec = blank_spec("x1");
    spec.command = vec!["run".into(), ROWS.into()];
    let template = "args:--filterset=binary_id(={class}) & test(={test})";
    let rows = [
        ("mycrate::tests::bad", "mycrate", "tests::bad"),
        ("mycrate::it::foo", "mycrate::it", "foo"),
        (
            "mycrate::bin/mycrate::tests::good",
            "mycrate::bin/mycrate",
            "tests::good",
        ),
    ];
    for (row, class, test) in rows {
        let suite = Suite {
            parser: "junit".into(),
            dialect: Some(template.into()),
            listed: vec![row.into()],
            classes: [(row.to_string(), class.to_string())].into(),
        };
        assert_eq!(
            attempt_spec(&spec, Some(&suite), None).command,
            [
                "run".to_string(),
                format!("--filterset=binary_id(={class}) & test(={test})")
            ],
            "{row}"
        );
    }
    // a row of another parser has no class: `{test}` is the whole name
    let tap = Suite {
        parser: "tap".into(),
        dialect: Some(template.into()),
        listed: vec!["mycrate::it::foo".into()],
        classes: Default::default(),
    };
    assert_eq!(
        attempt_spec(&spec, Some(&tap), None).command,
        ["run", "--filterset=binary_id(=) & test(=mycrate::it::foo)"]
    );
}

// [D] pure (the runner switch, 2026-12-15: a filtered red or mutation run could not name its tests) a stage word
// `nextest='test(/a|b/) & package(x)'` is one nextest filterset: the job's command holds it as ONE argv item, byte for
// byte, in the place of `{rows}`, with no shell and no wrapper; the job's identity is a hash of the word
#[test]
fn a_nextest_filterset_reaches_the_jobs_argv_unchanged() {
    let mut spec = blank_spec("x1");
    spec.command = vec!["cargo".into(), "nextest".into(), "run".into(), ROWS.into()];
    let template =
        "args:--filterset={?expr:{expr}:?}{?class:binary_id(={class}) & :?}{?test:test(={test}):?}";
    for filterset in [
        "test(/a|b/) & package(x)",
        "package(leidangr) & test(=a_b)",
        "test(/frozen_move::|local_freeze::/)",
    ] {
        let suite = Suite {
            parser: "junit".into(),
            dialect: Some(template.into()),
            listed: forseti::dialect::rows_of(filterset),
            classes: Default::default(),
        };
        assert_eq!(
            attempt_spec(&spec, Some(&suite), None).command,
            [
                "cargo",
                "nextest",
                "run",
                &format!("--filterset={filterset}")
            ],
            "{filterset}"
        );
    }
}

// [D] pure (the flip's write-back proof, 2026-12-14: `fix=A,B` and `scenes=X` ended `infra: pack`, "the placeholder {rows}
// is unknown") a stage whose parser reads no rows (`exit`) takes rows when it declares `select = "args:…"`: that only
// fills `{rows}` in the command, whatever the parser. Its requeue runs the whole selection again (it has no results).
// An `exit` stage with no `select` takes none.
#[test]
fn an_exit_stage_with_an_args_select_takes_rows() {
    let mut spec = blank_spec("x1");
    spec.command = vec![
        "sh".into(),
        "-c".into(),
        "go".into(),
        "sh".into(),
        ROWS.into(),
    ];
    let exit = Suite {
        parser: "exit".into(),
        dialect: Some("args:{name}".into()),
        listed: vec!["A".into(), "B".into()],
        classes: Default::default(),
    };
    assert!(selects_rows(&spec, Some(&exit)));
    let a = attempt_spec(&spec, Some(&exit), None);
    assert_eq!(a.command, ["sh", "-c", "go", "sh", "A", "B"]);
    assert_eq!(a.select.as_deref(), Some("A B"));
    // a requeue: no row has a result, so the whole selection runs again
    assert_eq!(
        attempt_spec(&spec, Some(&exit), Some(&Rows::default())).command,
        a.command
    );
    // no `select`: no dialect, no rows
    let bare = Suite {
        dialect: None,
        ..exit
    };
    assert!(!selects_rows(&spec, Some(&bare)));
    assert_eq!(attempt_spec(&spec, Some(&bare), None), spec);
}

// [D] pure: a first attempt runs every listed row; a requeue only those without a result
#[test]
fn a_requeue_runs_only_the_rows_without_a_result() {
    let mut spec = blank_spec("x1");
    spec.command = vec!["run".into(), ROWS.into()];
    let listed: Vec<String> = (1..=5).map(|i| format!("t{i}")).collect();
    let suite = Suite {
        parser: "junit".into(),
        dialect: Some("args:{name}".into()),
        listed: listed.clone(),
        classes: Default::default(),
    };
    let first = attempt_spec(&spec, Some(&suite), None);
    assert_eq!(first.command, ["run", "t1", "t2", "t3", "t4", "t5"]);
    assert_eq!(first.select.as_deref(), Some("t1 t2 t3 t4 t5"));
    let mut rows = Rows::default();
    rows.record(1, "t1", "pass", "desktop");
    rows.record(1, "t3", "fail", "desktop");
    let second = attempt_spec(&spec, Some(&suite), Some(&rows));
    assert_eq!(second.command, ["run", "t2", "t4", "t5"]);
    assert_eq!(second.select.as_deref(), Some("t2 t4 t5"));
    // the whole job again, as it is: no place for the selector (a placeholder inside an item is no place), no dialect,
    // or no suite
    let mut no_place = spec.clone();
    no_place.command[1] = format!("all-{ROWS}");
    let no_dialect = Suite {
        dialect: None,
        ..suite.clone()
    };
    for (s, su) in [
        (&no_place, Some(&suite)),
        (&spec, Some(&no_dialect)),
        (&spec, None),
    ] {
        assert!(!selects_rows(s, su));
        assert_eq!(attempt_spec(s, su, Some(&rows)), *s);
    }
    assert!(selects_rows(&spec, Some(&suite)));
}

/// A queue over DIR whose job `x1` (a suite of three rows) runs on runner `r1`, and whose log holds every row, ready for
/// the link to be lost. RESTORE: the restore story runs first, as in a hub (until it has, the owner holds every message
/// that is not a setup, and the file thread's answer `Msg::FileDone` is one). The clock (kept by the caller) is a
/// `stund::Manual` at the test's time 100, so the owner's own ticks are at the test's time too.
async fn a_rows_job_on_r1(
    b: &saman::Blocking,
    dir: &std::path::Path,
    restore: bool,
) -> (
    TestQueue,
    mpsc::UnboundedReceiver<LinkEvent>,
    stund::ThreadClock,
) {
    use super::super::super::transport::{Channel, Channels};
    let clock =
        stund::Manual::with_wall(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100))
            .on_this_thread();
    let (q, rx) = Queue::for_test(
        b,
        QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.to_path_buf(),
            local: one_slot_runner(b, dir),
            store: dir.join("jobs.db"),
            store_must_exist: false,
            disks: urdr::disk::Disks::default(),
        },
    );
    if restore {
        q.restore_owned(kept(&q, None).await, Default::default())
            .await
            .expect("the restore");
    }
    q.adopt_on_owner("xbusy", Priority::P1, 100);
    let idle = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
    let session = Session::start(
        "r1",
        Default::default(),
        Channels {
            control: idle(),
            bulk_in: idle(),
            bulk_out: idle(),
        },
        q.route(),
        q.link_events(),
    );
    super::prove(&q, "r1");
    q.add_runner_on_owner(
        RemoteRunner {
            os: Default::default(),
            arch: "x86_64".into(),
            name: "r1".into(),
            trust: RunnerTrust::Mine,
            accept: Accept::All,
            grace_s: 0,
            image: None,
            role: forseti::MachineRole::Dedicated,
            enabled: Default::default(),
        },
        session,
    );
    let hello = Frame::HelloOk {
        version: PROTO_VERSION,
        bundle: String::new(),
        hub_id: "h".into(),
        runner_id: String::new(),
        boot_id: String::new(),
        linger: false,
        attempts: vec![],
        missing: vec![],
        ceiling_mib: 0,
    };
    q.on_link(
        LinkEvent::Frame {
            runner: "r1".into(),
            link: 0,
            frame: hello,
        },
        100,
    );
    settle_room(&q, "r1", 8000, 100);
    let listed: Vec<String> = ["t1", "t2", "t3"].map(String::from).to_vec();
    let mut spec = blank_spec("x1");
    spec.command = vec!["run".into(), ROWS.into()];
    q.submit_on_owner(
        Submit {
            id: "x1".into(),
            session: Some("s1".into()),
            own: Priority::P3,
            spec,
            place: Placement {
                heavy: true,
                suite: Some(Suite {
                    parser: "tap".into(),
                    dialect: Some("args:{name}".into()),
                    listed,
                    classes: Default::default(),
                }),
                ..Placement::default()
            },
            pending: None,
            inputs: None,
        },
        100,
    );
    q.tick(100);
    assert_eq!(
        q.row_on_owner("x1").and_then(|r| r.machine),
        Some("r1".into())
    );
    // every listed row reached the hub's copy before the link was lost
    eitri::fs::create_dir_all_async(dir.join("x1"))
        .await
        .unwrap();
    let rows = "ok 1 - t1\nok 2 - t2 # SKIP\nok 3 - t3\n";
    eitri::fs::write_async(dir.join("x1/log"), rows)
        .await
        .unwrap();
    (q, rx, clock)
}

/// The link of `a_rows_job_on_r1`'s runner, lost.
fn r1_lost() -> LinkEvent {
    LinkEvent::Lost {
        runner: "r1".into(),
        why: "test".into(),
    }
}

// [D] pure (a runner's link fed by hand): attempt 1 is lost after every row is in the hub's copy of its log; the
// job ends from those rows, judged as a finish is, and nothing runs again
#[test]
fn a_requeue_with_every_row_done_finishes_from_the_rows() {
    saman::entry(|b| {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx, _clock) = a_rows_job_on_r1(b, dir.path(), true).await;
        let mut outs = q.take_out().expect("the queue's output");
        let mut out = q.on_link(r1_lost(), 110);
        // the log is kept and read on the queue's file thread, and the rows decide the job on the owner after it
        q.settle(b);
        while let Ok(o) = outs.try_recv() {
            out.extend(o.fx.outcomes);
        }
        out.extend(q.tick(110).outcomes);
        let [
            Outcome::Done {
                id,
                attempt: 1,
                result,
                shared: None,
                ..
            },
        ] = &out[..]
        else {
            let job = q.core(|st| st.job("x1").map(|j| (j.attempt, j.phase)));
            let files: Vec<_> = eitri::fs::read_dir_async(dir.path().join("x1")).await
                .map(|d| d.filter_map(Result::ok).map(|e| e.file_name()).collect())
                .unwrap_or_default();
            panic!(
                "the job didn't end from its rows: {out:?}; the job: {job:?}; its folder: {files:?}"
            );
        };
        assert_eq!(id, "x1");
        assert_eq!(result["verdict"], "Pass", "{result}");
        assert_eq!(
            result["counts"],
            json!({"ran": 2, "passed": 2, "failed": 0, "skipped": 1, "crashed": 0})
        );
        assert_eq!(q.row_on_owner("x1"), None, "the job left the queue");
        assert!(q.tick(120).starts.is_empty());
    })
}).unwrap();
}

// [D] pure (jobs.db in a folder): what placement learned comes back after a hub restart; with no history,
// nothing is learned and placement is the static rule's
#[test]
fn learned_placement_comes_back_after_a_restart() {
    saman::entry(|b| {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let queue = || {
            Queue::for_test(b, QueueCfg {
                hub_id: "h".into(),
                exec_root: dir.path().to_path_buf(),
                local: one_slot_runner(b, dir.path()),
                store: dir.path().join("jobs.db"),
                store_must_exist: false,
                disks: urdr::disk::Disks::default(),
            })
            .0
        };
        let fresh = queue();
        fresh.restore_kept_on_owner(kept(&fresh, None).await);
        assert_eq!(fresh.core(|st| st.learned.clone()), Learned::default());
        assert!(fresh.core(|st| st.history.is_empty()));
        // one writer per file: each hub's queue ends before the next one opens, as a hub's stop does
        assert!(fresh.end(b).is_some(), "the queue ended");
        let mut spec = blank_spec("x1");
        spec.command = vec!["make".into(), "check".into()];
        let ran = |verdict: &str, wall: f64, disturbed: bool| json!({"verdict": verdict, "wall_s": wall, "cpu_s": wall, "mem_peak_mib": 100, "io_mib": 1200, "disturbed": disturbed});
        let q = queue();
        let runs = [
            ("desktop", ran("Pass", 600.0, false), 10),
            ("laptop", ran("Red", 900.0, false), 20),
            // a run that was paused teaches its memory and no time; a timeout is kept (a censored row, job-sizing design
            // §5.1)
            ("laptop", ran("Pass", 9000.0, true), 30),
            ("laptop", ran("Timeout", 9000.0, false), 40),
        ];
        let one = spec.clone();
        q.hand(move |_, q, st| {
            for (machine, result, at) in &runs {
                q.record_run(st, &one, machine, result, *at);
            }
        });
        q.flush().await;
        let live = q.core(|st| st.learned.clone());
        assert_eq!(live.ratio("laptop", "desktop"), Some(1.5));
        assert!(q.end(b).is_some(), "the queue ended");
        let again = queue();
        again.restore_kept_on_owner(kept(&again, None).await);
        let key = forseti::history_key(&spec);
        let (learned, rows) = again.core(move |st| {
            (
                st.learned.clone(),
                st.history_of(&key)
                    .iter()
                    .map(|r| (r.io_mib, r.disturbed))
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(learned, live);
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows.iter().filter(|(_, disturbed)| *disturbed).count(),
            1,
            "a restart still knows which run was paused: {rows:?}"
        );
        assert!(
            rows.iter().all(|(io, _)| *io == 1200),
            "the IO a job read and wrote survives a restart"
        );
    })
}).unwrap();
}

/// The schema number of the file at PATH, its jobs, its pass records and its history rows.
fn number_and_rows(path: &std::path::Path) -> (String, [i64; 3]) {
    let c = urdr::open_scratch(path).unwrap();
    let count = |table: &str| -> i64 {
        c.query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
            .unwrap()
    };
    let number = c
        .query_row("select value from meta where key = 'schema'", [], |r| {
            r.get(0)
        })
        .unwrap();
    (
        number,
        [count("job"), count("job_unit_pass"), count("rq_history")],
    )
}

// [D] pure (jobs.db 15 to 16, `rq_history.disturbed`): a file at 15 with a job in its queue, a pass record and a history
// opens at the newest number with every row, no run of it was paused, and the job is placed. The copy that the step made first, put back
// as `ratatoskr update --back` does, is a file at 15 with the same rows
#[test]
fn a_filled_jobs_db_at_15_keeps_its_queue_and_its_history() {
    urdr::schema::testing::as_the_update();
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jobs.db");
            let waiting = job("x1", Priority::P3, 64);
            let key = forseti::history_key(&waiting.spec);
            {
                let (q, _rx) = test_queue(b, dir.path(), None, true);
                let spec = waiting.spec.clone();
                q.submit_on_owner(waiting, 100);
                q.hand(move |_, q, st| {
                    for (peak, at) in [(100, 10), (200, 20)] {
                        let ran = json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": peak});
                        q.record_run(st, &spec, "r1", &ran, at);
                    }
                });
                q.flush().await;
                assert!(q.end(b).is_some(), "the queue ended");
            }
            {
                // the file as the version before wrote it
                let c = urdr::open_scratch(&path).unwrap();
                c.execute_batch(
                    "alter table rq_history drop column disturbed; \
                     alter table job drop column kind; alter table job drop column session; \
                     alter table job drop column submitted; alter table job drop column name; \
                     alter table job drop column project; alter table job drop column verdict; \
                     alter table job drop column stage; alter table job drop column stage_digest; \
                     alter table rq_history drop column work; \
                     drop table rq_disk; \
                     update meta set value = '15' where key = 'schema'; \
                     insert into job_unit_pass(stage, unit, key, job, at, tests) values ('s', 'u', 'k', 'xp', 1, 5);",
                )
                .unwrap();
            }
            let (number, before) = number_and_rows(&path);
            assert_eq!(number, "15");
            assert!(before.iter().all(|n| *n > 0), "the file is filled: {before:?}");

            let (q, _rx) = test_queue_unrestored(b, dir.path(), None, true);
            let alive = ["xbusy".to_string()].into_iter().collect();
            // what the file held, as the hub's start reads it
            let was = kept(&q, None).await;
            q.restore_owned(was, alive).await.unwrap();
            let rows = q.core(move |st| {
                st.history_of(&key)
                    .iter()
                    .map(|r| (r.mem_peak_mib, r.disturbed))
                    .collect::<Vec<_>>()
            });
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert!(rows.iter().all(|(_, disturbed)| !disturbed), "{rows:?}");
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"), "the job goes on");
            assert!(q.end(b).is_some(), "the queue ended");
            // read once the queue let go of the file: it has one writer. The health check of r1 is one more job
            let [jobs, passes, runs] = before;
            let newest = crate::jobs_db::SCHEMA.steps.last().unwrap().to.to_string();
            assert_eq!(
                number_and_rows(&path),
                (newest, [jobs + 1, passes, runs])
            );

            let install = urdr::schema::install(&path);
            let copy = urdr::schema::snapshot_path(&path, &install.backup_root, install.commit);
            urdr::schema::restore(b, &copy, &path).unwrap();
            assert_eq!(number_and_rows(&path), ("15".to_string(), before));
        })
    })
    .unwrap();
}

// [D] pure (Task 10b): what a result says its cgroup read and wrote becomes the job's expected IO, per runner
#[test]
fn an_offer_carries_the_jobs_expected_io() {
    saman::entry(|b| {
    saman::entry(|_| {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, false);
    let spec = blank_spec("x1");
    let ran = |io: u64| json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": 100, "io_mib": io});
    let (before, after) = q.hand(move |_, q, st| {
        let before = st.expected_on(&spec, "r1").io_p95_mbps;
        q.record_run(st, &spec, "r1", &ran(1200), 10);
        (before, st.expected_on(&spec, "r1").io_p95_mbps)
    });
    assert_eq!(before, None);
    assert_eq!(after, Some(20.0));
}).unwrap();
}).unwrap();
}

// [D] pure (the user, 2026-12-15, D2: a memory ceiling is set above the highest peak seen, not above the p95, which an
// out-of-memory kill then beats): `jobs history NAME` says each machine's highest peak as well as its p95.
#[test]
fn a_name_s_history_says_the_highest_peak_of_each_machine() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, false);
        let mut spec = blank_spec("x1");
        spec.suite = Some("nextest".into());
        let ran = |peak: u64| {
            json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": peak})
        };
        let lines = q.hand(move |_, q, st| {
            for (i, peak) in [600, 9000, 700, 650].into_iter().enumerate() {
                q.record_run(st, &spec, "r1", &ran(peak), 10 + i as u64);
            }
            q.record_run(st, &spec, "r2", &ran(300), 50);
            // a row of the older peak definition (it counted the page cache) says nothing of memory: no figure counts it
            let rows = st
                .history
                .get_mut(&forseti::history_key(&spec))
                .and_then(|m| m.get_mut("r1"))
                .unwrap();
            let mut old = rows[0].clone();
            old.mem_peak_mib = 50_000;
            old.sz.mem_basis = 0;
            rows.push(old);
            q.history_by_name_in(st, "nextest")
        });
        let max_of = |m: &str| lines.iter().find(|l| l.machine == m).map(|l| l.mem_max_mib);
        assert_eq!(max_of("r1"), Some(Some(9000)), "{lines:?}");
        assert_eq!(max_of("r2"), Some(Some(300)), "{lines:?}");
    })
    .unwrap();
}

// [D] pure (design §0.3 R6): admission reads the job's history. A runner's offer carries what the job's runs there
// expect (else its runs elsewhere); a job with no runs anywhere is offered with nothing known.
#[test]
fn an_offer_carries_the_jobs_history_on_that_runner() {
    saman::entry(|b| {
        saman::entry(|_| {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, false);
    let spec = blank_spec("x1");
    let ran =
        |peak: u64| json!({"verdict": "Pass", "wall_s": 60.0, "cpu_s": 60.0, "mem_peak_mib": peak});
    q.hand(move |_, q, st| {
        assert_eq!(st.expected_on(&spec, "r1").mem_p95_mib, None);
        q.record_run(st, &spec, "r1", &ran(600), 10);
        q.record_run(st, &spec, "r1", &ran(600), 20);
        q.record_run(st, &spec, "r2", &ran(3000), 30);
        assert_eq!(st.expected_on(&spec, "r1").mem_p95_mib, Some(600));
        assert_eq!(st.expected_on(&spec, "r2").mem_p95_mib, Some(3000));
        assert!(st.expected_on(&spec, "r3").known(), "runs elsewhere count");
    });
}).unwrap();
    })
    .unwrap();
}

// [D] pure (proof run 9: an xtask job ended "it ran past its 255 s time box", three times a few quiet runs' wall, on a
// loaded laptop): an offer carries a CPU limit from the job's cold passes on that runner, none before ten of them, and
// slow wall times (a loaded machine) never lower it: the limit reads CPU seconds
#[test]
fn an_offer_limits_cpu_time_from_ten_cold_passes_and_never_wall_time() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let mut spec = blank_spec("x1");
            spec.timeout_s = 3600;
            let cold = |wall: f64, cpu: f64| {
                json!({"verdict": "Pass", "wall_s": wall, "cpu_s": cpu, "mem_peak_mib": 100, "in_place": false})
            };
            q.hand(move |_, q, st| {
                let os = forseti::Os::Linux;
                assert_eq!(st.cpu_limit_on(&spec, "r1", os), None, "no runs");
                for i in 0..9 {
                    q.record_run(st, &spec, "r1", &cold(85.0, 100.0), 10 + i);
                }
                assert_eq!(st.cpu_limit_on(&spec, "r1", os), None, "nine cold passes");
                // a loaded machine: a long wall time with the same CPU time
                q.record_run(st, &spec, "r1", &cold(900.0, 100.0), 30);
                assert_eq!(
                    st.cpu_limit_on(&spec, "r1", os),
                    Some(forseti::history::CpuLimit {
                        limit_s: 300,
                        runs: 10
                    }),
                    "three times the p95 of CPU time, whatever the wall time was"
                );
                // a selection's runs are not one amount of work (gates c51-all2/3): ten of them give no limit
                let mut chosen = spec.clone();
                chosen.select = Some("a/b".into());
                for i in 0..10 {
                    q.record_run(st, &chosen, "r1", &cold(85.0, 100.0), 40 + i);
                }
                assert_eq!(st.cpu_limit_on(&chosen, "r1", os), None, "a selection");
                // another runner has none of its own
                assert_eq!(st.cpu_limit_on(&spec, "r9", os), None);
                // a Mac's runner reads no CPU time of a job: the same ten passes give it no limit, only the wall maximum
                assert_eq!(
                    st.cpu_limit_on(&spec, "r1", forseti::Os::Macos),
                    None,
                    "a Mac keeps the wall maximum"
                );
            });
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure (the owner's diagnostics, a proof run of 2026-12-12 stalled it and nothing named the message): what the owner
// spent on each kind of message is in the stall dump's lines: a runner's frame under its `t` word, an ask as `ask`
#[test]
fn the_owner_says_what_it_spent_on_each_kind_of_message() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let r = JobRef {
                job: "x1".into(),
                attempt: 1,
                nonce: Nonce([1; 16]),
            };
            let link = link_of(&q, "r1");
            for i in 0..3 {
                q.send_link(LinkEvent::Frame {
                    runner: "r1".into(),
                    link,
                    frame: Frame::Row {
                        r: r.clone(),
                        name: format!("t{i}"),
                        verdict: "pass".into(),
                    },
                })
                .await;
            }
            // a setup after them: the owner has handled the three frames
            q.core(|_| ());
            let text = q.owner_kinds();
            assert!(text.starts_with("in hand: "), "{text}");
            assert!(text.contains("\nrow: 3 messages, "), "{text}");
            assert!(text.contains("\nsetup: "), "{text}");
        })
    })
    .unwrap();
}

// [D] pure (a cgroup tree in a folder, as `slices.rs`'s rows): a job here counts what its slice uses (design §0.3
// R2, C1): `memory.current` 3 GiB less 0.5 GiB of page cache is 2,560 MiB, read at each tick
#[cfg(target_os = "linux")]
#[test]
fn a_local_job_counts_what_its_slice_uses() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let manager = dir.path().join("cg");
        let slice = crate::exec::unit::job_slice_name("x1");
        let at = manager.join(jord::linux::probe::slice_path(&slice));
        eitri::fs::create_dir_all(b, &at).unwrap();
        eitri::fs::write(b, at.join("memory.current"), format!("{}\n", 3u64 << 30)).unwrap();
        eitri::fs::write(
            b,
            at.join("memory.stat"),
            format!("anon 1\nfile {}\n", 512u64 << 20),
        )
        .unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, false);
        q.read_local_use(Box::new(move |b, id| {
            crate::runners::local::slice_used_mib(
                b,
                &manager,
                &crate::exec::unit::job_slice_name(id),
            )
        }));
        q.submit_on_owner(here_job("x1", Priority::P3, 4096), 100);
        assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
        q.tick(101);
        assert_eq!(here(&q, "x1").current_mib, 2560);
    })
    .unwrap();
}

/// Job ID as this machine's room counts it now (the store's job here, its use as last measured).
fn here(q: &Queue, id: &str) -> RunningJob {
    let id = id.to_string();
    q.core(move |st| {
        st.local_running_now()
            .into_iter()
            .find(|r| r.id.0 == id)
            .expect("the job runs here")
    })
}

// [D] pure (the room's one owner, w5f commit 11): a stop here holds the job's room until its process exits, however
// long past the stop's wait: the next job starts only after the exit
#[test]
fn the_room_is_held_from_the_kill_until_the_exit() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.submit_on_owner(here_job("x1", Priority::P3, 64), 100);
            assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
            q.stop_on_owner("x1", "you", 101).unwrap();
            q.submit_on_owner(here_job("x2", Priority::P3, 64), 101);
            let late = 101 + jb::STOP_WAIT_S * 10;
            assert!(
                q.tick(late).starts.is_empty(),
                "x1's process still holds the room"
            );
            assert!(
                matches!(
                    q.job_on_owner("x1").map(|j| j.phase),
                    Some(Phase::Stopping { .. })
                ),
                "a stop here ends at the exit, not at its wait"
            );
            assert_eq!(q.local_slots_on_owner(), (1, 0));
            q.ended_on_owner("x1", Exited::new(Verdict::Cancelled, 5.0), late + 1);
            q.release_on_owner("x1");
            assert_eq!(q.tick(late + 2).starts, vec!["x2".to_string()]);
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure (temp runtime.db; the room's one owner): a restarted hub's room is the store's alone: the job still running
// here holds what its placing granted, and the next job waits for it
#[test]
fn a_restart_rebuilds_the_room_from_the_store_alone() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let granted = {
                let (q, _rx) = test_queue(b, dir.path(), None, false);
                q.submit_on_owner(here_job("x1", Priority::P3, 4096), 100);
                assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
                let granted = here(&q, "x1");
                // the hub's end: the queue and its writer end before the next one opens the file
                assert!(q.end(b).is_some(), "the queue ended");
                granted
            };
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.restart_on_owner(["x1".to_string()].into(), 200);
            let back = here(&q, "x1");
            assert_eq!(
                (back.reserve_mib, back.cores, back.started),
                (granted.reserve_mib, granted.cores, granted.started)
            );
            assert_eq!(q.local_slots_on_owner(), (1, 0));
            q.submit_on_owner(here_job("x2", Priority::P3, 64), 201);
            assert!(q.tick(201).starts.is_empty(), "x1 still holds the room");
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure (the room's one owner): a job adopted after a restart counts once, with its placing's room, never a second
// default one beside it
#[test]
fn an_adopted_job_counts_once_with_its_placings_room() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let granted = {
                let (q, _rx) = test_queue(b, dir.path(), None, false);
                q.submit_on_owner(here_job("x1", Priority::P3, 4096), 100);
                assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
                let granted = here(&q, "x1");
                assert!(q.end(b).is_some(), "the queue ended");
                granted
            };
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.restart_on_owner(["x1".to_string()].into(), 200);
            q.adopt_on_owner("x1", Priority::P3, 200);
            let room = q.core(|st| st.local_running_now());
            assert_eq!(room.len(), 1, "{room:?}");
            assert_eq!(
                (room[0].reserve_mib, room[0].started),
                (granted.reserve_mib, 100)
            );
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure: a slice that can't be read counts the job's whole reservation as used, and the queue says so once
#[test]
fn an_unreadable_slice_counts_its_reserve_and_says_so_once() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.read_local_use(Box::new(|_, _| None));
            q.submit_on_owner(here_job("x1", Priority::P3, 4096), 100);
            q.tick(100);
            q.tick(101);
            q.tick(102);
            let rj = here(&q, "x1");
            assert_eq!(rj.current_mib, rj.reserve_mib);
            assert_eq!(q.core(|st| st.unread_said), 1, "said once, not per tick");
        })
        .unwrap();
    })
    .unwrap();
}

/// Job ID (see [`job`]) that needs the jobs NEEDS.
fn needing(id: &str, own: Priority, needs: &[&str]) -> Submit {
    let mut s = here_job(id, own, 64);
    s.spec.needs = needs.iter().map(|n| JobId((*n).into())).collect();
    s
}

// [D] pure (design §5.6, `forseti::drain_may_start`): a whole-machine timing run waits while P1–P2 work is
// pending; then its machine drains (no new work starts there), it starts once the machine is empty, and the
// machine stays its own until it ends
#[test]
fn whole_machine_drains_and_waits_for_p1_p2() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = Queue::for_test(
                b,
                QueueCfg {
                    hub_id: "h".into(),
                    exec_root: dir.path().to_path_buf(),
                    local: LocalRunner::new(
                        b,
                        crate::runners::local::Admission::Fixed(4),
                        dir.path(),
                    ),
                    store: dir.path().join("jobs.db"),
                    store_must_exist: false,
                    disks: urdr::disk::Disks::default(),
                },
            );
            let ran = |q: &Queue, id: &str, at: u64| {
                q.ended_on_owner(id, Exited::new(Verdict::Pass, 5.0), at);
                q.release_on_owner(id);
            };
            q.submit_on_owner(here_job("w1", Priority::P3, 64), 100);
            assert_eq!(q.tick(100).starts, vec!["w1".to_string()]);
            let mut t = job("t", Priority::P3, 64);
            t.spec.lane = forseti::Lane::Timing { pinned: None };
            t.place.machine = Machine::Local;
            q.submit_on_owner(t, 101);
            q.submit_on_owner(here_job("p2", Priority::P2, 64), 101);
            // P2 work goes first, and other work isn't held while the drain can't start
            let started = q.tick(101).starts;
            assert!(started.contains(&"p2".to_string()), "{started:?}");
            assert_eq!(
                q.row_on_owner("t").unwrap().waiting.as_deref(),
                Some("behind priority 2 work")
            );
            q.submit_on_owner(here_job("w2", Priority::P3, 64), 102);
            assert_eq!(q.tick(102).starts, vec!["w2".to_string()]);
            // the P2 result is in: the drain starts, new work waits, and the run waits for the machine to empty
            ran(&q, "p2", 110);
            q.submit_on_owner(job("w3", Priority::P3, 64), 111);
            assert!(q.tick(111).starts.is_empty());
            // a job that may leave names the runners too: there are none
            assert_eq!(
                q.row_on_owner("w3").unwrap().waiting.as_deref(),
                Some(DRAINING_NO_RUNNERS)
            );
            assert_eq!(
                q.row_on_owner("t").unwrap().waiting.as_deref(),
                Some("local: the machine is draining")
            );
            ran(&q, "w1", 120);
            ran(&q, "w2", 121);
            assert_eq!(q.tick(122).starts, vec!["t".to_string()]);
            assert!(
                q.tick(123).starts.is_empty(),
                "the machine is the run's while it runs"
            );
            ran(&q, "t", 130);
            assert_eq!(q.tick(131).starts, vec!["w3".to_string()]);
        })
        .unwrap();
    })
    .unwrap();
}

/// A queue whose machine admits four jobs at once, and a whole-machine timing run T pinned to MACHINE.
fn drain_queue(b: &saman::Blocking, dir: &std::path::Path) -> TestQueue {
    Queue::for_test(
        b,
        QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.to_path_buf(),
            local: LocalRunner::new(b, crate::runners::local::Admission::Fixed(4), dir),
            store: dir.join("jobs.db"),
            store_must_exist: false,
            disks: urdr::disk::Disks::default(),
        },
    )
    .0
}

fn whole_run(machine: Machine) -> Submit {
    let mut t = job("t", Priority::P3, 64);
    t.spec.lane = forseti::Lane::Timing { pinned: None };
    t.place.machine = machine;
    t
}

// [D] pure (design §5.6, `forseti::drain_abandon`): a drain that hasn't emptied its machine within its bound is
// given up, the run says so and admission there reopens; the drain starts again a bound later
#[test]
fn a_drain_that_cannot_finish_is_abandoned_and_says_so() {
    saman::entry(|b| {
    let dir = tempfile::tempdir().unwrap();
    let q = drain_queue(b, dir.path());
    q.submit_on_owner(here_job("w1", Priority::P3, 64), 100);
    assert_eq!(q.tick(100).starts, vec!["w1".to_string()]);
    q.submit_on_owner(whole_run(Machine::Local), 100);
    q.tick(100);
    assert_eq!(
        q.row_on_owner("t").unwrap().waiting.as_deref(),
        Some("local: the machine is draining")
    );
    let gave_up = 100 + forseti::drain::DRAIN_ABANDON_S;
    q.submit_on_owner(here_job("w2", Priority::P3, 64), gave_up);
    assert_eq!(
        q.tick(gave_up).starts,
        vec!["w2".to_string()],
        "admission reopens"
    );
    assert_eq!(
        q.row_on_owner("t").unwrap().waiting.as_deref(),
        Some(
            "local: its machine didn't empty in 30 min: the drain gave up, and starts again in 30 min"
        )
    );
    let again = gave_up + forseti::drain::DRAIN_ABANDON_S;
    q.submit_on_owner(job("w3", Priority::P3, 64), again);
    assert!(q.tick(again).starts.is_empty());
    assert_eq!(
        q.row_on_owner("w3").unwrap().waiting.as_deref(),
        Some(DRAINING_NO_RUNNERS)
    );
}).unwrap();
}

/// What a job that may leave this machine waits on while it drains and no runner is added.
const DRAINING_NO_RUNNERS: &str =
    "local: the machine is draining; runners: no machine may take it (`drgnx runner add HOST`)";

// [D] pure (design §5.6, `forseti::drain_may_evict_p5`): once a drain has gone its eviction time, running P5
// restartable work on its machine is evicted for it, once each: here for the job layer to stop and start again,
// on a runner requeued; other work runs on
#[test]
fn p5_upkeep_is_evicted_for_the_drain() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let q = drain_queue(b, dir.path());
        q.submit_on_owner(here_job("p5", Priority::P5, 64), 100);
        q.submit_on_owner(here_job("w", Priority::P4, 64), 100);
        assert_eq!(q.tick(100).starts.len(), 2);
        q.submit_on_owner(whole_run(Machine::Local), 100);
        assert!(q.tick(100).evict.is_empty());
        let late = 100 + forseti::drain::DRAIN_EVICT_P5_S;
        assert!(q.tick(late - 1).evict.is_empty(), "not before its time");
        assert_eq!(q.tick(late).evict, vec!["p5".to_string()]);
        assert!(q.tick(late + 1).evict.is_empty(), "once");
    })
    .unwrap();
}

// [D] pure (a link fed by hand): the same on a runner: its P5 attempt is cancelled there and the job requeued,
// saying why; its P4 work runs on
#[test]
fn p5_upkeep_on_a_runner_is_requeued_for_the_drain() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            for (id, p) in [("p5", Priority::P5), ("w", Priority::P4)] {
                let mut s = job(id, p, 64);
                s.place.machine = Machine::Runner("r1".into());
                q.submit_on_owner(s, 100);
            }
            for id in ["w", "p5"] {
                // one pull, one job: the runner pulls again after it admitted the first
                q.tick(100);
                let r = current(&q, id);
                admitted(&q, "r1", &r, 64, 101);
                started(&q, "r1", &r, 102);
            }
            q.submit_on_owner(whole_run(Machine::Runner("r1".into())), 103);
            q.tick(103);
            let late = 103 + forseti::drain::DRAIN_EVICT_P5_S;
            q.tick(late);
            let row = q.row_on_owner("p5").unwrap();
            assert_eq!(row.machine, None, "{row:?}");
            assert!(
                row.waiting
                    .as_deref()
                    .is_some_and(|w| w.contains("evicted for a whole-machine run")),
                "{row:?}"
            );
            assert_eq!(q.row_on_owner("w").unwrap().machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure (design §5.2 item 2): a job waits for its needs as `needs`, holding no slot and no reservation; it is
// placed once they pass
#[test]
fn a_consumer_waits_as_needs_and_holds_nothing() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            // the store takes a need only once it holds it: the need first, then its consumer
            q.submit_on_owner(here_job("img", Priority::P3, 64), 100);
            q.submit_on_owner(needing("use", Priority::P3, &["img"]), 101);
            let t = q.tick(102);
            assert_eq!(t.starts, vec!["img".to_string()]);
            let row = q.row_on_owner("use").unwrap();
            assert_eq!(row.waiting.as_deref(), Some("waits for job img"), "{row:?}");
            assert!(q.core(|st| st.local_running_now().iter().all(|r| r.id.0 != "use")));
            q.ended_on_owner("img", Exited::new(Verdict::Pass, 5.0), 110);
            q.release_on_owner("img");
            assert_eq!(q.tick(111).starts, vec!["use".to_string()]);
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure: a P1 job lifts the job it needs to P1, queued or running, so eviction and order see the P1 behind it
#[test]
fn a_p1_consumer_lifts_its_need_to_p1() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.submit_on_owner(here_job("img", Priority::P4, 64), 100);
            assert_eq!(q.tick(100).starts, vec!["img".to_string()]);
            q.submit_on_owner(needing("use", Priority::P1, &["img"]), 101);
            q.tick(101);
            // what eviction reads: the running job's priority
            assert_eq!(here(&q, "img").priority, Priority::P1);
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure: a need that ends without passing ends its consumer, never run, as infra naming the need
#[test]
fn a_need_that_fails_ends_its_consumer_as_infra() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.submit_on_owner(here_job("img", Priority::P3, 64), 100);
            q.tick(100);
            q.submit_on_owner(needing("use", Priority::P3, &["img"]), 101);
            q.ended_on_owner("img", Exited::new(Verdict::Red, 5.0), 110);
            q.release_on_owner("img");
            let t = q.tick(111);
            assert!(t.starts.is_empty());
            let [Outcome::Done { id, result, .. }] = &t.outcomes[..] else {
                panic!("{:?}", t.outcomes)
            };
            assert_eq!(id, "use");
            assert_eq!(
                verdict_of(result),
                Some(forseti::Verdict::Infra("needed job img failed".into()))
            );
            assert!(q.row_on_owner("use").is_none());
        })
        .unwrap();
    })
    .unwrap();
}

// [D] pure: a job may need only jobs the queue knows, and never one that waits on it
#[test]
fn a_cycle_is_refused_at_submit() {
    saman::entry(|b| {
        saman::entry(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            // the store takes a need only once it holds it: `a` first, then `b` needing it; `a` again needing `b` is a cycle
            q.submit_on_owner(job("a", Priority::P3, 64), 100);
            q.submit_on_owner(needing("b", Priority::P3, &["a"]), 100);
            let err = q
                .check_needs_on_owner(&needing("a", Priority::P3, &["b"]).spec)
                .unwrap_err();
            assert!(err.message().contains("a → b → a"), "{err}");
            let err = q
                .check_needs_on_owner(&needing("c", Priority::P3, &["nope"]).spec)
                .unwrap_err();
            assert!(err.message().contains("nope"), "{err}");
            assert!(
                q.check_needs_on_owner(&needing("d", Priority::P3, &["b"]).spec)
                    .is_ok()
            );
        })
        .unwrap();
    })
    .unwrap();
}

/// The id of the build that makes `p`'s image artifact of key C (64 times the letter) on MACHINE (an image is `any`).
fn image_build_on(c: char, machine: &str) -> String {
    let k = c.to_string().repeat(64);
    artifact_build_id("p", &k, forseti::artifact::Variant::Any, machine)
}

/// Consumer ID of project `p` in the tree `/w/tree`, running in the image artifact of key KEY (64 times the
/// letter), which a tree build (`Containerfile`) makes; and its key.
fn image_consumer(id: &str, key: char) -> (Submit, String) {
    let k = forseti::ArtifactKey(key.to_string().repeat(64));
    let mut b = blank_spec("build");
    b.derived.build = Some(forseti::ArtifactBuild {
        kind: "image".into(),
        key: k.clone(),
        name: "ci".into(),
        steps: vec![],
        keep: None,
        image: Some(forseti::ImageBuild {
            containerfile: "Containerfile".into(),
            context: ".".into(),
            repo: "localhost/ci".into(),
            digest: None,
            index: None,
            allow: vec![],
        }),
    });
    let mut s = job(id, Priority::P3, 64);
    s.spec.project = ProjectId::from("p");
    s.spec.tree = PathBuf::from("/w/tree");
    s.spec.artifacts = vec![forseti::ArtifactUse {
        name: "ci".into(),
        kind: "image".into(),
        use_: "toolchain".into(),
        at: None,
        key: k.clone(),
        route: None,
        build: Some(Box::new(b)),
    }]
    .into();
    (s, k.0)
}

/// Runner RUNNER commits `p`'s image artifact of key K (an image is `any`: one build for every role) at NOW.
fn image_committed(q: &Queue, runner: &str, k: &str, now: u64) {
    let f = super::artifact_copies::committed("p", k, forseti::artifact::Variant::Any, "image");
    frame(q, runner, f, now);
}

// [D] pure (the org hub's step 9, 2026-11-28: a toolchain's image build was admitted here, where nothing built it,
// and every stage waited on it): with this machine alone, podman here and build-net granted to the project here,
// the image is built by this machine's own runner (the build job carries the consumer's tree), then its stage runs there
#[test]
fn this_machine_alone_builds_an_image_artifact_when_granted_then_runs_its_stage() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            q.set_local_feature_on_owner(&ProjectId::from("p"), Feature::BuildNet, true);
            let (s, k) = image_consumer("use", 'a');
            let art = image_build_on('a', LOCAL);
            q.submit_on_owner(s, 100);
            assert!(q.tick(100).starts.is_empty(), "never started in place");
            assert_eq!(
                q.row_on_owner(&art).unwrap().machine.as_deref(),
                Some(LOCAL)
            );
            assert_eq!(
                q.spec_on_owner(&art).map(|s| s.tree),
                Some(PathBuf::from("/w/tree")),
                "the build reads the consumer's tree"
            );
            image_committed(&q, LOCAL, &k, 110);
            finished_on(&q, LOCAL, &art, "Pass", 110);
            q.tick(111);
            assert_eq!(
                q.row_on_owner("use").unwrap().machine.as_deref(),
                Some(LOCAL)
            );
        })
    })
    .unwrap();
}

// [D] pure: with build-net not granted here (r1 has its own grant for the project), an image build never runs here: while
// its runner is away the consumer waits naming every machine (the project's consent here, the runner away); once the
// runner is ready the consumer is held there and its image is built there
#[test]
fn without_local_build_net_an_image_build_waits_then_goes_to_a_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            add(&q, "r1", 600);
            enable(&q, &[(Feature::BuildNet, "p")]);
            let (s, _) = image_consumer("use", 'b');
            q.submit_on_owner(s, 100);
            assert!(
                q.tick(100).starts.is_empty(),
                "built here without build-net"
            );
            let w = q.row_on_owner("use").unwrap().waiting.unwrap_or_default();
            assert!(
                w.contains("build-net")
                    && w.contains("drgnx jobs allow p build-net mine")
                    && w.contains("r1: its runner can't be reached"),
                "{w}"
            );
            hello(&q, "r1", true, 101);
            ready(&q, "r1", 8000, &[], &[], 101);
            q.tick(102);
            let art = image_build_on('b', "r1");
            assert_eq!(q.row_on_owner(&art).unwrap().machine.as_deref(), Some("r1"));
            assert!(q.row_on_owner("use").unwrap().machine.is_none());
        })
    })
    .unwrap();
}

/// Whether the build of `p`'s image of key C entered on MACHINE.
fn image_build_entered(q: &Queue, c: char, machine: &str) -> bool {
    q.row_on_owner(&image_build_on(c, machine)).is_some()
}

/// A queue whose machine here is busy, with runner `r9` added but never heard (a refusal that passes: the consumers
/// wait, never end) and the runners NAMES linked and ready, their probes finding podman.
fn build_net_queue(b: &saman::Blocking, dir: &std::path::Path, names: &[&str]) -> TestQueue {
    let (q, _rx) = test_queue(b, dir, None, true);
    add(&q, "r9", 600);
    for n in names {
        add(&q, n, 600);
        hello(&q, n, true, 100);
        ready(&q, n, 8000, &[], &[], 100);
        q.set_features_on_owner(n, vec!["podman".into()]);
    }
    q
}

// [D] pure (placement spec decision 2, §11 M3): `ratatoskr jobs allow p build-net mine` is the one consent for every `mine`
// runner. Before it no runner builds the project's image from the tree, and the wait names that command for each; after
// it a mine runner builds it. The class's one value is `mine`.
#[test]
fn one_allow_covers_every_mine_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = build_net_queue(b, dir.path(), &["r1", "r2"]);
            let (s, _) = image_consumer("use", 'n');
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                !image_build_entered(&q, 'n', "r1") && !image_build_entered(&q, 'n', "r2"),
                "built without the consent"
            );
            let w = q.row_on_owner("use").unwrap().waiting.unwrap_or_default();
            for m in ["r1", "r2"] {
                assert!(
                    w.split("; ")
                        .any(|r| r.starts_with(m)
                            && r.contains("`drgnx jobs allow p build-net mine`")),
                    "{m}: {w}"
                );
            }
            let p = ProjectId::from("p");
            assert!(
                q.set_allow_on_owner(&p, "build-net", "all", true).is_err(),
                "the value is `mine`"
            );
            q.set_allow_on_owner(&p, "build-net", "mine", true).unwrap();
            q.tick(101);
            assert!(
                image_build_entered(&q, 'n', "r1") || image_build_entered(&q, 'n', "r2"),
                "{:?}",
                q.row_on_owner("use").unwrap().waiting
            );
        })
    })
    .unwrap();
}

// [D] pure (placement spec decision 2): the project's consent covers `mine` runners only: a my-cloud runner builds the
// project's image from the tree only with its own grant for the project (`runner feature r1 build-net on --project p`),
// which the wait names
#[test]
fn a_shared_runner_never_gets_build_net_from_the_allow() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = build_net_queue(b, dir.path(), &["r1"]);
            q.set_runner_on_owner("r1", RunnerTrust::MyCloud, Accept::All);
            q.set_allow_on_owner(&ProjectId::from("p"), "build-net", "mine", true)
                .unwrap();
            let (s, _) = image_consumer("use", 'q');
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                !image_build_entered(&q, 'q', "r1"),
                "the allow reached a my-cloud runner"
            );
            let w = q.row_on_owner("use").unwrap().waiting.unwrap_or_default();
            assert!(
                w.contains("drgnx runner feature r1 build-net on --project p"),
                "{w}"
            );
            enable(&q, &[(Feature::BuildNet, "p")]);
            q.tick(101);
            assert!(image_build_entered(&q, 'q', "r1"), "its own grant");
        })
    })
    .unwrap();
}

// [D] pure (placement spec decision 2): a runner whose own `runner.conf` says `build-net = "off"` (its probe lists
// `build-net-off`) builds no image from the tree, whatever the project allows; the wait says it is that runner's choice
#[test]
fn a_runner_may_opt_out_in_its_conf() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let q = build_net_queue(b, dir.path(), &["r1"]);
            q.set_features_on_owner("r1", vec!["podman".into(), "build-net-off".into()]);
            q.set_allow_on_owner(&ProjectId::from("p"), "build-net", "mine", true)
                .unwrap();
            enable(&q, &[(Feature::BuildNet, "p")]);
            let (s, _) = image_consumer("use", 's');
            q.submit_on_owner(s, 100);
            q.tick(100);
            assert!(
                !image_build_entered(&q, 's', "r1"),
                "built against its own conf"
            );
            let w = q.row_on_owner("use").unwrap().waiting.unwrap_or_default();
            assert!(w.contains("r1") && w.contains("runner.conf"), "{w}");
        })
    })
    .unwrap();
}

// [D] pure: a build's id is fixed per key, variant and machine, so a rebuild after a build that the infrastructure
// failed reuses it: entering it clears the old end, and the rebuild's commit makes the artifact present here (a red
// build is final: `a_red_build_is_not_run_again_for_a_new_consumer`)
#[test]
fn a_rebuild_under_the_same_id_has_no_old_end() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            q.set_local_feature_on_owner(&ProjectId::from("p"), Feature::BuildNet, true);
            let (s, k) = image_consumer("use1", 'd');
            let art = image_build_on('d', LOCAL);
            q.submit_on_owner(s, 100);
            q.tick(100);
            finished_with(&q, LOCAL, &art, json!({"Infra": "network: reset"}), 105);
            q.release_on_owner(&art);
            q.tick(106);
            let (s, _) = image_consumer("use2", 'd');
            q.submit_on_owner(s, 107);
            q.tick(108);
            assert!(
                q.job_on_owner(&art)
                    .is_some_and(|j| j.phase.ended().is_none()),
                "the old end is gone"
            );
            assert_eq!(
                q.row_on_owner(&art).unwrap().machine.as_deref(),
                Some(LOCAL)
            );
            image_committed(&q, LOCAL, &k, 110);
            finished_on(&q, LOCAL, &art, "Pass", 110);
            let at = q.core(move |st| {
                let c = crate::runners::artifact::CopyId {
                    project: "p".into(),
                    key: k,
                    variant: forseti::artifact::Variant::Any,
                    machine: LOCAL.into(),
                };
                astore::copy(&st.store, &c).map(|c| c.name())
            });
            assert_eq!(at, Some("present"));
        })
    })
    .unwrap();
}

use super::end_of;

// [D] pure (the org hub's step 9, again: a fixture copy in no registered project waited 30 minutes, its image build
// refused here and kept off every runner): a job no machine can ever take ends at once, saying both why's: its image
// can't be built here without build-net, and no runner takes a tree in no registered project
#[test]
fn a_job_no_machine_can_take_ends_at_once_saying_why() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let (mut s, _) = image_consumer("use", 'g');
            s.spec.project = ProjectId::default();
            s.place.unregistered = Some("its tree is in no registered project".into());
            q.submit_on_owner(s, 100);
            let t = q.tick(100);
            let end = end_of(&t, "use").unwrap_or_default();
            assert!(
                end.contains("build-net")
                    && end.contains("no registered project")
                    && end.contains("ci"),
                "the stage ends at once, naming its input and why: {end:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (the org hub's step 9, a fourth time: the node fixture's image build waited 40 minutes saying only "local:
// not granted", its one runner benched): a job only the user can place (a grant here, an unbench there, a runner
// added) ends at once, naming every machine with the command that ends its refusal
#[test]
fn a_job_only_a_grant_or_an_unbench_can_place_ends_at_once_saying_how() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            // no runner at all
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            let (s, _) = image_consumer("use", 'k');
            q.submit_on_owner(s, 100);
            let end = end_of(&q.tick(100), "use").unwrap_or_default();
            assert!(
                end.contains("drgnx jobs allow p build-net mine") && end.contains("runner add"),
                "{end:?}"
            );
            // its one runner benched
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &["podman"]);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            // r1 has its own build-net grant: what keeps it from the build is the bench alone
            enable(&q, &[(Feature::BuildNet, "p")]);
            bench(&q, "r1", "infra: setup");
            let (s, _) = image_consumer("use", 'm');
            q.submit_on_owner(s, 101);
            let end = end_of(&q.tick(101), "use").unwrap_or_default();
            assert!(
                end.contains("drgnx jobs allow p build-net mine")
                    && end.contains("r1: its runner is benched (`drgnx runner unbench r1`)"),
                "{end:?}"
            );
        })
    })
    .unwrap();
}

/// The machines job ID's wait names, from the job store's reason (none: it doesn't wait on machines).
fn waits_on(q: &Queue, id: &str) -> Option<BTreeSet<String>> {
    match q.job_on_owner(id)?.phase {
        Phase::Ready {
            why: Why::Machines(each),
            ..
        } => Some(each.into_iter().map(|r| r.machine).collect()),
        _ => None,
    }
}

// [D] pure (review finding 3: a wait could name only this machine, or a runner long gone): a wait is the job
// store's reason, every machine with its refusal; a runner removed leaves it at the next tick
#[test]
fn a_wait_names_every_machine_and_drops_a_removed_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            add(&q, "r2", 600);
            q.submit_on_owner(job("xw", Priority::P3, 64), 100);
            q.tick(100);
            let all: BTreeSet<String> = ["local", "r1", "r2"].map(String::from).into();
            assert_eq!(waits_on(&q, "xw"), Some(all));
            q.remove_runner_on_owner("r2").unwrap();
            q.tick(101);
            let left: BTreeSet<String> = ["local", "r1"].map(String::from).into();
            assert_eq!(waits_on(&q, "xw"), Some(left));
        })
    })
    .unwrap();
}

// [D] pure: the wait limit is `jobs.wait-limit` as the settings say at the wait (`Queue::read_wait_limit`): a job
// pinned to a runner that never comes ends at that limit, naming it, not at the default hour
#[test]
fn a_wait_on_a_runner_that_never_comes_ends_at_the_settings_limit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            q.read_wait_limit(std::sync::Arc::new(|| 5));
            add(&q, "r1", 600);
            let mut s = job("xl", Priority::P3, 64);
            s.place.machine = Machine::Runner("r1".into());
            q.submit_on_owner(s, 100);
            assert_eq!(end_of(&q.tick(100), "xl"), None, "it waits for r1 first");
            assert_eq!(end_of(&q.tick(104), "xl"), None, "within the limit");
            let end = end_of(&q.tick(106), "xl").unwrap_or_default();
            assert!(
                end.contains("r1"),
                "it ends at the limit, naming r1: {end:?}"
            );
        })
    })
    .unwrap();
}

// [D] pure (review finding 5: `jobs stop` on a queue-made build already on a runner answered "no job"): the stop
// of a job offered to a runner answers Stopping, its cancel sent there
#[test]
fn a_stop_of_a_build_offered_to_a_runner_answers_stopping() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            enable(&q, &[(Feature::BuildNet, "p")]);
            let (s, _) = image_consumer("use", 'n');
            let art = image_build_on('n', "r1");
            q.submit_on_owner(s, 101);
            q.tick(101);
            assert_eq!(q.row_on_owner(&art).unwrap().machine.as_deref(), Some("r1"));
            let p = q.stop_on_owner(&art, "you", 102);
            assert!(matches!(p, Ok(Phase::Stopping { .. })), "{p:?}");
        })
    })
    .unwrap();
}

// [D] pure (review finding 11: "no machine can take it" ended a job only when this machine refused it too): a job
// pinned to a benched runner ends at once with the unbench, though this machine has room
#[test]
fn a_job_pinned_to_a_benched_runner_ends_at_once() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            bench(&q, "r1", "infra: setup");
            let mut s = job("xpin", Priority::P3, 64);
            s.place.machine = Machine::Runner("r1".into());
            s.place.by_user = true;
            q.submit_on_owner(s, 101);
            let end = end_of(&q.tick(101), "xpin").unwrap_or_default();
            assert!(end.contains("runner unbench r1"), "{end:?}");
        })
    })
    .unwrap();
}

// [D] pure (step 9 rows v8: `--out` held no stage log, and a stage boxed out said `fail`): a finished check's
// state names each stage's log and how it ended
#[test]
fn a_finished_checks_stages_name_their_log_and_their_end() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, false);
        q.submit_on_owner(here_job("x1", Priority::P3, 64), 100);
        assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
        q.open_check_on_owner(
            super::super::checks::CheckRec {
                check: "c1".into(),
                project: "p".into(),
                tree: "t".into(),
                commit: None,
                worktree: None,
                tag: None,
                role: Default::default(),
                stages: vec![super::super::checks::StageRec {
                    stage: "test".into(),
                    job: "x1".into(),
                    command: None,
                    filter: None,
                    needs: vec![],
                }],
                artifacts: vec![],
                submitter: "user".into(),
                pipeline: vec![],
                refused: None,
            },
            BTreeMap::new(),
        );
        eitri::fs::create_dir_all(b, dir.path().join("x1")).unwrap();
        eitri::fs::write(b, dir.path().join("x1/log"), "boxed out\n").unwrap();
        q.ended_on_owner("x1", Exited::new(Verdict::Timeout, 3.0), 104);
        q.release_on_owner("x1");
        q.take_check_ends();
        let s = q.check_state_on_owner(b, "c1").expect("the check");
        let stage = &s.stages[0];
        assert!(stage.log.is_some(), "{stage:?}");
        assert!(stage.state.contains("timeout"), "{stage:?}");
    })
    .unwrap();
}

/// A job of stage `lint` of project `drgnx` that declares HOSTS; its identity is `hash` (64 hex digits of C), the base's
/// is `base`.
pub(super) fn networked(hosts: &[&str], c: char, base: Option<char>) -> Submit {
    let mut s = job("x1", Priority::P3, 64);
    s.spec.project = ProjectId::from("drgnx");
    s.spec.name = "lint".into();
    s.spec.derived.hosts = hosts.iter().map(|h| h.to_string()).collect();
    s.spec.derived.net_hash = c.to_string().repeat(64);
    s.spec.derived.net_base = base.map(|b| b.to_string().repeat(64));
    s
}

// [D] pure (pack fetch): a job whose hosts are not all on its project's `net` list waits `not allowed`, one line per
// host that is not, each with the command that allows it; another project's list does not help; the last host placed it
#[test]
fn a_host_off_the_list_waits_with_one_line_per_host() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.submit_on_owner(
                networked(&["crates.io:443", "*.crates.io:443"], 'a', Some('a')),
                100,
            );
            assert_eq!(placed(&q, 100), None);
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            for h in ["crates.io:443", "*.crates.io:443"] {
                assert!(
                    why.contains(&format!("drgnx jobs allow drgnx net {h}")),
                    "{why}"
                );
            }
            q.set_allow_on_owner(&ProjectId::from("other"), "net", "crates.io:443", true)
                .unwrap();
            assert_eq!(placed(&q, 101), None, "another project's list");
            q.set_allow_on_owner(&ProjectId::from("drgnx"), "net", "crates.io:443", true)
                .unwrap();
            assert_eq!(placed(&q, 102), None, "one host is still off the list");
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            assert!(
                !why.contains("net crates.io:443") && why.contains("net *.crates.io:443"),
                "{why}"
            );
            q.set_allow_on_owner(&ProjectId::from("drgnx"), "net", "*.crates.io:443", true)
                .unwrap();
            assert_eq!(placed(&q, 103).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: the same wait names exact entries for a check an agent started (the card carries the exact `host:port`, never
// a wider one than the entry asks for)
#[test]
fn an_agents_check_gets_the_card_with_an_exact_entry() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let mut s = networked(&["registry.npmjs.org:443"], 'a', Some('a'));
            s.session = Some("sess".into());
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100), None);
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            assert!(
                why.contains("drgnx jobs allow drgnx net registry.npmjs.org:443"),
                "{why}"
            );
            assert!(!why.contains("*."), "no wider entry is offered: {why}");
        })
    })
    .unwrap();
}

// [D] pure: an author's networked entry that the base lacks or has changed waits for `NAME@HASH` as well as its hosts;
// allowing the name at that hash places it, and a bare name allows nothing
#[test]
fn an_authors_changed_networked_entry_waits_for_name_at_hash() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let p = ProjectId::from("drgnx");
            q.set_allow_on_owner(&p, "net", "crates.io:443", true)
                .unwrap();
            q.submit_on_owner(networked(&["crates.io:443"], 'b', Some('a')), 100);
            assert_eq!(placed(&q, 100), None);
            let value = format!("lint@{}", "b".repeat(64));
            let why = q.row_on_owner("x1").unwrap().waiting.unwrap();
            assert!(
                why.contains(&format!("drgnx jobs allow drgnx net {value}")),
                "{why}"
            );
            assert!(
                q.set_allow_on_owner(&p, "net", "lint", true).is_err(),
                "a bare name"
            );
            assert_eq!(placed(&q, 101), None);
            q.set_allow_on_owner(&p, "net", &value, true).unwrap();
            assert_eq!(placed(&q, 102).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: an entry the base has as it is (a new lock file changes no identity) needs only its hosts
#[test]
fn an_unchanged_entry_with_a_new_lock_does_not_wait() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.set_allow_on_owner(&ProjectId::from("drgnx"), "net", "crates.io:443", true)
                .unwrap();
            q.submit_on_owner(networked(&["crates.io:443"], 'a', Some('a')), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a job with no hosts is never held by the `net` list
#[test]
fn a_job_with_no_hosts_does_not_wait_on_the_net_list() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            q.submit_on_owner(networked(&[], 'a', None), 100);
            assert_eq!(placed(&q, 100).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: a build job gets the hosts of its own entry, never its consumer's
#[test]
fn a_fetch_build_job_gets_its_own_hosts_not_its_consumers() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            enable(&q, &[(Feature::BuildNet, "p")]);
            let (mut s, _) = image_consumer("use", 'i');
            s.place.net_hosts = vec!["consumer.example:443".into()];
            std::sync::Arc::make_mut(&mut s.spec.artifacts)[0]
                .build
                .as_mut()
                .unwrap()
                .derived
                .hosts = vec!["crates.io:443".into()];
            q.submit_on_owner(s, 100);
            // the build is made when placement holds its consumer on r1
            ready(&q, "r1", 8000, &[], &[], 100);
            q.tick(100);
            let art = image_build_on('i', "r1");
            let got = q.core(move |st| {
                let mut got = vec![];
                st.store
                    .edit(&art, |j| got.clone_from(&j.place.net_hosts))
                    .unwrap();
                got
            });
            assert_eq!(got, vec!["crates.io:443".to_string()]);
        })
    })
    .unwrap();
}
