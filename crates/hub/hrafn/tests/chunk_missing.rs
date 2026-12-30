//! A pack whose grammar is not built reads as text (language packs Task 6a): no chunk is named after a symbol, no
//! reference is found, structural search and inline values have no grammar, the pack is said once per set
//! (`ParserSet::said`), and nothing panics or waits. The set is the call's own, so this file needs no process of its own
//! for it any more.
//!
//! test-pattern: pure (D).

use hrafn::chunk::{BUDGET, ParserSet, Unavailable, chunk_file};
use hrafn::{Lang, classify};

#[test]
fn a_pack_with_no_built_grammar_reads_as_text_and_is_said_once_per_set() {
    saman::entry(|b| {
        let set = ParserSet::text_only();
        let text = "pub fn alpha() {}\n\nfn beta() { alpha(); }\n";
        let (lang, _) = classify("a.rs", text.as_bytes());
        assert_eq!(lang, Lang::RUST);
        for _ in 0..2 {
            let (chunks, symbols) = chunk_file(b, &set, "a.rs", lang, false, text, BUDGET);
            assert!(!chunks.is_empty());
            assert!(symbols.is_empty(), "text has no symbols: {symbols:?}");
            assert!(chunks.iter().all(|c| c.symbol.is_none()));
        }
        assert!(hrafn::structural::language(&set, Lang::RUST).is_none());
        let said = set.said();
        let rust: Vec<_> = said.iter().filter(|(p, _)| p == "rust").collect();
        assert_eq!(rust.len(), 1, "{said:?}");
        assert!(matches!(rust[0].1, Unavailable::Grammar(_)), "{said:?}");
        // Lisp is a pack like the others: no grammar, no symbols
        let (_, symbols) = chunk_file(
            b,
            &set,
            "a.el",
            Lang::parse("elisp"),
            false,
            "(defun f () 1)\n",
            BUDGET,
        );
        assert!(symbols.is_empty(), "{symbols:?}");
        assert!(set.said().iter().any(|(p, _)| p == "elisp"));
        // another set says it again: what is said is the set's, not the process's
        let other = ParserSet::text_only();
        chunk_file(b, &other, "a.rs", lang, false, text, BUDGET);
        assert!(other.said().iter().any(|(p, _)| p == "rust"));
    })
    .unwrap();
}

/// The row of the Hrafn state design: a pack's reason is said once for each set, whatever the number of calls, and the
/// doctor's list (`unavailable`) names it once too. Many calls of one set never add a second line, a set that was not
/// asked says nothing, and a third set says it for itself.
#[test]
fn unavailable_is_said_once_per_set() {
    saman::entry(|b2| {
        let text = "pub fn alpha() {}\n";
        let (a, b, untouched) = (
            ParserSet::text_only(),
            ParserSet::text_only(),
            ParserSet::text_only(),
        );
        for _ in 0..5 {
            chunk_file(b2, &a, "a.rs", Lang::RUST, false, text, BUDGET);
        }
        chunk_file(b2, &b, "a.rs", Lang::RUST, false, text, BUDGET);
        let once = |set: &ParserSet| set.said().into_iter().filter(|(p, _)| p == "rust").count();
        assert_eq!((once(&a), once(&b), once(&untouched)), (1, 1, 0));
        // what the doctor lists is the set's grammars, once for the pack, said or not
        for set in [&a, &b, &untouched] {
            let listed = set
                .unavailable(b2)
                .into_iter()
                .filter(|(p, w)| p == "rust" && matches!(w, Unavailable::Grammar(_)))
                .count();
            assert_eq!(listed, 1);
        }
    })
    .unwrap();
}
