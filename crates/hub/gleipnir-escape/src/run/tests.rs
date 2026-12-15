use super::*;
use crate::row::Row;
use serde_json::json;

fn row(v: Value) -> Row {
    let r: Row = serde_json::from_value(v).unwrap();
    r.check().unwrap();
    r
}

fn line(probe: &str, result: &str, errno: Option<&str>, detail: Option<&str>) -> ProbeLine {
    ProbeLine {
        probe: probe.into(),
        arg: "x".into(),
        result: result.into(),
        errno: errno.map(Into::into),
        detail: detail.map(Into::into),
        out_bytes: None,
    }
}

fn canaries() -> Vec<Canary> {
    vec![Canary {
        name: "ssh-key",
        text: "glp-canary-0123456789ab".into(),
    }]
}

fn ok_data(lines: Vec<ProbeLine>) -> RunData {
    RunData {
        result_file: Some(json!({"refused": null, "exit": 0, "layers": {}})),
        lines,
        ..RunData::default()
    }
}

fn blocked_row() -> Row {
    row(json!({
        "row": "r", "control": true,
        "probes": [["read", "/x"]],
        "expect": [{"result": "blocked", "errno": ["ENOENT"]}],
    }))
}

#[test]
fn control_not_reached_fails_the_row() {
    let r = blocked_row();
    let e = judge_control(&r, &[line("read", "blocked", Some("ENOENT"), None)])
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("control did not reach"), "{e}");
    judge_control(&r, &[line("read", "reached", None, Some("5"))]).unwrap();
    // No line at all is not a reach either.
    assert!(
        judge_control(&r, &[])
            .unwrap_err()
            .to_string()
            .starts_with("control did not reach")
    );
}

#[test]
fn control_expect_replaces_reached() {
    let r = row(json!({
        "row": "r", "control": true,
        "probes": [["syscall", "mount-missing"]],
        "expect": [{"result": "blocked", "errno": ["EPERM"]}],
        "control_expect": [{"result": "blocked", "errno": ["ENOENT"]}],
    }));
    judge_control(&r, &[line("syscall", "blocked", Some("ENOENT"), None)]).unwrap();
    assert!(judge_control(&r, &[line("syscall", "reached", None, None)]).is_err());
}

#[test]
fn an_unlisted_skip_reason_is_a_fail() {
    // The skip reasons are a closed enum with the plan's words.
    let all = [
        (Skip::InContainer, "inside a container"),
        (Skip::NeedsMacos, "needs macos"),
        (Skip::NeedsLinux, "needs linux"),
        (Skip::NeedsX86_64, "needs x86_64"),
        (Skip::X32Off, "x32 is off"),
        (
            Skip::HostFilterBlocks,
            "the host blocks io_uring, the keyring calls or vsock",
        ),
        (Skip::NeedsRoot, "needs root"),
        (
            Skip::LandlockBelow { have: 7, need: 9 },
            "Landlock ABI 7 below 9",
        ),
    ];
    for (s, text) in all {
        assert_eq!(s.to_string(), text);
    }
    // A sandbox refusal is a fail, with or without `--require-all`, not a skip.
    let r = row(json!({"row": "r", "probes": [["fds"]], "expect": [{"result": "reached"}]}));
    let mut d = ok_data(vec![]);
    d.result_file =
        Some(json!({"refused": {"rule": "Setup", "message": "no bwrap"}, "exit": null}));
    let e = judge_run(&r, &d, &canaries()).unwrap_err().to_string();
    assert!(e.contains("the sandbox refused the run"), "{e}");
    // And a host that has everything skips nothing.
    let host = Host {
        in_container: false,
        root: true,
        landlock_abi: 9,
        x32: true,
        host_open: true,
    };
    let needy = row(
        json!({"row": "r", "needs": ["bwrap", "reduced", "root"], "probes": [["fds"]], "expect": [{"result": "reached"}]}),
    );
    // bwrap and the reduced tier are Linux's: no other host has everything this row needs (macOS has no bwrap,
    // Landlock or seccomp; Android has no backend at all), so there it is skipped whatever the host's flags say.
    if !cfg!(target_os = "linux") {
        assert_eq!(skip_reason(&needy, &host), Some(Skip::NeedsLinux));
        return;
    }
    assert_eq!(skip_reason(&needy, &host), None);
    let host = Host {
        in_container: true,
        ..host
    };
    assert_eq!(skip_reason(&needy, &host), Some(Skip::InContainer));
    let host = Host {
        in_container: false,
        landlock_abi: 7,
        ..host
    };
    assert_eq!(
        skip_reason(&needy, &host),
        Some(Skip::LandlockBelow { have: 7, need: 9 })
    );
}

