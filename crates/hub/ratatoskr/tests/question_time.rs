//! How long a question to the search takes for its client: from the request on the hub's socket to the answer, on the warm
//! index of one project that is the same in each run. Six kinds of question are asked in turns, so a load of the machine
//! falls on all of them. The row prints the median and the 95th percentile of each kind and judges neither. Two builds are
//! compared in one run: `DRGNX_TIME_HUBS=OLD:NEW` names their hub binaries, and each question goes to both in turns.
//!
//! The hub needs the test run's grammars (`DRGNX_PACK_GRAMMARS`): a symbol of a Rust file is found with them only. The
//! vectors are the mock server's, so no GPU and no model takes part.
//!
//! test-pattern: handshake (C): the index is asked until it lags no more; the figures are of the real clock.
#![cfg(feature = "test-hooks")]

use crate::search_prefer::Server;
use crate::support::{BIN, Client, Hub, Root, SETTLED_AFTER, wait_with_hub};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The project: this many files with [`FNS`] functions each, each of which calls one of the next file.
const FILES: usize = 300;
const FNS: usize = 8;

/// How often each kind is asked, after [`WARM`] times that do not count.
const ASKED: usize = 200;
const WARM: usize = 20;

const SESSION: &str = "ext:claude:1-ab";

fn fn_name(file: usize, f: usize) -> String {
    format!("gather_{}_{}", file % FILES, f % FNS)
}

fn source(file: usize) -> String {
    (0..FNS)
        .map(|f| {
            format!(
                "/// Gathers the records of window {file} for part {f}.\npub fn {}(records: &[u32]) -> u32 {{\n    \
                 {}(records) + {f}\n}}\n\n",
                fn_name(file, f),
                fn_name(file + 1, f),
            )
        })
        .collect()
}

fn project(b: &saman::Blocking, root: &Root) -> PathBuf {
    let dir = root.dir.path().join("h/proj");
    eitri::fs::create_dir_all(b, dir.join("src")).unwrap();
    for file in 0..FILES {
        let at = dir.join(format!("src/part{file}.rs"));
        eitri::fs::write(b, at, source(file)).unwrap();
    }
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        let done = holl::proc::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status(b)
            .unwrap();
        assert!(done.success(), "git {args:?}");
    }
    dir
}

/// The six kinds of question: the method, and the N-th question's parameters.
type Kind = (
    &'static str,
    &'static str,
    fn(&Path, usize) -> Value,
    fn(&Value) -> bool,
);

const KINDS: [Kind; 6] = [
    (
        "exact text",
        "search/query",
        |root, n| json!({"root": root, "text": fn_name(n * 7, n), "mode": "text", "scope": "all"}),
        |r| r["exact"].as_array().is_some_and(|hits| hits.len() == 2),
    ),
    (
        "a symbol",
        "search/symbols",
        |root, n| json!({"root": root, "name": fn_name(n * 11, n)}),
        |r| r["matched"] == "exact",
    ),
    (
        "usages",
        "search/usages",
        |root, n| json!({"root": root, "name": fn_name(n * 13, n)}),
        |r| r.to_string().contains("src/part"),
    ),
    (
        "by meaning",
        "search/query",
        |root, n| {
            let text = format!("gather the records of window {}", n * 17 % FILES);
            json!({"root": root, "text": text, "mode": "meaning"})
        },
        |r| r["model"].is_string() && r["hits"].as_array().is_some_and(|hits| !hits.is_empty()),
    ),
    (
        "a session's, with an overlay",
        "search/query",
        |root, n| {
            json!({"root": root, "session": SESSION, "text": format!("overlaid_{}", n % OVERLAID),
                   "mode": "text", "scope": "all"})
        },
        |r| r["exact"][0]["source"] == "overlay",
    ),
    (
        "a read of a file",
        "search/read",
        |root, n| json!({"root": root, "path": format!("src/part{}.rs", n * 19 % FILES)}),
        |r| {
            r["text"]
                .as_str()
                .is_some_and(|text| text.contains("pub fn gather_"))
        },
    ),
];

/// The hub binaries to compare, as a list of paths (`OLD:NEW`): each question goes to all of them in turns, each with its
/// own root and the same project. Without it, the hub of this build alone.
const HUBS: &str = "DRGNX_TIME_HUBS";

/// How many files the session's overlay changes.
const OVERLAID: usize = 5;

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1]
}

/// One hub with its own root, project, vector server and client, and the times of its answers for each kind.
struct Side {
    bin: PathBuf,
    hub: Hub,
    c: Client,
    id: u64,
    proj: PathBuf,
    times: [Vec<Duration>; 6],
    _tei: Server,
    _root: Root,
}

