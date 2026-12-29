//! The harness against a scripted hub: a tiny hub in this test binary (re-run as `scripted_hub`, started through a
//! wrapper script) that answers `ping` and speaks the challenge and `hello`.

use hmac::{Hmac, KeyInit, Mac};
use runstav::paths;
use serde_json::{Value, json};
use sha2::Sha256;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use stofn::proc::Command;

const CONFORMANCE: &str = env!("CARGO_BIN_EXE_domr");
const HUB_NONCE: &str = "00112233445566778899aabbccddeeff";
const CAP: &str = "abababababababababababababababababababababababababababababababab";

fn hmac_hex(message: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(CAP.as_bytes()).unwrap();
    mac.update(message.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Set by `t/deaf`: the scripted hub takes no further connection.
static DEAF: AtomicBool = AtomicBool::new(false);
/// Passed when the scripted hub's accept queue is full.
static FULL: Barrier = Barrier::new(2);
/// Never passed: the accept loop of a deaf hub waits here.
static NEVER: Barrier = Barrier::new(2);

/// Not a test: with RTSK_SCRIPTED_HUB set (by the wrapper script) this process is the scripted hub.
#[test]
fn scripted_hub() {
    saman::entry(|b| {
        if stig::var_os("RTSK_SCRIPTED_HUB").is_none() {
            return;
        }
        let socket = paths::socket_path(b, &paths::Env::process());
        let dir = socket.parent().unwrap();
        eitri::fs::create_dir_all(b, dir).unwrap();
        eitri::fs::set_permissions(b, dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // a socket left by an earlier run, when there is one
        annall::done(eitri::fs::remove_file(b, &socket), "remove an old socket");
        eitri::fs::write(b, socket.with_extension("cap"), CAP).unwrap();
        let listener = eitri::socket::listen_unix(b, &socket).unwrap();
        for stream in listener.incoming().flatten() {
            if DEAF.load(Ordering::SeqCst) {
                // the queue then holds one connection, this one: the next connect waits, as to a hub that is stuck
                // SAFETY: listen(2) on the listener's own descriptor only sets its backlog.
                unsafe { libc::listen(listener.as_raw_fd(), 0) };
                let _held = eitri::socket::connect_unix(b, &socket).unwrap();
                FULL.wait();
                NEVER.wait();
            }
            saman::spawn_thread("scripted-hub", move |b| serve(b, stream)).unwrap();
        }
    })
    .unwrap();
}

fn serve(b: &saman::Blocking, stream: UnixStream) {
    let here = stream.local_addr().unwrap();
    let mut out = stream.try_clone().unwrap();
    let mut send = move |v: Value| {
        annall::done(writeln!(out, "{v}"), "a line to the client");
    };
    send(json!({"event": "challenge", "data": {"nonce": HUB_NONCE}}));
    let (mut first, mut proven) = (true, false);
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = req["id"].clone();
        match req["method"].as_str() {
            Some("ping") => send(json!({"id": id, "result": {"pid": std::process::id()}})),
            // the hub stops taking connections; the answer comes once its accept queue is full
            Some("t/deaf") => {
                DEAF.store(true, Ordering::SeqCst);
                // wakes the accept loop, which fills the queue
                let _wake = eitri::socket::connect_unix(b, here.as_pathname().unwrap()).unwrap();
                FULL.wait();
                send(json!({"id": id, "result": true}));
            }
            // one service that runs, as this process: a failed row's evidence names it
            Some("services/list") => send(json!({"id": id, "result": {"services": [
                {"service": "runners", "state": "running", "pid": std::process::id()},
            ]}})),
            Some("hello") => {
                let nonce = req["params"]["nonce"].as_str().unwrap_or("");
                let want = hmac_hex(&format!("drgnx-hub client {HUB_NONCE} {nonce}"));
                if first && req["params"]["proof"] == json!(want) {
                    proven = true;
                    let proof = hmac_hex(&format!("drgnx-hub hub {nonce} {HUB_NONCE}"));
                    send(
                        json!({"id": id, "result": {"proto": 1, "class": "user", "proof": proof}}),
                    );
                } else {
                    send(
                        json!({"id": id, "error": {"code": "not-allowed", "message": "wrong proof, or hello was not the first line"}}),
                    );
                }
            }
            // for bad_params: `t/need` wants a string `a` and says where it is wrong; `t/broken` never says where
            Some("t/need") => match req["params"].get("a") {
                Some(Value::String(_)) => send(json!({"id": id, "result": true})),
                _ => send(
                    json!({"id": id, "error": {"code": "invalid-params", "message": "a is a string", "path": "a"}}),
                ),
            },
            Some("t/broken") => {
                send(json!({"id": id, "error": {"code": "invalid-params", "message": "somewhere"}}))
            }
            // for class_matrix: `t/user` and `t/end` only after a valid hello; `t/end` then ends the hub
            Some("t/user" | "t/end") if !proven => send(
                json!({"id": id, "error": {"code": "not-allowed", "message": "t/user needs the user's capability"}}),
            ),
            Some("t/user") => send(json!({"id": id, "result": true})),
            Some("t/end") => {
                send(json!({"id": id, "result": true}));
                std::process::exit(0);
            }
            _ => send(json!({"id": id, "error": {"code": "no-method", "message": "scripted hub"}})),
        }
        first = false;
    }
}

/// The scripted hub's `debug stacks`, run in the row's root. The hub's dump says where its jobs service writes its own,
/// and the answer says where the hub's is. The service's file comes a second later, as a service that is still writing
/// (the row's file `no-service-dump`: it never comes).
const DEBUG_STACKS: &str = r#"if [ "$1" = debug ]; then
    hub=$PWD/state/drgnx/hub
    mkdir -p $hub/log $hub/service/runners
    service=$hub/service/runners/stacks-9.txt
    printf 'the hub dump\n== jobs service ==\nits own dump: %s\n' $service > $hub/log/stacks-9.txt
    echo 'a dump was asked'
    echo "the hub's state is in $hub/log/stacks-9.txt"
    if [ ! -e no-service-dump ]; then
        ( sleep 1; echo 'the service dump' > $service.tmp; mv $service.tmp $service ) > /dev/null 2>&1 &
    fi
    exit 0
fi
"#;

fn wrapper(b: &saman::Blocking, dir: &Path) -> PathBuf {
    let path = dir.join("scripted-hub.sh");
    let exe = std::env::current_exe().unwrap();
    hlaup::write(
        b,
        &path,
        format!(
            // the test's name in the one test program `it`: this file's module, then the test
            "#!/bin/sh\n{DEBUG_STACKS}RTSK_SCRIPTED_HUB=1 exec '{}' --exact harness::scripted_hub --nocapture\n",
            exe.display()
        ),
    )
    .unwrap();
    path
}

fn run(b: &saman::Blocking, hub: &Path, scenarios: &Path) -> (String, i32) {
    run_with(b, hub, scenarios, &[])
}

fn run_with(b: &saman::Blocking, hub: &Path, scenarios: &Path, more: &[&str]) -> (String, i32) {
    let out = Command::new(CONFORMANCE)
        .args(more)
        .arg("--hub-bin")
        .arg(hub)
        .arg("--scenarios")
        .arg(scenarios)
        .output(b)
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn rows(b: &saman::Blocking, dir: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = dir.join(name);
        eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
        eitri::fs::write(b, path, text).unwrap();
    }
}

const PING_ROW: &str = r#"{"scenario": "ok/ping", "requires": ["v1"], "doc": "a hub answers ping with its pid"}
{"do": "start", "hub": "h"}
{"do": "connect", "conn": "c", "hub": "h"}
{"do": "send", "conn": "c", "json": {"id": 1, "method": "ping"}}
{"do": "expect", "conn": "c", "json": {"id": 1, "result": {"pid": "$PID(h)"}}}
"#;

#[test]
fn a_scenario_against_a_scripted_hub() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let hub = wrapper(b, dir.path());
        let good = dir.path().join("good");
        rows(b, &good, &[("ok/ping.jsonl", PING_ROW)]);
        let (out, code) = run(b, &hub, &good);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("PASS ok/ping"), "{out}");
        assert!(out.contains("1 passed, 0 skipped, 0 failed"), "{out}");

        // the committed rows for the harness itself pass against the same hub
        let committed =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/conformance/self");
        let (out, code) = run(b, &hub, &committed);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("PASS self/ping"), "{out}");

        // a wrong pattern: one FAIL naming the step and its verb, exit 1
        let bad = dir.path().join("bad");
        rows(
            b,
            &bad,
            &[(
                "bad/wrong.jsonl",
                &PING_ROW
                    .replace("ok/ping", "bad/wrong")
                    .replace("\"$PID(h)\"", "\"$string\""),
            )],
        );
        let (out, code) = run(b, &hub, &bad);
        assert_eq!(code, 1, "{out}");
        assert_eq!(out.matches("FAIL ").count(), 1, "{out}");
        assert!(out.contains("FAIL bad/wrong: step 4 (expect)"), "{out}");
        assert!(out.contains("0 passed, 0 skipped, 1 failed"), "{out}");
        // the failure keeps when each step ran and how long it took, and the end of the hub's logs
        assert!(
            out.contains("the steps (from the scenario's start):"),
            "{out}"
        );
        for (n, verb) in [(1, "start"), (2, "connect"), (3, "send"), (4, "expect")] {
            let line = out
                .lines()
                .find(|l| l.trim_start().starts_with(&format!("{n} {verb} ")))
                .unwrap_or_else(|| panic!("no timing for step {n}: {out}"));
            assert!(
                line.contains(" ms, took ") && line.ends_with(" ms"),
                "{line}"
            );
        }
        assert!(out.contains("hub h (pid "), "{out}");
        assert!(out.contains("its log's last lines:"), "{out}");
    })
    .unwrap();
}

