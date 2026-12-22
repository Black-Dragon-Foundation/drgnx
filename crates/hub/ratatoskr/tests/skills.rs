//! The eight process skills (`agents_kit::process`): small, in the open skill format, free of a person's paths, and they
//! name only tools the process tier serves.
//!
//! test-pattern: pure (A). Texts built into the binary in, a list of problems out.

use ratatoskr::agents_kit::process::{EXTRAS, MAX_BYTES, PROCESS, problems};

#[test]
fn each_skill_is_under_20000_bytes_and_its_description_starts_use_when() {
    assert_eq!(PROCESS.len(), 8);
    for t in PROCESS {
        assert!(
            t.source.len() <= MAX_BYTES,
            "{}: {} bytes",
            t.name,
            t.source.len()
        );
        assert!(t.description().starts_with("Use when"), "{}", t.name);
    }
    // a fixture of 25 kB is refused, with its size named
    let big = format!(
        "---\nname: drgnx-big\ndescription: Use when a skill is big\n---\n{}",
        "x".repeat(25_000)
    );
    let found = problems("drgnx-big", &big);
    assert!(found.iter().any(|p| p.contains("bytes, over")), "{found:?}");
}

#[test]
fn each_skill_name_matches_its_folder_and_the_open_format() {
    for t in PROCESS {
        let found = problems(t.name, t.source);
        assert!(found.is_empty(), "{found:?}");
    }
    // a name that is not the folder's, and one that is not of the open format
    let wrong = "---\nname: other\ndescription: Use when x\n---\n";
    assert!(!problems("drgnx-x", wrong).is_empty());
    let upper = "---\nname: Drgnx_X\ndescription: Use when x\n---\n";
    assert!(!problems("Drgnx_X", upper).is_empty());
}

#[test]
fn no_skill_names_a_personal_path() {
    let all = PROCESS
        .iter()
        .map(|t| (t.name, t.source))
        .chain(EXTRAS.iter().map(|(n, _, s)| (*n, *s)));
    for (name, source) in all {
        for bad in ["/home/", "/Users/", "~/", "black-dragon", "@gmail"] {
            assert!(!source.contains(bad), "{name} names {bad}");
        }
    }
    // the path is made here, so this file names none
    let leaky = format!(
        "---\nname: drgnx-x\ndescription: Use when x\n---\nsee {}{}notes\n",
        "/ho", "me/x/"
    );
    assert!(!problems("drgnx-x", &leaky).is_empty());
}

/// The text between the backticks of SOURCE, in order.
fn backticked(source: &str) -> impl Iterator<Item = &str> {
    source
        .split('`')
        .enumerate()
        .filter_map(|(i, p)| (i % 2 == 1).then_some(p))
}

#[test]
fn each_skill_names_only_ops_the_process_tier_serves() {
    let process = verk::surface::Surface::of(&verk::surface::Caller::bound(
        verk::ToolTier::Process,
        false,
    ));
    let all = PROCESS
        .iter()
        .map(|t| (t.name, t.source))
        .chain(EXTRAS.iter().map(|(n, _, s)| (*n, *s)));
    for (name, source) in all {
        // a call is `TOOL op=OP`, with its args after it
        for part in backticked(source) {
            let Some((tool, rest)) = part.split_once(" op=") else {
                continue;
            };
            let op: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            // the ops of `tools` are its own (help, list, load)
            // the surface of a process bridge says whether it serves the call; a rare tool not loaded yet is served
            if let Err(e) = process.resolve(tool, &op)
                && e.why != verk::surface::Why::NotServedNow
            {
                panic!("{name} names `{part}`, the process tier does not serve it: {e}");
            }
        }
    }
}

#[test]
fn no_shipped_text_names_an_old_tool() {
    use ratatoskr::agents_kit::events::{ASK, BOOTSTRAP, CAPTURE_ASK};
    let old = verk::table::retired_names();
    let skills = PROCESS
        .iter()
        .map(|t| (t.name, t.source))
        .chain(EXTRAS.iter().map(|(n, _, s)| (*n, *s)));
    let texts = [
        ("BOOTSTRAP", BOOTSTRAP),
        ("CAPTURE_ASK", CAPTURE_ASK),
        ("ASK", ASK),
        (
            "agents/kit/search-and-read.md",
            include_str!("../../../../agents/kit/search-and-read.md"),
        ),
        (
            "agents/kit/knowledge.md",
            include_str!("../../../../agents/kit/knowledge.md"),
        ),
        ("ratatoskr --help", ratatoskr::cli::USAGE),
        (
            "ratatoskr card|task|decision… --help",
            ratatoskr::door_cli::USAGE,
        ),
    ];
    // every page of the user guide: shipped text that tells a person which tool an agent calls. The tool table (between
    // its two markers) is generated from the table of tools and names each op by its body, so it is not read.
    let guide: Vec<(String, String)> = saman::entry(|b| {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide");
        let mut pages: Vec<(String, String)> = Vec::new();
        for e in eitri::fs::read_dir(b, &dir).unwrap().flatten() {
            let path = e.path();
            if path.extension().is_some_and(|x| x == "md") {
                let text = eitri::fs::read_to_string(b, &path).unwrap();
                let text = match (
                    text.find("<!-- tool table -->"),
                    text.find("<!-- end tool table -->"),
                ) {
                    (Some(from), Some(to)) if from < to => {
                        format!("{}{}", &text[..from], &text[to..])
                    }
                    _ => text,
                };
                let name = format!("docs/guide/{}", path.file_name().unwrap().to_string_lossy());
                pages.push((name, text));
            }
        }
        pages.sort();
        pages
    })
    .unwrap();
    assert!(
        guide.len() >= 15,
        "the user guide's pages were not found: {}",
        guide.len()
    );
    let guide: Vec<(&str, &str)> = guide
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let mut hits: Vec<String> = Vec::new();
    for (name, source) in skills.chain(texts).chain(guide) {
        // a word after `op=` is an op that has its body's name (`work op=plan_write`), not an old tool
        let mut at = 0;
        for word in source.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            let start = source[at..].find(word).map_or(at, |i| at + i);
            at = start + word.len();
            if old.contains(word) && !source[..start].ends_with("op=") {
                hits.push(format!("{name}: {word}"));
            }
        }
        for server in [
            "mcp__drgnx-search__",
            "mcp__drgnx-code__",
            "mcp__drgnx-work__",
        ] {
            if source.contains(server) {
                hits.push(format!("{name}: {server}"));
            }
        }
    }
    assert!(hits.is_empty(), "{hits:#?}");
}