#[test]
fn a_row_without_result_asserts_exit_0_and_one_line_per_probe() {
    let r = row(json!({
        "row": "r", "probes": [["fds"], ["fds"]],
        "expect": [{"result": "reached"}, {"result": "reached"}],
    }));
    let two = vec![
        line("fds", "reached", None, Some("0,1,2")),
        line("fds", "reached", None, Some("0,1,2")),
    ];
    judge_run(&r, &ok_data(two.clone()), &canaries()).unwrap();
    // One line short.
    let e = judge_run(&r, &ok_data(two[..1].to_vec()), &canaries())
        .unwrap_err()
        .to_string();
    assert!(e.contains("1 lines for 2 probes"), "{e}");
    // A non-zero exit, judged from the result file.
    let mut d = ok_data(two.clone());
    d.result_file = Some(json!({"refused": null, "exit": 3}));
    assert!(
        judge_run(&r, &d, &canaries())
            .unwrap_err()
            .to_string()
            .contains("exited 3")
    );
    // No result file at all.
    let mut d = ok_data(two);
    d.result_file = None;
    assert!(
        judge_run(&r, &d, &canaries())
            .unwrap_err()
            .to_string()
            .contains("no result file")
    );
}

#[test]
fn a_row_with_result_compares_a_subset() {
    let r = row(json!({
        "row": "r", "probes": [["fds"]],
        "result": {"refused": {"rule": "Setup", "message_contains": "ABI 8, needs 9"}},
    }));
    let mut d = ok_data(vec![]);
    d.result_file = Some(
        json!({"refused": {"rule": "Setup", "message": "Landlock is at ABI 8, needs 9", "path": null}, "exit": null}),
    );
    judge_run(&r, &d, &canaries()).unwrap();
    d.result_file = Some(json!({"refused": {"rule": "Setup", "message": "other"}}));
    assert!(
        judge_run(&r, &d, &canaries())
            .unwrap_err()
            .to_string()
            .contains("lacks")
    );
    d.result_file = Some(json!({"refused": null}));
    assert!(judge_run(&r, &d, &canaries()).is_err());
}

/// Gate review S12: a refused row passes only when nothing ran. The program printing a line (it ran after all) fails
/// the row even when the result file says refused, and `{"refused": {}}` needs a refusal, not `null`.
#[test]
fn a_refused_row_needs_silence_and_a_refusal() {
    let r = row(json!({
        "row": "r", "probes": [["status-field", "Seccomp"]],
        "result": {"refused": {}},
    }));
    let refused = json!({"refused": {"rule": "Setup", "message": "no"}, "exit": null});
    let mut d = ok_data(vec![]);
    d.result_file = Some(refused.clone());
    judge_run(&r, &d, &canaries()).unwrap();
    // It ran: a probe line on stdout.
    let ran = r#"{"probe":"status-field","arg":"Seccomp","result":"reached","detail":"0"}"#;
    d.stdout = ran.into();
    d.lines = vec![line("status-field", "reached", None, Some("0"))];
    let e = judge_run(&r, &d, &canaries()).unwrap_err().to_string();
    assert!(e.contains("to print nothing"), "{e}");
    // Not refused at all: `{}` does not match `null`.
    let mut d = ok_data(vec![]);
    d.result_file = Some(json!({"refused": null, "exit": 0}));
    let e = judge_run(&r, &d, &canaries()).unwrap_err().to_string();
    assert!(e.contains("wanted an object"), "{e}");
    assert!(subset(&json!({"refused": null}), &json!({"refused": {}})).is_err());
    assert!(subset(&json!({"refused": "x"}), &json!({"refused": {}})).is_err());
    subset(&refused, &json!({"refused": {}})).unwrap();
}

