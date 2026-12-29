//! Where typed text lands: the intake gives the events that stand on a `Base` the version of the text that the file had,
//! or keeps them out of the stream. Over real journals, a real file and the real store.
//!
//! Each test asks what a reader gets (a text, or "not known"), which events the stream has (writer and parents) and what
//! the quarantine holds.

use super::*;
use crate::streams::Hooks;
use crate::streams::Sessions;
use crate::streams::door::tool_writer;
use crate::streams::edit::{By, agent_writer, take_disk, whole_text_events};
use einherjar::history::{EditHistory, Landing, Start, StepClaim};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
use runstav::methods::files::Privacy;
use skra::BadWhy;
use spor::{Cause, TakeFrom, WriterKind};
use std::sync::atomic::{AtomicBool, Ordering};

/// A project with one file, the hub's service and a clock for the events.
struct Proj {
    d: Arc<tempfile::TempDir>,
    /// The project's folder.
    dir: PathBuf,
    svc: Arc<Service>,
    trunk: StreamId,
    root: PathBuf,
    clock: u64,
    /// What the last intake failed with. A read then gives it in place of a text: the user got no right text.
    failed: Option<String>,
}

/// One run of an editor on the file: its writer, its buffer and the last event it typed since its `Base`.
#[derive(Clone)]
struct Run {
    w: WriterId,
    seq: u64,
    parent: Option<EventId>,
    text: String,
    /// Typed since the last save: a restart replays it.
    dirty: bool,
    /// Another wrote the file since this run read it: it was told, and does not type on until it restarts.
    stale: bool,
    /// Stale by changes from outside only: its user can type and save over them.
    outside: bool,
    /// The branch of the model's checkout when it opened.
    branch: u32,
}

fn hash(t: &str) -> [u8; 32] {
    skra::content_hash(t.as_bytes())
}

/// `dir` as its own repository, so that no folder above or below it shares its trunk.
fn repository(b: &saman::Blocking, dir: &Path) {
    let git = dir.join(".git");
    eitri::fs::create_dir_all(b, &git).unwrap();
    eitri::fs::write(b, git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

async fn proj(text: &str, b: &saman::Blocking) -> Proj {
    let d = tempfile::tempdir().unwrap();
    let svc = service(d.path()).await;
    repository(b, d.path());
    let trunk = trunk_of(&svc, d.path()).await;
    let root = journal_root(&svc, d.path());
    let p = Proj {
        dir: d.path().to_path_buf(),
        d: Arc::new(d),
        svc: Arc::new(svc),
        trunk,
        root,
        clock: 1000,
        failed: None,
    };
    p.write(b, text);
    p
}

impl Proj {
    fn file(&self) -> PathBuf {
        self.dir.join("a.txt")
    }

    fn doc(&self) -> DocId {
        skra::doc_id_of(&self.file())
    }

    fn write(&self, b: &saman::Blocking, text: &str) {
        eitri::fs::write(b, self.file(), text).unwrap();
    }

    fn disk(&self, b: &saman::Blocking) -> String {
        eitri::fs::read_to_string(b, self.file()).unwrap()
    }

    fn journal(&self, b: &saman::Blocking) -> Journal {
        Journal::open(b, &self.root, self.doc()).unwrap()
    }

    fn id(run: &Run, seq: u64) -> EventId {
        EventId { writer: run.w, seq }
    }

    /// A new run with writer number `n` opens the file: its `Base` and the text are in the journal.
    fn open(&self, b: &saman::Blocking, n: u8) -> Run {
        let text = self.disk(b);
        let j = self.journal(b);
        let bytes = text.clone().into_bytes();
        let (hash, file) = (hash(&text), self.file());
        j.base_text(
            b,
            self.doc(),
            hash,
            Some(&file),
            Box::new(move || Ok(bytes)),
        )
        .unwrap();
        j.sync(b).unwrap();
        Run {
            w: run_writer(n),
            seq: 0,
            parent: None,
            dirty: false,
            stale: false,
            outside: false,
            branch: 0,
            text,
        }
    }

    /// Types `s` at the end of the run's buffer; the event.
    fn type_text(&mut self, b: &saman::Blocking, run: &mut Run, s: &str) -> Event {
        self.clock += 10;
        let ev = Event {
            id: Proj::id(run, run.seq),
            parents: Version::of(run.parent.into_iter().collect()),
            task: None,
            time_ms: self.clock,
            op: Op::Insert {
                doc: self.doc(),
                pos: run.text.chars().count(),
                text: s.into(),
            },
        };
        journal_events(b, &self.root, self.doc().0, std::slice::from_ref(&ev));
        run.seq += 1;
        run.parent = Some(ev.id);
        run.dirty = true;
        run.text.push_str(s);
        ev
    }

    /// The run saves its buffer over the file.
    fn save(&self, b: &saman::Blocking, run: &mut Run) {
        let seqs = vec![(run.w, run.seq)];
        let j = self.journal(b);
        j.saving(self.doc(), run.parent, hash(&run.text), seqs.clone())
            .unwrap()
            .sync(b)
            .unwrap();
        self.write(b, &run.text);
        j.mark_saved(b, self.doc(), run.parent, seqs).unwrap();
        j.sync(b).unwrap();
        run.dirty = false;
    }

    async fn intake(&mut self) {
        self.failed = self.svc.intake_once().await.err().map(|e| e.to_string());
    }

    async fn events(&self) -> Vec<Event> {
        let s = self.trunk;
        self.svc
            .call(move |b, st| st.events(b, s, None, &Version::default()))
            .await
            .unwrap()
            .unwrap()
    }

    async fn event(&self, id: EventId) -> Event {
        let all = self.events().await;
        all.iter()
            .find(|e| e.id == id)
            .unwrap_or_else(|| panic!("the stream has no event {id:?}: {all:?}"))
            .clone()
    }

    /// The text events of the disk writer.
    async fn disk_events(&self) -> Vec<Event> {
        let mut out = Vec::new();
        for e in self.events().await {
            let by_disk = spec_of(&self.svc, e.id.writer)
                .await
                .is_some_and(|w| crate::streams::sessions::is_disk_base(&w));
            if by_disk && matches!(e.op, Op::Insert { .. } | Op::Delete { .. }) {
                out.push(e);
            }
        }
        out
    }

    async fn read(&self) -> Result<Option<String>, String> {
        if let Some(e) = &self.failed {
            return Err(format!("the intake failed: {e}"));
        }
        read_of(&self.svc, self.trunk, "a.txt")
            .await
            .map(|t| t.map(|t| String::from_utf8(t).unwrap()))
    }

    async fn rows(&self) -> Vec<skra::BadRecord> {
        quarantined_of(&self.svc, &self.root, self.doc().0).await
    }

    async fn bases(&self) -> Vec<spor::JournalBase> {
        let (root, doc) = (self.root.clone(), self.doc());
        self.svc
            .call(move |_b, st| st.journal_bases(&root, doc))
            .await
            .unwrap()
            .unwrap()
    }

    async fn on_disk(&self) -> Vec<spor::OnDisk> {
        let (s, doc) = (self.trunk, self.doc());
        self.svc
            .call(move |_b, st| st.on_disk(s, doc))
            .await
            .unwrap()
            .unwrap()
    }

    async fn crash_next(&self, at: spor::Crash) {
        self.svc
            .call(move |_b, st| st.inject_crash(Some(at)))
            .await
            .unwrap();
    }

    async fn crash_off(&self) {
        self.svc.call(|_b, st| st.inject_crash(None)).await.unwrap();
    }
}

fn after(e: &Event) -> Version {
    Version::of(vec![e.id])
}

/// Runs an async test body with the thread's blocking token.
macro_rules! case {
    ($name:ident, $b:ident, $body:block) => {
        #[test]
        fn $name() {
            saman::entry(|$b| run(async { $body })).unwrap();
        }
    };
}

case!(typed_events_stand_on_the_file_they_were_typed_on, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let x = p.type_text(b, &mut r, "x");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\nx".to_owned())));
    let disk = p.disk_events().await;
    assert_eq!(disk.len(), 1, "the file's text is in the stream: {disk:?}");
    assert_eq!(p.event(x.id).await.parents, after(&disk[0]));
    let bases = p.bases().await;
    assert_eq!(bases.len(), 1, "{bases:?}");
    assert_eq!(bases[0].anchor, Some(after(&disk[0])));
});

case!(a_save_makes_a_version_known_to_be_on_disk, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let x = p.type_text(b, &mut r, "x");
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\nx".to_owned())));
    let rows = p.on_disk().await;
    let want = spor::OnDisk {
        hash: hash("v0\nx"),
        version: after(&x),
    };
    assert!(rows.contains(&want), "{rows:?}");
});

case!(an_outside_change_comes_in_as_one_disk_event, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.save(b, &mut r);
    p.intake().await;
    let before = p.disk_events().await.len();
    p.write(b, "v0\n1two\n");
    let mut r = p.open(b, 8);
    let three = p.type_text(b, &mut r, "3");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1two\n3".to_owned())));
    let disk = p.disk_events().await;
    // one change of lines: a delete and an insert, the first on the saved version
    let change = &disk[before..];
    assert!(!change.is_empty(), "{disk:?}");
    assert_eq!(
        change[0].parents,
        after(&one),
        "on the saved version: {disk:?}"
    );
    let last = change.last().unwrap();
    assert_eq!(p.event(three.id).await.parents, after(last));
    assert_eq!(p.rows().await, Vec::new());
});

case!(ten_rounds_of_a_formatter_leave_no_mark, b, {
    let mut p = proj("v0\n", b).await;
    for i in 0..10u8 {
        let mut r = p.open(b, 10 + i);
        p.type_text(b, &mut r, "t");
        p.save(b, &mut r);
        p.intake().await;
        let formatted = format!("{}f{i}\n", p.disk(b));
        p.write(b, &formatted);
        p.open(b, 30 + i);
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some(formatted)), "round {i}");
    }
    let bases = p.bases().await;
    assert!(
        !bases.is_empty() && bases.iter().all(|b| b.anchor.is_some()),
        "{bases:?}"
    );
    assert_eq!(p.rows().await, Vec::new());
});

case!(normal_work_with_a_formatter_leaves_no_mark, b, {
    let mut p = proj("v0\n", b).await;
    for i in 0..10u8 {
        let mut r = p.open(b, 10 + i);
        p.type_text(b, &mut r, "t");
        p.save(b, &mut r);
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some(p.disk(b))), "typed, round {i}");
        let formatted = p.disk(b).replace('t', "T");
        p.write(b, &formatted);
        let mut r = p.open(b, 30 + i);
        p.type_text(b, &mut r, "u");
        p.save(b, &mut r);
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some(p.disk(b))), "formatted, round {i}");
    }
    assert_eq!(p.rows().await, Vec::new());
});

/// Saves `v1` and then `v2` with the run; the two events.
async fn two_saves(p: &mut Proj, b: &saman::Blocking, clocks: (u64, u64)) -> (Event, Event) {
    let mut r = p.open(b, 7);
    p.clock = clocks.0;
    let one = p.type_text(b, &mut r, "1");
    p.save(b, &mut r);
    p.clock = clocks.1;
    let two = p.type_text(b, &mut r, "2");
    p.save(b, &mut r);
    p.intake().await;
    (one, two)
}

/// The file goes back to the text of the first save, and a new run types: that is an outside change on the last version.
async fn back_to_the_first_save(clocks: (u64, u64), b: &saman::Blocking) {
    let mut p = proj("v0\n", b).await;
    let (one, two) = two_saves(&mut p, b, clocks).await;
    p.write(b, "v0\n1");
    let mut r = p.open(b, 8);
    let z = p.type_text(b, &mut r, "z");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1z".to_owned())));
    let disk = p.disk_events().await;
    assert!(
        disk.iter().any(|e| e.parents == after(&two)),
        "on the last saved version: {disk:?}"
    );
    let parents = p.event(z.id).await.parents;
    assert_eq!(parents, after(disk.last().unwrap()));
    assert_ne!(parents, after(&one), "not an anchor at the old version");
}

case!(the_file_back_at_an_old_text_is_an_outside_change, b, {
    back_to_the_first_save((2000, 3000), b).await;
});

// The clock goes back between the two saves: the order inside one journal is certain, so the second save is the last.
// (Two journals of one document are not written here: a document has one journal folder.)
case!(a_clock_that_goes_back_does_not_change_the_last_save, b, {
    back_to_the_first_save((2000, 1000), b).await;
});