const HANG_ROW: &str = r#"{"scenario": "slow/hang", "requires": ["v1"], "bound_s": 1, "doc": "a step that still waits when the row's bound ends"}
{"do": "root"}
{"do": "run", "bin": "/usr/bin/timeout", "args": ["25", "/usr/bin/tail", "-f", "/dev/null"], "expect_code": 0}
"#;

const AFTER_ROW: &str = r#"{"scenario": "slow/later", "requires": ["v1"], "doc": "a row after the one that hangs"}
{"do": "root"}
"#;

// [B] the row watchdog end to end: a row whose step still waits when its bound ends is named with that step, and the
// run ends there (exit 1), long before the step's own window
#[test]
fn a_row_past_its_bound_ends_the_run_with_its_named_fail() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let hub = wrapper(b, dir.path());
        let rows_dir = dir.path().join("hang");
        rows(
            b,
            &rows_dir,
            &[
                ("slow/hang.jsonl", HANG_ROW),
                ("slow/later.jsonl", AFTER_ROW),
            ],
        );
        let began = stund::Instant::now();
        let (out, code) = run(b, &hub, &rows_dir);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("FAIL slow/hang: the row ran past its bound of 1 s")
                && out.contains("in step 2 (run)"),
            "{out}"
        );
        assert!(
            !out.contains("slow/later"),
            "the run ends at the row: {out}"
        );
        assert!(
            began.elapsed() < std::time::Duration::from_secs(20),
            "the watchdog ends the run before the step's own end"
        );
    })
    .unwrap();
}

