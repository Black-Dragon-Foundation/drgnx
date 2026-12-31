//! The server core against the real binary, each hub in its own temporary root with a clean environment (`support`):
//! nothing reaches `~` or the user's runtime dir.

use crate::support;

use holl::proc::{Command, Io};
use runstav::paths;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{BIN, FAILED_AFTER, Hub, Root, ping};
#[cfg(feature = "test-hooks")]
use {
    serde_json::{Value, json},
    support::{Client, mock_binary},
};

fn mode(b: &saman::Blocking, p: &Path) -> u32 {
    eitri::fs::symlink_metadata(b, p)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

#[test]
fn methods_prints_the_registry_in_code() {
    saman::entry(|b| {
        let run = |flag: &str| {
            let out = holl::proc::Command::new(BIN)
                .args(["methods", flag])
                .output(b)
                .unwrap();
            assert!(out.status.success(), "methods {flag}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        // no file is read: what the binary prints is what the registry in code makes
        assert_eq!(run("--json"), runstav::registry::methods_json_text());
        let table = run("--markdown");
        assert!(table.starts_with("| Method | Class |"), "{table}");
        assert_eq!(table, runstav::registry::markdown_table());
        let out = holl::proc::Command::new(BIN)
            .arg("methods")
            .output(b)
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "neither flag is a usage error");
    })
    .unwrap();
}

#[test]
fn peer_uid_is_checked() {
    use holl::conn::peer_allowed;
    assert!(peer_allowed(1000, 1000));
    assert!(!peer_allowed(1001, 1000), "another user");
    assert!(!peer_allowed(0, 1000), "root is another uid too");
    assert!(!peer_allowed(1000, 0), "a hub run as root refuses users");
}

#[test]
fn two_hubs_one_lock_second_exits_3() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut first = Hub::start(b, &root, 1);
        first.wait_ready(b, &socket);
        let mut second = Hub::start(b, &root, 2);
        let status = second.wait_exit(b);
        assert_eq!(status.code(), Some(3), "{}", second.stderr_text(b));
        assert!(
            second.stderr_text(b).contains("another hub serves here"),
            "{}",
            second.stderr_text(b)
        );
        // the first one still serves, its socket untouched
        assert!(ping(b, &socket));
        assert!(first.exited().is_none());
        first.end(b);
        second.end(b);
    })
    .unwrap();
}

/// The guard is the hub's own start, whatever `ensure` decided: two hubs started at once on one socket, exactly one
/// serves and the other ends 3, saying another hub serves.
#[test]
fn two_hubs_started_together_serve_exactly_one() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut first = Hub::start(b, &root, 1);
        let mut second = Hub::start(b, &root, 2);
        let lost = skuld::wait_until("one of the two hubs ends", FAILED_AFTER.as_secs(), || {
            if first.exited().is_some() {
                Some(0)
            } else {
                second.exited().map(|_| 1)
            }
        });
        let (mut loser, mut winner) = if lost == 0 {
            (first, second)
        } else {
            (second, first)
        };
        let status = loser.wait_exit(b);
        assert_eq!(status.code(), Some(3), "{}", loser.stderr_text(b));
        assert!(
            loser.stderr_text(b).contains("another hub serves here"),
            "{}",
            loser.stderr_text(b)
        );
        winner.wait_ready(b, &socket);
        assert!(winner.exited().is_none(), "{}", winner.stderr_text(b));
        winner.end(b);
        loser.end(b);
    })
    .unwrap();
}

#[test]
fn the_path_is_statted_not_proc_self_exe() {
    saman::entry(|b| {
        use holl::idle::ExeWatch;
        let dir = tempfile::tempdir().unwrap();
        let sleep = ["/usr/bin/sleep", "/bin/sleep"]
            .into_iter()
            .find(|p| eitri::fs::present(b, Path::new(p)))
            .expect("a sleep binary");
        let (live, other) = (dir.path().join("live"), dir.path().join("other"));
        // `live` is a link to the system's sleep, never a file this process wrote: executing a file just written can fail
        // as busy (ETXTBSY) while another thread forks, and the link has nothing to wait for. The watch statts the path
        // (through the link); the replacement is a file of another inode.
        eitri::fs::symlink(b, sleep, &live).unwrap();
        eitri::fs::copy(b, sleep, &other).unwrap();
        // a running process whose image is what `live` points to
        // `spawn` can return before the exec, while /proc/PID/exe still names this test binary: wait for the exec
        let mut cmd = Command::new(&live);
        cmd.arg("60");
        let (mut child, exec) = support::ExecHandshake::spawn(b, &mut cmd).unwrap();
        exec.wait(b);
        let by_path = ExeWatch::new(b, &live).unwrap();
        #[cfg(target_os = "linux")]
        let by_link = ExeWatch::new(b, Path::new(&format!("/proc/{}/exe", child.id()))).unwrap();
        assert!(!by_path.changed(b));
        // the update: a rename-replace of the file at the path
        eitri::fs::rename(b, &other, &live).unwrap();
        assert!(by_path.changed(b), "the path now holds another file");
        #[cfg(target_os = "linux")]
        assert!(
            !by_link.changed(b),
            "/proc/PID/exe follows the running inode, which a rename leaves alone"
        );
        // a missing file has not changed (it is looked at again later)
        eitri::fs::remove_file(b, &live).unwrap();
        assert!(!by_path.changed(b));
        annall::done(child.kill(), "server");
        annall::done(child.wait(), "server");
    })
    .unwrap();
}

#[test]
fn launchd_never_loops_on_exit_3() {
    saman::entry(|b| {
        // launchd restarts on every non-zero exit: under `--supervisor launchd` "another hub serves" ends 0, with the
        // real code and reason in the hub's log and on stderr; without it the same start ends 3 (the test above)
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut first = Hub::start(b, &root, 1);
        first.wait_ready(b, &socket);
        let mut second = Hub::start_with(b, &root, 2, &["--supervisor", "launchd"]);
        let status = second.wait_exit(b);
        assert_eq!(status.code(), Some(0), "{}", second.stderr_text(b));
        assert!(
            second.stderr_text(b).contains("another hub serves here"),
            "{}",
            second.stderr_text(b)
        );
        assert!(
            second.stderr_text(b).contains("exit 3 mapped to 0"),
            "{}",
            second.stderr_text(b)
        );
        assert!(ping(b, &socket));
        first.end(b);
        second.end(b);
    })
    .unwrap();
}

