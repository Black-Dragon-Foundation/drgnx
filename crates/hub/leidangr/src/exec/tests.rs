//! Task 11's rows: `exec/*` in this crate (the hub-level ones are `test/conformance/exec/*.jsonl`).

use super::*;
use runstav::methods::exec::{ExecKind, StartParams};

fn hooks() -> Hooks {
    Hooks {
        systemd: false,
        ..Hooks::default()
    }
}

fn spec(starter: Starter, cwd: &Path, script: &str, timebox: Duration) -> ExecSpec {
    ExecSpec {
        worktree: matches!(starter, Starter::Session(_) | Starter::Sealed(_))
            .then(|| cwd.to_path_buf()),
        starter,
        cwd: cwd.to_path_buf(),
        argv: vec!["sh".into(), "-c".into(), script.into()],
        timebox,
        kind: CheckKind::Other,
        container: None,
        user: UserJob::default(),
        // these rows are the in-place path's (the process, its unit, its log, its end): placement keeps the job on this
        // machine's own tree; the runner path's rows are the ones that place a job without it
        place: Placement {
            local_only: true,
            ..Placement::default()
        },
    }
}

/// A sealed job (the hub's run of a command it doesn't trust) names no session: not in its meta, its queue record or
/// its events, so it never reaches an agent; queued, it stays sealed (never the user's job, never a session's).
#[test]
fn a_sealed_job_names_no_session_and_stays_sealed_in_the_queue() {
    let d = tempfile::tempdir().unwrap();
    let sealed = Starter::Sealed("sealed-gate-x".into());
    assert_eq!(sealed.session(), None);
    assert_eq!(Starter::Session("s1".into()).session(), Some("s1".into()));
    let s = spec(sealed.clone(), d.path(), "true", Duration::from_secs(30));
    let pending = Pending::of(&s);
    assert_eq!(pending.session, None);
    let back: Pending = serde_json::from_value(serde_json::to_value(&pending).unwrap()).unwrap();
    let back = back.into_spec();
    assert_eq!(back.starter, sealed);
    assert_eq!(back.worktree.as_deref(), Some(d.path()));
}

/// [D] A test job whose parser counts rows (`ert`, `cargo-test`) must run at least one: its spec expects a row, so a
/// selector that matched nothing reads `suspect`, not `pass`. A job that only exits, or lists plist rows, expects none.
#[test]
fn a_test_job_that_ran_no_rows_does_not_pass() {
    let mut job = spec(
        Starter::User,
        Path::new("/p/proj"),
        "true",
        Duration::from_secs(5),
    );
    assert_eq!(
        job.forseti_spec("x1", "1G", &Default::default())
            .expect
            .min_ran,
        None
    );
    for (parser, min) in [("tap", Some(1)), ("junit", Some(1)), ("exit", None)] {
        job.place.suite = Some(queue::Suite {
            parser: parser.into(),
            dialect: Some("args:--package={name}".into()),
            listed: vec!["a".into()],
            classes: Default::default(),
        });
        let s = job.forseti_spec("x1", "1G", &Default::default());
        assert_eq!(s.expect.min_ran, min, "{parser}");
        assert_eq!(s.derived.dialect.as_deref(), Some("args"));
    }
    job.place.suite = Some(queue::Suite {
        parser: "junit".into(),
        dialect: None,
        listed: vec![],
        classes: Default::default(),
    });
    let s = job.forseti_spec("x1", "1G", &Default::default());
    let none = forseti::cachekey::Counts {
        counts_rows: true,
        ..Default::default()
    };
    assert!(matches!(
        forseti::cachekey::verdict_of(&none, &s.expect),
        forseti::Verdict::Suspect(_)
    ));
}

/// What a runner is told is the job's folder inside its tree ("." for the tree itself): a runner mounts its own
/// checkout, so the hub's absolute path would name a folder that does not exist there.
#[test]
fn a_runner_is_told_the_jobs_folder_inside_its_tree() {
    let user = spec(
        Starter::User,
        Path::new("/p/proj"),
        "true",
        Duration::from_secs(5),
    );
    let f = user.forseti_spec("x1", "1G", &Default::default());
    assert_eq!((f.tree, f.cwd), ("/p/proj".into(), ".".into()));

    let mut deep = spec(
        Starter::User,
        Path::new("/p/proj/crates/x"),
        "true",
        Duration::from_secs(5),
    );
    deep.worktree = Some("/p/proj".into());
    let f = deep.forseti_spec("x2", "1G", &Default::default());
    assert_eq!((f.tree, f.cwd), ("/p/proj".into(), "crates/x".into()));
}

/// The row of job `id` once it has ended. A job's result is written before the runner says `Done`, so: subscribe, look,
/// and while it has not ended wait for the next event (any job's) and look again. An end between the look and the wait
/// is an event the subscription already holds. The deadline only bounds a failure.
async fn ended(r: &Runner, id: &str) -> ExecRow {
    let mut events = r.subscribe();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let row = r.get(id).expect("the job");
            if !matches!(row.status, ExecStatus::Running | ExecStatus::Queued) {
                return row;
            }
            match events.recv().await {
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("the runner's events ended: {e}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("job {id} never ended"))
}

/// Job `id`'s end as the job store keeps it and `jobs why` renders it.
fn end_text(r: &Runner, id: &str) -> String {
    let kept = r
        .queue()
        .unwrap()
        .job(id)
        .expect("the store keeps the ended job");
    crate::runners::job::render::phase(&kept.phase)
}

/// A named pipe at `path`: a shell's `read x < path` waits there until something is written to it.
fn fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: mkfifo(3) on a path we own.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

fn open(root: &Path) -> Runner {
    let r = Runner::default();
    r.open(root.join("exec"), hooks());
    r
}

#[test]
fn a_job_runs_logs_and_summarises() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let s = spec(
            Starter::User,
            d.path(),
            "echo one; echo two; exit 3",
            Duration::from_secs(30),
        );
        let id = r.start(s).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Done);
        let sum = row.summary.unwrap();
        assert_eq!(sum.exit, Some(3));
        assert_eq!(sum.lines, vec!["one".to_string(), "two".to_string()]);
        assert_eq!(r.log_slice(&id, 1, 5), vec!["two".to_string()]);
        assert_eq!(r.list(None, false).len(), 1);
        assert!(r.list(None, true).is_empty());
        assert!(r.list(Some("nobody"), false).is_empty());
    })
}

#[test]
fn exec_timebox_ends_it() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let id = r
            .start(spec(
                Starter::User,
                d.path(),
                "sleep 60",
                Duration::from_millis(400),
            ))
            .await
            .unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::TimedOut);
    })
}

#[test]
fn stop_ends_a_running_job() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let id = r
            .start(spec(
                Starter::User,
                d.path(),
                "sleep 60",
                Duration::from_secs(60),
            ))
            .await
            .unwrap();
        let row = r.stop(&id).await.unwrap();
        assert_eq!(row.status, ExecStatus::Stopped);
        // A second stop changes nothing.
        assert_eq!(r.stop(&id).await.unwrap().status, ExecStatus::Stopped);
        assert!(r.stop("nope").await.is_err());
    })
}

/// On the test clock a stop whose first look finds no end still answers once the end is recorded, with no advance:
/// it waits for the job's end, never on the clock, which stands still inside a serving step. The watcher's end is held
/// (its id marked finishing) until the stop has looked and waits, then the test records it.
#[cfg(feature = "test-hooks")]
#[test]
fn a_stop_on_the_test_clock_answers_an_end_recorded_after_its_first_look() {
    crate::clock::on_virtual(async {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        // no time box: the watcher registers no sleeper, so the first one is the stop's wait
        let mut s = spec(Starter::User, d.path(), "sleep 60", Duration::from_secs(60));
        s.user.no_timebox = true;
        let id = r.start(s).await.unwrap();
        let inner = r.inner.get().unwrap().clone();
        saman::lock(&inner.finishing).insert(id.clone());
        let stop = crate::clock::spawn_untracked(module_path!(), {
            let (inner, id) = (inner.clone(), id.clone());
            async move { inner.stop(&id).await }
        });
        skuld::wait_until_async("the stop looked and waits", 30, || async {
            (crate::clock::sleepers() > 0).then_some(())
        })
        .await;
        saman::lock(&inner.finishing).remove(&id);
        inner.finish(&id).await;
        let row = tokio::time::timeout(Duration::from_secs(10), stop)
            .await
            .expect("the stop answers without an advance")
            .unwrap()
            .unwrap();
        assert_eq!(row.status, ExecStatus::Stopped);
    });
}

/// On the test clock, a stop whose end never comes (the watcher's end held for good) does not wait on the clock, which
/// stands still behind it: a real-time bound ends it, and its answer names the job.
#[cfg(feature = "test-hooks")]
#[test]
fn a_stop_on_the_test_clock_whose_end_never_comes_fails_naming_the_job() {
    crate::clock::on_virtual(async {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let mut s = spec(Starter::User, d.path(), "sleep 60", Duration::from_secs(60));
        s.user.no_timebox = true;
        let id = r.start(s).await.unwrap();
        let inner = r.inner.get().unwrap().clone();
        saman::lock(&inner.finishing).insert(id.clone());
        let answer = tokio::time::timeout(Duration::from_secs(20), inner.clone().stop(&id))
            .await
            .expect("the stop answers once its real-time bound runs out");
        let e = answer.expect_err("no end came, so no row");
        assert!(e.message.contains(&format!("job {id}:")), "{e:?}");
    });
}

#[test]
fn bad_jobs_are_refused() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let mut s = spec(Starter::User, d.path(), "true", Duration::from_secs(5));
        s.argv.clear();
        assert!(r.start(s).await.is_err());
        let missing = d.path().join("missing");
        assert!(
            r.start(spec(
                Starter::User,
                &missing,
                "true",
                Duration::from_secs(5)
            ))
            .await
            .is_err()
        );
        assert!(
            r.list(None, false).is_empty(),
            "a refused job leaves no folder"
        );
    })
}

/// A job whose start time cannot be read is refused: the restart path tells a live job from a reused pid by that time,
/// and a job saved without one is ended as lost by the next hub at once (`exec_survives_a_hub_restart` failed once so).
#[test]
fn a_start_time_that_cannot_be_read_refuses_the_job() {
    assert!(start_time_or_refuse(Ok(42), 7).is_ok_and(|t| t == 42));
    let e = start_time_or_refuse(
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone")),
        7,
    )
    .unwrap_err();
    assert!(matches!(e.rule, Rule::Setup), "{e:?}");
    assert!(
        e.message.contains("start time") && e.message.contains('7'),
        "{e:?}"
    );
}

#[test]
fn exec_survives_a_hub_restart() {
    let d = tempfile::tempdir().unwrap();
    // The job waits for the test to write to this pipe: it is running for exactly as long as the test wants.
    let go = d.path().join("go");
    fifo(&go);
    let first = tokio::runtime::Runtime::new().unwrap();
    let id = first.block_on(async {
        let r = open(d.path());
        r.start(spec(
            Starter::User,
            d.path(),
            &format!("read x < {}; echo survived", go.display()),
            Duration::from_secs(60),
        ))
        .await
        .unwrap()
    });
    // The hub goes away: its monitor tasks end, the job's process does not.
    first.shutdown_background();
    let second = tokio::runtime::Runtime::new().unwrap();
    second.block_on(async {
        let r = open(d.path());
        r.restored().await;
        assert_eq!(r.get(&id).unwrap().status, ExecStatus::Running);
        // the job store still holds it running here, its process adopted
        let i = r.inner.get().unwrap();
        let m = i.meta(&id).unwrap();
        assert_eq!(
            (
                i.queue.job(&id).map(|j| j.phase.word()),
                matches!((m.pid, m.start_time), (Some(p), Some(t)) if unit::same_process(p, t)),
                i.end(&id).is_some()
            ),
            (Some("running"), true, false)
        );
        // opens the pipe once the job's shell is reading it
        crate::fsio::write_pipe(&go, "go\n").unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Done);
        assert_eq!(row.summary.unwrap().lines, vec!["survived".to_string()]);
    });
}

/// A job whose process vanishes (killed from outside, nothing written) is lost: the store's end says so, its exit has no
/// code, and a restart of the hub has nothing to adopt.
#[test]
fn a_job_whose_process_is_gone_is_lost() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let id = r
            .start(spec(
                Starter::User,
                d.path(),
                "sleep 60",
                Duration::from_secs(60),
            ))
            .await
            .unwrap();
        let pid = r.inner.get().unwrap().meta(&id).unwrap().pid.unwrap();
        // SAFETY: kill(2) of the job's own process group, which its unit made.
        assert_eq!(unsafe { libc::kill(-pid, libc::SIGKILL) }, 0);
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Lost);
        assert_eq!(row.summary.unwrap().exit, None);
    });
}

fn start_params(machine: Option<&str>) -> Ask {
    let sp: StartParams = serde_json::from_value(match machine {
        Some(m) => json!({"argv": ["true"], "cwd": "/", "machine": m}),
        None => json!({"argv": ["true"], "cwd": "/"}),
    })
    .unwrap();
    Ask::from(&sp)
}

