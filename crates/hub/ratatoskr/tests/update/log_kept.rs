//! The streams' event log at a failed update: every event stays, whether the update changed the schema of `streams.db` or
//! not, and a later update reads them all.
//!
//! test-pattern: sandbox (D) with handshake (C): the parent's played host does the update, the real hub's binary writes and
//! reads the streams in the same folders. The newer version is played by its schema alone: the real hub runs as it with the
//! store's number set back, because the added table is one that it does not know.

use super::in_use::{back_args, done};
use super::*;
use crate::support::{BIN, FAILED_AFTER, Hub, Root as HubRoot};
use erindi::{Hub as Link, Opts};
use runstav::methods::streams::{Events, EventsParams, Journal, JournalParams, OpenParams, Opened};
use runstav::stores::TEST_NUMBERS;
use skra::{DocId, Event, EventId, Journal as EditorJournal, Op, Version, WriterId};
use std::collections::BTreeMap;
use std::rc::Rc;

const CALL: Duration = Duration::from_secs(30);
const DOC: DocId = DocId(1);
const EDITOR: WriterId = WriterId([7; 16]);

/// The streams' store as the hub's own kind says it.
fn streams_schema() -> &'static Schema {
    urdr::schema::all()
        .find(|s| s.file.starts_with("streams/"))
        .expect("the streams' store has its schema")
}

const NEWER_TABLE: &str = "create table of_the_newer(a integer);";

fn newer_streams_tables() -> String {
    format!("{};\n{NEWER_TABLE}", (streams_schema().create)())
}

fn newer_decisions_tables() -> String {
    format!("{};\n{NEWER_TABLE}", (vitni::decisions_db::SCHEMA.create)())
}

/// The store of a version that changed its schema: one step more than NOW, whose new file CREATE makes.
fn newer(now: &'static Schema, create: fn() -> String) -> &'static Schema {
    let mut steps = now.steps.to_vec();
    steps.push(SchemaStep {
        to: now.target() + 1,
        up: Up::Sql(NEWER_TABLE),
        foreign_keys_off: false,
    });
    Box::leak(Box::new(Schema {
        create,
        steps: Box::leak(steps.into_boxed_slice()),
        ..*now
    }))
}

/// The streams' store of a newer version.
pub(super) fn newer_streams() -> &'static Schema {
    newer(streams_schema(), newer_streams_tables)
}

/// The decisions' store of a newer version.
fn newer_decisions() -> &'static Schema {
    newer(&vitni::decisions_db::SCHEMA, newer_decisions_tables)
}

/// A streams' store of today's schema in ENV, with a segment of one stream's log when SEGMENT says so.
pub(super) fn streams_file(b: &saman::Blocking, env: &Env, segment: bool) -> PathBuf {
    let path = plan::files_of(b, env, streams_schema()).remove(0);
    let stream = path.parent().unwrap().join("00000000000000ab");
    eitri::fs::create_dir_all(b, &stream).unwrap();
    // the key of the seals is beside a streams store: the hub makes it first
    eitri::replace_file(b, &path.with_file_name("seal.key"), &[7; 32]).unwrap();
    if segment {
        eitri::fs::write(b, stream.join("events.0000.seg"), "the events").unwrap();
    }
    let opened = urdr::schema::open(b, streams_schema(), &path, &install_of(env)).unwrap();
    assert!(opened.0.is_some(), "{:?}", opened.1);
    path
}

/// The editor's event number SEQ: the first makes the file, each later one types a line into it.
fn event(seq: u64) -> Event {
    let before = seq.checked_sub(1).map(|seq| EventId {
        writer: EDITOR,
        seq,
    });
    Event {
        id: EventId {
            writer: EDITOR,
            seq,
        },
        parents: Version::of(before.into_iter().collect()),
        task: None,
        time_ms: seq * 10,
        op: match before {
            None => Op::Create {
                doc: DOC,
                path: PathBuf::from("a.rs"),
                bytes: false,
            },
            Some(_) => Op::Insert {
                doc: DOC,
                pos: 0,
                text: format!("// line {seq}\n"),
            },
        },
    }
}

/// A machine: the folders that the real hub and the played update share, and an editor with one project open.
struct Machine {
    root: RefCell<HubRoot>,
    env: Env,
    proj: PathBuf,
    /// The real hub reads each store at its first place, whatever the record says.
    pinned: Cell<bool>,
}