#[test]
fn the_stop_command_ends_a_hub_and_signals_nothing_for_a_stale_lock() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let stop = |extra: &[&str]| {
            holl::proc::Command::new(BIN)
                .arg("stop")
                .args(extra)
                .env_clear()
                .envs(root.vars())
                .output(b)
                .unwrap()
        };
        // a stale lock file naming a live process nobody holds: not running, and the process lives
        let mut sleeper = Command::new("sleep")
            .arg("60")
            .spawn(b, Io::Inherit, Io::Inherit, Io::Inherit)
            .unwrap();
        eitri::fs::create_dir_all(b, socket.parent().unwrap()).unwrap();
        // private, as a hub makes it (stop refuses a directory open to others)
        paths::private_dir(b, socket.parent().unwrap()).unwrap();
        eitri::fs::write(
            b,
            paths::lock_path(&socket),
            format!("{} 1\n", sleeper.id()),
        )
        .unwrap();
        let out = stop(&[]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains("not running"));
        assert!(
            sleeper.try_wait().unwrap().is_none(),
            "stop signalled a stale lock's pid"
        );
        annall::done(sleeper.kill(), "server");
        annall::done(sleeper.wait(), "server");
        // a running hub: stopped by name and pid (`stop` answers at the hub's mark: its budget only bounds a failure)
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let out = stop(&["--timeout", &support::FAILED_AFTER.as_secs().to_string()]);
        assert_eq!(out.status.code(), Some(0), "{out:?} {}", hub.stderr_text(b));
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains(&format!("stopped Ratatoskr (pid {})", hub.pid())),
            "{out:?}"
        );
        assert_eq!(hub.wait_exit(b).code(), Some(0));
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn cap_is_64_hex_0600_and_gone_after_stop() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let cap = paths::cap_path(&socket);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let text = eitri::fs::read_to_string(b, &cap).unwrap();
        assert_eq!(text.len(), 64, "{text:?}");
        assert!(
            text.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(mode(b, &cap), 0o600);
        assert_eq!(mode(b, &socket), 0o600);
        assert_eq!(mode(b, socket.parent().unwrap()), 0o700);
        // no temporary file of the cap's is left beside it
        let names = || -> Vec<String> {
            eitri::fs::read_dir(b, socket.parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        };
        let of_service = |names: &[String], service: &str| {
            let suffix = format!(".{service}.ctl.sock");
            names.iter().filter(|n| n.ends_with(&suffix)).count()
        };
        let there = names();
        assert_eq!(
            (
                there.len(),
                of_service(&there, "index"),
                of_service(&there, "runners")
            ),
            (6, 1, 1),
            "socket, control socket, each service's control socket, cap and lock only: {there:?}"
        );
        hub.term();
        let status = hub.wait_exit(b);
        assert_eq!(status.code(), Some(0), "{}", hub.stderr_text(b));
        assert!(!eitri::fs::present(b, &cap), "the cap is removed at stop");
        assert!(
            !eitri::fs::present(b, &socket),
            "the socket is removed at stop"
        );
        let left = names();
        assert_eq!(
            (of_service(&left, "index"), of_service(&left, "runners")),
            (0, 0),
            "each service removes its own"
        );
        // the log never holds the cap
        for e in eitri::fs::read_dir(b, root.log_dir()).unwrap() {
            let log = eitri::fs::read_to_string(b, e.unwrap().path()).unwrap();
            assert!(!log.contains(&text), "the cap is in the log");
        }
        hub.end(b);
    })
    .unwrap();
}

#[test]
fn the_lock_file_holds_pid_and_start_time() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let lock = paths::lock_path(&socket);
        assert_eq!(mode(b, &lock), 0o600);
        let text = eitri::fs::read_to_string(b, &lock).unwrap();
        let fields: Vec<&str> = text
            .strip_suffix('\n')
            .expect("one line")
            .split(' ')
            .collect();
        assert_eq!(fields.len(), 2, "{text:?}");
        assert_eq!(fields[0], hub.pid().to_string());
        let start: u64 = fields[1].parse().expect("a number");
        assert!(start > 0);
        if cfg!(target_os = "linux") {
            let stat = eitri::fs::read_to_string(b, format!("/proc/{}/stat", hub.pid())).unwrap();
            let field_22 = stat
                .rsplit_once(')')
                .unwrap()
                .1
                .split_whitespace()
                .nth(19)
                .unwrap();
            assert_eq!(fields[1], field_22);
        }
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_stopped_reader_is_dropped_after_16_mib_while_another_keeps_reading() {
    saman::entry(|b| {
        use std::io::Read;
        const LINES: u64 = 512;
        const SIZE: u64 = 64 * 1024; // 32 MiB in all
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let flood =
            json!({"id": 1, "method": "__test_flood", "params": {"lines": LINES, "size": SIZE}});

        // the stopped reader: asks for the flood and reads nothing
        let mut stopped = Client::open(b, &socket);
        stopped.send(flood.clone());

        // the reader that keeps reading gets every line and then the answer
        let mut reading = Client::open(b, &socket);
        reading.send(flood);
        let (answer, before) = reading.answer(1);
        assert_eq!(answer["result"]["queued"], json!(LINES), "{answer}");
        let floods = before.iter().filter(|v| v["event"] == "flood").count();
        assert_eq!(floods as u64, LINES);

        // the stopped one was dropped: what it reads now ends early, without the answer
        let mut got = 0usize;
        let mut buf = vec![0u8; 1 << 16];
        let mut all = Vec::new();
        loop {
            match stopped.reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    got += n;
                    all.extend_from_slice(&buf[..n]);
                }
                Err(e) => panic!("the stopped reader was not closed: {e}"),
            }
        }
        assert!(
            got < (LINES * SIZE) as usize,
            "it got the whole flood ({got} bytes)"
        );
        assert!(
            !String::from_utf8_lossy(&all).contains("\"queued\""),
            "the dropped connection got the answer"
        );
        // the hub serves on, and says why it dropped the reader
        assert!(ping(b, &socket));
        // the line is written by the hub, which says nothing when it has: the log is looked at again until it shows
        // (`FAILED_AFTER` only bounds a failure)
        skuld::wait_until(
            "the hub logs why it dropped the reader",
            FAILED_AFTER.as_secs(),
            || {
                let log: String = eitri::fs::read_dir(b, root.log_dir())
                    .unwrap()
                    .map(|e| eitri::fs::read_to_string(b, e.unwrap().path()).unwrap())
                    .collect();
                log.contains("queued over 16 MiB").then_some(())
            },
        );
        hub.end(b);
    })
    .unwrap();
}