/// [D] `machine`: none or `auto`, `local`, or a runner the hub knows; any other name is refused before anything starts.
#[test]
fn a_machine_the_hub_does_not_know_is_refused() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let q = &r.inner.get().unwrap().queue;
        assert_eq!(machine(&start_params(None), q).unwrap(), Machine::Auto);
        assert_eq!(
            machine(&start_params(Some("auto")), q).unwrap(),
            Machine::Auto
        );
        assert_eq!(
            machine(&start_params(Some("local")), q).unwrap(),
            Machine::Local
        );
        let e = machine(&start_params(Some("desktop")), q).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams);
        assert!(e.message.contains("no runner desktop"), "{}", e.message);
    })
}

/// [D] pure: a container job granted a network reaches its cell's hosts (the settings' list), here and on a runner;
/// one with no grant, and a command job, none.
#[test]
fn a_container_jobs_grant_is_the_hosts_a_runner_gets() {
    let d = crate::settings::defaults();
    let caps = crate::settings::containers::caps(&d.values);
    let job = |net| ContainerJob {
        image: "fedora".into(),
        caps: caps.clone(),
        net,
    };
    let want =
        crate::sandbox::allowed_hosts(NetCell::ProviderAndPackages, &d.values.agents_net_hosts);
    assert_eq!(want.len(), 6);
    assert_eq!(
        net_hosts_of(Some(&job(Some(NetCell::ProviderAndPackages)))),
        want
    );
    assert!(net_hosts_of(Some(&job(None))).is_empty());
    assert!(net_hosts_of(None).is_empty());
}

/// [D] pure: a runner gets no proxy pins (a pin names an address on this machine's network, and a runner's proxy
/// reaches only public addresses), so a job whose granted hosts include a pinned name stays on this machine, where
/// the pin means what it says; a job reaching only unpinned names may go. Names compare as hosts do (case, a trailing
/// dot); the port is the grant's own.
#[test]
fn a_job_reaching_a_pinned_host_stays_here() {
    let pins = vec![("registry.corp".to_string(), "10.0.0.5".parse().unwrap())];
    let hosts = |h: &[&str]| h.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        pinned_host(&hosts(&["crates.io:443", "Registry.Corp.:5000"]), &pins),
        Some("Registry.Corp.:5000".to_string())
    );
    assert_eq!(
        pinned_host(&hosts(&["crates.io:443", "corp:443"]), &pins),
        None
    );
    assert_eq!(pinned_host(&[], &pins), None);
    assert_eq!(pinned_host(&hosts(&["registry.corp:443"]), &[]), None);
}

/// [D] pure: `rows` reaches the queue as the job's suite; a run here takes every row in place of `{rows}`, and a
/// request without rows runs as it is.
#[test]
fn rows_reach_the_queue_and_a_run_here_runs_them_all() {
    let p = params(
        json!({"argv": ["run", "{rows}"], "rows": {"parser": "junit", "dialect": "args:{name}", "listed": ["t1", "t2"]}}),
    );
    let suite = p.rows.clone().expect("a suite");
    assert_eq!(
        suite,
        queue::Suite {
            parser: "junit".into(),
            dialect: Some("args:{name}".into()),
            listed: vec!["t1".into(), "t2".into()],
            classes: Default::default(),
        }
    );
    let argv = vec!["run".to_string(), queue::ROWS.to_string()];
    assert_eq!(local_argv(&argv, Some(&suite)), vec!["run", "t1", "t2"]);
    // no dialect names no syntax: the argv stays as it was sent
    let bare = queue::Suite {
        dialect: None,
        ..suite.clone()
    };
    assert_eq!(local_argv(&argv, Some(&bare)), argv);
    assert_eq!(local_argv(&argv, None), argv);
    assert_eq!(params(json!({})).rows, None);
}

/// The request `extra` adds to a bare one, as the wire decodes it and the hub then holds it.
fn params(extra: serde_json::Value) -> Ask {
    let mut v = json!({"argv": ["true"], "cwd": "/"});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let sp: StartParams = serde_json::from_value(v).unwrap();
    Ask::from(&sp)
}

#[test]
fn agent_cannot_set_memory_max() {
    for extra in [
        json!({"memory_max": "1G"}),
        json!({"nice": 5}),
        json!({"name": "mine"}),
        json!({"env": [{"name": "A", "value": "1"}]}),
        json!({"no_timebox": true}),
    ] {
        let p = params(extra);
        let e = user_job(&Some("s1".into()), CheckKind::Other, &p).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidParams);
        assert!(e.message.contains("only the user"), "{}", e.message);
        // the user may, but macOS has nothing to cap a job's memory with: refused there, saying so
        let user = user_job(&None, CheckKind::Other, &p);
        if cfg!(target_os = "macos") && p.memory_max.is_some() {
            let e = user.unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidParams);
            assert!(
                e.message.contains("macOS has no memory cap"),
                "{}",
                e.message
            );
        } else {
            assert!(user.is_ok());
        }
    }
    // an agent that sends none of them is untouched
    let none = user_job(&Some("s1".into()), CheckKind::Other, &params(json!({}))).unwrap();
    assert!(none.name.is_none() && none.env.is_empty() && none.nice.is_none());
}

#[test]
fn an_agent_cannot_ask_for_no_time_box_and_names_the_field() {
    let p = params(json!({"no_timebox": true}));
    let e = user_job(&Some("s1".into()), CheckKind::Other, &p).unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    assert!(e.message.starts_with("no_timebox:"), "{}", e.message);
    // the user may; `false` is what an absent field means, for anyone
    assert!(user_job(&None, CheckKind::Other, &p).unwrap().no_timebox);
    let off = params(json!({"no_timebox": false}));
    assert!(
        !user_job(&Some("s1".into()), CheckKind::Other, &off)
            .unwrap()
            .no_timebox
    );
}

#[test]
fn no_time_box_and_a_time_box_together_are_refused() {
    let m = runstav::registry::find("exec/start").expect("exec/start");
    let both = json!({"argv": ["true"], "cwd": "/", "no_timebox": true, "timebox_s": 60});
    let e = (m.decode)(&both).err().expect("refused");
    assert_eq!(e.code, ErrorCode::InvalidParams);
    assert_eq!(e.path.as_deref(), Some("no_timebox"));
    let alone = json!({"argv": ["true"], "cwd": "/", "no_timebox": true});
    assert!((m.decode)(&alone).is_ok());
}

#[test]
fn a_missing_time_box_is_an_hour() {
    assert_eq!(
        requested_timebox(&params(json!({}))),
        Duration::from_secs(3600)
    );
    assert_eq!(
        requested_timebox(&params(json!({"timebox_s": 90}))),
        Duration::from_secs(90)
    );
}

#[test]
fn a_job_without_a_time_box_has_no_deadline() {
    let mut s = spec(
        Starter::User,
        Path::new("/"),
        "true",
        Duration::from_secs(5),
    );
    assert_eq!(s.time_box(), Some(Duration::from_secs(5)));
    s.user.no_timebox = true;
    assert_eq!(s.time_box(), None);
    let mut meta = Meta {
        id: "x".into(),
        session: None,
        kind: "other".into(),
        argv: vec![],
        cwd: "/".into(),
        started: now(),
        timebox_s: None,
        deadline: None,
        unit: None,
        pid: None,
        start_time: None,
        entity: None,
        image: None,
        name: None,
        relay: None,
        keyed: false,
    };
    // the timer path has nothing to wait for
    assert_eq!(meta.time_left(), None);
    meta.deadline = Some(now() - 10.0);
    assert_eq!(meta.time_left(), Some(Duration::ZERO));
}

#[test]
fn a_user_job_without_a_time_box_is_recorded_without_one_and_stop_ends_it() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let gate = d.path().join("gate");
        fifo(&gate);
        // a one millisecond box that must not apply: with the timer armed the job would end `TimedOut` at once
        let mut s = spec(
            Starter::User,
            d.path(),
            &format!("read x < {}", gate.display()),
            Duration::from_millis(1),
        );
        s.user.no_timebox = true;
        let id = r.start(s).await.unwrap();
        let row = r.get(&id).unwrap();
        assert_eq!(row.timebox_s, None);
        assert_eq!(r.inner.get().unwrap().meta(&id).unwrap().deadline, None);
        // a server is the job store's: it runs here, waiting on the user
        assert_eq!(
            (row.status, row.machine.as_deref(), row.waiting.as_deref()),
            (
                ExecStatus::Running,
                Some("local"),
                Some("the user stops it")
            )
        );
        assert!(!r.is_queued(&id));
        assert_eq!(r.stop(&id).await.unwrap().status, ExecStatus::Stopped);
        assert_eq!(ended(&r, &id).await.status, ExecStatus::Stopped);
    })
}

#[test]
fn env_names_refused() {
    use runstav::methods::hub::refused_env_name;
    for bad in [
        "OPENAI_API_KEY",
        "gh_token",
        "DB_PASSWORD",
        "MY_SECRET",
        "AWS_CREDENTIALS",
    ] {
        assert!(refused_env_name(bad), "{bad}");
    }
    for ok in ["PATH", "PLAYWRIGHT_MCP_CDP_ENDPOINT", "LANG", "HF_HOME"] {
        assert!(!refused_env_name(ok), "{ok}");
    }
    // the same check runs when a request is decoded and checked
    let m = runstav::registry::find("exec/start").expect("exec/start");
    let bad = json!({"argv": ["true"], "cwd": "/", "env": [{"name": "GH_TOKEN", "value": "x"}]});
    assert!((m.decode)(&bad).is_err());
    let good = json!({"argv": ["true"], "cwd": "/", "env": [{"name": "PATH", "value": "/bin"}]});
    assert!((m.decode)(&good).is_ok());
}

#[test]
fn unit_has_memory_max_and_nice() {
    let inner = draugr::Spec {
        program: "echo".into(),
        args: vec!["a".into()],
        env: vec![],
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let s = unit::wrap(
        inner,
        Path::new("/d"),
        Some(("drgnx-exec-x", "512M", "drgnx-job-x.slice")),
        Some(7),
        &crate::shell_env::ShellEnv::default(),
    );
    let args: Vec<String> = s
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"MemoryMax=512M".to_string()), "{args:?}");
    let at = args.iter().position(|a| a == "nice").expect("nice");
    assert_eq!(args[at..], ["nice", "-n", "7", "echo", "a"]);
}

#[test]
fn a_user_job_gets_its_name_env_and_nice() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let mut s = spec(
            Starter::User,
            d.path(),
            // the shell's niceness, from `ps`: a bare `nice` prints it only with GNU's (BSD's needs a utility)
            "echo \"$JOB_VAR\"; echo $(ps -o nice= -p $$)",
            Duration::from_secs(30),
        );
        s.user = UserJob {
            name: Some("grammars".into()),
            env: vec![("JOB_VAR".into(), "from-the-request".into())],
            memory_max: None,
            mem_mib: None,
            nice: Some(7),
            no_timebox: false,
            stall_s: None,
            silent_s: None,
        };
        let id = r.start(s).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.name.as_deref(), Some("grammars"));
        // `nice -n` adds to the hub's own niceness
        // SAFETY: getpriority(2) reads this process's niceness.
        let base = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        assert_eq!(
            row.summary.unwrap().lines,
            vec![
                "from-the-request".to_string(),
                (base + 7).min(19).to_string()
            ]
        );
        assert_eq!(r.list(None, false)[0].name.as_deref(), Some("grammars"));
    })
}

/// A user's job starts from the hub's whole environment with the login shell's overlay (a variable outside the agents'
/// list reaches it), less a provider's key variable; an agent's job keeps the short list.
#[test]
fn a_user_job_gets_the_shells_environment_and_an_agents_the_list() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let shell = crate::shell_env::ShellEnv::default();
        shell.set(
            vec![
                ("OLLAMA_MODELS".into(), "/models/here".into()),
                ("ACME_ACCESS".into(), "leak".into()),
            ],
            &[],
        );
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            Hooks {
                shell_env: shell,
                key_envs: Arc::new(|| vec!["ACME_ACCESS".to_string()]),
                plain_sessions: true,
                ..hooks()
            },
        );
        let script = "echo \"models=${OLLAMA_MODELS-unset} access=${ACME_ACCESS-unset}\"";
        let user = r
            .start(spec(
                Starter::User,
                d.path(),
                script,
                Duration::from_secs(30),
            ))
            .await
            .unwrap();
        let agent = r.start(agents(d.path(), script)).await.unwrap();
        let lines = |row: ExecRow| row.summary.unwrap().lines;
        assert_eq!(
            lines(ended(&r, &user).await),
            ["models=/models/here access=unset"]
        );
        assert_eq!(
            lines(ended(&r, &agent).await),
            ["models=unset access=unset"]
        );
    })
}

/// The user's base environment drops what looks like a key, a provider's key variable and a name that is not text.
#[test]
fn a_user_jobs_base_environment_has_no_keys() {
    use std::os::unix::ffi::OsStringExt;
    let source: Vec<(OsString, OsString)> = [
        ("OLLAMA_MODELS", "m"),
        ("HTTPS_PROXY", "p"),
        ("GH_TOKEN", "t"),
        ("ANTHROPIC_API_KEY", "k"),
        ("ACME_ACCESS", "a"),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v.into()))
    .chain([(OsString::from_vec(vec![0xff, b'X']), "x".into())])
    .collect();
    let names: Vec<OsString> = user_env(source, &["ACME_ACCESS".to_string()])
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(names, ["OLLAMA_MODELS", "HTTPS_PROXY"]);
}