impl Machine {
    fn new(b: &saman::Blocking) -> Machine {
        let root = HubRoot::new(b);
        let proj = root.dir.path().join("h").join("proj");
        eitri::fs::create_dir_all(b, &proj).unwrap();
        let vars = root.vars();
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let env = Env::new(&pairs, unsafe { libc::geteuid() });
        Machine {
            root: RefCell::new(root),
            env,
            proj,
            pinned: Cell::new(false),
        }
    }

    fn streams(&self) -> PathBuf {
        paths::state_dir(&self.env).join("hub/streams")
    }

    fn journals(&self) -> PathBuf {
        paths::file_journals_in(&self.streams())
    }

    /// The events SEQS typed in the editor: they are in its journal when this returns.
    fn typed(&self, b: &saman::Blocking, seqs: std::ops::Range<u64>) {
        crate::support::name_journal(b, &self.journals(), DOC, &self.proj.join("a.rs"));
        let j = EditorJournal::open(b, &self.journals(), DOC).unwrap();
        for seq in seqs {
            j.append(b, &event(seq)).unwrap();
        }
        j.sync(b).unwrap();
    }

    /// The real hub runs, with F on a link to it, and ends. It reads the stores where the record of the install has
    /// them: a test build takes their numbers from the variable, as the version that the record names is a played one.
    fn hub<F: AsyncFnOnce(&Link)>(&self, b: &saman::Blocking, f: F) {
        let numbers = if self.pinned.get() {
            Numbers::WITHOUT_STATE_FILE
        } else {
            Stores::of(b, &self.env).unwrap().numbers().clone()
        };
        self.root.borrow_mut().extra = vec![(TEST_NUMBERS.to_string(), numbers.to_string())];
        let root = self.root.borrow();
        saman::Executor::new(2).unwrap().drive(async {
            let mut hub = Hub::start(b, &root, 1);
            hub.wait_ready(b, &root.socket(b));
            let link = Link::open_at(
                root.socket(b),
                Opts::default(),
                &saman::Handle::current().unwrap(),
            );
            skuld::wait_until_async("the link is ready", FAILED_AFTER.as_secs(), || async {
                link.state().is_ready().then_some(())
            })
            .await;
            f(&link).await;
            hub.end(b);
        })
    }

    async fn opened(&self, link: &Link) -> Result<Opened, String> {
        link.call::<_, Opened>(
            "streams/open",
            &OpenParams {
                root: self.proj.display().to_string(),
                branch: "main".into(),
            },
            CALL,
        )
        .await
        .map_err(|e| format!("{e:?}"))
    }

    /// The hub runs, the editor types the events SEQS, and the hub's log then has exactly the events up to the last of them.
    fn work(&self, b: &saman::Blocking, seqs: std::ops::Range<u64>) {
        let all = usize::try_from(seqs.end).unwrap();
        self.hub(b, async |link| {
            let opened = self.opened(link).await;
            assert!(opened.is_ok(), "streams/open: {opened:?}");
            let trunk = opened.unwrap().trunk;
            self.typed(b, seqs.clone());
            let events = skuld::wait_until_async("the hub has all the events", 30, || async {
                let events = link
                    .call::<_, Events>(
                        "streams/events",
                        &EventsParams {
                            stream: trunk,
                            doc: None,
                            from: Vec::new(),
                            limit: None,
                            cursor: None,
                        },
                        CALL,
                    )
                    .await
                    .unwrap()
                    .events;
                (events.len() >= all).then_some(events)
            })
            .await;
            assert_eq!(events.len(), all);
        });
    }

