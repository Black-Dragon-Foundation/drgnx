//! The keys standard's conformance test: one engine, profiles read from `.toml` files, contexts as expressions, a
//! prefix that times out on the virtual clock (docs/develop/standards/keys.md).

use std::time::Duration;

use lykill::{KeyContext, KeyEvent, Keymap, Profiles, Resolution, Session, When, parse_chord};

const EMACS: &str = r#"schema = 1

[[bind]]
command = "find-file"
keys = "C-x C-f"

[[bind]]
command = "save-buffer"
keys = "C-x C-s"

[[bind]]
command = "forward-char"
keys = "C-f"

[[bind]]
command = "execute-command"
keys = "M-x"
"#;

const VSCODE: &str = r#"schema = 1

[[bind]]
command = "quick-open"
keys = "ctrl+p"

[[bind]]
command = "command-palette"
keys = "ctrl+shift+p"

[[bind]]
command = "command-palette"
keys = "f1"

[[bind]]
command = "keybindings"
keys = "ctrl+k ctrl+s"

[[bind]]
command = "rust-only"
keys = "ctrl+alt+r"
when = "language == rust && !readonly"
"#;

fn profiles(b: &saman::Blocking, sb: &raun::Sandbox) -> Profiles {
    let dir = sb.home().join("keys");
    eitri::fs::create_dir_all(b, &dir).expect("a dir");
    eitri::replace_file(b, &dir.join("emacs.toml"), EMACS.as_bytes()).expect("written");
    eitri::replace_file(b, &dir.join("vscode.toml"), VSCODE.as_bytes()).expect("written");
    let p = Profiles::load(b, &dir).expect("loads");
    assert!(p.problems.is_empty(), "{:?}", p.problems);
    p
}

fn chord(s: &str) -> Vec<KeyEvent> {
    parse_chord(s).expect("a chord")
}

#[test]
fn emacs_profile_resolves_c_x_c_f() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let p = profiles(b, &sb);
        assert_eq!(p.names(), ["emacs", "vscode"]);
        let k = Keymap::from_profile(p.get("emacs").expect("the profile"));
        let cx = KeyContext::new();
        assert_eq!(k.resolve(&chord("C-x"), &cx), Resolution::Prefix);
        assert_eq!(
            k.resolve(&chord("C-x C-f"), &cx),
            Resolution::Command("find-file".into())
        );
        assert_eq!(
            k.resolve(&chord("C-x C-s"), &cx),
            Resolution::Command("save-buffer".into())
        );
        assert_eq!(
            k.resolve(&chord("M-x"), &cx),
            Resolution::Command("execute-command".into())
        );
        assert_eq!(k.resolve(&chord("C-x C-z"), &cx), Resolution::None);
        assert_eq!(k.resolve(&chord("C-q"), &cx), Resolution::None);
        // the other spelling is the same keys
        assert_eq!(chord("ctrl+x ctrl+f"), chord("C-x C-f"));
        assert_eq!(chord("alt+x"), chord("M-x"));
    })
    .unwrap();
}