/// The row `exec/runs-in-the-starters-sandbox`: needs the real sandbox's bwrap tier, which the build container lacks
/// (run it on a host with bwrap or in GitHub CI: `cargo test -p ratatoskr exec::tests -- --ignored`).
#[test]
#[ignore = "needs bwrap (the real sandbox): a host with bwrap or the GitHub CI lane"]
fn exec_runs_in_the_starters_sandbox() {
    saman::block_on_current(async move {
        // The sandbox's helper is the process's own binary, here the test harness: the hub binary the same build made
        // (`<target>/<profile>/ratatoskr`, skuld::profile_dir) takes its place.
        let hub = skuld::workspace_bin("ratatoskr", None, None);
        assert!(
            hub.is_file(),
            "{} is not built (cargo test builds it with the package's tests)",
            hub.display()
        );
        crate::idle::pin_exe_for_test(std::fs::canonicalize(&hub).unwrap());
        let d = tempfile::tempdir_in("/tmp").unwrap();
        let wt = d.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        // the hub's dirs (state, runtime, tmp) are the tempdir's, never $HOME's; the session dir is made the way a
        // session start makes it. The `--ignored` lane runs one test at a time (`--test-threads 1`), so nothing reads
        // the environment meanwhile; the tests after this one in the same process read it again, so the guard puts the
        // three variables back when the test ends, a panic included (a TMPDIR left naming the removed tempdir made every
        // later `tempfile::tempdir()` of the lane fail)
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (k, v) in &self.0 {
                    unsafe {
                        match v {
                            Some(v) => std::env::set_var(k, v),
                            None => std::env::remove_var(k),
                        }
                    }
                }
            }
        }
        let _restore = Restore(
            [stig::Xdg::State.var(), "TMPDIR", stig::SYSTEM_RUNTIME_VAR]
                .into_iter()
                .map(|k| (k, std::env::var_os(k)))
                .collect(),
        );
        unsafe {
            std::env::set_var(stig::Xdg::State.var(), d.path().join("state"));
            std::env::set_var("TMPDIR", d.path());
            std::env::remove_var(stig::SYSTEM_RUNTIME_VAR);
        }
        let env = runstav::paths::Env::process();
        runstav::paths::make_session_dir(&env, &runstav::paths::socket_path(&env), "s1").unwrap();
        let r = open(d.path());
        let id = r
        .start(spec(
            Starter::Session("s1".into()),
            &wt,
            "touch ./inside && echo wrote-inside; touch /var/outside 2>/dev/null || echo denied-outside",
            Duration::from_secs(60),
        ))
        .await
        .unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Done);
        let lines = row.summary.unwrap().lines;
        assert!(lines.contains(&"wrote-inside".to_string()), "{lines:?}");
        assert!(lines.contains(&"denied-outside".to_string()), "{lines:?}");
        assert!(wt.join("inside").exists());
    })
}

const REF: &str = "registry.example/tools@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn container_spec(cwd: &Path) -> ExecSpec {
    ExecSpec {
        starter: Starter::User,
        cwd: cwd.to_path_buf(),
        worktree: None,
        argv: vec!["make".into(), "test".into()],
        timebox: Duration::from_secs(30),
        kind: CheckKind::Container,
        container: Some(ContainerJob {
            image: "tools".into(),
            caps: container::Caps {
                images: vec![crate::settings::ContainerImage {
                    name: "tools".into(),
                    image: REF.into(),
                }],
                memory: "1G".into(),
                cpus: 1,
                pids: container::PIDS,
                proxy: None,
                net_hosts: vec![],
                pins: vec![],
            },
            net: None,
        }),
        user: UserJob::default(),
        place: Placement::default(),
    }
}

/// [D] (w5f gate step 2: placement is the one owner of where a container job runs) a machine whose own runner's probe
/// finds no podman: a container job it can place nowhere else ends there, never launched, its end naming
/// `drgnx doctor` (`runners::queue`'s rows hold the rule itself)
#[test]
fn a_container_job_on_a_hub_without_podman_ends_at_placement_with_a_doctor_hint() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            Hooks {
                platform: Some(fake_platform(&[])),
                ..hooks()
            },
        );
        let spec = container_spec(d.path());
        assert!(
            spec.forseti_spec("x1", "1G", &Default::default())
                .derived
                .container
        );
        let id = r.start(spec).await.unwrap();
        // its end is recorded off the start (the queue's outcome, then `finish`): waited for by its event
        let row = ended(&r, &id).await;
        assert_eq!(row.machine, None, "never launched: {row:?}");
        // the end, as the job store keeps it and `jobs why` renders it
        let kept = r
            .queue()
            .unwrap()
            .job(&id)
            .expect("the store keeps the ended job");
        let end = crate::runners::job::render::phase(&kept.phase);
        assert!(end.contains("drgnx doctor"), "{end}");
    })
}

/// A fake podman's answer to `podman info`: cgroup v2, the systemd manager, the caps' controllers.
const INFO_ENFORCES: &str = "if [ \"$1\" = info ]; then echo '{\"host\":{\"cgroupVersion\":\"v2\",\
\"cgroupManager\":\"systemd\",\"cgroupControllers\":[\"cpu\",\"memory\",\"pids\"]}}'; exit 0; fi\n";

/// A podman that cannot enforce the caps (rootless, no systemd user session: cgroupfs) refuses the job, and nothing
/// is pulled or run.
#[test]
fn a_container_job_whose_caps_podman_cannot_enforce_is_refused() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let fake = d.path().join("podman");
        let ran = d.path().join("ran");
        hlaup::write(
        &fake,
        format!(
            "#!/bin/sh\nif [ \"$1\" = info ]; then echo '{{\"host\":{{\"cgroupVersion\":\"v2\",\
             \"cgroupManager\":\"cgroupfs\",\"cgroupControllers\":[\"cpu\",\"memory\",\"pids\"]}}}}'; exit 0; fi\n\
             echo \"$1\" >> {}\n",
            ran.display()
        ),
    )
    .unwrap();
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            Hooks {
                podman: Some(fake),
                ..hooks()
            },
        );
        // `start` decides nothing about the machine: the job is accepted and ends at its launch, naming the cause
        let id = r.start(container_spec(d.path())).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Infra, "{row:?}");
        let end = end_text(&r, &id);
        assert!(end.contains("cgroupfs"), "{end}");
        assert!(!ran.exists(), "podman was asked to pull or run");
    })
}

/// [D] (placement is the only eligibility decision) the same refusal with this machine's probe in BEFORE the start, so
/// the job is admitted at once and its launch is the start's own: `start` still answers Ok, and the job ends infra
/// naming the cause, as when the probe came after (`a_container_job_whose_caps_podman_cannot_enforce_is_refused`).
#[test]
fn a_launch_refused_in_the_start_itself_ends_the_job_the_same() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let fake = d.path().join("podman");
        let ran = d.path().join("ran");
        hlaup::write(
            &fake,
            format!(
                "#!/bin/sh\nif [ \"$1\" = info ]; then echo '{{\"host\":{{\"cgroupVersion\":\"v2\",\
                 \"cgroupManager\":\"cgroupfs\",\"cgroupControllers\":[\"cpu\",\"memory\",\"pids\"]}}}}'; exit 0; fi\n\
                 echo \"$1\" >> {}\n",
                ran.display()
            ),
        )
        .unwrap();
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            Hooks {
                podman: Some(fake),
                ..hooks()
            },
        );
        // the order is forced: the machine's probe is in before the start
        r.queue().unwrap().probed(queue::LOCAL).await;
        let id = r.start(container_spec(d.path())).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Infra, "{row:?}");
        let end = end_text(&r, &id);
        assert!(end.contains("cgroupfs"), "{end}");
        assert!(!ran.exists(), "podman was asked to pull or run");
    })
}

#[test]
fn a_container_job_runs_the_fixed_podman_line() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        // a stand-in for podman: it enforces limits, the image is "present", and `run` prints the line it was given
        let fake = d.path().join("podman");
        hlaup::write(&fake,
        format!("#!/bin/sh\n{INFO_ENFORCES}if [ \"$1\" = image ]; then exit 0; fi\nprintf '%s\\n' \"$@\"\n"),
    ).unwrap();
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            Hooks {
                podman: Some(fake),
                ..hooks()
            },
        );
        let id = r.start(container_spec(d.path())).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Done);
        assert_eq!(row.kind, ExecKind::Container);
        assert_eq!(row.image.as_deref(), Some("tools"));
        let log = r.log_slice(&id, 0, 100);
        assert_eq!(log.first().map(String::as_str), Some("run"));
        assert!(log.contains(&"--network=none".to_string()));
        assert_eq!(&log[log.len() - 3..], [REF, "make", "test"]);
    })
}

/// [D] (the org hub's step 9, 2026-11-28; runners rebuild, item 3: local is a runner): a stage whose toolchain is an
/// image artifact, with this machine alone: the image's job and then the stage are placed on this machine's own runner
/// (the shared builder `serve` uses makes the image, the stage runs in it there), never launched in place by the hub
#[test]
fn a_toolchain_stage_and_its_image_job_run_through_this_machines_own_runner() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("w");
        repo_with_a_commit(&w);
        let r = Runner::default();
        r.open(d.path().join("exec"), hooks());
        let digest = format!("sha256:{}", "c".repeat(64));
        let key = forseti::ArtifactKey("d".repeat(64));
        let build = forseti::ArtifactBuild {
            kind: "image".into(),
            key: key.clone(),
            name: "ci".into(),
            steps: vec![],
            keep: None,
            image: Some(forseti::ImageBuild {
                containerfile: "Containerfile".into(),
                context: ".".into(),
                repo: "registry.example/ci".into(),
                digest: Some(digest.clone()),
                index: None,
                allow: vec![digest.clone()],
            }),
        };
        let mut bspec = queue::blank_spec("build");
        bspec.derived.build = Some(build.clone());
        let role = bspec.role;
        let mut spec = container_spec(&w);
        spec.worktree = Some(w.clone());
        spec.container.as_mut().unwrap().image = "ci".into();
        spec.place.pack = Some(crate::runners::check::PackJob {
            artifacts: vec![forseti::ArtifactUse {
                name: "ci".into(),
                kind: "image".into(),
                use_: "toolchain".into(),
                key: key.clone(),
                route: None,
                build: Some(Box::new(bspec)),
            }],
            ..Default::default()
        });
        let id = r.start(spec).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Done, "{row:?}");
        // the image's job and the stage both ran through the runner `local`, as any runner's do
        let q = r.queue().unwrap();
        let art = crate::runners::artifacts::job_id(&key, role).0;
        let ran_on = |job: &str| {
            q.job(job)
                .and_then(|j| j.phase.site())
                .map(|s| s.name().to_string())
        };
        assert_eq!(ran_on(&id).as_deref(), Some(queue::LOCAL), "the stage");
        assert_eq!(ran_on(&art).as_deref(), Some(queue::LOCAL), "its image");
        assert!(
            q.job(&id).is_some_and(|j| matches!(
                j.phase.site(),
                Some(crate::runners::job::Site::Runner(_))
            )),
            "never launched in place"
        );
    })
}

/// [D] (the org hub's step 9, a fourth time: the node fixture's image build sat queued, and `jobs stop` said "no
/// job"): a build the queue made itself, still queued (its one runner away), is stopped by its id: it leaves the queue,
/// and the stage that waits on it ends without running
#[test]
fn a_queued_artifact_build_is_stopped_by_its_id() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let q = r.queue().unwrap();
        // one runner, never heard from: the build (from the tree, build-net not granted for this machine's own
        // runner, `place::local_refusal`) is offered to it alone and waits for it
        let c = || {
            crate::runners::transport::Channel::new(
                Box::new(tokio::io::sink()),
                Box::new(tokio::io::empty()),
            )
        };
        q.add_runner(
            queue::RemoteRunner {
                os: Default::default(),
                arch: "x86_64".into(),
                name: "r1".into(),
                trust: forseti::RunnerTrust::Mine,
                accept: forseti::Accept::All,
                grace_s: 600,
                image: None,
            },
            crate::runners::link::Session::start(
                "r1",
                crate::runners::transport::Channels {
                    control: c(),
                    bulk_in: c(),
                    bulk_out: c(),
                },
                q.route(),
                q.link_events(),
            ),
        );
        let key = forseti::ArtifactKey("e".repeat(64));
        let build = forseti::ArtifactBuild {
            kind: "image".into(),
            key: key.clone(),
            name: "ci".into(),
            steps: vec![],
            keep: None,
            image: Some(forseti::ImageBuild {
                containerfile: "Containerfile".into(),
                context: ".".into(),
                repo: "registry.example/ci".into(),
                digest: None,
                index: None,
                allow: vec![],
            }),
        };
        let mut bspec = queue::blank_spec("build");
        bspec.derived.build = Some(build);
        // the stage, of a registered project, as a check submits it
        let mut stage = queue::blank_spec("xuse");
        stage.project = forseti::ProjectId::from("p");
        stage.artifacts = vec![forseti::ArtifactUse {
            name: "ci".into(),
            kind: "image".into(),
            use_: "toolchain".into(),
            key: key.clone(),
            route: None,
            build: Some(Box::new(bspec)),
        }];
        let art = crate::runners::artifacts::job_id(&key, stage.role).0;
        q.submit(
            queue::Submit {
                id: "xuse".into(),
                session: None,
                own: forseti::Priority::P3,
                spec: stage,
                place: Placement::default(),
                pending: serde_json::Value::Null,
                inputs: None,
            },
            now() as u64,
        );
        q.tick(now() as u64);
        assert!(
            q.row(&art).is_some_and(|w| w.waiting.is_some()),
            "the build waits for the runner"
        );
        let row = r.stop(&art).await.unwrap();
        assert_eq!(row.status, ExecStatus::Stopped);
        assert!(q.row(&art).is_none(), "the build left the queue");
    })
}

