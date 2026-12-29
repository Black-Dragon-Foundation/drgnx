//! `file.save` (a `bod` command) takes `Document::save_job` on the UI thread, writes the file on the pool, lands the
//! receipt with `Document::saved` back on the UI thread, and shows a refusal as a notice.
//! test-pattern: documents from files in the sandbox's HOME; edit, save, settle, then read the file and the notices.

use crate::common;

use common::engine;
use mynd::Documents;
use std::os::unix::fs::PermissionsExt;

use skjal::{Conflict, DocState, Document};
use skra::{DocId, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);

#[test]
fn file_save_writes_through_document_save_and_a_refusal_is_a_notice() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let registry = bod::Registry::linked().expect("the registry");
        let cmd = registry
            .get("file.save")
            .expect("file.save is not in the registry");
        assert!(!cmd.doc.is_empty(), "file.save has no doc");
        let notices = tidindi::Notices::new();
        let mut docs = Documents::new();
        let open = |docs: &mut Documents, name: &str, ro: bool| {
            let p = sb.home().join(name);
            eitri::replace_file(b, &p, b"hello\n").expect("write the file");
            let d = Document::open_file(b, &p, ro).expect("open the file");
            (docs.open_text(d), p)
        };
        let (rw, rw_path) = open(&mut docs, "rw.txt", false);
        let v = docs.open_view(&mut e, rw).expect("the view");
        docs.edit(
            b,
            &mut e,
            v,
            ME,
            Edit {
                at: 0,
                del: 0,
                ins: "saved ".into(),
            },
        )
        .expect("the edit");
        mynd::save::run(&registry, &mut docs, &mut e, v, &notices).expect("the save");
        assert_eq!(
            docs.saves_pending(),
            1,
            "the save did not go to the pool as a job"
        );
        docs.settle_saves(&notices);
        assert_eq!(docs.saves_pending(), 0, "the save's receipt did not land");
        assert_eq!(
            eitri::read_string(b, &rw_path, 1 << 20).expect("read the file"),
            "saved hello\n",
            "file.save did not write the document's text"
        );
        assert!(notices.is_empty(), "a good save posted a notice");
        let (ro, ro_path) = open(&mut docs, "ro.txt", true);
        let vro = docs.open_view(&mut e, ro).expect("the view");
        mynd::save::run(&registry, &mut docs, &mut e, vro, &notices)
            .expect("a refusal is a notice, not an error");
        docs.settle_saves(&notices);
        assert_eq!(notices.len(), 1, "a read-only save posted no notice");
        assert_eq!(
            eitri::read_string(b, &ro_path, 1 << 20).expect("read the file"),
            "hello\n"
        );
        let untitled = docs.open_text(Document::untitled(DocId(77)));
        let vu = docs.open_view(&mut e, untitled).expect("the view");
        mynd::save::run(&registry, &mut docs, &mut e, vu, &notices)
            .expect("no file is a notice, not an error");
        docs.settle_saves(&notices);
        assert_eq!(notices.len(), 2, "a save with no file posted no notice");
    })
    .unwrap();
}

/// A save that finds a side file of an earlier write with a text of its own tells the user where that text is.
#[test]
fn a_save_that_sets_a_text_aside_says_where_it_is() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let registry = bod::Registry::linked().expect("the registry");
        let notices = tidindi::Notices::new();
        let mut docs = Documents::new();
        let p = sb.home().join("a.txt");
        eitri::replace_file(b, &p, b"hello\n").expect("write the file");
        let d = Document::open_file(b, &p, false).expect("open the file");
        let id = docs.open_text(d);
        let v = docs.open_view(&mut e, id).expect("the view");
        eitri::replace_file(b, &sb.home().join(".a.txt.drgnx-save"), b"unseen\n")
            .expect("write the side file");
        mynd::save::run(&registry, &mut docs, &mut e, v, &notices).expect("the save");
        docs.settle_saves(&notices);
        let said = notices.window(0, 2).entries;
        assert_eq!(said.len(), 1, "the text set aside is not told");
        // the path is the last line, and a button copies it
        let (said, folder) = (&said[0].notice, sb.home().display());
        let path = said.text.rsplit_once('\n').expect("a last line").1;
        assert!(path.starts_with(&format!("{folder}/")), "{said:?}");
        let kept = eitri::read_string(b, std::path::Path::new(path), 1 << 20);
        assert_eq!(kept.expect("the text set aside"), "unseen\n");
        assert_eq!(said.actions[0].id, "notices.copy-path");
    })
    .unwrap();
}

