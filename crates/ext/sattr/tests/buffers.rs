//! The `buffers` and `views` interfaces of the API, called from Luau against the real editor: an extension's edit is an
//! event by its own writer, reads are bounded, and a view answers for the user's cursors and rows.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; the editor and the Luau host are the real ones.

mod common;

use std::io::Write;
use std::path::PathBuf;

use sattr::luau::LuauHost;
use skjal::{Document, Sel, View};
use skra::{Journal, JournalPos, Op, WriterId};

fn file(sb: &raun::Sandbox, name: &str, text: &str) -> PathBuf {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(&p, 0o600).expect("a file in the sandbox");
    f.write_all(text.as_bytes()).expect("write");
    p
}

#[test]
fn luau_edit_lands_as_an_event_by_the_extension_writer() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("journals");
    let path = file(&sb, "a.txt", "hello");
    let (api, _ex) = common::editor();
    let writer = WriterId([7; 16]);
    let (doc, id) = {
        let mut e = saman::lock(&api);
        e.assign_extension_writer("shout", writer);
        let d = Document::open_file(&path, false)
            .expect("open")
            .with_journal_root(root.clone());
        let id = d.id;
        (e.add_doc(d), id)
    };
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
    saman::lock(&api)
        .docs()
        .get(id)
        .expect("open")
        .sync_journal()
        .expect("sync");
    let (events, _) = Journal::read_from(&root, id, JournalPos::default()).expect("reads");
    assert_eq!(events.len(), 1, "one edit, one event");
    assert_eq!(events[0].id.writer, writer, "by the extension's writer");
    assert!(matches!(&events[0].op, Op::Insert { pos: 5, text, .. } if text == " world"));
}

#[test]
fn an_extension_with_no_writer_from_the_registry_cannot_edit() {
    let sb = raun::Sandbox::new();
    let path = file(&sb, "a.txt", "hello");
    let (api, _ex) = common::editor();
    let doc = saman::lock(&api).add_doc(Document::open_file(&path, false).expect("open"));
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
}

#[test]
fn a_read_only_document_and_a_bad_range_are_refused_not_raised() {
    let sb = raun::Sandbox::new();
    let path = file(&sb, "a.txt", "hello");
    let (api, _ex) = common::editor();
    let (ro, rw) = {
        let mut e = saman::lock(&api);
        e.assign_extension_writer("shout", WriterId([7; 16]));
        let ro = e.add_doc(Document::open_file(&path, true).expect("open"));
        let other = file(&sb, "b.txt", "abc");
        let rw = e.add_doc(Document::open_file(&other, false).expect("open"));
        (ro, rw)
    };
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
}

#[test]
fn a_view_answers_with_the_users_cursors_and_rows() {
    let sb = raun::Sandbox::new();
    let path = file(&sb, "a.txt", "one\ntwo\nthree\n");
    let (api, _ex) = common::editor();
    let view = {
        let mut e = saman::lock(&api);
        let me = WriterId([5; 16]);
        e.set_local_writer(me);
        let d = Document::open_file(&path, false).expect("open");
        let id = d.id;
        e.add_doc(d);
        let mut v = View::new(id);
        let buf = e.docs().get(id).expect("open").buffer();
        v.cursors.set(
            me,
            buf,
            &[Sel { anchor: 4, head: 7 }, Sel { anchor: 0, head: 0 }],
        );
        v.cursors
            .set(WriterId([6; 16]), buf, &[Sel { anchor: 9, head: 9 }]);
        e.add_view(v)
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
}
