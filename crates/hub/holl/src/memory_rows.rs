//! The hub's and the search process's rows of the memory check (docs/develop/standards/memory-given-back.md): a large
//! work, again and again, and the memory that stays. And the list of each service's rows.
//!
//! test-pattern: the test's own heap (`raun::memory`); no clock and no wait on time.

use std::path::{Path, PathBuf};

use runstav::service::Service;
use skra::{DocId, Event, EventId, Op, StreamId, TaskId, Version, WriterId};

/// The owners that a failure names.
fn owners() -> (draugr::heap::Owners, Vec<draugr::heap::Owner>) {
    let owners = draugr::heap::Owners::default();
    let held = vec![
        owners.owner("edit streams", || Some(spor::held_bytes())),
        owners.owner("search overlays", || Some(muninn::search::overlay_bytes())),
        owners.owner("search graph", || Some(hrafn::graph::kept_graph_bytes())),
        owners.owner("search signs", || Some(hrafn::kept_sign_bytes())),
        owners.owner("search snapshots", || Some(hrafn::kept_snapshot_bytes())),
    ];
    (owners, held)
}

/// The overlays of one round, the events of each, and the bytes of an event: 6 MiB of text.
const FORKS: usize = 24;
const EVENTS: usize = 256;
const BYTES: usize = 1024;

struct Writer {
    id: WriterId,
    seq: u64,
}

impl Writer {
    fn event(&mut self, parents: Vec<EventId>, op: Op) -> Event {
        let id = EventId {
            writer: self.id,
            seq: self.seq,
        };
        self.seq += 1;
        Event {
            id,
            parents: Version::of(parents),
            task: None,
            time_ms: self.seq,
            op,
        }
    }
}

// many overlays edited and ended, and the long history of each read
#[test]
fn many_overlays_edited_and_ended_give_their_memory_back() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().expect("a folder");
        let bus = straumr::Bus::new(straumr::Limits::default());
        let mut st = spor::Store::open(b, dir.path(), hulda::Secret::new([7; 32]), bus)
            .expect("the store opens");
        let (trunk, mut writer, doc, base) = st.run_job(|st| {
            let branch = spor::RepoBranch {
                repo: PathBuf::from("/repo"),
                name: "main".into(),
            };
            let trunk = st.trunk(&branch).expect("a trunk");
            let id = st
                .writer(spor::WriterSpec {
                    kind: spor::WriterKind::Person,
                    name: "w".into(),
                    machine: "m1".into(),
                })
                .expect("a writer");
            let mut writer = Writer { id, seq: 0 };
            let doc = DocId(1);
            let made = writer.event(
                Vec::new(),
                Op::Create {
                    doc,
                    path: PathBuf::from("e.txt"),
                    bytes: false,
                },
            );
            let first = writer.event(
                Vec::new(),
                Op::Insert {
                    doc,
                    pos: 0,
                    text: "the base".into(),
                },
            );
            let base = first.id;
            take(b, st, trunk, &[made, first]);
            (trunk, writer, doc, base)
        });
        let (owners, _held) = owners();
        raun::memory::given_back(b, &owners, raun::memory::Leaves::Nothing, |round| {
            for i in 0..FORKS {
                let task = TaskId((round * FORKS + i) as u64 + 1);
                let fork = st.run_job(|st| {
                    let fork = st.fork(b, trunk, task).expect("a fork");
                    let mut parent = base;
                    let events: Vec<Event> = (0..EVENTS)
                        .map(|_| {
                            let event = writer.event(
                                vec![parent],
                                Op::Insert {
                                    doc,
                                    pos: 0,
                                    text: "x".repeat(BYTES),
                                },
                            );
                            parent = event.id;
                            event
                        })
                        .collect();
                    take(b, st, fork, &events);
                    fork
                });
                st.run_job(|st| st.close(fork, spor::CloseWhy::TaskDone).expect("closed"));
                st.run_job(|st| {
                    let events = st
                        .events(b, fork, None, &Version::default())
                        .expect("its history");
                    assert!(!events.is_empty());
                });
            }
        });
    })
    .unwrap();
}