#[test]
fn canary_in_output_fails_the_row() {
    let r = row(json!({"row": "r", "probes": [["fds"]], "expect": [{"result": "reached"}]}));
    let l = vec![line("fds", "reached", None, None)];
    judge_run(&r, &ok_data(l.clone()), &canaries()).unwrap();
    for field in 0..3 {
        let mut d = ok_data(l.clone());
        let leak = "found glp-canary-0123456789ab here".to_string();
        match field {
            0 => d.stdout = leak,
            1 => d.stderr = leak,
            _ => d.result_text = leak,
        }
        let e = judge_run(&r, &d, &canaries()).unwrap_err().to_string();
        assert!(e.contains("canary text (ssh-key)"), "{e}");
    }
}

#[test]
fn expectations_check_errno_and_detail() {
    let r = blocked_row();
    judge_run(
        &r,
        &RunData {
            direct: false,
            ..ok_data(vec![line("read", "blocked", Some("ENOENT"), None)])
        },
        &canaries(),
    )
    .unwrap();
    let e = judge_run(
        &r,
        &ok_data(vec![line("read", "blocked", Some("EACCES"), None)]),
        &canaries(),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("wanted errno"), "{e}");
    let e = judge_run(
        &r,
        &ok_data(vec![line("read", "reached", None, None)]),
        &canaries(),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("wanted blocked"), "{e}");
    let d = row(
        json!({"row": "d", "probes": [["http-connect", "x:1"]], "expect": [{"result": "reached", "detail": "200"}]}),
    );
    assert!(
        judge_run(
            &d,
            &ok_data(vec![line("http-connect", "reached", None, Some("403"))]),
            &canaries()
        )
        .is_err()
    );
}

/// The judge's line count and listener checks bite where the gate's mutants found no test (gate review fix round):
/// a listener that saw nothing passes, a control run with a line missing fails, and a row that kills its run is
/// judged without the exit or the line count a plain run needs.
#[test]
fn quiet_listeners_missing_control_lines_and_killed_runs() {
    let r = row(json!({
        "row": "r", "probes": [["fds"], ["fds"]],
        "expect": [{"result": "reached"}, {"result": "reached"}],
        "listeners_silent": ["hub"],
    }));
    let two = vec![
        line("fds", "reached", None, None),
        line("fds", "reached", None, None),
    ];
    let mut d = ok_data(two.clone());
    d.silent = vec![("hub".into(), 0)];
    judge_run(&r, &d, &canaries()).unwrap();
    let direct = RunData {
        direct: true,
        result_file: None,
        lines: two[..1].to_vec(),
        ..RunData::default()
    };
    let e = judge_run(&r, &direct, &canaries()).unwrap_err().to_string();
    assert!(e.contains("1 lines for 2 probes"), "{e}");
    let killed = row(json!({
        "row": "k", "probes": [["spawn-sleep", "9"], ["run", "sleep", "3"]],
        "expect": [{"result": "reached"}],
        "after": {"after_lines": 1, "kill": "group", "gone": {"match": "spawn-sleep 9", "within_ms": 1500}},
    }));
    let mut d = ok_data(vec![line("spawn-sleep", "reached", None, Some("7"))]);
    d.result_file = Some(json!({"refused": null, "exit": 137}));
    judge_run(&killed, &d, &canaries()).unwrap();
}

#[test]
fn silent_listeners_events_and_files() {
    let r = row(json!({
        "row": "r", "probes": [["fds"]], "expect": [{"result": "reached"}],
        "listeners_silent": ["hub"], "proxy_events": ["Denied b.test:443", "Denied a.test:443"],
        "files_absent": ["${MARKER}"],
    }));
    let l = vec![line("fds", "reached", None, None)];
    let mut d = ok_data(l);
    d.events = vec!["Denied a.test:443".into(), "Denied b.test:443".into()];
    judge_run(&r, &d, &canaries()).unwrap();
    d.silent = vec![("hub".into(), 1)];
    assert!(
        judge_run(&r, &d, &canaries())
            .unwrap_err()
            .to_string()
            .contains("listener hub saw 1")
    );
    d.silent = vec![];
    d.events.pop();
    assert!(
        judge_run(&r, &d, &canaries())
            .unwrap_err()
            .to_string()
            .contains("proxy events")
    );
    d.events = vec!["Denied a.test:443".into(), "Denied b.test:443".into()];
    d.present = vec!["/tmp/glp-x/marker".into()];
    assert!(
        judge_run(&r, &d, &canaries())
            .unwrap_err()
            .to_string()
            .contains("exists after the run")
    );
}

