//! The `buffers` and `views` interfaces of the API, called from Luau against the real editor: an extension's edit is an
//! event by the writer the hub's registry gave it, reads are bounded, and a view answers for the user's cursors and rows.
//! The editor's documents are behind `skjal::surface::Surface`; the test implements it over a `skjal::Docs`.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; the editor and the Luau host are the real ones.

use crate::common;

use std::collections::BTreeMap;
use std::io::Write;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use sattr::luau::LuauHost;
use skjal::surface::Surface;
use skjal::{Docs, Document, Sel, TextProjection, View};
use skra::{DocId, Journal, JournalPos, Op, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([5; 16]);

#[derive(Default)]
struct State {
    docs: Docs,
    doc_ids: BTreeMap<u64, DocId>,
    views: BTreeMap<u64, View>,
    next: u64,
}

/// The test's document owner: the editor's `Surface` and the test's own handle on the same documents. The second part is
/// the writer's turn: one edit at a time, the state locked for each short step only.
#[derive(Clone, Default)]
struct Owner(Arc<Mutex<State>>, Arc<saman::Serial>);

impl Owner {
    fn add_doc(&self, d: Document) -> u64 {
        let mut s = saman::lock(&self.0);
        s.next += 1;
        let n = s.next;
        s.doc_ids.insert(n, d.id);
        s.docs.insert(d);
        n
    }

    fn add_view(&self, v: View) -> u64 {
        let mut s = saman::lock(&self.0);
        s.next += 1;
        let n = s.next;
        s.views.insert(n, v);
        n
    }

    /// The journal's sync handle is taken under the lock; the wait for the disk is made with no lock held.
    fn sync(&self, b: &saman::Blocking, id: DocId) {
        let handle = {
            saman::lock(&self.0)
                .docs
                .get(id)
                .expect("open")
                .journal_sync()
        };
        if let Some(h) = handle {
            h.sync(b).expect("sync");
        }
    }
}

/// The owner's door to one document for `skjal::edit_in`.
struct Door<'a>(&'a Owner, DocId);

impl skjal::Slot for Door<'_> {
    fn with<R>(&self, f: impl FnOnce(&mut Document) -> villa::Result<R>) -> villa::Result<R> {
        let mut s = saman::lock(&(self.0).0);
        f(s.docs.get_mut(self.1)?)
    }
}

fn doc_id(s: &State, doc: u64) -> villa::Result<DocId> {
    s.doc_ids
        .get(&doc)
        .copied()
        .ok_or_else(|| villa::Error::not_found("This document is not open."))
}

fn view_of(s: &State, view: u64) -> villa::Result<&View> {
    s.views
        .get(&view)
        .ok_or_else(|| villa::Error::not_found("This view is not open."))
}

impl Surface for Owner {
    fn text(&self, doc: u64, start: usize, end: usize) -> villa::Result<String> {
        let s = saman::lock(&self.0);
        Ok(s.docs.get(doc_id(&s, doc)?)?.buffer().slice(start..end))
    }

    fn language(&self, doc: u64) -> villa::Result<String> {
        let s = saman::lock(&self.0);
        Ok(s.docs.get(doc_id(&s, doc)?)?.language.0.clone())
    }

    fn writers(&self, doc: u64) -> villa::Result<Vec<WriterId>> {
        let s = saman::lock(&self.0);
        Ok(s.docs.get(doc_id(&s, doc)?)?.writers())
    }

    fn edit(
        &mut self,
        b: &saman::Blocking,
        doc: u64,
        by: WriterId,
        at: usize,
        del: usize,
        ins: String,
    ) -> villa::Result<()> {
        // the document is locked for each short step, never across the journal's disk waits
        let _turn = self.1.enter(b);
        let id = doc_id(&saman::lock(&self.0), doc)?;
        skjal::edit_in(b, &Door(&*self, id), by, Edit { at, del, ins })
    }

    fn cursors(&self, view: u64) -> villa::Result<Vec<(usize, usize)>> {
        let s = saman::lock(&self.0);
        let v = view_of(&s, view)?;
        let sels = v.cursors.get(ME, s.docs.get(v.doc)?.buffer())?;
        Ok(sels.iter().map(|x| (x.anchor, x.head)).collect())
    }

    fn projection(&self, view: u64, rows: Range<usize>) -> villa::Result<String> {
        let s = saman::lock(&self.0);
        let v = view_of(&s, view)?;
        Ok(s.docs.get(v.doc)?.text(rows))
    }
}

fn file(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, text: &str) -> PathBuf {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(b, &p, 0o600).expect("a file in the sandbox");
    f.write_all(text.as_bytes()).expect("write");
    p
}