/// A runner whose sessions' jobs run unsandboxed (as the conformance lane's do).
fn plain(root: &Path, slots: u32) -> Runner {
    let r = Runner::default();
    r.open(
        root.join("exec"),
        Hooks {
            admission: crate::runners::local::Admission::Fixed(slots),
            plain_sessions: true,
            ..hooks()
        },
    );
    r
}

fn one_slot(root: &Path) -> Runner {
    plain(root, 1)
}

/// An agent's job, in the folder D.
fn agents(d: &Path, script: &str) -> ExecSpec {
    spec(
        Starter::Session("S1".into()),
        d,
        script,
        Duration::from_secs(30),
    )
}

/// The machine's slots are the agents': four of the editor's servers (no time box) run, and an agent's job still starts
/// at once, as does a fifth job of the user's.
#[test]
fn the_users_servers_leave_the_agents_slots_free() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = plain(d.path(), 4);
        let mut servers = Vec::new();
        for _ in 0..4 {
            let mut s = spec(
                Starter::User,
                d.path(),
                "exec sleep 600",
                Duration::from_secs(30),
            );
            s.user.no_timebox = true;
            let id = r.start(s).await.unwrap();
            assert!(!r.is_queued(&id));
            servers.push(id);
        }
        let agent = r.start(agents(d.path(), "echo agent")).await.unwrap();
        assert!(
            !r.is_queued(&agent),
            "the agent's job waits behind the user's servers"
        );
        let fifth = r
            .start(spec(
                Starter::User,
                d.path(),
                "echo fifth",
                Duration::from_secs(30),
            ))
            .await
            .unwrap();
        assert!(!r.is_queued(&fifth));
        assert_eq!(ended(&r, &agent).await.status, ExecStatus::Done);
        assert_eq!(ended(&r, &fifth).await.status, ExecStatus::Done);
        for id in servers {
            assert_eq!(r.stop(&id).await.unwrap().status, ExecStatus::Stopped);
        }
    })
}

/// B1: a session's job runs in its worktree or inside it; any other folder is refused before anything starts.
#[test]
fn a_session_job_outside_its_worktree_is_refused() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let (wt, inside, outside) = (
            d.path().join("wt"),
            d.path().join("wt/sub"),
            d.path().join("other"),
        );
        for p in [&inside, &outside] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::os::unix::fs::symlink(&outside, wt.join("escape")).unwrap();
        let session = || Starter::Session("S1".into());
        let mut s = spec(session(), &outside, "true", Duration::from_secs(30));
        s.worktree = Some(wt.clone());
        let e = r.start(s).await.unwrap_err();
        assert!(e.message.contains("outside your worktree"), "{}", e.message);
        // a link out of the worktree is resolved first
        let mut s = spec(
            session(),
            &wt.join("escape"),
            "true",
            Duration::from_secs(30),
        );
        s.worktree = Some(wt.clone());
        assert!(
            r.start(s)
                .await
                .unwrap_err()
                .message
                .contains("outside your worktree")
        );
        // a `..` out of it too
        let mut s = spec(
            session(),
            &inside.join("../../other"),
            "true",
            Duration::from_secs(30),
        );
        s.worktree = Some(wt.clone());
        assert!(
            r.start(s)
                .await
                .unwrap_err()
                .message
                .contains("outside your worktree")
        );
        // no worktree, no job
        let mut s = spec(session(), &inside, "true", Duration::from_secs(30));
        s.worktree = None;
        assert!(
            r.start(s)
                .await
                .unwrap_err()
                .message
                .contains("needs its worktree")
        );
        assert!(
            r.list(None, false).is_empty(),
            "a refused job leaves nothing"
        );
    })
}

/// B1: a container job mounts the session's worktree, never the folder the request names, and works in the subfolder.
#[test]
fn a_container_job_in_a_subfolder_mounts_the_worktree() {
    let mut req = container::ContainerReq {
        features: vec![],
        image: "tools".into(),
        argv: vec!["ls".into()],
        worktree: "/work/tree".into(),
        subdir: "crates/x".into(),
        job: "x1a".into(),
        net: false,
        keys: None,
        runner: None,
    };
    let caps = container::Caps {
        images: vec![crate::settings::ContainerImage {
            name: "tools".into(),
            image: REF.into(),
        }],
        memory: "1G".into(),
        cpus: 1,
        pids: container::PIDS,
        proxy: None,
        net_hosts: vec![],
        pins: vec![],
    };
    let a: Vec<String> = container::argv(&req, &caps, "0a1b2c3d", None)
        .unwrap()
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(
        a.iter()
            .any(|s| s.starts_with("/work/tree:") && !s.contains("crates"))
    );
    let w = a.iter().position(|s| s == "-w").unwrap();
    assert!(a[w + 1].ends_with("/crates/x"), "{}", a[w + 1]);
    req.subdir = "".into();
    assert!(container::argv(&req, &caps, "0a1b2c3d", None).is_ok());
}

/// S6: an agent's job that finds the machine full is recorded as queued and answered at once; it starts when the slot
/// frees.
#[test]
fn a_job_on_a_full_machine_is_queued_and_starts_when_a_slot_frees() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = one_slot(d.path());
        let gate = d.path().join("gate");
        let first = r
            .start(agents(
                d.path(),
                &format!("while [ ! -e {} ]; do sleep 0.05; done", gate.display()),
            ))
            .await
            .unwrap();
        // the first job holds the only slot until the gate is written, below: a start that waited for the slot would wait
        // for ever (the deadline only bounds that failure)
        let second = tokio::time::timeout(
            Duration::from_secs(30),
            r.start(agents(d.path(), "echo second")),
        )
        .await
        .expect("the start blocked")
        .unwrap();
        assert!(r.is_queued(&second) && !r.is_queued(&first));
        assert_eq!(r.get(&second).unwrap().status, ExecStatus::Queued);
        assert_eq!(r.get(&first).unwrap().status, ExecStatus::Running);
        assert_eq!(r.list(None, true).len(), 2, "queued counts as live");
        assert_eq!(r.live().ids("S1").len(), 2);
        crate::fsio::write(&gate, "").unwrap();
        assert_eq!(ended(&r, &first).await.status, ExecStatus::Done);
        let row = ended(&r, &second).await;
        assert_eq!(row.status, ExecStatus::Done);
        assert_eq!(row.summary.unwrap().lines, vec!["second".to_string()]);
        assert!(!r.is_queued(&second));
    })
}

/// The session's jobs as the timeline names them (`Live::places`): a job the store holds unplaced is listed once, as
/// `queued`, and the running one as `here` (they were once read twice, from the job folders and from the store's table,
/// and a queued job showed both as `here` and as `queued`).
#[test]
fn a_queued_job_is_listed_once_as_queued() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = one_slot(d.path());
        let gate = d.path().join("gate");
        let first = r
            .start(agents(
                d.path(),
                &format!("while [ ! -e {} ]; do sleep 0.05; done", gate.display()),
            ))
            .await
            .unwrap();
        let second = r.start(agents(d.path(), "echo second")).await.unwrap();
        assert!(r.is_queued(&second));
        let mut want = vec![
            (first.clone(), "here".to_string()),
            (second.clone(), "queued".to_string()),
        ];
        want.sort();
        assert_eq!(r.live().places("S1"), want);
        assert!(r.live().places("S2").is_empty());
        crate::fsio::write(&gate, "").unwrap();
        assert_eq!(ended(&r, &first).await.status, ExecStatus::Done);
        assert_eq!(ended(&r, &second).await.status, ExecStatus::Done);
        assert!(r.live().places("S1").is_empty());
    })
}

/// S6: a queued job stopped while it waits never starts; one queued when the hub went away starts under the next.
#[test]
fn a_queued_job_can_be_stopped_and_survives_a_restart() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = one_slot(d.path());
        let gate = d.path().join("gate");
        let first = r
            .start(agents(
                d.path(),
                &format!("while [ ! -e {} ]; do sleep 0.05; done", gate.display()),
            ))
            .await
            .unwrap();
        let stopped = r
            .start(agents(d.path(), "touch ran-stopped"))
            .await
            .unwrap();
        let kept = r.start(agents(d.path(), "echo kept")).await.unwrap();
        assert_eq!(r.stop(&stopped).await.unwrap().status, ExecStatus::Stopped);
        // the next hub: its own runner on the same folder, the first job's slot free again
        crate::fsio::write(&gate, "").unwrap();
        assert_eq!(ended(&r, &first).await.status, ExecStatus::Done);
        assert_eq!(ended(&r, &kept).await.status, ExecStatus::Done);
        assert!(!d.path().join("ran-stopped").exists());
        // a job queued when its hub went away (no slot there): the next hub, on the same job store, starts it
        let e = tempfile::tempdir().unwrap();
        let gone = plain(e.path(), 0);
        let late = gone.start(agents(e.path(), "echo late")).await.unwrap();
        assert_eq!(gone.get(&late).unwrap().status, ExecStatus::Queued);
        assert_eq!(gone.get(&late).unwrap().priority, Some(3));
        drop(gone);
        let next = one_slot(e.path());
        let row = ended(&next, &late).await;
        assert_eq!(row.status, ExecStatus::Done);
        assert_eq!(row.summary.unwrap().lines, vec!["late".to_string()]);
    })
}

/// [D] (files): a runner's verdict for a job that ran on a `shared` runner reaches the job's summary, and so its
/// starter's wake, labelled ("output from runner uni-box (shared)"), and the job never counts for a gate; a verdict
/// from a runner of yours has no label and counts. No slot here (fixed 0): both jobs stay queued until their verdicts.
#[test]
fn a_shared_runners_result_is_labelled_and_never_counts_for_a_gate() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = plain(d.path(), 0);
        let shared = r.start(agents(d.path(), "true")).await.unwrap();
        let mine = r.start(agents(d.path(), "true")).await.unwrap();
        assert_eq!(r.get(&shared).unwrap().status, ExecStatus::Queued);
        let done = |id: &str, shared: Option<&str>| Outcome::Done {
            id: id.into(),
            attempt: 1,
            result: json!({"verdict": "Pass"}),
            shared: shared.map(String::from),
            machine: Some(shared.unwrap_or("desk").into()),
            back: None,
        };
        // the store ended both on a runner, as its `finished` frame does; the job layer is told next
        let q = &r.inner.get().unwrap().queue;
        q.ended_on_runner(&shared, "uni-box", forseti::Verdict::Pass, now() as u64);
        q.ended_on_runner(&mine, "desk", forseti::Verdict::Pass, now() as u64);
        r.inner
            .get()
            .unwrap()
            .outcomes(vec![done(&shared, Some("uni-box")), done(&mine, None)]);
        let label = "output from runner uni-box (shared)";
        let row = ended(&r, &shared).await;
        assert_eq!(row.status, ExecStatus::Done);
        let lines = row.summary.unwrap().lines;
        assert_eq!(lines.first().map(String::as_str), Some(label), "{lines:?}");
        let wake = super::ends::wake_text(&r.done(&shared).unwrap());
        assert!(wake.contains(label), "{wake}");
        assert!(!r.counts_for_gates(&shared));
        let row = ended(&r, &mine).await;
        assert_eq!(row.status, ExecStatus::Done);
        assert!(
            !row.summary
                .unwrap()
                .lines
                .iter()
                .any(|l| l.contains("(shared)"))
        );
        assert!(r.counts_for_gates(&mine));
        assert!(!r.counts_for_gates("xunknown"));
    })
}

/// A job of CWD the store holds ended AGO seconds ago, on a runner (its folder made at its start).
async fn ended_ago(r: &Runner, cwd: &Path, ago: u64) -> String {
    let id = r.start(agents(cwd, "true")).await.unwrap();
    let q = &r.inner.get().unwrap().queue;
    q.ended_on_runner(&id, "r1", forseti::Verdict::Pass, now() as u64 - ago);
    id
}

/// S7: finished job folders past the retention are removed (the newest kept, a fresh one never), running ones stay.
#[test]
fn finished_job_folders_past_the_retention_are_pruned() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        // no slot here: every job waits in the store until the test ends it, as a runner's verdict would
        let r = plain(d.path(), 0);
        let root = d.path().join("exec");
        let mut old = vec![];
        for i in 0..(KEEP_JOBS + 5) {
            old.push(ended_ago(&r, d.path(), 7200 + i as u64).await);
        }
        let ancient = ended_ago(&r, d.path(), (KEEP_DAYS * 86400.0) as u64 + 100).await;
        let fresh = ended_ago(&r, d.path(), 5).await;
        // the job store's own prune took this one: its folder is nobody's, and old enough to go
        let orphan = root.join("xorphan");
        std::fs::create_dir_all(&orphan).unwrap();
        std::fs::File::open(&orphan)
            .unwrap()
            .set_modified(skuld::host_now() - Duration::from_secs(7200))
            .unwrap();
        let running = r.start(agents(d.path(), "true")).await.unwrap();
        r.inner.get().unwrap().prune();
        let left: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), KEEP_JOBS + 1, "{} left", left.len());
        assert!(left.contains(&fresh) && left.contains(&running));
        assert!(!left.contains(&ancient));
        assert!(!left.contains(&"xorphan".to_string()));
        assert!(!left.contains(&old[KEEP_JOBS + 4]));
        assert!(left.contains(&old[0]));
    })
}