/// A row that writes to the pipe MINE and reads the pipe OTHER, both in DIR: each end waits for the other row's end, so
/// two such rows pass only when they run at the same time.
fn meeting_row(name: &str, dir: &Path, mine: &str, other: &str) -> String {
    let meet = format!(
        "echo here > {d}/{mine} & read said < {d}/{other}",
        d = dir.display()
    );
    let header = serde_json::json!({"scenario": name, "requires": ["v1"], "doc": "a row that meets another"});
    let step = serde_json::json!({"do": "run", "bin": "/usr/bin/timeout", "args": ["5", "/bin/sh", "-c", meet], "expect_code": 0});
    format!("{header}\n{{\"do\": \"root\"}}\n{step}\n")
}

// [B] `--rows-at-once 2` runs two rows at the same time, and without it one row runs after the other; every row is
// reported once either way
#[test]
fn rows_run_at_the_same_time_when_asked() {
    saman::entry(|b| {
        for (more, passed) in [(&["--rows-at-once", "2"][..], 2), (&[][..], 0)] {
            let dir = tempfile::tempdir().unwrap();
            let hub = wrapper(b, dir.path());
            let rows_dir = dir.path().join("meet");
            let made = Command::new("mkfifo")
                .arg(dir.path().join("a"))
                .arg(dir.path().join("b"))
                .status(b)
                .unwrap();
            assert!(made.success());
            let row = |name, mine, other| meeting_row(name, dir.path(), mine, other);
            rows(
                b,
                &rows_dir,
                &[
                    ("meet/a.jsonl", &row("meet/a", "a", "b")),
                    ("meet/b.jsonl", &row("meet/b", "b", "a")),
                ],
            );
            let (out, code) = run_with(b, &hub, &rows_dir, more);
            let told = format!("{passed} passed, 0 skipped, {} failed", 2 - passed);
            assert!(out.contains(&told), "{more:?}: {out}");
            assert_eq!(out.matches("PASS ").count(), passed, "{more:?}: {out}");
            assert_eq!(code, i32::from(passed == 0), "{more:?}: {out}");
        }
        let nothing = tempfile::tempdir().unwrap();
        let (_, code) = run_with(b, nothing.path(), nothing.path(), &["--rows-at-once", "0"]);
        assert_eq!(code, 2, "0 rows at once is refused");
    })
    .unwrap();
}

