//! Emacs Lisp goes through the language-pack path like every other tree-sitter language: the grammar comes from the
//! pack registry (`packs/elisp`), the definitions from the pack's `queries/chunks.scm`, the references from its
//! `queries/tags.scm`. There is no Lisp walker and no definer table in Hrafn; a set without the grammar reads a `.el`
//! file as text.
//!
//! test-pattern: pure (D).

use hrafn::Lang;
use hrafn::chunk::{BUDGET, Chunk, ParserSet, Symbol, chunk_file, hub_grammars};
use std::path::PathBuf;

fn fixture(b: &saman::Blocking, name: &str) -> (String, PathBuf) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/elisp");
    (
        eitri::read_string(b, &dir.join(name), 4 << 20).unwrap(),
        dir,
    )
}

fn chunks_in(
    b: &saman::Blocking,
    set: &ParserSet,
    text: &str,
    budget: usize,
) -> (Vec<Chunk>, Vec<Symbol>) {
    chunk_file(
        b,
        set,
        "core/sample.el",
        Lang::parse("elisp"),
        false,
        text,
        budget,
    )
}

fn chunks(b: &saman::Blocking, text: &str, budget: usize) -> (Vec<Chunk>, Vec<Symbol>) {
    chunks_in(b, crate::set(b), text, budget)
}

fn named<'a>(syms: &'a [Symbol], name: &str) -> &'a Symbol {
    syms.iter().find(|s| s.name == name).unwrap_or_else(|| {
        panic!(
            "{name} in {:?}",
            syms.iter().map(|s| &s.name).collect::<Vec<_>>()
        )
    })
}

/// The hub parses Emacs Lisp with the grammar of the `elisp` pack, as it does for the other languages: the pack is in
/// the registry's list and the set holds it, with its queries compiled against the grammar.
#[test]
fn the_elisp_pack_is_one_the_hub_parses_with() {
    assert!(
        hub_grammars().contains(&("elisp", "elisp")),
        "{:?}",
        hub_grammars()
    );
    saman::entry(|b| {
        let set = crate::set(b);
        let pack = set
            .packs()
            .into_iter()
            .find(|(name, _)| *name == "elisp")
            .expect("the set lists the elisp pack");
        assert!(pack.1.is_ok(), "the elisp grammar loads: {:?}", pack.1);
        let checked = set
            .check_queries()
            .into_iter()
            .find(|(name, _)| *name == "elisp")
            .expect("the elisp queries are checked");
        assert!(checked.1.is_ok(), "{:?}", checked.1);
    })
    .unwrap();
}