#[test]
fn a_save_runs_saving_then_clean() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let registry = bod::Registry::linked().expect("the registry");
        let notices = tidindi::Notices::new();
        let mut docs = Documents::new();
        let p = sb.home().join("s.txt");
        eitri::replace_file(b, &p, b"hello\n").expect("write the file");
        let d = Document::open_file(b, &p, false)
            .expect("open the file")
            .with_journal_root(sb.home().join("journal"));
        let doc = docs.open_text(d);
        let v = docs.open_view(&mut e, doc).expect("the view");
        let store = docs.store();
        docs.edit(
            b,
            &mut e,
            v,
            ME,
            Edit {
                at: 0,
                del: 0,
                ins: "a".into(),
            },
        )
        .expect("the edit");
        let DocState::Dirty { since } = store.doc_state(doc).expect("the state") else {
            panic!("an edit makes the document dirty");
        };
        // the pool's one worker is held, so the save cannot end before the test has seen it run
        let (started, on) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let _hold = e.pool().spawn("test:hold", async move {
            saman::delivered(started.send(()), "the test");
            saman::delivered(saman::recv_held(&gate), "the test lets the worker go");
        });
        saman::recv(b, &on).expect("the hold never started");
        mynd::save::run(&registry, &mut docs, &mut e, v, &notices).expect("the save");
        assert!(
            matches!(
                store.doc_state(doc).expect("the state"),
                DocState::Saving { .. }
            ),
            "the save is running"
        );
        saman::delivered(release.send(()), "the worker is waiting");
        docs.settle_saves(&notices);
        assert_eq!(
            store.doc_state(doc).expect("the state"),
            DocState::Clean { v: Some(since) },
            "a saved document is clean at the event the save reached"
        );
        assert!(notices.is_empty());
    })
    .unwrap();
}

#[test]
fn a_failed_save_is_conflicted_and_the_state_says_why() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let registry = bod::Registry::linked().expect("the registry");
        let notices = tidindi::Notices::new();
        let mut docs = Documents::new();
        // the file's folder takes no new file: the save's atomic write fails
        let dir = sb.home().join("ro");
        eitri::fs::create_dir_all(b, &dir).expect("the folder");
        let p = dir.join("f.txt");
        eitri::replace_file(b, &p, b"hello\n").expect("write the file");
        let d = Document::open_file(b, &p, false)
            .expect("open the file")
            .with_journal_root(sb.home().join("journal"));
        let doc = docs.open_text(d);
        let v = docs.open_view(&mut e, doc).expect("the view");
        docs.edit(
            b,
            &mut e,
            v,
            ME,
            Edit {
                at: 0,
                del: 0,
                ins: "a".into(),
            },
        )
        .expect("the edit");
        eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o500))
            .expect("the folder is read-only");
        mynd::save::run(&registry, &mut docs, &mut e, v, &notices).expect("the save");
        docs.settle_saves(&notices);
        eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o700))
            .expect("the folder opens again");
        assert!(notices.is_empty(), "the state says it, and no notice");
        let state = docs.store().doc_state(doc).expect("the state");
        assert!(
            matches!(
                &state,
                DocState::Conflicted {
                    why: Conflict::SaveFailed { why, .. },
                    since: Some(_)
                } if !why.is_empty()
            ),
            "a failed save is conflicted with its kind and its words: {state:?}"
        );
    })
    .unwrap();
}