const FILES_ROW: &str = r#"{"scenario": "ok/files-and-eof", "requires": ["v1"], "doc": "file globs and contains; send with eof"}
{"do": "start", "hub": "h"}
{"do": "write_file", "path": "$ROOT/x/a-1.txt", "text": "hello $PID(h)"}
{"do": "file", "path": "$ROOT/x/a-*.txt", "contains": "WANT"}
{"do": "file", "path": "$ROOT/x/b-*.txt", "exists": false}
{"do": "connect", "conn": "c", "hub": "h"}
{"do": "send", "conn": "c", "raw": "{\"id\":1", "no_newline": true, "eof": true}
{"do": "expect_closed", "conn": "c"}
"#;

#[test]
fn file_globs_contains_and_a_send_with_eof() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let hub = wrapper(b, dir.path());
        let good = dir.path().join("good");
        rows(
            b,
            &good,
            &[(
                "ok/files-and-eof.jsonl",
                &FILES_ROW.replace("WANT", "$PID(h)"),
            )],
        );
        let (out, code) = run(b, &hub, &good);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("PASS ok/files-and-eof"), "{out}");

        // text that is not there fails the step, after its wait
        let bad = dir.path().join("bad");
        let row = FILES_ROW
            .replace("\"WANT\"", "\"nowhere\", \"within_ms\": 100")
            .replace("ok/files-and-eof", "bad/files");
        rows(b, &bad, &[("bad/files.jsonl", &row)]);
        let (out, code) = run(b, &hub, &bad);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("FAIL bad/files: step 3 (file)"), "{out}");
    })
    .unwrap();
}

const TASK15_ROW: &str = r#"{"scenario": "ok/task15-verbs", "requires": ["v1"], "doc": "$repeat, pause, file lacks, sqlite query, $SCENARIOS"}
{"do": "start", "hub": "h"}
{"do": "write_file", "path": "$ROOT/a.txt", "text": "abc $SCENARIOS"}
{"do": "file", "path": "$ROOT/a.txt", "lacks": "LACKS", "contains": "abc /"}
{"do": "sqlite", "path": "$ROOT/t.db", "sql": ["create table t (a, b, c)", "insert into t values (1, 'x', null)"], "query": "select a, b, c from t", "expect": [[1, "x", null]]}
{"do": "connect", "conn": "c", "hub": "h"}
{"do": "pause", "conn": "c"}
{"do": "send", "conn": "c", "json": {"id": 1, "method": "t/need", "params": {"a": {"$repeat": "xy", "times": 3}}}}
{"do": "expect", "conn": "c", "json": {"id": 1, "result": true}}
"#;

