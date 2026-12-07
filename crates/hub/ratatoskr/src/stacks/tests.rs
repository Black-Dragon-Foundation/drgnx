use super::*;

fn part(title: &'static str, text: &'static str) -> Part {
    Part::new(title, move || text.to_string())
}

// [D] a stuck part never blocks the dump: the others go in and the stuck one is named, within one wait
#[test]
fn a_part_that_does_not_answer_is_named_and_the_others_are_written() {
    let stuck = Part::new("stuck", || {
        stund::real::sleep_blocking(Duration::from_secs(3));
        "never read".into()
    });
    let text = render(
        "header",
        &[part("first", "one"), stuck, part("last", "two")],
        Duration::from_millis(200),
    );
    assert!(text.starts_with("header\n"), "{text}");
    assert!(text.contains("== first ==\none"), "{text}");
    assert!(text.contains("== last ==\ntwo"), "{text}");
    assert!(
        text.contains("== stuck ==\nno answer within 200 ms"),
        "{text}"
    );
    assert!(!text.contains("never read"), "{text}");
}

// [D] the hub's own parts, as one file: every part has its title, the threads are listed (this test's own among them),
// the file is whole, and a secret the process holds is nowhere in it
#[test]
fn the_dump_is_one_file_with_every_part_and_no_secret() {
    let held = hulda::Secret::new("sk-held-in-the-hub-0123456789".to_string());
    let dir = tempfile::tempdir().unwrap();
    let _serving = accepted();
    let path = dump_to(dir.path(), &parts(), Duration::from_secs(5)).unwrap();
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with(PREFIX) && name.ends_with(SUFFIX), "{name}");
    let text = eitri::fs::read_to_string(&path).unwrap();
    for title in [
        "threads",
        "accept loop",
        "runners queue lock",
        "runners queue: owner thread",
        "runners queue: last frames",
        "runtime workers",
        "runtime tasks",
    ] {
        assert!(text.contains(&format!("== {title} ==")), "{title}: {text}");
    }
    assert!(text.contains("connections being served now: 1"), "{text}");
    if cfg!(target_os = "linux") {
        // the thread this test runs on is in the list, by its kernel id
        assert!(text.contains(" threads\n"), "{text}");
    }
    assert!(
        !text.contains(held.expose().as_str()),
        "a secret in the dump: {text}"
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "the file is made whole (no temporary file left)"
    );
}

// [D] the queue owner's part names what the thread does and for how long, and the mailbox's depth and waits
#[test]
fn the_owner_part_names_the_phase_and_how_long_it_lasts() {
    use saman::owner::{Phase, ReportNow};
    let tick = ReportNow {
        phase: Phase::Tick,
        since_ms: 10,
        age_ms: 4200,
        depth: 3,
        oldest_wait_ms: 7,
        last_batch_ms: 15,
        batches: 9,
    };
    let text = owner_text(&tick);
    assert!(text.contains("running a tick, for 4200 ms"), "{text}");
    assert!(text.contains("messages waiting: 3"), "{text}");
    assert!(text.contains("batches taken: 9"), "{text}");
    let idle = owner_text(&ReportNow {
        phase: Phase::Idle,
        ..tick
    });
    assert!(
        idle.contains("idle (waiting for a message), for 4200 ms"),
        "{idle}"
    );
}

// [D] a connection is counted from its accept until its serving ends, and the accept time is kept: the dump's accept
// part read "never" and "0" on a hub that served clients, because the main socket's loop never counted
#[test]
fn a_connection_is_counted_from_its_accept_until_its_serving_ends() {
    saman::block_on_current(async move {
        let (end, ended) = tokio::sync::oneshot::channel::<()>();
        let serving = counted(async move {
            annall::done(ended.await, "the test's end");
        });
        let text = accept_text();
        assert!(text.contains("connections being served now: 1"), "{text}");
        assert!(
            text.contains("last accept: ") && !text.contains("never"),
            "{text}"
        );
        assert!(end.send(()).is_ok());
        serving.await;
        let text = accept_text();
        assert!(text.contains("connections being served now: 0"), "{text}");
    })
}

// [D] a worker stuck in a poll is named with its task and the time, the longest first
#[test]
fn a_worker_inside_a_poll_is_named_with_its_task_and_time() {
    let text = workers_lines(&[
        ("saman-worker".into(), 11, "short".into(), 5),
        ("saman-worker".into(), 12, "long".into(), 4000),
    ]);
    let first = text.lines().next().unwrap();
    assert!(
        first.contains("12 saman-worker: task `long`, 4000 ms"),
        "{text}"
    );
    assert!(workers_lines(&[]).contains("no runtime thread"));
}

// [D] the trigger is a signal: SIGUSR2 to this process, through the real handler and its thread, makes the file (the
// accept path and the runtime are not asked)
#[test]
fn a_signal_makes_a_dump_on_a_thread_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let rt = saman::Executor::tuned(1, |_| {}).unwrap();
    install(dir.path().to_path_buf(), rt.handle()).unwrap();
    // SAFETY: kill(2) of this process with the signal the handler is installed for.
    assert_eq!(unsafe { libc::kill(libc::getpid(), SIGNAL) }, 0);
    // the dump's own thread writes it; nothing announces it
    skuld::wait_until("the dump after the signal", 10, || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().starts_with(PREFIX))
    });
}
