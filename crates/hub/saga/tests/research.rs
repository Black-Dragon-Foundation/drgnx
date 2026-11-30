//! A research's mirror: a file parsed into its text, its numbered sources and its claims, and rendered back as the
//! same bytes.
//! test-pattern: A (pure functions over fixture text).

use saga::research::{cite_links, parse_research, render_research};

const A: &str = include_str!("fixtures/research-a.md");
const SURVEY: &str = include_str!("fixtures/research-survey.md");

#[test]
fn a_research_fixture_renders_byte_identical() {
    for (name, text) in [("research-a.md", A), ("research-survey.md", SURVEY)] {
        let r = parse_research(text, name).expect(name);
        assert_eq!(render_research(&r), text, "{name}");
    }
    // a file that ends right after its last source keeps no newline it never had
    let no_eol = "# T\n\n## Sources\n\n- S1 https://example.org/a";
    let r = parse_research(no_eol, "t").unwrap();
    assert_eq!(render_research(&r), no_eol);
    // a file with no sources list is all head
    let none = "# T\n\ntext\n";
    let r = parse_research(none, "t").unwrap();
    assert!(r.sources.is_empty());
    assert_eq!(render_research(&r), none);
}

#[test]
fn the_survey_fixture_parses_41_sources() {
    let r = parse_research(SURVEY, "survey").unwrap();
    assert_eq!(r.sources.len(), 41);
    assert_eq!(r.sources[40].n, 41);
    assert_eq!(r.sources[0].rest, "https://example.org/source-1");
}

#[test]
fn numbered_claims_with_citations_are_claims_and_the_rest_stays_text() {
    let r = parse_research(A, "a").unwrap();
    assert_eq!(r.title, "Memory systems for coding agents: a short survey");
    assert_eq!(r.claims.len(), 2, "{:?}", r.claims);
    assert_eq!(r.claims[0].number, 1);
    assert_eq!(r.claims[0].cites, [1, 2]);
    assert_eq!(
        r.claims[0].text,
        "**Keep memory small and scoped**. Retrieve it on demand, in layers: index hits first, then the whole memory."
    );
    assert_eq!(r.claims[1].cites, [3]);
    assert!(r.tail.contains("Closing note"));
    assert!(r.head.contains("An uncited point stays in the text."));
}

#[test]
fn a_file_without_a_title_is_a_problem_naming_it() {
    let problems = parse_research("no heading\n", "docs/research/x.md").unwrap_err();
    assert_eq!(problems[0].file, "docs/research/x.md");
}

#[test]
fn a_citation_becomes_a_link_to_the_source_anchor() {
    assert_eq!(
        cite_links("See [S34] and [S3](x) and [Sx].", "r.md"),
        "See [S34](r.md#s34) and [S3](x) and [Sx]."
    );
}
