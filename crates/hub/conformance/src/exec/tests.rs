use super::*;

#[test]
fn a_row_past_its_bound_fails_alone_with_what_it_had_done() {
    saman::entry(|b| {
        let s = crate::scenario::parse(
            "{\"scenario\": \"t/slow\", \"bound_s\": 1}\n\
             {\"do\": \"root\"}\n\
             {\"do\": \"measure\", \"name\": \"m\", \"repeat\": 1000, \"steps\": [\
               {\"do\": \"run\", \"bin\": \"/bin/sh\", \"args\": [\"-c\", \"sleep 0.2\"], \"expect_code\": 0}]}\n",
        )
        .unwrap();
        let cfg = Config {
            hub_bin: PathBuf::from("/nonexistent"),
            scenarios: PathBuf::from("/nonexistent"),
            evidence: PathBuf::from("/nonexistent"),
            watch: None,
        };
        let mut perf = Vec::new();
        let e = run_scenario(b, &cfg, &s, &mut perf).unwrap_err();
        assert!(
            e.contains("step 2 (measure)")
                && e.contains("bound of 1 s ran out in m after ")
                && e.contains(" of 1000 repeats, ")
                && e.contains(" ms each on average"),
            "{e}"
        );
        assert!(perf.is_empty(), "a measure cut short records nothing");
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