#[test]
fn vscode_profile_resolves_ctrl_p() {
    saman::entry(|b2| {
        let sb = raun::Sandbox::new();
        let p = profiles(b2, &sb);
        let k = Keymap::from_profile(p.get("vscode").expect("the profile"));
        let cx = KeyContext::new();
        assert_eq!(
            k.resolve(&chord("ctrl+p"), &cx),
            Resolution::Command("quick-open".into())
        );
        assert_eq!(
            k.resolve(&chord("ctrl+shift+p"), &cx),
            Resolution::Command("command-palette".into())
        );
        assert_eq!(
            k.resolve(&chord("f1"), &cx),
            Resolution::Command("command-palette".into())
        );
        assert_eq!(k.resolve(&chord("ctrl+k"), &cx), Resolution::Prefix);
        assert_eq!(
            k.resolve(&chord("ctrl+k ctrl+s"), &cx),
            Resolution::Command("keybindings".into())
        );
        // where the binding says: the design's example context
        let rust = KeyContext::new()
            .with("language", "rust")
            .with("view", "excerpts")
            .with_flag("readonly", false);
        assert_eq!(
            k.resolve(&chord("ctrl+alt+r"), &rust),
            Resolution::Command("rust-only".into())
        );
        let ro = rust.clone().with_flag("readonly", true);
        assert_eq!(k.resolve(&chord("ctrl+alt+r"), &ro), Resolution::None);
        assert_eq!(
            k.resolve(&chord("ctrl+alt+r"), &KeyContext::new()),
            Resolution::None
        );
        // the binding knows its file and line
        let b = k.bindings_of("quick-open");
        assert_eq!(b[0].source, Some(("vscode.toml".to_string(), 3)));
    })
    .unwrap();
}

#[test]
fn prefix_then_timeout_is_none() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let p = profiles(b, &sb);
        let k = Keymap::from_profile(p.get("emacs").expect("the profile"));
        let cx = KeyContext::new();
        let mut s = Session::new(Duration::from_secs(1));

        // the whole chord, inside the time: the command
        assert_eq!(s.feed(&k, KeyEvent::ctrl('x'), &cx), Resolution::Prefix);
        sb.advance(Duration::from_millis(900));
        assert!(!s.expire(), "not yet");
        assert_eq!(
            s.feed(&k, KeyEvent::ctrl('f'), &cx),
            Resolution::Command("find-file".into())
        );
        assert!(s.pending().is_empty());

        // the prefix waits too long: it is dropped, and the next key starts afresh
        assert_eq!(s.feed(&k, KeyEvent::ctrl('x'), &cx), Resolution::Prefix);
        sb.advance(Duration::from_secs(2));
        assert!(s.expire(), "the prefix timed out");
        assert!(s.pending().is_empty());
        assert_eq!(
            s.feed(&k, KeyEvent::ctrl('f'), &cx),
            Resolution::Command("forward-char".into())
        );

        // `feed` expires a stale prefix itself
        assert_eq!(s.feed(&k, KeyEvent::ctrl('x'), &cx), Resolution::Prefix);
        sb.advance(Duration::from_secs(5));
        assert_eq!(
            s.feed(&k, KeyEvent::ctrl('s'), &cx),
            Resolution::None,
            "C-s alone is bound to nothing here"
        );
    })
    .unwrap();
}

#[test]
fn a_later_binding_wins_and_a_command_beats_a_prefix() {
    let mut k = Keymap::new();
    k.bind("C-x C-f", "find-file", "").expect("binds");
    k.bind("C-x", "cut", "").expect("binds");
    let cx = KeyContext::new();
    assert_eq!(
        k.resolve(&chord("C-x"), &cx),
        Resolution::Command("cut".into())
    );
    k.bind("C-x", "other-cut", "").expect("binds");
    assert_eq!(
        k.resolve(&chord("C-x"), &cx),
        Resolution::Command("other-cut".into())
    );
    k.bind("C-x", "only-in-rust", "language == rust")
        .expect("binds");
    assert_eq!(
        k.resolve(&chord("C-x"), &cx),
        Resolution::Command("other-cut".into())
    );
    assert_eq!(
        k.resolve(&chord("C-x"), &KeyContext::new().with("language", "rust")),
        Resolution::Command("only-in-rust".into())
    );
}