/// The editor with the test's owner behind it.
fn editor_over(owner: &Owner) -> Arc<Mutex<sattr::editor::Editor>> {
    let (api, _ex) = common::editor();
    saman::lock(&api).set_surface(Box::new(owner.clone()));
    api
}

#[test]
fn luau_edit_lands_as_an_event_by_the_extension_writer() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "hello");
        let owner = Owner::default();
        let api = editor_over(&owner);
        let writer = WriterId([7; 16]);
        saman::lock(&api).assign_extension_writer("shout", writer);
        let d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        let id = d.id;
        let doc = owner.add_doc(d);
        let host = LuauHost::new(&api, "shout", common::LIMITS).expect("starts");
        host.exec(
            common::user(),
            "edit",
            &format!(
                "local ok, e = drgnx.buffers.edit({doc}, 5, 0, ' world')
             assert(ok == true, e and e.message)
             local t = drgnx.buffers.text({doc}, 0, 100)
             assert(t == 'hello world', t)
             assert(drgnx.buffers.text({doc}, 6, 8) == 'wo')
             assert(drgnx.buffers.language({doc}) == 'text')
             local ws = drgnx.buffers.writers({doc})
             assert(#ws == 1 and ws[1] == 'ext/shout', 'writers')"
            ),
        )
        .unwrap_or_else(|e| panic!("the script: {e:?}"));
        owner.sync(b, id);
        let (events, _) = Journal::read_from(b, &root, id, JournalPos::default()).expect("reads");
        assert_eq!(events.len(), 1, "one edit, one event");
        assert_eq!(events[0].id.writer, writer, "by the extension's writer");
        assert!(matches!(&events[0].op, Op::Insert { pos: 5, text, .. } if text == " world"));
    })
    .unwrap();
}

// two extension threads edit one document as one writer at once (each through its own handle on the owner): no two events
// of the writer have one number, and every edit is in the text and in the journal once
#[test]
fn two_surface_edits_of_one_writer_at_once_never_draw_one_event_number() {
    saman::entry(|b| {
        const N: usize = 200;
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journals");
        let path = file(b, &sb, "a.txt", "");
        let owner = Owner::default();
        let d = Document::open_file(b, &path, false)
            .expect("open")
            .with_journal_root(root.clone());
        let id = d.id;
        let doc = owner.add_doc(d);
        let threads: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|ch| {
                let mut surface = owner.clone();
                saman::spawn_thread("surface-edit", move |b| {
                    for _ in 0..N {
                        surface
                            .edit(b, doc, ME, 0, 0, ch.to_string())
                            .expect("an edit");
                    }
                })
                .expect("a thread")
            })
            .collect();
        for t in threads {
            saman::join(b, t).expect("an editor ends");
        }
        owner.sync(b, id);
        let (events, _) = Journal::read_from(b, &root, id, JournalPos::default()).expect("reads");
        let numbers: std::collections::BTreeSet<u64> = events.iter().map(|e| e.id.seq).collect();
        assert_eq!(events.len(), 2 * N, "every edit is one event");
        assert_eq!(
            numbers.len(),
            2 * N,
            "two events of one writer have one number"
        );
        let text = Surface::text(&owner, doc, 0, usize::MAX).expect("the text");
        assert_eq!(
            (text.matches('a').count(), text.matches('b').count()),
            (N, N),
            "an edit was lost"
        );
    })
    .unwrap();
}

#[test]
fn an_extension_with_no_writer_from_the_registry_cannot_edit() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = file(b, &sb, "a.txt", "hello");
        let owner = Owner::default();
        let api = editor_over(&owner);
        let doc = owner.add_doc(Document::open_file(b, &path, false).expect("open"));
        assert_eq!(saman::lock(&api).extension_writer("shout"), None);
        let host = LuauHost::new(&api, "shout", common::LIMITS).expect("starts");
        host.exec(
            common::user(),
            "no writer",
            &format!(
                "local ok, e = drgnx.buffers.edit({doc}, 0, 0, 'x')
             assert(ok == nil and e.kind == 'unavailable', 'no writer yet')
             assert(drgnx.buffers.text({doc}, 0, 9) == 'hello', 'nothing changed')"
            ),
        )
        .unwrap_or_else(|e| panic!("the script: {e:?}"));
        saman::lock(&api).assign_extension_writer("shout", WriterId([9; 16]));
        assert_eq!(
            saman::lock(&api).extension_writer("shout"),
            Some(WriterId([9; 16]))
        );
        host.exec(
            common::user(),
            "with a writer",
            &format!("assert(drgnx.buffers.edit({doc}, 0, 0, 'x') == true)"),
        )
        .unwrap_or_else(|e| panic!("the script: {e:?}"));
    })
    .unwrap();
}

