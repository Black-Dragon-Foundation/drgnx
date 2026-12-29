//! The packs of the history: what the journal gives before its segments go, that nothing is kept twice or lost, the
//! secrets, the pause, the second program and the rename.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME, with the history owner.

use std::path::{Path, PathBuf};

use skra::history::{Entry, History, Limits, Why};
use skra::{
    DocId, EventId, Journal, JournalPos, Keep, Made, Settled, Step, StepEdit, StepKind, Version,
    WriterId, content_hash, doc_id_of,
};

const ME: WriterId = WriterId([7; 16]);

struct Bed {
    sb: raun::Sandbox,
    path: PathBuf,
    doc: DocId,
    journal: Journal,
    seq: u64,
    text: String,
}

fn journals(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("journals")
}

fn dir(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("text-history")
}

fn owner(b: &saman::Blocking, sb: &raun::Sandbox, limits: Limits) -> History {
    History::start(b, dir(sb), journals(sb), limits).expect("the owner")
}

impl Bed {
    fn new(b: &saman::Blocking, sb: raun::Sandbox) -> Bed {
        let path = sb.home().join("a.txt");
        let doc = doc_id_of(&path);
        let journal = Journal::open(b, &journals(&sb), doc).expect("the journal");
        journal
            .base(b, doc, content_hash(b""), Some(&path))
            .expect("the base");
        Bed {
            sb,
            path,
            doc,
            journal,
            seq: 0,
            text: String::new(),
        }
    }

    /// `s` is typed at the end, and the file is saved; then the journal drops what the hub has.
    fn save(&mut self, b: &saman::Blocking, s: &str) {
        let at = self.text.chars().count();
        let step = Step {
            doc: self.doc,
            first: EventId {
                writer: ME,
                seq: self.seq,
            },
            parents: Version::default(),
            time_ms: 1,
            kind: StepKind::Typed { continues: false },
            user: true,
            made: Made::Other,
            group: None,
            line: 0,
            edits: vec![StepEdit {
                at,
                del: String::new(),
                ins: s.into(),
                secret: (false, false),
            }],
            before: Vec::new(),
            after: Vec::new(),
        };
        self.seq += 1;
        self.text.push_str(s);
        self.journal.append_step(b, &step).expect("a step");
        let hash = content_hash(self.text.as_bytes());
        let seqs = vec![(ME, self.seq)];
        self.journal
            .saving(self.doc, Some(step.last()), hash, seqs.clone())
            .expect("the intent");
        self.journal
            .mark_saved(b, self.doc, Some(step.last()), seqs.clone())
            .expect("the save point");
        // as after a save of the editor: the journal writes the text again, then drops what the hub has
        let text = self.text.clone().into_bytes();
        let settled = Settled {
            doc: self.doc,
            path: Some(self.path.clone()),
            upto: Some(step.last()),
            seqs,
            saved: true,
            hash,
            len: text.len(),
            text: Box::new(move || Ok(text)),
        };
        let all = JournalPos {
            segment: u32::MAX,
            offset: 0,
        };
        self.journal
            .settle(b, settled, Keep::Text, all)
            .expect("settled");
    }

    fn entries(&self, b: &saman::Blocking, history: &History) -> Vec<Entry> {
        history.read(b, &self.path).expect("the history").0
    }

    fn typed(&self, b: &saman::Blocking, history: &History) -> String {
        self.entries(b, history)
            .iter()
            .filter_map(|e| match e {
                Entry::Step(s) => Some(s.edits[0].ins.clone()),
                _ => None,
            })
            .collect()
    }

    fn folder(&self) -> PathBuf {
        dir(&self.sb)
            .join("files")
            .join(format!("{:016x}", self.doc.0))
    }
}

fn packs(b: &saman::Blocking, folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = eitri::fs::read_dir(b, folder) else {
        return Vec::new();
    };
    entries
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "pack"))
        .collect()
}

fn segments(b: &saman::Blocking, bed: &Bed) -> usize {
    let dir = journals(&bed.sb).join(format!("{:016x}", bed.doc.0));
    eitri::fs::read_dir(b, dir)
        .expect("the journal")
        .filter(|e| {
            let path = e.as_ref().expect("an entry").path();
            path.extension().is_some_and(|x| x == "seg")
        })
        .count()
}