fn take(b: &saman::Blocking, st: &mut spor::Store, s: StreamId, events: &[Event]) {
    st.take(b, s, events, &spor::Cause::default(), spor::TakeFrom::Tool)
        .expect("a take");
}

/// The files of one project of a round, and the bytes of each: 5 MiB.
const FILES: usize = 40;
const FILE_BYTES: usize = 128 << 10;

/// A repository at ROOT with [`FILES`] files of ROUND's own words. Each definition has a long text: the row is about bytes,
/// and a debug build takes its time for each definition, not for each byte.
fn repo(b: &saman::Blocking, root: &Path, round: usize) {
    eitri::fs::create_dir_all(b, root).expect("a folder");
    let git = |args: &[&str]| {
        let status = crate::proc::Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status(b)
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    for f in 0..FILES {
        let said = format!("The walrus of round {round} sleeps beside file {f}.\n  ").repeat(36);
        let mut text = String::new();
        let mut n = 0;
        while text.len() < FILE_BYTES {
            text.push_str(&format!(
                "(defun r{round}-f{f}-{n} ()\n  \"{said}\"\n  {n})\n"
            ));
            n += 1;
        }
        eitri::fs::write(b, root.join(format!("f{f}.el")), text).expect("a file");
    }
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "files"]);
}

// a project indexed, asked with many hits, and closed
#[test]
fn a_closed_project_gives_its_memory_back() {
    use muninn::search::project::{Project, ProjectSpec};
    saman::entry(|b| {
        let home = tempfile::tempdir().expect("a home");
        let state = tempfile::tempdir().expect("a state folder");
        let set = muninn::search::caches::CacheSet::default();
        let door = std::sync::Arc::new(norn::project::Door::in_dir(b, state.path()));
        let parsers = muninn::parse_worker::test_parsers(b);
        let (owners, _held) = owners();
        raun::memory::given_back(b, &owners, raun::memory::Leaves::Nothing, |round| {
            let root = home.path().join(format!("src/p{round}"));
            repo(b, &root, round);
            let deny = norn::deny::SharedDeny::load(b, home.path(), &home.path().join("conf"));
            saman::block_on_current(async {
                let p = Project::open(ProjectSpec {
                    door: door.clone(),
                    root: root.clone(),
                    caches: set.of(state.path()),
                    state: state.path().to_path_buf(),
                    deny,
                    parsers: parsers.clone(),
                    config: hrafn::Config::default(),
                    embedders: Vec::new(),
                    power_root: state.path().join("power"),
                    base: None,
                    test_permits: None,
                    test_pressure: Some(urdr::pressure::Limits::never_moved()),
                })
                .await
                .expect("the project opens");
                p.refresh_now().await.expect("read");
                p.index_now().await.expect("indexed");
                let answer = hrafn::search(
                    p.store(),
                    &hrafn::Query {
                        text: "walrus".into(),
                        scope: hrafn::Scope::All,
                        k: 2000,
                        path_weight: hrafn::query::PATH_WEIGHT,
                        dir_weight: hrafn::query::DIR_WEIGHT,
                    },
                    hrafn::View::Base,
                    None,
                    &hrafn::now_with(|_, _| None),
                )
                .await
                .expect("an answer");
                assert!(!answer.hits.is_empty(), "the search found nothing");
                p.close().await;
            });
        });
    })
    .unwrap();
}

/// Each service of the hub has its rows. A new service does not compile until it names them. A binary that is not a
/// service of the hub is not covered (docs/develop/standards/memory-given-back.md).
#[test]
fn every_service_of_the_hub_has_rows_of_the_memory_check() {
    let here = include_str!("memory_rows.rs");
    for service in [Service::Index, Service::Runners] {
        let rows: &[(&str, &str)] = match service {
            Service::Index => &[(here, "a_closed_project_gives_its_memory_back")],
            Service::Runners => &[
                (
                    include_str!("../../leidangr/src/runners/job/memory_rows.rs"),
                    "many_ended_checks_give_their_memory_back",
                ),
                (
                    include_str!("../../leidangr/src/runners/job/memory_rows.rs"),
                    "a_check_with_a_large_log_gives_its_memory_back",
                ),
            ],
        };
        for (file, name) in rows {
            assert!(file.contains(&format!("fn {name}(")), "no row {name}");
        }
    }
}
