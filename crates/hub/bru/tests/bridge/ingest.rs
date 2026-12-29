//! Task 12: files and commits in as events, and the stream's files written back.

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use spor::WriterKind;

use super::common::{
    Ins, files, insert, on, person, put, remove, repo, store, text, tip, tree_files,
};

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

#[test]
fn ingest_dir_takes_the_given_cause() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let ada = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        put(b, &mut st, s, ada, "a.rs", b"one\n", false);
        let root = dir.path().join("work");
        let w = bru::materialise(b, &mut st, s, &root).expect("a materialise");
        eitri::fs::write(b, root.join("a.rs"), b"one\ntwo\n").unwrap();
        let agent = bru::outside_writer(&mut st, "agent").expect("a writer");
        let cause = spor::Cause {
            session: Some("a1".into()),
            step: Some("3".into()),
            task: Some("7".into()),
            ..spor::Cause::default()
        };
        let by = bru::By {
            writer: agent,
            seen: &w.at,
            cause: &cause,
        };
        let got = bru::ingest_dir(b, &mut st, s, &root, &[p("a.rs")], by).unwrap();
        assert_eq!(got.files, 1);
        let new = st.events(b, s, None, &w.at).unwrap();
        let first = new.first().expect("an event").id;
        assert_eq!(st.cause_of(b, s, first).unwrap(), Some(cause));
    })
    .unwrap();
}

#[test]
fn ingest_formatter_then_snapshot_roundtrips() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let ada = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        put(b, &mut st, s, ada, "a.rs", b"fn main(){\n  x()\n}\n", false);
        put(
            b,
            &mut st,
            s,
            ada,
            "src/b.rs",
            b"let y = 1\nlet z = 2\n",
            false,
        );
        let root = dir.path().join("work");
        let w = bru::materialise(b, &mut st, s, &root).expect("a materialise");
        // the formatter rewrites both files
        eitri::fs::write(b, root.join("a.rs"), b"fn main() {\n    x();\n}\n").unwrap();
        eitri::fs::write(b, root.join("src/b.rs"), b"let y = 1;\nlet z = 2;\n").unwrap();
        let fmt = bru::outside_writer(&mut st, "fmt").expect("a writer");
        let got = bru::ingest_dir(
            b,
            &mut st,
            s,
            &root,
            &[p("a.rs"), p("src/b.rs")],
            bru::By {
                writer: fmt,
                seen: &w.at,
                cause: &spor::Cause::default(),
            },
        )
        .expect("an ingest");
        assert_eq!(got.files, 2);
        assert!(got.events > 0);
        assert!(got.became_bytes.is_empty());
        let new = st.events(b, s, None, &w.at).unwrap();
        assert_eq!(new.len() as u32, got.events);
        assert!(new.iter().all(|e| e.id.writer == fmt), "all `outside:fmt`");
        let spec = st.writer_of(fmt).expect("a registered writer");
        assert_eq!(spec.kind, WriterKind::Outside);
        assert_eq!(spec.name, "outside:fmt");
        // the stream, a commit and the disk agree
        let r = repo(&dir.path().join("repo"));
        let c = bru::snapshot(b, &r, &mut st, s, None, "after fmt").unwrap();
        let on_disk = [
            ("a.rs", b"fn main() {\n    x();\n}\n".to_vec()),
            ("src/b.rs", b"let y = 1;\nlet z = 2;\n".to_vec()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(tree_files(&r, c), on_disk);
        assert_eq!(files(b, &mut st, s), on_disk);
    })
    .unwrap();
}

#[test]
fn ingest_pull_adds_each_change_once() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st1 = store(b, &dir.path().join("store1"));
        let ada = person(&mut st1, "ada");
        let s1 = st1.trunk(&on("main")).unwrap();
        let f1 = put(
            b,
            &mut st1,
            s1,
            ada,
            "f1.txt",
            b"alpha\nbeta\ngamma\n",
            false,
        );
        put(b, &mut st1, s1, ada, "f2.txt", b"x", false);
        let r = repo(&dir.path().join("repo"));
        let c1 = bru::snapshot(b, &r, &mut st1, s1, None, "c1").unwrap();
        let parents = tip(b, &mut st1, s1, f1);
        insert(
            b,
            &mut st1,
            s1,
            ada,
            Ins {
                doc: f1,
                pos: 6,
                text: "BETA-",
                parents,
            },
        );
        let c2 = bru::snapshot(b, &r, &mut st1, s1, Some(c1), "c2").unwrap();

        let mut st2 = store(b, &dir.path().join("store2"));
        let s2 = st2.trunk(&on("main")).unwrap();
        let first = bru::ingest_commit(b, &mut st2, s2, &r, c1).unwrap();
        assert_eq!(first.files, 2);
        assert_eq!(first.events, 4, "two creates and two inserts");
        let again = bru::ingest_commit(b, &mut st2, s2, &r, c1).unwrap();
        assert_eq!(
            (again.files, again.events),
            (0, 0),
            "the same commit adds nothing"
        );
        let pull = bru::ingest_commit(b, &mut st2, s2, &r, c2).unwrap();
        assert_eq!((pull.files, pull.events), (1, 1), "one file, one insert");
        let pull_again = bru::ingest_commit(b, &mut st2, s2, &r, c2).unwrap();
        assert_eq!((pull_again.files, pull_again.events), (0, 0));
        assert_eq!(files(b, &mut st2, s2), tree_files(&r, c2));
        // the writer is the commit
        let last = st2.events(b, s2, None, &skra::Version::default()).unwrap();
        let w = last.last().expect("events").id.writer;
        let spec = st2.writer_of(w).unwrap();
        assert_eq!(spec.kind, WriterKind::Git);
        assert_eq!(spec.name, format!("git:{c2}"));
    })
    .unwrap();
}

