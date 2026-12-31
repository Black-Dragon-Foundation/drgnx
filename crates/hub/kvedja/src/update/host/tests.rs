use super::super::plan::Row;
use super::*;
use crate::client::tests::{private, stub_at};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// Run the shell SCRIPT in DIR, panicking on failure.
fn sh(b: &saman::Blocking, dir: &Path, script: &str) {
    let out = stofn::proc::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn status(v: Value) -> Answer {
    serde_json::from_value(v).unwrap()
}

/// The check of a new hub waits for it to serve: a start takes its time (the socket is bound before the hub accepts), so
/// an answer that fails is asked again until the time is out.
#[test]
fn a_status_that_fails_at_first_is_asked_again() {
    let mut asked = 0;
    let got = answered_within(
        &mut || {
            asked += 1;
            if asked < 3 {
                Err(villa::Error::timeout("the challenge did not come"))
            } else {
                Ok(7)
            }
        },
        &mut || true,
        &mut || {},
    );
    assert_eq!(got.unwrap(), 7);
    assert_eq!(asked, 3);
}

/// A hub that never answers is told with the reason of its last try, not with a bare "does not answer".
#[test]
fn a_status_that_never_answers_says_why_it_failed() {
    let (mut asked, mut time) = (0, 0);
    let got: villa::Result<u8> = answered_within(
        &mut || {
            asked += 1;
            Err(villa::Error::timeout(format!(
                "the challenge did not come ({asked})"
            )))
        },
        &mut || {
            time += 1;
            time < 3
        },
        &mut || {},
    );
    let e = got.unwrap_err().to_string();
    assert!(e.contains("the challenge did not come (3)"), "{e}");
    assert_eq!(
        asked, 3,
        "it asks while the time lasts, and says the last reason"
    );
}

// [D] pure: the lines of an `ensure` on its waits are told apart from its reason
#[test]
fn the_waits_of_an_ensure_are_apart_from_its_reason() {
    let said = "drgnx ensure: cannot start a hub: no\nensure wait: +0.010 s u still exists (active)\nensure wait: +0.020 s it ended\n";
    let (waits, rest) = waits_of(said);
    assert_eq!(
        waits,
        [
            "ensure wait: +0.010 s u still exists (active)",
            "ensure wait: +0.020 s it ended"
        ]
    );
    assert_eq!(rest, "drgnx ensure: cannot start a hub: no");
}

/// [D] A hub whose `status` is not read (an older shape, or no answer) but whose lock is held is a running hub: the
/// update stops it. Only a free lock and no answer means no hub.
#[test]
fn a_held_lock_is_a_running_hub_whatever_its_status_says() {
    let old = status(json!({"pid": 7}));
    let held = hub_from(Some(old.clone()), false).expect("the lock is held: a hub runs");
    assert_eq!(held.commit, "");
    assert!(
        hub_from(None, false).is_some(),
        "status unreadable, lock held"
    );
    assert!(
        hub_from(None, true).is_none(),
        "no answer and a free lock: no hub"
    );
    assert!(
        hub_from(Some(old), true).is_none(),
        "a stale status and a free lock"
    );
    let now =
        status(json!({"pid": 7, "runtime": {"version": "v", "commit": "c1"}, "busy": ["s1"]}));
    let seen = hub_from(Some(now), false).unwrap();
    assert_eq!(
        (seen.commit.as_str(), seen.busy),
        ("c1", vec!["s1".to_string()])
    );
}

/// [D] (R1, the user, 2026-12-14: no slot scripts) `update --commit C` builds C through the runners: one `jobs check` of the
/// `install-bundle` stage in the worktree that holds C, written to a folder the product owns (under its state folder), and
/// the build is the stage's output folder
#[test]
fn a_build_is_a_check_of_the_install_stage_into_the_products_folder() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let arches = ["x86_64", "aarch64"].map(String::from);
    let got = build_check(Path::new("/w/app"), sha, Path::new("/s/"), &arches);
    let out = Path::new("/s/build").join(sha);
    assert_eq!(
        got,
        BuildCheck {
            args: [
                "jobs",
                "check",
                "/w/app",
                "tag=install-0123456789ab",
                "--out",
                out.to_str().unwrap(),
                "install-bundle=x86_64,aarch64",
            ]
            .map(String::from)
            .to_vec(),
            built: out.join("install-bundle").join("install-build"),
            out,
        }
    );
}