/// An agent with no lock that drgnx holds is given no work, in Autonomous too: it can only chat.
#[test]
fn an_agent_with_no_lock_gets_no_work_in_autonomous() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        let settings = config.join("settings.toml");
        // Antigravity CLI's lock is not proven, so drgnx holds none for it; it starts only with a key in its profile
        eitri::fs::write(
            b,
            &settings,
            format!(
                "agents.profiles.mock.command = [{:?}, \"acp\", \"--as\", \"agy\"]\n\
                 agents.profiles.mock.env = [\"GEMINI_API_KEY=mock\"]\n\
                 agents.matrix = {{ preset = \"autonomous\" }}\n",
                mock_binary(b).display().to_string()
            ),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &settings, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        c.send(json!({"id": 1, "method": "agents/start",
        "params": {"profile": "mock", "cwd": root.dir.path().join("h"), "role": "worker"}}));
        let (worker, _) = c.answer(1);
        let why = worker["error"]["message"].as_str().unwrap_or_default();
        assert!(why.contains("It can only chat"), "{worker}");
        c.send(json!({"id": 2, "method": "agents/start",
        "params": {"profile": "mock", "cwd": root.dir.path().join("h")}}));
        let (chat, _) = c.answer(2);
        assert!(chat["result"]["id"].is_string(), "{chat}");
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn test_clock_emits_on_advance_only() {
    saman::entry(|b| {
        // A session's update goes out at most every 50 ms, on the hub's clock: under `--test-clock` the start's update
        // waits for `__test_advance` to reach its deadline, however much real time passes.
        let root = Root::new(b);
        let socket = root.socket(b);
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        let settings = config.join("settings.toml");
        eitri::fs::write(
            b,
            &settings,
            format!(
                "agents.profiles.mock.command = [{:?}, \"acp\", \"--as\", \"claude\"]\n",
                mock_binary(b).display().to_string()
            ),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &settings, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut hub = Hub::start_with(b, &root, 1, &["--test-clock"]);
        hub.wait_ready(b, &socket);
        let mut editor = Client::open(b, &socket);
        editor.hello(b, &socket);
        editor.send(json!({"id": 1, "method": "subscribe"}));
        assert_eq!(editor.answer(1).0["result"], json!(true));
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        c.send(json!({"id": 1, "method": "agents/start",
        "params": {"profile": "mock", "cwd": root.dir.path().join("h")}}));
        let (started, _) = c.answer(1);
        let sid = started["result"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{started}: {}", hub.stderr_text(b)))
            .to_string();
        let is_update = |v: &Value| v["event"] == "agent" && v["data"]["id"] == sid.as_str();
        let mut advance = |id: u64, ms: u64| {
            c.send(json!({"id": id, "method": "__test_advance", "params": {"ms": ms}}));
            c.answer(id).0["result"].clone()
        };
        // An advance returns once what it woke has run: an update it caused is queued on the editor's connection before
        // the advance is answered, so a ping sent after the answer comes back behind it.
        let a = advance(2, 49);
        assert_eq!(
            (a["now_ms"].clone(), a["busy"].clone()),
            (json!(49), json!([])),
            "{a}"
        );
        editor.send(json!({"id": 2, "method": "ping"}));
        let (_, before) = editor.answer(2);
        assert!(
            !before.iter().any(is_update),
            "an update before 50 ms: {before:?}"
        );
        let a = advance(3, 1);
        assert_eq!(
            (a["now_ms"].clone(), a["busy"].clone()),
            (json!(50), json!([])),
            "{a}"
        );
        assert!(a["woken"].as_u64().unwrap() >= 1, "{a}");
        editor.send(json!({"id": 3, "method": "ping"}));
        let (_, before) = editor.answer(3);
        assert!(
            before.iter().any(is_update),
            "no update at 50 ms: {before:?}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// What a live hub answers `agents/list` and `agents/get` with passes the registry's own check of those results
/// (R-FIX-M3: the hub builds its snapshots typed and in-process, so one session can never make the whole answer fail the
/// check; a drift between a snapshot and the registry's type fails here).
#[cfg(feature = "test-hooks")]
#[test]
fn every_snapshot_the_hub_builds_passes_the_registry_check() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        let settings = config.join("settings.toml");
        eitri::fs::write(
            b,
            &settings,
            format!(
                "agents.profiles.mock.command = [{:?}, \"acp\", \"--as\", \"claude\"]\n",
                mock_binary(b).display().to_string()
            ),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &settings, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        let mut sids = Vec::new();
        for n in 1..=2u64 {
            c.send(json!({"id": n, "method": "agents/start",
            "params": {"profile": "mock", "cwd": root.dir.path().join("h")}}));
            let (started, _) = c.answer(n);
            sids.push(
                started["result"]["id"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{started}: {}", hub.stderr_text(b)))
                    .to_string(),
            );
        }
        c.send(json!({"id": 10, "method": "agents/list"}));
        let list = c.answer(10).0["result"].clone();
        assert_eq!(list["sessions"].as_array().map(Vec::len), Some(2), "{list}");
        let m = runstav::registry::find("agents/list").unwrap();
        assert!((m.check_result)(&list).is_ok(), "{list}");
        for (i, sid) in sids.iter().enumerate() {
            let id = 20 + i as u64;
            c.send(json!({"id": id, "method": "agents/get", "params": {"id": sid}}));
            let got = c.answer(id).0["result"].clone();
            let m = runstav::registry::find("agents/get").unwrap();
            assert!((m.check_result)(&got).is_ok(), "{got}");
        }
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn the_lines_a_client_sent_before_it_left_are_served() {
    saman::entry(|b| {
        // A client asks for a flood, sends one more line once the hub is busy with it, and leaves without reading: the
        // flood's writes to it fail, and the line it sent is served all the same (a CLI's `exec/stop` as it exits, behind
        // answers it no longer reads).  The line is a refusal (a user method on a service connection), which `status`
        // counts.  The hub picks between a closed connection and its next line at random, so it is tried 20 times.
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let refusals = |socket: &Path| {
            let mut c = Client::open(b, socket);
            c.send(json!({"id": 1, "method": "status"}));
            c.answer(1).0["result"]["refusals"]["count"]
                .as_u64()
                .unwrap()
        };
        for i in 1..=20u64 {
            let mut c = Client::open(b, &socket);
            assert_eq!(c.line().unwrap()["event"], "challenge");
            c.send(
                json!({"id": 1, "method": "__test_flood", "params": {"lines": 200, "size": 64}}),
            );
            // the flood is under way, so the next line waits in the socket while the hub writes to a client that left
            assert_eq!(c.line().unwrap()["event"], "flood");
            c.send(json!({"id": 2, "method": "gateway/keys-held"}));
            drop(c);
            // the hub says nothing when it served the line: `status` is asked again until it counts it (`FAILED_AFTER`
            // only bounds a failure)
            skuld::wait_until(
                &format!("run {i}: the line sent before leaving is served"),
                FAILED_AFTER.as_secs(),
                || (refusals(&socket) >= i).then_some(()),
            );
        }
        hub.end(b);
    })
    .unwrap();
}

/// The text of the files LISTED, in name order; one that is gone when it is read (an atomic write's temporary name
/// that was renamed after the listing) is not there.
#[cfg(feature = "test-hooks")]
fn read_listed(b: &saman::Blocking, mut files: Vec<std::path::PathBuf>) -> String {
    files.sort();
    files
        .iter()
        .filter_map(|p| match eitri::fs::read_to_string(b, p) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => panic!("cannot read {}: {e}", p.display()),
        })
        .collect()
}

/// The text of every file in the hub's log folder DIR now.
#[cfg(feature = "test-hooks")]
fn log_text(b: &saman::Blocking, dir: impl AsRef<Path>) -> String {
    read_listed(
        b,
        eitri::fs::read_dir(b, dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect(),
    )
}

// a file listed and then removed (the order a rename makes) is read as not there, not as a failure
#[cfg(feature = "test-hooks")]
#[test]
fn a_listed_log_file_that_is_gone_is_not_there() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.log"), dir.path().join("b.log.tmp"));
        eitri::fs::write(b2, &a, "kept\n").unwrap();
        eitri::fs::write(b2, &b, "renamed away\n").unwrap();
        let listed: Vec<_> = eitri::fs::read_dir(b2, dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        eitri::fs::remove_file(b2, &b).unwrap();
        assert_eq!(read_listed(b2, listed), "kept\n");
    })
    .unwrap();
}

/// The hub's config folder under ROOT, which a new home does not have ([`Root::new`]).
#[cfg(feature = "test-hooks")]
fn config_folder(root: &Root) -> std::path::PathBuf {
    root.dir.path().join("h/c")
}

/// The config folder of ROOT made, with one personal file opted in: the opt-ins' file comes into it whole.
#[cfg(feature = "test-hooks")]
fn opt_a_file_in(b: &saman::Blocking, root: &Root) {
    let home = root.dir.path().join("h");
    let notes = home.join("org/reading.org");
    eitri::fs::create_dir_all(b, home.join("org")).unwrap();
    eitri::fs::write(b, &notes, "* to read\n").unwrap();
    let whole = home.join("allow.json");
    eitri::fs::write(
        b,
        &whole,
        json!({"version": 1, "paths": [notes]}).to_string(),
    )
    .unwrap();
    eitri::fs::set_permissions(b, &whole, std::fs::Permissions::from_mode(0o600)).unwrap();
    eitri::fs::create_dir_all(b, config_folder(root)).unwrap();
    eitri::fs::rename(
        b,
        &whole,
        config_folder(root).join("personal-notes-allow.json"),
    )
    .unwrap();
}

/// A hub of ROOT whose start has ended (each of its tasks waits), and a client that hears its events.
#[cfg(feature = "test-hooks")]
fn settled_hub(b: &saman::Blocking, root: &Root) -> (Hub, Client) {
    let socket = root.socket(b);
    let mut hub = Hub::start_with(b, root, 1, &["--test-sequencer"]);
    hub.wait_ready(b, &socket);
    let seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut c = Client::gated(b, &socket, &seq);
    c.hello(b, &socket);
    c.send(json!({"id": 1, "method": "subscribe"}));
    assert_eq!(c.answer(1).0["result"], json!(true));
    c.send(json!({"id": 2, "method": "__test_barrier"}));
    let (settled, _) = c.answer(2);
    assert_eq!(settled["result"]["busy"], json!([]), "{settled}");
    (hub, c)
}

/// The text of the next notice of the opt-ins that C hears. The sequencer holds what a task of the hub writes until a
/// barrier, and a barrier does not wait for the OS's word of a change: so barriers are asked until one gives the notice.
#[cfg(feature = "test-hooks")]
fn opt_ins_notice(c: &mut Client) -> String {
    let mut id = 100;
    skuld::wait_until("the notice of the opt-ins", 30, || {
        id += 1;
        c.send(json!({"id": id, "method": "__test_barrier"}));
        let (_, before) = c.answer(id);
        before
            .iter()
            .find(|v| v["data"]["key"] == "privacy-opt-ins")
            .map(|v| v["data"]["text"].as_str().unwrap_or_default().to_owned())
    })
}

/// A new home has no config folder. The opt-ins that the user makes in it later, with the folder, are applied at once: the
/// hub hears of the folder's making (it had stopped to look, and to copy, at its start).
#[cfg(feature = "test-hooks")]
#[test]
fn the_opt_ins_apply_when_the_config_folder_is_made_after_the_start() {
    saman::entry(|b| {
        let root = Root::new(b);
        assert!(!eitri::fs::is_dir(b, config_folder(&root)));
        let (hub, mut c) = settled_hub(b, &root);
        opt_a_file_in(b, &root);
        assert_eq!(
            opt_ins_notice(&mut c),
            "personal-file opt-ins changed: +1 / −0"
        );
        hub.end(b);
    })
    .unwrap();
}

/// The config folder is removed and made again while the hub runs (a sync tool does it): the hub hears of the new one.
#[cfg(feature = "test-hooks")]
#[test]
fn the_opt_ins_apply_when_the_config_folder_is_made_again() {
    saman::entry(|b| {
        let root = Root::new(b);
        eitri::fs::create_dir_all(b, config_folder(&root)).unwrap();
        let (hub, mut c) = settled_hub(b, &root);
        eitri::fs::remove_dir_all(b, config_folder(&root)).unwrap();
        // the hub has looked after the folder went, so only the new folder can tell it
        c.send(json!({"id": 3, "method": "__test_barrier"}));
        assert_eq!(c.answer(3).0["result"]["busy"], json!([]));
        opt_a_file_in(b, &root);
        assert_eq!(
            opt_ins_notice(&mut c),
            "personal-file opt-ins changed: +1 / −0"
        );
        hub.end(b);
    })
    .unwrap();
}

/// A home with no config folder has its nightly copy too. The copy is due at the hub's first look: it has settled (the
/// test's setting) and it is noon where the hub runs, whatever the time of the machine.
#[cfg(feature = "test-hooks")]
#[test]
fn a_hub_with_no_config_folder_makes_its_nightly_copy() {
    saman::entry(|b| {
        let mut root = Root::new(b);
        let utc_hour = stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            / 3600
            % 24;
        root.extra.extend([
            ("DRGNX_TEST_BACKUP_SETTLE_SECS".into(), "0".into()),
            // POSIX counts hours west of UTC
            ("TZ".into(), format!("NOON{}", utc_hour - 12)),
        ]);
        let socket = root.socket(b);
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &socket);
        let backups = root.dir.path().join("d/backup");
        // a checked copy is renamed into place
        skuld::wait_until("the nightly copy of work.db", 30, || {
            eitri::fs::read_dir(b, &backups)
                .ok()?
                .filter_map(Result::ok)
                .any(|e| {
                    let name = e.file_name();
                    let name = name.to_string_lossy();
                    name.starts_with("work-") && name.ends_with(".db")
                })
                .then_some(())
        });
        assert!(!eitri::fs::is_dir(b, config_folder(&root)));
        hub.end(b);
    })
    .unwrap();
}

// a slow start names its step: each phase of the start says, in the log, how long it took and how long the start had run
#[cfg(feature = "test-hooks")]
#[test]
fn the_start_logs_each_of_its_phases_with_the_time_it_took() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start_with(b, &root, 1, &[]);
        hub.wait_ready(b, &socket);
        // the log's own thread writes the lines: the hub can answer before the last phase's line is in the file
        let text = skuld::wait_until("the last phase in the log", 30, || {
            let text = log_text(b, root.log_dir());
            text.contains("start: the gateway listens").then_some(text)
        });
        let mut at = 0;
        for phase in [
            "the stores opened",
            "the settings read",
            "the disk sources and the streams opened",
            "the plugins read",
            "the gateway listens",
        ] {
            let line = format!("start: {phase}");
            let Some(found) = text[at..].find(&line) else {
                panic!("the log has no `{line}` (after byte {at}):\n{text}");
            };
            at += found;
            let row = text[at..].lines().next().unwrap_or_default();
            assert!(
                row.contains("\"ms\":") && row.contains("\"total_ms\":"),
                "`{line}` gives no time: {row}"
            );
        }
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_hub_whose_store_is_slow_at_its_end_closes_its_connections_then_writes_its_queue() {
    saman::entry(|b| {
        // `shutdown`, with runtime.db's thread held by a job until SIGUSR1 and a write queued behind it
        // (`--test-hold-store`): each client still reads its end of file; the hub says the thread is still stopping and
        // waits for it, however long; released, it writes the queued write and ends
        use std::io::BufRead;
        let logs = |root: &Root| log_text(b, root.log_dir());
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-hold-store"]);
        hub.wait_ready(b, &socket);
        let mut editor = Client::open(b, &socket);
        editor.hello(b, &socket);
        editor.send(json!({"id": 1, "method": "subscribe"}));
        editor.answer(1);
        let mut control = Client::open(b, &socket);
        control.hello(b, &socket);
        control.send(json!({"id": 1, "method": "shutdown"}));
        control.answer(1);
        for (name, c) in [("editor", &mut editor), ("control", &mut control)] {
            // to the end of file; a read that runs out of time (`FAILED_AFTER`) is the failure
            loop {
                let mut line = String::new();
                match c.reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) => panic!(
                        "the {name}'s connection did not end: {e}\n{}",
                        hub.stderr_text(b)
                    ),
                }
            }
        }
        // the hub says nothing else while it waits: the log is looked at again until it names the thread (`FAILED_AFTER`
        // only bounds a failure); a line counts once it is whole (a JSON object ends with its brace), because the log is
        // read while the hub writes it
        skuld::wait_until(
            "the hub says runtime.db's thread still ends",
            FAILED_AFTER.as_secs(),
            || {
                logs(&root)
                    .lines()
                    .any(|l| {
                        l.contains("stop: owner still ends")
                            && l.contains("hub/stores/runtime.db's thread")
                            && l.ends_with('}')
                    })
                    .then_some(())
            },
        );
        assert!(
            hub.exited().is_none(),
            "the hub ended with a write still queued: {}",
            hub.stderr_text(b)
        );
        let log = logs(&root);
        let closed = log
            .find("closed a connection: the hub ends")
            .expect("the connections' close is logged");
        let stopping = log.find("stop: owner still ends").unwrap();
        assert!(closed < stopping, "the connections close first: {log}");
        // and it names the request that holds the thread (here the hold's own `read`)
        assert!(
            log.contains("running the request from crates/hub/holl/src/server.rs:"),
            "the note names what runtime.db's thread runs: {log}"
        );
        // released: the queued write is written, then the hub ends as asked
        unsafe { libc::kill(hub.pid() as i32, libc::SIGUSR1) };
        let status = hub.wait_exit(b);
        assert_eq!(status.code(), Some(0), "{}", hub.stderr_text(b));
        let db = urdr::open_readonly(&root.dir.path().join("s/drgnx/hub/runtime.db")).unwrap();
        assert_eq!(
            urdr::meta(&db, "test-hold-store").unwrap().as_deref(),
            Some("written"),
            "the write queued behind the held job: {}",
            logs(&root)
        );
        assert!(!logs(&root).contains("abandoned"), "nothing was abandoned");
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_second_sigterm_during_the_store_wait_abandons_it() {
    saman::entry(|b| {
        // SIGTERM ends the serving, with runtime.db's thread held by a job and a write queued behind it
        // (`--test-hold-store`); a second SIGTERM while the hub waits for that thread ends the wait: the hub says which
        // queue it abandoned and exits without it
        let logs = |root: &Root| log_text(b, root.log_dir());
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-hold-store"]);
        hub.wait_ready(b, &socket);
        unsafe { libc::kill(hub.pid() as i32, libc::SIGTERM) };
        // the log is looked at again until it names the thread (`FAILED_AFTER` only bounds a failure)
        skuld::wait_until(
            "the hub says runtime.db's thread still ends",
            FAILED_AFTER.as_secs(),
            || {
                logs(&root)
                    .contains("hub/stores/runtime.db's thread")
                    .then_some(())
                    .filter(|()| logs(&root).contains("stop: owner still ends"))
            },
        );
        assert!(
            hub.exited().is_none(),
            "the hub ended with a write still queued: {}",
            hub.stderr_text(b)
        );
        unsafe { libc::kill(hub.pid() as i32, libc::SIGTERM) };
        let status = hub.wait_exit(b);
        assert_eq!(status.code(), Some(0), "{}", hub.stderr_text(b));
        let log = logs(&root);
        assert!(
            log.contains(
                "SIGTERM: what the stop still waits for is abandoned at the user's request"
            ),
            "{log}"
        );
        // the tree's own line for the owner: it ended abandoned, not cleanly
        assert!(
            log.lines()
                .any(|l| l.contains("stop: owner did not end cleanly")
                    && l.contains("hub/stores/runtime.db's thread")
                    && l.contains("abandoned")),
            "{log}"
        );
        let db = urdr::open_readonly(&root.dir.path().join("s/drgnx/hub/runtime.db")).unwrap();
        assert_eq!(
            urdr::meta(&db, "test-hold-store").unwrap(),
            None,
            "the write queued behind the held job was abandoned: {log}"
        );
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn every_owner_the_hub_starts_ends_with_the_hub() {
    saman::entry(|b| {
        // the hub's stop tree lists each owner it ended, one log line each (`stop: owner ended`, or `stop: owner kept` with the
        // reason for one that stays on purpose): a fixed list of the owners every hub starts is looked for by name, none ended
        // uncleanly, and the named threads of the standard (`saman::live_threads`) that still run after the tree are logged:
        // none of the queue's, none of a store's
        let logs = |root: &Root| log_text(b, root.log_dir());
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start_with(b, &root, 1, &[]);
        hub.wait_ready(b, &socket);
        unsafe { libc::kill(hub.pid() as i32, libc::SIGTERM) };
        let status = hub.wait_exit(b);
        assert_eq!(status.code(), Some(0), "{}", hub.stderr_text(b));
        let log = logs(&root);
        let ended = |name: &str| {
            log.lines().any(|l| {
                (l.contains("stop: owner ended") || l.contains("stop: owner kept"))
                    && l.contains(&format!("hub/{name}\""))
            })
        };
        for name in [
            "stores/runtime.db's thread",
            "stores/decisions.db's thread",
            "stores/work.db's writer thread",
            "work-db",
            "proc-rows",
            "search-projects",
            "wake:run",
            "wake:watch",
            "orch:evidence",
            "deliver:run",
            "machines:run",
            "say:run",
            "lifecycle:bounds",
            "server:watch-deny-list",
            "server:watch-schema",
            "coord:broadcast-events",
            "records:mirrors",
            "past:follow",
            "pair:follow-matrix",
            "runner:tick",
            "supervisor:run",
            "manager:run",
            "idle:run",
            "control:publish",
            "server:backup-copy",
            "server:embed-step",
            "hub-control",
            "terminals",
            "stall-watchdog",
            "gateway-tcp",
            "session-sockets",
            "settings:watch",
            "streams:note",
            "service:index",
            "service:runners",
            "browser:nevers",
            "browser:host-addrs-thread",
        ] {
            assert!(ended(name), "{name} has no end line in the stop: {log}");
        }
        assert!(
            !log.contains("stop: owner did not end cleanly"),
            "an owner did not end cleanly: {log}"
        );
        let line = log
            .lines()
            .find(|l| l.contains("stop: the tree ended"))
            .unwrap_or_else(|| panic!("the stop says what ran after the tree: {log}"));
        for thread in [
            "runners-queue",
            "queue-files",
            "queue-disk",
            "jobs-writer",
            "urdr:work.db",
        ] {
            assert!(
                !line.contains(thread),
                "the thread {thread} still runs after the tree: {line}"
            );
        }
        hub.end(b);
    })
    .unwrap();
}

/// `ratatoskr stop`/`ensure` in ROOT's environment, with ARGS.
#[cfg(feature = "test-hooks")]
fn cli(b: &saman::Blocking, root: &Root, args: &[&str]) -> holl::proc::Output {
    holl::proc::Command::new(BIN)
        .args(args)
        .env_clear()
        .envs(root.vars())
        .output(b)
        .unwrap()
}

/// `ensure` in ROOT, then `stop` of the hub it started (none: nothing to stop): what `ensure` answered. The socket's folder
/// is there first, as after any earlier start: the wait for the new hub watches it.
#[cfg(feature = "test-hooks")]
fn ensure_then_stop(b: &saman::Blocking, root: &Root) -> holl::proc::Output {
    paths::private_dir(b, root.socket(b).parent().unwrap()).unwrap();
    let budget = FAILED_AFTER.as_secs().to_string();
    let out = cli(b, root, &["ensure", "--timeout", &budget]);
    let stopped = cli(b, root, &["stop", "--timeout", &budget]);
    assert_eq!(stopped.status.code(), Some(0), "{stopped:?}");
    out
}

// [D] the real binary (the fleet's update row of 2026-12-23): a data folder that others can read is one in which the
// update's lock is not believed. An `ensure` makes it private, says so, and starts the hub; the next one says nothing. The
// folder above it keeps its mode
#[cfg(feature = "test-hooks")]
#[test]
fn an_ensure_makes_a_data_folder_that_others_can_read_private() {
    saman::entry(|b| {
        let root = Root::new(b);
        let data = root.dir.path().join("d");
        let open = std::fs::Permissions::from_mode(0o755);
        eitri::fs::set_permissions(b, &data, open.clone()).unwrap();
        eitri::fs::set_permissions(b, root.dir.path(), open).unwrap();
        let out = ensure_then_stop(b, &root);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert_eq!(mode(b, &data), 0o700, "{said}");
        assert_eq!(mode(b, root.dir.path()), 0o755, "not the folder above it");
        let line = format!("{} is now private (mode 700, it was 755)", data.display());
        assert_eq!(said.matches(&line).count(), 1, "{said}");
        let out = ensure_then_stop(b, &root);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert!(!said.contains("is now private"), "{said}");
    })
    .unwrap();
}

// [D] the real binary: what an `ensure` waited for is in the log of the hub that it started, which the hub writes; the
// `ensure` of an update (its pid in the variable) says it to the update too, and a user's own says nothing
#[cfg(feature = "test-hooks")]
#[test]
fn the_waits_of_an_ensure_are_in_the_hubs_log() {
    saman::entry(|b| {
        let root = Root::new(b);
        paths::private_dir(b, root.socket(b).parent().unwrap()).unwrap();
        let out = ensure_then_stop(b, &root);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert!(!said.contains(kvedja::supervise::WAITED), "{said}");
        let first = root.logs(b).matches(kvedja::supervise::WAITED).count();
        assert!(first > 0, "{}", root.logs(b));
        let budget = FAILED_AFTER.as_secs().to_string();
        let out = holl::proc::Command::new(BIN)
            .args(["ensure", "--timeout", &budget])
            .env_clear()
            .envs(root.vars())
            .env(
                kvedja::supervise::UPDATE_PID_VAR,
                std::process::id().to_string(),
            )
            .output(b)
            .unwrap();
        let stopped = cli(b, &root, &["stop", "--timeout", &budget]);
        assert_eq!(stopped.status.code(), Some(0), "{stopped:?}");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.contains(kvedja::supervise::WAITED), "{said}");
    })
    .unwrap();
}

// [D] the real binary: an update's lock that cannot be read ends the `ensure` with its own words, and no hub starts beside
// an update that may run
#[cfg(feature = "test-hooks")]
#[test]
fn an_ensure_that_cannot_read_the_updates_lock_starts_no_hub() {
    saman::entry(|b| {
        let root = Root::new(b);
        let data = root.dir.path().join("d");
        paths::private_dir(b, &data).unwrap();
        // a link is never followed to a lock
        let elsewhere = root.dir.path().join("elsewhere");
        eitri::fs::write(b, &elsewhere, "").unwrap();
        eitri::fs::symlink(b, &elsewhere, data.join("update.lock")).unwrap();
        let out = ensure_then_stop(b, &root);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{said}");
        assert!(said.contains("the update's lock cannot be read"), "{said}");
        assert!(
            !eitri::fs::present(b, data.join(urdr::graph::WORK_DB)),
            "a hub started"
        );
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn stop_answers_when_the_hub_stopped_serving_and_its_store_finishes_under_the_lock() {
    saman::entry(|b| {
        // a hub with runtime.db's thread held at its end and a write queued behind it (`--test-hold-store`): `stop` answers
        // once the hub serves no more and has marked its lock stopping, though the hub still holds the lock; the hub still
        // writes, under the lock, and `ensure` meanwhile starts no second hub on its store; released, the queued write is
        // written and the hub ends 0, nothing abandoned.  The store is held until SIGUSR1, so a `stop` that waited for the
        // lock's release would never answer: its budget is `FAILED_AFTER`, which only bounds that failure.
        let root = Root::new(b);
        let socket = root.socket(b);
        let lock = paths::lock_path(&socket);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-hold-store"]);
        hub.wait_ready(b, &socket);
        let budget = FAILED_AFTER.as_secs().to_string();
        let out = cli(b, &root, &["stop", "--timeout", &budget]);
        assert_eq!(out.status.code(), Some(0), "{out:?} {}", hub.stderr_text(b));
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains(&format!("stopped Ratatoskr (pid {})", hub.pid())),
            "{out:?}"
        );
        assert!(
            !eitri::fs::present(b, &socket) && !ping(b, &socket),
            "nothing serves"
        );
        assert!(
            hub.exited().is_none(),
            "the hub ended with a write still queued: {}",
            hub.stderr_text(b)
        );
        // the hold is in place (its SIGUSR1 handler too) once the hub says the thread is still stopping
        let logs = |root: &Root| -> String {
            eitri::fs::read_dir(b, root.log_dir())
                .unwrap()
                .map(|e| eitri::fs::read_to_string(b, e.unwrap().path()).unwrap())
                .collect()
        };
        skuld::wait_until(
            "the hub says runtime.db's thread still ends",
            FAILED_AFTER.as_secs(),
            || {
                logs(&root)
                    .contains("hub/stores/runtime.db's thread")
                    .then_some(())
                    .filter(|()| logs(&root).contains("stop: owner still ends"))
            },
        );
        let text = eitri::fs::read_to_string(b, &lock).unwrap();
        assert!(
            text.starts_with(&format!("{} ", hub.pid())) && text.trim_end().ends_with(" stopping"),
            "the lock says the hub is stopping: {text:?}"
        );
        let out = cli(b, &root, &["ensure", "--timeout", "1"]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains(&format!("a hub is ending here (pid {})", hub.pid())),
            "{out:?}"
        );
        assert!(!ping(b, &socket), "no second hub started");
        assert_eq!(
            eitri::fs::read_to_string(b, &lock).unwrap(),
            text,
            "the lock is still the ending hub's"
        );
        unsafe { libc::kill(hub.pid() as i32, libc::SIGUSR1) };
        assert_eq!(hub.wait_exit(b).code(), Some(0), "{}", hub.stderr_text(b));
        let logs = logs(&root);
        let closed = logs
            .find("stopping: the connections closed")
            .expect("the stages are logged");
        let ended = logs
            .find("stopping: the tree stopped")
            .expect("the stages are logged");
        assert!(closed < ended, "{logs}");
        assert!(!logs.contains("abandoned"), "nothing was abandoned: {logs}");
        let db = urdr::open_readonly(&root.dir.path().join("s/drgnx/hub/runtime.db")).unwrap();
        assert_eq!(
            urdr::meta(&db, "test-hold-store").unwrap().as_deref(),
            Some("written"),
            "the write queued behind the held job: {logs}"
        );
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn stop_signals_a_hub_that_ignores_shutdown() {
    saman::entry(|b| {
        // `shutdown` is answered and ignored (`--test-ignore-shutdown`): `stop` waits its budget for the mark, then sends
        // SIGTERM to the process listening on the socket and answers once that hub marked its lock stopping.  Each wait has
        // its own deadline of the same `--timeout`, so the first always elapses: `FAILED_AFTER` is what reaching the signal
        // costs, and it is also the second wait's budget (no wall delay is put in the hub's end: how long it takes does not
        // matter to the row).
        let root = Root::new(b);
        let socket = root.socket(b);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-ignore-shutdown"]);
        hub.wait_ready(b, &socket);
        let budget = FAILED_AFTER.as_secs().to_string();
        let out = cli(b, &root, &["stop", "--timeout", &budget]);
        assert_eq!(out.status.code(), Some(0), "{out:?} {}", hub.stderr_text(b));
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(&format!(
                "stopped Ratatoskr (pid {}, by SIGTERM)",
                hub.pid()
            )),
            "{out:?}"
        );
        assert_eq!(hub.wait_exit(b).code(), Some(0), "{}", hub.stderr_text(b));
        assert!(!ping(b, &socket), "nothing serves");
        hub.end(b);
    })
    .unwrap();
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_stopping_hub_that_is_killed_leaves_ensure_nothing_to_wait_for() {
    saman::entry(|b| {
        // the stopping hub of the row above dies (SIGKILL) while its store is held: its lock went with it, so `ensure`
        // starts a hub within its usual budget instead of waiting for a mark nobody holds.  The hub is stopped by its
        // SIGTERM and the row waits for the stopping mark itself (`FAILED_AFTER` only bounds a failure), not for `stop`'s
        // 2 s: how soon a hub stops is the row above's claim, and the row holds however long the stop takes.
        let root = Root::new(b);
        let socket = root.socket(b);
        let lock = paths::lock_path(&socket);
        let mut hub = Hub::start_with(b, &root, 1, &["--test-hold-store"]);
        hub.wait_ready(b, &socket);
        unsafe { libc::kill(hub.pid() as i32, libc::SIGTERM) };
        skuld::wait_until(
            "the hub marks its lock stopping",
            FAILED_AFTER.as_secs(),
            || {
                eitri::fs::read_to_string(b, &lock)
                    .ok()
                    .filter(|t| t.trim_end().ends_with(" stopping"))
                    .map(|_| ())
            },
        );
        unsafe { libc::kill(hub.pid() as i32, libc::SIGKILL) };
        hub.wait_exit(b);
        assert!(
            eitri::fs::read_to_string(b, paths::lock_path(&socket))
                .unwrap()
                .trim_end()
                .ends_with(" stopping"),
            "the dead hub's file still says stopping"
        );
        // `ensure` and `stop` answer at the hub's readiness and its mark: their budget only bounds a failure (an `ensure`
        // that waited for the dead hub's mark would never answer 0)
        let budget = FAILED_AFTER.as_secs().to_string();
        let out = cli(b, &root, &["ensure", "--timeout", &budget]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(ping(b, &socket), "a hub serves again");
        let out = cli(b, &root, &["stop", "--timeout", &budget]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        hub.end(b);
    })
    .unwrap();
}

/// The image PID runs: `/proc/PID/exe` on Linux; macOS has no `/proc`, so `proc_pidpath`.
#[cfg(target_os = "linux")]
fn image_of(b: &saman::Blocking, pid: u32) -> std::path::PathBuf {
    eitri::fs::read_link(b, format!("/proc/{pid}/exe")).unwrap()
}

#[cfg(target_os = "macos")]
fn image_of(_b: &saman::Blocking, pid: u32) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for the length passed.
    let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    assert!(
        n > 0,
        "proc_pidpath({pid}): {}",
        std::io::Error::last_os_error()
    );
    buf.truncate(n as usize);
    std::ffi::OsString::from_vec(buf).into()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_child_is_its_image_once_the_exec_handshake_ends() {
    saman::entry(|b2| {
        use support::ExecHandshake;
        // many spawns at once: `Command::spawn` can return before the exec, and the more threads fork, the likelier
        let threads: Vec<_> = (0..8)
            .map(|_| {
                saman::spawn_thread("exec-handshake", |b| {
                    let mut early = 0;
                    for _ in 0..100 {
                        let mut cmd = Command::new("/bin/sleep");
                        cmd.arg("60");
                        let (mut child, exec) = ExecHandshake::spawn(b, &mut cmd).unwrap();
                        exec.wait(b);
                        let exe = image_of(b, child.id());
                        early += usize::from(exe.file_name().unwrap() != "sleep");
                        annall::done(child.kill(), "server");
                        annall::done(child.wait(), "server");
                    }
                    early
                })
                .unwrap()
            })
            .collect();
        let early: usize = threads
            .into_iter()
            .map(|t| saman::join(b2, t).unwrap())
            .sum();
        assert_eq!(
            early, 0,
            "children still the test binary after the exec handshake"
        );
    })
    .unwrap();
}