/// A log with bytes that are not UTF-8 is read with replacement characters, never as nothing.
#[test]
fn a_log_that_is_not_text_is_read_with_replacements() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let dir = d.path().join("exec/xbytes");
        std::fs::create_dir_all(&dir).unwrap();
        crate::fsio::write(dir.join("log"), b"one\n\xff two\nthree\n").unwrap();
        assert_eq!(r.log_slice("xbytes", 1, 5), ["\u{fffd} two", "three"]);
        assert_eq!(r.log_slice("xbytes", 0, 1), ["one"]);
        // its end too
        assert_eq!(r.log_tail("xbytes", 100), ["one", "\u{fffd} two", "three"]);
    })
}

/// The end of a log: its last bytes as lines, a character the cut began inside dropped, the whole log when it is
/// shorter, nothing for a job without a log.
#[test]
fn the_end_of_a_log_is_its_last_bytes() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let dir = d.path().join("exec/xtail");
        std::fs::create_dir_all(&dir).unwrap();
        crate::fsio::write(dir.join("log"), "one\ntwo\nthree\nh\u{e9}llo\n").unwrap();
        assert_eq!(
            r.log_tail("xtail", 1000),
            ["one", "two", "three", "h\u{e9}llo"]
        );
        assert_eq!(r.log_tail("xtail", 13), ["three", "h\u{e9}llo"]);
        assert_eq!(r.log_tail("xtail", 12), ["hree", "h\u{e9}llo"]);
        // "\u{e9}" is two bytes: a cut after its first leaves its second, which is dropped
        assert_eq!(r.log_tail("xtail", 5), ["llo"]);
        assert!(r.log_tail("xnone", 100).is_empty());
    })
}

#[test]
fn a_tail_takes_no_slice_and_a_bounded_size() {
    let m = runstav::registry::find("exec/log").expect("exec/log");
    assert!((m.decode)(&json!({"id": "x1", "tail_bytes": 4096})).is_ok());
    for bad in [
        json!({"id": "x1", "tail_bytes": 0}),
        json!({"id": "x1", "tail_bytes": 1_048_577}),
        json!({"id": "x1", "tail_bytes": 10, "from": 0}),
        json!({"id": "x1", "tail_bytes": 10, "n": 5}),
    ] {
        assert!((m.decode)(&bad).is_err(), "{bad}");
    }
}

/// N7: a re-attached job is waited on by the process's end, not by polling for it.
#[test]
fn waiting_for_a_process_ends_with_the_process() {
    saman::block_on_current(async move {
        let mut child = crate::proc::Command::new("sleep")
            .arg("30")
            .spawn(
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
            )
            .unwrap();
        let pid = child.id() as i32;
        let start = draugr::start_time(pid).unwrap();
        let waiter = crate::clock::spawn_untracked(module_path!(), wait_gone(pid, start));
        // The waiter runs, on this single-threaded runtime, as soon as this task waits, up to its first wait: the process's
        // end (everything before that is synchronous). So after a yield it is waiting, and the process is alive.
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        child.kill().unwrap();
        child.wait().unwrap();
        // the deadlines here only bound a failure
        tokio::time::timeout(Duration::from_secs(30), waiter)
            .await
            .expect("the wait ended with the process")
            .unwrap();
        // a pid that is not that process (reused) is not waited on
        tokio::time::timeout(
            Duration::from_secs(30),
            wait_gone(std::process::id() as i32, 1),
        )
        .await
        .expect("a reused pid is gone at once");
    })
}

// ---- networked container jobs: the relay sidecar (container-net, Task 8) ----

/// A `podman info` that enforces the caps, is 5.x and rootless (`VERSION` and `ROOTLESS` stand in).
fn info_net(version: &str, rootless: bool) -> String {
    format!(
        "if [ \"$1\" = info ]; then echo '{{\"version\":{{\"Version\":\"{version}\"}},\"host\":{{\"cgroupVersion\":\"v2\",\
         \"cgroupManager\":\"systemd\",\"cgroupControllers\":[\"cpu\",\"memory\",\"pids\"],\
         \"security\":{{\"rootless\":{rootless}}}}}}}'; exit 0; fi\n"
    )
}

/// A stand-in podman for networked jobs in D: `info` per INFO; images exist; `rm` is recorded in `D/ran`; the sidecar's
/// `run -i` sends its READY (from `D/ready`) and then reads until its stdin closes, or (with `D/die`) exits 4 at once;
/// the job's `run` sleeps.  Answers the hooks with it and a relay binary folder.
fn net_hooks(d: &Path, info: &str) -> Hooks {
    let mut ready = Vec::new();
    ferja::frame::encode(&ferja::frame::Frame::ready(net::LISTEN), &mut ready);
    crate::fsio::write(d.join("ready"), ready).unwrap();
    let px = d.join("px");
    std::fs::create_dir_all(&px).unwrap();
    for arch in ["amd64", "arm64"] {
        crate::fsio::write(ferja::image::binary_for(&px, arch), b"px").unwrap();
    }
    let fake = d.join("podman");
    let d = d.display();
    hlaup::write(
        &fake,
        format!(
            "#!/bin/sh\n{info}case \"$1\" in\n  image|import|rmi) exit 0 ;;\n  ps|images) echo '[]'; exit 0 ;;\n  rm) for a in \"$@\"; do n=$a; done; echo \"rm $n\" >> {d}/ran; exit 0 ;;\nesac\n\
             if [ \"$2\" = -i ]; then cat {d}/ready; [ -f {d}/die ] && {{ echo 'drgnx-px: bad frame' >&2; exit 4; }}\n\
             while IFS= read -r _; do :; done; exit 0; fi\nexec sleep 30\n"
        ),
    )
    .unwrap();
    Hooks {
        podman: Some(fake),
        px_dir: Some(px),
        ..hooks()
    }
}

fn net_spec(cwd: &Path) -> ExecSpec {
    let mut s = container_spec(cwd);
    s.container.as_mut().unwrap().net = Some(NetCell::ProviderAndPackages);
    s
}

fn ran(d: &Path) -> Vec<String> {
    crate::fsio::read_to_string(d.join("ran"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// S9: a graceful stop ends the networked job `infra: proxy` ("the hub stopped"), its container removed before its
/// sidecar; the plain job runs on.
#[test]
fn a_graceful_stop_ends_networked_jobs() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            net_hooks(d.path(), &info_net("5.4.2", true)),
        );
        let networked = r.start(net_spec(d.path())).await.unwrap();
        let plain = r.start(container_spec(d.path())).await.unwrap();
        // both launch after the starts answer (the queue starts each once this machine's probe is in): the networked
        // job's meta names its sidecar, the plain job's has a process and no sidecar
        let sidecar = skuld::wait_until_async("the networked job's sidecar", 30, || {
            std::future::ready(
                r.inner
                    .get()
                    .unwrap()
                    .meta(&networked)
                    .and_then(|m| m.relay),
            )
        })
        .await;
        skuld::wait_until_async("the plain job's process", 30, || {
            std::future::ready(r.inner.get().unwrap().meta(&plain).and_then(|m| m.pid))
        })
        .await;
        assert!(r.inner.get().unwrap().meta(&plain).unwrap().relay.is_none());
        r.end_networked().await;
        let row = ended(&r, &networked).await;
        assert_eq!(row.status, ExecStatus::Infra);
        let log = crate::fsio::read_to_string(d.path().join("exec").join(&networked).join("log"))
            .unwrap();
        assert!(log.contains("infra: proxy: the hub stopped"), "{log}");
        let job = container::name_of(&networked).unwrap();
        let rm = ran(d.path());
        let (j, s) = (
            rm.iter().position(|l| *l == format!("rm {job}")),
            rm.iter().position(|l| *l == format!("rm {sidecar}")),
        );
        assert!(
            j.is_some() && s.is_some() && j < s,
            "the job's container goes first: {rm:?}"
        );
        assert_eq!(r.get(&plain).unwrap().status, ExecStatus::Running);
        assert!(!rm.iter().any(|l| l.ends_with(&plain)), "{rm:?}");
        r.stop(&plain).await.unwrap();
    })
}

/// N3: a sidecar that exits ends its job `infra: proxy`, the text naming its exit code, its meaning and its stderr.
#[test]
fn a_sidecar_exit_ends_the_job_infra() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        crate::fsio::write(d.path().join("die"), "").unwrap();
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            net_hooks(d.path(), &info_net("5.4.2", true)),
        );
        let id = r.start(net_spec(d.path())).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Infra);
        let log = crate::fsio::read_to_string(d.path().join("exec").join(&id).join("log")).unwrap();
        assert!(log.contains("exited 4: the channel broke a rule"), "{log}");
        assert!(log.contains("bad frame"), "{log}");
    })
}

/// Design §6 through the job's start: a podman before 5.0 and (on Linux) a rootful one each refuse with the fix, and
/// no job runs.  On a Mac `podman info` is the machine's, reached through the rootless connection the hub chose
/// (`net::rootless_connection`, which refuses a machine without one), so its `rootless` is not judged there.
#[test]
fn a_refused_check_names_the_fix() {
    saman::block_on_current(async move {
        let mut cases = vec![(info_net("4.9.3", true), "podman 5.0 or newer")];
        if cfg!(not(target_os = "macos")) {
            cases.push((info_net("5.4.2", false), "this podman is rootful"));
        }
        for (info, want) in cases {
            let d = tempfile::tempdir().unwrap();
            let r = Runner::default();
            r.open(d.path().join("exec"), net_hooks(d.path(), &info));
            let id = r.start(net_spec(d.path())).await.unwrap();
            let row = ended(&r, &id).await;
            assert_eq!(row.status, ExecStatus::Infra, "{row:?}");
            let end = end_text(&r, &id);
            assert!(end.contains(want), "{end}");
        }
    })
}

/// A job the last hub left running here: its row in the job store (running here, its process PID started at
/// START_TIME, its relay's sidecar RELAY) and its folder. The store is ROOT's `runtime.db`, closed again.
fn left_running(
    root: &Path,
    id: &str,
    relay: Option<&str>,
    keyed: bool,
    pid: i32,
    start_time: u64,
) {
    let exec = root.join("exec");
    std::fs::create_dir_all(exec.join(id)).unwrap();
    let (q, _links) = Queue::new(QueueCfg {
        hub_id: "hub".into(),
        exec_root: exec.clone(),
        local: LocalRunner::new(Admission::Fixed(1), &exec),
        db: None,
        store: root.join("runtime.db"),
    });
    let s = spec(
        Starter::User,
        Path::new("/"),
        "make",
        Duration::from_secs(60),
    );
    q.serve(
        Submit {
            id: id.into(),
            session: None,
            own: forseti::Priority::P1,
            spec: s.forseti_spec(id, "1G", &Default::default()),
            place: Placement::default(),
            pending: serde_json::to_value(Pending::of(&s)).unwrap(),
            inputs: None,
        },
        now() as u64,
    )
    .unwrap();
    q.launched(
        id,
        crate::runners::job::Proc {
            pid,
            start_time,
            unit: None,
            relay: relay.map(str::to_string),
            keyed,
            entity: None,
            at: now(),
        },
    )
    .unwrap();
}

/// A hub restart meets the store's three kinds of `proc`: one whose process lives is adopted, one whose process is gone
/// (the start time is another's: a reused pid) ends with the restart, and a keyed one ends too, its keys being the last
/// hub's.
#[test]
fn a_restart_adopts_a_live_proc_and_ends_a_dead_and_a_keyed_one() {
    let d = tempfile::tempdir().unwrap();
    let mut alive = crate::proc::Command::new("sleep")
        .arg("30")
        .spawn(
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
        )
        .unwrap();
    // the keyed job's process is the restart's to kill (its keys were the last hub's): it is a process of its own, not
    // the live job's
    let mut keyed = crate::proc::Command::new("sleep")
        .arg("30")
        .spawn(
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
        )
        .unwrap();
    let pid = alive.id() as i32;
    let start = draugr::start_time(pid).unwrap();
    let (kpid, kstart) = (
        keyed.id() as i32,
        draugr::start_time(keyed.id() as i32).unwrap(),
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        left_running(d.path(), "xalive", None, false, pid, start);
        left_running(d.path(), "xdead", None, false, pid, start + 1);
        left_running(d.path(), "xkeyed", None, true, kpid, kstart);
        let r = open(d.path());
        assert_eq!(ended(&r, "xdead").await.status, ExecStatus::Infra);
        assert_eq!(ended(&r, "xkeyed").await.status, ExecStatus::Infra);
        assert_eq!(r.get("xalive").unwrap().status, ExecStatus::Running);
    });
    crate::soft::done(alive.kill(), "tests");
    crate::soft::done(alive.wait(), "tests");
    crate::soft::done(keyed.kill(), "tests");
    crate::soft::done(keyed.wait(), "tests");
}