/// [D] pure (the user, 2026-12-14: "build only needed targets"): an install builds the bundle of the hub's own architecture
/// and of each registered Linux runner, each once, host first; `arm64` is `aarch64`; a Mac runner or an architecture the
/// bundle is not built for names no build; no runner at all builds the host's only
#[test]
fn an_install_builds_the_bundles_in_use_and_no_other() {
    let r = |os: &str, a: &str| (os.to_string(), a.to_string());
    assert_eq!(bundle_arches("x86_64", &[]), ["x86_64"]);
    assert_eq!(
        bundle_arches("x86_64", &[r("linux", "x86_64"), r("linux", "x86_64")]),
        ["x86_64"],
        "each once"
    );
    assert_eq!(
        bundle_arches("x86_64", &[r("linux", "arm64"), r("linux", "x86_64")]),
        ["x86_64", "aarch64"],
        "the host first, arm64 is aarch64"
    );
    assert_eq!(
        bundle_arches("aarch64", &[r("macos", "arm64"), r("linux", "riscv64")]),
        ["aarch64"],
        "a Mac runner and an unbuilt architecture name no build"
    );
}

/// [D] A commit is asked by worktree when the folder the update runs in holds exactly that commit, unchanged.
#[test]
fn a_clean_worktree_at_the_commit_is_found_from_a_subfolder() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("app");
        eitri::fs::create_dir_all(b, top.join("sub")).unwrap();
        sh(
            b,
            &top,
            "git init -q -b main && git config user.name t && git config user.email t@example.com \
         && git config commit.gpgsign false && printf 'one\\n' > a.txt && git add . \
         && git commit -q -m init && git rev-parse HEAD > ../sha",
        );
        let sha = eitri::fs::read_to_string(b, tmp.path().join("sha")).unwrap();
        let sha = sha.trim();
        let found = clean_worktree_at(b, &top.join("sub"), sha)
            .expect("HEAD is the commit, nothing changed");
        assert_eq!(
            eitri::fs::canonicalize(b, found).unwrap(),
            eitri::fs::canonicalize(b, &top).unwrap()
        );
        assert_eq!(
            clean_worktree_at(b, &top, &"0".repeat(40)),
            None,
            "another commit"
        );
        eitri::fs::write(b, top.join("a.txt"), "two\n").unwrap();
        assert_eq!(
            clean_worktree_at(b, &top, sha),
            None,
            "a changed tree is not the commit"
        );
    })
    .unwrap();
}