#[test]
fn context_expressions_are_small_and_checked() {
    let cx = KeyContext::new()
        .with("language", "rust")
        .with("view", "excerpts")
        .with_flag("readonly", false)
        .with_flag("on", true);
    let holds = |t: &str| When::parse(t).expect("parses").holds(&cx);
    assert!(holds("language == rust && view == excerpts && !readonly"));
    assert!(holds("language == \"rust\""));
    assert!(holds("language != python"));
    assert!(holds("(language == python || view == excerpts) && on"));
    assert!(holds("readonly == false"));
    assert!(holds("on == true"));
    assert!(holds(""), "no expression binds everywhere");
    assert!(!holds("language == python"));
    assert!(!holds("missing"), "a term the context lacks is false");
    assert!(!holds("language == rust && readonly"));
    assert!(holds("!missing"));
    for bad in [
        "language ==",
        "(language == rust",
        "language == rust)",
        "a b",
        "a & b",
        "a == == b",
        "\"open",
        "=a",
        "a ==  && b",
    ] {
        assert_eq!(
            When::parse(bad).expect_err(bad).kind(),
            villa::Kind::Invalid,
            "{bad}"
        );
    }
    let deep = format!("{}a{}", "(".repeat(200), ")".repeat(200));
    assert!(When::parse(&deep).is_err(), "nesting is bounded");
    let long = vec!["a"; 400].join(" || ");
    assert!(When::parse(&long).is_err(), "length is bounded");
}

#[test]
fn a_bad_chord_or_binding_is_reported_and_the_rest_stands() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let dir = sb.home().join("keys");
    eitri::fs::create_dir_all(b, &dir).expect("a dir");
    eitri::replace_file(b,
        &dir.join("mixed.toml"),
        b"schema = 1\n\n[[bind]]\ncommand = \"good\"\nkeys = \"C-a\"\n\n[[bind]]\ncommand = \"bad-key\"\nkeys = \"C-nope-nope\"\n\n[[bind]]\ncommand = \"bad-when\"\nkeys = \"C-b\"\nwhen = \"a ==\"\n\n[[bind]]\ncommand = \"not-text\"\nkeys = 5\n",
    )
    .expect("written");
    eitri::replace_file(b,
        &dir.join("broken.toml"),
        b"schema = 1\n[[bind]\ncommand = \"a\"\n",
    )
    .expect("written");
    let p = Profiles::load(b, &dir).expect("loads");
    assert_eq!(p.problems.len(), 4, "{:?}", p.problems);
    for line in [7, 11, 16] {
        assert!(
            p.problems
                .iter()
                .any(|m| m.contains(&format!("mixed.toml:{line}:"))),
            "{line}: {:?}",
            p.problems
        );
    }
    assert!(
        p.problems.iter().any(|m| m.contains("broken")),
        "{:?}",
        p.problems
    );
    let k = Keymap::from_profile(p.get("mixed").expect("the good entry stands"));
    assert_eq!(
        k.resolve(&chord("C-a"), &KeyContext::new()),
        Resolution::Command("good".into())
    );
    assert!(p.get("broken").is_none());
}).unwrap();
}

#[test]
fn a_binding_names_its_toml_line() {
    let (p, problems) = lykill::Profile::parse(
        "emacs",
        b"schema = 1\n# a comment\n\n[[bind]]\ncommand = \"a\"\nkeys = \"C-a\"\n\n[[bind]]\ncommand = \"b\"\nkeys = \"C-b\"\n",
    )
    .expect("parses");
    assert!(problems.is_empty(), "{problems:?}");
    let source = |c: &str| {
        p.bindings
            .iter()
            .find(|b| b.command == c)
            .and_then(|b| b.source.clone())
    };
    assert_eq!(source("a"), Some(("emacs.toml".to_string(), 4)));
    assert_eq!(source("b"), Some(("emacs.toml".to_string(), 8)));
}

#[test]
fn a_profile_of_another_schema_is_refused_with_its_line() {
    let e = lykill::Profile::parse("emacs", b"# keys\nschema = 2\n").expect_err("schema 2");
    assert_eq!(e.kind(), villa::Kind::Invalid);
    assert!(
        e.detail().unwrap_or_default().contains("emacs.toml:2:"),
        "{e:?}"
    );
}

