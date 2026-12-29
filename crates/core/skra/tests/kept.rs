//! Kept texts (docs/develop/streams.md, "Kept texts"): what a list says of them, what is in them, and that nothing but
//! the user's own delete removes one. test-pattern: a real folder in a `raun` sandbox.

use skra::{Head, KeptBase, KeptHead, KeptText, WhyKept, content_hash};
use std::path::Path;

fn kept(path: &str, time_ms: u64, text: &str) -> KeptText {
    KeptText {
        what: KeptHead {
            path: path.into(),
            head: Some(Head {
                branch: Some("refs/heads/main".into()),
                commit: Some("aaa".into()),
            }),
            why: WhyKept::ShowedFile,
            time_ms,
            lines: 2,
            waits: true,
        },
        base: Some(KeptBase {
            hash: content_hash(b"one\n"),
            text: b"one\n".to_vec(),
        }),
        text: text.as_bytes().to_vec(),
    }
}

fn heads(b: &saman::Blocking, root: &Path) -> Vec<KeptHead> {
    let all = KeptText::list(b, root).expect("the list");
    assert!(all.unread.is_empty(), "{:?}", all.unread);
    all.texts.into_iter().map(|(_, head)| head).collect()
}

#[test]
fn a_kept_text_is_in_the_list_until_it_is_back_and_its_file_stays() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journal");
        assert!(heads(b, &root).is_empty(), "no folder yet");
        let (first, second) = (kept("/p/a.rs", 7, "two\n"), kept("/p/a.rs", 9, ""));
        let one = first.put(b, &root).expect("kept");
        let two = second.put(b, &root).expect("kept");
        // the same file at the same moment
        let three = first.put(b, &root).expect("kept");
        assert_ne!(one, three);
        assert_eq!(
            heads(b, &root),
            [&second, &first, &first].map(|k| k.what.clone())
        );
        assert_eq!(KeptText::read(b, &root, &one).expect("read"), first);
        assert_eq!(KeptText::read(b, &root, &two).expect("read"), second);

        let files = || {
            eitri::fs::read_dir(b, root.join("kept"))
                .expect("the folder")
                .count()
        };
        assert_eq!(files(), 3);
        KeptText::came_back(b, &root, &one).expect("back");
        assert_eq!(heads(b, &root).len(), 2);
        assert_eq!(files(), 3, "nothing removes one");
        // no journal is there, and none is made
        assert!(
            skra::Journal::documents(b, &root)
                .expect("documents")
                .is_empty()
        );
    })
    .unwrap();
}

#[test]
fn a_damaged_kept_text_is_named_and_hides_no_other() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journal");
        let mut whole = kept("/p/a.rs", 7, "two\n");
        whole.base = None;
        let id = whole.put(b, &root).expect("kept");
        let torn = root.join("kept/0-torn.text");
        eitri::replace_file(b, &torn, b"no frame").expect("written");
        let all = KeptText::list(b, &root).expect("the list");
        assert_eq!(all.texts, [(id.clone(), whole.what.clone())]);
        assert_eq!(all.unread, [torn]);
        assert_eq!(KeptText::read(b, &root, &id).expect("read"), whole);
    })
    .unwrap();
}

#[test]
fn the_user_can_delete_a_kept_text_and_finds_those_with_a_text() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("journal");
        let mine = kept("/p/a.rs", 7, "the word\n");
        let id = mine.put(b, &root).expect("kept");
        let other = kept("/p/b.rs", 9, "two\n").put(b, &root).expect("kept");
        let torn = root.join("kept/0-torn.text");
        eitri::replace_file(b, &torn, b"no frame").expect("written");
        let found = KeptText::with_text(b, &root, "word").expect("a look");
        assert_eq!(found.texts, [(id.clone(), mine.what.clone())]);
        let unread: Vec<_> = found.unread.iter().map(|(path, _)| path).collect();
        assert_eq!(unread, [&torn], "it is named, not left out");
        // the text of the file that it was made on counts too
        let both = KeptText::with_text(b, &root, "one\n").expect("a look");
        assert_eq!(both.texts.len(), 2);
        KeptText::delete(b, &root, &id).expect("deleted");
        let left: Vec<_> = KeptText::list(b, &root).expect("the list").texts;
        assert_eq!(left.iter().map(|(id, _)| id).collect::<Vec<_>>(), [&other]);
        assert!(KeptText::read(b, &root, &id).is_err());
    })
    .unwrap();
}