/// [D] The update lints the project file that the clean worktree at the commit holds, with this binary's own rules (the
/// installed hub's): a key it does not know is a refusal with its line; a file it reads, a commit that is not the
/// worktree's, and a worktree with no project file say nothing.
#[test]
fn the_pack_of_the_commit_is_linted_with_this_binarys_rules() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("app");
        eitri::fs::create_dir_all(b, top.join(".drgnx")).unwrap();
        eitri::fs::write(
            b,
            top.join(".drgnx/jobs.toml"),
            "jobs = 1\nproject = \"p\"\nfrobnicate = 1\n",
        )
        .unwrap();
        let commit = "git init -q -b main && git config user.name t && git config user.email t@example.com \
             && git config commit.gpgsign false && git add . && git commit -q -m init && git rev-parse HEAD > ../sha";
        sh(b, &top, commit);
        let sha = eitri::fs::read_to_string(b, tmp.path().join("sha")).unwrap();
        let sha = sha.trim();
        let errors = pack_errors_in(b, &top, sha).unwrap();
        assert!(
            errors.iter().any(|e| e.contains("unknown key `frobnicate`")),
            "{errors:?}"
        );
        // another commit is not this worktree: nothing to lint here
        assert!(pack_errors_in(b, &top, &"0".repeat(40)).unwrap().is_empty());
        // a pack that the binary reads says nothing
        eitri::fs::write(b, top.join(".drgnx/jobs.toml"), "jobs = 1\nproject = \"p\"\n").unwrap();
        sh(b, &top, "git add . && git commit -q -m fix && git rev-parse HEAD > ../sha");
        let sha = eitri::fs::read_to_string(b, tmp.path().join("sha")).unwrap();
        assert!(pack_errors_in(b, &top, sha.trim()).unwrap().is_empty());
        // a stage that no runner could start does not stop an install: only a check of that stage is refused
        eitri::fs::write(
            b,
            top.join(".drgnx/jobs.toml"),
            "jobs = 1\nproject = \"p\"\n[[stage]]\nname = \"s\"\nhost = true\nrun = [\"echo\", \"{nope}\"]\n",
        )
        .unwrap();
        sh(b, &top, "git add . && git commit -q -m brace && git rev-parse HEAD > ../sha");
        let sha = eitri::fs::read_to_string(b, tmp.path().join("sha")).unwrap();
        let errors = pack_errors_in(b, &top, sha.trim()).unwrap();
        assert!(errors.is_empty(), "{errors:?}");
    })
    .unwrap();
}

/// [D] The update waits on the hub's event `runners/health-ended` for its runner and on nothing else: a pass is Ok, a
/// failure or an unknown is an error that carries the reason, and the event of another runner or another name is not an
/// answer.
#[test]
fn only_the_health_event_of_the_runner_ends_the_wait() {
    let ev = |name: &str, verdict: &str, reason: &str| json!({"name": name, "verdict": verdict, "reason": reason});
    let pass = health_end("a", "runners/health-ended", &ev("a", "pass", ""));
    assert!(matches!(pass, Some(Ok(()))), "{pass:?}");
    let fail = health_end(
        "a",
        "runners/health-ended",
        &ev("a", "fail", "refused: no drgnx-njosn"),
    );
    let why = fail
        .expect("a failure ends the wait")
        .unwrap_err()
        .to_string();
    assert!(why.contains("refused: no drgnx-njosn"), "{why}");
    let unknown = health_end(
        "a",
        "runners/health-ended",
        &ev("a", "unknown", "the probe didn't answer"),
    );
    let why = unknown
        .expect("unknown ends the wait")
        .unwrap_err()
        .to_string();
    assert!(why.contains("the probe didn't answer"), "{why}");
    assert!(health_end("a", "runners/health-ended", &ev("b", "pass", "")).is_none());
    assert!(health_end("a", "notice", &ev("a", "pass", "")).is_none());
}

/// The `status` of the installed hub of 2026-12-24 (build be854ca4f), idle: recorded, the values of the machine replaced.
fn old_status() -> Value {
    serde_json::from_str(include_str!("status_be854ca4f.json")).unwrap()
}

/// [`old_status`] with BUSY. An older hub writes the field only when something is busy.
fn old_status_with(busy: &[&str]) -> Value {
    let mut v = old_status();
    v["busy"] = json!(busy);
    v
}

/// [D] the hub that an update replaces is of an older build: its `status` says what is busy, and that nothing is, although
/// it has other fields than this build's. An answer that says neither is an error, never "nothing"
#[test]
fn the_status_of_an_older_hub_says_what_is_busy() {
    assert!(old_status().get("busy").is_none());
    assert_eq!(busy_of(&old_status()).unwrap(), Vec::<String>::new());
    let busy = old_status_with(&["job:x1a2b", "s1"]);
    assert_eq!(busy_of(&busy).unwrap(), ["job:x1a2b", "s1"]);
    let mut other = busy;
    other["a-part-of-another-version"] = json!({"n": 1});
    assert_eq!(busy_of(&other).unwrap().len(), 2);
    for no_answer in [json!({}), json!(null), json!({"pid": 1, "busy": "s1"})] {
        assert!(busy_of(&no_answer).is_err(), "{no_answer}");
    }
}

