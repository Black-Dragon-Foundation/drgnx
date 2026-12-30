//! The packs of the history: what the journal gives before its segments go, that nothing is kept twice or lost, the
//! secrets, the pause, the second program and the rename.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME, with the history owner.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use skra::history::{Entry, Gone, History, Limits, Why, pack_entries, unpacked};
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
    /// Added to the clock for the time of a step: a test puts steps before or after a pause.
    skew: i64,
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

fn now() -> i64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A save that has its intent and no save point yet.
struct Saving {
    upto: EventId,
    seqs: Vec<(WriterId, u64)>,
    text: Vec<u8>,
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
            skew: 0,
        }
    }

    /// At character `at`, `del` goes and `ins` comes; `continues`: in the run of typing of the step before.
    fn step(&mut self, b: &saman::Blocking, continues: bool, at: usize, del: &str, ins: &str) {
        let step = Step {
            doc: self.doc,
            first: EventId {
                writer: ME,
                seq: self.seq,
            },
            parents: Version::default(),
            time_ms: (now() + self.skew) as u64,
            kind: StepKind::Typed { continues },
            user: true,
            made: Made::Other,
            group: None,
            line: 0,
            edits: vec![StepEdit {
                at,
                del: del.into(),
                ins: ins.into(),
                secret: (false, false),
            }],
            before: Vec::new(),
            after: Vec::new(),
        };
        self.seq += 1;
        let start = self
            .text
            .char_indices()
            .nth(at)
            .map_or(self.text.len(), |(i, _)| i);
        self.text.replace_range(start..start + del.len(), ins);
        self.journal.append_step(b, &step).expect("a step");
    }

    /// `s` is typed at the end.
    fn append(&mut self, b: &saman::Blocking, s: &str) {
        let at = self.text.chars().count();
        self.step(b, false, at, "", s);
    }

    fn saving(&mut self) -> Saving {
        let upto = EventId {
            writer: ME,
            seq: self.seq - 1,
        };
        let seqs = vec![(ME, self.seq)];
        let text = self.text.clone().into_bytes();
        self.journal
            .saving(self.doc, Some(upto), content_hash(&text), seqs.clone())
            .expect("the intent");
        Saving { upto, seqs, text }
    }

    fn saved(&mut self, b: &saman::Blocking, s: &Saving) {
        self.journal
            .mark_saved(b, self.doc, Some(s.upto), s.seqs.clone())
            .expect("the save point");
    }

    /// As after a save of the editor: the journal writes the text again, then drops what the hub has.
    fn settle(&mut self, b: &saman::Blocking, s: Saving) {
        let Saving { upto, seqs, text } = s;
        let settled = Settled {
            doc: self.doc,
            path: Some(self.path.clone()),
            upto: Some(upto),
            seqs,
            saved: true,
            hash: content_hash(&text),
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

    /// The file is saved.
    fn write(&mut self, b: &saman::Blocking) {
        let saving = self.saving();
        self.saved(b, &saving);
        self.settle(b, saving);
    }

    /// `s` is typed at the end, and the file is saved.
    fn save(&mut self, b: &saman::Blocking, s: &str) {
        self.append(b, s);
        self.write(b);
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

    fn gaps(&self, b: &saman::Blocking, history: &History, why: Why) -> usize {
        self.entries(b, history)
            .iter()
            .filter(|e| matches!(e, Entry::Gap { why: w, .. } if *w == why))
            .count()
    }

    /// The bytes of every pack of the file.
    fn packed(&self, b: &saman::Blocking) -> Vec<u8> {
        packs(b, &self.folder())
            .iter()
            .flat_map(|p| unpacked(&eitri::fs::read(b, p).expect("a pack")).expect("zstd"))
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
            .flat_map(|p| unpacked(&eitri::fs::read(b, p).expect("a pack")).expect("zstd"))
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
fn a_pause_leaves_a_gap_also_for_text_that_is_given_after_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        bed.skew = -10_000;
        bed.save(b, "a");
        bed.save(b, "b");
        bed.save(b, "c");
        history.pause(true);
        bed.skew = 0;
        bed.save(b, "d");
        bed.save(b, "e");
        history.pause(false);
        bed.skew = 10_000;
        for s in ["f", "g", "h"] {
            bed.save(b, s);
        }
        assert_eq!(bed.typed(b, &history), "abcfgh");
        assert_eq!(bed.gaps(b, &history, Why::Paused), 1);
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_restart_ends_a_pause_and_keeps_nothing_of_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        bed.skew = -10_000;
        bed.save(b, "a");
        history.pause(true);
        bed.skew = 0;
        bed.save(b, "d");
        history.end(b);
        let history = owner(b, &bed.sb, Limits::default());
        bed.skew = 10_000;
        for s in ["f", "g", "h"] {
            bed.save(b, s);
        }
        assert_eq!(bed.typed(b, &history), "afgh");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_save_of_a_file_that_keeps_no_history_stays_out_later_too() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let off = Arc::new(AtomicBool::new(false));
        let seen = off.clone();
        history.set_rule(Box::new(move |_| {
            seen.load(Ordering::SeqCst).then_some(Why::Off)
        }));
        let mut bed = Bed::new(b, sb);
        bed.skew = -10_000;
        bed.save(b, "a");
        off.store(true, Ordering::SeqCst);
        bed.save(b, "d");
        // the owner answers in order: it took that save before the rule changes back
        history.renamed(b, Path::new("/none"), Path::new("/none"));
        off.store(false, Ordering::SeqCst);
        bed.skew = 10_000;
        for s in ["e", "f", "g"] {
            bed.save(b, s);
        }
        assert!(!bed.typed(b, &history).contains('d'));
        history.end(b);
    })
    .unwrap();
}

#[test]
fn what_was_deleted_does_not_come_back_from_the_journal() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        bed.skew = -10_000;
        for s in ["a", "b", "c"] {
            bed.save(b, s);
        }
        assert!(history.forget_file(b, &bed.path));
        assert_eq!(bed.typed(b, &history), "");
        bed.skew = 10_000;
        for s in ["d", "e", "f"] {
            bed.save(b, s);
        }
        assert_eq!(bed.typed(b, &history), "def");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_step_whose_save_point_is_in_a_later_segment_is_kept() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        // the typing goes on while each save writes
        bed.append(b, "a");
        let first = bed.saving();
        bed.append(b, "b");
        bed.saved(b, &first);
        let second = bed.saving();
        bed.append(b, "c");
        bed.saved(b, &second);
        let third = bed.saving();
        bed.saved(b, &third);
        bed.settle(b, third);
        assert_eq!(bed.typed(b, &history), "abc");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_secret_typed_one_key_for_each_save_is_in_no_pack() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        let key = format!("AKIA{}", "A".repeat(16));
        for (i, c) in key.chars().enumerate() {
            // a save ends the run of typing, as in the editor
            bed.step(b, false, i, "", &c.to_string());
            bed.write(b);
        }
        bed.step(b, false, 0, &key, "");
        bed.write(b);
        for s in ["x", "y", "z"] {
            bed.save(b, s);
        }
        assert!(!bed.packed(b).is_empty());
        says_nothing_of_a_key(b, &bed, &history);
        history.end(b);
    })
    .unwrap();
}