case!(an_old_version_is_the_anchor_when_the_file_moved_on, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let a = p.type_text(b, &mut r, "a");
    p.save(b, &mut r);
    p.intake().await;
    let mut r = p.open(b, 8);
    let first = p.type_text(b, &mut r, "b");
    p.save(b, &mut r);
    p.type_text(b, &mut r, "c");
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\nabc".to_owned())));
    assert_eq!(p.event(first.id).await.parents, after(&a));
    let disk = p.disk_events().await;
    assert_eq!(disk.len(), 1, "no disk event but the first text: {disk:?}");
});

case!(typed_offline_and_saved_before_the_hub_had_the_base, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1".to_owned())));
    let disk = p.disk_events().await;
    assert_eq!(disk.len(), 1, "the text before the typing: {disk:?}");
    assert!(
        matches!(&disk[0].op, Op::Insert { text, .. } if text == "v0\n"),
        "{disk:?}"
    );
    assert_eq!(p.event(one.id).await.parents, after(&disk[0]));
});

/// Two events are typed, the file changes outside, and only then the hub takes the journal.
async fn typed_on_a_text_the_hub_never_saw(b: &saman::Blocking) -> (Proj, Event, Event) {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    let two = p.type_text(b, &mut r, "2");
    p.write(b, "other\n");
    p.intake().await;
    (p, one, two)
}

case!(no_text_for_the_hash_keeps_the_events_out, b, {
    let (p, one, two) = typed_on_a_text_the_hub_never_saw(b).await;
    let got = p.read().await;
    assert!(
        matches!(&got, Err(why) if why.contains("not known")),
        "{got:?}"
    );
    let ids: Vec<EventId> = p.events().await.iter().map(|e| e.id).collect();
    assert!(!ids.contains(&one.id) && !ids.contains(&two.id), "{ids:?}");
    let kept: Vec<Event> = p
        .rows()
        .await
        .into_iter()
        .filter_map(|r| match r.why {
            skra::BadWhy::Unanchored { event } => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(kept, [one, two], "each with its full text");
});

case!(
    a_file_made_again_with_the_text_that_the_stream_has_is_known,
    b,
    {
        let mut p = proj("v0\n", b).await;
        // the window's journal is not read yet: the hub never had the window's text under this document
        let mut r = p.open(b, 7);
        p.write(b, "v0\nX\n");
        p.tool("a.txt", None).await;
        p.write(b, "v0\nX\n");
        p.tool_text("v0\nX\n").await;
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some("v0\nX\n".to_owned())));
        // typing on that window's text is typing on a text that the hub does not know
        p.type_text(b, &mut r, "1");
        p.intake().await;
        let got = p.read().await;
        assert!(
            matches!(&got, Err(why) if why.contains("not known")),
            "{got:?}"
        );
    }
);

case!(a_claim_keeps_typing_that_is_in_no_file, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "1");
    p.intake().await;
    p.session("A\nv0\n", true).await.unwrap();
    let got = p.read().await;
    assert!(
        matches!(&got, Ok(Some(t)) if t.contains('A') && t.contains('1')),
        "{got:?}"
    );
});

case!(
    an_outside_change_before_an_agents_write_is_not_the_agents,
    b,
    {
        let mut p = proj("v0\n", b).await;
        p.open(b, 7);
        p.intake().await;
        p.write(b, "v0\nX\n");
        p.session("v0\nX\nA\n", false).await.unwrap();
        let inserted = |events: &[Event], c: char| {
            events
                .iter()
                .any(|e| matches!(&e.op, Op::Insert { text, .. } if text.contains(c)))
        };
        let disk = p.disk_events().await;
        assert!(inserted(&disk, 'X'), "{disk:?}");
        assert!(!inserted(&disk, 'A'), "{disk:?}");
        assert_eq!(p.read().await, Ok(Some("v0\nX\nA\n".to_owned())));
    }
);

case!(a_later_open_of_the_file_does_not_end_the_mark, b, {
    let (mut p, _, _) = typed_on_a_text_the_hub_never_saw(b).await;
    p.open(b, 8);
    p.intake().await;
    let got = p.read().await;
    assert!(
        matches!(&got, Err(why) if why.contains("not known")),
        "{got:?}"
    );
});

case!(a_claim_leaves_out_a_file_whose_text_is_not_known, b, {
    let (p, _, _) = typed_on_a_text_the_hub_never_saw(b).await;
    let before = p.events().await.len();
    p.session("by the agent\n", true).await.unwrap();
    assert_eq!(p.events().await.len(), before);
});

case!(a_write_to_a_file_whose_text_is_not_known_says_so, b, {
    let (p, _, _) = typed_on_a_text_the_hub_never_saw(b).await;
    let before = p.events().await.len();
    p.session("by the agent\n", false).await.unwrap();
    assert_eq!(p.events().await.len(), before);
    assert_eq!(p.disk(b), "by the agent\n");
    let told = p.svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
    assert!(
        format!("{told:?}").contains("is in the file, and not in the history"),
        "{told:?}"
    );
});

impl Proj {
    /// The hub takes the file as it is now, as the disk's change.
    async fn takes_the_file(&self, b: &saman::Blocking) {
        self.tries_the_file(b).await.unwrap();
    }

    /// [`Proj::takes_the_file`], which the hub can refuse.
    async fn tries_the_file(&self, b: &saman::Blocking) -> villa::Result<u32> {
        let (s, root, text) = (self.trunk, self.dir.clone(), self.disk(b));
        self.svc
            .call(move |b, st| {
                let w = tool_writer(st, crate::streams::sessions::DISK_BASE, &root).unwrap();
                let path = Path::new("a.txt");
                take_disk(b, st, s, path, Some(&text), By(w, None), &Cause::default())
            })
            .await
            .unwrap()
    }
}

// a save is the user's word on what the file is: a change outside that the save wrote over is not in the newest text
case!(a_save_over_an_outside_change_that_the_hub_took, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "1\n");
    p.intake().await;
    p.write(b, "v0\nX\n");
    p.takes_the_file(b).await;
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1\n".to_owned())));
    // a later save does not bring it back
    p.type_text(b, &mut r, "2\n");
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1\n2\n".to_owned())));
});

// typing that a new `Base` set aside is not in the newest text once the next run saved
case!(a_save_after_typing_that_was_set_aside, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "U\n");
    p.intake().await;
    p.write(b, "w\n");
    let mut next = p.open(b, 8);
    p.intake().await;
    assert!(p.read().await.is_err(), "the typing is left out");
    p.type_text(b, &mut next, "3\n");
    p.save(b, &mut next);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("w\n3\n".to_owned())));

    // and typing that is left out after that save is marked again
    p.type_text(b, &mut next, "4\n");
    p.intake().await;
    p.write(b, "y\n");
    p.open(b, 9);
    p.intake().await;
    let got = p.read().await;
    assert!(
        matches!(&got, Err(why) if why.contains("not known")),
        "{got:?}"
    );
});

// the model's smallest failure: one run types, the hub takes it, a second run types and saves
case!(a_save_beside_another_runs_unsaved_typing_sets_no_mark, b, {
    let mut p = proj("", b).await;
    let mut first = p.open(b, 7);
    p.type_text(b, &mut first, "A");
    p.intake().await;
    let mut second = p.open(b, 8);
    p.type_text(b, &mut second, "B");
    p.save(b, &mut second);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("B".to_owned())));
});

// a save whose text the hub cannot make of its events: the text is not known
case!(a_save_that_is_not_the_hubs_text_sets_the_mark, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "1\n");
    // the hub has the `Base` before the file changes
    p.intake().await;
    r.text.push_str("and text of no event\n");
    p.save(b, &mut r);
    p.intake().await;
    let got = p.read().await;
    assert!(
        matches!(&got, Err(why) if why.contains("not known")),
        "{got:?}"
    );
});

// typing that the editor saved and the hub has not read yet is not the agent's
case!(a_claim_takes_the_journal_first, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    // the hub has read the open file, and not yet the typing and its save
    p.intake().await;
    p.type_text(b, &mut r, "1\n");
    p.save(b, &mut r);
    p.session("v0\n1\nA\n", true).await.unwrap();
    let events = p.events().await;
    assert!(events.iter().any(|e| e.id.writer == r.w), "{events:?}");
    for e in events.iter().filter(|e| e.id.writer != r.w) {
        let added = matches!(&e.op, Op::Insert { text, .. } if text.contains('1'));
        assert!(!added, "{e:?}");
    }
});

impl Proj {
    fn head(&self, b: &saman::Blocking, text: &str) {
        eitri::fs::write(b, self.dir.join(".git/HEAD"), text).unwrap();
    }

    async fn trunk_key(&self, branch: &'static str) -> StreamId {
        let dir = self.dir.clone();
        self.svc
            .call(move |b, st| st.trunk(&crate::streams::sessions::repo_branch(b, &dir, branch)))
            .await
            .unwrap()
            .unwrap()
    }
}

// `HEAD` is read at each write: after a switch in a terminal the change is of the new branch; a detached head keeps the
// branch that the editor opened
case!(a_session_writes_to_the_branch_that_head_names_now, b, {
    let p = proj("v0\n", b).await;
    p.head(b, "ref: refs/heads/other\n");
    p.session("on other\n", true).await.unwrap();
    assert!(!p.has("a.txt").await, "not on main");
    let other = p.trunk_key("other").await;
    assert_eq!(
        read_of(&p.svc, other, "a.txt").await,
        Ok(Some(b"on other\n".to_vec()))
    );
    p.head(b, "0123456789012345678901234567890123456789\n");
    p.session("detached\n", true).await.unwrap();
    assert!(p.has("a.txt").await, "the opened branch");
});

// what was changed outside before a runner's patch is the disk's, not the runner's
case!(a_returned_patch_takes_the_disk_first, b, {
    let p = proj("v0\n", b).await;
    p.tool_text("v0\n").await;
    p.write(b, "v0\nX\n");
    let (svc, dir, s) = (p.svc.clone(), p.dir.clone(), p.trunk);
    crate::clock::blocking(move |b| {
        let key = crate::streams::sessions::repo_branch(b, &dir, "main");
        let writes = [("a.txt".to_owned(), Some(b"v0\nX\nA\n".to_vec()))];
        svc.record_returned(b, &key, &dir, &writes, None, "desk")
            .unwrap();
    })
    .await
    .unwrap();
    let disk = p.disk_events().await;
    let has = |c: char| {
        disk.iter()
            .any(|e| matches!(&e.op, Op::Insert { text, .. } if text.contains(c)))
    };
    assert!(has('X') && !has('A'), "{disk:?}");
    assert_eq!(
        read_of(&p.svc, s, "a.txt").await,
        Ok(Some(b"v0\nX\nA\n".to_vec()))
    );
});

/// The stream holds "v1", the file was changed outside to "v2", the agent's call makes "v3" and its step claims it,
/// with a tree from before the call when `before`. The claim's cause is step 3 of session `a1`.
async fn claimed_after_outside_change(p: &Proj, b: &saman::Blocking, before: bool) {
    p.tool_text("v1\n").await;
    p.write(b, "v2\n");
    let (svc, dir) = (p.svc.clone(), p.dir.clone());
    let held = tempfile::tempdir().unwrap();
    let checkpoints = held.path().to_path_buf();
    crate::clock::blocking(move |b| {
        let tree = Sessions::new(svc, Arc::new(|_| false))
            .of_tree(b, &dir)
            .unwrap();
        let cause = Cause {
            session: Some("a1".into()),
            step: Some("3".into()),
            ..Cause::default()
        };
        let start = before.then(|| Start {
            mark: tree.mark(b, &cause).unwrap(),
            tree: crate::snapshot::write_tree_before(
                b,
                &crate::snapshot::Checkpoints::unguarded(checkpoints.clone()),
                &dir,
                "a1",
            )
            .unwrap(),
            checkpoints: checkpoints.clone(),
            before_run: true,
        });
        eitri::fs::write(b, dir.join("a.txt"), "v3\n").unwrap();
        let named = ["a.txt".to_string()];
        tree.claim(
            b,
            StepClaim {
                named: &named,
                plain_git: false,
                reports: &[],
                sid: "a1",
                cause,
                end: 0.0,
                start: start.as_ref(),
            },
        )
        .unwrap();
    })
    .await
    .unwrap();
}

// what was changed outside before the call ran is the disk's: keep mine takes back the call's change only
case!(a_claim_measures_from_the_tree_before_its_call, b, {
    let p = proj("v1\n", b).await;
    claimed_after_outside_change(&p, b, true).await;
    let svc = p.svc.clone();
    let kept = crate::clock::blocking(move |b| crate::streams::revert::kept(b, &svc, "a1", 0))
        .await
        .unwrap()
        .unwrap();
    let k = &kept[Path::new("a.txt")];
    assert!(!k.unsure);
    assert_eq!((k.now.as_str(), k.after.as_str()), ("v3\n", "v2\n"));
});

