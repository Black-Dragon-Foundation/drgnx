//! Where typed text lands: the intake gives the events that stand on a `Base` the version of the text that the file had,
//! or keeps them out of the stream. Over real journals, a real file and the real store.
//!
//! Each test asks what a reader gets (a text, or "not known"), which events the stream has (writer and parents) and what
//! the quarantine holds.

use super::*;
use crate::streams::Hooks;
use crate::streams::door::tool_writer;
use crate::streams::edit::{By, whole_text_events};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use skra::BadWhy;
use spor::{Cause, TakeFrom};
use std::sync::atomic::{AtomicBool, Ordering};

/// A project with one file, the hub's service and a clock for the events.
struct Proj {
    d: tempfile::TempDir,
    svc: Service,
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
    /// Another wrote the file since this run read it: it was told, and does not type or save until it restarts.
    stale: bool,
}

fn hash(t: &str) -> [u8; 32] {
    skra::content_hash(t.as_bytes())
}

async fn proj(text: &str, b: &saman::Blocking) -> Proj {
    let d = tempfile::tempdir().unwrap();
    let svc = service(d.path()).await;
    let trunk = trunk_of(&svc, d.path()).await;
    let root = journal_root(&svc, d.path());
    let p = Proj {
        d,
        svc,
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
        self.d.path().join("a.txt")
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

    /// A new run with writer number `n` opens the file: its `Base` is in the journal.
    fn open(&self, b: &saman::Blocking, n: u8) -> Run {
        let text = self.disk(b);
        let j = self.journal(b);
        j.base(b, self.doc(), hash(&text), Some(&self.file()))
            .unwrap();
        j.sync(b).unwrap();
        Run {
            w: run_writer(n),
            seq: 0,
            parent: None,
            dirty: false,
            stale: false,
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
    p.svc
        .edit_as(&ext(), edit_new(p.trunk, "a.txt", "v0\n1A"))
        .await
        .unwrap();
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
        self.tool_from(self.d.path().to_path_buf(), path, text)
            .await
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
    async fn rename(&self, from: &'static str, to: &'static str) {
        let (s, root) = (self.trunk, self.d.path().to_path_buf());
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
                        to: to.into(),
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

case!(
    a_file_of_another_project_at_the_same_path_is_not_written,
    b,
    {
        let mut p = proj("v0\n", b).await;
        let other = p.d.path().join("other");
        p.tool_from(other, "a.txt", Some("theirs\n")).await;
        let mut r = p.open(b, 7);
        let one = p.type_text(b, &mut r, "1");
        p.intake().await;
        let events = p.events().await;
        assert!(
            events.iter().all(|e| e.id != one.id),
            "typing of this project is in the other's file: {events:?}"
        );
        let got = p.read().await;
        assert_eq!(got, Ok(Some("theirs\n".to_owned())));
    }
);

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

// ---- the model ----

#[derive(Clone, Debug)]
enum Step {
    Type(usize),
    Save(usize),
    Restart(usize),
    Outside,
    OutsideBack(usize),
    NewRun,
    AgentEdit,
    /// An intake; true: it is stopped after the disk take first.
    Intake(bool),
    Clock(i64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0..3usize).prop_map(Step::Type),
        3 => (0..3usize).prop_map(Step::Save),
        2 => (0..3usize).prop_map(Step::Restart),
        2 => Just(Step::Outside),
        1 => (0..4usize).prop_map(Step::OutsideBack),
        1 => Just(Step::NewRun),
        1 => Just(Step::AgentEdit),
        4 => any::<bool>().prop_map(Step::Intake),
        1 => (-3000..3000i64).prop_map(Step::Clock),
    ]
}

/// What the model knows. Each typed or outside piece is one character that no other piece has, so a merge cannot split
/// it and "which pieces are in the text" is a comparison of sorted characters.
struct Model {
    runs: Vec<Run>,
    /// The text of the file as the last `Base` or save of the journal says it was.
    known: String,
    /// The typed characters that are in no saved file yet.
    unsaved: String,
    /// The characters that agents put in the stream.
    agent: String,
    /// Every typed character: none may be lost.
    typed: String,
    /// The file changed while typing was not saved: "not known" is a right answer until the user chooses.
    conflict: bool,
    /// The typing that was not saved when its file changed: the hub may have it in the text (it took it before it could
    /// learn of the change) or keep it out.
    aside: String,
    /// Texts that a save left on the disk.
    saved: Vec<String>,
    next_char: u32,
    next_writer: u8,
}

impl Model {
    fn piece(&mut self) -> String {
        self.next_char += 1;
        char::from_u32(0x4e00 + self.next_char).unwrap().to_string()
    }

    /// Another wrote the file: each run but `writer` was told.
    fn stale_others(&mut self, writer: Option<usize>) {
        for (i, r) in self.runs.iter_mut().enumerate() {
            if Some(i) != writer {
                r.stale = true;
            }
        }
    }

    /// A `Base` with the text `file` goes into the journal.
    fn base(&mut self, file: &str) {
        if file != self.known && !self.unsaved.is_empty() {
            self.conflict = true;
            self.aside.push_str(&self.unsaved);
            self.unsaved.clear();
        }
        self.known = file.to_owned();
    }
}

fn sorted(parts: &[&str]) -> Vec<char> {
    let mut c: Vec<char> = parts.iter().flat_map(|p| p.chars()).collect();
    c.sort_unstable();
    c
}

async fn open_run(p: &Proj, m: &mut Model, b: &saman::Blocking) -> Run {
    let file = p.disk(b);
    m.base(&file);
    m.next_writer += 1;
    p.open(b, m.next_writer)
}

async fn check(p: &Proj, m: &Model, b: &saman::Blocking) -> Result<(), String> {
    let file = p.disk(b);
    let want = sorted(&[&m.known, &m.unsaved, &m.agent]);
    let may_not_know = m.conflict || file != m.known;
    match p.read().await {
        Err(why) if may_not_know && why.contains("not known") => {}
        Err(why) => return Err(format!("no text, with no reason for it: {why}")),
        Ok(None) => return Err("the stream has no document".to_owned()),
        Ok(Some(text)) => {
            let kept = m.conflict
                && sorted(&[&m.known, &m.unsaved, &m.agent, &m.aside]) == sorted(&[&text]);
            if sorted(&[&text]) != want && !kept {
                return Err(format!(
                    "a wrong text {text:?}: known {:?}, unsaved {:?}, agent {:?}, file {file:?}",
                    m.known, m.unsaved, m.agent
                ));
            }
            let all_saved =
                !m.conflict && m.unsaved.is_empty() && m.agent.is_empty() && file == m.known;
            if all_saved && text != file {
                return Err(format!("all is saved: {text:?} is not the file {file:?}"));
            }
        }
    }
    let mut held = String::new();
    let events = p.events().await;
    let rows = p.rows().await;
    let quarantined = rows.iter().filter_map(|r| match &r.why {
        skra::BadWhy::Unanchored { event } | skra::BadWhy::Clash { event } => Some(event),
        _ => None,
    });
    for e in events.iter().chain(quarantined) {
        if let Op::Insert { text, .. } | Op::Delete { text, .. } = &e.op {
            held.push_str(text);
        }
    }
    match m.typed.chars().find(|c| !held.contains(*c)) {
        Some(c) => Err(format!("the typed piece {c:?} is lost")),
        None => Ok(()),
    }
}

async fn model(steps: &[Step], b: &saman::Blocking) -> Result<(), String> {
    let mut p = proj("", b).await;
    let mut m = Model {
        runs: Vec::new(),
        known: String::new(),
        unsaved: String::new(),
        agent: String::new(),
        typed: String::new(),
        conflict: false,
        aside: String::new(),
        saved: vec![String::new()],
        next_char: 0,
        next_writer: 0,
    };
    let first = open_run(&p, &mut m, b).await;
    m.runs.push(first);
    for (at, step) in steps.iter().enumerate() {
        match step {
            Step::Type(i) => {
                let i = i % m.runs.len();
                // a run that was told of an outside change does not type on
                if !m.runs[i].stale {
                    let c = m.piece();
                    let mut r = m.runs[i].clone();
                    p.type_text(b, &mut r, &c);
                    m.runs[i] = r;
                    m.unsaved.push_str(&c);
                    m.typed.push_str(&c);
                }
            }
            Step::Save(i) => {
                let i = i % m.runs.len();
                if !m.runs[i].stale {
                    let mut r = m.runs[i].clone();
                    p.save(b, &mut r);
                    m.unsaved.retain(|c| !r.text.contains(c));
                    m.known = r.text.clone();
                    m.saved.push(r.text.clone());
                    m.runs[i] = r;
                    m.stale_others(Some(i));
                }
            }
            Step::Restart(i) => {
                let i = i % m.runs.len();
                if m.runs[i].dirty && !m.runs[i].stale {
                    // the restart replays: the buffer and the chain stay, the writer is new
                    m.next_writer += 1;
                    m.runs[i].w = run_writer(m.next_writer);
                    m.runs[i].seq = 0;
                } else {
                    m.runs[i] = open_run(&p, &mut m, b).await;
                }
            }
            Step::NewRun => {
                if m.runs.len() < 3 {
                    let r = open_run(&p, &mut m, b).await;
                    m.runs.push(r);
                }
            }
            Step::Outside => {
                let now = format!("{}{}", p.disk(b), m.piece());
                p.write(b, &now);
                m.stale_others(None);
            }
            Step::OutsideBack(n) => {
                let now = m.saved[n % m.saved.len()].clone();
                if now != p.disk(b) {
                    p.write(b, &now);
                    m.stale_others(None);
                }
            }
            Step::AgentEdit => {
                if let Ok(Some(seen)) = p.read().await {
                    let c = m.piece();
                    let text = format!("{seen}{c}");
                    let edit = edit_new(p.trunk, "a.txt", &text);
                    let before = p.disk(b);
                    if p.svc.edit_as(&ext(), edit).await.is_ok() {
                        if p.disk(b) == before {
                            m.agent.push_str(&c);
                        } else {
                            m.known = p.disk(b);
                            m.stale_others(None);
                        }
                    }
                }
            }
            Step::Intake(crash) => {
                if *crash {
                    p.crash_next(spor::Crash::AfterDiskTake).await;
                    let _stopped = p.svc.intake_once().await;
                }
                p.intake().await;
                // the hub may have found no text for the typing of a file that changed
                m.conflict |= !m.unsaved.is_empty() && p.disk(b) != m.known;
                check(&p, &m, b)
                    .await
                    .map_err(|e| format!("after step {at} of {steps:?}: {e}"))?;
            }
            Step::Clock(d) => p.clock = p.clock.saturating_add_signed(*d),
        }
    }
    p.intake().await;
    m.conflict |= !m.unsaved.is_empty() && p.disk(b) != m.known;
    check(&p, &m, b)
        .await
        .map_err(|e| format!("at the end of {steps:?}: {e}"))
}

/// Typing, saves, restarts, outside changes, a second run, agent edits and intakes in any order: a reader gets the text
/// the model allows or "not known", never another, and nothing typed is lost.
#[test]
fn any_order_of_work_gives_a_right_text_or_none() {
    let mut runner = TestRunner::new(Config {
        cases: 48,
        failure_persistence: None,
        ..Config::default()
    });
    let steps = proptest::collection::vec(step(), 1..14);
    runner
        .run(&steps, |steps| {
            saman::entry(|b| run(model(&steps, b)))
                .map_err(|e| TestCaseError::fail(e.to_string()))?
                .map_err(TestCaseError::fail)
        })
        .unwrap();
}