/// The letters of the key of the tests are in no step: neither as the history gives it, nor as a pack holds it.
fn says_nothing_of_a_key(b: &saman::Blocking, bed: &Bed, history: &History) {
    let letters = ['A', 'K', 'I'];
    let given = bed.typed(b, history);
    assert!(!given.contains(letters), "given: {given:?}");
    let kept: String = packs(b, &bed.folder())
        .iter()
        .flat_map(|p| pack_entries(b, p).expect("a pack"))
        .filter_map(|e| match e {
            Entry::Step(s) => Some(s),
            _ => None,
        })
        .flat_map(|s| s.edits.into_iter().map(|e| e.del + &e.ins))
        .collect();
    assert!(!kept.contains(letters), "kept: {kept:?}");
}

#[test]
fn a_secret_typed_one_key_across_packs_is_in_no_pack() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let limits = Limits {
            pack: 300,
            ..Limits::default()
        };
        let history = owner(b, &sb, limits);
        let mut bed = Bed::new(b, sb);
        for (i, c) in format!("AKIA{}", "A".repeat(16)).chars().enumerate() {
            bed.step(b, false, i, "", &c.to_string());
            bed.write(b);
        }
        for s in ["x", "y", "z"] {
            bed.save(b, s);
        }
        assert!(packs(b, &bed.folder()).len() > 2, "the key is in one pack");
        says_nothing_of_a_key(b, &bed, &history);
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_secret_typed_one_key_is_not_given_before_it_is_packed() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        for (i, c) in format!("AKIA{}", "A".repeat(16)).chars().enumerate() {
            bed.step(b, false, i, "", &c.to_string());
            let saving = bed.saving();
            bed.saved(b, &saving);
        }
        history.caught_up(b).expect("the journal on the disk");
        assert!(packs(b, &bed.folder()).is_empty());
        let steps = bed.entries(b, &history);
        let steps = steps.iter().filter(|e| matches!(e, Entry::Step(_)));
        assert_eq!(steps.count(), 20);
        says_nothing_of_a_key(b, &bed, &history);
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_damaged_older_pack_stays_and_stops_no_save() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let limits = Limits {
            pack: 300,
            ..Limits::default()
        };
        let history = owner(b, &sb, limits);
        let mut bed = Bed::new(b, sb);
        for s in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            bed.save(b, s);
        }
        let all = packs(b, &bed.folder());
        assert!(all.len() > 2, "one pack only");
        eitri::fs::write(b, &all[0], "not a pack").expect("damaged");
        for s in ["i", "j", "k"] {
            bed.save(b, s);
        }
        assert_eq!(eitri::fs::read(b, &all[0]).expect("there"), b"not a pack");
        let kept: String = packs(b, &bed.folder())
            .iter()
            .filter(|p| **p != all[0])
            .flat_map(|p| pack_entries(b, p).expect("a pack"))
            .filter_map(|e| match e {
                Entry::Step(s) => Some(s.edits[0].ins.clone()),
                _ => None,
            })
            .collect();
        assert!(kept.contains('j'), "{kept:?}");
        history.end(b);
    })
    .unwrap();
}