#[test]
fn repeat_pause_lacks_and_sqlite_queries() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let hub = wrapper(b, dir.path());
        let good = dir.path().join("good");
        rows(
            b,
            &good,
            &[("ok/task15-verbs.jsonl", &TASK15_ROW.replace("LACKS", "zzz"))],
        );
        let (out, code) = run(b, &hub, &good);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("PASS ok/task15-verbs"), "{out}");

        // text the file has fails `lacks`; a row the query does not match fails the step
        let bad = dir.path().join("bad");
        rows(
            b,
            &bad,
            &[
                (
                    "bad/lacks.jsonl",
                    &TASK15_ROW
                        .replace("LACKS", "abc")
                        .replace("ok/task15-verbs", "bad/lacks"),
                ),
                (
                    "bad/query.jsonl",
                    &TASK15_ROW
                        .replace("LACKS", "zzz")
                        .replace("[[1, \"x\", null]]", "[[2, \"x\", null]]")
                        .replace("ok/task15-verbs", "bad/query"),
                ),
            ],
        );
        let (out, code) = run(b, &hub, &bad);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("FAIL bad/lacks: step 3 (file)"), "{out}");
        assert!(out.contains("FAIL bad/query: step 4 (sqlite)"), "{out}");
    })
    .unwrap();
}

const USER_ROW: &str = r#"{"scenario": "hello/user-connect", "requires": ["v1"], "doc": "a user connect, then ping"}
{"do": "start", "hub": "h"}
{"do": "connect", "conn": "c", "hub": "h", "as": "user"}
{"do": "send", "conn": "c", "json": {"id": 5, "method": "ping"}}
{"do": "expect_next", "conn": "c", "json": {"id": 5, "result": {"pid": "$number"}}}
"#;

#[test]
fn a_user_connect_on_a_v1_target_does_the_hello() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let hub = wrapper(b, dir.path());
        // the hub challenges, the harness answers with a proof the scripted hub checks on its own; the first line the
        // test sees after the connect is the ping answer, not the challenge
        let rows_dir = dir.path().join("rows");
        rows(b, &rows_dir, &[("hello/user-connect.jsonl", USER_ROW)]);
        let (out, code) = run(b, &hub, &rows_dir);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("PASS hello/user-connect"), "{out}");
    })
    .unwrap();
}

const PAST_ROW: &str = r#"{"scenario": "NAME", "requires": ["v1"], "doc": "the next line that is no ping (cat echoes each line)"}
{"do": "root"}
{"do": "spawn_conn", "conn": "k", "argv": ["cat"], "env": {}, "cwd": "$ROOT"}
{"do": "send", "conn": "k", "json": {"t": "ping", "at": 1}}
{"do": "send", "conn": "k", "json": {"t": "ping", "at": 2}}
{"do": "send", "conn": "k", "json": {"t": "FIRST"}}
{"do": "send", "conn": "k", "json": {"t": "machine"}}
{"do": "expect_next", "conn": "k", "json": {"t": "machine"}, "past": {"t": "ping"}}
"#;

/// [B] `past` passes over the lines that can come at any time, and over no other: a line out of its order is still red.
#[test]
fn expect_next_goes_past_the_named_lines_only() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let hub = wrapper(b, dir.path());
        let row = |name: &str, first: &str| PAST_ROW.replace("NAME", name).replace("FIRST", first);
        let rows_dir = dir.path().join("rows");
        let (good, bad) = (row("past/pings", "ping"), row("past/order", "hello"));
        let each = [
            ("past/pings.jsonl", good.as_str()),
            ("past/order.jsonl", bad.as_str()),
        ];
        rows(b, &rows_dir, &each);
        let (out, code) = run(b, &hub, &rows_dir);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("PASS past/pings"), "{out}");
        let red = r#"FAIL past/order: step 7 (expect_next): the next line {"t":"hello"}"#;
        assert!(out.contains(red), "{out}");
    })
    .unwrap();
}

const BAD_PARAMS_ROW: &str = r#"{"scenario": "params/bad", "requires": ["v1"], "doc": "bad_params over a registry"}
{"do": "start", "hub": "h"}
{"do": "connect", "conn": "c", "hub": "h"}
{"do": "bad_params", "conn": "c", "registry": "REGISTRY"}
"#;

fn registry(b: &saman::Blocking, dir: &Path, methods: Value) -> PathBuf {
    let path = dir.join("methods.json");
    eitri::fs::write(
        b,
        &path,
        json!({"proto": 1, "methods": methods}).to_string(),
    )
    .unwrap();
    path
}

