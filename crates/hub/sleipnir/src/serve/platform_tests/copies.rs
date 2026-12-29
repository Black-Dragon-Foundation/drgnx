//! `serve`'s side of an artifact copy (runners repair, batch 11). test-pattern: [D] `serve` driven by hand over the fake
//! platform; the export tests hold the link's writer, so the queue's content is the test's own; no clock.

use super::*;
use crate::artifact::export::{self, Staged};
use crate::artifact::store::{Store, content_digest};
use forseti::ArtifactKey;
use forseti::artifact::Variant;
use std::time::Duration;

const MIB: usize = 1 << 20;

/// [D] (proof run ipf5: the desktop's copy queued 1003 and 1024 `export-chunk` frames, 1 GiB, and the link ended three
/// times) While the link's writer is held, an export queues no more chunks than its credit, however often its tick
/// runs; each chunk the writer takes lets the loop read the next one (the writer's word is the event); every byte of the
/// file goes out once, in order.
#[test]
fn an_export_queues_no_more_than_its_credit_and_goes_on_when_the_writer_takes_a_chunk() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (open, gate) = mpsc::channel::<()>();
        let (entered_tx, entered) = mpsc::channel();
        let written = Shared::<Vec<u8>>::default();
        let held = Held {
            gate,
            entered: entered_tx,
            out: written.clone(),
        };
        let (outbox, writer) = outbox::start(held, 64).unwrap();
        let backlog = outbox.backlog();
        let (low_tx, low) = mpsc::channel();
        backlog.on_low(move || {
            annall::done(low_tx.send(()), "the test is gone");
        });
        let (mut s, _calls) = start_on(
            b,
            d.path(),
            MachineRole::Dedicated,
            Shared::default(),
            Up::default(),
            |_| {},
            outbox,
        )
        .unwrap();
        s.backlog = Some(backlog.clone());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        // the writer takes the first frame and waits on the link
        saman::recv(b, &entered).unwrap();
        let file = d.path().join("stage.tar");
        let chunks = 20;
        let body: Vec<u8> = (0..chunks * MIB).map(|i| (i / MIB) as u8 + 1).collect();
        eitri::replace_file(b, &file, body.as_slice()).unwrap();
        s.disk.copies.export_for_test(Staged {
            path: file,
            id: "x".into(),
            total: body.len() as u64,
        });
        // the tick runs again and again while the link takes nothing: the credit is four chunks of 1 MiB
        for n in 0..10 {
            assert!(s.copies_tick() == Next::Go);
            let queued = backlog.queued_of(outbox::EXPORT_CHUNK);
            assert!(
                queued <= 4,
                "tick {n}: {queued} export chunks queued, credit 4"
            );
        }
        // the link is let go: each chunk taken is told, and the next tick reads the next chunk
        drop(open);
        let mut ticks = 0;
        while s.disk.copies.has_export() {
            saman::recv_timeout(b, &low, Duration::from_secs(20))
                .expect("the writer told the loop that it took a chunk");
            assert!(s.copies_tick() == Next::Go);
            let queued = backlog.queued_of(outbox::EXPORT_CHUNK);
            assert!(queued <= 4, "{queued} export chunks queued, credit 4");
            ticks += 1;
            assert!(ticks < 200, "the export does not end");
        }
        drop(s);
        saman::join(b, writer).unwrap();
        let bytes = std::mem::take(&mut *saman::lock(&written));
        let mut r = FrameReader::new(&bytes[..]);
        let mut at = 0u64;
        let mut all = vec![];
        while let Some(f) = r.read().unwrap() {
            if let Frame::ExportChunk {
                offset,
                bytes,
                error,
                ..
            } = f
            {
                assert_eq!(error, None);
                assert_eq!(offset, at, "a chunk follows the one before it");
                at += bytes.len() as u64;
                all.extend_from_slice(&bytes);
            }
        }
        assert!(
            all == body,
            "{} of {} bytes, once, in order",
            all.len(),
            body.len()
        );
    })
    .unwrap();
}