#[test]
fn a_utf8_file_rewritten_as_latin1_becomes_bytes_without_loss() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let ada = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        let doc = put(b, &mut st, s, ada, "c.txt", "caf\u{e9}\n".as_bytes(), false);
        put(b, &mut st, s, ada, "keep.txt", b"keep", false);
        let root = dir.path().join("work");
        let w = bru::materialise(b, &mut st, s, &root).unwrap();
        assert_eq!(
            eitri::fs::read(b, root.join("c.txt")).unwrap(),
            "caf\u{e9}\n".as_bytes()
        );
        let latin1: &[u8] = b"caf\xe9\n\xff\x00";
        eitri::fs::write(b, root.join("c.txt"), latin1).unwrap();
        let tool = bru::outside_writer(&mut st, "iconv").unwrap();
        let got = bru::ingest_dir(
            b,
            &mut st,
            s,
            &root,
            &[p("c.txt")],
            bru::By {
                writer: tool,
                seen: &w.at,
                cause: &spor::Cause::default(),
            },
        )
        .unwrap();
        assert_eq!(got.became_bytes, vec![p("c.txt")]);
        assert_eq!(text(b, &mut st, s, "c.txt"), latin1);
        let now = st.paths(b, s).unwrap()[&p("c.txt")];
        assert_ne!(now, doc, "a new document holds the bytes");
        assert!(st.doc_is_bytes(b, s, now).unwrap());
        assert_eq!(text(b, &mut st, s, "keep.txt"), b"keep");
        // the bytes come back to disk as they are
        bru::materialise(b, &mut st, s, &root).unwrap();
        assert_eq!(eitri::fs::read(b, root.join("c.txt")).unwrap(), latin1);
    })
    .unwrap();
}

#[test]
fn materialise_writes_only_changed_files() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let ada = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        let a = put(b, &mut st, s, ada, "a.txt", b"aaa", false);
        put(b, &mut st, s, ada, "d/b.txt", b"bbb", false);
        let c = put(b, &mut st, s, ada, "c.txt", b"ccc", false);
        let root = dir.path().join("work");
        let first = bru::materialise(b, &mut st, s, &root).unwrap();
        assert_eq!((first.files, first.removed), (3, 0));
        let ino = |n: &str| eitri::fs::metadata(b, root.join(n)).unwrap().ino();
        let (ia, ib, ic) = (ino("a.txt"), ino("d/b.txt"), ino("c.txt"));
        let parents = tip(b, &mut st, s, a);
        insert(
            b,
            &mut st,
            s,
            ada,
            Ins {
                doc: a,
                pos: 3,
                text: "!",
                parents,
            },
        );
        let second = bru::materialise(b, &mut st, s, &root).unwrap();
        assert_eq!((second.files, second.removed), (1, 0));
        assert_eq!(eitri::fs::read(b, root.join("a.txt")).unwrap(), b"aaa!");
        assert_ne!(ino("a.txt"), ia, "the changed file was replaced");
        assert_eq!(
            (ino("d/b.txt"), ino("c.txt")),
            (ib, ic),
            "the others were not touched"
        );
        // a removed document goes from disk
        remove(b, &mut st, s, ada, c);
        let third = bru::materialise(b, &mut st, s, &root).unwrap();
        assert_eq!((third.files, third.removed), (0, 1));
        assert!(!eitri::fs::present(b, root.join("c.txt")));
        assert!(eitri::fs::present(b, root.join("d/b.txt")));
    })
    .unwrap();
}

#[test]
fn materialise_twice_is_materialise_once() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let ada = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        put(b, &mut st, s, ada, "a.txt", b"aaa", false);
        put(b, &mut st, s, ada, "bin.dat", b"\x00\xe9\xff", true);
        let root = dir.path().join("work");
        let once = bru::materialise(b, &mut st, s, &root).unwrap();
        assert_eq!(once.files, 2);
        let twice = bru::materialise(b, &mut st, s, &root).unwrap();
        assert_eq!((twice.files, twice.removed), (0, 0));
        assert_eq!(twice.at, once.at);
        assert_eq!(once.at, st.stream_version(b, s).unwrap());
        assert_eq!(
            eitri::fs::read(b, root.join("bin.dat")).unwrap(),
            b"\x00\xe9\xff"
        );
    })
    .unwrap();
}

