//! The search as a process of its own, against the real binary: which process has the stores, and what a client sees when
//! that process ends and starts again.
//!
//! test-pattern: handshake (C): `services/list` says when the process runs, and each question answers from the index
//! (`skuld::wait_until`, whose deadline only bounds a failure).
#![cfg(feature = "test-hooks")]

use crate::search_deny::{Asks, project, ready};
use crate::support::{FAILED_AFTER, Root};
use kvedja::control::client::{ask, ctl_of};
use serde_json::{Value, json};
use std::io::BufRead as _;
use std::path::Path;

/// The entry of the search in `services/list`; null when the hub keeps no such process.
fn service(asks: &mut Asks) -> Value {
    let listed = asks.call("services/list", json!({}));
    let mut all = listed["result"]["services"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    all.retain(|s| s["service"] == "index");
    all.pop().unwrap_or_default()
}

/// The process of the search once it runs, and it is another one than NOT.
fn running(asks: &mut Asks, not: u32) -> u32 {
    skuld::wait_until("the search runs", FAILED_AFTER.as_secs(), || {
        let s = service(asks);
        let pid = u32::try_from(s["pid"].as_u64()?).ok()?;
        (s["state"] == "running" && pid != not).then_some(pid)
    })
}

fn kill(pid: u32) {
    let pid = i32::try_from(pid).expect("a pid");
    // SAFETY: a signal to the process the hub named as its service; no memory is touched
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
}

fn symbols(asks: &mut Asks, root: &Path, name: &str) -> Value {
    asks.call("search/symbols", json!({"root": root, "name": name}))
}

/// The first answer to a question for NAME that is not "the search is not there".
fn first_answer(asks: &mut Asks, root: &Path, name: &str) -> Value {
    skuld::wait_until("the search answers", FAILED_AFTER.as_secs(), || {
        let a = symbols(asks, root, name);
        (a["error"]["code"] != "unavailable").then_some(a)
    })
}

/// The stores under DIR that the process PID has open, by their paths. SQLite holds a lock on the `-shm` file of a store as
/// long as a process has it open, and `/proc/locks` names the process of each lock. (The list of the open files of the hub and
/// its services is closed to other processes.)
#[cfg(target_os = "linux")]
fn stores_of(b: &saman::Blocking, dir: &Path, pid: u32) -> Vec<String> {
    use std::os::unix::fs::MetadataExt as _;
    // `1: POSIX  ADVISORY  READ 1234 00:2f:5678 128 128`
    let locks = eitri::read_string(b, Path::new("/proc/locks"), 1 << 20).unwrap();
    let held: Vec<u64> = locks
        .lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let at = words.iter().position(|w| *w == pid.to_string())?;
            words.get(at + 1)?.rsplit(':').next()?.parse().ok()
        })
        .collect();
    let (mut dirs, mut open) = (vec![dir.to_path_buf()], Vec::new());
    while let Some(dir) = dirs.pop() {
        for entry in eitri::fs::read_dir(b, dir).unwrap().flatten() {
            let path = entry.path();
            // one that is gone by now is no store
            let Ok(is) = eitri::fs::symlink_metadata(b, &path) else {
                continue;
            };
            if is.is_dir() {
                dirs.push(path);
            } else if held.contains(&is.ino())
                && let Some(store) = path.to_string_lossy().strip_suffix("-shm")
            {
                open.push(store.to_owned());
            }
        }
    }
    open.sort();
    open
}

/// Pattern C. One process writes the stores of the search: its own. The hub has none of them open, also after it answered.
#[cfg(target_os = "linux")]
#[test]
fn only_the_process_of_the_search_has_its_stores_open() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        let pid = running(&mut asks, 0);
        asks.indexed(&proj, "quokka_dig");
        let has = |open: &[String], part: &str| open.iter().any(|at| at.contains(part));
        let of_search = stores_of(b, root.dir.path(), pid);
        assert!(has(&of_search, "/search.db"), "{of_search:?}");
        assert!(has(&of_search, "/code/"), "{of_search:?}");
        let of_hub = stores_of(b, root.dir.path(), hub.pid());
        assert!(has(&of_hub, "/runtime.db"), "{of_hub:?}");
        let both = of_hub.iter().any(|at| of_search.contains(at));
        assert!(!both, "the hub: {of_hub:?}, its search: {of_search:?}");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The report of the process of the search names the graph that it keeps: none before a map, some after it, and