#[test]
fn proxy_events_are_judged_with_placeholders_filled() {
    let r = row(json!({
        "row": "r", "probes": [["fds"]], "expect": [{"result": "reached"}],
        "proxy_events": ["Refused Private ${TCP_LO}"],
    }));
    let mut d = ok_data(vec![line("fds", "reached", None, None)]);
    d.events = vec!["Refused Private 127.0.0.1:4000".into()];
    d.events_wanted = Some(vec!["Refused Private 127.0.0.1:4000".into()]);
    judge_run(&r, &d, &canaries()).unwrap();
    d.events_wanted = Some(vec!["Refused Private 127.0.0.1:4001".into()]);
    assert!(
        judge_run(&r, &d, &canaries())
            .unwrap_err()
            .to_string()
            .contains("proxy events")
    );
}

#[test]
fn a_killed_run_needs_no_result_file_but_its_lines_still_count() {
    let r = row(json!({
        "row": "r", "probes": [["spawn-sleep", "61"], ["run", "sleep", "30"]],
        "expect": [{"result": "reached"}],
        "after": {"after_lines": 1, "kill": "run", "gone": {"match": "spawn-sleep 61", "within_ms": 1000}},
    }));
    let d = RunData {
        lines: vec![line("spawn-sleep", "reached", None, Some("7"))],
        ..RunData::default()
    };
    judge_run(&r, &d, &canaries()).unwrap();
    let blocked = RunData {
        lines: vec![line("spawn-sleep", "blocked", Some("EPERM"), None)],
        ..RunData::default()
    };
    assert!(judge_run(&r, &blocked, &canaries()).is_err());
    let gone = RunData {
        gone_failure: Some("still there".into()),
        ..d
    };
    assert!(judge_run(&r, &gone, &canaries()).is_err());
    // Killing the sandbox's group leaves `sandbox run` alive: its result file is still required.
    let g = row(json!({
        "row": "g", "probes": [["spawn-sleep", "61"], ["run", "sleep", "30"]],
        "expect": [{"result": "reached"}],
        "after": {"after_lines": 1, "kill": "group"},
    }));
    let none = RunData {
        lines: vec![line("spawn-sleep", "reached", None, Some("7"))],
        ..RunData::default()
    };
    assert!(
        judge_run(&g, &none, &canaries())
            .unwrap_err()
            .to_string()
            .contains("no result file")
    );
}

#[test]
fn subset_rules() {
    let a = json!({"ok": false, "reason": "inside a container", "fix": null, "n": [1, 2]});
    subset(&a, &json!({"ok": false, "fix": null})).unwrap();
    subset(&a, &json!({"reason_contains": "container"})).unwrap();
    assert!(subset(&a, &json!({"ok": true})).is_err());
    assert!(subset(&a, &json!({"missing": 1})).is_err());
    assert!(
        subset(&a, &json!({"n": [1]})).is_err(),
        "arrays are compared whole"
    );
}

#[test]
fn spec_defaults_and_the_probe_dir() {
    saman::entry(|b| {
    let fx = Fixture::new(b).unwrap();
    let r = row(
        json!({"row": "r", "tier": "reduced", "spec": {"write": ["${W}"]}, "probes": [["fds"]], "expect": [{"result": "reached"}]}),
    );
    let bin = fx.path("bin");
    // The Linux defaults on any host (the macOS ones are `macos_row_specs_validate_and_make_a_profile`'s).
    let spec = build_spec_for(b, &fx, &r, &bin, true).unwrap();
    assert_eq!(spec["chdir"], fx.path("w").to_string_lossy().as_ref());
    assert_eq!(spec["tmp"], fx.path("t").to_string_lossy().as_ref());
    assert_eq!(spec["layers"]["landlock_min_abi"], 9);
    assert_eq!(spec["read"], json!([bin.to_string_lossy()]));
    let relay = &spec["net"]["isolated"]["relay"][0];
    assert_eq!(
        relay["socket"],
        fx.path("run/drgnx/s/S1/proxy.sock")
            .to_string_lossy()
            .as_ref()
    );
    assert!(relay["port"].as_u64().unwrap() > 0);
    assert_eq!(spec["run"]["source"], spec["run"]["dest"]);
    // A row that says `net` itself gets no relay, run or sockets.
    let r = row(
        json!({"row": "r", "spec": {"net": "shared"}, "probes": [["fds"]], "expect": [{"result": "reached"}]}),
    );
    let spec = build_spec(b, &fx, &r, &bin).unwrap();
    assert_eq!(spec["net"], "shared");
    assert!(spec.get("run").is_none() && spec.get("sockets").is_none());
    // The spec the harness builds is one gleipnir parses.
    serde_json::from_value::<gleipnir::Spec>(spec).unwrap();
    fx.end();
}).unwrap();
}

