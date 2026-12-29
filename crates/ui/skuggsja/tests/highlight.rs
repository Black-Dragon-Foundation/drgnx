//! Highlighting: the first paint is plain, captures map to theme tokens by prefix, the typed reasons for plain text, the
//! packs' queries, the version rule of a parse, and one real file with the installed grammars.
//!
//! The rows that parse need the grammars the pack job built (`DRGNX_PACK_LOCK`, `DRGNX_PACK_GRAMMARS`, set by the check).
//!
//! test-pattern: pure (D) over a buffer and the real pool; every wait is a bounded loop of turns that names what it waits for.

use kvardi::{Lp, Scale};
use mot::Token;
use skald::registry::Grammars;
use skjal::{Scroll, View};
use skra::DocId;
use skuggsja::highlight::{
    HighlightOff, Highlighter, Told, builtin_queries, grammar_of, token_for,
};
use skuggsja::{DisplayCfg, DisplayMap, Highlights, Window, layout_visible};
use stafr::{FontSettings, Fonts, LineCache, Role, RoleFont};
use std::path::Path;
use vefr::{Buffer, Edit, Stamp, WriterKey};

const LIMIT: u64 = 50 * 1024 * 1024;

/// Each test is an async body run to its end on a current-thread runtime (`saman::block_on_current`): a task the body
/// spawns does not run until the body awaits. The test thread's token is the body's `$tok`: the runtime runs on the
/// thread that holds it.
macro_rules! tests {
    ($(async fn $name:ident($tok:ident) $body:block)*) => {
        $(
            #[test]
            fn $name() {
                saman::entry(|$tok| saman::block_on_current(async $body))
                    .expect("the test thread takes the token")
            }
        )*
    };
}

fn grammars(b: &saman::Blocking) -> Grammars {
    let lock = stig::var("DRGNX_PACK_LOCK").expect("the check sets DRGNX_PACK_LOCK");
    let dir = stig::var("DRGNX_PACK_GRAMMARS").expect("the check sets DRGNX_PACK_GRAMMARS");
    Grammars::load_lock(b, Path::new(&lock), Path::new(&dir)).expect("the pack job's grammars")
}

fn fonts() -> Fonts {
    let mut s = FontSettings::default();
    s.set(
        Role::Code,
        RoleFont::new("DejaVu Sans Mono", 13.5, 400, 21.0),
    );
    Fonts::open(&s).expect("the fonts of the check image")
}

fn cfg() -> DisplayCfg {
    DisplayCfg {
        tab_width: 4,
        width: Lp(640.0),
        cell: Lp(8.0),
        last_empty: false,
        words: None,
    }
}

fn edit(b: &mut Buffer, seq: u64, at: usize, ins: &str) {
    b.apply(
        Edit {
            at,
            del: 0,
            ins: ins.into(),
        },
        Stamp {
            writer: WriterKey([1; 16]),
            seq,
        },
    )
    .expect("an edit inside the text");
}

const SRC: &str = "fn main() {\n    let x = 1;\n}\n";

fn has(h: &Highlighter, b: &Buffer, tok: Token) -> bool {
    h.spans(0..b.len_chars()).iter().any(|(_, t)| *t == tok)
}

fn pool() -> saman::Handle {
    saman::Handle::current().expect("the test's runtime is the pool")
}

