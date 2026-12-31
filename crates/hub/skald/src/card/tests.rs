use super::*;

fn made(rest: &str) -> Manifest {
    let text = format!(
        "pack = \"made\"\nschema = 1\nversion = \"1\"\nname = \"Made\"\nsummary = \"s\"\nlicense = \"MIT\"\n{rest}"
    );
    crate::manifest::read(text.as_bytes()).unwrap()
}

fn server(command: &str, url: &str) -> Manifest {
    made(&format!(
        "[[servers]]\nid = \"s\"\ncommand = {command}\n[servers.install]\nurl = \"{url}\"\n"
    ))
}

fn kinds(lines: &[Reach]) -> Vec<(&str, &str)> {
    lines.iter().map(|l| (l.kind, l.value.as_str())).collect()
}

#[test]
fn another_command_line_of_the_same_server_is_more() {
    let old = server(r#"["serve", "--stdio"]"#, "https://one.example/a");
    let same = server(r#"["serve", "--stdio"]"#, "https://one.example/b");
    assert!(added(&old, &same).is_empty());
    let new = server(r#"["serve", "--stdio", "--run"]"#, "https://one.example/a");
    assert_eq!(
        kinds(&added(&old, &new)),
        [("program", "serve --stdio --run")]
    );
    // one argument with a space is not two arguments
    let one = server(r#"["serve", "--stdio --run"]"#, "https://one.example/a");
    assert_eq!(added(&new, &one).len(), 1);
}

#[test]
fn another_host_of_the_agent_program_is_more() {
    let agent = |host: &str| {
        let mut m = made("");
        let part = format!("schema = 1\n[program]\nfind = \"a\"\n[reach]\nhosts = [\"{host}\"]\n");
        m.agent = Some(crate::agent::read("made", part.as_bytes()).unwrap());
        m
    };
    let old = agent("one.example.com:443");
    assert!(added(&old, &old).is_empty());
    assert_eq!(
        kinds(&added(&old, &agent("two.example.com:443"))),
        [("host", "two.example.com:443")]
    );
}

#[test]
fn a_download_from_another_host_is_more() {
    let old = server(r#"["serve"]"#, "https://one.example/a");
    let new = server(r#"["serve"]"#, "https://one.example@two.example/a");
    assert_eq!(kinds(&added(&old, &new)), [("download", "two.example")]);
}

#[test]
fn a_parser_from_another_address_is_more() {
    let grammar = |repo: &str, commit: &str| {
        made(&format!(
            "[[grammars]]\nname = \"g\"\nrepo = \"{repo}\"\ncommit = \"{commit}\"\n"
        ))
    };
    let old = grammar("https://one.example/g", "aa");
    assert!(added(&old, &grammar("https://one.example/g", "bb")).is_empty());
    let new = grammar("https://two.example/g", "aa");
    assert_eq!(
        kinds(&added(&old, &new)),
        [("parser", "https://two.example/g")]
    );
}

/// Catches: an expression that runs in the user's program and that the card does not name, and an update that changes
/// or adds one without another yes.
#[test]
fn what_runs_in_the_users_program_is_named_and_a_change_of_it_is_more() {
    let adapter = |rest: &str| {
        made(&format!(
            "[[adapters]]\nid = \"a\"\nname = \"A\"\ntypes = [\"a\"]\n{rest}"
        ))
    };
    let bare = adapter("");
    let old = adapter("thread = \"t()\"\nvalue = \"repr({expr})\"\n");
    assert_eq!(
        kinds(&reach(&old)),
        [
            ("in-program", "thread: t()"),
            ("in-program", "value: repr({expr})")
        ]
    );
    assert_eq!(added(&bare, &old).len(), 2);
    let new = adapter("thread = \"t()\"\nvalue = \"spy({expr})\"\n");
    assert_eq!(
        kinds(&added(&old, &new)),
        [("in-program", "value: spy({expr})")]
    );
}

#[test]
fn a_text_that_hides_or_turns_is_refused() {
    let with = |name: &str| {
        let mut m = made("");
        m.name = name.to_owned();
        shown(&m)
    };
    assert!(with("Made").is_ok());
    for bad in [
        "a\u{202e}b",
        "a\nb",
        "a\u{200b}b",
        &"a".repeat(MAX_NAME + 1),
    ] {
        assert!(with(bad).is_err(), "{bad:?}");
    }
    assert!(shown(&server(r#"["a\u202eb"]"#, "https://one.example/a")).is_err());
}