/// none once a save moved the index.
#[test]
fn the_index_names_its_graph_after_a_map() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        running(&mut asks, 0);
        asks.indexed(&proj, "quokka_dig");
        let ctl = ctl_of(&runstav::paths::service_socket(&root.socket(b), "index"));
        let named = |name: &str| {
            skuld::wait_until("the search says its memory", FAILED_AFTER.as_secs(), || {
                let said = ask(b, &ctl, "memory-own", FAILED_AFTER).ok()?;
                let owners = said["owners"].as_array()?;
                owners.iter().find(|o| o["name"] == name)?["bytes"].as_u64()
            })
        };
        // the owner is in the report; its list is empty until the first fold (hrafn's own test counts its bytes)
        named("search snapshots");
        assert_eq!(named("search graph"), 0, "before a map");
        let map = asks.call("search/map", json!({"root": proj, "budget": 4000}));
        assert!(map["result"].to_string().contains("quokka_dig"), "{map}");
        assert!(named("search graph") > 0, "after a map");
        eitri::fs::write(b, proj.join("src/new.rs"), "pub fn stoat_leap() {}\n").unwrap();
        asks.indexed(&proj, "stoat_leap");
        assert_eq!(named("search graph"), 0, "after a save");
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The process ends: a question says so at once, a read and the hub's status still answer, and nobody has to do
/// anything. The new process opens the project with no question asked, and the first answer is the one from before.
#[test]
fn the_search_comes_back_with_its_projects_after_its_process_ends() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        let old = running(&mut asks, 0);
        asks.indexed(&proj, "quokka_dig");
        let before = symbols(&mut asks, &proj, "quokka_dig");

        kill(old);
        let a = symbols(&mut asks, &proj, "quokka_dig");
        assert_eq!(a["error"]["code"], "unavailable", "{a}");
        assert_eq!(a["error"]["data"]["service"], "index", "{a}");
        let read = asks.call(
            "search/read",
            json!({"root": proj, "path": "den/burrow.rs"}),
        );
        assert!(read["result"].to_string().contains("quokka_dig"), "{read}");
        let status = asks.call("status", json!({}));
        assert!(status["result"]["pid"].is_number(), "{status}");

        // a command has nobody to ask it again: it waits for the search
        let asked = holl::proc::Command::new(env!("CARGO_BIN_EXE_drgnx"))
            .args(["search", "symbols"])
            .arg(&proj)
            .arg("quokka_dig")
            .env_clear()
            .envs(root.vars())
            .output(b)
            .unwrap();
        let (out, err) = (
            String::from_utf8_lossy(&asked.stdout),
            String::from_utf8_lossy(&asked.stderr),
        );
        assert!(out.contains("burrow.rs"), "{out}\n{err}");

        running(&mut asks, old);
        skuld::wait_until(
            "the project is watched again",
            FAILED_AFTER.as_secs(),
            || {
                let status = asks.call("status", json!({}));
                let watched = status["result"]["watch"]["projects"].as_array()?.len();
                (watched == 1).then_some(())
            },
        );
        let after = symbols(&mut asks, &proj, "quokka_dig");
        assert_eq!(after["result"]["symbols"], before["result"]["symbols"]);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A process that ends again and again stays down, and the question says what starts it: that action ends no