#[test]
fn a_hundred_saves_make_one_pack_with_each_step_one_time() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        for _ in 0..100 {
            bed.save(b, "x");
        }
        assert_eq!(packs(b, &bed.folder()).len(), 1);
        assert_eq!(bed.typed(b, &history), "x".repeat(100));
        assert!(segments(b, &bed) <= 3, "the segments went");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_segment_that_is_in_a_pack_and_still_there_gives_each_step_one_time() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        bed.save(b, "a");
        let first = journals(&bed.sb)
            .join(format!("{:016x}", bed.doc.0))
            .join("0000.seg");
        let left = eitri::fs::read(b, &first).expect("the first segment");
        bed.save(b, "b");
        bed.save(b, "c");
        // the end of the program after the pack and before the removal
        eitri::fs::write(b, &first, left).expect("put back");
        assert_eq!(bed.typed(b, &history), "abc");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_pack_that_cannot_be_written_removes_no_segment() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        // a file where the folder of the packs would be
        eitri::fs::write(b, bed.folder(), b"in the way").expect("in the way");
        for s in ["a", "b", "c"] {
            bed.save(b, s);
        }
        assert!(segments(b, &bed) >= 3);
        assert!(history.trouble().is_some(), "and it is said");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_second_program_leaves_its_segments() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        eitri::fs::create_dir_all(b, dir(&sb)).expect("the folder");
        let other = eitri::open_lock(b, &dir(&sb).join("lock"), 0o600).expect("the lock file");
        other.try_lock().expect("another program has it");
        let history = owner(b, &sb, Limits::default());
        assert!(!history.kept());
        let mut bed = Bed::new(b, sb);
        for s in ["a", "b", "c"] {
            bed.save(b, s);
        }
        assert!(segments(b, &bed) >= 3);
        assert!(packs(b, &bed.folder()).is_empty());
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_secret_that_was_typed_key_by_key_is_in_no_pack() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        let key = format!("AKIA{}", "A".repeat(16));
        bed.save(b, &key);
        bed.save(b, "b");
        bed.save(b, "c");
        let packed: Vec<u8> = packs(b, &bed.folder())
            .iter()
            .flat_map(|p| eitri::fs::read(b, p).expect("a pack"))
            .collect();
        assert!(!packed.is_empty());
        assert!(!packed.windows(4).any(|w| w == b"AKIA"));
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_change_above_1_mib_is_named_and_not_kept() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        bed.save(b, &"y".repeat((1 << 20) + 1));
        bed.save(b, "b");
        bed.save(b, "c");
        let named = bed.entries(b, &history).iter().any(|e| {
            matches!(
                e,
                Entry::Gap {
                    why: Why::TooLarge,
                    ..
                }
            )
        });
        assert!(named);
        let size: u64 = packs(b, &bed.folder())
            .iter()
            .map(|p| eitri::fs::metadata(b, p).expect("a pack").len())
            .sum();
        assert!(size < 1 << 16, "{size}");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_pause_leaves_a_gap() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        bed.save(b, "a");
        bed.save(b, "b");
        bed.save(b, "c");
        history.pause(true);
        bed.save(b, "d");
        bed.save(b, "e");
        history.pause(false);
        bed.save(b, "f");
        let gaps = bed
            .entries(b, &history)
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Entry::Gap {
                        why: Why::Paused,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(gaps, 1);
        history.end(b);
    })
    .unwrap();
}

#[test]
fn one_file_takes_a_quarter_at_most_and_the_oldest_go_first() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let limits = Limits {
            total: 8 << 10,
            pack: 512,
            days: u64::MAX,
        };
        let history = owner(b, &sb, limits);
        let mut bed = Bed::new(b, sb);
        for i in 0..80 {
            bed.save(b, if i < 40 { "o" } else { "n" });
        }
        let size: u64 = packs(b, &bed.folder())
            .iter()
            .map(|p| eitri::fs::metadata(b, p).expect("a pack").len())
            .sum();
        assert!(size <= 2 << 10, "{size}");
        assert!(history.read(b, &bed.path).expect("the history").1.is_some());
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_rename_onto_a_path_with_a_history_sets_the_old_one_aside() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        for s in ["a", "b", "c"] {
            bed.save(b, s);
        }
        let to = bed.sb.home().join("b.txt");
        let target = dir(&bed.sb)
            .join("files")
            .join(format!("{:016x}", doc_id_of(&to).0));
        eitri::fs::create_dir_all(b, &target).expect("an older history");
        assert!(history.renamed(b, &bed.path, &to));
        assert!(!packs(b, &target).is_empty());
        let aside = eitri::fs::read_dir(b, dir(&bed.sb).join("files"))
            .expect("the folder")
            .filter(|e| {
                let path = e.as_ref().expect("an entry").path();
                path.to_string_lossy().contains(".older-")
            })
            .count();
        assert_eq!(aside, 1);
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_forgotten_text_is_in_no_pack() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        for s in ["the-word ", "b", "c"] {
            bed.save(b, s);
        }
        let done = history.forget_text(b, "the-word");
        assert_eq!((done.cleaned, done.failed.len()), (1, 0));
        let packed: Vec<u8> = packs(b, &bed.folder())
            .iter()
            .flat_map(|p| eitri::fs::read(b, p).expect("a pack"))
            .collect();
        assert!(!packed.windows(8).any(|w| w == b"the-word"));
        history.end(b);
    })
    .unwrap();
}
