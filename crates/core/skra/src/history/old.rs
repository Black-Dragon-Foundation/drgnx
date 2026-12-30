//! The packs that an editor before the mask wrote hold the secrets of their time. The owner masks them one time, with the
//! mask of its other writes ([`secrets::mask`]), a folder at a time between its jobs: no start and no save waits for the
//! rest. That it is done is in the folder's lock file, which only the owner holds. A stop at any point loses nothing:
//! each pack is replaced whole, the older before the newer, and the next start does the work again.
//!
//! test-pattern: the owner over a sandbox folder with packs written as the old editor wrote them; the end of the pass is
//! awaited by its answer.

use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use super::{Entry, Joined, MOST, entries_of, packs_in, secrets, write_pack};

/// What the lock file says when the old packs are masked.
const DONE: &[u8] = b"masked\n";

/// The pass over the old packs, while it runs.
pub(super) struct OldPacks {
    /// The folders of the files that are still to be seen to.
    pub left: Vec<PathBuf>,
    /// A pack could not be read or written: the next start does the pass again.
    pub failed: bool,
    /// Who waits for its end.
    pub told: Vec<mpsc::Sender<Vec<PathBuf>>>,
}

/// Whether the pass was done, by the lock file LOCK.
pub(super) fn done(lock: &std::fs::File) -> bool {
    let mut said = [0; DONE.len()];
    lock.read_exact_at(&mut said, 0).is_ok() && said == DONE
}

pub(super) fn say_done(b: &saman::Blocking, lock: &std::fs::File) -> villa::Result<()> {
    lock.write_all_at(DONE, 0)?;
    Ok(eitri::sync::file(b, lock)?)
}

/// Masks the packs of FOLDER. A damaged pack stays as it is and is named in DAMAGED, and the packs on each side of it
/// are judged without it.
pub(super) fn mask_folder(
    b: &saman::Blocking,
    folder: &Path,
    damaged: &mut Vec<PathBuf>,
) -> villa::Result<()> {
    let mut run = Vec::new();
    for (_, pack) in packs_in(b, folder)? {
        let bytes = eitri::fs::read_capped(b, &pack, MOST)?;
        match entries_of(&bytes) {
            Ok((entries, true)) => run.push((pack, entries)),
            Ok((_, false)) | Err(_) => {
                tracing::warn!(
                    "the history pack {} is damaged: it stays as it is, and may hold a secret",
                    pack.display()
                );
                damaged.push(pack);
                mask_run(b, std::mem::take(&mut run))?;
            }
        }
    }
    mask_run(b, run)
}

