//! What the link costs a question: the same questions to a search in the hub's own process, and to one behind the link of its
//! service, in turns. So a load of the machine falls on both. The row prints the figures of both forms and judges neither.
//!
//! The search behind the link runs as a task of the test, so the figures have the lines, the sockets and the questions back
//! to the hub, and not the switch between two processes; `ratatoskr/tests/question_time.rs` has the whole time of the real
//! process.
//!
//! test-pattern: handshake (C): each index is asked until it has the last file; the figures are of the real clock.

use super::tests::spec_of;
use super::*;
use crate::front::index_host_tests::front_on;
use runstav::paths;
use serde_json::json;
use std::path::Path;
use std::time::Duration;

const FILES: usize = 300;

/// How often each kind is asked, after [`WARM`] times that do not count.
const ASKED: usize = 200;
const WARM: usize = 20;

fn name(file: usize) -> String {
    format!("gather_{}", file % FILES)
}

/// The kinds of question: the method, and the N-th question's parameters.
type Kind = (&'static str, &'static str, fn(&Path, usize) -> Value);

const KINDS: [Kind; 3] = [
    (
        "exact text",
        "search/query",
        |root, n| json!({"root": root, "text": name(n * 7), "mode": "text", "scope": "all"}),
    ),
    (
        "file names",
        "search/files",
        |root, n| json!({"root": root, "query": format!("part{}.", n * 11 % FILES)}),
    ),
    ("status", "search/status", |root, _| json!({"root": root})),
];

fn project(b: &saman::Blocking, root: &Path) {
    eitri::fs::create_dir_all(b, root.join("src")).unwrap();
    for file in 0..FILES {
        let text = format!(
            "pub fn {}(records: &[u32]) -> u32 {{\n    {}(records)\n}}\n",
            name(file),
            name(file + 1)
        );
        eitri::fs::write(b, root.join(format!("src/part{file}.rs")), text).unwrap();
    }
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        let done = crate::proc::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(root)
            .status(b)
            .unwrap();
        assert!(done.success(), "git {args:?}");
    }
}

/// A hub with its folders under a folder of its own, before its search starts.
struct HubSideOf {
    front: Arc<Front>,
    env: Env,
    deny: SharedDeny,
    hub_dir: PathBuf,
    db: urdr::Handle,
    _runtime: urdr::Store,
}

async fn hub(dir: PathBuf) -> HubSideOf {
    let home = dir.join("home");
    let env = Env::new(
        &[(stig::HOME_VAR, home.to_str().unwrap())],
        rustix::process::geteuid().as_raw(),
    );
    let hub_dir = paths::state_dir(&env).join("hub");
    let (at, made, config) = (dir.clone(), hub_dir.clone(), paths::config_dir(&env));
    let (runtime, db, deny) = crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &made).unwrap();
        let (runtime, db) = crate::runtime_db::open(b, &at).unwrap();
        (runtime, db, SharedDeny::load(b, &home, &config))
    })
    .await
    .unwrap();
    let front = front_on(&dir).await;
    front.settings.open(dir, db.clone());
    front.settings.refresh().await;
    HubSideOf {
        front,
        env,
        deny,
        hub_dir,
        db,
        _runtime: runtime,
    }
}

/// The answer in the hub's own process, with the decode of the params that the process of the search has too.
async fn here(front: &Front, method: &str, params: Value) -> Value {
    let row = runstav::registry::find(method).unwrap();
    let (params, _) = (row.decode)(&params).unwrap();
    let answer = super::super::serve(front, params).await;
    answer.ok().expect("a row of the search").unwrap()
}

async fn over_the_link(front: &Front, method: &str, params: Value) -> Result<Value, Error> {
    let call = front.services.call(Service::Index, method, params, None);
    call.await.map(|answer| answer.result)
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1]
}

#[test]
#[ignore = "timing: what the link of the search costs a question, report only"]
fn the_cost_of_the_link() {
    saman::entry(|_b| {
        saman::Executor::new(4).unwrap().block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("proj");
            let made = root.clone();
            crate::clock::blocking(move |b| {
                for sub in ["here", "far"] {
                    eitri::fs::create_dir(b, made.with_file_name(sub)).unwrap();
                }
                project(b, &made);
            })
            .await
            .unwrap();

            let one = hub(dir.path().join("here")).await;
            let disks = urdr::disk::Disks::default();
            let kept = muninn::search::kept::open(&one.hub_dir, &one.db, &disks);
            let (_kept_store, kept) = kept.await.unwrap();
            let parsers = Arc::new(hrafn::chunk::Parsers::text_only());
            let search = &one.front.search;
            search.configure(&one.front, &one.env, one.deny, kept, parsers, disks);

            let two = hub(dir.path().join("far")).await;
            let env = two.env.clone();
            let mut base = spec_of(&two.front, move || {
                in_process(env.clone(), runstav::stores::Numbers::WITHOUT_STATE_FILE)
            });
            let settings = two.front.settings.clone();
            base.feeds.push((
                runstav::service::SETTINGS,
                Feed {
                    moved: settings.view_changes(),
                    data: Arc::new(move || settings.view_data(NEEDS.settings)),
                },
            ));
            let spec = service(&two.front, two.deny, base);
            two.front.services.keep(&two.front.tree, spec);

            let last =
                json!({"root": root, "text": name(FILES - 1), "mode": "text", "scope": "all"});
            let full = |a: &Value| a["exact"].as_array().is_some_and(|hits| hits.len() == 2);
            skuld::wait_until_async("both indexes have the files", 60, || async {
                let far = over_the_link(&two.front, "search/query", last.clone()).await;
                let here = here(&one.front, "search/query", last.clone()).await;
                (full(&here) && far.is_ok_and(|a| full(&a))).then_some(())
            })
            .await;

            for (what, method, params) in KINDS {
                let (mut in_hub, mut linked) = (Vec::new(), Vec::new());
                for n in 0..WARM + ASKED {
                    let began = stund::real::instant();
                    here(&one.front, method, params(&root, n)).await;
                    let took = began.elapsed();
                    let began = stund::real::instant();
                    let answer = over_the_link(&two.front, method, params(&root, n)).await;
                    let took_far = began.elapsed();
                    answer.unwrap();
                    if n >= WARM {
                        in_hub.push(took);
                        linked.push(took_far);
                    }
                }
                in_hub.sort();
                linked.sort();
                for p in [0.5, 0.95] {
                    let (a, b) = (percentile(&in_hub, p), percentile(&linked, p));
                    let cost = b.as_secs_f64() - a.as_secs_f64();
                    annall::out_line(&format!(
                        "{what}, p{:.0}: {a:?} in the hub, {b:?} over the link, {:+.3} ms",
                        p * 100.0,
                        cost * 1000.0
                    ));
                }
            }
            for f in [&one.front, &two.front] {
                f.close_projects().await;
                f.end_now().await;
            }
        })
    })
    .unwrap();
}