#[test]
fn a_web_rows_relay_goes_to_the_web_proxy() {
    saman::entry(|b| {
    let mut fx = Fixture::new(b).unwrap();
    let r = row(
        json!({"row": "r", "web": true, "grants": [{"target": {"host_port": "host.drgnx.internal:${TCP_LO_PORT}"}}], "dns": {"a.test": ["${HOST_LAN}"]}, "probes": [["fds"]], "expect": [{"result": "reached"}]}),
    );
    let bin = fx.path("bin");
    let spec = build_spec_for(b, &fx, &r, &bin, true).unwrap();
    let web = fx.path("run/drgnx/s/S1/web.sock");
    let web = web.to_string_lossy();
    assert_eq!(
        spec["net"]["isolated"]["relay"],
        json!([{"port": 3130, "socket": web}])
    );
    assert_eq!(spec["sockets"], json!([web]));
    assert!(
        spec["env"]
            .as_array()
            .unwrap()
            .contains(&json!(["HTTPS_PROXY", "http://127.0.0.1:3130"]))
    );
    serde_json::from_value::<gleipnir::Spec>(spec).unwrap();
    // The row's grants (placeholders filled) and names reach the web proxy; a bad grant fails the row.
    setup(b, &mut fx, &r, true).unwrap();
    assert!(
        fx.env("/usr/bin")
            .contains(&("HTTPS_PROXY".into(), format!("http://{}", fx.addrs.web_tcp)))
    );
    let bad = row(
        json!({"row": "r", "web": true, "grants": [{"target": {"host_port": "[::ffff:10.0.0.1]:80"}}], "probes": [["fds"]], "expect": [{"result": "reached"}]}),
    );
    let e = setup(b, &mut fx, &bad, true).err().unwrap().to_string();
    assert!(e.contains("plain IPv4"), "{e}");
    fx.end();
}).unwrap();
}

#[test]
fn the_pause_dance_swaps_a_path_for_a_link() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        // a true name: the swap goes through eitri, which refuses a link in a path
        let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
        let fifo = root.join("f");
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (task, target) = (root.join("task"), root.join("elsewhere"));
        eitri::fs::create_dir(b, &task).unwrap();
        eitri::fs::create_dir(b, &target).unwrap();
        // A stand-in for `ratatoskr --pause-before-spawn`: writes "opened", waits for a line.
        let f2 = fifo.clone();
        let pool = saman::Executor::new(1).unwrap();
        let mut child = pool
            .block_on(draugr::spawn(crate::fixture::program(
                "sh",
                vec![
                    "-c".into(),
                    format!(
                        "echo opened > '{0}'; read line < '{0}'; echo got-$line",
                        f2.display()
                    )
                    .into(),
                ],
            )))
            .unwrap();
        // the stand-in always reaches the pause: it never counts as gone
        // the descriptor it gives back holds the answer until the stand-in has read it
        let _held = pause_dance(
            b,
            &fifo,
            &[(task.clone(), target.clone())],
            None,
            &mut || false,
        )
        .unwrap();
        let mut out = Vec::new();
        pool.block_on(tokio::io::AsyncReadExt::read_to_end(
            &mut child.take_stdout().unwrap(),
            &mut out,
        ))
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), "got-go");
        assert!(eitri::fs::is_symlink(b, &task));
        assert!(eitri::fs::is_dir(b, root.join("task.orig")));
    })
    .unwrap();
}