/// B3 (Review Focus 4): of two unended jobs, the one with a relay is ended `infra: proxy` with the restart reason and
/// its container removed; the one without is adopted.
#[test]
fn reattach_ends_a_networked_job() {
    let d = tempfile::tempdir().unwrap();
    let hooks = net_hooks(d.path(), &info_net("5.4.2", true));
    let mut adopted = crate::proc::Command::new("sleep")
        .arg("30")
        .spawn(
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
        )
        .unwrap();
    let pid = adopted.id() as i32;
    let start = draugr::start_time(pid).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        left_running(
            d.path(),
            "xnet",
            Some("drgnx-px-00000000-xnet"),
            false,
            pid,
            start,
        );
        left_running(d.path(), "xplain", None, false, pid, start);
        let r = Runner::default();
        r.open(d.path().join("exec"), hooks);
        let row = ended(&r, "xnet").await;
        assert_eq!(row.status, ExecStatus::Infra);
        let log = crate::fsio::read_to_string(d.path().join("exec/xnet/log")).unwrap_or_default();
        assert!(log.contains(net::HUB_RESTARTED), "{log}");
        assert!(
            ran(d.path()).contains(&"rm drgnx-job-xnet".to_string()),
            "{:?}",
            ran(d.path())
        );
        assert_eq!(r.get("xplain").unwrap().status, ExecStatus::Running);
    });
    crate::soft::done(adopted.kill(), "tests");
    crate::soft::done(adopted.wait(), "tests");
}

/// After a restart the queue is put back in the background ([`Runner::restored`]); a job queued under the last hub is
/// the job store's, so its row reads queued, with its priority, before and after: the store holds it, never the
/// restore. On a single-threaded runtime nothing of the restore has run when `open` returns, so the order is forced.
#[test]
fn a_read_after_a_restart_waits_for_the_queue_to_be_put_back() {
    let d = tempfile::tempdir().unwrap();
    let first = tokio::runtime::Runtime::new().unwrap();
    let id = first.block_on(async {
        let r = plain(d.path(), 0);
        r.start(agents(d.path(), "sleep 60")).await.unwrap()
    });
    first.shutdown_background();
    saman::block_on_current(async move {
        let r = plain(d.path(), 0);
        let row = r.get(&id).expect("its folder and its store row");
        assert_eq!((row.status, row.priority), (ExecStatus::Queued, Some(3)));
        r.restored().await;
        let row = r.get(&id).unwrap();
        assert_eq!(row.status, ExecStatus::Queued);
        assert!(row.waiting.is_some(), "{row:?}");
        assert_eq!(r.stop(&id).await.unwrap().status, ExecStatus::Stopped);
    });
}

/// A hub with no folder of jobs has nothing to put back: a read does not wait for it.
#[test]
fn a_hub_with_no_jobs_folder_is_restored_at_once() {
    let d = tempfile::tempdir().unwrap();
    saman::block_on_current(async move {
        let r = Runner::default();
        r.open(d.path().join("exec"), hooks());
        r.restored().await;
    });
}

/// The rows a job's `summary.json` keeps, as JSON (`[{name, verdict, class?, symbols?}]`).
fn result_rows(root: &Path, id: &str) -> Vec<serde_json::Value> {
    let text = crate::fsio::read_to_string(root.join("exec").join(id).join(RECORDED)).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["rows"].as_array().cloned().unwrap_or_default()
}

/// The row named NAME among ROWS as `(verdict, class, symbols)`.
fn row_of(rows: &[serde_json::Value], name: &str) -> (String, String, Vec<String>) {
    let r = rows
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no row {name} in {rows:?}"));
    let syms = r["symbols"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    (
        r["verdict"].as_str().unwrap_or("").into(),
        r["class"].as_str().unwrap_or("").into(),
        syms,
    )
}

/// Every local job's result keeps its rows with a verdict and, for a failure, its class: a cargo test's panic is
/// `assert`, a compile error names the missing symbols as a `build` row; an ERT `should` is `assert`, a void function
/// a `build` row naming it; a job that ran out of time gets a `timeout` row, a script that failed without rows an
/// `error` row.
#[test]
fn a_jobs_result_keeps_classified_rows() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        let cargo = "printf '%s\\n' 'running 3 tests' 'test a::ok ... ok' 'test a::bad ... FAILED' 'test a::later ... ignored' \
                 'error[E0425]: cannot find function `added_fn` in this scope' \
                 'error: could not compile `demo` (lib test) due to 1 previous error'; exit 101";
        let mut s = spec(Starter::User, d.path(), cargo, Duration::from_secs(30));
        s.kind = CheckKind::Cargo;
        let id = r.start(s).await.unwrap();
        ended(&r, &id).await;
        let rows = result_rows(d.path(), &id);
        assert_eq!(row_of(&rows, "a::ok").0, "pass");
        assert_eq!(
            row_of(&rows, "a::bad"),
            ("fail".into(), "assert".into(), vec![])
        );
        assert_eq!(row_of(&rows, "a::later").0, "skip");
        assert_eq!(
            row_of(&rows, "build:demo (lib test)"),
            ("fail".into(), "build".into(), vec!["added_fn".into()])
        );

        let ert = "printf '%s\\n' 'Test t-two condition:' '    (ert-test-failed' '     ((should (= 1 2))))' \
               '   passed  1/3  t-one (0.001 sec)' '   FAILED  2/3  t-two (0.001 sec) at x-test.el:3' \
               'Test t-three condition:' '    (void-function drgnx-new-thing)' \
               '   FAILED  3/3  t-three (0.001 sec) at x-test.el:9'; exit 1";
        let mut s = spec(Starter::User, d.path(), ert, Duration::from_secs(30));
        s.kind = CheckKind::Ert;
        let id = r.start(s).await.unwrap();
        ended(&r, &id).await;
        let rows = result_rows(d.path(), &id);
        assert_eq!(row_of(&rows, "t-one").0, "pass");
        assert_eq!(
            row_of(&rows, "t-two"),
            ("fail".into(), "assert".into(), vec![])
        );
        assert_eq!(
            row_of(&rows, "t-three"),
            (
                "fail".into(),
                "build".into(),
                vec!["drgnx-new-thing".into()]
            )
        );

        let id = r
            .start(spec(
                Starter::User,
                d.path(),
                "sleep 60",
                Duration::from_millis(400),
            ))
            .await
            .unwrap();
        ended(&r, &id).await;
        assert_eq!(row_of(&result_rows(d.path(), &id), "(job)").1, "timeout");

        let id = r
            .start(spec(
                Starter::User,
                d.path(),
                "echo nothing to read; exit 2",
                Duration::from_secs(30),
            ))
            .await
            .unwrap();
        ended(&r, &id).await;
        assert_eq!(row_of(&result_rows(d.path(), &id), "(job)").1, "error");
    })
}

/// A job ran on whatever its tree held while it ran: when the tree's key at its end isn't the key at its submit (a
/// commit while it waited or ran), its facts go, so it is no one's evidence and is never reused.
#[test]
fn a_job_whose_tree_moved_under_it_keeps_no_facts() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("w");
        repo_with_a_commit(&w);
        let r = open(d.path());
        let moved = spec(
            Starter::User,
            &w,
            "echo 'test a ... ok'; echo b > b.txt; git add b.txt; \
         git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm two",
            Duration::from_secs(30),
        );
        let a = r.start(moved.clone()).await.unwrap();
        let row = ended(&r, &a).await;
        assert_eq!(row.status, ExecStatus::Done);
        assert_eq!(r.facts(&a), None, "the tree moved: no facts");
        let b = r.start(moved).await.unwrap();
        assert!(b != a);
        ended(&r, &b).await;
    })
}

#[test]
fn an_edit_left_uncommitted_while_a_job_ran_moves_its_tree() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("w");
        repo_with_a_commit(&w);
        let r = open(d.path());
        let edited = spec(
            Starter::User,
            &w,
            "echo 'test a ... ok'; echo changed > a.txt",
            Duration::from_secs(30),
        );
        let a = r.start(edited).await.unwrap();
        let row = ended(&r, &a).await;
        assert_eq!(row.status, ExecStatus::Done);
        assert_eq!(
            r.facts(&a),
            None,
            "a tracked file changed while it ran: no facts"
        );
    })
}

/// A job whose run writes files git doesn't ignore keeps no facts, and its result names them, so the user sees what
/// belongs in .gitignore; the facts it had at submit stay for the gate's note.
#[test]
fn a_moved_job_names_the_files_that_changed() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("w");
        repo_with_a_commit(&w);
        crate::fsio::write(w.join("a.txt"), "uncommitted\n").unwrap();
        let r = open(d.path());
        let writes = spec(
            Starter::User,
            &w,
            "echo 'test a ... ok'; for n in 1 2 3 4 5 6; do echo x > out$n.log; done; rm a.txt",
            Duration::from_secs(30),
        );
        let a = r.start(writes).await.unwrap();
        ended(&r, &a).await;
        assert_eq!(r.facts(&a), None);
        let (files, facts) = r.moved(&a).expect("its tree moved");
        assert_eq!(
            files,
            [
                "a.txt", "out1.log", "out2.log", "out3.log", "out4.log", "out5.log", "out6.log"
            ]
        );
        assert!(facts.tree_key.contains('+'), "{}", facts.tree_key);
        let line = "its tree moved while it ran (a.txt, out1.log, out2.log, out3.log, out4.log and 2 more): no facts \
                kept; a file a run writes belongs in .gitignore";
        let lines = r.done(&a).expect("ended").summary.lines;
        assert!(lines.iter().any(|l| l == line), "{lines:?}");
    })
}

/// A git repository at DIR with one commit; answers its tree id.
fn repo_with_a_commit(dir: &Path) -> String {
    let git = |args: &[&str]| {
        let o = crate::proc::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    std::fs::create_dir_all(dir).unwrap();
    git(&["init", "-q"]);
    crate::fsio::write(dir.join("a.txt"), "a\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-q", "-m", "one"]);
    git(&["rev-parse", "HEAD^{tree}"])
}

/// Every job records what it ran on (tree key, env stamp, platform, selector); a change to the tree is a new key. (A pass
/// is reused from the job store's pass index, by a stage's identity: never by scanning the jobs' folders.)
#[test]
fn a_job_records_what_it_ran_on() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("w");
        let tree = repo_with_a_commit(&w);
        let r = open(d.path());
        let green = spec(
            Starter::User,
            &w,
            "echo 'test a ... ok'",
            Duration::from_secs(30),
        );
        let a = r.start(green.clone()).await.unwrap();
        ended(&r, &a).await;
        let f = r.facts(&a).expect("the job's facts");
        assert_eq!(f.tree_key, tree);
        assert!(
            f.platform.starts_with(std::env::consts::OS),
            "{}",
            f.platform
        );
        assert!(
            f.selector.contains("echo 'test a ... ok'"),
            "{}",
            f.selector
        );
        assert!(!f.env_stamp.is_empty());

        // uncommitted work is another tree key
        crate::fsio::write(w.join("a.txt"), "changed\n").unwrap();
        let c = r.start(green).await.unwrap();
        assert!(c != a);
        ended(&r, &c).await;
        assert!(
            r.facts(&c)
                .unwrap()
                .tree_key
                .starts_with(&format!("{tree}+"))
        );
    })
}

/// A task's job that ended is evidence for the task: `red` with its failing rows and their classes, or `green`, on the
/// job's facts; written to the graph and read back by task.  A job outside a git tree is no evidence.
#[test]
fn a_tasks_jobs_are_its_evidence() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("w");
        let tree = repo_with_a_commit(&w);
        let r = open(d.path());
        let red = spec(
            Starter::User,
            &w,
            "printf '%s\\n' 'test a ... ok' 'test b ... FAILED'; exit 101",
            Duration::from_secs(30),
        );
        let id = r.start(red).await.unwrap();
        ended(&r, &id).await;
        let ev = super::ends::of_job(&r, &id, "task:J#1").expect("evidence");
        assert_eq!(
            (ev.kind.as_str(), ev.task.as_str(), ev.job.as_str()),
            ("red", "task:J#1", id.as_str())
        );
        assert_eq!(ev.facts.tree_key, tree);
        let failed: Vec<_> = ev
            .rows
            .iter()
            .filter(|r| r.verdict == vordr::rows::Verdict::Fail)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(failed, vec!["b"]);

        let green = spec(
            Starter::User,
            &w,
            "echo 'test a ... ok'",
            Duration::from_secs(30),
        );
        let gid = r.start(green).await.unwrap();
        ended(&r, &gid).await;
        let gev = super::ends::of_job(&r, &gid, "task:J#1").unwrap();
        assert_eq!(gev.kind, "green");

        // written and read back by task
        let db = norn::store::CoordDb::spawn(d.path().join("work.db"));
        for e in [ev.clone(), gev] {
            let tx = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "evidence");
            db.write(tx, move |tx| norn::write::evidence::record(tx, &e, None))
                .await
                .unwrap();
        }
        let back = db
            .read(|c| norn::read::evidence::of_task(c, "task:J#1"))
            .await
            .unwrap();
        assert_eq!(
            back.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            vec!["red", "green"]
        );
        assert_eq!(back[0], ev);
        let none = db
            .read(|c| norn::read::evidence::of_task(c, "task:J#2"))
            .await
            .unwrap();
        assert!(none.is_empty());

        let off = spec(Starter::User, d.path(), "true", Duration::from_secs(30));
        let oid = r.start(off).await.unwrap();
        ended(&r, &oid).await;
        assert!(super::ends::of_job(&r, &oid, "task:J#1").is_none());
    })
}

