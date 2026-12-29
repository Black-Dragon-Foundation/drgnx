//! Text by versions: an edit names the version it changes, all of its changes are made or none, and a large text is
//! read in parts at one version.
//! test-pattern: the real host and the real editor over a world of documents.

use bod::Origin;
use mal::rights::Right;
use sattr::luau::LuauHost;

use crate::common::LIMITS;
use crate::world::{LARGE, Rig, all, at, rig};

fn script(rig: &Rig, src: &str) {
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(at(Origin::User), "test", src)
        .unwrap_or_else(|e| panic!("{:?}", e.detail()));
}

fn writer() -> Rig {
    rig(vec![
        all(Right::ReadStarted),
        all(Right::ReadProject),
        all(Right::Change),
    ])
}

#[test]
fn an_edit_or_a_read_of_an_old_version_is_a_conflict() {
    let rig = writer();
    script(
        &rig,
        "local p = assert(drgnx.buffers.text(1, 0, 9, 0))
         assert(p.version == 1, p.version)
         local v = assert(drgnx.buffers.edit(1, p.version, {{ at = 0, del = 0, ins = 'a' }}))
         assert(v == 2, v)
         local w, e = drgnx.buffers.edit(1, p.version, {{ at = 0, del = 0, ins = 'b' }})
         assert(w == nil and e.kind == 'conflict', 'an old version: ' .. tostring(w))
         local t, f = drgnx.buffers.text(1, 0, 9, p.version)
         assert(t == nil and f.kind == 'conflict', 'an old read')
         assert(drgnx.buffers.text(1, 0, 9, v).text == 'adoc 1')",
    );
}

#[test]
fn the_changes_of_one_edit_are_all_made_or_none() {
    let rig = writer();
    script(
        &rig,
        "local v, e = drgnx.buffers.edit(1, 1, {{ at = 0, del = 0, ins = 'a' }, { at = 99, del = 0, ins = 'b' }})
         assert(v == nil and e.kind == 'invalid', 'past the end: ' .. tostring(v))
         assert(drgnx.buffers.text(1, 0, 9, 0).text == 'doc 1', 'nothing changed')
         assert(drgnx.buffers.edit(1, 1, {{ at = 0, del = 0, ins = 'a' }, { at = 5, del = 0, ins = 'b' }}) == 2)
         assert(drgnx.buffers.text(1, 0, 9, 0).text == 'adoc 1b', 'both, by the positions of version 1')",
    );
}

#[test]
fn a_large_text_is_read_in_parts_of_at_most_a_mebibyte() {
    let rig = writer();
    script(
        &rig,
        &format!(
            "local a = assert(drgnx.buffers.text(6, 0, {LARGE}, 0))
             assert(#a.text <= 1048576, 'bytes: ' .. #a.text)
             assert(a.next < {LARGE}, 'there is more')
             local b = assert(drgnx.buffers.text(6, a.next, {LARGE}, a.version))
             assert(b.next == {LARGE}, b.next)
             assert(#a.text + #b.text == 2 * {LARGE}, 'the whole text')"
        ),
    );
}