#[test]
fn ingest_during_typing_loses_no_keystroke() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let ada = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        let base: String = (0..60).map(|k| format!("line {k:02}\n")).collect();
        let doc = put(b, &mut st, s, ada, "code.rs", base.as_bytes(), false);
        let root = dir.path().join("work");
        // the stream is materialised at V
        let v = bru::materialise(b, &mut st, s, &root).unwrap().at;
        // the user types 50 events after V, each at the start of a line of V's text
        let mut parents = st.doc_at(b, s, doc, &v).unwrap().parents;
        for k in 0..50 {
            let id = insert(
                b,
                &mut st,
                s,
                ada,
                Ins {
                    doc,
                    pos: 13 * k,
                    text: &format!("[u{k:02}]"),
                    parents,
                },
            );
            parents = vec![id];
        }
        // a formatter rewrites the file from V's text
        let formatted: String = (0..60).map(|k| format!("line {k:02};\n")).collect();
        eitri::fs::write(b, root.join("code.rs"), &formatted).unwrap();
        let fmt = bru::outside_writer(&mut st, "fmt").unwrap();
        let got = bru::ingest_dir(
            b,
            &mut st,
            s,
            &root,
            &[p("code.rs")],
            bru::By {
                writer: fmt,
                seen: &v,
                cause: &spor::Cause::default(),
            },
        )
        .unwrap();
        assert_eq!(got.files, 1);
        let want: String = (0..60)
            .map(|k| {
                if k < 50 {
                    format!("[u{k:02}]line {k:02};\n")
                } else {
                    format!("line {k:02};\n")
                }
            })
            .collect();
        assert_eq!(
            String::from_utf8(text(b, &mut st, s, "code.rs")).unwrap(),
            want,
            "every keystroke and every formatter change is there"
        );
        let after = st.events(b, s, None, &v).unwrap();
        let by = |w| after.iter().filter(|e| e.id.writer == w).count();
        assert_eq!(by(ada), 50);
        assert_eq!(by(fmt), 60);
        assert_eq!(st.writer_of(fmt).unwrap().name, "outside:fmt");
    })
    .unwrap();
}

/// The row that the intake writes for a file that the hub keeps no text of.
fn keep_out(st: &mut spor::Store, root: &std::path::Path, doc: skra::DocId) {
    let row = spor::JournalBase {
        segment: 0,
        offset: 0,
        hash: [0; 32],
        stream: st.trunk(&on("main")).unwrap(),
        stream_doc: doc,
        anchor: None,
        why: Some(spor::WITHHELD.to_owned()),
        unsaved: false,
        rel: None,
        replaces: None,
    };
    st.put_journal_base(root, doc, &row).unwrap();
}

#[test]
fn a_snapshot_and_its_restore_leave_a_private_file_as_it_is() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let ada = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        put(b, &mut st, s, ada, "a.rs", b"one\n", false);
        let doc = put(b, &mut st, s, ada, "key.txt", b"first\n", false);
        let r = repo(&dir.path().join("repo"));
        let before = bru::snapshot(b, &r, &mut st, s, None, "before").unwrap();
        let parents = tip(b, &mut st, s, doc);
        let more = Ins {
            doc,
            pos: 0,
            text: "more ",
            parents,
        };
        insert(b, &mut st, s, ada, more);
        keep_out(&mut st, dir.path(), doc);
        let at = st.stream_version(b, s).unwrap();

        // the tree keeps what the parent has at the path, and a tree with no parent has no such file
        let after = bru::snapshot(b, &r, &mut st, s, Some(before), "after").unwrap();
        assert_eq!(tree_files(&r, after), tree_files(&r, before));
        let alone = bru::snapshot(b, &r, &mut st, s, None, "alone").unwrap();
        assert_eq!(
            tree_files(&r, alone).into_keys().collect::<Vec<_>>(),
            ["a.rs"]
        );
        // neither restore changes or removes it
        for commit in [before, alone] {
            let got = bru::ingest_commit(b, &mut st, s, &r, commit).unwrap();
            assert_eq!(got.not_known, [p("key.txt")]);
            assert_eq!(st.events(b, s, None, &at).unwrap(), Vec::new());
        }

        let root = dir.path().join("work");
        eitri::fs::create_dir_all(b, &root).unwrap();
        eitri::fs::write(b, root.join("key.txt"), b"on disk\n").unwrap();
        bru::materialise(b, &mut st, s, &root).expect("a materialise");
        assert_eq!(
            eitri::fs::read(b, root.join("key.txt")).unwrap(),
            b"on disk\n"
        );
    })
    .unwrap();
}
