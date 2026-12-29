use super::*;
use std::io::{BufRead as _, Write as _};

#[test]
fn a_row_past_its_bound_fails_alone_with_what_it_had_done() {
    saman::entry(|b| {
        let marks = tempfile::tempdir().unwrap();
        let up = marks.path().join("up");
        // the second repeat ends the row: the first one has ended by then
        let script = format!("test -e x && touch {}; touch x", up.display());
        let e = cut_row(
            b,
            1,
            &format!(
                "{{\"do\": \"measure\", \"name\": \"m\", \"repeat\": 1000, \"steps\": [\
                 {{\"do\": \"run\", \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"{script}\"], \"expect_code\": 0}}]}}"
            ),
            up,
        );
        assert!(
            e.contains("step 2 (measure)")
                && e.contains("bound of 1 s ran out in m after ")
                && e.contains(" of 1000 repeats, ")
                && e.contains(" ms each on average"),
            "{e}"
        );
    })
    .unwrap();
}

/// The failure of the row with the STEPS (JSON lines after a `root`) and a `bound_s` of BOUND_S. The test holds the row's
/// clock: the bound runs out when the steps have made the file UP, never by the speed of the machine.
fn cut_row(b: &saman::Blocking, bound_s: u64, steps: &str, up: PathBuf) -> String {
    let text = format!(
        "{{\"scenario\": \"t/cut\", \"bound_s\": {bound_s}}}\n{{\"do\": \"root\"}}\n{steps}\n"
    );
    let s = crate::scenario::parse(&text).unwrap();
    let (cfg, mut perf) = (no_hub(), Vec::new());
    let mut r = Runner::new(&cfg, &s, &mut perf);
    // no real time ends this row: a script that never makes UP meets the run's own window
    hub::row_waits_until(stund::real::instant() + Duration::from_secs(600));
    hub::row_ends_when(move || saman::entry(|b| eitri::fs::metadata(b, &up).is_ok()).unwrap());
    let e = r.scenario(b, &s).unwrap_err();
    r.end(b);
    drop(r);
    assert!(perf.is_empty(), "a measure cut short records nothing");
    e
}

fn no_hub() -> Config {
    Config {
        hub_bin: PathBuf::from("/nonexistent"),
        scenarios: PathBuf::from("/nonexistent"),
        evidence: PathBuf::from("/nonexistent"),
        watch: None,
    }
}

/// The bound ends a step in the middle of a repeat: the failure has the repeats that were done and what the step says.
#[test]
fn a_measure_that_the_bound_cuts_inside_a_step_says_its_repeats() {
    saman::entry(|b| {
        let marks = tempfile::tempdir().unwrap();
        let measure = |b: &saman::Blocking, script: &str, up: PathBuf| {
            let script = script.replace("UP", &up.display().to_string());
            let steps = format!(
                "{{\"do\": \"measure\", \"name\": \"m\", \"repeat\": 9, \"steps\": [{{\"do\": \"run\", \
                 \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"{script}\"], \"expect_code\": 0}}]}}"
            );
            cut_row(b, 2, &steps, up)
        };
        let e = measure(
            b,
            "test -e x && { touch UP; exec sleep 60; }; touch x",
            marks.path().join("second"),
        );
        assert!(
            e.contains("bound of 2 s ran out in m after 1 of 9 repeats, ")
                && e.contains(" ms each on average")
                && e.contains("in run (m): /bin/sh -c test -e x"),
            "{e}"
        );
        let e = measure(b, "touch UP; exec sleep 60", marks.path().join("first"));
        assert!(
            e.contains("bound of 2 s ran out in m after 0 of 9 repeats"),
            "{e}"
        );
    })
    .unwrap();
}

/// The bound ends a try of a `retry_ms` step: the failure still says why the try before it was not good.
#[test]
fn a_retry_that_the_bound_cuts_says_why_it_tried_again() {
    saman::entry(|b| {
        let marks = tempfile::tempdir().unwrap();
        let up = marks.path().join("up");
        let script = format!(
            "test -e x && {{ touch {}; exec tail -f /dev/null; }}; touch x; exit 3",
            up.display()
        );
        let steps = format!(
            "{{\"do\": \"run\", \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"{script}\"], \
             \"retry_ms\": 60000, \"expect_code\": 0}}"
        );
        let e = cut_row(b, 2, &steps, up);
        assert!(
            e.contains("bound of 2 s ran out") && e.contains("exit code Some(3), wanted 0"),
            "{e}"
        );
    })
    .unwrap();
}

/// The bound ends a poll that waits for its next reply: the failure still has the last reply that did not match.
#[test]
fn a_poll_that_the_bound_cuts_has_its_last_reply() {
    saman::entry(|b| {
        let s = crate::scenario::parse(
            "{\"scenario\": \"t/poll\", \"bound_s\": 2}\n\
             {\"do\": \"poll\", \"conn\": \"c\", \"json\": {\"id\": 1}, \"expect\": {\"id\": 1, \"result\": \"new\"}, \
              \"within_ms\": 1900, \"every_ms\": 10}\n",
        )
        .unwrap();
        let (cfg, mut perf) = (no_hub(), Vec::new());
        let mut r = Runner::new(&cfg, &s, &mut perf);
        // the row's time ends before the poll's own window
        hub::row_waits_until(stund::real::instant() + Duration::from_millis(500));
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        r.conns.insert("c".into(), Conn::from_stream(ours).unwrap());
        // one reply, and then none: the second request waits until the row's time is over
        theirs
            .write_all(b"{\"id\": 1, \"result\": \"old\"}\n")
            .unwrap();
        let e = r.scenario(b, &s).unwrap_err();
        r.end(b);
        assert!(
            e.contains("bound of 2 s ran out") && e.contains("\"result\":\"old\""),
            "{e}"
        );
    })
    .unwrap();
}

