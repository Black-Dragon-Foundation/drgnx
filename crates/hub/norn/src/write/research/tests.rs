//! The research writer's rules: sources are shared by locator, a changed hash is recorded, findings need a source and a
//! claim that stands alone.
//!
//! test-pattern: a schema-7 database in memory (`tracker::tests::Fx`), each write in its own committed tx.

use urdr::graph::Tx;

use super::*;
use crate::scope::testkit::guard;
use crate::tracker::tests::Fx;

fn as_<R>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, Refused>,
) -> Result<R, Refused> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:research"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

fn source(locator: &str, hash: Option<&str>) -> SourceFields {
    SourceFields {
        locator: locator.into(),
        title: None,
        authors: None,
        published: None,
        read_at: None,
        read_how: ReadHow::FirstHand,
        content_hash: hash.map(str::to_owned),
        licence: None,
    }
}

fn research(title: &str, urls: &[&str]) -> ResearchFields {
    ResearchFields {
        title: title.into(),
        question: Some("Why?".into()),
        method: None,
        head: format!("# {title}\n\n## Sources\n\n"),
        sources: urls
            .iter()
            .enumerate()
            .map(|(i, u)| SourceLine {
                n: u32::try_from(i + 1).unwrap(),
                rest: (*u).to_owned(),
                locator: locator_of(u),
            })
            .collect(),
        tail: String::new(),
        no_final_newline: false,
        scope: Scope::Org,
        path: None,
        for_ids: Vec::new(),
        asked_words: None,
        read_how: ReadHow::Extracted,
    }
}

