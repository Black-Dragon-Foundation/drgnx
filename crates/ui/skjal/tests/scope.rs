//! Settings scopes and key contexts: a stream's settings reach its documents with provenance, an older version never
//! overwrites a newer one, a context expression matches a binding, and a feature turned off cleans up through its owner.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

use serde_json::json;
use skipan::{Kind, Level, Scope, Settings};
use skjal::{
    Document, Features, PaneId, ViewKind, context_of, feature_key, load_stream_level, scope_of,
};
use skra::StreamId;

const PANE: PaneId = PaneId(3);

fn open(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, stream: Option<StreamId>) -> Document {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(b, &p, 0o600).expect("a file in the sandbox");
    f.write_all(b"fn main() {}\n").expect("write");
    let mut d = Document::open_file(b, &p, false).expect("open");
    d.stream = stream;
    d
}

fn settings() -> Settings {
    let s = Settings::new();
    s.define("editor.tab-width", Kind::Int, json!(4))
        .expect("define");
    s
}

fn tab_width(s: &Settings, d: &Document) -> i64 {
    s.snapshot()
        .get_in("editor.tab-width", &scope_of(d, PANE, None))
        .expect("read")
}

#[test]
fn a_stream_setting_reaches_every_document_of_the_stream() {
    saman::entry(|b2| {
        let sb = raun::Sandbox::new();
        let s = settings();
        let a = open(b2, &sb, "a.rs", Some(StreamId(5)));
        let b = open(b2, &sb, "b.rs", Some(StreamId(5)));
        let other = open(b2, &sb, "c.rs", Some(StreamId(6)));
        let none = open(b2, &sb, "d.rs", None);
        load_stream_level(
            b2,
            &s,
            StreamId(5),
            &[("editor.tab-width".to_string(), json!(2))],
            1,
        )
        .expect("load");
        assert_eq!(tab_width(&s, &a), 2);
        assert_eq!(tab_width(&s, &b), 2);
        assert_eq!(tab_width(&s, &other), 4, "another stream is not touched");
        assert_eq!(tab_width(&s, &none), 4, "a document with no stream neither");
    })
    .unwrap();
}

#[test]
fn provenance_names_the_stream_level() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let s = settings();
        let a = open(b, &sb, "a.rs", Some(StreamId(5)));
        load_stream_level(
            b,
            &s,
            StreamId(5),
            &[("editor.tab-width".to_string(), json!(2))],
            1,
        )
        .expect("load");
        let p = s
            .snapshot()
            .provenance_in("editor.tab-width", &scope_of(&a, PANE, None))
            .expect("provenance");
        assert_eq!(p.level, Level::Stream);
    })
    .unwrap();
}

#[test]
fn an_older_stream_settings_version_is_ignored() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let s = settings();
        let a = open(b, &sb, "a.rs", Some(StreamId(5)));
        let load = |v: i64, version: u64| {
            load_stream_level(
                b,
                &s,
                StreamId(5),
                &[("editor.tab-width".to_string(), json!(v))],
                version,
            )
            .expect("load");
        };
        load(8, 2);
        assert_eq!(tab_width(&s, &a), 8);
        load(3, 1);
        assert_eq!(tab_width(&s, &a), 8, "an older version does not overwrite");
        load(8, 2);
        load(6, 3);
        assert_eq!(tab_width(&s, &a), 6, "a newer one does");
    })
    .unwrap();
}

#[test]
fn a_newer_stream_version_drops_the_keys_it_no_longer_lists() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let s = settings();
        s.define("editor.theme", Kind::Str, json!("light"))
            .expect("define");
        let a = open(b, &sb, "a.rs", Some(StreamId(5)));
        let theme = |s: &Settings| -> String {
            s.snapshot()
                .get_in("editor.theme", &scope_of(&a, PANE, None))
                .expect("read")
        };
        load_stream_level(
            b,
            &s,
            StreamId(5),
            &[
                ("editor.tab-width".to_string(), json!(2)),
                ("editor.theme".to_string(), json!("dark")),
            ],
            1,
        )
        .expect("load");
        assert_eq!(theme(&s), "dark");
        load_stream_level(
            b,
            &s,
            StreamId(5),
            &[("editor.tab-width".to_string(), json!(3))],
            2,
        )
        .expect("load");
        assert_eq!(tab_width(&s, &a), 3);
        assert_eq!(
            theme(&s),
            "light",
            "the key the new version drops falls back"
        );
        load_stream_level(
            b,
            &s,
            StreamId(5),
            &[("editor.theme".to_string(), json!("dark"))],
            1,
        )
        .expect("load");
        assert_eq!(tab_width(&s, &a), 3, "an older version changes nothing");
    })
    .unwrap();
}

#[test]
fn language_rust_and_excerpts_view_matches_a_binding() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d = open(b, &sb, "a.rs", None);
        d.language = skjal::LanguageId("rust".into());
        let f = Features::new();
        let mut keys = lykill::Keymap::new();
        keys.bind(
            "ctrl+k",
            "x.check",
            "language == rust && view == excerpts && !readonly",
        )
        .expect("bind");
        let chord = lykill::parse_chord("ctrl+k").expect("chord");
        let cx = |d: &Document, v| context_of(d, v, PANE, &f);
        assert_eq!(
            keys.resolve(&chord, &cx(&d, ViewKind::Excerpts)),
            lykill::Resolution::Command("x.check".into())
        );
        assert_eq!(
            keys.resolve(&chord, &cx(&d, ViewKind::Document)),
            lykill::Resolution::None,
            "not in a document view"
        );
        let ro = Document::open_file(b, &sb.home().join("a.rs"), true).expect("open read-only");
        assert_eq!(
            keys.resolve(&chord, &cx(&ro, ViewKind::Excerpts)),
            lykill::Resolution::None,
            "not when read-only"
        );
        d.language.0 = "markdown".into();
        assert_eq!(
            keys.resolve(&chord, &cx(&d, ViewKind::Excerpts)),
            lykill::Resolution::None,
            "not in another language"
        );
    })
    .unwrap();
}

#[test]
fn a_feature_turned_off_cleans_up_through_its_owner() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let s = Settings::new();
        let d = open(b, &sb, "a.rs", None);
        let told: Rc<RefCell<Vec<bool>>> = Rc::default();
        let mut f = Features::new();
        let log = told.clone();
        f.define(
            "ghost-text",
            "the ai extension",
            Box::new(move |on| {
                log.borrow_mut().push(on);
                Ok(())
            }),
        )
        .expect("define");
        let scope = scope_of(&d, PANE, None);
        f.sync(&s, &scope).expect("sync");
        assert_eq!(*told.borrow(), vec![true], "the owner starts it");
        assert!(f.is_on("ghost-text"));
        let when = lykill::When::parse("ghost-text").expect("parse");
        assert!(
            when.holds(&context_of(&d, ViewKind::Document, PANE, &f)),
            "the feature is a term of the key context"
        );
        // the user turns it off for this document
        s.set_scoped(
            b,
            &feature_key("ghost-text"),
            json!(false),
            Level::Document,
            &d.id.0.to_string(),
        )
        .expect("set");
        f.sync(&s, &scope).expect("sync");
        assert_eq!(*told.borrow(), vec![true, false], "the owner cleans up");
        assert!(!f.is_on("ghost-text"));
        f.sync(&s, &scope).expect("sync");
        assert_eq!(told.borrow().len(), 2, "told once per change");
        let other = Scope::default();
        f.sync(&s, &other).expect("sync");
        assert_eq!(*told.borrow(), vec![true, false, true], "another scope: on");
    })
    .unwrap();
}