/// [D] The hub that an update starts is of a newer build than the program that updates: a field that the program does not
/// know is passed over, at the top and inside the parts that it reads
#[test]
fn the_status_of_a_newer_hub_is_read() {
    let mut v = old_status();
    v["a-field-of-a-newer-build"] = json!("x");
    v["store"]["a-field-of-a-newer-build"] = json!(1);
    v["runtime"]["a-field-of-a-newer-build"] = json!(1);
    let seen = hub_from(Some(status(v)), false).expect("the lock is held");
    assert_eq!(seen.commit, "be854ca4f8b9dab5e50afc6824f0e804f0bac5f7");
}

/// F with a host whose folders are in a temporary folder, and with the socket of its hub, whose folder is there.
fn with_host(f: impl FnOnce(&saman::Blocking, &Env, PathBuf) + Send) {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let path = |p: &str| root.path().join(p).to_string_lossy().into_owned();
        let env = Env::new(
            &[
                ("DRGNX_DATA_DIR", &path("data")),
                (stig::Xdg::State.var(), &path("state")),
                (stig::HOME_VAR, &path("home")),
                (stig::Xdg::Runtime.var(), &path("run")),
            ],
            1000,
        );
        eitri::fs::create_dir(b, root.path().join("run")).unwrap();
        let socket = paths::socket_path(b, &env);
        let dir = socket.parent().unwrap();
        eitri::fs::create_dir_all(b, dir).unwrap();
        private(b, dir);
        f(b, &env, socket);
    })
    .unwrap();
}

fn answered(v: &Value, result: Value) -> Value {
    json!({"id": v["id"], "result": result})
}

fn moved(store: &str) -> Value {
    json!({"event": "bus/change", "data": {"store": store}})
}

/// [D] the wait for idle on a real connection: no hub is idle; a hub that runs and gives no answer, or an error, is not. The
/// lock says that a hub runs
#[test]
fn a_hub_that_runs_and_gives_no_status_is_not_idle() {
    with_host(|b, env, socket| {
        let host = RealHost::new(env, false);
        let look = || host.wait_idle(b, Duration::ZERO, &mut |_| {});
        assert_eq!(look(), Ok(()), "no hub");

        let _lock = crate::lock::hold(b, env).unwrap();
        assert!(matches!(look(), Err(NotIdle::Unread(_))), "no socket yet");

        stub_at(b, socket, None, Duration::ZERO, |v| {
            let error = json!({"code": "unavailable", "message": "the job store is away"});
            (v["method"] == "status").then(|| vec![json!({"id": v["id"], "error": error})])
        });
        let Err(NotIdle::Unread(why)) = look() else {
            panic!("an error is no idle hub");
        };
        assert!(why.contains("the job store is away"), "{why}");
    });
}

/// [D] the wait for idle follows the hub's services: the return of the jobs service is a reason to look again at what is
/// busy. The hub is an older one, busy with a job
#[test]
fn the_wait_for_idle_looks_again_when_a_service_moves() {
    with_host(|b, env, socket| {
        let _lock = crate::lock::hold(b, env).unwrap();
        let looks = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = looks.clone();
        let follows = AtomicUsize::new(0);
        stub_at(
            b,
            socket,
            None,
            Duration::ZERO,
            move |v| match v["method"].as_str()? {
                "bus/subscribe" => {
                    let of = |c: &Value| c["store"] == "services";
                    let has = v["params"]["cursors"].as_array()?.iter().any(of);
                    follows.store(usize::from(has), SeqCst);
                    Some(vec![answered(v, json!({}))])
                }
                "status" if seen.fetch_add(1, SeqCst) == 0 => {
                    let mut lines = vec![answered(v, old_status_with(&["job:x1"]))];
                    if follows.load(SeqCst) == 1 {
                        lines.push(moved("services"));
                    }
                    Some(lines)
                }
                "status" => Some(vec![answered(v, old_status())]),
                _ => None,
            },
        );
        let mut told = vec![];
        let host = RealHost::new(env, false);
        let end = host.wait_idle(b, Duration::from_secs(5), &mut |w| told.push(w.clone()));
        assert_eq!(end, Ok(()));
        assert_eq!(told, [NotIdle::Busy(vec!["job:x1".into()])]);
        assert_eq!(looks.load(SeqCst), 2);
    });
}

