//! `file.save` (a `bod` command) takes `Document::save_job` on the UI thread, writes the file on the pool, lands the
//! receipt with `Document::saved` back on the UI thread, and shows a refusal as a notice.
//! test-pattern: documents from files in the sandbox's HOME; edit, save, settle, then read the file and the notices.

use crate::common;

use common::engine;
use mynd::Documents;
use skjal::Document;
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
