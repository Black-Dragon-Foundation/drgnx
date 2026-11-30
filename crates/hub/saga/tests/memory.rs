//! A memory's mirror: files parsed into fields and rendered back as the same bytes, and the short index, rules first,
//! within the cap a harness loads.
//! test-pattern: A (pure functions over fixture text).

use saga::memory::{
    Front, IndexCap, IndexLine, Rank, parse_memory, render_memory, render_memory_index,
};

const FEEDBACK: &str = include_str!("fixtures/memory-feedback.md");
const PLAIN: &str = include_str!("fixtures/memory-plain.md");

#[test]
fn every_memory_fixture_renders_byte_identical() {
    for (name, text) in [("memory-feedback.md", FEEDBACK), ("memory-plain.md", PLAIN)] {
        let m = parse_memory(text, name).expect(name);
        assert_eq!(render_memory(&m), text, "{name}");
    }
    let m = parse_memory(FEEDBACK, "f").unwrap();
    assert_eq!(m.name, "merge-after-green");
    assert_eq!(m.mem_type, "feedback");
    assert!(m.description.starts_with("Fast-forward main"));
    assert!(m.body.contains("[[no-ci-yet]]"));
    let p = parse_memory(PLAIN, "p").unwrap();
    assert_eq!(
        p.description,
        "The desktop builds and tests; the laptop never does"
    );
    assert!(matches!(p.front[1], Front::Description(_)));
}

#[test]
fn a_changed_description_is_written_as_it_is_now() {
    let mut m = parse_memory(FEEDBACK, "f").unwrap();
    m.description = "A new \"quoted\" line".into();
    let text = render_memory(&m);
    assert!(
        text.contains("description: \"A new \\\"quoted\\\" line\"\n"),
        "{text}"
    );
    assert_eq!(parse_memory(&text, "f").unwrap().description, m.description);
}

#[test]
fn a_memory_file_without_frontmatter_is_a_problem_naming_it() {
    let problems = parse_memory("just text\n", "kb/memory/x.md").unwrap_err();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].file, "kb/memory/x.md");
    assert!(problems[0].message.contains("front matter"));
    let bad_type = "---\nname: a\ndescription: d\nmetadata:\n  type: wibble\n---\nbody\n";
    let problems = parse_memory(bad_type, "y.md").unwrap_err();
    assert!(problems[0].message.contains("wibble"), "{problems:?}");
}

fn line(name: &str, rank: Rank, section: &str, at: f64) -> IndexLine {
    IndexLine {
        name: name.into(),
        description: format!("about {name}"),
        rank,
        section: section.into(),
        at,
    }
}

#[test]
fn the_index_puts_rules_first_then_recency() {
    let lines = [
        line("old-fact", Rank::Fact, "Product", 1.0),
        line("new-fact", Rank::Fact, "Product", 9.0),
        line("a-rule", Rank::Rule, "Rules", 2.0),
        line("newer-rule", Rank::Rule, "Rules", 5.0),
    ];
    let text = render_memory_index(&lines, IndexCap::default());
    let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} in {text}"));
    assert!(at("[newer-rule]") < at("[a-rule]"), "{text}");
    assert!(
        at("[a-rule]") < at("[new-fact]"),
        "rules before facts: {text}"
    );
    assert!(
        at("[new-fact]") < at("[old-fact]"),
        "newest fact first: {text}"
    );
    assert!(text.contains("- [a-rule](a-rule.md) — about a-rule\n"));
}

#[test]
fn an_index_over_the_cap_drops_facts_never_rules_and_says_so() {
    let mut lines = vec![line("only-rule", Rank::Rule, "Rules", 1.0)];
    for i in 0..30 {
        lines.push(line(
            &format!("fact-{i:02}"),
            Rank::Fact,
            "Product",
            f64::from(i),
        ));
    }
    let cap = IndexCap {
        lines: 12,
        bytes: 25_600,
    };
    let text = render_memory_index(&lines, cap);
    assert!(text.lines().count() <= cap.lines, "{text}");
    assert!(text.contains("[only-rule]"), "a rule is never dropped");
    assert!(text.contains("[fact-29]"), "the newest fact stays: {text}");
    assert!(!text.contains("[fact-00]"), "the oldest fact goes: {text}");
    assert!(text.contains(" more facts are not listed here"), "{text}");
    // under the cap nothing is dropped and nothing is said
    let all = render_memory_index(&lines, IndexCap::default());
    assert!(all.contains("[fact-00]") && !all.contains("not listed"));
}
