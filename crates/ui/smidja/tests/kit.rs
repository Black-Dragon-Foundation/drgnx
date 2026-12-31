//! `smidja` as a kit component, the dock (docs/kit/dock.md): no editor names in the crate, and a plain app that docks two
//! panels with names of its own. test-pattern: a scan of the crate's sources, and plain cases over a `Draft`.
use smidja::*;

/// The words of the editor's own vocabulary: the crate names none of them (the app gives it data).
const EDITOR_WORDS: [&str; 8] = [
    "agent",
    "inbox",
    "pull-request",
    "pull_request",
    "explorer",
    "conversation",
    "hlidskjalf",
    "ratatoskr",
];

/// No source line of the crate names the editor (comments are prose and stay out of the scan).
#[test]
fn smidja_has_no_editor_names() {
    saman::entry(|b| {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        for entry in eitri::fs::read_dir(b, &src).expect("the sources") {
            let path = entry.expect("an entry").path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = eitri::read_string(b, &path, 4 << 20).expect("a source");
            for (n, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("").to_lowercase();
                for w in EDITOR_WORDS {
                    if code.contains(w) {
                        found.push(format!(
                            "{}:{}: {}",
                            path.file_name().and_then(|f| f.to_str()).unwrap_or("?"),
                            n + 1,
                            line.trim()
                        ));
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "smidja names the editor:\n{}",
            found.join("\n")
        );
    })
    .unwrap();
}

/// An app that is not an editor: two left places, two panels and a page kind, all named by the test.
#[test]
fn a_plain_app_docks_two_panels_with_no_editor_names() {
    let s = |x: &str| x.to_string();
    let mut d = Draft::new();
    for (place, home) in [("alpha", None), ("beta", Some("board"))] {
        d.declare(Decl::Place {
            place: s(place),
            icon: s(place),
            title: "A place",
            command: "a.place",
            view: None,
            sections: Vec::new(),
            home: home.map(s),
            foot: false,
            keeps: Keeps::Nothing("a test"),
        });
    }
    d.declare(Decl::PageKind {
        kind: s("board"),
        keyed: false,
        title: s("Board"),
        icon: s("board"),
        place: Some(s("beta")),
        selects: None,
        view: None,
        keeps: Keeps::Nothing("a test"),
    });
    for (name, inspector) in [("props", true), ("notes", false)] {
        d.declare(Decl::Panel(PanelDecl {
            name: s(name),
            icon: s(name),
            inspector,
            urgent: false,
            keeps: Keeps::Nothing("a test"),
        }));
    }
    let w = d.window_new("m0", WinSize::Px { w: 1600, h: 900 }, 1.0, false);
    assert_eq!(d.window(w).expect("a window").right.tab, "props");
    let (_, tab) = d
        .open(
            w,
            Ref::Page {
                page_kind: s("board"),
                key: None,
            },
            How::Pin,
            OpenOpts::default(),
            Origin::User,
        )
        .expect("a page opens");
    assert!(tab.is_some());
    d.show_context(
        w,
        Target {
            panel: s("notes"),
            key: Some(s("n1")),
        },
        false,
        Origin::User,
    )
    .expect("the second panel shows");
    assert_eq!(d.window(w).expect("a window").right.tab, "notes");
    check_rules(&d).expect("the rules hold");
}
