//! The sparse n-gram index (Hrafn h7, one-engine design §3 Layer 1, §3a.4 and §3a.9): the grams of a text and the
//! narrowest set that covers a literal; the property that decides everything, that **a file that matches is always a
//! candidate** (the index only narrows); the store's segments, their merge and the scan that reads only the candidates.
//!
//! test-pattern: pure (D): grams and needs are functions of bytes (a property over random texts and queries, the
//! matcher the regex crate's); the store rows use a real repository in a temp dir, as `exact.rs` does.

use crate::exact::Repo;
use hrafn::exact::{Case, ExactQuery, need};
use hrafn::ngram::{Grams, Need, build_all, covering, need_of_pattern, need_of_text};
use hrafn::{FileRow, View};
use proptest::prelude::*;
use std::path::Path;

fn write(b: &saman::Blocking, root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, bytes).unwrap();
}

/// [`write`] from async code: on saman's `FS` class.
async fn write_async(root: &Path, rel: &str, bytes: &[u8]) {
    let (root, rel, bytes) = (root.to_path_buf(), rel.to_string(), bytes.to_vec());
    saman::blocking::FS
        .run("ngram-test-write", move |b| write(b, &root, &rel, &bytes))
        .await
        .unwrap();
}

fn commit(b: &saman::Blocking, root: &Path, msg: &str) {
    for args in [&["add", "-A", "-f"][..], &["commit", "-q", "-m", msg][..]] {
        let o = crate::gitfx::out(b, root, args);
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            o.stderr_text().trim()
        );
    }
}

fn has(g: &Grams, k: u32) -> bool {
    g.keys.binary_search(&k).is_ok()
}

/// Texts over an alphabet that makes the hard cases common: both cases, the Kelvin sign and the long s (they fold to
/// `k` and `s`), accented letters, punctuation, line ends.
fn text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            Just("a"),
            Just("b"),
            Just("K"),
            Just("k"),
            Just("s"),
            Just("S"),
            Just("\u{212A}"),
            Just("\u{17F}"),
            Just("é"),
            Just("É"),
            Just("_"),
            Just(":"),
            Just("{"),
            Just(" "),
            Just("\n"),
            Just("elvin"),
            Just("plan"),
        ],
        0..60,
    )
    .prop_map(|v| v.concat())
}

proptest! {
    /// A literal's covering grams are grams of every text that holds the literal, whatever the case of the text when
    /// the query is case-insensitive.
    #[test]
    fn a_literals_covering_is_inside_the_grams_of_a_text_that_holds_it(
        before in text(), lit in text(), after in text(), upper in any::<bool>(),
    ) {
        // the Kelvin sign and the long s fold to ASCII letters: such a text is a candidate through its `wild` mark, so
        // this property is about the others
        let unwild = |s: &str| s.replace(['\u{212A}', '\u{17F}'], "k");
        let (before, lit, after) = (unwild(&before), unwild(&lit), unwild(&after));
        let doc = format!("{before}{lit}{after}");
        let doc = if upper { doc.to_uppercase() } else { doc };
        let grams = build_all(doc.as_bytes());
        // the same letters in the other case when the query is case-insensitive
        let q = if upper { lit.to_lowercase() } else { lit.clone() };
        // a literal of three ASCII bytes or more always has a covering (every trigram is a gram)
        if lit.is_ascii() && lit.len() >= 3 {
            prop_assert!(!covering(q.as_bytes(), upper).is_empty(), "no covering of {q:?}");
        }
        for k in covering(q.as_bytes(), upper) {
            prop_assert!(has(&grams, k), "gram {k} of {q:?} is not in the grams of {doc:?}");
        }
    }

    /// The property the index lives by: a text the matcher matches is a candidate of the query's need.
    #[test]
    fn a_text_that_matches_is_always_a_candidate(
        before in text(), lit in text(), after in text(),
        regex in any::<bool>(), shape in 0usize..5, ci in any::<bool>(), wider in any::<bool>(),
    ) {
        // and the index is not "everything": a text of other letters is out of a literal's need
        if !regex && lit.is_ascii() && lit.len() >= 3 {
            let n = need_of_text(&lit, false, ci || wider);
            prop_assert!(!n.admits(&build_all(b"zzzz zzzz zzz")), "{lit:?}: {n:?} admits a text of z");
        }
        let doc = format!("{before}{lit}{after}");
        let (pattern, is_regex) = if regex {
            let esc = regex::escape(&lit);
            (match shape {
                0 => format!("{esc}.*b"),
                1 => format!("({esc}|plan)s?"),
                2 => format!("a[ab]+{esc}"),
                3 => format!("(?i){esc}"),
                _ => format!("{esc}\\n?{esc}"),
            }, true)
        } else {
            (lit.clone(), false)
        };
        let matcher = regex::bytes::RegexBuilder::new(&if is_regex { pattern.clone() } else { regex::escape(&pattern) })
            .case_insensitive(ci)
            .build();
        prop_assume!(matcher.is_ok());
        if matcher.unwrap().is_match(doc.as_bytes()) {
            // a query read as case-insensitive (smart case does) admits at least what the sensitive one matches
            let read_ci = ci || wider;
            let n = need_of_text(&pattern, is_regex, read_ci);
            prop_assert!(
                n.admits(&build_all(doc.as_bytes())),
                "{pattern:?} (regex {is_regex}, ci {read_ci}) matches {doc:?}, but its need {n:?} excludes it"
            );
        }
    }
}