#[test]
fn what_a_crash_left_of_a_write_is_swept_and_the_packs_stay() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        for s in ["a", "b", "c"] {
            bed.save(b, s);
        }
        history.end(b);
        // a write that did not reach its rename
        let left = bed.folder().join(".eitri-0123456789abcdef");
        eitri::fs::write(b, &left, "half a pack").expect("the rest of a write");
        let before = bed.packed(b);
        let history = owner(b, &bed.sb, Limits::default());
        history.renamed(b, Path::new("/none"), Path::new("/none"));
        assert!(!eitri::fs::exists(b, &left).expect("looked"));
        assert_eq!(bed.packed(b), before);
        history.end(b);
    })
    .unwrap();
}

#[test]
fn a_folder_with_no_pack_yet_reads_and_takes_the_next_one() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        // a crash between the name and the first pack
        eitri::fs::create_dir_all(b, bed.folder()).expect("the folder");
        for s in ["a", "b", "c"] {
            bed.save(b, s);
        }
        assert_eq!(bed.typed(b, &history), "abc");
        assert!(!packs(b, &bed.folder()).is_empty());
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
        let gone = history.read(b, &bed.path).expect("the history").1;
        assert_eq!(gone, Some(Gone::Size));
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
            .flat_map(|p| unpacked(&eitri::fs::read(b, p).expect("a pack")).expect("zstd"))
            .collect();
        assert!(!packed.windows(8).any(|w| w == b"the-word"));
        history.end(b);
    })
    .unwrap();
}

/// A journal that cannot be read and has the text is named as a whole, and only such a folder can be removed.
#[test]
fn a_damaged_journal_is_named_and_goes_as_a_whole() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let history = owner(b, &sb, Limits::default());
        let mut bed = Bed::new(b, sb);
        bed.save(b, "the-word ");
        let (root, doc) = (journals(&bed.sb), bed.doc);
        let live = Journal::folder(&root, doc);
        let Bed { sb, journal, .. } = bed;
        drop(journal);
        let aside = Journal::set_aside(b, &root, doc).expect("no one writes it");
        let found = history.find_text(b, "the-word");
        let named: Vec<&Path> = found.damaged.iter().map(|d| d.folder.as_path()).collect();
        assert_eq!(named, [aside.as_path()]);
        assert!(history.find_text(b, "another-word").damaged.is_empty());
        eitri::fs::create_dir_all(b, &live).expect("a live journal");
        for other in [live.as_path(), root.as_path(), sb.home()] {
            let refused = Journal::remove_damaged(b, &root, other);
            assert!(refused.is_err(), "{}", other.display());
            assert!(eitri::fs::present(b, other));
        }
        Journal::remove_damaged(b, &root, &aside).expect("it goes");
        assert!(!eitri::fs::present(b, &aside));
        assert!(history.find_text(b, "the-word").damaged.is_empty());
        history.end(b);
    })
    .unwrap();
}
