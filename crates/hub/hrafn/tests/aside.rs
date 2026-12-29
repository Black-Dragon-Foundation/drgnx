//! `hrafn::aside`: which text of a path a query reads when the disk is not the only holder of one.
//!
//! test-pattern: pure (D): the files are on a temporary disk, nothing waits.

use hrafn::aside::{Asides, Body, Source};
use hrafn::files::Caller;
use std::path::Path;
use std::sync::Arc;

fn text(t: &str) -> Arc<[u8]> {
    Arc::from(t.as_bytes())
}

fn overlay(pairs: &[(&str, Option<&str>)]) -> Vec<(String, Body)> {
    pairs
        .iter()
        .map(|(p, t)| {
            let body = t.map_or(Body::Gone, |t| Body::Text(text(t)));
            ((*p).to_owned(), body)
        })
        .collect()
}

fn unsaved(pairs: &[(&str, &str)]) -> Vec<(String, Arc<[u8]>)> {
    pairs
        .iter()
        .map(|(p, t)| ((*p).to_owned(), text(t)))
        .collect()
}

/// Each entry as `path source [also] text`, in path order.
fn seen(a: &Asides) -> Vec<String> {
    a.iter()
        .map(|a| {
            let source = match a.source {
                Source::Overlay => "overlay",
                Source::Unsaved => "unsaved",
            };
            let also = if a.unsaved_also { " also" } else { "" };
            let body = match &a.body {
                Body::Text(t) => String::from_utf8_lossy(t).into_owned(),
                Body::Gone => "gone".to_owned(),
            };
            format!("{} {source}{also} {body}", a.path)
        })
        .collect()
}

/// A folder with `a.rs` holding `disk a` and `b.rs` holding `disk b`.
fn disk(b: &saman::Blocking) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write(b, root.path(), "a.rs", "disk a");
    write(b, root.path(), "b.rs", "disk b");
    root
}

fn write(b: &saman::Blocking, root: &Path, rel: &str, text: &str) {
    eitri::replace_file(b, &root.join(rel), text.as_bytes()).unwrap();
}

fn all(_: &saman::Blocking, _: &str) -> bool {
    true
}

#[test]
fn a_session_reads_its_overlay_over_unsaved_editor_text_and_the_path_is_marked() {
    saman::entry(|b| {
        let root = disk(b);
        let a = Asides::of(
            b,
            root.path(),
            Caller::Agent,
            overlay(&[("a.rs", Some("mine"))]),
            unsaved(&[("a.rs", "typed a"), ("b.rs", "typed b")]),
            &all,
        );
        assert_eq!(seen(&a), ["a.rs overlay also mine", "b.rs unsaved typed b"]);
    })
    .unwrap();
}

#[test]
fn the_user_never_sees_the_overlay_of_a_session() {
    saman::entry(|b| {
        let root = disk(b);
        let a = Asides::of(
            b,
            root.path(),
            Caller::User,
            overlay(&[("a.rs", Some("mine")), ("b.rs", None)]),
            unsaved(&[("a.rs", "typed a")]),
            &all,
        );
        assert_eq!(seen(&a), ["a.rs unsaved typed a"]);
    })
    .unwrap();
}

#[test]
fn a_text_with_the_bytes_of_the_disk_file_is_no_aside() {
    saman::entry(|b| {
        let root = disk(b);
        let a = Asides::of(
            b,
            root.path(),
            Caller::Agent,
            overlay(&[
                ("a.rs", Some("disk a")),
                ("new.rs", Some("new")),
                ("never.rs", None),
            ]),
            unsaved(&[("a.rs", "typed a"), ("b.rs", "disk b")]),
            &all,
        );
        // the overlay of `a.rs` says what the disk says, so the editor's text is the one that differs
        assert_eq!(seen(&a), ["a.rs unsaved typed a", "new.rs overlay new"]);
    })
    .unwrap();
}

/// A file with a secret inside has a normal name: the index leaves it out, and so does the text that is being typed.
#[test]
fn an_unsaved_text_with_a_secret_inside_is_in_no_aside() {
    saman::entry(|b| {
        let root = disk(b);
        // made up, and split so that this file has no such key itself
        let key = concat!("token = AK", "IAZZZZZZZZZZZZZZZZ\nx");
        for caller in [Caller::Agent, Caller::User] {
            let a = Asides::of(
                b,
                root.path(),
                caller,
                Vec::new(),
                unsaved(&[("a.rs", key), ("b.rs", "typed b")]),
                &all,
            );
            assert_eq!(seen(&a), ["b.rs unsaved typed b"]);
        }
    })
    .unwrap();
}

#[test]
fn a_denied_path_is_in_no_aside() {
    saman::entry(|b| {
        let root = disk(b);
        let deny = |_: &saman::Blocking, p: &str| p != "a.rs" && p != "new.rs";
        let a = Asides::of(
            b,
            root.path(),
            Caller::Agent,
            overlay(&[("a.rs", Some("mine")), ("b.rs", None)]),
            unsaved(&[("new.rs", "typed")]),
            &deny,
        );
        assert_eq!(seen(&a), ["b.rs overlay gone"]);
    })
    .unwrap();
}