#[test]
fn source_add_is_idempotent_on_the_locator() {
    let mut fx = Fx::new();
    let a = fx.agent("s");
    let one = as_(&mut fx, &a, |tx| {
        source_add(tx, source("https://example.org/paper", Some("h1")), &a)
    })
    .unwrap();
    assert!(one.created);
    let again = as_(&mut fx, &a, |tx| {
        source_add(tx, source("https://example.org/paper", Some("h1")), &a)
    })
    .unwrap();
    assert_eq!((again.id.as_str(), again.created), (one.id.as_str(), false));
    assert_eq!(again.hash_changed, None);
    // the same locator with another hash records the new hash and the change
    let changed = as_(&mut fx, &a, |tx| {
        source_add(tx, source("https://example.org/paper", Some("h2")), &a)
    })
    .unwrap();
    assert_eq!(changed.hash_changed, Some(("h1".into(), "h2".into())));
    let rec = source_read(&fx.c, &one.id).unwrap().unwrap();
    assert_eq!(rec.content_hash.as_deref(), Some("h2"));
    assert!(rec.hash_changed);
    let n: i64 =
        fx.c.query_row(
            "select count(*) from entity where kind = 'source'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn two_research_records_citing_one_url_share_one_source() {
    let mut fx = Fx::new();
    let a = fx.agent("s");
    let (r1, _) = as_(&mut fx, &a, |tx| {
        research_write(
            tx,
            research(
                "First study",
                &[
                    "https://example.org/shared a shared paper",
                    "https://example.org/one",
                ],
            ),
            &a,
        )
    })
    .unwrap();
    let (r2, _) = as_(&mut fx, &a, |tx| {
        research_write(
            tx,
            research(
                "Second study",
                &["https://example.org/shared the same paper again"],
            ),
            &a,
        )
    })
    .unwrap();
    assert_ne!(r1, r2);
    let n: i64 =
        fx.c.query_row(
            "select count(*) from entity where kind = 'source'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 2, "one shared url, one other");
    let first = research_read(&fx.c, &r1).unwrap().unwrap();
    let second = research_read(&fx.c, &r2).unwrap().unwrap();
    assert_eq!(first.source_ids[0], second.source_ids[0]);
}

#[test]
fn a_finding_cites_its_source_and_is_found_in_its_research() {
    let mut fx = Fx::new();
    let a = fx.agent("s");
    let (r, _) = as_(&mut fx, &a, |tx| {
        research_write(
            tx,
            research("Study", &["https://example.org/p a paper"]),
            &a,
        )
    })
    .unwrap();
    let src = research_read(&fx.c, &r).unwrap().unwrap().source_ids[0].clone();
    let f = FindingFields {
        claim: "Keyword search wins on exact names, and vectors win on descriptions.".into(),
        grade: Grade::FirstHand,
        evidence: vec![Evidence {
            source: src.clone(),
            at: Some("Fig. 4a".into()),
            quote: None,
        }],
        research: Some(r.clone()),
        number: Some(1),
        supports: Vec::new(),
        contradicts: Vec::new(),
        for_records: Vec::new(),
        read_how: ReadHow::FirstHand,
    };
    let id = as_(&mut fx, &a, |tx| finding_add(tx, f.clone(), &a, true)).unwrap();
    let rec = finding_read(&fx.c, &id).unwrap().unwrap();
    assert_eq!(rec.grade, Grade::FirstHand);
    assert_eq!(rec.research.as_deref(), Some(r.as_str()));
    // the same claim again changes it in place
    let again = as_(&mut fx, &a, |tx| finding_add(tx, f, &a, true)).unwrap();
    assert_eq!(again, id);
    assert_eq!(finding_list(&fx.c).unwrap().len(), 1);
    let cites: i64 =
        fx.c.query_row(
            "select count(*) from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
             where l.kind = 'cites' and s.id = ?1 and d.id = ?2 and l.tx_to = ?3",
            (&id, &src, urdr::graph::schema::SENTINEL),
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cites, 1);
}

#[test]
fn a_finding_that_leans_on_context_or_names_no_source_is_refused() {
    let mut fx = Fx::new();
    let a = fx.agent("s");
    let lean = FindingFields {
        claim: "as noted above, this holds".into(),
        grade: Grade::OurInference,
        evidence: Vec::new(),
        research: None,
        number: None,
        supports: Vec::new(),
        contradicts: Vec::new(),
        for_records: Vec::new(),
        read_how: ReadHow::FirstHand,
    };
    let got = as_(&mut fx, &a, |tx| finding_add(tx, lean.clone(), &a, true));
    assert!(got.unwrap_err().to_string().contains("as noted above"));
    let missing = FindingFields {
        claim: "Embeddings keyed by content hash re-embed only changed records.".into(),
        evidence: vec![Evidence {
            source: "source:nope".into(),
            at: None,
            quote: None,
        }],
        ..lean
    };
    let got = as_(&mut fx, &a, |tx| finding_add(tx, missing, &a, true));
    assert!(
        matches!(got, Err(Refused::BadTarget { what: "source", .. })),
        "{got:?}"
    );
}

#[test]
fn the_locator_of_a_sources_line_is_its_first_url() {
    assert_eq!(
        locator_of("https://a.org/x ; https://b.org/y (snippets)"),
        "https://a.org/x"
    );
    assert_eq!(
        locator_of("docs/research/a.md@abc123 local"),
        "docs/research/a.md@abc123"
    );
    assert_eq!(locator_of("the vendor's blog"), "the vendor's blog");
}

#[test]
fn a_researchs_title_is_the_entitys_and_the_data_keeps_no_copy() {
    let mut fx = Fx::new();
    let a = fx.agent("s");
    let (id, _) = as_(&mut fx, &a, |tx| {
        research_write(
            tx,
            research("Study", &["https://example.org/p a paper"]),
            &a,
        )
    })
    .unwrap();
    let (title, copies): (String, i64) =
        fx.c.query_row(
            "select title, (select count(*) from json_each(e.data) where key = 'title') from entity e where id = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((title.as_str(), copies), ("Study", 0));
    assert_eq!(
        research_read(&fx.c, &id).unwrap().unwrap().fields.title,
        "Study"
    );
}