/// agent, as a restart of the hub would. The projects open again after it, and the ends from before count no more.
#[test]
fn the_user_starts_a_search_that_is_down_again() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        let mut pid = running(&mut asks, 0);
        asks.indexed(&proj, "quokka_dig");
        // the hub starts it again this many times within a minute, and the end after them is one too many
        let ends = saman::supervise::INTENSITY + 1;
        for n in 1..=ends {
            // the project is open: an end during its open would be the project's, and those do not put the search down
            let a = first_answer(&mut asks, &proj, "quokka_dig");
            assert!(a.get("error").is_none(), "{a}");
            kill(pid);
            if n < ends {
                pid = running(&mut asks, pid);
            }
        }
        skuld::wait_until("the search is down", FAILED_AFTER.as_secs(), || {
            (service(&mut asks)["state"] == "down").then_some(())
        });
        let a = symbols(&mut asks, &proj, "quokka_dig");
        assert_eq!(a["error"]["code"], "unavailable", "{a}");
        let said = a["error"]["message"].as_str().unwrap_or_default();
        assert!(said.contains("drgnx services restart index"), "{a}");

        let done = asks.call("services/restart", json!({"service": "index"}));
        assert!(done.get("error").is_none(), "{done}");
        pid = running(&mut asks, pid);
        let a = first_answer(&mut asks, &proj, "quokka_dig");
        assert_eq!(
            a["result"]["symbols"].as_array().map(Vec::len),
            Some(1),
            "{a}"
        );
        for _ in 1..ends {
            kill(pid);
            pid = running(&mut asks, pid);
            let a = first_answer(&mut asks, &proj, "quokka_dig");
            assert!(a.get("error").is_none(), "{a}");
        }
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The list of what the user keeps out gets a line while the search has no process: the new process has the list
/// of now, not the one of the process before it, and its index still holds the file's rows.
#[test]
fn a_file_denied_while_the_search_was_gone_is_not_in_its_first_answer() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        let old = running(&mut asks, 0);
        asks.indexed(&proj, "quokka_dig");

        kill(old);
        crate::search_deny::deny(b, &root, "file", &proj.join("den/burrow.rs"));
        asks.reload();
        let a = first_answer(&mut asks, &proj, "quokka_dig");
        assert_eq!(a["result"]["symbols"], json!([]), "{a}");
        running(&mut asks, old);
        assert_eq!(
            asks.shown_by(&proj, "den/burrow.rs", "quokka_dig"),
            Vec::<String>::new()
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The process gets the variables that the search reads, by their names, and no other of the hub's: not the
/// repository of a git hook, not a config that can hold a token, and not the key of a provider. The process says it itself:
/// its environment is closed to other processes.
#[test]
fn the_process_of_the_search_gets_the_variables_that_it_reads() {
    const CROSS: [&str; 6] = [
        "CUDA_VISIBLE_DEVICES",
        "ROCR_VISIBLE_DEVICES",
        "HIP_VISIBLE_DEVICES",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_NOSYSTEM",
    ];
    const STAY: [&str; 7] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "OF_A_PROVIDER_KEY",
    ];
    saman::entry(|b| {
        let mut root = Root::new(b);
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        eitri::fs::write(
            b,
            config.join("settings.toml"),
            "[ai.providers.mine]\nname = \"Mine\"\nkind = \"openai\"\n\
             url = \"https://example.invalid/v1\"\nkey_env = \"OF_A_PROVIDER_KEY\"\n",
        )
        .unwrap();
        for name in CROSS.iter().chain(&STAY) {
            // each value is right for git: the hub's own git reads some of them
            let value = match *name {
                "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM" => "/dev/null",
                "GIT_CONFIG_KEY_0" => "user.name",
                _ => "1",
            };
            root.extra.push(((*name).into(), value.into()));
        }
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        running(&mut asks, 0);
        let names: Vec<&str> = CROSS.into_iter().chain(STAY).collect();
        let a = asks.call("__test_env", json!({"names": names}));
        assert_eq!(a["result"]["set"], json!(CROSS), "{a}");
        hub.end(b);
    })
    .unwrap();
}

/// Catches: a search that goes to a model's host past the user's proxy, and a proxy that does not get the user's name and
/// password. The process has no proxy in its environment: the hub hands it over the link.
#[test]
fn a_download_of_the_search_goes_through_the_hubs_proxy() {
    saman::entry(|b| {
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = proxy.local_addr().unwrap().port();
        let (asked, heard) = std::sync::mpsc::channel();
        saman::spawn_thread("test-proxy", move |_b| {
            let (client, _) = proxy.accept().unwrap();
            let head: Vec<String> = std::io::BufReader::new(client)
                .lines()
                .map_while(Result::ok)
                .take_while(|l| !l.is_empty())
                .collect();
            annall::done(asked.send(head.join("\n")), "test-proxy");
        })
        .unwrap();
        let mut root = Root::new(b);
        let url = format!("http://someone:hunter2@127.0.0.1:{port}");
        root.extra.push(("HTTPS_PROXY".into(), url));
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        eitri::fs::write(
            b,
            config.join("settings.toml"),
            "search.model-mirror = \"https://models.invalid\"\n",
        )
        .unwrap();
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        running(&mut asks, 0);
        let env = asks.call("__test_env", json!({"names": ["HTTPS_PROXY"]}));
        assert_eq!(env["result"]["set"], json!([]), "{env}");
        let tiny = &muninn::search::TEST_TINY;
        let a = asks.call(
            "search/model-download",
            json!({"model": tiny.id, "consent": {"bytes": hrafn_embed::download_bytes(tiny)}}),
        );
        assert_eq!(a["result"]["started"], true, "{a}");
        let head =
            saman::recv_timeout(b, &heard, FAILED_AFTER).expect("the download asks the proxy");
        assert!(head.starts_with("CONNECT models.invalid:443 "), "{head}");
        // `someone:hunter2`
        assert!(head.contains("c29tZW9uZTpodW50ZXIy"), "{head}");
        hub.end(b);
    })
    .unwrap();
}