// the stream has a change that the tree before the call does not have: the claim says that it cannot tell
case!(a_claim_after_the_stream_moved_is_unsure, b, {
    let p = proj("v1\n", b).await;
    p.tool_text("v1\n").await;
    let held = tempfile::tempdir().unwrap();
    let (svc, dir, checkpoints) = (p.svc.clone(), p.dir.clone(), held.path().to_path_buf());
    let cause = Cause {
        session: Some("a1".into()),
        step: Some("3".into()),
        ..Cause::default()
    };
    let (c, at) = (cause.clone(), checkpoints.clone());
    let start = crate::clock::blocking(move |b| {
        let tree = Sessions::new(svc, Arc::new(|_| false))
            .of_tree(b, &dir)
            .unwrap();
        Start {
            mark: tree.mark(b, &c).unwrap(),
            tree: crate::snapshot::write_tree_before(
                b,
                &crate::snapshot::Checkpoints::unguarded(at.clone()),
                &dir,
                "a1",
            )
            .unwrap(),
            checkpoints: at,
            before_run: true,
        }
    })
    .await
    .unwrap();
    p.tool_text("v1\ntyped\n").await;
    let (svc, dir) = (p.svc.clone(), p.dir.clone());
    crate::clock::blocking(move |b| {
        let tree = Sessions::new(svc, Arc::new(|_| false))
            .of_tree(b, &dir)
            .unwrap();
        eitri::fs::write(b, dir.join("a.txt"), "v3\n").unwrap();
        let named = ["a.txt".to_string()];
        let step = StepClaim {
            named: &named,
            plain_git: false,
            reports: &[],
            sid: "a1",
            cause,
            end: 0.0,
            start: Some(&start),
        };
        tree.claim(b, step).unwrap();
    })
    .await
    .unwrap();
    let svc = p.svc.clone();
    let kept = crate::clock::blocking(move |b| crate::streams::revert::kept(b, &svc, "a1", 0))
        .await
        .unwrap()
        .unwrap();
    assert!(kept[Path::new("a.txt")].unsure);
});

// with no tree, an edit tool's report that is the whole change makes the claim the agent's alone; one that is not, does
// not
case!(a_report_that_is_the_whole_change_needs_no_tree, b, {
    for (now, unsure) in [("v1\nagent\n", false), ("v1\nagent\nmine\n", true)] {
        let p = proj("v1\n", b).await;
        p.tool_text("v1\n").await;
        let (svc, dir) = (p.svc.clone(), p.dir.clone());
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &dir)
                .unwrap();
            eitri::fs::write(b, dir.join("a.txt"), now).unwrap();
            let named = ["a.txt".to_string()];
            let report = einherjar::history::Report {
                path: "a.txt".into(),
                edits: vec![(Some("v1\n".into()), "v1\nagent\n".into())],
                last: true,
            };
            let step = StepClaim {
                named: &named,
                reports: std::slice::from_ref(&report),
                plain_git: false,
                sid: "a1",
                cause: Cause {
                    session: Some("a1".into()),
                    step: Some("3".into()),
                    ..Cause::default()
                },
                end: 0.0,
                start: None,
            };
            tree.claim(b, step).unwrap();
        })
        .await
        .unwrap();
        let svc = p.svc.clone();
        let kept = crate::clock::blocking(move |b| crate::streams::revert::kept(b, &svc, "a1", 0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kept[Path::new("a.txt")].unsure, unsure, "{now:?}");
    }
});

// with no tree from before the call, the claim says so, and keep mine does not decide alone
case!(a_claim_with_no_tree_before_its_call_is_unsure, b, {
    let p = proj("v1\n", b).await;
    claimed_after_outside_change(&p, b, false).await;
    let svc = p.svc.clone();
    let kept = crate::clock::blocking(move |b| crate::streams::revert::kept(b, &svc, "a1", 0))
        .await
        .unwrap()
        .unwrap();
    assert!(kept[Path::new("a.txt")].unsure);
});

// a trunk that an earlier version left has no repository: a revert takes nothing from it
case!(an_old_trunk_gives_nothing_to_a_revert, b, {
    let p = proj("v1\n", b).await;
    claimed_after_outside_change(&p, b, true).await;
    {
        let c = urdr::open_fixture(&p.dir.join("streams/streams.db")).unwrap();
        c.execute("update streams set repo = null", []).unwrap();
    }
    let svc = p.svc.clone();
    let kept = crate::clock::blocking(move |b| crate::streams::revert::kept(b, &svc, "a1", 0))
        .await
        .unwrap()
        .unwrap();
    assert!(kept.is_empty());
});

fn git_in(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let ran = crate::proc::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status(b)
        .unwrap();
    assert!(ran.success(), "git {args:?}");
}

// a session in a subfolder names files from its folder; the stream and git name them from the top, which has a file of
// the same name
case!(
    a_session_in_a_subfolder_writes_the_files_of_its_folder,
    b,
    {
        let p = proj("top\n", b).await;
        let sub = p.dir.join("sub");
        eitri::fs::create_dir_all(b, &sub).unwrap();
        eitri::fs::write(b, sub.join("a.txt"), "sub\n").unwrap();
        eitri::fs::write(b, sub.join("c.txt"), "see\n").unwrap();
        git_in(b, &p.dir, &["init", "-q", "-b", "main"]);
        git_in(b, &p.dir, &["add", "."]);
        git_in(b, &p.dir, &["commit", "-q", "-m", "base"]);
        let (svc, at) = (p.svc.clone(), sub.clone());
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &at)
                .expect("a session in a subfolder has a history");
            eitri::fs::write(b, at.join("a.txt"), "sub, named\n").unwrap();
            let named = ["a.txt".to_string()];
            tree.claim(
                b,
                StepClaim {
                    named: &named,
                    plain_git: false,
                    reports: &[],
                    sid: "a1",
                    cause: Cause::default(),
                    end: 0.0,
                    start: None,
                },
            )
            .unwrap();
            // a shell step names none: git's paths are from the top
            eitri::fs::write(b, at.join("c.txt"), "see, by the shell\n").unwrap();
            tree.claim(
                b,
                StepClaim {
                    named: &[],
                    plain_git: true,
                    reports: &[],
                    sid: "a1",
                    cause: Cause::default(),
                    end: 0.0,
                    start: None,
                },
            )
            .unwrap();
            let file = at.join("a.txt");
            let landing = Landing::new(move |b| {
                eitri::fs::write(b, file, "sub, written\n")
                    .map_err(|e| villa::Error::io(e.to_string()))
            });
            tree.on_agent_write(
                b,
                "a.txt",
                b"sub, written\n",
                "a1",
                Cause::default(),
                &landing,
            )
            .unwrap();
        })
        .await
        .unwrap();
        let text = |path: &'static str| {
            let (svc, s) = (p.svc.clone(), p.trunk);
            async move {
                let t = read_of(&svc, s, path).await.unwrap();
                t.map(|t| String::from_utf8(t).unwrap())
            }
        };
        assert_eq!(text("sub/a.txt").await, Some("sub, written\n".to_owned()));
        assert_eq!(
            text("sub/c.txt").await,
            Some("see, by the shell\n".to_owned())
        );
        assert!(!p.has("a.txt").await, "the file at the top is not touched");
        assert!(!p.has("sub/sub/c.txt").await);
    }
);

case!(the_next_save_ends_the_mark, b, {
    let (mut p, _, _) = typed_on_a_text_the_hub_never_saw(b).await;
    let got = p.read().await;
    assert!(
        matches!(&got, Err(why) if why.contains("not known")),
        "marked first: {got:?}"
    );
    let mut r = p.open(b, 8);
    p.type_text(b, &mut r, "3");
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("other\n3".to_owned())));
});

case!(a_second_run_stands_beside_the_first, b, {
    let mut p = proj("v0\n", b).await;
    let mut first = p.open(b, 7);
    let one = p.type_text(b, &mut first, "1");
    let mut second = p.open(b, 8);
    let two = p.type_text(b, &mut second, "2");
    p.intake().await;
    let got = p.read().await;
    assert!(
        matches!(&got, Ok(Some(t)) if t.starts_with("v0\n") && t.contains('1') && t.contains('2')),
        "{got:?}"
    );
    let disk = p.disk_events().await;
    assert_eq!(disk.len(), 1, "{disk:?}");
    assert_eq!(p.event(one.id).await.parents, after(&disk[0]));
    assert_eq!(p.event(two.id).await.parents, after(&disk[0]));
});

case!(an_agent_edit_stays, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1".to_owned())));
    p.agent_text("v0\n1A").await;
    let mut r = p.open(b, 8);
    let two = p.type_text(b, &mut r, "2");
    p.intake().await;
    let got = p.read().await;
    assert!(
        matches!(&got, Ok(Some(t)) if t.contains('A') && t.contains('2')),
        "{got:?}"
    );
    assert_eq!(p.event(two.id).await.parents, after(&one));
});

// A pass that stops for one document is not an error of the intake: what it did is seen in the stream.
case!(a_take_again_after_a_crash_adds_nothing, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.crash_next(spor::Crash::AfterDiskTake).await;
    p.intake().await;
    let ids: Vec<EventId> = p.events().await.iter().map(|e| e.id).collect();
    assert!(
        !ids.contains(&one.id),
        "stopped after the disk take: {ids:?}"
    );
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1".to_owned())));
    p.type_text(b, &mut r, "2");
    p.crash_next(spor::Crash::AfterEditorTake).await;
    p.intake().await;
    let parents = p.event(one.id).await.parents;
    let again = p.svc.intake_once().await.unwrap();
    assert_eq!(again.added, 0, "{again:?}");
    assert_eq!(p.disk_events().await.len(), 1);
    assert_eq!(p.event(one.id).await.parents, parents);
    assert_eq!(p.read().await, Ok(Some("v0\n12".to_owned())));
});

case!(a_large_changed_file_gets_no_anchor_and_says_why, b, {
    let mut p = proj("v0\n", b).await;
    p.svc.set_anchor_limit(16);
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "1");
    p.save(b, &mut r);
    p.intake().await;
    let before = p.disk_events().await.len();
    p.write(b, &"x".repeat(100));
    let mut r = p.open(b, 8);
    p.type_text(b, &mut r, "2");
    p.intake().await;
    let got = p.read().await;
    assert!(matches!(&got, Err(why) if why.contains("limit")), "{got:?}");
    assert_eq!(p.disk_events().await.len(), before);
});

case!(a_denied_file_is_not_read, b, {
    let mut p = proj("v0\n", b).await;
    p.svc.set_hooks(Hooks {
        refusals: Arc::new(|paths: Vec<PathBuf>| {
            Ok(paths
                .iter()
                .map(|p| {
                    p.ends_with("a.txt")
                        .then(|| "it is on the deny list".to_owned())
                })
                .collect())
        }),
        ..Hooks::default()
    });
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "1");
    p.intake().await;
    let got = p.read().await;
    assert!(matches!(&got, Err(why) if why.contains("deny")), "{got:?}");
    assert_eq!(p.disk_events().await, Vec::new());
});

case!(the_editor_gets_its_events_back_once, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1".to_owned())));
    let back = p.event(one.id).await;
    assert_eq!(
        back.parents.0.len(),
        1,
        "with the parent the hub found: {back:?}"
    );
    let count = p.events().await.len();
    let again = p.svc.intake_once().await.unwrap();
    assert_eq!(again.added, 0, "{again:?}");
    assert_eq!(p.events().await.len(), count);
    assert_eq!(p.event(one.id).await, back);
});

/// Run 7 types, the file changes outside before the hub takes the journal, and run 7 saves over it.
async fn saved_over_an_unknown_text(b: &saman::Blocking) -> (Proj, Run) {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "1");
    p.type_text(b, &mut r, "2");
    p.write(b, "other\n");
    p.intake().await;
    assert!(p.read().await.is_err(), "marked first");
    p.save(b, &mut r);
    p.intake().await;
    (p, r)
}

case!(
    a_save_of_the_run_whose_text_is_not_known_ends_the_mark,
    b,
    {
        let (p, _) = saved_over_an_unknown_text(b).await;
        assert_eq!(p.read().await, Ok(Some("v0\n12".to_owned())));
    }
);

case!(typing_after_that_save_stands_on_its_text, b, {
    let (mut p, mut r) = saved_over_an_unknown_text(b).await;
    p.type_text(b, &mut r, "3");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n123".to_owned())));
});