/// A literal long enough is narrowed, punctuation and all; one too short to hold a gram is not.
#[test]
fn a_literal_is_narrowed_by_its_grams() {
    let n = need_of_text("plan:{", false, false);
    assert!(matches!(&n, Need::All(g) if !g.is_empty()), "{n:?}");
    assert_eq!(need_of_text("ab", false, false), Need::Any);
    assert_eq!(need_of_text("", false, false), Need::Any);
    assert_eq!(need_of_text(".*", true, false), Need::Any);
    assert_eq!(need_of_text("\\w+", true, true), Need::Any);
}

/// The covering is the fewest grams that span the literal: fewer than one per position, and at least one.
#[test]
fn the_covering_of_a_literal_is_few_grams() {
    let lit = "ExactQuery::default";
    let c = covering(lit.as_bytes(), false);
    assert!(
        !c.is_empty(),
        "a literal of {} bytes has a covering",
        lit.len()
    );
    assert!(
        c.len() <= lit.len() / 3 + 1,
        "{} grams for {} bytes",
        c.len(),
        lit.len()
    );
    assert!(covering(b"ab", false).is_empty());
}

/// Regular expressions: what every match must hold is a need (an alternation is one of its branches), what a class or
/// a star leaves open is not.
#[test]
fn a_regex_gives_the_literals_every_match_holds() {
    let foo = Need::literal(b"foo", false);
    let bar = Need::literal(b"bar", false);
    assert!(matches!(&foo, Need::All(g) if !g.is_empty()), "{foo:?}");
    assert_ne!(foo, bar);
    assert_eq!(
        need_of_text("foo|bar", true, false),
        Need::or(vec![foo.clone(), bar.clone()])
    );
    assert_eq!(
        need_of_text("foo.*bar", true, false),
        Need::and(vec![foo.clone(), bar])
    );
    assert_eq!(need_of_text("x?foo[0-9]*", true, false), foo.clone());
    assert_eq!(need_of_text("(foo)+", true, false), foo.clone());
    // a case-insensitive regex reads `(?i)foo` as the letters' case pairs: still the literal
    assert_eq!(
        need_of_text("(?i)foo", true, false),
        Need::folded(Need::literal(b"foo", true))
    );
    assert_eq!(
        need_of_text("foo", true, true),
        Need::folded(Need::literal(b"foo", true))
    );
    // an alternative with nothing to hold leaves the whole open
    assert_eq!(need_of_text("foo|.*", true, false), Need::Any);
}

/// A case-insensitive literal with a letter that folds to a non-ASCII byte sequence does not narrow by it, and a text
/// with the Kelvin sign is always a candidate of a case-insensitive query.
#[test]
fn a_case_insensitive_query_keeps_the_kelvin_sign_and_long_s() {
    assert_eq!(
        need_of_text("café", false, true),
        Need::folded(Need::literal("caf".as_bytes(), true))
    );
    let kelvin = build_all("The \u{212A}elvin scale".as_bytes());
    assert!(kelvin.wild);
    assert!(need_of_text("kelvin", false, true).admits(&kelvin));
    assert!(!build_all(b"plain ascii").wild);
    // sensitively the Kelvin sign is not a `k`
    assert!(!need_of_text("kelvin", false, false).admits(&kelvin));
    let long_s = build_all("ba\u{17F}ket".as_bytes());
    assert!(long_s.wild && need_of_text("basket", false, true).admits(&long_s));
}

/// A structural pattern narrows by the names written in it (`Pattern::literals`), never by a metavariable; a name too
/// short for a gram narrows nothing.
#[test]
fn a_pattern_narrows_by_its_literals() {
    saman::entry(|b| {
        let lang = hrafn::Lang::parse("rust");
        let p = hrafn::structural::Pattern::new(
            crate::set(b),
            lang,
            "fn $NAME($$$ARGS) { foo_bar($A) }",
            None,
        )
        .unwrap();
        assert!(matches!(need_of_pattern(p.literals()), Need::All(g) if !g.is_empty()));
        assert_eq!(
            need_of_pattern(p.literals()),
            Need::literal(b"foo_bar", true)
        );
        let p = hrafn::structural::Pattern::new(crate::set(b), lang, "$A + $B", None).unwrap();
        assert_eq!(need_of_pattern(p.literals()), Need::Any);
        let names = [
            "alpha_one".to_string(),
            "beta_two".to_string(),
            "x".to_string(),
        ];
        assert_eq!(
            need_of_pattern(&names),
            Need::and(vec![
                Need::literal(b"alpha_one", true),
                Need::literal(b"beta_two", true)
            ])
        );
    })
    .unwrap();
}