/// A row that the bound cut still asks its `on_failure` questions and waits for the answers: the last part of the bound is
/// for them.
#[test]
fn a_row_that_the_bound_cut_still_gets_its_answers() {
    saman::entry(|b| {
        let s = crate::scenario::parse(
            "{\"scenario\": \"t/asks\", \"bound_s\": 2, \
              \"on_failure\": [{\"conn\": \"c\", \"json\": {\"id\": 90, \"method\": \"status\"}}]}\n\
             {\"do\": \"expect\", \"conn\": \"c\", \"json\": {\"id\": 1}, \"within_ms\": 1900}\n",
        )
        .unwrap();
        let (cfg, mut perf) = (no_hub(), Vec::new());
        let mut r = Runner::new(&cfg, &s, &mut perf);
        hub::row_waits_until(stund::real::instant() + Duration::from_millis(300));
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        r.conns.insert("c".into(), Conn::from_stream(ours).unwrap());
        let peer = saman::spawn_thread("test:peer", move |_b| {
            let mut line = String::new();
            std::io::BufReader::new(theirs.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            // the answer takes the peer a moment
            stund::sleep_blocking(Duration::from_millis(100));
            theirs
                .write_all(b"{\"id\": 90, \"result\": \"it hangs\"}\n")
                .unwrap();
            line
        })
        .unwrap();
        let e = r.scenario(b, &s).unwrap_err();
        r.end(b);
        assert!(saman::join(b, peer).unwrap().contains("\"id\":90"));
        assert!(e.contains("status answered: {\"id\":90"), "{e}");
    })
    .unwrap();
}

#[test]
fn a_root_variable_before_any_root_or_hub_fails_the_row() {
    saman::entry(|b| {
        // `$ROOT` names a root, which exists once a `root` or a `start` step made it: before that it would stay
        // literal, and a step that writes there makes a directory called `$ROOT` in the working directory
        let cfg = Config {
            hub_bin: PathBuf::from("/nonexistent"),
            scenarios: PathBuf::from("/nonexistent"),
            evidence: PathBuf::from("/nonexistent"),
            watch: None,
        };
        let early = crate::scenario::parse(
            "{\"scenario\": \"t/early\"}\n\
             {\"do\": \"run\", \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"exit 0\", \"x\", \"$ROOT/a\"], \"expect_code\": 0}\n",
        )
        .unwrap();
        let e = run_scenario(b, &cfg, &early, &mut Vec::new()).unwrap_err();
        assert!(
            e.contains("step 1 (run)") && e.contains("$ROOT") && e.contains("`root` or `start`"),
            "{e}"
        );
        let after = crate::scenario::parse(
            "{\"scenario\": \"t/after\"}\n{\"do\": \"root\"}\n\
             {\"do\": \"run\", \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"exit 0\", \"x\", \"$ROOT/a\"], \"expect_code\": 0}\n",
        )
        .unwrap();
        run_scenario(b, &cfg, &after, &mut Vec::new()).unwrap();
    })
    .unwrap();
}

#[test]
fn the_root_is_its_own_true_name() {
    saman::entry(|b| {
        let r = Root::new(b).unwrap();
        assert_eq!(eitri::fs::canonicalize(b, r.path()).unwrap(), r.path());
    })
    .unwrap();
}

#[test]
fn procargs2_splits_argv_from_the_environment() {
    let mut buf = 2i32.to_ne_bytes().to_vec();
    buf.extend_from_slice(b"/bin/x\0\0\0\0x\0--flag\0A=1\0B=2\0\0junk\0");
    let (argv, env) = split_procargs2(&buf).unwrap();
    assert_eq!(argv, ["x", "--flag"]);
    assert_eq!(env, ["A=1", "B=2"]);
    assert!(split_procargs2(&buf[..3]).is_err(), "no argc");
    let mut short = 3i32.to_ne_bytes().to_vec();
    short.extend_from_slice(b"/bin/x\0x\0");
    assert!(
        split_procargs2(&short).is_err(),
        "fewer arguments than argc"
    );
}

#[test]
fn this_process_shows_its_argv_and_environment() {
    saman::entry(|b| {
        let argv = proc_strings(b, std::process::id(), false).unwrap();
        let me = std::env::args().next().unwrap();
        assert_eq!(argv.first(), Some(&me));
        let env = proc_strings(b, std::process::id(), true).unwrap();
        let path = stig::var("PATH").unwrap();
        assert!(env.contains(&format!("PATH={path}")), "{env:?}");
    })
    .unwrap();
}

/// `refused` fails on a dumpable process (this one): its environment reads without `CAP_SYS_PTRACE`.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn a_dumpable_process_is_not_refused() {
    saman::entry(|b| {
        let e = environ_refused(b, std::process::id()).unwrap_err();
        assert!(e.contains("is dumpable"), "{e}");
    })
    .unwrap();
}

/// A failure that names a silent hub says what its threads wait on and how busy the machine is.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn the_wait_report_names_the_threads_and_the_load() {
    saman::entry(|b| {
        let r = proc_waits(b, std::process::id());
        assert!(r.contains("load average: "), "{r}");
        assert!(r.contains("  thread ") && r.contains(" wchan "), "{r}");
    })
    .unwrap();
}