#[test]
fn bad_params_sends_empty_and_a_wrong_type_to_every_method_with_required_params() {
    saman::entry(|b| {
    let dir = tempfile::tempdir().unwrap();
    let hub = wrapper(b, dir.path());
    let need = json!({"name": "t/need", "params": {"type": "object", "required": ["a"],
                      "properties": {"a": {"$ref": "#/$defs/A"}}, "$defs": {"A": {"type": "string"}}}});
    let none = json!({"name": "t/none", "params": {"type": "object"}});
    let good = registry(b, dir.path(), json!([need, none]));
    let rows_dir = dir.path().join("good");
    rows(b,
        &rows_dir,
        &[(
            "params/bad.jsonl",
            &BAD_PARAMS_ROW.replace("REGISTRY", good.to_str().unwrap()),
        )],
    );
    let (out, code) = run(b, &hub, &rows_dir);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("PASS params/bad"), "{out}");

    // a refusal without a path fails the row, naming the method
    let broken = json!({"name": "t/broken", "params": {"type": "object", "required": ["b"],
                        "properties": {"b": {"type": "array"}}}});
    let bad = dir.path().join("bad");
    eitri::fs::create_dir_all(b, &bad).unwrap();
    let reg = registry(b, &bad, json!([need, broken]));
    rows(b,
        &bad,
        &[(
            "params/bad.jsonl",
            &BAD_PARAMS_ROW.replace("REGISTRY", reg.to_str().unwrap()),
        )],
    );
    let (out, code) = run(b, &hub, &bad);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("FAIL params/bad: step 3 (bad_params)"),
        "{out}"
    );
    assert!(out.contains("t/broken {}"), "{out}");
    assert!(
        out.contains("t/broken {\"b\":true}"),
        "the wrong type for a list is true: {out}"
    );
    assert!(!out.contains("t/need"), "{out}");
}).unwrap();
}

const MATRIX_ROW: &str = r#"{"scenario": "class/m", "requires": ["v1"], "doc": "class_matrix over a table"}
{"do": "class_matrix", "table": "TABLE", "last": ["t/end"]}
"#;

#[test]
fn class_matrix_calls_every_method_from_every_class_and_the_ending_ones_last() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let hub = wrapper(b, dir.path());
        let table = |name: &str, t: Value| {
            let path = dir.path().join(name);
            eitri::fs::write(b, &path, t.to_string()).unwrap();
            path
        };
        // t/end ends the hub when a user calls it: sent last, in a hub of its own, or t/user after it would fail
        let good = table(
            "good.json",
            json!({"ping": ["user", "service"], "t/user": ["user"], "t/end": ["user"]}),
        );
        let rows_dir = dir.path().join("good");
        rows(
            b,
            &rows_dir,
            &[(
                "class/m.jsonl",
                &MATRIX_ROW.replace("TABLE", good.to_str().unwrap()),
            )],
        );
        let (out, code) = run(b, &hub, &rows_dir);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("PASS class/m"), "{out}");

        // a table that allows more than the hub does, or less: each call that disagrees is named
        let bad = table(
            "bad.json",
            json!({"ping": ["user"], "t/user": ["user", "service"], "t/end": ["user"]}),
        );
        let rows_dir = dir.path().join("bad");
        rows(
            b,
            &rows_dir,
            &[(
                "class/m.jsonl",
                &MATRIX_ROW.replace("TABLE", bad.to_str().unwrap()),
            )],
        );
        let (out, code) = run(b, &hub, &rows_dir);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("FAIL class/m: step 1 (class_matrix)"), "{out}");
        assert!(
            out.contains("t/user as service: allowed, but refused"),
            "{out}"
        );
        assert!(
            out.contains("ping as service: not allowed, but got"),
            "{out}"
        );
        assert!(!out.contains("t/end as"), "{out}");
    })
    .unwrap();
}