case!(
    a_save_that_did_not_reach_the_file_is_no_version_on_disk,
    b,
    {
        let mut p = proj("v0\n", b).await;
        let mut r = p.open(b, 7);
        let one = p.type_text(b, &mut r, "1");
        let j = p.journal(b);
        j.saving(p.doc(), r.parent, hash(&r.text), vec![(r.w, r.seq)])
            .unwrap()
            .sync(b)
            .unwrap();
        p.intake().await;
        let rows = p.on_disk().await;
        assert!(
            rows.iter().all(|row| row.version != after(&one)),
            "{rows:?}"
        );
    }
);

case!(
    a_list_with_a_problem_holds_the_journal_until_it_is_right,
    b,
    {
        let mut p = proj("v0\n", b).await;
        let broken = Arc::new(AtomicBool::new(true));
        let told = broken.clone();
        p.svc.set_hooks(Hooks {
            refusals: Arc::new(move |paths: Vec<PathBuf>| {
                if told.load(Ordering::SeqCst) {
                    Err(villa::Error::unavailable("the list is broken"))
                } else {
                    Ok(vec![None; paths.len()])
                }
            }),
            ..Hooks::default()
        });
        let mut r = p.open(b, 7);
        p.type_text(b, &mut r, "1");
        p.intake().await;
        let got = p.read().await;
        assert!(
            matches!(&got, Err(why) if why.contains("the list is broken")),
            "{got:?}"
        );
        assert_eq!(p.events().await, Vec::new(), "nothing is placed");
        assert_eq!(p.rows().await, Vec::new(), "and nothing is set aside");
        broken.store(false, Ordering::SeqCst);
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some("v0\n1".to_owned())));
    }
);

// ---- one document for one path ----

impl Proj {
    /// A tool changes `path` in the trunk (none: it removes it); the file on disk stays. The path's document after it.
    async fn tool(&self, path: &'static str, text: Option<&'static str>) -> Option<DocId> {
        self.tool_from(self.dir.clone(), path, text).await
    }

    /// [`Proj::tool`], by a tool that writes in the folder `root`.
    async fn tool_from(
        &self,
        root: PathBuf,
        path: &'static str,
        text: Option<&'static str>,
    ) -> Option<DocId> {
        let s = self.trunk;
        self.svc
            .call(move |b, st| {
                let w = tool_writer(st, "test", &root).unwrap();
                let evs =
                    whole_text_events(b, st, s, By(w, None), Path::new(path), text, None).unwrap();
                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
                    .unwrap();
                st.paths(b, s).unwrap().get(Path::new(path)).copied()
            })
            .await
            .unwrap()
    }

    /// The stream renames the document at `from` to `to`.
    async fn rename(&self, from: &'static str, to: impl Into<PathBuf>) {
        let (s, root, to) = (self.trunk, self.dir.clone(), to.into());
        self.svc
            .call(move |b, st| {
                let w = tool_writer(st, "rename", &root).unwrap();
                let ev = Event {
                    id: EventId {
                        writer: w,
                        seq: st.next_seq(w).unwrap(),
                    },
                    parents: Version::of(st.path_parents(b, s).unwrap()),
                    task: None,
                    time_ms: 0,
                    op: Op::Rename {
                        from: from.into(),
                        to,
                    },
                };
                st.take(b, s, &[ev], &Cause::default(), TakeFrom::Tool)
                    .unwrap();
            })
            .await
            .unwrap();
    }

    /// The document of a typed event in the stream.
    async fn doc_of(&self, id: EventId) -> DocId {
        match self.event(id).await.op {
            Op::Insert { doc, .. } => doc,
            op => panic!("not an insert: {op:?}"),
        }
    }
}

case!(typing_in_a_file_that_a_tool_made_is_of_its_document, b, {
    let mut p = proj("v0\n", b).await;
    let made = p.tool("a.txt", Some("v0\n")).await.unwrap();
    assert_ne!(made, p.doc(), "the tool's id is another");
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1".to_owned())));
    assert_eq!(p.doc_of(one.id).await, made);
    assert_eq!(p.rows().await, Vec::new());
});

case!(a_removed_document_at_the_path_does_not_count, b, {
    let mut p = proj("v0\n", b).await;
    let gone = p.tool("a.txt", Some("old\n")).await.unwrap();
    p.tool("a.txt", None).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\n1".to_owned())));
    let doc = p.doc_of(one.id).await;
    assert_eq!(doc, p.doc());
    assert_ne!(doc, gone);
});

case!(a_new_file_at_the_old_path_gets_no_open_typing, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.intake().await;
    p.rename("a.txt", "b.txt").await;
    let new = p.tool("a.txt", Some("new\n")).await.unwrap();
    let two = p.type_text(b, &mut r, "2");
    p.intake().await;
    assert_eq!(p.doc_of(two.id).await, p.doc_of(one.id).await);
    assert_ne!(p.doc_of(two.id).await, new);
    assert_eq!(p.read().await, Ok(Some("new\n".to_owned())));
});

// a file that was removed and is made again with the text that it had: typing in it stands in a file that is there
case!(a_file_made_again_with_the_same_text_is_a_file, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "1\n");
    p.save(b, &mut r);
    p.intake().await;
    p.tool("a.txt", None).await;
    assert!(!p.has("a.txt").await, "the stream removed it");
    p.write(b, "v0\n1\n");
    let mut again = p.open(b, 8);
    let two = p.type_text(b, &mut again, "2\n");
    p.intake().await;
    assert_eq!(p.doc_of(two.id).await, p.doc());
    assert_eq!(p.read().await, Ok(Some("v0\n1\n2\n".to_owned())));
    assert_eq!(p.rows().await, Vec::new());
});

case!(a_crash_after_the_choice_gives_the_same_document, b, {
    let mut p = proj("v0\n", b).await;
    let made = p.tool("a.txt", Some("v0\n")).await.unwrap();
    let mut r = p.open(b, 7);
    let one = p.type_text(b, &mut r, "1");
    p.crash_next(spor::Crash::AfterBase).await;
    p.intake().await;
    // the row alone decides from now on
    p.rename("a.txt", "b.txt").await;
    p.intake().await;
    assert_eq!(p.doc_of(one.id).await, made);
});

/// The user types in a new file that is not on disk.
fn typed_in_a_new_file(b: &saman::Blocking, p: &mut Proj) -> Event {
    eitri::fs::remove_file(b, p.file()).unwrap();
    let j = p.journal(b);
    j.base(b, p.doc(), hash(""), Some(&p.file())).unwrap();
    j.sync(b).unwrap();
    let mut r = Run {
        w: run_writer(7),
        seq: 0,
        parent: None,
        text: String::new(),
        dirty: false,
        stale: false,
        outside: false,
        branch: 0,
    };
    p.type_text(b, &mut r, "u")
}

case!(
    a_tool_file_made_after_typing_in_a_new_file_mixes_nothing,
    b,
    {
        let mut p = proj("", b).await;
        let typed = typed_in_a_new_file(b, &mut p);
        p.intake().await;
        let made = p.tool("a.txt", Some("tool\n")).await.unwrap();
        assert_ne!(made, p.doc());
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some("tool\n".to_owned())));
        let rows = p.rows().await;
        assert!(
            rows.iter()
                .any(|k| matches!(&k.why, BadWhy::Unanchored { event } if event.id == typed.id)),
            "the typing is kept: {rows:?}"
        );
    }
);

case!(
    a_tool_file_made_before_the_intake_of_that_typing_mixes_nothing,
    b,
    {
        let mut p = proj("", b).await;
        let typed = typed_in_a_new_file(b, &mut p);
        p.tool("a.txt", Some("tool\n")).await;
        p.intake().await;
        // the editor holds a text that the hub does not have: no reader gets the tool's as the whole truth
        let got = p.read().await;
        assert!(got.is_err(), "{got:?}");
        let rows = p.rows().await;
        assert!(
            rows.iter()
                .any(|k| matches!(&k.why, BadWhy::Unanchored { event } if event.id == typed.id)),
            "the typing is kept: {rows:?}"
        );
        assert!(p.events().await.iter().all(|e| e.id != typed.id));
    }
);

/// A journal of an installed version has no `Base`, and here its event has no parent and fits no text: the hub keeps it
/// in the quarantine, and the journal goes on.
async fn an_old_event_that_fits_no_text(b: &saman::Blocking) -> (Proj, EventId, Event) {
    let mut p = proj("v0\n", b).await;
    let old = Event {
        id: EventId {
            writer: run_writer(9),
            seq: 0,
        },
        parents: Version::default(),
        task: None,
        time_ms: 1,
        op: Op::Insert {
            doc: p.doc(),
            pos: 3,
            text: "o".into(),
        },
    };
    journal_events(b, &p.root, p.doc().0, std::slice::from_ref(&old));
    p.intake().await;
    let mut r = p.open(b, 7);
    let new = p.type_text(b, &mut r, "1");
    p.intake().await;
    (p, old.id, new)
}

case!(
    an_old_event_that_fits_no_text_leaves_the_text_readable,
    b,
    {
        let (p, _, _) = an_old_event_that_fits_no_text(b).await;
        let got = p.read().await;
        assert!(
            matches!(&got, Ok(Some(_))) || matches!(&got, Err(why) if why.contains("not known")),
            "{got:?}"
        );
    }
);

case!(
    an_old_event_that_fits_no_text_does_not_stop_its_journal,
    b,
    {
        let (p, old, new) = an_old_event_that_fits_no_text(b).await;
        let (events, rows) = (p.events().await, p.rows().await);
        let held = |id: EventId| {
            events.iter().any(|e| e.id == id)
            || rows.iter().any(|k| {
                matches!(&k.why, BadWhy::Unanchored { event } | BadWhy::Clash { event } if event.id == id)
            })
        };
        assert!(
            held(new.id),
            "the later typing arrived: {events:?} {rows:?}"
        );
        assert!(held(old), "the old event is kept: {events:?} {rows:?}");
    }
);

// ---- files that the hub keeps no text of ----

impl Proj {
    /// The hub answers `word` for every file from now on.
    fn answers(&self, word: &Arc<std::sync::Mutex<Privacy>>) {
        let word = Arc::clone(word);
        self.svc.set_hooks(Hooks {
            private: Arc::new(move |paths: Vec<PathBuf>| {
                Ok(vec![*saman::lock(&word); paths.len()])
            }),
            ..Hooks::default()
        });
    }

    /// Every text that the hub holds of the file: the events of the stream and the rows of the quarantine.
    async fn held(&self) -> String {
        format!("{:?} {:?}", self.events().await, self.rows().await)
    }

    /// What `streams/text` answers for the file.
    async fn text_method(&self) -> Result<Option<String>, String> {
        self.text_method_as(false).await
    }

    /// What `streams/text` answers for the file, to an agent with NAMED, else to the user.
    async fn text_method_as(&self, named: bool) -> Result<Option<String>, String> {
        let p = runstav::methods::streams::TextParams {
            stream: self.trunk.0,
            path: "a.txt".to_owned(),
            from_byte: None,
            max_bytes: None,
        };
        self.svc
            .text(p, named)
            .await
            .map(|(answer, ..)| answer.text)
            .map_err(|e| e.message().to_owned())
    }
}

// a runner's patch of a private file is applied, and the stream takes no text of it, neither old nor new
case!(a_returned_patch_of_a_private_file_is_not_taken, b, {
    for word in [Privacy::Denied, Privacy::Ignored, Privacy::NotKnown] {
        let p = proj("v0\n", b).await;
        p.answers(&Arc::new(std::sync::Mutex::new(word)));
        p.write(b, "made-up before\n");
        let (svc, dir) = (p.svc.clone(), p.dir.clone());
        crate::clock::blocking(move |b| {
            let key = crate::streams::sessions::repo_branch(b, &dir, "main");
            let writes = [("a.txt".to_owned(), Some(b"made-up after\n".to_vec()))];
            svc.record_returned(b, &key, &dir, &writes, None, "desk")
                .unwrap();
        })
        .await
        .unwrap();
        let held = p.held().await;
        assert!(!held.contains("made-up"), "{word:?}: {held}");
    }
});