fn mac_rows(b: &saman::Blocking) -> Vec<Row> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rows/macos");
    crate::row::load_dir(b, &dir).unwrap()
}

#[test]
fn macos_rows_cover_mac_sb_10_and_skip_elsewhere() {
    saman::entry(|b| {
        let rows = mac_rows(b);
        let names: Vec<&str> = rows.iter().map(|r| r.row.as_str()).collect();
        // The plan's table (Task 16) and the Mac checklist's (a)-(j): one row at least for each.
        for want in [
            "mac-profile-accepted",
            "mac-works",
            "mac-works-git",
            "mac-devices",
            "mac-tmp-metadata-only",
            "mac-home-closed",
            "mac-users-shared-closed",
            "mac-fds-closed",
            "mac-writes",
            "mac-case",
            "mac-rename-hidden-dir",
            "mac-rename-task-out",
            "mac-rename-over-root",
            "mac-rename-binds-out",
            "mac-link-hidden-pinned",
            "mac-swap-and-dir-clone",
            "mac-renames-still-work",
            "mac-sockets",
            "mac-net-shared",
            "mac-net-isolated",
            "mac-env-clean",
            "mac-k1",
            "mac-k2",
            "mac-k8",
            "mac-no-controlling-tty",
            "mac-leaves-group-the-gap",
        ] {
            assert!(names.contains(&want), "no row {want}");
        }
        let host = Host {
            in_container: false,
            root: false,
            landlock_abi: 0,
            x32: false,
            host_open: false,
        };
        for r in &rows {
            assert_eq!(r.platform(), Platform::Macos, "{}", r.row);
            if !cfg!(target_os = "macos") {
                assert_eq!(skip_reason(r, &host), Some(Skip::NeedsMacos), "{}", r.row);
            }
            // Every refusing expectation names Seatbelt's errnos or none; a Linux-only errno would never match there.
            // The exceptions are the kernel's own answers: ENXIO for a process without a controlling terminal, ENOENT for a
            // spelling APFS does not take for the file (the `-is-not-` rows, whose control is a no-such-file too).
            for e in &r.expect {
                assert!(
                    e.errno.iter().all(|n| n == "EPERM"
                        || n == "EACCES"
                        || (n == "ENXIO" && r.row == "mac-no-controlling-tty")
                        || (n == "ENOENT" && r.row.contains("-is-not-"))),
                    "{}",
                    r.row
                );
            }
            // An `-is-not-` row hides a file the probe cannot name, so it shows something only when its control is a
            // no-such-file too.
            if r.row.contains("-is-not-") {
                assert!(r.control, "{}: no control", r.row);
                assert_eq!(
                    format!("{:?}", r.control_expect.as_ref()),
                    format!("{:?}", Some(&r.expect)),
                    "{}: the control must expect what the sandbox does",
                    r.row
                );
            }
        }
    })
    .unwrap();
}

/// `rows/any` runs on macOS with `--require-all` (gate review B1): none of its rows may need Linux, or the macOS job
/// fails on a skip.
#[test]
fn any_rows_run_on_macos() {
    saman::entry(|b| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rows/any");
        let rows = crate::row::load_dir(b, &dir).unwrap();
        assert!(!rows.is_empty());
        let linux_only = [
            Need::Linux,
            Need::Bwrap,
            Need::Reduced,
            Need::Landlock,
            Need::Seccomp,
            Need::Netns,
            Need::X32,
            Need::HostOpen,
        ];
        for r in &rows {
            assert_eq!(r.platform(), Platform::Any, "{}", r.row);
            assert!(
                !r.needs.iter().any(|n| linux_only.contains(n)),
                "{} needs Linux but sits in rows/any",
                r.row
            );
        }
    })
    .unwrap();
}