impl Side {
    /// The hub of BIN with a warm index and the session's overlay.
    fn start(b: &saman::Blocking, bin: &Path) -> Side {
        let mut root = Root::new(b);
        root.hung_after = Duration::from_secs(SETTLED_AFTER);
        let proj = project(b, &root);
        let tei = Server::start(b, root.dir.path());
        let config = root.dir.path().join("h/c");
        eitri::fs::create_dir_all(b, &config).unwrap();
        let settings = format!(
            "search.builtin = false\n\
             ai.providers = {{ tei = {{ caps = [\"embed\"], kind = \"tei\", name = \"TEI\", url = \"http://127.0.0.1:{}\" }} }}\n\
             ai.roles = [{{ chain = [{{ provider = \"tei\" }}], role = \"embed\" }}]\n",
            tei.port
        );
        eitri::fs::write(b, config.join("settings.toml"), settings).unwrap();
        let mut hub = Hub::start_from(b, bin, &root, 1, &[]);
        let socket = root.socket(b);
        hub.wait_ready(b, &socket);
        let mut c = Client::open(b, &socket);
        c.hello(b, &socket);
        let mut side = Side {
            bin: bin.to_owned(),
            hub,
            c,
            id: 0,
            proj,
            times: Default::default(),
            _tei: tei,
            _root: root,
        };
        side.warm(b);
        side
    }

    fn warm(&mut self, b: &saman::Blocking) {
        let Side {
            hub, c, id, proj, ..
        } = self;
        wait_with_hub(hub, b, "the index is warm", SETTLED_AFTER, |last| {
            let (_, a) = ask(c, id, "search/query", KINDS[3].2(proj, 1));
            *last = a.to_string();
            let r = &a["result"];
            (KINDS[3].3(r) && r["lag"]["chunks_behind"] == 0).then_some(())
        });
        let changes: Vec<Value> = (0..OVERLAID)
            .map(|n| {
                json!({"path": format!("src/part{n}.rs"), "lines": "1-1", "new": format!("/// overlaid_{n}\n")})
            })
            .collect();
        let params = json!({"root": proj, "session": SESSION, "changes": changes});
        let (_, a) = ask(c, id, "change/edit", params);
        assert_eq!(a["result"]["refused"], false, "{a}");
    }

    /// Asks the N-th question of KIND and keeps its time when it counts.
    fn time(&mut self, kind: usize, n: usize) {
        let (what, method, params, right) = KINDS[kind];
        let (took, a) = ask(&mut self.c, &mut self.id, method, params(&self.proj, n));
        assert!(right(&a["result"]), "{what}, question {n}: {a}");
        if n >= WARM {
            self.times[kind].push(took);
        }
    }
}

/// The answer of METHOD, and the time from the request to it.
fn ask(c: &mut Client, id: &mut u64, method: &str, params: Value) -> (Duration, Value) {
    *id += 1;
    let started = stund::real::instant();
    c.send(json!({"id": *id, "method": method, "params": params}));
    let (answer, _) = c.answer(*id);
    (started.elapsed(), answer)
}

#[test]
#[ignore = "timing: how long a question to the search takes, report only (needs the run's grammars)"]
fn the_time_of_a_question() {
    saman::entry(|b| {
        assert!(
            stig::var_os("DRGNX_PACK_GRAMMARS").is_some(),
            "DRGNX_PACK_GRAMMARS names no grammars: no symbol would be found"
        );
        let hubs = stig::var_os(HUBS).map_or_else(
            || vec![PathBuf::from(BIN)],
            |named| std::env::split_paths(&named).collect(),
        );
        let mut sides: Vec<Side> = hubs.iter().map(|bin| Side::start(b, bin)).collect();
        for n in 0..WARM + ASKED {
            for kind in 0..KINDS.len() {
                // the first hub of a pair is another one each time
                for turn in 0..sides.len() {
                    let at = (n + turn) % sides.len();
                    sides[at].time(kind, n);
                }
            }
        }
        for (kind, (what, ..)) in KINDS.iter().enumerate() {
            for side in &mut sides {
                let times = &mut side.times[kind];
                times.sort();
                annall::out_line(&format!(
                    "a question, {what}, {}: p50 {:?} p95 {:?} max {:?}",
                    side.bin.display(),
                    percentile(times, 0.5),
                    percentile(times, 0.95),
                    times[times.len() - 1],
                ));
            }
        }
        for side in sides {
            side.hub.end(b);
        }
    })
    .unwrap();
}