/// Masks the packs RUN, which follow each other, as one: a secret that goes over two of them is found. Only a pack that
/// changes is written.
fn mask_run(b: &saman::Blocking, run: Vec<(PathBuf, Vec<Entry>)>) -> villa::Result<()> {
    let mut joined = Joined::default();
    let (mut all, mut packs) = (Vec::new(), Vec::with_capacity(run.len()));
    for (pack, entries) in run {
        let had = all.len();
        joined.add(&mut all, entries);
        packs.push((pack, had..all.len()));
    }
    let was = all.clone();
    if secrets::mask(&mut all, None).is_none() {
        return Ok(());
    }
    // the older first: what goes on from a masked character is masked, also when the pass stops here and runs again
    for (pack, of) in packs {
        if all[of.clone()] != was[of.clone()] {
            write_pack(b, &pack, &all[of])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{History, Limits, MASK, pack_entries};
    use super::*;
    use crate::event::{DocId, EventId, Version, WriterId};
    use crate::step::{Made, Step, StepEdit, StepKind};

    /// The step SEQ, which puts INS at AT.
    fn step(seq: u64, at: usize, ins: &str) -> Entry {
        let writer = WriterId([7; 16]);
        Entry::Step(Step {
            doc: DocId(1),
            first: EventId { writer, seq },
            parents: Version(Vec::new()),
            time_ms: crate::journal::now_ms(),
            kind: StepKind::Typed { continues: false },
            user: true,
            made: Made::Typed,
            group: None,
            line: 0,
            edits: vec![StepEdit {
                at,
                del: String::new(),
                ins: ins.to_owned(),
                ..StepEdit::default()
            }],
            before: Vec::new(),
            after: Vec::new(),
        })
    }

    /// The packs of a file whose user typed "hello ", a key one letter at a time, and " bye": as an editor without the
    /// mask wrote them, the key over the second and third pack.
    fn old_packs() -> Vec<Vec<Entry>> {
        let key = format!("AKIA{}", "Q".repeat(16));
        let mut steps = vec![step(0, 0, "hello ")];
        for (i, c) in key.chars().enumerate() {
            steps.push(step(1 + i as u64, 6 + i, &c.to_string()));
        }
        steps.push(step(100, 26, " bye"));
        let mut packs = Vec::new();
        for pack in steps.chunks(8) {
            packs.push(pack.to_vec());
        }
        packs
    }

    fn history_dir(sb: &raun::Sandbox) -> PathBuf {
        sb.home().join("text-history")
    }

    fn pack_path(sb: &raun::Sandbox, n: usize) -> PathBuf {
        history_dir(sb).join(format!("files/0000000000000001/{:06}.pack", n + 1))
    }

    fn put(b: &saman::Blocking, sb: &raun::Sandbox, packs: &[Vec<Entry>]) {
        let folder = history_dir(sb).join("files/0000000000000001");
        eitri::fs::create_dir_all(b, &folder).expect("the folder");
        for (n, entries) in packs.iter().enumerate() {
            write_pack(b, &pack_path(sb, n), entries).expect("a pack");
        }
    }

    /// One start of the owner, to the end of its pass: the damaged packs.
    fn start(b: &saman::Blocking, sb: &raun::Sandbox) -> Vec<PathBuf> {
        let journals = sb.home().join("journals");
        let history =
            History::start(b, history_dir(sb), journals, Limits::default()).expect("the owner");
        let damaged = history.masked_old(b);
        history.end(b);
        damaged
    }

    /// What each pack puts in, one string for each.
    fn held(b: &saman::Blocking, sb: &raun::Sandbox, packs: usize) -> Vec<String> {
        let text = |n| {
            let entries = pack_entries(b, &pack_path(sb, n)).expect("a pack");
            let ins = entries.into_iter().filter_map(|e| match e {
                Entry::Step(s) => Some(s.edits.into_iter().map(|e| e.ins).collect::<String>()),
                _ => None,
            });
            ins.collect::<String>()
        };
        (0..packs).map(text).collect()
    }

    fn masked_texts() -> Vec<String> {
        let m = |n: usize| MASK.to_string().repeat(n);
        vec![format!("hello {}", m(7)), m(8), format!("{} bye", m(5))]
    }

    #[test]
    fn an_old_pack_holds_no_key_after_one_start_and_a_second_start_does_no_work() {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            put(b, &sb, &old_packs());
            assert_eq!(start(b, &sb), Vec::<PathBuf>::new());
            assert_eq!(held(b, &sb, 3), masked_texts());
            // a pack of the old form that comes now stays: the pass is done
            put(b, &sb, &old_packs());
            start(b, &sb);
            assert!(held(b, &sb, 3)[1].contains('Q'), "{:?}", held(b, &sb, 3));
        })
        .unwrap();
    }

    #[test]
    fn a_stop_after_any_pack_ends_well() {
        saman::entry(|b| {
            let old = old_packs();
            let done = raun::Sandbox::new();
            put(b, &done, &old);
            start(b, &done);
            let masked: Vec<Vec<Entry>> = (0..old.len())
                .map(|n| pack_entries(b, &pack_path(&done, n)).expect("a pack"))
                .collect();
            // the pass writes the older packs first: it stops after the first `written`
            for written in 1..=old.len() {
                let sb = raun::Sandbox::new();
                let now: Vec<Vec<Entry>> = masked[..written]
                    .iter()
                    .chain(&old[written..])
                    .cloned()
                    .collect();
                put(b, &sb, &now);
                start(b, &sb);
                assert_eq!(held(b, &sb, 3), masked_texts(), "{written}");
            }
        })
        .unwrap();
    }

    #[test]
    fn a_damaged_pack_stays_is_named_and_stops_no_other() {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            put(b, &sb, &old_packs());
            eitri::fs::write(b, &pack_path(&sb, 0), "not a pack").expect("damaged");
            assert_eq!(start(b, &sb), vec![pack_path(&sb, 0)]);
            let first = eitri::fs::read(b, pack_path(&sb, 0)).expect("there");
            assert_eq!(first, b"not a pack");
            // the start of the key is in the damaged pack: a key of its own in the others is masked
            let key = format!("AKIA{}", "Q".repeat(16));
            let sb = raun::Sandbox::new();
            put(b, &sb, &[old_packs()[0].clone(), vec![step(200, 0, &key)]]);
            eitri::fs::write(b, &pack_path(&sb, 0), "not a pack").expect("damaged");
            start(b, &sb);
            let second = pack_entries(b, &pack_path(&sb, 1)).expect("a pack");
            let Some(Entry::Step(s)) = second.first() else {
                panic!("{second:?}");
            };
            assert!(!s.edits[0].ins.contains('Q'), "{:?}", s.edits[0].ins);
        })
        .unwrap();
    }
}