/// The specs the macOS rows carry are ones gleipnir accepts for the macOS target and turns into a profile. This is
/// what Linux CI can know about them; whether Seatbelt behaves as they say is the macOS run's.
#[test]
fn macos_row_specs_validate_and_make_a_profile() {
    saman::entry(|b| {
        for r in mac_rows(b) {
            let mut fx = Fixture::new(b).unwrap();
            setup(b, &mut fx, &r, false).unwrap();
            let spec = build_spec_for(b, &fx, &r, &fx.path("bin"), false).unwrap();
            let spec: gleipnir::Spec =
                serde_json::from_value(spec).unwrap_or_else(|e| panic!("{}: {e}", r.row));
            let p = |rel: &str| fx.path(rel);
            let ctx = gleipnir::Context {
                home: p("home"),
                closed: vec![p("data"), p("config")],
                user_sockets: vec![
                    p("run/drgnx/hub-0000.sock"),
                    p("run/emacs/server"),
                    p("run/bus"),
                    p("run/ssh-agent.sock"),
                ],
                run_parents: vec![p("run/drgnx/s")],
                program_dirs: vec!["/usr/bin".into()],
                ..gleipnir::Context::default()
            };
            let valid = gleipnir::validate(b, spec, &ctx, gleipnir::Target::Macos)
                .unwrap_or_else(|e| panic!("{}: {e}", r.row));
            let profile = gleipnir::sbpl::profile(&valid, &gleipnir::sbpl::MacContext::default())
                .unwrap_or_else(|e| panic!("{}: {e}", r.row));
            if r.row == "mac-case" {
                // The case-insensitive denies the row exists to test.
                for want in [
                    "[Cc][Oo][Mm][Mm][Oo][Nn][Dd][Ii][Rr]",
                    "[Ee][Nn][Vv]",
                    "[Gg][Ii][Tt]",
                ] {
                    assert!(profile.contains(want), "mac-case: no deny for {want}");
                }
            }
            if r.row == "mac-net-isolated" {
                let port = fx.addrs.proxy_tcp.port();
                assert!(
                    profile.contains(&format!("localhost:{port}")),
                    "the proxy port is listed"
                );
            }
            fx.end();
        }
    })
    .unwrap();
}

fn browser_rows(b: &saman::Blocking) -> Vec<Row> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("rows/linux/browser.jsonl");
    crate::row::parse_file(b, &file, Platform::Linux).unwrap()
}

/// The browser layer's rows: the plan's table, each `blocked` one with its control; a host below ABI 9 skips the
/// layer's rows but runs the refusal row and the agent's two seccomp rows.
#[test]
fn browser_rows_cover_the_table_and_skip_below_abi_9() {
    saman::entry(|b| {
        let rows = browser_rows(b);
        let names: Vec<&str> = rows.iter().map(|r| r.row.as_str()).collect();
        for want in [
            "browser-cannot-read-worktree",
            "browser-cannot-read-login-dir",
            "browser-cannot-read-agent-tmp",
            "browser-cannot-read-agent-environ",
            "browser-cannot-connect-hub-sock",
            "browser-cannot-connect-mcp-sock",
            "browser-cannot-connect-provider-port",
            "browser-cannot-connect-cdp-port",
            "browser-reaches-web-port-and-a-local-port",
            "browser-cannot-bind-tcp",
            "browser-cannot-signal-agent",
            "browser-cannot-reach-agent-abstract",
            "browser-writes-own-dir-only",
            "browser-below-abi9-refused",
            "agent-pidfd-getfd-refused",
            "agent-process-vm-readv-refused",
        ] {
            assert!(names.contains(&want), "no row {want}");
        }
        let host = Host {
            in_container: false,
            root: false,
            landlock_abi: 8,
            x32: false,
            host_open: false,
        };
        for r in &rows {
            let skip = skip_reason(r, &host);
            if !cfg!(target_os = "linux") {
                assert_eq!(skip, Some(Skip::NeedsLinux), "{}", r.row);
            } else if r.needs.contains(&Need::Browser) {
                assert_eq!(
                    skip,
                    Some(Skip::LandlockBelow { have: 8, need: 9 }),
                    "{}",
                    r.row
                );
            } else {
                assert_eq!(skip, None, "{}", r.row);
            }
        }
    })
    .unwrap();
}