case!(an_agent_gets_no_secret_that_is_read_from_the_disk, b, {
    let mut p = proj("v0\n", b).await;
    p.answers(&Arc::new(std::sync::Mutex::new(Privacy::Ignored)));
    let mut r = p.open(b, 7);
    // made up, and in two parts so that no scanner takes the source for a key
    p.type_text(b, &mut r, concat!("AKIA", "ABCDEFGHIJKLMNOP"));
    p.save(b, &mut r);
    p.intake().await;
    let users = p.text_method().await;
    assert!(
        matches!(&users, Ok(Some(t)) if t.contains("ABCDEFGHIJKLMNOP")),
        "{users:?}"
    );
    let agents = p.text_method_as(true).await;
    assert!(
        matches!(&agents, Err(why) if why.contains("has a secret inside")),
        "{agents:?}"
    );
});
// what the hub said of a document is not said of its next version: a secret that is typed after a look is seen
case!(a_secret_typed_after_a_look_is_seen_at_the_next_look, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "made-up ");
    p.intake().await;
    assert_eq!(p.secrets_seen().await, 0);
    // made up, and in two parts so that no scanner takes the source for a key
    p.type_text(b, &mut r, concat!("AKIA", "ABCDEFGHIJKLMNOP"));
    p.intake().await;
    assert_eq!(p.secrets_seen().await, 1);
});

impl Proj {
    /// How many documents of the trunk an agent's look at the whole stream holds back for a secret.
    async fn secrets_seen(&self) -> usize {
        let p = StreamRef {
            stream: self.trunk.0,
        };
        let (_, names) = self.svc.status(p, true).await.unwrap();
        names.unwrap().secrets()
    }
}

case!(a_saved_private_file_is_read_from_the_disk, b, {
    // with a text that the hub had before, and with a file that it never had
    for had in [true, false] {
        let mut p = proj("v0\n", b).await;
        if had {
            p.takes_the_file(b).await;
        }
        let word = Arc::new(std::sync::Mutex::new(Privacy::Ignored));
        p.answers(&word);
        let mut r = p.open(b, 7);
        p.type_text(b, &mut r, "x");
        p.intake().await;
        let got = p.text_method().await;
        assert!(
            matches!(&got, Err(why) if why.contains("Save the file")),
            "{had}: {got:?}"
        );
        p.save(b, &mut r);
        p.intake().await;
        assert_eq!(p.text_method().await, Ok(Some("v0\nx".to_owned())), "{had}");
        let history = p.read().await;
        assert!(
            matches!(&history, Err(why) if why.contains("keeps no history")),
            "{had}: {history:?}"
        );
        // a denied file is read by nobody
        *saman::lock(&word) = Privacy::Denied;
        let got = p.text_method().await;
        assert!(
            matches!(&got, Err(why) if why.contains("keeps no history")),
            "{had}: {got:?}"
        );
    }
});

case!(
    the_intake_keeps_no_text_of_a_secret_file_in_a_stream_or_in_the_quarantine,
    b,
    {
        for word in [Privacy::Denied, Privacy::Ignored] {
            let mut p = proj("v0\n", b).await;
            // the hub has the file's text from before it was private
            p.takes_the_file(b).await;
            let before = p.events().await;
            p.answers(&Arc::new(std::sync::Mutex::new(word)));
            let mut r = p.open(b, 7);
            p.type_text(b, &mut r, "SECRETWORD");
            p.intake().await;
            assert_eq!(p.events().await, before, "{word:?}");
            let rows = p.rows().await;
            assert!(
                matches!(&rows[..], [k] if matches!(k.why, BadWhy::Private { .. })),
                "{word:?}: {rows:?}"
            );
            assert!(!p.held().await.contains("SECRET"), "{word:?}");
            // a new file that the hub does not have: no document is made for it either
            let mut p = proj("", b).await;
            p.answers(&Arc::new(std::sync::Mutex::new(word)));
            typed_in_a_new_file(b, &mut p);
            p.intake().await;
            assert_eq!(p.events().await, Vec::new(), "{word:?}");
        }
    }
);

case!(a_file_that_becomes_secret_gives_the_hub_no_more_text, b, {
    let mut p = proj("v0\n", b).await;
    let word = Arc::new(std::sync::Mutex::new(Privacy::Normal));
    p.answers(&word);
    let mut r = p.open(b, 7);
    let first = p.type_text(b, &mut r, "a");
    p.intake().await;
    // the stream has it, on the version that the `Base` gave
    assert_eq!(p.event(first.id).await.op, first.op);
    let before = p.events().await;

    *saman::lock(&word) = Privacy::Denied;
    p.type_text(b, &mut r, "SECRET");
    p.intake().await;
    p.type_text(b, &mut r, "WORD");
    p.intake().await;
    assert_eq!(p.events().await, before);
    assert!(!p.held().await.contains("SECRET"));
    let rows = p.rows().await;
    assert_eq!(rows.len(), 1, "one row, not one for each pass: {rows:?}");
    // the hub's text is behind what the editor holds: no reader gets it as the truth
    let unsaved = p.svc.unsaved_texts(&p.dir).await.unwrap();
    assert!(unsaved.texts.is_empty(), "{unsaved:?}");
    assert!(
        matches!(&unsaved.unknown[..], [(at, _)] if at == "a.txt"),
        "{unsaved:?}"
    );

    // normal again: the typing has no version to stand on until the save, which brings the file's text
    *saman::lock(&word) = Privacy::Normal;
    p.type_text(b, &mut r, "b");
    p.intake().await;
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("v0\naSECRETWORDb".to_owned())));
    let unsaved = p.svc.unsaved_texts(&p.dir).await.unwrap();
    assert_eq!(unsaved.unknown, Vec::new(), "{unsaved:?}");
});

case!(typing_in_a_private_file_keeps_one_row, b, {
    let mut p = proj("v0\n", b).await;
    p.answers(&Arc::new(std::sync::Mutex::new(Privacy::Ignored)));
    let mut r = p.open(b, 7);
    for _ in 0..1000 {
        p.type_text(b, &mut r, "x");
        p.intake().await;
    }
    let bases = p.bases().await;
    let kept: Vec<_> = bases
        .iter()
        .filter(|r| {
            r.why
                .as_deref()
                .is_some_and(|w| w.starts_with(spor::WITHHELD))
        })
        .collect();
    assert!(matches!(&kept[..], [r] if r.unsaved), "{}", bases.len());
    assert!(bases.len() <= 2, "{}", bases.len());
    let got = p.text_method().await;
    assert!(
        matches!(&got, Err(why) if why.contains("Save the file")),
        "{got:?}"
    );
});

// nobody can tell what the file is: nothing is taken and nothing is passed, so the answer comes with the word
impl Proj {
    /// Types in the file that the hub has, while `hooks` cannot say what it is; then lets them say that it is normal.
    async fn types_while_the_hub_cannot_tell(&mut self, b: &saman::Blocking, hooks: Hooks) {
        self.takes_the_file(b).await;
        let before = self.events().await;
        self.svc.set_hooks(hooks);
        let mut r = self.open(b, 7);
        let typed = self.type_text(b, &mut r, "SECRETWORD");
        self.intake().await;
        assert_eq!(self.events().await, before);
        assert!(!self.held().await.contains("SECRET"));
        assert_eq!(self.rows().await, Vec::new());
        let unsaved = self.svc.unsaved_texts(&self.dir).await.unwrap();
        assert!(unsaved.texts.is_empty(), "{unsaved:?}");
        assert!(
            matches!(&unsaved.unknown[..], [(at, why)] if at == "a.txt" && why.words.contains("cannot tell")),
            "{unsaved:?}"
        );
        assert!(self.read().await.is_err());
        // the next event asks again, and the position was not moved
        self.answers(&Arc::new(std::sync::Mutex::new(Privacy::Normal)));
        self.intake().await;
        // the stream names the document itself, so the op is not the journal's one
        let got = self.event(typed.id).await.op;
        assert!(
            matches!(&got, Op::Insert { pos: 3, text, .. } if &**text == "SECRETWORD"),
            "{got:?}"
        );
        assert_eq!(self.read().await, Ok(Some("v0\nSECRETWORD".to_owned())));
    }
}

case!(
    a_hub_that_cannot_tell_keeps_the_position_and_says_not_known,
    b,
    {
        let mut p = proj("v0\n", b).await;
        let hooks = Hooks {
            private: Arc::new(|paths: Vec<PathBuf>| Ok(vec![Privacy::NotKnown; paths.len()])),
            ..Hooks::default()
        };
        p.types_while_the_hub_cannot_tell(b, hooks).await;
    }
);

case!(with_nobody_to_ask_the_unsaved_text_is_not_known, b, {
    let mut p = proj("v0\n", b).await;
    let hooks = Hooks {
        private: Arc::new(|_: Vec<PathBuf>| Err(villa::Error::internal("the hub ends"))),
        ..Hooks::default()
    };
    p.types_while_the_hub_cannot_tell(b, hooks).await;
});

case!(a_read_of_a_private_file_says_not_known_until_the_save, b, {
    let mut p = proj("v0\n", b).await;
    p.takes_the_file(b).await;
    p.answers(&Arc::new(std::sync::Mutex::new(Privacy::Ignored)));
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "x");
    p.intake().await;
    assert!(
        matches!(p.read().await, Err(why) if why.contains("git ignores it")),
        "the hub's text is behind the editor's"
    );
    assert!(
        p.tries_the_file(b).await.is_err(),
        "the file is behind, too"
    );
    p.save(b, &mut r);
    p.intake().await;
    let got = p.read().await;
    assert!(got.is_err(), "never the older text: {got:?}");
});

// the file is the full truth: a take of the disk is the version that the stream has again
case!(a_take_of_the_disk_after_a_private_save_ends_not_known, b, {
    let mut p = proj("v0\n", b).await;
    p.takes_the_file(b).await;
    p.answers(&Arc::new(std::sync::Mutex::new(Privacy::Ignored)));
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "x");
    p.save(b, &mut r);
    p.intake().await;
    p.takes_the_file(b).await;
    assert_eq!(p.read().await, Ok(Some("v0\nx".to_owned())));
});

case!(
    typing_after_a_private_save_is_not_known_until_its_own_save,
    b,
    {
        let mut p = proj("v0\n", b).await;
        p.takes_the_file(b).await;
        let word = Arc::new(std::sync::Mutex::new(Privacy::Ignored));
        p.answers(&word);
        let mut r = p.open(b, 7);
        p.type_text(b, &mut r, "x");
        p.save(b, &mut r);
        p.intake().await;
        *saman::lock(&word) = Privacy::Normal;
        p.type_text(b, &mut r, "b");
        p.intake().await;
        let got = p.read().await;
        assert!(got.is_err(), "not known, not an older text: {got:?}");
        assert!(
            p.tries_the_file(b).await.is_err(),
            "the file is not the full truth"
        );
        p.save(b, &mut r);
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some("v0\nxb".to_owned())));
    }
);

// an older hub moves the position and leaves the row of an unanswered question behind
case!(a_row_of_an_unanswered_question_ends_with_no_news_too, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "a");
    p.intake().await;
    let mut row = p.bases().await.pop().unwrap();
    (row.segment, row.offset) = (u32::MAX, 0);
    row.why = Some(spor::UNASKED.to_owned());
    let (root, doc) = (p.root.clone(), p.doc());
    p.svc
        .call(move |_b, st| st.put_journal_base(&root, doc, &row))
        .await
        .unwrap()
        .unwrap();
    assert!(p.read().await.is_err());
    p.intake().await;
    let got = p.read().await;
    assert!(got.is_ok(), "{got:?}");
});

// the typing in a private file is no change from outside
case!(the_typing_in_a_private_file_tells_the_user_nothing, b, {
    let mut p = proj("v0\n", b).await;
    p.answers(&Arc::new(std::sync::Mutex::new(Privacy::Ignored)));
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "x");
    p.intake().await;
    let told = p.svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
    assert!(!told.iter().any(|e| e.kind == "notice"), "{told:?}");
});

case!(the_disk_read_asks_about_the_file_that_a_link_leads_to, b, {
    let mut p = proj("v0\n", b).await;
    p.svc.set_hooks(Hooks {
        private: Arc::new(|paths: Vec<PathBuf>| {
            let word = |at: &PathBuf| match at.ends_with("held.key") {
                true => Privacy::Denied,
                false => Privacy::Ignored,
            };
            Ok(paths.iter().map(word).collect())
        }),
        ..Hooks::default()
    });
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "x");
    p.intake().await;
    p.save(b, &mut r);
    p.intake().await;
    assert_eq!(p.text_method().await, Ok(Some("v0\nx".to_owned())));
    for (name, reads) in [("plain.txt", true), ("held.key", false)] {
        let other = p.dir.join(name);
        eitri::fs::write(b, &other, "there\n").unwrap();
        eitri::fs::remove_file(b, p.file()).unwrap();
        eitri::fs::symlink(b, &other, p.file()).unwrap();
        let got = p.text_method().await;
        match reads {
            true => assert_eq!(got, Ok(Some("there\n".to_owned()))),
            false => assert!(
                matches!(&got, Err(why) if why.contains("keeps no history")),
                "{got:?}"
            ),
        }
    }
    // a file over the limit of a read is not read
    eitri::fs::remove_file(b, p.file()).unwrap();
    eitri::fs::write(b, p.file(), vec![b'a'; (64 << 20) + 1]).unwrap();
    let got = p.text_method().await.map(|t| t.map(|t| t.len()));
    assert!(
        matches!(&got, Err(why) if why.contains("keeps no history")),
        "{got:?}"
    );
});