#[test]
fn an_editor_with_no_documents_answers_unavailable() {
    let (api, _ex) = common::editor();
    let host = LuauHost::new(&api, "shout", common::LIMITS).expect("starts");
    host.exec(
        common::user(),
        "none",
        "local t, e = drgnx.buffers.text(1, 0, 1)
         assert(t == nil and e.kind == 'unavailable', 'no surface')",
    )
    .unwrap_or_else(|e| panic!("the script: {e:?}"));
}

#[test]
fn a_read_only_document_and_a_bad_range_are_refused_not_raised() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = file(b, &sb, "a.txt", "hello");
        let other = file(b, &sb, "b.txt", "abc");
        let owner = Owner::default();
        let api = editor_over(&owner);
        saman::lock(&api).assign_extension_writer("shout", WriterId([7; 16]));
        let ro = owner.add_doc(Document::open_file(b, &path, true).expect("open"));
        let rw = owner.add_doc(Document::open_file(b, &other, false).expect("open"));
        let host = LuauHost::new(&api, "shout", common::LIMITS).expect("starts");
        host.exec(
            common::user(),
            "refused",
            &format!(
                "local ok, e = drgnx.buffers.edit({ro}, 0, 0, 'x')
             assert(ok == nil and e.kind == 'refused', 'read-only')
             local ok2, e2 = drgnx.buffers.edit({rw}, 99, 0, 'x')
             assert(ok2 == nil and e2.kind == 'invalid', 'past the end')
             local t, e3 = drgnx.buffers.text({rw}, 2, 1)
             assert(t == nil and e3.kind == 'invalid', 'backwards')
             local t2, e4 = drgnx.buffers.text({rw}, 0, 2000000)
             assert(t2 == nil and e4.kind == 'invalid', 'too long')
             local l, e5 = drgnx.buffers.language(424242)
             assert(l == nil and e5.kind == 'not-found', 'no such document')"
            ),
        )
        .unwrap_or_else(|e| panic!("the script: {e:?}"));
    })
    .unwrap();
}

/// An insert is bounded like a read: over 1 Mi chars is refused as invalid, and the document is not touched.
#[test]
fn an_insert_of_more_than_the_read_limit_is_refused() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = file(b, &sb, "a.txt", "hello");
        let owner = Owner::default();
        let api = editor_over(&owner);
        saman::lock(&api).assign_extension_writer("shout", WriterId([7; 16]));
        let doc = owner.add_doc(Document::open_file(b, &path, false).expect("open"));
        let host = LuauHost::new(&api, "shout", common::LIMITS).expect("starts");
        host.exec(
            common::user(),
            "too long",
            &format!(
                "local big = string.rep('x', 1048577)
             local ok, e = drgnx.buffers.edit({doc}, 0, 0, big)
             assert(ok == nil and e.kind == 'invalid', 'over the limit')
             assert(drgnx.buffers.text({doc}, 0, 9) == 'hello', 'nothing changed')"
            ),
        )
        .unwrap_or_else(|e| panic!("the script: {e:?}"));
    })
    .unwrap();
}

#[test]
fn a_view_answers_with_the_users_cursors_and_rows() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let path = file(b, &sb, "a.txt", "one\ntwo\nthree\n");
    let owner = Owner::default();
    let api = editor_over(&owner);
    let d = Document::open_file(b, &path, false).expect("open");
    let id = d.id;
    owner.add_doc(d);
    let view = {
        let mut v = View::new(id);
        let s = saman::lock(&owner.0);
        let buf = s.docs.get(id).expect("open").buffer();
        v.cursors.set(
            ME,
            buf,
            &[Sel { anchor: 4, head: 7 }, Sel { anchor: 0, head: 0 }],
        );
        v.cursors
            .set(WriterId([6; 16]), buf, &[Sel { anchor: 9, head: 9 }]);
        drop(s);
        owner.add_view(v)
    };
    let host = LuauHost::new(&api, "shout", common::LIMITS).expect("starts");
    host.exec(
        common::user(),
        "views",
        &format!(
            "local c = drgnx.views.cursors({view})
             assert(#c == 2, 'two selections: ' .. #c)
             assert(c[1].anchor == 4 and c[1].head == 7 and c[2].anchor == 0 and c[2].head == 0, 'cursors')
             assert(drgnx.views.projection({view}, 1, 3) == 'two\\nthree\\n', 'rows')
             local v, e = drgnx.views.cursors(31337)
             assert(v == nil and e.kind == 'not-found')"
        ),
    )
    .unwrap_or_else(|e| panic!("the script: {e:?}"));
}).unwrap();
}