/// A stand-in for `drgnx-key` at D/fake-key: `exec NAME=VAR… -- CMD…` runs CMD with TOKEN set to VALUE (what the
/// real one would have read from the key socket), and says whether its socket is there.
fn fake_key(d: &Path, value: &str) -> PathBuf {
    let bin = d.join("fake-key");
    let script = format!(
        "#!/bin/sh\ntest -S \"$DRGNX_KEY_SOCK\" && echo socket-there\n\
         while [ \"$1\" != -- ]; do shift; done; shift\nTOKEN='{value}' exec \"$@\"\n"
    );
    hlaup::write(&bin, script).unwrap();
    bin
}

/// [D] A keyed job runs here through drgnx-key with its key socket in DRGNX_KEY_SOCK; whatever it prints of its key
/// (on stdout or stderr, whole or split across writes) reaches its log, its result and its rows only masked; the
/// socket is gone once it ended.
#[test]
fn a_keyed_jobs_output_reaches_its_log_only_redacted() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let value = "kv-Zr81q3";
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            Hooks {
                key_bin: Some(fake_key(d.path(), value)),
                ..hooks()
            },
        );
        r.queue().unwrap().keys().take([(
            "TOKEN".to_string(),
            secrecy::SecretString::from(value.to_string()),
        )]);
        let mut s = spec(
            Starter::User,
            d.path(),
            "echo \"out=$TOKEN.\"; echo \"err=$TOKEN.\" >&2; printf 'split=%s' \"${TOKEN%???}\"; sleep 0.2; \
         printf '%s.\\n' \"${TOKEN#??????}\"; echo end",
            Duration::from_secs(30),
        );
        s.place.keys = vec!["TOKEN".into()];
        let id = r.start(s).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Done);
        let log = crate::fsio::read_to_string(d.path().join("exec").join(&id).join("log")).unwrap();
        let mask = "*".repeat(value.len());
        assert!(log.contains("socket-there"), "{log}");
        assert!(!log.contains(value), "{log}");
        for line in [
            format!("out={mask}."),
            format!("err={mask}."),
            format!("split={mask}."),
        ] {
            assert!(log.contains(&line), "{line} in {log}");
        }
        assert!(log.ends_with("end\n"), "{log}");
        // the job's result is the store's (the folder holds outputs only): the row's summary and rows
        let row = r.get(&id).unwrap();
        let result =
            serde_json::to_string(&(&row.summary, r.rows(&id))).expect("the result serialises");
        assert!(
            !result.contains(value) && result.contains(&mask),
            "{result}"
        );
        let dir = d.path().join("exec").join(&id);
        assert!(!dir.join("key.sock").exists());
    })
}

/// [D] A keyed job is refused at start when drgnx-key isn't next to the hub, saying so.
#[test]
fn a_keyed_job_without_drgnx_key_is_refused() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = Runner::default();
        r.open(
            d.path().join("exec"),
            Hooks {
                key_bin: Some(d.path().join("nowhere")),
                ..hooks()
            },
        );
        let mut s = spec(Starter::User, d.path(), "true", Duration::from_secs(30));
        s.place.keys = vec!["TOKEN".into()];
        let e = match r.start(s).await {
            Err(e) => e.message,
            Ok(id) => {
                let row = ended(&r, &id).await;
                r.log_slice(&id, 0, 5).join("\n") + &format!(" {:?}", row.status)
            }
        };
        assert!(e.contains("drgnx-key was not found"), "{e}");
    })
}

/// A keyed container job runs here as on a runner: with no network granted it still gets its own sidecar, which takes
/// its keys' listener (`--keys drgnx-key`); the job runs its own copy of the static drgnx-key (from its folder,
/// read-only) as the entrypoint with the names only, and no proxy variables.  Without the static drgnx-key next to
/// the hub the job is refused.
#[test]
fn a_keyed_container_job_reads_its_keys_through_its_sidecar() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let h = net_hooks(d.path(), &info_net("5.4.2", true));
        // podman's arguments recorded, then the stand-in
        crate::fsio::rename(d.path().join("podman"), d.path().join("podman-real")).unwrap();
        let rec = d.path().join("podman");
        hlaup::write(
            &rec,
            format!(
                "#!/bin/sh\necho \"$*\" >> {0}/args\nexec {0}/podman-real \"$@\"\n",
                d.path().display()
            ),
        )
        .unwrap();
        let px = h.px_dir.clone().unwrap();
        let r = Runner::default();
        r.open(d.path().join("exec"), h);
        let keyed = || {
            let mut s = container_spec(d.path());
            s.place.keys = vec!["CANARY_TOKEN".into()];
            s
        };
        // start decides nothing about the machine: the job is accepted and ends at its launch, naming the cause
        let refused = r.start(keyed()).await.unwrap();
        let row = ended(&r, &refused).await;
        assert_eq!(row.status, ExecStatus::Infra, "{row:?}");
        let end = end_text(&r, &refused);
        assert!(end.contains("static drgnx-key"), "{end}");
        for arch in ["amd64", "arm64"] {
            crate::fsio::write(px.join(keys::static_key_name(arch)), b"key").unwrap();
        }
        let id = r.start(keyed()).await.unwrap();
        let dir = d.path().join("exec").join(&id);
        // the launch follows the start's answer (the queue starts the job once its machine's probe is in)
        let sidecar = skuld::wait_until_async("the job's sidecar", 30, || {
            let args = crate::fsio::read_to_string(d.path().join("args")).unwrap_or_default();
            std::future::ready(
                args.lines()
                    .find(|l| l.starts_with("run -i"))
                    .map(str::to_string),
            )
        })
        .await;
        assert_eq!(std::fs::read(dir.join("drgnx-key")).unwrap(), b"key");
        assert!(sidecar.ends_with("--keys drgnx-key"), "{sidecar}");
        let name = container::name_of(&id).unwrap();
        let job = skuld::wait_until_async("the job's run", 30, || {
            let args = crate::fsio::read_to_string(d.path().join("args")).unwrap_or_default();
            std::future::ready(
                args.lines()
                    .find(|l| l.contains(&name) && l.starts_with("run "))
                    .map(str::to_string),
            )
        })
        .await;
        let mount = format!("{}:/run/drgnx/key:ro,Z", dir.join("drgnx-key").display());
        assert!(job.contains(&mount), "{job}");
        assert!(
            job.contains("--entrypoint /run/drgnx/key")
                && job.ends_with("exec CANARY_TOKEN=CANARY_TOKEN -- make test"),
            "{job}"
        );
        assert!(!job.contains("PROXY"), "{job}");
        assert!(r.inner.get().unwrap().meta(&id).unwrap().keyed);
        r.stop(&id).await.unwrap();
    })
}

/// A job this machine admits at once is launched before `start` answers: the queue's own tick (woken by the job
/// entering it) never takes it first.  It did, now and then: `start` answered while the launch ran on another task,
/// so a refused launch was not the start's answer, and a hub stopped at that moment left the job queued.
#[test]
fn a_job_admitted_at_once_is_launched_before_start_answers() {
    saman::Executor::new(4).unwrap().block_on(async move {
        for i in 0..2000 {
            let d = tempfile::tempdir().unwrap();
            let r = open(d.path());
            let id = r
                .start(spec(
                    Starter::User,
                    d.path(),
                    "true",
                    Duration::from_secs(30),
                ))
                .await
                .unwrap();
            let m = r.inner.get().unwrap().meta(&id).unwrap();
            assert!(
                m.pid.is_some(),
                "start {i} answered before its launch: {m:?}"
            );
        }
    })
}

/// The queue's own tick running between a start's entering the queue and its own tick (the interval's first tick can
/// land there) takes the job; the start still launches it before it answers.  Deterministic: the tick is run in the gap.
#[test]
fn a_job_the_queues_tick_takes_first_is_still_launched_before_start_answers() {
    saman::Executor::new(4).unwrap().block_on(async move {
        for _ in 0..20 {
            let d = tempfile::tempdir().unwrap();
            let r = open(d.path());
            let i = r.inner.get().unwrap().clone();
            let id = i
                .clone()
                .start_gap(
                    spec(Starter::User, d.path(), "true", Duration::from_secs(30)),
                    None,
                    |i| i.pump(),
                )
                .await
                .unwrap();
            let m = i.meta(&id).unwrap();
            assert!(m.pid.is_some(), "answered before its launch: {m:?}");
        }
    })
}

/// Job SCRIPT run in CWD to its `Done` event (subscribed before the start, so the event is never missed).
async fn run_to_done(r: &Runner, cwd: &Path, script: &str) -> String {
    let mut events = r.subscribe();
    let id = r
        .start(spec(Starter::User, cwd, script, Duration::from_secs(30)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await {
                Ok(JobEvent::Done(d)) if d.id == id => return,
                Ok(_) => {}
                Err(e) => panic!("the runner's events: {e}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("job {id} never ended"));
    id
}

/// A job that ended is still busy in its tree until the reader of the ends (the gates' evidence) has taken its end: a
/// gate that looked between the end and its evidence saw no run and held the merge (round 7, macOS: the evidence
/// landed 0.5 ms after the gate's look).
#[test]
fn an_ended_job_is_busy_in_its_tree_until_its_end_is_taken() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        r.settling();
        let tree = d.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        let id = run_to_done(&r, &tree.join("sub"), "exit 1").await;
        assert!(
            r.busy_in_tree(&tree).await,
            "its end not taken yet: still busy"
        );
        assert!(
            !r.busy_in_tree(&d.path().join("other")).await,
            "busy only in its own tree"
        );
        r.settled(&id);
        assert!(!r.busy_in_tree(&tree).await, "its end taken");
        // ends dropped (the reader lagged) are all taken at once
        run_to_done(&r, &tree, "exit 0").await;
        assert!(r.busy_in_tree(&tree).await);
        r.settled_all();
        assert!(!r.busy_in_tree(&tree).await);
    })
}

/// A tree named through a link is the tree its jobs ran in: a job's folder is recorded by its true name, and a tree
/// asked about by another (macOS's temporary folders are under `/var`, a link to `/private/var`: the test above was
/// red there) is the same tree.
#[cfg(unix)]
#[test]
fn a_tree_named_through_a_link_is_busy_with_its_jobs() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        r.settling();
        std::fs::create_dir_all(d.path().join("real/tree")).unwrap();
        std::os::unix::fs::symlink(d.path().join("real"), d.path().join("link")).unwrap();
        let id = run_to_done(&r, &d.path().join("link/tree"), "exit 1").await;
        assert!(
            r.busy_in_tree(&d.path().join("link/tree")).await,
            "by the link's name"
        );
        assert!(
            r.busy_in_tree(&d.path().join("real/tree")).await,
            "by its true name"
        );
        r.settled(&id);
        assert!(!r.busy_in_tree(&d.path().join("link/tree")).await);
    })
}

/// Without a reader of the ends ([`Runner::settling`] never called) an ended job is busy nowhere.
#[test]
fn without_a_reader_an_ended_job_is_busy_nowhere() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = open(d.path());
        run_to_done(&r, d.path(), "exit 0").await;
        assert!(!r.busy_in(d.path()));
    })
}

/// A hub whose jobs' slices are SLICE (a fixture cgroup folder; none: unreadable).
fn guard_open(root: &Path, slice: Option<PathBuf>) -> Runner {
    let r = Runner::default();
    r.open(
        root.join("exec"),
        Hooks {
            guard_slice: Some(Arc::new(move |_| slice.clone())),
            ..hooks()
        },
    );
    r
}

/// A fixture slice that never moves: no CPU, no IO.
fn idle_slice(root: &Path) -> PathBuf {
    let s = root.join("slice");
    std::fs::create_dir_all(&s).unwrap();
    for (f, t) in [
        ("memory.current", "1048576\n"),
        ("cpu.stat", "usage_usec 1000\n"),
        ("io.stat", ""),
        ("memory.events", "oom 0\noom_kill 0\n"),
    ] {
        crate::fsio::write(s.join(f), t).unwrap();
    }
    s
}

/// SCRIPT as a job with the local rows' short limits (stall 2 s, silent 4 s: test settings, read every second).
fn guarded_spec(root: &Path, script: &str) -> ExecSpec {
    let mut s = spec(Starter::User, root, script, Duration::from_secs(60));
    s.user.stall_s = Some(2);
    s.user.silent_s = Some(4);
    s
}

/// A local job stopped as stuck by RULE: `infra`, its `why`, `stuck.txt` and the log's last line.
fn local_stuck(root: &Path, row: &ExecRow, id: &str, rule: &str) {
    assert_eq!(row.status, ExecStatus::Infra, "{row:?}");
    let dir = root.join("exec").join(id);
    assert_eq!(
        crate::fsio::read_to_string(dir.join("why")).unwrap(),
        format!("infra: stuck ({rule})")
    );
    let report = crate::fsio::read_to_string(dir.join("stuck.txt")).unwrap();
    assert!(report.starts_with(&format!("stuck ({rule}): ")), "{report}");
    let log = crate::fsio::read_to_string(dir.join("log")).unwrap();
    assert!(
        log.lines()
            .last()
            .is_some_and(|l| l.starts_with(&format!("=== stopped as stuck ({rule}, "))),
        "{log}"
    );
}