// between the answer and the read, a folder of the path becomes a link to another one
case!(
    the_disk_read_follows_no_link_that_came_after_the_question,
    b,
    {
        let mut p = proj("v0\n", b).await;
        p.answers(&Arc::new(std::sync::Mutex::new(Privacy::Ignored)));
        let mut r = p.open(b, 7);
        p.type_text(b, &mut r, "x");
        p.save(b, &mut r);
        p.intake().await;
        let (sub, other, was) = (p.dir.join("sub"), p.dir.join("other"), p.dir.join("was"));
        for (dir, text) in [(&sub, "mine\n"), (&other, "SECRET\n")] {
            eitri::fs::create_dir_all(b, dir).unwrap();
            eitri::fs::write(b, dir.join("held.txt"), text).unwrap();
        }
        eitri::fs::remove_file(b, p.file()).unwrap();
        eitri::fs::symlink(b, sub.join("held.txt"), p.file()).unwrap();
        assert_eq!(p.text_method().await, Ok(Some("mine\n".to_owned())));

        p.svc.set_hooks(Hooks {
            private: Arc::new(move |paths: Vec<PathBuf>| {
                saman::block_in_place(|b| {
                    eitri::fs::rename(b, &sub, &was).unwrap();
                    eitri::fs::symlink(b, &other, &sub).unwrap();
                });
                Ok(vec![Privacy::Ignored; paths.len()])
            }),
            ..Hooks::default()
        });
        let got = p.text_method().await;
        assert!(
            matches!(&got, Err(why) if why.contains("keeps no history")),
            "{got:?}"
        );
    }
);

// a journal that was made again starts at a lower place than the rows of the one before it
case!(a_row_of_an_older_journal_does_not_hide_a_withheld_one, b, {
    let mut p = proj("v0\n", b).await;
    p.takes_the_file(b).await;
    let s = p.trunk;
    let doc = p
        .svc
        .call(move |b, st| st.paths(b, s))
        .await
        .unwrap()
        .unwrap()[Path::new("a.txt")];
    let row = spor::JournalBase {
        segment: 9,
        offset: 0,
        hash: hash("v0\n"),
        stream: s,
        stream_doc: doc,
        anchor: Some(Version::default()),
        why: None,
        unsaved: false,
        rel: Some(PathBuf::from("a.txt")),
        replaces: None,
    };
    let (root, journal) = (p.root.clone(), p.doc());
    p.svc
        .call(move |_b, st| st.put_journal_base(&root, journal, &row))
        .await
        .unwrap()
        .unwrap();
    p.answers(&Arc::new(std::sync::Mutex::new(Privacy::Ignored)));
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "x");
    p.intake().await;
    let bases = p.bases().await;
    assert!(bases.iter().all(|r| r.segment != 9), "{bases:?}");
    let got = p.text_method().await;
    assert!(
        matches!(&got, Err(why) if why.contains("Save the file")),
        "{got:?}"
    );
});

// the editor opened the private file and typed nothing: the typing after it is normal again stands on that opening
case!(
    a_private_opening_with_no_typing_lets_no_later_typing_stand_on_an_older_text,
    b,
    {
        let mut p = proj("v0\n", b).await;
        let word = Arc::new(std::sync::Mutex::new(Privacy::Normal));
        p.answers(&word);
        let mut r = p.open(b, 7);
        p.type_text(b, &mut r, "a");
        p.save(b, &mut r);
        p.intake().await;
        *saman::lock(&word) = Privacy::Denied;
        p.write(b, "v1\n");
        let mut r = p.open(b, 8);
        p.intake().await;
        *saman::lock(&word) = Privacy::Normal;
        p.type_text(b, &mut r, "b");
        p.intake().await;
        let got = p.read().await;
        assert!(got.is_err(), "not known, not an older text: {got:?}");
    }
);
// ---- the model ----
//
// Two projects on one branch name, each with `a.txt`, over one service. Each typed, outside or agent piece is one
// character that no other piece has, so a merge cannot split it and "which pieces are in the text" is a set.
//
// After each intake, for each project:
// 1. no piece is in the text twice;
// 2. each typed piece is in an event of the project's streams or in a row of its quarantine;
// 3. a text with no mark is the text of the disk, with the typing that a window really has (and what an agent put in the
//    stream only);
// 4. the intake changes no answer of a project that nothing was done in;
// and at the end:
// 5. a mark has an end by a save.

#[derive(Clone, Copy, Debug)]
enum Act {
    Type(usize),
    Save(usize),
    /// The run types between the save's intent and its file.
    SaveLate(usize),
    /// The process ends after the file and before the `Saved` record.
    SaveCut(usize),
    Restart(usize),
    NewRun,
    Outside,
    OutsideBack(usize),
    /// The file and its document are removed and made again.
    Remade,
    /// The file and its document are removed and made again with the same text.
    RemadeSame,
    /// A run that was told of a change from outside types and saves over it.
    Overwrite(usize),
    /// The file and its document are renamed, and a new file is made at the old path.
    Renamed,
    /// The checkout goes to another branch.
    Branch,
    /// An agent changes the stream only.
    AgentEdit,
    /// A session writes the file and the hub records it.
    SessionWrite,
    /// A session writes the file and claims it.
    Claim,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    On(usize, Act),
    /// An intake; true: it is stopped after the disk take first.
    Intake(bool),
    Clock(i64),
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        6 => (0..3usize).prop_map(Act::Type),
        3 => (0..3usize).prop_map(Act::Save),
        1 => (0..3usize).prop_map(Act::SaveLate),
        1 => (0..3usize).prop_map(Act::SaveCut),
        2 => (0..3usize).prop_map(Act::Restart),
        1 => Just(Act::NewRun),
        2 => Just(Act::Outside),
        1 => (0..4usize).prop_map(Act::OutsideBack),
        1 => Just(Act::Remade),
        1 => Just(Act::RemadeSame),
        2 => (0..3usize).prop_map(Act::Overwrite),
        1 => Just(Act::Renamed),
        1 => Just(Act::AgentEdit),
        1 => Just(Act::SessionWrite),
        1 => Just(Act::Claim),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        8 => ((0..2usize), act()).prop_map(|(p, a)| Step::On(p, a)),
        3 => any::<bool>().prop_map(Step::Intake),
        1 => (-3000..3000i64).prop_map(Step::Clock),
    ]
}

/// What the model knows of one project.
struct Model {
    p: Proj,
    runs: Vec<Run>,
    /// The text of the file as the hub was last told it: a `Base`, a save, a session's write.
    known: String,
    /// The typed pieces that are in no saved file yet.
    unsaved: String,
    /// The pieces that agents put in the stream only.
    agent: String,
    /// Every typed piece: none may be lost.
    typed: String,
    /// The file changed while typing was not saved: "not known" is a right answer until a save.
    conflict: bool,
    /// Texts that a save left on the disk.
    saved: Vec<String>,
    /// Each trunk the project had.
    trunks: Vec<StreamId>,
    /// Nothing was told since the checkout went to this branch: its trunk may have no document.
    fresh_branch: bool,
    /// The branch that the checkout is on; a run holds the one of its `Base`.
    branch: u32,
    /// Typed pieces that are in the text of this branch or of an earlier one: a journal's typing goes to the branch of
    /// its `Base`, and a `Base` that the hub reads after a switch is of the new branch.
    either: String,
    /// Something was done in the project since the last check.
    touched: bool,
    /// A save that no intake has seen: a change from outside now can leave the hub unsure.
    pending: bool,
    /// The pieces that were written from outside: no agent is their author.
    outside: String,
    /// Where the trees of this project's claims are.
    checkpoints: Arc<tempfile::TempDir>,
}

/// The numbers that pieces, writers and branches are made from, one row for both projects.
struct Numbers {
    piece: u32,
    writer: u8,
    branch: u32,
}

impl Numbers {
    /// A piece is a line of its own: the history gives a changed line to the one who changed it, whole, so who is the
    /// author of a piece is told only where no other piece shares its line.
    fn piece(&mut self) -> String {
        self.piece += 1;
        format!("{}\n", char::from_u32(0x4e00 + self.piece).unwrap())
    }
}

fn set_of(parts: &[&str]) -> std::collections::BTreeSet<char> {
    parts
        .iter()
        .flat_map(|p| p.chars())
        .filter(|c| *c != '\n')
        .collect()
}

impl Model {
    fn new(p: Proj) -> Model {
        let trunk = p.trunk;
        Model {
            p,
            runs: Vec::new(),
            known: String::new(),
            unsaved: String::new(),
            agent: String::new(),
            typed: String::new(),
            conflict: false,
            saved: vec![String::new()],
            trunks: vec![trunk],
            fresh_branch: false,
            branch: 0,
            either: String::new(),
            touched: true,
            pending: false,
            outside: String::new(),
            checkpoints: Arc::new(tempfile::tempdir().unwrap()),
        }
    }

    /// Another wrote the file: each run but `writer` was told.
    fn stale_others(&mut self, writer: Option<usize>) {
        for (i, r) in self.runs.iter_mut().enumerate() {
            if Some(i) != writer {
                r.stale = true;
                r.outside = false;
            }
        }
    }

    /// The file was written from outside: each run is told.
    fn changed_outside(&mut self) {
        for r in &mut self.runs {
            r.outside |= !r.stale;
            r.stale = true;
        }
        self.conflict |= self.pending;
    }

    /// The file is another document from now on: what no save wrote belongs to the old one.
    fn another_file(&mut self, text: &str) {
        self.conflict |= !self.unsaved.is_empty();
        self.unsaved.clear();
        self.agent.clear();
        self.known = text.to_owned();
        self.stale_others(None);
    }

    fn open_run(&mut self, b: &saman::Blocking, n: &mut Numbers) -> Run {
        let file = self.p.disk(b);
        // a `Base` with another text: the typing of before is in no window
        if file != self.known && !self.unsaved.is_empty() {
            self.conflict = true;
            self.unsaved.clear();
        }
        self.known = file;
        n.writer += 1;
        let mut run = self.p.open(b, n.writer);
        run.branch = self.branch;
        run
    }

    fn type_in(&mut self, b: &saman::Blocking, i: usize, n: &mut Numbers) -> String {
        let c = n.piece();
        let mut r = self.runs[i].clone();
        self.p.type_text(b, &mut r, &c);
        match r.branch == self.branch {
            true => self.unsaved.push_str(&c),
            false => self.either.push_str(&c),
        }
        self.runs[i] = r;
        self.typed.push_str(&c);
        c
    }

    /// The file holds `text`, which run `i` wrote: what another run typed and did not save is in the stream no more.
    fn wrote(&mut self, i: usize, text: &str) {
        self.pending = true;
        self.saved.push(text.to_owned());
        // a run of an earlier branch tells the hub of that branch: this one is not told, and keeps its typing
        if self.runs[i].branch == self.branch {
            self.unsaved.clear();
            self.known = text.to_owned();
            self.fresh_branch = false;
        } else {
            self.either.push_str(&std::mem::take(&mut self.unsaved));
        }
        self.stale_others(Some(i));
    }

    /// A session writes the file and tells the hub: at the write, or (`claim`) later.
    async fn session(&mut self, b: &saman::Blocking, n: &mut Numbers, claim: bool) {
        let text = format!("{}{}", self.p.disk(b), n.piece());
        let told = if claim {
            self.p
                .claim_from_tree(&text, self.checkpoints.clone())
                .await
        } else {
            self.p.session(&text, false).await
        };
        self.stale_others(None);
        if told.is_ok() {
            self.conflict |= !self.unsaved.is_empty();
            self.known = text;
            self.fresh_branch = false;
        }
    }