    /// `streams.db` now in use and each segment of its event log, with their bytes.
    fn log(&self, b: &saman::Blocking) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut keep = |p: PathBuf| {
            let bytes = eitri::fs::read(b, &p).unwrap();
            out.insert(p, bytes);
        };
        let folder = Stores::of(b, &self.env).unwrap().folder(Kind::Streams);
        keep(folder.join("streams.db"));
        for stream in eitri::fs::read_dir(b, folder).unwrap() {
            let dir = stream.unwrap().path();
            let name = dir.file_name().unwrap().to_string_lossy().into_owned();
            if name.len() != 16 || !eitri::fs::is_dir(b, &dir) {
                continue;
            }
            for seg in eitri::fs::read_dir(b, &dir).unwrap() {
                keep(seg.unwrap().path());
            }
        }
        assert!(out.len() > 1, "the log has segments: {:?}", out.keys());
        out
    }

    /// Every file of the editor's journal, with its bytes.
    fn journal(&self, b: &saman::Blocking) -> BTreeMap<PathBuf, Vec<u8>> {
        let dir = self.journals().join(format!("{:016x}", DOC.0));
        eitri::fs::read_dir(b, dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .map(|p| (p.clone(), eitri::fs::read(b, p).unwrap()))
            .collect()
    }
    /// The number of the `streams.db` now in use set to N.
    fn number(&self, b: &saman::Blocking, n: u32) {
        let file = Stores::of(b, &self.env).unwrap().file(Kind::Streams);
        let changed = urdr::open_fixture(&file)
            .unwrap()
            .execute(
                "update meta set value = ?1 where key = 'schema'",
                [n.to_string()],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    /// The version `c1` installed with the played host, on this machine's folders.
    fn installed(&self, b: &saman::Blocking, builds: &Path) -> Fake {
        let mut fake = Fake::new(builds);
        fake.env = self.env.clone();
        fake.layout = Layout::new(&paths::data_dir(&self.env));
        done(fake.update(b, &fake.from(&build(b, builds, "c1"))), &fake);
        fake
    }

    fn doctor(&self, b: &saman::Blocking) -> String {
        let out = holl::proc::Command::new(BIN)
            .arg("doctor")
            .env_clear()
            .envs(self.root.borrow().vars())
            .output(b)
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

const OFF: &str = "off until an update to a version that knows this store";

/// The update to `c2` fails its check, after its hub has done WORK.
fn failed_update(
    b: &saman::Blocking,
    fake: &Fake,
    builds: &Path,
    work: impl Fn(&saman::Blocking) + 'static,
) {
    *fake.on_check.borrow_mut() = Some(Box::new(work));
    *fake.says_commit.borrow_mut() = Some("other".into());
    fake.said.borrow_mut().clear();
    let end = fake.update(b, &fake.from(&build(b, builds, "c2")));
    assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
    assert_eq!(fake.current_commit(b), "c1");
    *fake.on_check.borrow_mut() = None;
    *fake.says_commit.borrow_mut() = None;
}

#[test]
fn a_roll_back_over_a_changed_streams_schema_keeps_every_event_for_the_next_update() {
    saman::entry(|b| {
        let builds = tempfile::tempdir().unwrap();
        let m = Rc::new(Machine::new(b));
        let (old, new) = (streams_schema().target(), newer_streams().target());
        m.work(b, 0..2);
        let fake = m.installed(b, builds.path());
        *fake.schemas.borrow_mut() = vec![newer_streams()];
        let left = Rc::new(RefCell::new(BTreeMap::new()));
        let (n, says) = (m.clone(), left.clone());
        failed_update(b, &fake, builds.path(), move |b| {
            n.number(b, old);
            n.work(b, 2..4);
            n.number(b, new);
            *says.borrow_mut() = n.log(b);
        });
        let left = left.take();
        assert!(m.log(b) == left, "the roll back changed the log");
        assert!(fake.said().contains(OFF), "{}", fake.said());
        assert!(fake.said().contains("Nothing is lost"), "{}", fake.said());

        // the older hub: it runs, without the streams, and an editor types all the same
        let journal = RefCell::new(BTreeMap::new());
        m.hub(b, async |link| {
            let opened = m.opened(link).await;
            assert!(opened.is_err(), "{opened:?}");
            m.typed(b, 4..5);
            *journal.borrow_mut() = m.journal(b);
            // what the editor asks before it removes a part of its journal: no answer, so it removes nothing
            let taken = link
                .call::<_, Journal>(
                    "streams/journal",
                    &JournalParams {
                        root: m.proj.display().to_string(),
                        paths: Vec::new(),
                        limit: None,
                        cursor: None,
                    },
                    CALL,
                )
                .await;
            assert!(taken.is_err(), "{taken:?}");
            let doctor = m.doctor(b);
            let lines: Vec<&str> = doctor.lines().filter(|l| l.contains(OFF)).collect();
            assert_eq!(lines.len(), 1, "{doctor}");
            assert!(lines[0].contains("streams.db"), "{doctor}");
            assert!(lines[0].contains("Nothing is lost"), "{doctor}");
        });
        assert!(m.log(b) == left, "the older hub changed the log");
        assert!(
            m.journal(b) == journal.take(),
            "the older hub changed the journal"
        );

        // a good newer version: all events, with the ones typed under the older hub
        done(
            fake.update(b, &fake.from(&build(b, builds.path(), "c3"))),
            &fake,
        );
        m.number(b, old);
        m.work(b, 5..6);
    })
    .unwrap();
}

#[test]
fn a_roll_back_over_the_same_streams_schema_leaves_the_streams_on() {
    saman::entry(|b| {
        let builds = tempfile::tempdir().unwrap();
        let m = Rc::new(Machine::new(b));
        m.work(b, 0..2);
        let fake = m.installed(b, builds.path());
        // another store is copied and migrated, the streams' is not
        *fake.schemas.borrow_mut() = vec![streams_schema(), newer_decisions()];
        let other = paths::state_dir(&fake.env).join("hub/decisions.db");
        assert!(eitri::fs::present(b, &other), "the real hub made it");
        // the real hub plays both versions here, so it reads each store at its first place
        m.pinned.set(true);
        let n = m.clone();
        failed_update(b, &fake, builds.path(), move |b| n.work(b, 2..4));
        assert_eq!(
            Stores::of(b, &fake.env).unwrap().file(Kind::Decisions),
            other
        );
        let real = &vitni::decisions_db::SCHEMA;
        let found = urdr::schema::plan(b, real, &other).unwrap().found;
        assert_eq!(found, Some(real.target()), "{}", fake.said());
        assert!(!fake.said().contains(OFF), "{}", fake.said());
        m.work(b, 4..5);
        m.hub(b, async |_| {
            let doctor = m.doctor(b);
            assert!(!doctor.contains(OFF), "{doctor}");
        });
    })
    .unwrap();
}

#[test]
fn a_back_leaves_a_grown_event_log_whole_and_says_before_the_yes_what_is_off() {
    saman::entry(|b| {
        for grown in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let fake = Fake::new(d.path());
            done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
            let first = streams_file(b, &fake.env, grown);
            let other = old_file(b, &fake.env);
            *fake.schemas.borrow_mut() = vec![newer_streams(), &AT_2];
            done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
            let streams = || Stores::of(b, &fake.env).unwrap().file(Kind::Streams);
            let newer = streams();
            assert_ne!(newer, first);
            if grown {
                let seg = newer.with_file_name("00000000000000ab/events.0000.seg");
                eitri::fs::write(b, seg, "the events, and more").unwrap();
            }
            let left = eitri::fs::read(b, &newer).unwrap();

            // the user reads it, and says no
            fake.said.borrow_mut().clear();
            fake.terminal.set(true);
            let asked = Args {
                accept_loss: false,
                ..back_args()
            };
            let end = fake.update(b, &asked);
            assert!(
                matches!(end, UpdateEnd::Refused { at: Step::Warn, .. }),
                "{end:?}"
            );
            assert_eq!(fake.said().contains(OFF), grown, "{}", fake.said());
            assert_eq!(fake.current_commit(b), "c2");

            done(fake.update(b, &back_args()), &fake);
            assert_eq!(fake.current_commit(b), "c1");
            assert_eq!(look(b, &other).0, Some(1), "the other store goes back");
            if grown {
                assert_eq!(streams(), newer, "no older store goes over the newer log");
                assert!(eitri::fs::read(b, &newer).unwrap() == left);
            } else {
                // nothing was added to the log: the store goes back as every store does
                assert_eq!(streams(), first);
                let found = urdr::schema::plan(b, streams_schema(), &first)
                    .unwrap()
                    .found;
                assert_eq!(found, Some(streams_schema().target()));
            }
        }
    })
    .unwrap();
}

/// An update that fails at its stores drops its copies: the streams' store and its log are as they were.
#[test]
fn an_update_that_fails_at_its_stores_leaves_the_streams_as_they_were() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
        let file = streams_file(b, &fake.env, true);
        old_file(b, &fake.env);
        let before = eitri::fs::read(b, &file).unwrap();
        *fake.schemas.borrow_mut() = vec![newer_streams(), &FAILS];
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
        assert!(matches!(end, UpdateEnd::Refused { .. }), "{end:?}");
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(Stores::of(b, &fake.env).unwrap().file(Kind::Streams), file);
        assert!(eitri::fs::read(b, &file).unwrap() == before);
        let copies = paths::state_dir(&fake.env).join("hub/stores");
        assert!(names(b, &copies).is_empty(), "{:?}", names(b, &copies));
        assert!(!fake.said().contains(OFF), "{}", fake.said());
    })
    .unwrap();
}