/// [C] The hub's own job that sleeps (its slice shows no CPU, no IO, and it prints nothing) stops at stall, as
/// `infra: stuck (stall)`, with its report.
#[test]
fn progress_local_idle_job_stops_at_stall() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = guard_open(d.path(), Some(idle_slice(d.path())));
        let id = r.start(guarded_spec(d.path(), "sleep 60")).await.unwrap();
        // ended before the job's own 60 s: the stall rule stopped it (the row says so)
        let row = ended(&r, &id).await;
        local_stuck(d.path(), &row, &id, "stall");
    })
}

/// [C] (Task 33) The guard's stop of the hub's own job keeps its report in the hub's reports folder, named for the job.
#[test]
fn a_stuck_local_job_keeps_its_report_in_the_reports_folder() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = guard_open(d.path(), Some(idle_slice(d.path())));
        let id = r.start(guarded_spec(d.path(), "sleep 60")).await.unwrap();
        let row = ended(&r, &id).await;
        local_stuck(d.path(), &row, &id, "stall");
        let kept: Vec<_> = std::fs::read_dir(d.path().join("reports"))
            .expect("a reports folder")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(&id))
            .collect();
        assert_eq!(kept.len(), 1, "one report for {id}");
        let text = crate::fsio::read_to_string(kept[0].path()).unwrap();
        assert!(text.contains("stuck (stall)"), "{text}");
    })
}

/// [C] A busy loop that prints nothing stops at silent; a slice the hub can't read never stalls (an unknown is no
/// proof of idleness).
#[test]
fn progress_local_busy_job_stops_at_silent() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = guard_open(d.path(), None);
        let id = r
            .start(guarded_spec(d.path(), "while :; do :; done"))
            .await
            .unwrap();
        let row = ended(&r, &id).await;
        local_stuck(d.path(), &row, &id, "silent");
    })
}

/// A guard whose readings the test paces.  With MORE_OUTPUT, after each reading the guard waits until the job's log has
/// grown beyond what it was at that reading (the test's event, not a clock); without, it reads again at once.  The order of
/// a job's output against the readings is the test's.
fn paced_guard(root: &Path, more_output: bool) -> Runner {
    let r = Runner::default();
    let slice = idle_slice(root);
    let exec = root.join("exec");
    r.open(
        exec.clone(),
        Hooks {
            guard_slice: Some(Arc::new(move |_| Some(slice.clone()))),
            guard_read: Some(Arc::new(move |id| {
                let log = exec.join(id).join("log");
                let exit = exec.join(id).join("exit");
                Box::pin(async move {
                    if !more_output {
                        return;
                    }
                    let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                    let at = len(&log);
                    // on a blocking thread: the wait is a poll on the log's size, and the runtime keeps running; a job
                    // that exited prints no more (the reading after its last dot would otherwise wait out the 60 s)
                    crate::soft::done(
                        crate::clock::blocking(move || {
                            skuld::wait_until("the job's next output", 60, || {
                                (len(&log) > at || exit.exists()).then_some(())
                            })
                        })
                        .await,
                        "tokio::task::spawn_blocking",
                    );
                })
            })),
            ..hooks()
        },
    );
    r
}

/// [C] (Task 33, runners batch 2) While a local job is under the guard, `jobs --once` shows the guard's reading under
/// the local machine (read at the guard's own reading, mid-job); once the job ends, the line is gone.
#[test]
fn the_guard_line_shows_while_a_local_job_runs_and_goes_at_its_end() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let r = Runner::default();
        let slice = idle_slice(d.path());
        let qcell: Arc<std::sync::OnceLock<Arc<Queue>>> = Arc::default();
        let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let (q2, seen2) = (qcell.clone(), seen.clone());
        r.open(
            d.path().join("exec"),
            Hooks {
                guard_slice: Some(Arc::new(move |_| Some(slice.clone()))),
                guard_read: Some(Arc::new(move |_id| {
                    let notes = q2
                        .get()
                        .and_then(|q| {
                            q.machine_block(0)
                                .into_iter()
                                .find(|l| l.name == queue::LOCAL)
                        })
                        .map(|l| l.notes)
                        .unwrap_or_default();
                    saman::lock(&seen2).push(notes);
                    Box::pin(async {})
                })),
                ..hooks()
            },
        );
        assert!(qcell.set(r.inner().unwrap().queue.clone()).is_ok());
        let id = r.start(guarded_spec(d.path(), "sleep 60")).await.unwrap();
        ended(&r, &id).await;
        let guard = format!("guard {id}: ");
        let mid = saman::lock(&seen).clone();
        assert!(
            mid.iter().any(|n| n.iter().any(|l| l.starts_with(&guard))),
            "the reading shows mid-job: {mid:?}"
        );
        let after = qcell.get().unwrap().machine_block(0);
        let local = after.into_iter().find(|l| l.name == queue::LOCAL).unwrap();
        assert!(
            !local.notes.iter().any(|l| l.starts_with(&guard)),
            "gone at the end: {:?}",
            local.notes
        );
    })
}

/// How many dots the printing job below prints, each one released by a reading of the guard.
const DOTS: u32 = 4;

/// [D] A job that prints in every reading window is never stopped: the tracker's rule, over readings whose log grew each
/// time (stall 2 s, silent 4 s, a reading every second), however long it goes on. An idle one stops at its stall.
#[test]
fn a_tracker_never_stops_a_job_whose_every_window_grew() {
    let l = GuardLimits {
        stall_s: 2,
        silent_s: 4,
        ..GuardLimits::defaults(3600)
    };
    let at = |s: u64, bytes: u64| pguard::Reading {
        at: Duration::from_secs(s),
        log_bytes: bytes,
        ..Default::default()
    };
    let mut t = pguard::Tracker::new(at(0, 0));
    for s in 1..=600 {
        assert_eq!(t.see(at(s, s), &l), None, "a reading at {s} s");
    }
    let stop = t.see(at(602, 600), &l).expect("two windows without output");
    assert_eq!(stop.rule, pguard::Rule::Stall);
}

/// [I] A job that prints is not stopped, ends through the job store's one end, and sees `DRGNX_JOB_DEADLINE` (epoch
/// seconds: its start plus its time box). A job with no limits named, no container and no test suite is not guarded.
/// Nothing here waits on a clock of the job's: it blocks on a pipe the guard's hook feeds, one dot for each reading, and
/// the hook waits until the dot shows in the log (or the job has ended), so every reading window holds output however
/// slow the machine is.
#[test]
fn a_printing_local_job_is_not_stopped_and_ends() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let go = d.path().join("go");
        fifo(&go);
        let slice = idle_slice(d.path());
        let exec = d.path().join("exec");
        let released = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (hook_go, hook_exec) = (go.clone(), exec.clone());
        let r = Runner::default();
        r.open(
            exec.clone(),
            Hooks {
                guard_slice: Some(Arc::new(move |_| Some(slice.clone()))),
                guard_read: Some(Arc::new(move |id| {
                    let (go, log, exit) = (
                        hook_go.clone(),
                        hook_exec.join(id).join("log"),
                        hook_exec.join(id).join("exit"),
                    );
                    let n = released.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if n >= DOTS {
                            return;
                        }
                        let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                        let at = len(&log);
                        crate::soft::done(
                            crate::clock::blocking(move || {
                                crate::soft::done(
                                    crate::fsio::write_pipe(&go, "go\n"),
                                    "the job reads the pipe",
                                );
                                // the last dot ends the job: its end is what the last reading waits for
                                skuld::wait_until("the job's next output", 60, || {
                                    ((n + 1 < DOTS && len(&log) > at) || exit.exists())
                                        .then_some(())
                                })
                            })
                            .await,
                            "the guard's wait",
                        );
                    })
                })),
                ..hooks()
            },
        );
        let start = now();
        let script = format!(
            "echo deadline=$DRGNX_JOB_DEADLINE; i=0; while [ $i -lt {DOTS} ]; do read x < {}; echo .; i=$((i+1)); done",
            go.display()
        );
        let id = r.start(guarded_spec(d.path(), &script)).await.unwrap();
        let row = ended(&r, &id).await;
        assert_eq!(row.status, ExecStatus::Done, "{row:?}");
        assert_eq!(row.summary.unwrap().exit, Some(0));
        // its end is the job store's, through the one end
        let stored = r.inner.get().unwrap().queue.job(&id).unwrap();
        assert!(matches!(
            stored.phase.ended().map(|e| &e.verdict),
            Some(forseti::Verdict::Pass)
        ));
        assert_eq!(stored.exit, Some(0));
        let dir = exec.join(&id);
        assert!(!dir.join("stuck.txt").exists());
        let log = crate::fsio::read_to_string(dir.join("log")).unwrap();
        let deadline: f64 = log
            .lines()
            .find_map(|l| l.strip_prefix("deadline="))
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("no deadline: {log}"));
        assert!(
            (start + 59.0..=start + 62.0).contains(&deadline),
            "{deadline} vs {start}"
        );
        // a job that names no limits has no guard
        let mut plain = spec(Starter::User, d.path(), "true", Duration::from_secs(60));
        plain.user.stall_s = None;
        assert!(guard_of(&plain).is_none());
    })
}

/// [I] The order the flake had, forced: the guard's second reading comes before the job prints again, so two readings
/// in a row see no output and the stall rule stops the job (`infra`, never a red).  The same job passes the test above
/// when the readings wait for its output.
#[test]
fn two_readings_without_output_stop_a_printing_job_at_stall() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        // never held: the guard reads again at once, whatever the job has printed
        let r = paced_guard(d.path(), false);
        // one dot, then nothing for as long as the job lives
        let id = r
            .start(guarded_spec(d.path(), "echo .; sleep 30"))
            .await
            .unwrap();
        let row = ended(&r, &id).await;
        local_stuck(d.path(), &row, &id, "stall");
    })
}

/// [D] `stall_s` and `silent_s` on `exec/start` (1 to 86400 each) reach the job and, for a runner, its spec.
#[test]
fn the_guard_limits_reach_the_job_and_a_runner() {
    let p = params(json!({"stall_s": 60, "silent_s": 120}));
    let user = user_job(&None, CheckKind::Other, &p).unwrap();
    assert_eq!((user.stall_s, user.silent_s), (Some(60), Some(120)));
    let mut s = spec(
        Starter::User,
        Path::new("/p"),
        "true",
        Duration::from_secs(5),
    );
    s.user = user;
    let f = s.forseti_spec("x1", "1G", &Default::default());
    assert_eq!(
        (f.derived.stall_s, f.derived.silent_s),
        (Some(60), Some(120))
    );
    let decode = runstav::registry::find("exec/start").unwrap().decode;
    for bad in [json!({"stall_s": 0}), json!({"silent_s": 86_401})] {
        let mut v = json!({"argv": ["true"], "cwd": "/"});
        v.as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(decode(&v).is_err(), "{v}");
    }
}

/// [D] `mem_mib` on `exec/start` (Task 31, `jobs run --mem`): the user's container job reserves that much in the
/// scheduler (its unit takes no `memory_max`), an agent's request for it is refused, and 0 is no size.
#[test]
fn a_container_jobs_mem_reaches_the_reservation_and_only_the_user_sets_it() {
    let p = params(json!({"kind": "container", "image": "ci", "mem_mib": 6144}));
    let user = user_job(&None, CheckKind::Container, &p).unwrap();
    assert_eq!(user.mem_mib, Some(6144));
    let mut s = spec(
        Starter::User,
        Path::new("/p"),
        "true",
        Duration::from_secs(5),
    );
    s.user = user;
    assert_eq!(
        s.forseti_spec("x1", "1G", &Default::default()).mem_mib.max,
        6144
    );
    let e = user_job(&Some("s1".into()), CheckKind::Container, &p).unwrap_err();
    assert!(e.message.starts_with("mem_mib:"), "{}", e.message);
    let decode = runstav::registry::find("exec/start").unwrap().decode;
    let zero = json!({"argv": ["true"], "cwd": "/", "mem_mib": 0});
    assert!(decode(&zero).is_err());
}

/// [D] `lane` and `whole_machine` on `exec/start` (design §5.6): a timing run is an island run unless it asks for the
/// whole machine, which needs the timing lane and a named machine; the lane reaches the job's spec.
#[test]
fn the_lane_reaches_the_spec() {
    let lane = |v| lane_of(&params(v));
    assert_eq!(lane(json!({})).unwrap(), forseti::Lane::Work);
    assert_eq!(
        lane(json!({"lane": "timing"})).unwrap(),
        forseti::Lane::Timing { pinned: Some(0) }
    );
    assert_eq!(
        lane(json!({"lane": "timing", "whole_machine": true, "machine": "desktop"})).unwrap(),
        forseti::Lane::Timing { pinned: None }
    );
    for bad in [
        json!({"whole_machine": true, "machine": "desktop"}),
        json!({"lane": "timing", "whole_machine": true}),
        json!({"lane": "timing", "whole_machine": true, "machine": "auto"}),
    ] {
        assert!(lane(bad.clone()).is_err(), "{bad}");
    }
    let mut s = spec(
        Starter::User,
        Path::new("/p"),
        "true",
        Duration::from_secs(5),
    );
    s.place.lane = forseti::Lane::Timing { pinned: None };
    assert_eq!(
        s.forseti_spec("x1", "1G", &Default::default()).lane,
        forseti::Lane::Timing { pinned: None }
    );
}