#[test]
fn an_extension_cannot_bind_a_reserved_key() {
    let mut k = Keymap::new();
    let ext = bod::Origin::Extension("vim".into());
    for chord in ["C-g", "C-g C-x", "M-x", "ctrl+shift+p", "f1", "ctrl+g"] {
        let e = k.bind_by(&ext, chord, "evil", "").expect_err(chord);
        assert_eq!(e.kind(), villa::Kind::Refused, "{chord}");
    }
    assert!(k.bindings().is_empty());
    // the same chords are fine for the user, and an extension's other chords are fine for it
    k.bind_by(&bod::Origin::User, "C-g", "cancel", "")
        .expect("the user may");
    k.bind_by(&ext, "C-x C-v", "vim-visit", "")
        .expect("an ordinary chord");
    assert_eq!(
        k.resolve(&chord("C-g"), &KeyContext::new()),
        Resolution::Command("cancel".into())
    );
}

#[test]
fn an_extension_cannot_shadow_a_prefix() {
    let mut k = Keymap::new();
    let ext = bod::Origin::Extension("vim".into());
    k.bind_by(&bod::Origin::User, "C-x C-f", "find-file", "")
        .expect("the user's chord");
    // `C-x` alone would turn the user's two-key chord into something the extension decides
    let e = k
        .bind_by(&ext, "C-x", "evil", "")
        .expect_err("shadows C-x C-f");
    assert_eq!(e.kind(), villa::Kind::Refused);
    k.bind_by(&ext, "C-y", "ok", "").expect("a free key");
    // a chord that extends a bound one is refused too: the bound one is reached first, so it could never run
    let e = k
        .bind_by(&ext, "C-x C-f C-v", "longer", "")
        .expect_err("extends C-x C-f");
    assert_eq!(e.kind(), villa::Kind::Refused);
    assert_eq!(
        k.resolve(&chord("C-x C-f"), &KeyContext::new()),
        Resolution::Command("find-file".into())
    );
    k.bind_by(&bod::Origin::User, "C-x", "user-cut", "")
        .expect("the user may");
}

#[test]
fn a_profile_layered_after_an_extension_binding_drops_the_one_that_would_shadow_a_prefix() {
    let mut k = Keymap::new();
    let ext = bod::Origin::Extension("vim".into());
    k.bind_by(&ext, "C-y", "vim-yank", "")
        .expect("free when it was bound");
    k.bind_by(&ext, "C-w", "vim-window", "")
        .expect("free, and stays free");
    assert_eq!(
        k.resolve(&chord("C-y"), &KeyContext::new()),
        Resolution::Command("vim-yank".into())
    );
    // the user's profile now has `C-y C-z`: `C-y` alone would shadow it
    let (profile, problems) = lykill::Profile::parse(
        "mine",
        b"schema = 1\n[[bind]]\ncommand = \"paste\"\nkeys = \"C-y C-z\"\n",
    )
    .expect("parses");
    assert!(problems.is_empty());
    let dropped = k.layer(&profile);
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(
        (dropped[0].extension.as_str(), dropped[0].command.as_str()),
        ("vim", "vim-yank")
    );
    assert_eq!(
        k.resolve(&chord("C-y"), &KeyContext::new()),
        Resolution::Prefix
    );
    assert_eq!(
        k.resolve(&chord("C-y C-z"), &KeyContext::new()),
        Resolution::Command("paste".into())
    );
    assert_eq!(
        k.resolve(&chord("C-w"), &KeyContext::new()),
        Resolution::Command("vim-window".into()),
        "the other stays"
    );
    // the user's own bindings are never dropped
    let mut u = Keymap::new();
    u.bind("C-y", "user-yank", "").expect("the user's");
    assert!(u.layer(&profile).is_empty());
    assert_eq!(
        u.resolve(&chord("C-y"), &KeyContext::new()),
        Resolution::Command("user-yank".into())
    );
}