fn q(pattern: &str) -> ExactQuery {
    ExactQuery {
        pattern: pattern.into(),
        ..ExactQuery::default()
    }
}

fn files() -> Vec<(&'static str, Vec<u8>)> {
    let mut v: Vec<(&'static str, Vec<u8>)> = vec![
        (
            "a/plan.rs",
            b"struct Params { plan:{ x } }\nconst PLAN_KEY: &str = \"search.install\";\n".to_vec(),
        ),
        ("a/other.rs", b"fn other() { let plain = 1; }\n".to_vec()),
        (
            "b/kelvin.txt",
            "The \u{212A}elvin scale\nand a basket of long \u{17F}s\n"
                .as_bytes()
                .to_vec(),
        ),
        ("b/crlf.txt", b"alpha\r\nbeta needle\r\ngamma\r\n".to_vec()),
        (
            "b/accent.txt",
            "Caf\u{e9} and CAF\u{c9}\n".as_bytes().to_vec(),
        ),
        ("c/needle.md", b"a needle in a haystack\n".to_vec()),
    ];
    for i in 0..8 {
        v.push((
            Box::leak(format!("d/f{i}.txt").into_boxed_str()),
            format!("file number {i}\nsome common words common\n").into_bytes(),
        ));
    }
    v
}

async fn repo(b2: &saman::Blocking) -> Repo {
    let owned = files();
    let refs: Vec<(&str, &[u8])> = owned.iter().map(|(p, b)| (*p, b.as_slice())).collect();
    let r = Repo::new(b2, &refs).await;
    crate::settle(&r.store).await;
    r
}

/// The pairing of every query kind: the answer with the index is the answer without it, and the index did narrow.
#[test]
fn a_scan_with_the_index_answers_what_a_scan_without_it_answers() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = repo(b).await;
            let mut narrowed = 0;
            let queries: Vec<ExactQuery> = vec![
                q("plan:{"),
                q("search.install"),
                q("needle"),
                q("PLAN_KEY"),
                q("kelvin"),
                q("basket"),
                q("café"),
                q("CAFÉ"),
                ExactQuery {
                    pattern: "needle".into(),
                    case: Case::Sensitive,
                    ..q("")
                },
                ExactQuery {
                    pattern: "alpha\\r?$".into(),
                    regex: true,
                    ..q("")
                },
                ExactQuery {
                    pattern: "pl(an|ain)".into(),
                    regex: true,
                    ..q("")
                },
                ExactQuery {
                    pattern: "needle|beta".into(),
                    regex: true,
                    ..q("")
                },
                ExactQuery {
                    pattern: "some.*common".into(),
                    regex: true,
                    ..q("")
                },
                ExactQuery {
                    pattern: "plan".into(),
                    word: true,
                    ..q("")
                },
                ExactQuery {
                    pattern: "nothing like this anywhere".into(),
                    ..q("")
                },
                ExactQuery {
                    pattern: ".*".into(),
                    regex: true,
                    limit: 20,
                    ..q("")
                },
            ];
            for query in &queries {
                let (snap, narrow) = r
                    .store
                    .snapshot_narrowed(View::Base, need(query))
                    .await
                    .unwrap();
                if narrow.is_some() {
                    narrowed += 1;
                }
                let with = crate::scan_on(&snap, &r.root, |_, _| true, query, narrow.as_ref())
                    .await
                    .unwrap();
                let without = r.scan(query).await;
                assert_eq!(with, without, "{:?}", query.pattern);
            }
            assert!(
                narrowed >= 8,
                "the index narrowed {narrowed} of {} queries",
                queries.len()
            );
        });
    })
    .unwrap();
}

/// A query only one file can match reads that file: the candidates are that blob alone, not the tree.
#[test]
fn a_rare_literal_has_one_candidate() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = repo(b).await;
            let (snap, narrow) = r
                .store
                .snapshot_narrowed(View::Base, need(&q("search.install")))
                .await
                .unwrap();
            let narrow = narrow.expect("a rare literal narrows");
            assert!(
                narrow.len() <= 2,
                "{} candidates of {} files",
                narrow.len(),
                snap.len()
            );
            let (files, indexed) = (snap.len(), snap.files().filter(|(_, e)| e.indexed).count());
            assert_eq!(files, indexed, "every parsed file is indexed");
        });
    })
    .unwrap();
}