/// No Lisp chunker is compiled in: a set without the grammar reads the file as text (no symbols), like a Rust file.
#[test]
fn a_set_without_the_grammar_reads_an_el_file_as_text() {
    saman::entry(|b| {
        let (text, _) = fixture(b, "basic.el");
        let (cs, syms) = chunks_in(b, &ParserSet::text_only(), &text, BUDGET);
        assert!(
            syms.is_empty(),
            "{:?}",
            syms.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
        assert!(!cs.is_empty());
        let joined: String = cs
            .iter()
            .map(|c| &text[c.start as usize..c.end as usize])
            .collect();
        assert_eq!(joined, text);
    })
    .unwrap();
}

/// The pack's chunks hold the top-level forms the Emacs reader reads (`gen.el` wrote `NAME.forms.json`): every symbol of
/// a top-level form has that form's span, and every form that is a definition has a symbol.
#[test]
fn symbols_have_the_spans_of_the_emacs_readers_forms() {
    saman::entry(|b| {
        for name in ["basic.el", "reader.el"] {
            let (text, dir) = fixture(b, name);
            let json =
                eitri::read_string(b, &dir.join(name.replace(".el", ".forms.json")), 4 << 20)
                    .unwrap();
            let oracle: Vec<(usize, usize)> = serde_json::from_str::<Vec<[usize; 2]>>(&json)
                .unwrap()
                .into_iter()
                .map(|[a, b]| (a, b))
                .collect();
            let (_, syms) = chunks(b, &text, BUDGET);
            assert!(!syms.is_empty(), "{name}");
            for s in &syms {
                assert!(
                    oracle.contains(&(s.start as usize, s.end as usize)),
                    "{name}: {} is not a form of the reader: {:?}",
                    s.name,
                    (s.start, s.end)
                );
            }
            for (a, z) in &oracle {
                let form = &text[*a..*z];
                let defines = [
                    "(defun ",
                    "(defvar ",
                    "(defconst ",
                    "(defmacro ",
                    "(defcustom ",
                ]
                .iter()
                .any(|h| form.starts_with(h));
                if defines {
                    assert!(
                        syms.iter()
                            .any(|s| (s.start as usize, s.end as usize) == (*a, *z)),
                        "{name}: no symbol for {:?}",
                        form.lines().next()
                    );
                }
            }
        }
    })
    .unwrap();
}

/// The names and kinds the pack's queries give each defining form: what the definer table gave for the forms the
/// grammar can match (a head and its name).
#[test]
fn the_definers_make_their_symbols() {
    saman::entry(|b| {
        let text = "\
(defun f-defun (x) \"A function.\" x)
(defsubst f-subst (x) x)
(defmacro f-macro (x) x)
(cl-defun f-cl-defun (x) x)
(cl-defmacro f-cl-macro (x) x)
(defvar f-var 1 \"A variable.\")
(defvar f-var-bare)
(defvar-local f-local 1)
(defconst f-const 1)
(defcustom f-custom 1 \"A custom.\" :type 'integer)
(defface f-face nil \"A face.\")
(defgroup f-group nil \"A group.\")
(defvar-keymap f-keymap :doc \"A keymap.\")
(defalias 'f-alias #'f-defun)
(define-obsolete-function-alias 'f-old #'f-defun \"1\")
(cl-defstruct (f-struct (:constructor f-struct-new)) a b)
(cl-defstruct f-plain a)
(define-minor-mode f-minor \"A mode.\" :global t)
(define-derived-mode f-derived text-mode \"F\" \"A derived mode.\")
(define-error 'f-error \"A failure\")
(cl-defgeneric f-generic (x) \"Generic.\")
(cl-defmethod f-method ((x integer)) x)
";
        let (_, syms) = chunks(b, text, BUDGET);
        for (name, kind) in [
            ("f-defun", "function"),
            ("f-subst", "function"),
            ("f-macro", "macro"),
            ("f-cl-defun", "function"),
            ("f-cl-macro", "macro"),
            ("f-var", "variable"),
            ("f-var-bare", "variable"),
            ("f-local", "variable"),
            ("f-const", "constant"),
            ("f-custom", "custom"),
            ("f-face", "face"),
            ("f-group", "group"),
            ("f-keymap", "keymap"),
            ("f-alias", "alias"),
            ("f-old", "alias"),
            ("f-struct", "struct"),
            ("f-plain", "struct"),
            ("f-minor", "mode"),
            ("f-derived", "mode"),
            ("f-error", "error"),
            ("f-generic", "generic"),
            ("f-method", "method"),
        ] {
            assert_eq!(named(&syms, name).kind, kind, "{name}");
        }
        assert_eq!(named(&syms, "f-defun").doc1.as_deref(), Some("A function."));
        assert_eq!(named(&syms, "f-var").doc1.as_deref(), Some("A variable."));
        assert_eq!(named(&syms, "f-custom").doc1.as_deref(), Some("A custom."));
        assert_eq!(named(&syms, "f-minor").doc1.as_deref(), Some("A mode."));
    })
    .unwrap();
}

/// Only a top-level form defines a symbol: a `defun` inside a form, or a `defvar` inside a `when`, is none.
#[test]
fn nested_forms_are_not_symbols() {
    saman::entry(|b| {
        let (_, syms) = chunks(
            b,
            "(defun outer ()\n  (defun inner () 1)\n  (let ((x 1)) x))\n(when t (defvar not-top 1))\n",
            BUDGET,
        );
        let names: Vec<&str> = syms.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["outer"]);
    })
    .unwrap();
}

#[test]
fn chunks_concatenate_to_file() {
    saman::entry(|b| {
        for name in ["basic.el", "reader.el"] {
            let (text, _) = fixture(b, name);
            for budget in [1, 40, 200, BUDGET] {
                let (cs, _) = chunks(b, &text, budget);
                let mut at = 0usize;
                let mut joined = String::new();
                for c in &cs {
                    assert_eq!(
                        c.start as usize, at,
                        "{name} budget {budget}: gap before a chunk"
                    );
                    joined.push_str(&text[c.start as usize..c.end as usize]);
                    at = c.end as usize;
                }
                assert_eq!(joined, text, "{name} budget {budget}");
                assert_eq!(at, text.len());
            }
        }
    })
    .unwrap();
}

#[test]
fn an_oversized_defun_is_cut_and_keeps_its_symbol_in_the_first_part() {
    saman::entry(|b| {
        let mut text = String::from("(defun big (x)\n  \"Do a big thing.\n\nMore.\"\n");
        for i in 0..20 {
            text.push_str(&format!("  (setq v{i} (* x {i}))\n"));
        }
        text.push_str(")\n");
        let (cs, syms) = chunks(b, &text, 120);
        assert!(cs.len() > 2, "{}", cs.len());
        let joined: String = cs
            .iter()
            .map(|c| &text[c.start as usize..c.end as usize])
            .collect();
        assert_eq!(joined, text);
        assert_eq!(syms.len(), 1);
        assert_eq!(syms[0].name, "big");
        assert_eq!(syms[0].chunk, 0);
        assert_eq!(syms[0].doc1.as_deref(), Some("Do a big thing."));
    })
    .unwrap();
}

#[test]
fn header_not_in_body() {
    saman::entry(|b| {
        let (text, _) = fixture(b, "basic.el");
        let (cs, syms) = chunks(b, &text, 300);
        for c in &cs {
            assert_eq!(c.fts.body, text[c.start as usize..c.end as usize]);
            assert!(!c.embed_text.contains("core/sample.el"));
            assert_eq!(c.fts.path, "core/sample.el");
            if let Some(s) = &c.symbol {
                assert!(c.fts.symbols.split(' ').any(|x| x == s));
            }
        }
        for s in &syms {
            let c = &cs[s.chunk as usize];
            assert!(c.start <= s.start && s.start < c.end, "{}", s.name);
        }
    })
    .unwrap();
}

#[test]
fn generated_file_fts_only() {
    saman::entry(|b| {
        let (text, _) = fixture(b, "basic.el");
        let (cs, syms) = chunk_file(
            b,
            crate::set(b),
            "loaddefs.el",
            Lang::parse("elisp"),
            true,
            &text,
            BUDGET,
        );
        assert!(!cs.is_empty());
        assert!(cs.iter().all(|c| !c.embed));
        assert!(cs.iter().all(|c| !c.fts.body.is_empty()));
        assert!(!syms.is_empty());
    })
    .unwrap();
}