const FAILS_WITH_A_SERVICE: &str = r#"{"scenario": "bad/service", "requires": ["v1"], "doc": "a row that fails while its hub runs a service"}
{"do": "start", "hub": "h"}
{"do": "run", "bin": "/bin/sh", "args": ["-c", "mkdir -p $0/state/drgnx/hub/service/runners", "$ROOT"], "expect_code": 0}
{"do": "write_file", "path": "$ROOT/state/drgnx/hub/service/runners/hub-2026-01-01.jsonl", "text": "{\"level\":\"WARN\",\"fields\":{\"message\":\"the service says why\"}}\n"}
{"do": "run", "bin": "/bin/sh", "args": ["-c", "exit 0"], "expect_code": 1}
"#;

/// The output of the failing ROW (named `bad/NAME`) and the folder of its evidence, under DIR.
fn fails(b: &saman::Blocking, dir: &Path, name: &str, row: &str) -> (String, PathBuf) {
    let hub = wrapper(b, dir);
    let scenarios = dir.join("rows");
    rows(b, &scenarios, &[(&format!("bad/{name}.jsonl"), row)]);
    let evidence = dir.join("evidence");
    let out = Command::new(CONFORMANCE)
        .env("DRGNX_CONFORMANCE_EVIDENCE", &evidence)
        .arg("--hub-bin")
        .arg(&hub)
        .arg("--scenarios")
        .arg(&scenarios)
        .output(b)
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    (out, evidence.join(format!("bad-{name}")))
}

/// The output of [`FAILS_WITH_A_SERVICE`] and the folder of its evidence, under DIR.
fn fails_with_a_service(b: &saman::Blocking, dir: &Path) -> (String, PathBuf) {
    let (out, kept) = fails(b, dir, "service", FAILS_WITH_A_SERVICE);
    assert!(out.contains("FAIL bad/service: step 4 (run)"), "{out}");
    (out, kept)
}

// a service's log is a file of the evidence: the hub's own log says nothing of what its service did
#[test]
fn a_failed_row_keeps_a_services_log() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, kept) = fails_with_a_service(b, dir.path());
        let log = eitri::fs::read_to_string(b, kept.join("service-runners-hub-2026-01-01.jsonl"))
            .unwrap_or_default();
        assert!(log.contains("the service says why"), "{out}");
    })
    .unwrap();
}

// a failed step asks the hub for its dump, and the dumps of the hub and of its service are files of the evidence, also
// when the service writes its own after the hub's
#[test]
fn a_failed_row_keeps_the_dumps_of_its_hub_and_its_service() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, kept) = fails_with_a_service(b, dir.path());
        assert!(out.contains("the hub's dump: a dump was asked"), "{out}");
        let said = |f: &str| eitri::fs::read_to_string(b, kept.join(f)).unwrap_or_default();
        assert!(
            said("hub-log-stacks-9.txt").starts_with("the hub dump\n"),
            "{out}"
        );
        assert_eq!(
            said("service-runners-stacks-9.txt"),
            "the service dump\n",
            "{out}"
        );
    })
    .unwrap();
}

// a failed row says what the threads of each service's process wait on, as it says of the hub's
#[test]
fn a_failed_row_says_what_each_service_waits_on() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, _kept) = fails_with_a_service(b, dir.path());
        let Some((_, of_service)) = out.split_once("service runners of hub h (pid ") else {
            panic!("no wait lines of the service: {out}");
        };
        assert!(
            of_service.contains("what it waits on:") && of_service.contains("  thread "),
            "{out}"
        );
    })
    .unwrap();
}

const NO_SERVICE_DUMP_ROW: &str = r#"{"scenario": "bad/nodump", "requires": ["v1"], "doc": "a row whose service never writes its dump"}
{"do": "start", "hub": "h"}
{"do": "write_file", "path": "$ROOT/no-service-dump", "text": ""}
{"do": "run", "bin": "/bin/sh", "args": ["-c", "exit 0"], "expect_code": 1}
"#;

// a dump that the hub announces and that does not come is said, not passed over
#[test]
fn a_failed_row_says_when_a_services_dump_did_not_come() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, _kept) = fails(b, dir.path(), "nodump", NO_SERVICE_DUMP_ROW);
        assert!(out.contains("FAIL bad/nodump: step 3 (run)"), "{out}");
        assert!(
            out.contains("stacks-9.txt, which the hub's dump names, did not come"),
            "{out}"
        );
    })
    .unwrap();
}