    async fn act(&mut self, b: &saman::Blocking, a: Act, n: &mut Numbers) {
        self.touched = true;
        match a {
            Act::Type(i) => {
                let i = i % self.runs.len();
                // a run that was told of an outside change does not type on
                if !self.runs[i].stale {
                    let _typed = self.type_in(b, i, n);
                }
            }
            Act::Save(i) => {
                let i = i % self.runs.len();
                if !self.runs[i].stale {
                    let mut r = self.runs[i].clone();
                    self.p.save(b, &mut r);
                    let text = r.text.clone();
                    self.runs[i] = r;
                    self.wrote(i, &text);
                }
            }
            Act::SaveLate(i) | Act::SaveCut(i) => {
                let i = i % self.runs.len();
                if self.runs[i].stale {
                    return;
                }
                let r = self.runs[i].clone();
                let (upto, text, seqs) = (r.parent, r.text.clone(), vec![(r.w, r.seq)]);
                let j = self.p.journal(b);
                j.saving(self.p.doc(), upto, hash(&text), seqs.clone())
                    .unwrap()
                    .sync(b)
                    .unwrap();
                if matches!(a, Act::SaveLate(_)) {
                    let late = self.type_in(b, i, n);
                    self.p.write(b, &text);
                    j.mark_saved(b, self.p.doc(), upto, seqs).unwrap();
                    j.sync(b).unwrap();
                    self.wrote(i, &text);
                    // typed after the intent: it is in no file yet
                    if self.runs[i].branch == self.branch {
                        self.unsaved = late;
                    }
                } else {
                    self.p.write(b, &text);
                    self.wrote(i, &text);
                    self.runs[i] = self.open_run(b, n);
                }
            }
            Act::Restart(i) => {
                let i = i % self.runs.len();
                if self.runs[i].dirty && !self.runs[i].stale {
                    // the restart replays: the buffer and the chain stay, the writer is new
                    n.writer += 1;
                    self.runs[i].w = run_writer(n.writer);
                    self.runs[i].seq = 0;
                } else {
                    self.runs[i] = self.open_run(b, n);
                }
            }
            Act::NewRun => {
                if self.runs.len() < 3 {
                    let r = self.open_run(b, n);
                    self.runs.push(r);
                }
            }
            Act::Outside => {
                let piece = n.piece();
                self.outside.push_str(&piece);
                let now = format!("{}{piece}", self.p.disk(b));
                self.p.write(b, &now);
                self.changed_outside();
            }
            Act::OutsideBack(k) => {
                let now = self.saved[k % self.saved.len()].clone();
                if now != self.p.disk(b) {
                    self.p.write(b, &now);
                    self.changed_outside();
                }
            }
            Act::Overwrite(i) => {
                let i = i % self.runs.len();
                if !self.runs[i].outside {
                    return;
                }
                let _typed = self.type_in(b, i, n);
                let mut r = self.runs[i].clone();
                self.p.save(b, &mut r);
                let text = r.text.clone();
                (r.stale, r.outside) = (false, false);
                self.runs[i] = r;
                self.wrote(i, &text);
                // the hub can set the typing aside, so "not known" is a right answer until the next save
                self.conflict = true;
            }
            Act::RemadeSame => {
                let same = self.p.disk(b);
                if same.is_empty() {
                    return;
                }
                self.p.tool("a.txt", None).await;
                self.p.write(b, &same);
                self.p.tool_text(&same).await;
                self.another_file(&same);
            }
            Act::Remade => {
                let new = n.piece();
                self.p.tool("a.txt", None).await;
                self.p.write(b, &new);
                self.p.tool_text(&new).await;
                self.another_file(&new);
            }
            Act::Renamed => {
                let new = n.piece();
                let to = format!("{}.txt", n.piece().trim_end());
                if self.p.has("a.txt").await {
                    self.p.rename("a.txt", to).await;
                }
                self.p.write(b, &new);
                self.p.tool_text(&new).await;
                self.another_file(&new);
            }
            Act::Branch => {
                n.branch += 1;
                let name = format!("b{}", n.branch);
                let head = self.p.dir.join(".git/HEAD");
                eitri::fs::write(b, head, format!("ref: refs/heads/{name}\n")).unwrap();
                let opened = self.p.svc.open_project(&self.p.dir, &name).await;
                self.p.trunk = opened.unwrap().0;
                self.trunks.push(self.p.trunk);
                self.branch = n.branch;
                self.either.push_str(&std::mem::take(&mut self.unsaved));
                self.agent.clear();
                self.known = self.p.disk(b);
                self.fresh_branch = true;
            }
            Act::AgentEdit => {
                if let Ok(Some(seen)) = self.p.read().await {
                    let c = n.piece();
                    self.p.agent_text(&format!("{seen}{c}")).await;
                    self.agent.push_str(&c);
                }
            }
            Act::SessionWrite => self.session(b, n, false).await,
            Act::Claim => self.session(b, n, true).await,
        }
    }

    /// The invariants 1 to 3.
    async fn check(&self, b: &saman::Blocking) -> Result<(), String> {
        let file = self.p.disk(b);
        let may_not_know = self.conflict || file != self.known;
        match self.p.read().await {
            Err(why) if may_not_know && why.contains("not known") => {}
            Err(why) => {
                return Err(format!(
                    "no text, with no reason for it: {why}; rows: {:?}",
                    self.p.rows().await
                ));
            }
            Ok(None) if self.fresh_branch => {}
            Ok(None) => return Err("the stream has no document".to_owned()),
            Ok(Some(text)) => {
                let have = set_of(&[&text]);
                if have.len() != text.chars().filter(|c| *c != '\n').count() {
                    return Err(format!("a piece is in the text twice: {text:?}"));
                }
                // a file that the hub was not told of yet may be behind the disk
                let want = set_of(&[&self.known, &self.unsaved, &self.agent]);
                let either = set_of(&[&self.either]);
                if file == self.known
                    && !have.symmetric_difference(&want).all(|c| either.contains(c))
                {
                    return Err(format!(
                        "a text with no mark that no window has: {text:?}, file {file:?}, unsaved {:?}, agent {:?}",
                        self.unsaved, self.agent
                    ));
                }
            }
        }
        let mut trunks = Vec::new();
        for s in &self.trunks {
            let s = *s;
            trunks.push(
                self.p
                    .svc
                    .call(move |b, st| st.events(b, s, None, &Version::default()))
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        let rows = self.p.rows().await;
        let quarantined = rows.iter().filter_map(|r| match &r.why {
            BadWhy::Unanchored { event } | BadWhy::Clash { event } => Some(event),
            BadWhy::MissingParent { event, .. } => event.as_ref(),
            _ => None,
        });
        let waiting = self.waiting().await;
        // each typed piece is in a stream, in a row, or waits in the journal
        let mut held = String::new();
        for e in trunks.iter().flatten().chain(quarantined).chain(&waiting) {
            if let Op::Insert { text, .. } | Op::Delete { text, .. } = &e.op {
                held.push_str(text);
            }
        }
        for events in &trunks {
            // what the windows placed in this stream, what the disk put in, and what the disk or a save took out again
            let (mut placed, mut disks, mut taken_back) =
                (String::new(), String::new(), String::new());
            for e in events {
                let (Op::Insert { text, .. } | Op::Delete { text, .. }) = &e.op else {
                    continue;
                };
                let insert = matches!(e.op, Op::Insert { .. });
                let writer = e.id.writer;
                let by = self
                    .p
                    .svc
                    .call(move |_, st| st.writer_of(writer))
                    .await
                    .unwrap()
                    .unwrap();
                // the hub's writer for what it finds on the disk is no agent: it is the author of what came from outside
                let disk = crate::streams::sessions::is_disk_base(&by);
                // the tool of the model's `Remade` acts writes what the file holds, whoever made that text: the new
                // document is that tool's, as a file that git makes again is git's
                let tool = by.name == "outside:test";
                let agent =
                    !disk && !tool && matches!(by.kind, WriterKind::Agent | WriterKind::Outside);
                match insert {
                    true if disk => disks.push_str(text),
                    true if by.kind == WriterKind::Person => placed.push_str(text),
                    false if disk || by.name.ends_with("save") => taken_back.push_str(text),
                    _ => {}
                }
                let theirs =
                    |c: char| c != '\n' && (self.typed.contains(c) || self.outside.contains(c));
                if insert && agent && text.chars().any(theirs) {
                    return Err(format!(
                        "an agent is the author of {text:?}, which it did not make; writer {:?}; all events: {events:?}; rows: {rows:?}",
                        by.name
                    ));
                }
            }
            // the disk is the author of typed text only until the window's own event of it is in the stream
            let stays = |c: char| {
                c != '\n' && self.typed.contains(c) && placed.contains(c) && !taken_back.contains(c)
            };
            if let Some(c) = disks.chars().find(|c| stays(*c)) {
                return Err(format!(
                    "the disk stays the author of {c:?}, which the window placed; all events: {events:?}; rows: {rows:?}"
                ));
            }
        }
        match self.typed.chars().find(|c| !held.contains(*c)) {
            Some(c) => Err(format!("the typed piece {c:?} is lost; rows: {rows:?}")),
            None => Ok(()),
        }
    }

    /// The events of the journal that the hub has not passed and that wait: a parent of each is not in the stream of the
    /// `Base` before it.
    async fn waiting(&self) -> Vec<Event> {
        let (root, doc) = (self.p.root.clone(), self.p.doc());
        self.p
            .svc
            .call(move |b, st| {
                let from = st.journal_pos(&root, doc)?.unwrap_or_default();
                let read = skra::Journal::read_checked(b, &root, doc, from)?;
                let bases = st.journal_bases(&root, doc)?;
                let mut out = Vec::new();
                for (ev, at) in read.events.into_iter().zip(read.at) {
                    let Some(base) = bases.iter().rev().find(|r| (r.segment, r.offset) < at) else {
                        continue;
                    };
                    let has = st.events(b, base.stream, None, &Version::default())?;
                    if ev.parents.0.iter().any(|p| !has.iter().any(|e| e.id == *p)) {
                        out.push(ev);
                    }
                }
                Ok::<_, villa::Error>(out)
            })
            .await
            .unwrap()
            .unwrap()
    }
}

impl Proj {
    /// Another project on the same service and the same branch name, with a file at the same path.
    async fn beside(&self, b: &saman::Blocking, name: &str) -> Proj {
        let dir = self.dir.join(name);
        eitri::fs::create_dir_all(b, &dir).unwrap();
        repository(b, &dir);
        let trunk = trunk_of(&self.svc, &dir).await;
        let p = Proj {
            d: self.d.clone(),
            root: journal_root(&self.svc, &dir),
            dir,
            svc: self.svc.clone(),
            trunk,
            clock: self.clock,
            failed: None,
        };
        p.write(b, "");
        p
    }

    /// A session makes `a.txt` be `text`: by a shell command that the step's claim takes, or by its write tool, whose
    /// rename lands as the editor's sessions land it.
    async fn session(&self, text: &str, claim: bool) -> villa::Result<()> {
        let (svc, dir, t) = (self.svc.clone(), self.dir.clone(), text.to_owned());
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &dir)
                .expect("a checkout the editor opened");
            let file = dir.join("a.txt");
            if claim {
                eitri::fs::write(b, file, &t).unwrap();
                let named = ["a.txt".to_string()];
                tree.claim(
                    b,
                    StepClaim {
                        named: &named,
                        plain_git: false,
                        reports: &[],
                        sid: "a1",
                        cause: Cause::default(),
                        end: 0.0,
                        start: None,
                    },
                )
            } else {
                let bytes = t.clone().into_bytes();
                let landing = Landing::new(move |b| {
                    eitri::fs::write(b, file, &bytes).map_err(|e| villa::Error::io(e.to_string()))
                });
                tree.on_agent_write(b, "a.txt", t.as_bytes(), "a1", Cause::default(), &landing)
            }
        })
        .await
        .unwrap()
    }

    /// A shell command of a session makes `a.txt` be `text`: the hub took a tree before it, and the step's claim takes
    /// the file.
    async fn claim_from_tree(
        &self,
        text: &str,
        checkpoints: Arc<tempfile::TempDir>,
    ) -> villa::Result<()> {
        let (svc, dir, t) = (self.svc.clone(), self.dir.clone(), text.to_owned());
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &dir)
                .expect("a checkout the editor opened");
            let cause = Cause {
                session: Some("a1".into()),
                ..Cause::default()
            };
            let start = Start {
                mark: tree.mark(b, &cause)?,
                tree: crate::snapshot::write_tree_before(
                    b,
                    &crate::snapshot::Checkpoints::unguarded(checkpoints.path().to_path_buf()),
                    &dir,
                    "a1",
                )?,
                checkpoints: checkpoints.path().to_path_buf(),
                before_run: true,
            };
            eitri::fs::write(b, dir.join("a.txt"), &t).unwrap();
            let named = ["a.txt".to_string()];
            tree.claim(
                b,
                StepClaim {
                    named: &named,
                    plain_git: false,
                    reports: &[],
                    sid: "a1",
                    cause,
                    end: 0.0,
                    start: Some(&start),
                },
            )
        })
        .await
        .unwrap()
    }

    async fn has(&self, path: &'static str) -> bool {
        let s = self.trunk;
        self.svc
            .call(move |b, st| st.paths(b, s).unwrap().contains_key(Path::new(path)))
            .await
            .unwrap()
    }

    /// An agent's change of the stream's `a.txt` to `text`, in no file: what a merge of its task's stream brings.
    async fn agent_text(&self, text: &str) {
        let (s, text) = (self.trunk, text.to_owned());
        self.svc
            .call(move |b, st| {
                let w = agent_writer(st, &ext()).unwrap();
                let (by, path) = (By(w, None), Path::new("a.txt"));
                let evs = whole_text_events(b, st, s, by, path, Some(&text), None).unwrap();
                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
                    .unwrap();
            })
            .await
            .unwrap();
    }

    /// A tool makes the stream's `a.txt` be `text`.
    async fn tool_text(&self, text: &str) {
        let (s, root, text) = (self.trunk, self.dir.clone(), text.to_owned());
        self.svc
            .call(move |b, st| {
                let w = tool_writer(st, "test", &root).unwrap();
                let (by, path) = (By(w, None), Path::new("a.txt"));
                let evs = whole_text_events(b, st, s, by, path, Some(&text), None).unwrap();
                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)
                    .unwrap();
            })
            .await
            .unwrap();
    }
}

