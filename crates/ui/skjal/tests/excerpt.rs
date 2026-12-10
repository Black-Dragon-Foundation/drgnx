//! Excerpts: live ranges of documents. An edit in one lands in its document, one follows edits above it, and every view
//! kind projects its text for copy and the accessibility tree.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME.

use std::io::Write;

use skjal::{Docs, Document, ExcerptPos, Excerpts, ExcerptsView, Output, TextProjection};
use skra::WriterId;
use vefr::{Bias, Edit};

const ME: WriterId = WriterId([1; 16]);
const TEXT: &str = "line one\nline two\nline three\n";

fn open(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, text: &str) -> Document {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(b, &p, 0o600).expect("a file in the sandbox");
    f.write_all(text.as_bytes()).expect("write");
    Document::open_file(b, &p, false).expect("open")
}

/// An excerpt of the second line ("line two\n", chars 9..18) of a document.
fn second_line(docs: &Docs, id: skra::DocId) -> Excerpts {
    let buf = docs.get(id).expect("open").buffer();
    let mut x = Excerpts::new();
    x.push(id, buf.anchor(9, Bias::Right)..buf.anchor(18, Bias::Left));
    x
}

fn ins(at: usize, s: &str) -> Edit {
    Edit {
        at,
        del: 0,
        ins: s.into(),
    }
}

#[test]
fn an_edit_in_an_excerpt_lands_in_its_document() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = open(b, &sb, "a.txt", TEXT);
        let id = d.id;
        let mut docs = Docs::new();
        docs.insert(d);
        let mut x = second_line(&docs, id);
        assert_eq!(x.text_of(0, &docs).expect("text"), "line two\n");
        x.edit(
            b,
            ExcerptPos(0),
            Edit {
                at: 5,
                del: 3,
                ins: "2".into(),
            },
            ME,
            &mut docs,
        )
        .expect("edit");
        let buf = docs.get(id).expect("open").buffer();
        assert_eq!(
            buf.slice(0..buf.len_chars()),
            "line one\nline 2\nline three\n",
            "the document has the edit"
        );
        assert_eq!(x.text_of(0, &docs).expect("text"), "line 2\n");
        let e = x
            .edit(b, ExcerptPos(0), ins(99, "x"), ME, &mut docs)
            .expect_err("outside the excerpt");
        assert_eq!(e.kind(), villa::Kind::Invalid);
    })
    .unwrap();
}

#[test]
fn an_excerpt_follows_edits_above_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = open(b, &sb, "a.txt", TEXT);
        let id = d.id;
        let mut docs = Docs::new();
        docs.insert(d);
        let mut x = second_line(&docs, id);
        docs.get_mut(id)
            .expect("open")
            .edit(b, ME, ins(0, "a new first line\n"))
            .expect("edit above");
        assert_eq!(x.range(0, &docs).expect("range").1, 26..35);
        assert_eq!(
            x.text_of(0, &docs).expect("text"),
            "line two\n",
            "it still shows its own line"
        );
        x.rebase(&docs).expect("rebase");
        assert_eq!(x.range(0, &docs).expect("range").1, 26..35);
    })
    .unwrap();
}

#[test]
fn every_view_kind_projects_text_for_copy_and_a11y() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = open(b, &sb, "a.txt", TEXT);
        let id = d.id;
        assert_eq!(
            d.len_rows(),
            4,
            "three lines and the empty one after the last newline"
        );
        assert_eq!(d.text(1..2), "line two\n");
        assert_eq!(d.text(0..99), TEXT, "rows past the end are empty");
        assert_eq!(d.text(5..9), "");
        let mut docs = Docs::new();
        docs.insert(d);
        let x = second_line(&docs, id);
        let view = ExcerptsView {
            excerpts: &x,
            docs: &docs,
        };
        assert_eq!(view.len_rows(), 1);
        assert_eq!(view.text(0..1), "line two\n");
        let mut out = Output::new();
        out.push_line("compiling");
        out.push_line("done");
        assert_eq!(out.len_rows(), 2);
        assert_eq!(out.text(0..2), "compiling\ndone\n");
        assert_eq!(out.text(1..2), "done\n");
    })
    .unwrap();
}