const OWN_QUESTIONS_ROW: &str = r#"{"scenario": "bad/order", "requires": ["v1"], "doc": "a row with its own questions for a failure", "on_failure": [{"conn": "c", "json": {"id": 90, "method": "ping"}}]}
{"do": "start", "hub": "h"}
{"do": "connect", "conn": "c", "hub": "h"}
{"do": "run", "bin": "/bin/sh", "args": ["-c", "exit 0"], "expect_code": 1}
"#;

// the row's own questions get their time first: the questions about services and dumps take what is left
#[test]
fn a_failed_row_asks_its_own_questions_before_it_asks_for_dumps() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, _kept) = fails(b, dir.path(), "order", OWN_QUESTIONS_ROW);
        let own = out.find("on failure, ping answered");
        let service = out.find("service runners of hub h (pid ");
        let dump = out.find("the hub's dump: ");
        assert!(
            own.is_some() && service.is_some() && own < service && own < dump,
            "{out}"
        );
    })
    .unwrap();
}

const RESTARTED_ROW: &str = r#"{"scenario": "bad/restart", "requires": ["v1"], "doc": "a row that fails after its hub was started again"}
{"do": "start", "hub": "h"}
{"do": "kill", "hub": "h", "signal": "KILL"}
{"do": "start", "hub": "h2", "same_root_as": "h"}
{"do": "run", "bin": "/bin/sh", "args": ["-c", "exit 0"], "expect_code": 1}
"#;

// a hub that ended is asked nothing, so the hub that took its place is asked once
#[test]
fn a_failed_row_asks_only_the_hubs_that_live() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, _kept) = fails(b, dir.path(), "restart", RESTARTED_ROW);
        assert!(out.contains("FAIL bad/restart: step 4 (run)"), "{out}");
        assert_eq!(out.matches("the hub's dump: ").count(), 1, "{out}");
        assert!(out.contains("service runners of hub h2 (pid "), "{out}");
        assert!(!out.contains("service runners of hub h (pid "), "{out}");
    })
    .unwrap();
}

const TWO_HUBS_ROW: &str = r#"{"scenario": "bad/two", "requires": ["v1"], "doc": "a row with two hubs in one root"}
{"do": "start", "hub": "h"}
{"do": "start", "hub": "h2", "same_root_as": "h"}
{"do": "run", "bin": "/bin/sh", "args": ["-c", "exit 0"], "expect_code": 1}
"#;

// the asks of one root append to one file: each hub's line holds the answer of its own ask alone
#[test]
fn each_ask_for_a_dump_says_its_own_answer_alone() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, _kept) = fails(b, dir.path(), "two", TWO_HUBS_ROW);
        let Some((_, second)) = out.split_once("hub h2: the hub's dump: ") else {
            panic!("no dump of the second hub: {out}");
        };
        let second = second
            .split_once("\nkept file ")
            .map_or(second, |(said, _)| said);
        assert_eq!(second.matches("a dump was asked").count(), 1, "{out}");
    })
    .unwrap();
}

const DEAF_ROW: &str = r#"{"scenario": "bad/deaf", "requires": ["v1"], "bound_s": 30, "doc": "a row that fails while its hub takes no new connection"}
{"do": "start", "hub": "h"}
{"do": "connect", "conn": "c", "hub": "h"}
{"do": "send", "conn": "c", "json": {"id": 1, "method": "t/deaf"}}
{"do": "expect", "conn": "c", "json": {"id": 1, "result": true}}
{"do": "run", "bin": "/bin/sh", "args": ["-c", "exit 0"], "expect_code": 1}
"#;

// a connect into a full accept queue ends with the row's wait, so the failure is printed, with what comes after that
// question
#[test]
fn a_row_whose_hub_takes_no_connection_still_says_why() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (out, _kept) = fails(b, dir.path(), "deaf", DEAF_ROW);
        assert!(out.contains("FAIL bad/deaf: step 5 (run)"), "{out}");
        let Some((_, after)) = out.split_once("its services are not known: ") else {
            panic!("nothing is said of the services: {out}");
        };
        assert!(after.starts_with("cannot connect to "), "{out}");
        assert!(after.contains("the hub's dump: "), "{out}");
    })
    .unwrap();
}