/// A committed `command` artifact of key K in the runner folder ROOT, with one file; its digest.
fn committed(b: &saman::Blocking, root: &Path, k: &ArtifactKey) -> String {
    let store = Store::at(root);
    let mut reg = Register::open(b, root).unwrap();
    let part = store
        .begin(b, "p", Variant::Gate, "command", k)
        .unwrap()
        .part()
        .unwrap();
    eitri::replace_file(b, &part.path().join("f"), b"bytes".as_slice()).unwrap();
    let there = part.commit(b, &mut reg, 10).unwrap();
    content_digest(b, &there).unwrap()
}

/// [D] (proof run ipf5: a 6 GB image was saved, sent and loaded onto a machine the hub chose for a job) A target that
/// holds the artifact whole, with the digest the hub names, answers `imported` at once: no `import-part`, so the hub
/// asks the source for nothing and no byte moves; with another digest it asks for the copy as before.
#[test]
fn a_target_that_holds_the_artifact_answers_imported_and_takes_no_bytes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let k = ArtifactKey("c".repeat(64));
        let digest = committed(b, &d.path().join("root"), &k);
        let begin = |copy: &str, digest: &str| Frame::ImportBegin {
            copy: copy.into(),
            project: "p".into(),
            key: k.0.clone(),
            variant: Variant::Gate,
            kind: "command".into(),
            total: 4096,
            digest: digest.into(),
        };
        s.handle(b, begin("cp1", &digest));
        let sent = out.take();
        assert!(
            matches!(&sent[..], [Frame::Imported { copy, digest: Some(d), error: None }]
                if copy == "cp1" && *d == digest),
            "an artifact held is answered with its digest: {}",
            sent.iter()
                .filter_map(Frame::loggable)
                .collect::<Vec<_>>()
                .join("; ")
        );
        s.handle(b, begin("cp2", "sha256:other"));
        let sent = out.take();
        assert!(
            matches!(&sent[..], [Frame::ImportPart { copy, have: 0 }] if copy == "cp2"),
            "another digest is copied: {}",
            sent.iter()
                .filter_map(Frame::loggable)
                .collect::<Vec<_>>()
                .join("; ")
        );
    })
    .unwrap();
}

/// The `import-begin` of copy COPY for key K of the `command` kind, TOTAL 4096 bytes, from the source of digest `sha256:s`.
fn import_begin(copy: &str, k: &ArtifactKey) -> Frame {
    Frame::ImportBegin {
        copy: copy.into(),
        project: "p".into(),
        key: k.0.clone(),
        variant: Variant::Gate,
        kind: "command".into(),
        total: 4096,
        digest: "sha256:s".into(),
    }
}

fn evict_of(id: &str) -> forseti::disk::plan::Evict {
    forseti::disk::plan::Evict {
        id: id.into(),
        step: 3,
        why: forseti::disk::plan::Why::Step(3),
        score: None,
        rule: "disk.clean-below".into(),
    }
}

/// [D] (runner disk owners design, test 9; B4) A copy that the hub cancels leaves its import as an item at rest: its
/// bytes wait for a resume, the guard may remove it, and nothing is left of the folder.
#[test]
fn a_cancelled_import_waits_and_the_guard_removes_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let root = d.path().join("root");
        let k = ArtifactKey("a".repeat(64));
        let id = crate::artifact::import::import_id(Variant::Gate, "p", &k);
        s.handle(b, import_begin("cp1", &k));
        out.take();
        let reg = Register::open(b, &root).unwrap();
        assert!(
            matches!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Held { .. })
            ),
            "the import is an item held by its copy: {:?}",
            reg.state(&id)
        );
        s.handle(b, Frame::CopyCancel { copy: "cp1".into() });
        out.take();
        let mut reg2 = Register::open(b, &root).unwrap();
        assert!(
            matches!(
                reg2.state(&id),
                Some(forseti::disk::state::ItemState::Kept { .. })
            ),
            "a cancelled import waits at rest: {:?}",
            reg2.state(&id)
        );
        crate::sync::guard::remove_one(b, &mut reg2, &id, &evict_of(&id), &|_| Ok(())).unwrap();
        assert!(reg2.get(&id).is_none());
        assert!(!eitri::fs::present(
            b,
            root.join("imports")
                .join(Store::name("p", Variant::Gate, "command", &k))
        ));
        drop(reg);
    })
    .unwrap();
}