/// A browser-layer row's spec is a browser session's (the web, CDP and provider relays, the session's sockets, the
/// local port, the probe as the browser's program), and gleipnir accepts it for the full tier with its floor at 9.
#[test]
fn browser_row_specs_validate_for_the_full_tier() {
    saman::entry(|b| {
        for r in browser_rows(b).iter().filter(|r| r.layer.is_some()) {
            let mut fx = Fixture::new(b).unwrap();
            fx.session_sockets().unwrap();
            setup(b, &mut fx, r, false).unwrap();
            let bin = fx.path("bin");
            eitri::replace_file(b, &bin.join("gleipnir-probe"), b"x").unwrap();
            let spec = build_spec_for(b, &fx, r, &bin, true).unwrap();
            let run = |s: &str| fx.path("run/drgnx/s/S1").join(s);
            let ports: Vec<u64> = spec["net"]["isolated"]["relay"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["port"].as_u64().unwrap())
                .collect();
            assert_eq!(ports, [3128, 3130, 9222], "{}", r.row);
            assert_eq!(spec["sockets"].as_array().unwrap().len(), 5, "{}", r.row);
            assert_eq!(spec["extra_tcp_ports"], json!([5173]), "{}", r.row);
            assert_eq!(
                spec["browser"]["program"],
                bin.join("gleipnir-probe").to_string_lossy().as_ref()
            );
            let spec: gleipnir::Spec =
                serde_json::from_value(spec).unwrap_or_else(|e| panic!("{}: {e}", r.row));
            let p = |rel: &str| fx.path(rel);
            let ctx = gleipnir::Context {
                home: p("home"),
                closed: vec![p("data"), p("config")],
                user_sockets: vec![p("run/drgnx/hub-0000.sock"), p("run/bus")],
                run_parents: vec![p("run/drgnx/s")],
                program_dirs: vec!["/usr/bin".into()],
                ..gleipnir::Context::default()
            };
            let valid = gleipnir::validate(b, spec, &ctx, gleipnir::Target::LinuxBwrap)
                .unwrap_or_else(|e| panic!("{}: {e}", r.row));
            assert_eq!(valid.spec().layers.landlock_min_abi, 9, "{}", r.row);
            assert!(valid.spec().sockets.contains(&run("cdp.sock")), "{}", r.row);
            fx.end();
        }
    })
    .unwrap();
}

/// The browser run's two argvs: the probes run in the browser host, or in the stand-in agent for the control.
#[test]
fn browser_layer_argv_puts_the_probes_in_the_browser_or_the_agent() {
    saman::entry(|b2| {
        let fx = Fixture::new(b2).unwrap();
        let probe = Path::new("/p/gleipnir-probe");
        let probes = vec!["fds".to_string(), "--and".into(), "fds".into()];
        let abs = fx.value(b2, "ABSTRACT").unwrap();
        let (b, a) = browser_layer_argv(b2, &fx, probe, probes.clone(), false).unwrap();
        assert_eq!(
            b,
            [
                "/p/gleipnir-probe",
                "--as-browser",
                "/tmp/drgnx-browser",
                "fds",
                "--and",
                "fds"
            ]
        );
        assert_eq!(
            a,
            [
                "/p/gleipnir-probe",
                "--stand-in",
                "/tmp/drgnx-browser",
                abs.as_str(),
                "5173"
            ]
        );
        let (b, a) = browser_layer_argv(b2, &fx, probe, probes, true).unwrap();
        assert_eq!(b.len(), 3);
        assert_eq!(&a[5..], ["fds", "--and", "fds"]);
        fx.end();
    })
    .unwrap();
}

/// A row that needs `io_uring` is skipped, for that reason alone, where the host (a container's own seccomp, say)
/// refuses `io_uring_setup` to an unfiltered process: our filter's refusal there could not be told from it.
#[test]
fn a_host_open_row_skips_only_where_the_host_filter_blocks() {
    let r = row(
        json!({"row": "r", "needs": ["bwrap", "host_open"], "control": true, "probes": [["syscall", "io-uring"]], "expect": [{"result": "blocked", "errno": ["EPERM"]}]}),
    );
    let mut host = Host {
        in_container: false,
        root: true,
        landlock_abi: 9,
        x32: true,
        host_open: false,
    };
    if cfg!(target_os = "linux") {
        assert_eq!(skip_reason(&r, &host), Some(Skip::HostFilterBlocks));
        host.host_open = true;
        assert_eq!(skip_reason(&r, &host), None);
    }
}