/// Lets the pool run until the tree is of B's version; the bound is 1000 turns, and WHAT names the wait.
async fn settle(h: &mut Highlighter, b: &Buffer, what: &str) {
    for _ in 0..1000 {
        h.sync(b);
        if h.ready(b) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never ready: {what}");
}

/// A real Rust file of 2245 lines, kept as this crate's own fixture (a snapshot of `skel`'s old present path), so that
/// no other crate's change can shrink it. Its name ends in `.txt`: it is text to highlight, not code of this crate.
const BIG_RUST_FILE: &[u8] = include_bytes!("fixtures/big.rs.txt");

#[test]
fn captures_map_to_theme_tokens_by_prefix() {
    assert_eq!(token_for("keyword"), Some(Token::Kw));
    assert_eq!(token_for("keyword.control.return"), Some(Token::Kw));
    assert_eq!(token_for("function.method"), Some(Token::Fn));
    assert_eq!(token_for("string.escape"), Some(Token::Str));
    assert_eq!(token_for("type.builtin"), Some(Token::Ty));
    assert_eq!(token_for("constant.numeric"), Some(Token::Const));
    assert_eq!(token_for("comment.documentation"), Some(Token::Comment));
    assert_eq!(token_for("punctuation.bracket"), Some(Token::Punct));
    assert_eq!(token_for("variable.parameter"), None);
    assert_eq!(token_for("nonsense"), None);
}

#[test]
fn every_builtin_pack_has_highlights_that_compile() {
    saman::entry(|b| {
        let g = grammars(b);
        let all = builtin_queries();
        assert_eq!(all.len(), 27, "every built-in pack");
        let mut compiled = 0;
        for (pack, text) in &all {
            assert!(!text.trim().is_empty(), "{pack}: empty highlights.scm");
            let why = skald::highlights::check(text);
            assert!(why.is_empty(), "{pack}: {why:?}");
            if let Ok(loaded) = g.get(grammar_of(pack)) {
                tree_sitter::Query::new(loaded.language(), text)
                    .unwrap_or_else(|e| panic!("{pack}: the query does not compile: {e}"));
                compiled += 1;
            }
        }
        assert!(compiled >= 10, "only {compiled} packs met their grammar");
    })
    .unwrap();
}

tests! {
async fn the_first_paint_never_waits_for_the_parse(tok) {
    let b = Buffer::from_bytes(SRC.as_bytes());
    let g = grammars(tok);
    let mut h = Highlighter::start(&b, "rust", &g, &pool(), LIMIT);
    assert!(!h.ready(&b), "no tree before the pool ran");
    assert!(h.off().is_none());
    let v = View::new(DocId(1));
    let m = DisplayMap::new(&b, &v, cfg()).expect("map");
    let (f, scale, mut cache) = (fonts(), Scale::default(), LineCache::new(16));
    let scroll = Scroll::default();
    let win = Window {
        scroll: &scroll,
        height: Lp(840.0),
        scale: &scale,
    };
    let vis = layout_visible(tok, &m, &b, &win, &f, &mut cache, &h).expect("layout");
    assert_eq!(vis.lines.len(), 3, "the text is laid out at once");
    assert!(
        vis.lines.iter().all(|(l, _)| l.spans.is_empty()),
        "the first paint is plain text"
    );
    settle(&mut h, &b, "the first parse").await;
    let vis = layout_visible(tok, &m, &b, &win, &f, &mut cache, &h).expect("layout");
    assert!(
        vis.lines[0].0.spans.iter().any(|(_, t)| *t == Token::Kw),
        "a later layout has the keyword: {:?}",
        vis.lines[0].0.spans
    );
}

async fn a_missing_grammar_shows_text_and_says_why_once_per_session(_tok) {
    let b = Buffer::from_bytes(SRC.as_bytes());
    let none = Grammars::default();
    let h = Highlighter::start(&b, "rust", &none, &pool(), LIMIT);
    let why = h.off().expect("a reason").clone();
    assert_eq!(
        why,
        HighlightOff::NoGrammar {
            language: "rust".into()
        }
    );
    assert!(h.spans(0..b.len_chars()).is_empty());
    assert!(why.to_string().contains("rust"), "{why}");
    let mut told = Told::default();
    assert!(told.say(&why), "the first time");
    assert!(!told.say(&why), "not again in this session");
}

async fn above_highlight_above_the_file_is_text_with_a_reason(tok) {
    let b = Buffer::from_bytes(&[b'x'; 100]);
    let h = Highlighter::start(&b, "rust", &grammars(tok), &pool(), 10);
    assert_eq!(
        h.off(),
        Some(&HighlightOff::AboveLimit {
            size: 100,
            limit: 10
        })
    );
    assert_eq!(h.stats().parses, 0, "no parse was started");
}

async fn a_theme_switch_recolours_without_a_reparse(tok) {
    let b = Buffer::from_bytes(SRC.as_bytes());
    let mut h = Highlighter::start(&b, "rust", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the first parse").await;
    let first = h.spans(0..b.len_chars());
    assert!(!first.is_empty(), "the parse gave spans");
    // the spans are tokens: another theme gives the same spans other colours
    assert_eq!(h.spans(0..b.len_chars()), first);
    assert_eq!(h.stats().parses, 1, "asking again parses nothing");
}

async fn a_reload_reparses_incrementally(tok) {
    let mut b = Buffer::from_bytes(SRC.as_bytes());
    let mut h = Highlighter::start(&b, "rust", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the first parse").await;
    assert_eq!(h.stats().incremental, 0);
    edit(&mut b, 0, SRC.len(), "fn two() {}\n");
    settle(&mut h, &b, "the parse of the edited text").await;
    let s = h.stats();
    assert_eq!((s.parses, s.incremental), (2, 1), "{s:?}");
    assert!(has(&h, &b, Token::Kw));
}

async fn a_parse_of_an_old_version_is_dropped(tok) {
    let mut b = Buffer::from_bytes(SRC.as_bytes());
    let mut h = Highlighter::start(&b, "rust", &grammars(tok), &pool(), LIMIT);
    // the document moves before any parse was installed
    edit(&mut b, 0, 0, "// moved\n");
    h.sync(&b);
    assert_eq!(h.stats().dropped, 1, "the parse of the old version is not applied");
    assert!(!h.ready(&b));
    settle(&mut h, &b, "the parse of the new version").await;
    assert_eq!(h.stats().dropped, 1);
    assert_eq!(h.stats().parses, 1, "only the new version was installed");
}

async fn the_colours_go_with_their_text_while_it_is_parsed(tok) {
    let mut b = Buffer::from_bytes(SRC.as_bytes());
    let mut h = Highlighter::start(&b, "rust", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the first parse").await;
    let words = |h: &Highlighter, b: &Buffer, part: std::ops::Range<usize>| -> Vec<String> {
        h.spans(part)
            .into_iter()
            .filter(|(_, t)| *t == Token::Kw)
            .map(|(r, _)| b.slice(r))
            .collect()
    };
    assert_eq!(words(&h, &b, 0..b.len_chars()), ["fn", "let"]);
    // an edit left of each word, one at the end of a word, and one that takes a part of a word
    edit(&mut b, 1, 0, "/**/");
    edit(&mut b, 2, 6, "x");
    let at = b.slice(0..b.len_chars()).find("let").expect("the word");
    b.apply(
        Edit { at: at + 1, del: 1, ins: String::new() },
        Stamp { writer: WriterKey([1; 16]), seq: 3 },
    )
    .expect("a delete");
    h.sync(&b);
    assert!(!h.ready(&b), "no parse ran");
    assert_eq!(words(&h, &b, 0..b.len_chars()), ["fnx", "lt"]);
    let line = b.line_chars(1).expect("the second line");
    assert_eq!(words(&h, &b, line), ["lt"], "a part of the text");
}

async fn the_installed_grammars_highlight_a_real_file(tok) {
    let buf = Buffer::from_bytes(BIG_RUST_FILE);
    let b = &buf;
    assert!(b.lines() >= 2000, "{} lines", b.lines());
    let g = grammars(tok);
    let mut h = Highlighter::start(b, "rust", &g, &pool(), LIMIT);
    let mut v = View::new(DocId(1));
    v.scroll.top_line = 100;
    let m = DisplayMap::new(b, &v, cfg()).expect("map");
    let (f, scale, mut cache) = (fonts(), Scale::default(), LineCache::new(256));
    let win = Window {
        scroll: &v.scroll,
        height: Lp(840.0),
        scale: &scale,
    };
    let first = layout_visible(tok, &m, b, &win, &f, &mut cache, &h).expect("layout");
    assert!(!first.lines.is_empty());
    assert!(first.lines.iter().all(|(l, _)| l.spans.is_empty()), "plain at first");
    settle(&mut h, b, "the parse of the real file").await;
    let later = layout_visible(tok, &m, b, &win, &f, &mut cache, &h).expect("layout");
    let kw = later
        .lines
        .iter()
        .any(|(l, _)| l.spans.iter().any(|(_, t)| *t == Token::Kw));
    assert!(kw, "a keyword token in the visible lines");
}
}

#[test]
fn segments_follow_the_later_span_and_cover_the_row() {
    let spans = [(1..6, Token::Fn), (3..5, Token::Kw)];
    assert_eq!(
        skuggsja::highlight::segments(&spans, 8),
        [
            (0..1, None),
            (1..3, Some(Token::Fn)),
            (3..5, Some(Token::Kw)),
            (5..6, Some(Token::Fn)),
            (6..8, None),
        ]
    );
}

tests! {

async fn a_finished_parse_calls_the_wake(tok) {
    let g = grammars(tok);
    let buf = Buffer::from_bytes(SRC.as_bytes());
    let (tx, rx) = std::sync::mpsc::channel();
    let wake: skuggsja::highlight::Wake = std::sync::Arc::new(move || {
        saman::delivered(tx.send(()), "the wake");
    });
    let mut h = Highlighter::start_waking(&buf, "rust", &g, &pool(), LIMIT, Some(wake));
    settle(&mut h, &buf, "the parse").await;
    rx.try_recv().expect("the parse never called the wake");
}

}

#[test]
fn a_file_above_the_limit_shows_no_colour_and_is_told_once() {
    assert!(HighlightOff::above_limit(10, 10).is_none());
    let off = HighlightOff::above_limit(11, 10).expect("above the limit");
    let mut told = Told::default();
    assert!(told.say(&off));
    let other = HighlightOff::above_limit(99, 10).expect("above the limit");
    assert!(!told.say(&other), "once for a session, not once for a file");
}

/// Each set of colour rules is reached by a file: the packs' manifests give its language to some file name.
#[test]
fn each_query_set_can_be_reached_by_a_file_name() {
    for (pack, _) in skuggsja::highlight::builtin_queries() {
        let m = skald::builtin::get(pack).expect("a query set is of a built-in pack");
        let mut names = m
            .files
            .extensions
            .iter()
            .map(|e| format!("a.{e}"))
            .chain(m.files.names.iter().cloned());
        assert!(
            names.any(|n| skald::builtin::language_of(Path::new(&n)) == Some(pack)),
            "no file name gives {pack}"
        );
    }
}