/// [D] (test 10; B4) A serve that stopped in the middle of a copy leaves its import with a dead claim: the next serve
/// releases it, and the copy taken up again starts at the bytes that are there.
#[test]
fn an_import_after_a_crash_resumes_from_its_bytes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let k = ArtifactKey("b".repeat(64));
        let id = crate::artifact::import::import_id(Variant::Gate, "p", &k);
        {
            let (mut s, out, _, _) = serve(b, d.path());
            hello(b, &mut s);
            s.handle(b, import_begin("cp1", &k));
            s.handle(
                b,
                Frame::ImportChunk {
                    copy: "cp1".into(),
                    offset: 0,
                    total: 4096,
                    bytes: vec![1; 100],
                },
            );
            out.take();
        }
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let reg = Register::open(b, &root).unwrap();
        assert!(
            matches!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Kept { .. })
            ),
            "the next serve found no live claim and released the import: {:?}",
            reg.state(&id)
        );
        s.handle(b, import_begin("cp2", &k));
        let sent = out.take();
        assert!(
            matches!(&sent[..], [Frame::ImportPart { copy, have: 100 }] if copy == "cp2"),
            "{}",
            sent.iter()
                .filter_map(Frame::loggable)
                .collect::<Vec<_>>()
                .join("; ")
        );
    })
    .unwrap();
}

/// [D] (test 11; N copies) A second copy of one key while a copy of another process holds the import's claim is told
/// `busy` (a typed end, never a failure of the source); a stale entry of this serve's own map for the key is taken
/// over by the new copy of the hub that forgot it.
#[test]
fn a_second_import_of_one_key_is_busy_while_the_first_lives() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let k = ArtifactKey("c".repeat(64));
        // this serve's own stale copy: the hub restarted and asks again under a new id
        s.handle(b, import_begin("cp1", &k));
        out.take();
        s.handle(b, import_begin("cp2", &k));
        let sent = out.take();
        assert!(
            matches!(&sent[..], [Frame::ImportPart { copy, have: 0 }] if copy == "cp2"),
            "this serve's own stale copy is taken over: {}",
            sent.iter()
                .filter_map(Frame::loggable)
                .collect::<Vec<_>>()
                .join("; ")
        );
        // another process holds the claim of another key's import
        let other = ArtifactKey("d".repeat(64));
        // its maker lock, taken alone (the one decision of who makes), as another serve's copy holds it
        let _theirs = crate::sync::guard::take_lock(
            b,
            &d.path().join("root"),
            &crate::artifact::import::import_id(Variant::Gate, "p", &other),
            true,
        )
        .unwrap();
        s.handle(b, import_begin("cp3", &other));
        let sent = out.take();
        assert!(
            matches!(&sent[..], [Frame::CopyBusy { copy, item }]
                if copy == "cp3" && item.starts_with("import:")),
            "another process's copy is busy, said as a typed end: {}",
            sent.iter()
                .filter_map(Frame::loggable)
                .collect::<Vec<_>>()
                .join("; ")
        );
    })
    .unwrap();
}

/// [D] (the same run: the same image key was copied at 05:03 and at 13:43, each time saved again) The end of an export
/// releases its artifact and keeps the staging file with its register item, for the next copy of the key (the disk guard
/// may remove it alone).
#[test]
fn an_ended_export_keeps_its_staging_file_for_the_next_copy() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _, _, _) = serve(b, d.path());
        let root = d.path().join("root");
        let k = ArtifactKey("e".repeat(64));
        let save = |at: &Path| {
            eitri::replace_file(b, at, vec![7u8; 1000].as_slice())
                .map_err(|e| villa::Error::io(format!("{e}")))
        };
        let staged = {
            let mut reg = Register::open(b, &root).unwrap();
            export::stage_image(b, &mut reg, "p", Variant::Gate, &k, &save, 9).unwrap()
        };
        s.disk.copies.export_for_test(staged.clone());
        let x = s.disk.copies.take_for_test("copy").unwrap();
        s.export_end(x);
        let reg = Register::open(b, &root).unwrap();
        assert!(
            reg.get(&staged.id).is_some(),
            "the staging item went with its copy"
        );
        assert!(
            eitri::fs::present(b, &staged.path),
            "the staging file went with its copy"
        );
    })
    .unwrap();
}