/// [D] the canary of an update: its verdict is heard while the process that made the check runs, also after a move of
/// another service. When that process has ended, the wait ends at once, not at the check's limit
#[test]
fn the_wait_for_a_canary_ends_with_the_process_that_made_the_check() {
    for (pid, passes) in [(7, true), (8, false)] {
        with_host(move |b, env, socket| {
            stub_at(b, socket, None, Duration::ZERO, move |v| {
                let verdict = json!({"name": "desk", "verdict": "pass", "reason": ""});
                match v["method"].as_str()? {
                    "subscribe" => Some(vec![answered(v, json!({})), moved("services")]),
                    "services/list" => {
                        let entry = json!({"service": "runners", "state": "running", "pid": pid});
                        let mut lines =
                            vec![answered(v, json!({"services": [entry], "cursor": null}))];
                        if passes {
                            lines.push(json!({"event": "runners/health-ended", "data": verdict}));
                        }
                        Some(lines)
                    }
                    _ => None,
                }
            });
            let mut client = Client::user(b, env, Duration::from_secs(5)).unwrap();
            client.call("subscribe", json!({}), CALL).unwrap();
            let made = Some(Process::runners(7));
            let within = Duration::from_secs(5);
            let end = ended_check(&mut client, "desk", made, "checking", within);
            match end {
                Ok(()) => assert!(passes),
                Err(e) => {
                    assert!(!passes, "{e}");
                    assert_eq!(e.kind(), villa::Kind::Unavailable, "{e}");
                }
            }
        });
    }
}

// [D] after a roll back `streams.db` is of a newer version: an update with the older schema shows it as refused in its
// plan, and its check counted the same refusal as a surprise, so no such version could be installed
#[test]
fn a_store_that_the_plan_shows_as_refused_is_no_surprise_after_the_start() {
    let row = |act| Row {
        file: "newer.db".into(),
        path: "/s/hub/newer.db".into(),
        found: Some(7),
        target: 6,
        act,
        steps: 0,
        backup: false,
        refill: String::new(),
        bytes: 0,
        class: String::new(),
    };
    let plan = |act| StorePlan {
        rows: vec![row(act)],
        backup_bytes: 0,
        free: Default::default(),
        enough_space: true,
        old_backup_sets: 0,
    };
    let end = |file: &str, outcome: &str| StoreOutcome {
        file: file.into(),
        outcome: outcome.into(),
        from: Some(7),
        to: 6,
        why: None,
        backup: None,
    };
    let refused = [end("newer.db", "refused")];
    assert!(surprises(&plan(Act::RefusedNewer), &refused).is_empty());
    assert!(surprises(&plan(Act::RefusedForeign), &refused).is_empty());
    // one that the plan did not show as refused is one, and so is another store
    let found = surprises(&plan(Act::Keep), &refused);
    assert_eq!(found, ["newer.db refused"]);
    let other = [end("work.db", "refused")];
    assert_eq!(
        surprises(&plan(Act::RefusedNewer), &other),
        ["work.db refused"]
    );
    // a rebuild that the plan did not show is one as before
    let rebuilt = [end("newer.db", "rebuilt")];
    assert_eq!(surprises(&plan(Act::RefusedNewer), &rebuilt).len(), 1);
    assert!(surprises(&plan(Act::RebuildDerived), &rebuilt).is_empty());
}