async fn model(steps: &[Step], b: &saman::Blocking) -> Result<(), String> {
    let first = proj("", b).await;
    let second = first.beside(b, "second").await;
    let mut n = Numbers {
        piece: 0,
        writer: 0,
        branch: 0,
    };
    let mut both = [Model::new(first), Model::new(second)];
    for m in &mut both {
        let run = m.open_run(b, &mut n);
        m.runs.push(run);
    }
    let end = [Step::Intake(false)];
    for (at, step) in steps.iter().chain(&end).enumerate() {
        match *step {
            Step::On(p, a) => both[p].act(b, a, &mut n).await,
            Step::Clock(d) => {
                for m in &mut both {
                    m.p.clock = m.p.clock.saturating_add_signed(d);
                }
            }
            Step::Intake(crash) => {
                let mut before = Vec::new();
                for m in &both {
                    before.push(if m.touched {
                        None
                    } else {
                        Some(m.p.read().await)
                    });
                }
                if crash {
                    both[0].p.crash_next(spor::Crash::AfterDiskTake).await;
                    let _stopped = both[0].p.svc.intake_once().await;
                    // the process that stopped is gone: a stop that this pass did not come to does not wait for a later one
                    both[0].p.crash_off().await;
                }
                // one service: one intake takes the journals of both
                let failed = both[0]
                    .p
                    .svc
                    .intake_once()
                    .await
                    .err()
                    .map(|e| e.to_string());
                for (i, (m, before)) in both.iter_mut().zip(before).enumerate() {
                    m.p.failed = failed.clone();
                    // the hub may have found no text for the typing of a file that changed
                    m.conflict |= !m.unsaved.is_empty() && m.p.disk(b) != m.known;
                    let of = |e| format!("project {i} after step {at} of {steps:?}: {e}");
                    if let Some(before) = before {
                        let now = m.p.read().await;
                        if now != before {
                            return Err(of(format!(
                                "the other project changed this answer: {before:?} to {now:?}"
                            )));
                        }
                    }
                    m.check(b).await.map_err(of)?;
                    (m.touched, m.pending) = (false, false);
                }
            }
        }
    }
    // what still waits for a parent comes out: a test sets the bound, so that it is in a row, with its text
    for m in &mut both {
        m.p.svc.set_hold(100, std::time::Duration::ZERO);
        m.p.intake().await;
        let left = m.waiting().await;
        if !left.is_empty() {
            return Err(format!("still waits at the end of {steps:?}: {left:?}"));
        }
    }
    // a mark has an end by a save
    for (i, m) in both.iter_mut().enumerate() {
        m.runs.clear();
        let run = m.open_run(b, &mut n);
        m.runs.push(run);
        let _typed = m.type_in(b, 0, &mut n);
        let mut r = m.runs[0].clone();
        m.p.save(b, &mut r);
        let text = r.text.clone();
        m.wrote(0, &text);
        m.p.intake().await;
        // the save ends every doubt: the text is known, and it is the right one
        (m.conflict, m.fresh_branch) = (false, false);
        m.check(b)
            .await
            .map_err(|e| format!("project {i} after a save at the end of {steps:?}: {e}"))?;
    }
    Ok(())
}

/// Work in two projects in any order: see the invariants above. A failure names the seed and the smallest steps.
///
/// Run by hand, not in the gate: it still finds orders in which a window types and saves over a file that went back
/// unseen. No part of the editor types yet, and none may before those are repaired. The orders that are right are fixed
/// cases above, and those run in the gate.
#[test]
#[ignore = "finds orders of a typing window that are not solved; it runs in the gate again before any window types"]
fn any_order_of_work_gives_a_right_text_or_none() {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).unwrap();
    let mut runner = TestRunner::new_with_rng(
        Config {
            // more orders for one run: `PROPTEST_CASES=5000`
            cases: stig::var("PROPTEST_CASES")
                .and_then(|n| n.parse().ok())
                .unwrap_or(48),
            failure_persistence: None,
            ..Config::default()
        },
        TestRng::from_seed(RngAlgorithm::ChaCha, &seed),
    );
    let steps = proptest::collection::vec(step(), 1..18);
    runner
        .run(&steps, |steps| {
            saman::entry(|b| run(model(&steps, b)))
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .map_err(TestCaseError::fail)
        })
        .unwrap_or_else(|e| panic!("seed {seed:?}: {e}"));
}

// a window that typed nothing, and a later one that was told the file: nothing is unknown
case!(
    a_window_with_no_typing_before_a_later_one_marks_nothing,
    b,
    {
        let mut p = proj("", b).await;
        p.open(b, 7);
        p.write(b, "X\n");
        p.open(b, 8);
        p.intake().await;
        assert_eq!(p.read().await, Ok(Some("X\n".to_owned())));
    }
);

// orders that the random test found, or that reading found, held here so that they do not depend on the seed
case!(the_orders_that_failed_give_a_right_text, b, {
    use Act::{Branch, NewRun, Outside, Overwrite, RemadeSame, Restart, Save, SessionWrite, Type};
    use Step::{Intake, On};
    let orders: [&[Step]; 10] = [
        // the intake that was to stop had no disk take to stop after
        &[Intake(false), On(0, Outside), Intake(true)],
        // a file made again with the same text, with a window that the hub was not told of yet
        &[On(1, Outside), On(1, RemadeSame), On(0, Type(0))],
        &[
            On(1, Outside),
            Intake(false),
            On(1, Overwrite(0)),
            On(0, Type(0)),
        ],
        // the hub finds a saved file before it places the typing
        &[
            On(1, Outside),
            On(1, Restart(0)),
            On(0, Type(0)),
            On(1, Type(0)),
            On(1, Save(0)),
        ],
        // a tool makes a file again that holds saved typing
        &[On(0, Type(0)), On(0, Save(0)), On(0, RemadeSame)],
        // typing in a window from before the checkout went to another branch
        &[On(1, SessionWrite), On(0, Branch), On(0, Type(0))],
        // and a later one, on typing that the other branch holds: it waits in the journal for that
        &[
            On(0, SessionWrite),
            On(1, Type(0)),
            On(1, NewRun),
            On(1, Branch),
            On(1, Type(0)),
        ],
        // a window with no typing before a later one
        &[On(0, Outside), On(0, NewRun)],
        // a session's write after a change that the window did not see: the agent is not the author of that line
        &[On(0, Outside), On(0, SessionWrite), On(0, Type(0))],
        // and after saved typing
        &[On(0, Type(0)), On(0, Save(0)), On(0, SessionWrite)],
    ];
    for steps in orders {
        if let Err(e) = model(steps, b).await {
            panic!("{steps:?}: {e}");
        }
    }
});

// The order below is finding F3: the hub reads the window's `Base` only after the change of the branch, and after
// a session wrote the file there, so the typing has no place and the new branch's text is marked.
// A change of the branch with unsaved typing is not solved (design page "Unsaved text over a branch change"), so
// the random orders have no `Branch`. Each order here goes wrong that way: it must still fail, and it leaves this list
// when the design is built.
case!(orders_over_a_branch_change_that_are_not_solved, b, {
    use Act::{Branch, Claim, Type};
    use Step::On;
    let orders: [&[Step]; 1] = [&[On(0, Type(0)), On(0, Branch), On(0, Type(0)), On(0, Claim)]];
    let mut got = Vec::new();
    for steps in orders {
        got.push(model(steps, b).await);
    }
    assert!(got.iter().all(Result::is_err), "{got:?}");
});

// typing over a switch waits for an event of the other branch: when that branch does not come back, the typed text is
// in the row
case!(typing_that_waited_too_long_is_in_its_row, b, {
    let mut p = proj("", b).await;
    let mut r = p.open(b, 7);
    p.type_text(b, &mut r, "first");
    p.intake().await;
    p.open(b, 8);
    let head = p.dir.join(".git/HEAD");
    eitri::fs::write(b, head, "ref: refs/heads/other\n").unwrap();
    p.trunk = p.svc.open_project(&p.dir, "other").await.unwrap().0;
    p.type_text(b, &mut r, "kept words");
    p.intake().await;
    p.svc.set_hold(100, std::time::Duration::ZERO);
    p.intake().await;
    let rows = p.rows().await;
    assert!(format!("{rows:?}").contains("kept words"), "{rows:?}");
});

// a `Base` of a text that the hub never saw, with no typing on it: the file's text comes in as the disk's, and nothing is
// marked
case!(a_window_of_an_unknown_text_marks_nothing_until_typing, b, {
    let mut p = proj("v0\n", b).await;
    let mut r = p.open(b, 7);
    p.write(b, "w\n");
    p.intake().await;
    assert_eq!(p.read().await, Ok(Some("w\n".to_owned())));
    p.type_text(b, &mut r, "1");
    p.intake().await;
    let got = p.read().await;
    assert!(
        matches!(&got, Err(why) if why.contains("not known")),
        "{got:?}"
    );
});

// a shell call names no file, so what changed while it ran can be the user's too; a call that names one file is sure of
// that file only
case!(only_a_file_that_the_call_named_is_the_agents_alone, b, {
    for names in [&[][..], &["a.txt"][..]] {
        let p = proj("v1\n", b).await;
        eitri::fs::write(b, p.dir.join("b.txt"), "b\n").unwrap();
        eitri::fs::remove_dir_all(b, p.dir.join(".git")).unwrap();
        git_in(b, &p.dir, &["init", "-q", "-b", "main"]);
        git_in(b, &p.dir, &["add", "a.txt", "b.txt"]);
        git_in(b, &p.dir, &["commit", "-q", "-m", "base"]);
        let held = tempfile::tempdir().unwrap();
        let (svc, dir, checkpoints) = (p.svc.clone(), p.dir.clone(), held.path().to_path_buf());
        let named: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
        crate::clock::blocking(move |b| {
            let tree = Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &dir)
                .unwrap();
            let cause = Cause {
                session: Some("a1".into()),
                step: Some("3".into()),
                ..Cause::default()
            };
            let start = Start {
                mark: tree.mark(b, &cause).unwrap(),
                tree: crate::snapshot::write_tree_before(
                    b,
                    &crate::snapshot::Checkpoints::unguarded(checkpoints.clone()),
                    &dir,
                    "a1",
                )
                .unwrap(),
                checkpoints,
                before_run: true,
            };
            // the call writes one file, and the user saves the other while it runs
            eitri::fs::write(b, dir.join("a.txt"), "v2\n").unwrap();
            eitri::fs::write(b, dir.join("b.txt"), "mine\n").unwrap();
            let step = StepClaim {
                named: &named,
                reports: &[],
                plain_git: true,
                sid: "a1",
                cause,
                end: 0.0,
                start: Some(&start),
            };
            tree.claim(b, step).unwrap();
        })
        .await
        .unwrap();
        let svc = p.svc.clone();
        let kept = crate::clock::blocking(move |b| crate::streams::revert::kept(b, &svc, "a1", 0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            kept[Path::new("a.txt")].unsure,
            names.is_empty(),
            "{names:?}"
        );
        assert!(kept[Path::new("b.txt")].unsure, "{names:?}");
    }
});