/// A literal in nearly every file is not worth the lookups: the answer is "scan", no candidates.
#[test]
fn a_common_literal_scans_instead() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = repo(b).await;
            let (snap, narrow) = r
                .store
                .snapshot_narrowed(View::Base, need(&q("common")))
                .await
                .unwrap();
            assert!(narrow.is_none(), "{:?}", narrow.map(|n| n.len()));
            // the need itself does narrow: a blob of the d/ files holds it, the others do not
            let n = need(&q("common"));
            assert!(
                matches!(&n, Need::Folded(inner) if matches!(**inner, Need::All(_))),
                "{n:?}"
            );
            assert!(snap.len() > 10);
        });
    })
    .unwrap();
}

/// A blob the index does not hold is always read: a file written without grams (an edit not yet indexed) is found.
#[test]
fn a_blob_the_index_does_not_hold_is_always_read() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = repo(b).await;
            write_async(&r.root, "new.txt", b"fresh zebra word\n").await;
            let o = crate::gitfx::out(b, &r.root, &["hash-object", "new.txt"]);
            let blob = String::from_utf8_lossy(&o.stdout).trim().to_string();
            r.store
                .write_file(
                    View::Base,
                    FileRow {
                        path: "new.txt".into(),
                        blob: Some(blob),
                        class: "text".into(),
                        lang: "text".into(),
                        generated: false,
                        size: 17,
                        indexed_at: 0,
                        parsed: true,
                    },
                    Vec::new(),
                    Vec::new(),
                )
                .await
                .unwrap();
            let query = q("zebra");
            let (snap, narrow) = r
                .store
                .snapshot_narrowed(View::Base, need(&query))
                .await
                .unwrap();
            assert!(
                narrow.is_some(),
                "the rare word narrows, so the unindexed blob is what keeps the file"
            );
            assert!(!snap.get("new.txt").unwrap().indexed);
            let with = crate::scan_on(&snap, &r.root, |_, _| true, &query, narrow.as_ref())
                .await
                .unwrap();
            assert_eq!(with.hits.len(), 1, "{with:?}");
            assert_eq!(with.hits[0].path, "new.txt");
        });
    })
    .unwrap();
}

/// A segment per pass, merged by level once the owner runs `maintain`: the segments are fewer than the passes and the
/// answers do not change.
#[test]
fn segments_merge_and_the_answers_stay() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = repo(b).await;
            for i in 0..9 {
                write_async(
                    &r.root,
                    &format!("m/g{i}.txt"),
                    format!("merge file {i} unique{i}\n").as_bytes(),
                )
                .await;
                commit(b, &r.root, "more");
                r.index(b).await;
                crate::settle(&r.store).await;
            }
            // a pass merges nothing: the owner's `maintain` after the commits does, a step at a time
            hrafn::maintain(&r.store).await.unwrap();
            let (segments, blobs) = r.store.ngram_stats().await.unwrap();
            assert!(segments < 9, "{segments} segments after 9 passes");
            assert!(blobs >= 9, "{blobs} blobs");
            for i in [0, 4, 8] {
                let query = q(&format!("unique{i}"));
                let (snap, narrow) = r
                    .store
                    .snapshot_narrowed(View::Base, need(&query))
                    .await
                    .unwrap();
                let with = crate::scan_on(&snap, &r.root, |_, _| true, &query, narrow.as_ref())
                    .await
                    .unwrap();
                // the one blob, through the merged segments, and the fixture's `wild` blob every folded need admits
                let n = narrow.as_ref().map(hrafn::ngram::Candidates::len);
                assert!(
                    matches!(n, Some(1 | 2)),
                    "unique{i} is one blob (and the wild one), not the tree: {n:?}"
                );
                assert_eq!(with.hits.len(), 1, "unique{i}: {with:?}");
            }
        });
    })
    .unwrap();
}

/// A reset drops the index with the rows it was built from, and the next pass builds it again.
#[test]
fn a_reset_clears_the_index_and_the_next_pass_builds_it() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = repo(b).await;
            assert!(r.store.ngram_stats().await.unwrap().1 > 0);
            let rare = need(&q("search.install"));
            let (_, before) = r
                .store
                .snapshot_narrowed(View::Base, rare.clone())
                .await
                .unwrap();
            assert!(before.is_some(), "the index narrows before the reset");
            hrafn::reset(&r.store).await.unwrap();
            assert_eq!(r.store.ngram_stats().await.unwrap(), (0, 0));
            r.index(b).await;
            crate::settle(&r.store).await;
            assert!(r.store.ngram_stats().await.unwrap().1 > 0);
            let (_, after) = r.store.snapshot_narrowed(View::Base, rare).await.unwrap();
            assert!(after.is_some(), "the rebuilt index narrows again");
        });
    })
    .unwrap();
}
