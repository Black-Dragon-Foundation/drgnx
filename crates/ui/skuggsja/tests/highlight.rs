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
    HighlightOff, Highlighter, QUERY_WORK_MOST, Told, builtin_queries, grammar_of, inline_of,
    token_for,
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
        hang: false,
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
        if h.ready(b) || h.off().is_some() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never ready: {what}");
}

/// A real Rust file of 2245 lines, kept as this crate's own fixture (a snapshot of `skel`'s old present path), so that
/// no other crate's change can shrink it. Its name ends in `.txt`: it is text to highlight, not code of this crate.
const BIG_RUST_FILE: &[u8] = include_bytes!("fixtures/big.rs.txt");

/// A language that is not from our list, of any shape, runs no parser here: its own grammar name, our grammar at our
/// commit from another repository, our grammar by `from_pack`, a grammar whose library is on this computer.
#[test]
fn a_foreign_parser_never_opens_in_the_editor() {
    const FORMS: [(&str, &str, &str); 4] = [
        ("zza", "zza", ""),
        ("zzb", "rust", ""),
        ("zzc", "rust", "from_pack = \"rust\"\n"),
        ("zzd", "python", ""),
    ];
    saman::entry(|tok| {
        saman::block_on_current(async {
            let commit = skald::builtin::get("rust").unwrap().grammars[0]
                .commit
                .clone()
                .unwrap();
            let texts: Vec<[(&str, String); 2]> = FORMS
                .iter()
                .map(|(id, grammar, more)| {
                    let top = format!(
                        "schema = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1\"\nlicense = \"MIT\"\n\
                         maintainers = [\"test\"]\n[parts]\nlanguage = \"pack.toml\"\n"
                    );
                    let part = format!(
                        "schema = 1\nsummary = \"{id}\"\n[[grammars]]\nname = \"{grammar}\"\n\
                         repo = \"https://example.invalid/g\"\ncommit = \"{commit}\"\n{more}"
                    );
                    [("extension.toml", top), ("pack.toml", part)]
                })
                .collect();
            let folders: Vec<(&str, &[(&str, String)])> = FORMS
                .iter()
                .zip(&texts)
                .map(|((id, ..), files)| (*id, files.as_slice()))
                .collect();
            let languages = std::sync::Arc::new(
                skald::builtin::Languages::first().with_foreign(&folders),
            );
            let g = grammars(tok);
            let b = Buffer::from_bytes(SRC.as_bytes());
            let start = |language: &str| {
                Highlighter::start_guarded(
                    &b,
                    language,
                    &g,
                    &languages,
                    &pool(),
                    LIMIT,
                    None,
                    None,
                )
            };
            for (id, ..) in FORMS {
                let why = HighlightOff::Foreign {
                    language: id.to_owned(),
                };
                assert_eq!(start(id).off(), Some(&why), "{id}");
            }
            // our own language beside them still runs
            assert_eq!(start("rust").off(), None);
        })
    })
    .expect("the test thread takes the token")
}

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
        let languages = skald::builtin::opened();
        assert_eq!(all.len(), 48, "every built-in pack with colours");
        let mut compiled = Vec::new();
        for (pack, text) in &all {
            assert!(!text.trim().is_empty(), "{pack}: empty highlights.scm");
            let why = skald::highlights::check(text);
            assert!(why.is_empty(), "{pack}: {why:?}");
            if let Ok(loaded) = g.get(grammar_of(&languages, pack)) {
                tree_sitter::Query::new(loaded.language(), text)
                    .unwrap_or_else(|e| panic!("{pack}: the query does not compile: {e}"));
                compiled.push(*pack);
            }
            if let Some((name, second)) = inline_of(&languages, pack) {
                let why = skald::highlights::check(second);
                assert!(why.is_empty(), "{pack}: {why:?}");
                let loaded = g.get(name).expect("the second grammar is built");
                tree_sitter::Query::new(loaded.language(), second)
                    .unwrap_or_else(|e| panic!("{pack}: the second query does not compile: {e}"));
            }
        }
        assert!(compiled.len() >= 10, "only {compiled:?} met their grammar");
        for usual in ["toml", "yaml", "json", "markdown", "dockerfile"] {
            assert!(
                compiled.contains(&usual),
                "{usual} did not meet its grammar"
            );
        }
    })
    .unwrap();
}

/// The colour that the last span over the first char of NEEDLE paints, when one does (ASCII text only).
fn colour(h: &Highlighter, b: &Buffer, needle: &str) -> Option<Token> {
    let text = String::from_utf8(b.rope().to_vec().expect("the text")).expect("utf-8");
    let at = text
        .find(needle)
        .unwrap_or_else(|| panic!("no {needle} in {text}"));
    h.spans(0..b.len_chars())
        .into_iter()
        .rfind(|(r, _)| r.contains(&at))
        .map(|(_, t)| t)
}

/// The tree of TEXT under the grammar of the pack PACK, read by itself.
fn parsed(g: &Grammars, pack: &str, text: &str) -> tree_sitter::Tree {
    let languages = skald::builtin::opened();
    let loaded = g
        .get(grammar_of(&languages, pack))
        .expect("the pack's grammar");
    let mut p = tree_sitter::Parser::new();
    p.set_language(loaded.language()).expect("the language");
    p.parse(text, None).expect("a tree")
}

/// A CSV text has the colours of its columns with no grammar of its own, and an edit changes them with no wait.
#[test]
fn the_columns_of_a_csv_text_follow_an_edit_at_once() {
    saman::entry(|tok| {
        let g = grammars(tok);
        let mut b = Buffer::from_bytes(b"aa,bb,cc\n");
        let pool = saman::Executor::new(1).unwrap();
        let mut h = Highlighter::start(&b, "csv", &g, &pool.handle(), LIMIT);
        assert!(h.ready(&b) && !h.waits() && h.off().is_none());
        assert_eq!(colour(&h, &b, "cc"), Some(Token::Str));
        edit(&mut b, 1, 1, ",");
        h.sync(&b);
        assert_eq!(colour(&h, &b, "cc"), Some(Token::Ty));
        // above the limit it is plain, as every other text
        let h = Highlighter::start(&b, "tsv", &g, &pool.handle(), 3);
        assert!(h.off().is_some());
        assert_eq!(h.spans(0..b.len_chars()), []);
    })
    .unwrap();
}

#[test]
fn jsonl_has_no_error_node() {
    saman::entry(|b| {
        // the grammars hold the library that the tree stands on: they live as long as it does
        let g = grammars(b);
        let t = parsed(&g, "json", "{\"a\": 1}\n{\"a\": [true, null]}\n\"s\"\n");
        assert!(!t.root_node().has_error(), "{}", t.root_node().to_sexp());
    })
    .unwrap();
}

tests! {
async fn an_empty_arg_does_not_break_the_dockerfile(tok) {
    let g = grammars(tok);
    let text = "FROM alpine\nARG NAME=\nRUN echo ok\n";
    let t = parsed(&g, "dockerfile", text);
    assert!(!t.root_node().has_error(), "{}", t.root_node().to_sexp());
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, "dockerfile", &g, &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the Dockerfile").await;
    assert_eq!(colour(&h, &b, "RUN"), Some(Token::Kw));
}

async fn markdown_has_the_colours_of_both_layers(tok) {
    let text = "# Title\n\nSome `code` and **bold** [word](u).\n\n> a *quoted*\n> line\n\n| h |\n|---|\n| _cell_ |\n\n```\n*not*\n```\n";
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, "markdown", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the Markdown").await;
    assert_eq!(colour(&h, &b, "Title"), Some(Token::Kw), "the block layer");
    assert_eq!(colour(&h, &b, "code"), Some(Token::Str), "a code span");
    assert_eq!(colour(&h, &b, "bold"), Some(Token::Const), "strong text");
    assert_eq!(colour(&h, &b, "word"), Some(Token::Fn), "a link's text");
    assert_eq!(colour(&h, &b, "quoted"), Some(Token::Ty), "inside a quote");
    assert_eq!(colour(&h, &b, "cell"), Some(Token::Ty), "a table cell");
    assert_eq!(colour(&h, &b, "not"), Some(Token::Str), "a fence is one colour");
}

async fn markdown_colours_the_marks_of_a_list_and_a_bare_link(tok) {
    let text = "- one https://example.org/a_b?c=1, then\n1. two (http://x.org).\n\n`https://code`\n";
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, "markdown", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the Markdown").await;
    assert_eq!(colour(&h, &b, "-"), Some(Token::Kw), "a list mark");
    assert_eq!(colour(&h, &b, "1."), Some(Token::Kw), "a number");
    assert_eq!(
        colour(&h, &b, "https://example.org/a_b?c=1"),
        Some(Token::Const),
        "a bare link"
    );
    assert_eq!(colour(&h, &b, ", then"), None, "the comma is not of the link");
    assert_eq!(colour(&h, &b, "http://x.org"), Some(Token::Const));
    assert_eq!(colour(&h, &b, ")."), None);
    assert_eq!(colour(&h, &b, "code"), Some(Token::Str), "code stays code");
}

async fn an_open_star_in_one_paragraph_does_not_colour_the_next(tok) {
    let b = Buffer::from_bytes(b"one *open\n\nnext word* here\n");
    let mut h = Highlighter::start(&b, "markdown", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the Markdown").await;
    assert_eq!(colour(&h, &b, "next"), None);
    assert_eq!(colour(&h, &b, "open"), None);
}

async fn a_reload_keeps_the_colours_of_the_second_layer(tok) {
    let g = grammars(tok);
    let b = Buffer::from_bytes(b"text\n\nsome `code` here\n");
    let mut h = Highlighter::start(&b, "markdown", &g, &pool(), LIMIT);
    settle(&mut h, &b, "the first parse").await;
    let again = Buffer::from_bytes(b"more text\n\nsome `code` here\n");
    h.replaced(&again);
    assert!(!h.ready(&again), "the text is not parsed yet");
    assert_eq!(colour(&h, &again, "code"), Some(Token::Str), "moved with its text");
}

async fn a_text_keeps_its_colours_only_under_the_same_grammars(tok) {
    let g = grammars(tok);
    let b = Buffer::from_bytes(b"some `code` here\n");
    let h = Highlighter::start(&b, "markdown", &g, &pool(), LIMIT);
    let without = Highlighter::start(&b, "markdown", &Grammars::default(), &pool(), LIMIT);
    assert!(h.same_grammars(&g));
    assert!(!h.same_grammars(&Grammars::default()), "the grammar went");
    assert!(!without.same_grammars(&g), "the grammar came");
    assert!(without.same_grammars(&Grammars::default()));
}
async fn a_markdown_text_above_four_mebibytes_has_the_block_colours_only(tok) {
    let mut text = String::from("# Title\n\nsome `code` here\n\n");
    while text.len() <= 4 << 20 {
        text.push_str("a plain line of a long paragraph\n\n");
    }
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, "markdown", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the long Markdown").await;
    let spans = h.spans(0..64);
    assert!(spans.iter().any(|(_, t)| *t == Token::Kw), "{spans:?}");
    assert!(!spans.iter().any(|(_, t)| *t == Token::Str), "{spans:?}");
}

async fn dockerfiles_that_are_broken_do_not_stop_the_parser(tok) {
    let g = grammars(tok);
    let cases = [
        String::new(),
        BROKEN_DOCKERFILE.to_string(),
        "RUN <<EOF\n".to_string(),
        "RUN <<\"".to_string(),
        "\0\0FROM a\0\n".to_string(),
    ];
    for text in &cases {
        survives(&g, "dockerfile", text).await;
    }
}

async fn markdown_that_is_broken_does_not_stop_the_parser(tok) {
    let g = grammars(tok);
    for text in ["", BROKEN_MARKDOWN, "\0# a\0\n\0"] {
        survives(&g, "markdown", text).await;
    }
}

async fn a_document_cut_anywhere_does_not_stop_the_parser(tok) {
    let g = grammars(tok);
    for (pack, whole) in [("dockerfile", BROKEN_DOCKERFILE), ("markdown", BROKEN_MARKDOWN)] {
        for end in 0..whole.len() {
            survives(&g, pack, &whole[..end]).await;
        }
    }
}

async fn many_heredocs_in_one_dockerfile_line(tok) {
    survives(&grammars(tok), "dockerfile", &format!("RUN {}\n", long("<<A "))).await;
}

async fn a_very_long_heredoc_name(tok) {
    survives(&grammars(tok), "dockerfile", &format!("RUN <<{}\n", long("x"))).await;
}

async fn a_very_long_exec_form(tok) {
    survives(&grammars(tok), "dockerfile", &format!("RUN [{}\n", long("\"a\","))).await;
}

async fn a_very_long_line_of_dollars(tok) {
    survives(&grammars(tok), "dockerfile", &long("$")).await;
}

async fn a_very_deep_block_quote(tok) {
    survives(&grammars(tok), "markdown", &long(">")).await;
}

async fn a_very_deep_list(tok) {
    survives(&grammars(tok), "markdown", &long("- ")).await;
}

async fn many_open_stars(tok) {
    block_colours_only(&grammars(tok), &long("*a ")).await;
}

async fn many_open_underscores(tok) {
    block_colours_only(&grammars(tok), &long("_a ")).await;
}

async fn many_open_brackets(tok) {
    block_colours_only(&grammars(tok), &long("[")).await;
}

async fn many_backticks(tok) {
    block_colours_only(&grammars(tok), &long("`")).await;
}

async fn many_open_tildes(tok) {
    block_colours_only(&grammars(tok), &long("~~a ")).await;
}

async fn many_open_images(tok) {
    block_colours_only(&grammars(tok), &long("![*_[")).await;
}

async fn a_paragraph_of_16384_bytes_has_its_marks_and_a_longer_one_does_not(tok) {
    let g = grammars(tok);
    let paragraph = |bytes: usize| format!("**bold** {}", "a".repeat(bytes - 9));
    for (bytes, marked) in [(16_384, Some(Token::Const)), (16_385, None)] {
        let text = format!("# Title\n\n{}\n\nthe `code` after it\n", paragraph(bytes));
        let b = Buffer::from_bytes(text.as_bytes());
        let mut h = Highlighter::start(&b, "markdown", &g, &pool(), LIMIT);
        settle(&mut h, &b, "the parse of the long paragraph").await;
        assert_eq!(colour(&h, &b, "bold"), marked, "{bytes} bytes");
        assert_eq!(colour(&h, &b, "Title"), Some(Token::Kw), "{bytes} bytes");
        assert_eq!(colour(&h, &b, "code"), Some(Token::Str), "the next paragraph");
    }
}

async fn many_open_marks_just_under_the_bound(tok) {
    let g = grammars(tok);
    for unit in ["*a ", "_a ", "[", "`", "~~a ", "![*_["] {
        survives(&g, "markdown", &unit.repeat(16_384 / unit.len())).await;
    }
}

async fn hostile_text_in_markdown_is_coloured_with_bounded_work(tok) {
    hostile(&grammars(tok), "markdown").await;
}

async fn hostile_text_in_a_dockerfile_is_coloured_with_bounded_work(tok) {
    hostile(&grammars(tok), "dockerfile").await;
}

// The grammar of JSON Lines too.
async fn hostile_text_in_json_is_coloured_with_bounded_work(tok) {
    hostile(&grammars(tok), "json").await;
}

async fn hostile_text_in_toml_is_coloured_with_bounded_work(tok) {
    hostile(&grammars(tok), "toml").await;
}

async fn hostile_text_in_yaml_is_coloured_with_bounded_work(tok) {
    hostile(&grammars(tok), "yaml").await;
}

async fn hostile_text_in_dart_is_coloured_with_bounded_work(tok) {
    hostile(&grammars(tok), "dart").await;
}

// The scanner keeps one entry for each open block; more than 253 of them do not fit the runtime's buffer.
async fn deeply_nested_yaml_does_not_stop_the_parser(tok) {
    let g = grammars(tok);
    let indented: String = (0..1000).map(|i| format!("{}- a\n", " ".repeat(i))).collect();
    let mut cases = vec![indented];
    for unit in ["- ", "? ", "- ? "] {
        for n in [254, 1000, 100_000] {
            cases.push(unit.repeat(n));
        }
    }
    cases.push("- - a: - ? b\n".repeat(1000));
    for text in &cases {
        bounded(&g, "yaml", text).await;
    }
}

async fn a_long_run_of_open_brackets_shows_no_colour_and_asks_no_query(tok) {
    let b = Buffer::from_bytes("[".repeat(20_000).as_bytes());
    let mut h = Highlighter::start(&b, "json", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the brackets").await;
    assert!(h.spans(0..4096).is_empty());
    assert_eq!(h.query_work(), 0);
}

async fn the_heavy_parts_of_a_text_are_not_carried_onto_the_text_read_again(tok) {
    let b = Buffer::from_bytes("[".repeat(20_000).as_bytes());
    let mut h = Highlighter::start(&b, "json", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the brackets").await;
    let again = Buffer::from_bytes("[".repeat(40_000).as_bytes());
    h.replaced(&again);
    assert!(h.spans(25_000..29_000).is_empty());
    assert_eq!(h.query_work(), 0);
}

async fn a_mistake_in_a_long_json_file_keeps_its_colours(tok) {
    let text = format!("{{\"a\": [{}1, }}]}}\n", "1,".repeat(100_000));
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, "json", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the list").await;
    assert!(!h.spans(0..4096).is_empty());
    assert!(h.query_work() < QUERY_WORK_MOST);
}

async fn a_query_that_is_stopped_shows_no_colour_and_is_not_asked_again(tok) {
    let text = format!("[{}1]\n", "1,".repeat(1_000_000));
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, "json", &grammars(tok), &pool(), LIMIT);
    settle(&mut h, &b, "the parse of the long list").await;
    assert!(h.spans(0..b.len_chars()).is_empty(), "all the rows at once");
    assert_eq!(h.query_work(), QUERY_WORK_MOST);
    assert!(h.spans(0..4096).is_empty(), "a part of the rows that were stopped");
    assert_eq!(h.query_work(), QUERY_WORK_MOST);
}

async fn a_very_long_table_row(tok) {
    survives(&grammars(tok), "markdown", &long("| a ")).await;
}
}

const BROKEN_DOCKERFILE: &str = "# syntax=docker/dockerfile:1\n# escape=`\nFROM a:1@sha256:00 AS b\nRUN <<-EOF\n\techo \"${X:-y}\"\nEOF\nRUN [\"a\", \"b\\\"]\nENV A=1 \\\n  B='2\n";
const BROKEN_MARKDOWN: &str =
    "# h\n\n> - [a](b \"c\") *d **e `f\n> ```sh\n> x\n| a | b |\n|---|\n| [ | `\n<div>\n";

/// About 200,000 bytes of UNIT, on one line.
fn long(unit: &str) -> String {
    unit.repeat(200_000 / unit.len())
}

/// TEXT parsed and coloured with the grammar of PACK.
async fn survives(g: &Grammars, pack: &str, text: &str) {
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, pack, g, &pool(), LIMIT);
    settle(&mut h, &b, &format!("{pack}: {} bytes", text.len())).await;
    h.spans(0..b.len_chars().min(4096));
}

/// TEXT parsed with the grammar of PACK, then its first and its last rows coloured, two times. The work of the queries
/// stays under the bound of one query for each of the two places and each of the two layers, and the second time does
/// not do more than the first.
async fn bounded(g: &Grammars, pack: &str, text: &str) {
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, pack, g, &pool(), LIMIT);
    let what = format!(
        "{pack}: {:?}... of {} bytes",
        &text[..text.len().min(12)],
        text.len()
    );
    settle(&mut h, &b, &what).await;
    let len = b.len_chars();
    let ask = |h: &Highlighter| {
        h.spans(0..len.min(4096));
        h.spans(len.saturating_sub(4096)..len);
        h.query_work()
    };
    let first = ask(&h);
    assert!(first <= 4 * QUERY_WORK_MOST, "{what}: {first}");
    assert!(ask(&h) - first <= first, "{what}");
}

/// Open marks of each kind, 200,000 bytes of them on one line, and 100,000 of each on lines of their own.
async fn hostile(g: &Grammars, pack: &str) {
    for unit in ["[", "{", "- ", "\"", "*a "] {
        bounded(g, pack, &long(unit)).await;
        bounded(g, pack, &format!("{}\n", unit.trim_end()).repeat(100_000)).await;
    }
}

/// A Markdown file of a title and then the one long paragraph TEXT: the title has its colour, and the paragraph, above
/// the bound of the second grammar, has no mark coloured.
async fn block_colours_only(g: &Grammars, text: &str) {
    let b = Buffer::from_bytes(format!("# Title\n\nend {text}\n").as_bytes());
    let mut h = Highlighter::start(&b, "markdown", g, &pool(), LIMIT);
    settle(&mut h, &b, &format!("markdown: {} bytes", text.len())).await;
    assert_eq!(colour(&h, &b, "Title"), Some(Token::Kw), "the block layer");
    let paragraph = 9..b.len_chars();
    assert!(
        h.spans(paragraph).is_empty(),
        "no layer colours the paragraph"
    );
}

/// Waits, with no count of turns, until H gave up on B's text or has its tree: a parse runs in one turn of the pool.
async fn settled(h: &mut Highlighter, b: &Buffer) {
    loop {
        h.sync(b);
        if h.ready(b) || !h.waits() {
            return;
        }
        tokio::task::yield_now().await;
    }
}

tests! {
async fn a_parse_past_its_time_is_stopped_and_the_file_shows_no_colour(tok) {
    // each of these held the pool's thread for a minute and more
    let g = grammars(tok);
    // the first parse of the first two; of the others, the parse after a change of one char
    for (pack, unit, after_a_change) in [
        ("shell", "<", false),
        ("dockerfile", "<", false),
        ("shell", "(", true),
        ("typescript", "<a>", true),
    ] {
        let mut b = Buffer::from_bytes(long(unit).as_bytes());
        let mut h = Highlighter::start(&b, pack, &g, &pool(), LIMIT);
        settled(&mut h, &b).await;
        if after_a_change {
            let middle = b.len_chars() / 2;
            edit(&mut b, 1, middle, "x");
            settled(&mut h, &b).await;
        }
        let stopped = HighlightOff::TooCostly { language: pack.into() };
        assert_eq!(h.off(), Some(&stopped), "{pack}");
        assert!(h.spans(0..4096).is_empty(), "{pack}");
        // the text changes as before, and no parse starts again
        edit(&mut b, 2, 0, "x");
        h.sync(&b);
        assert!(!h.waits(), "{pack}");
    }
}

async fn the_colours_of_one_frame_have_a_bound_and_the_rest_come_in_the_next(tok) {
    let g = grammars(tok);
    let text = format!("{}\n", "- ".repeat(450)).repeat(200);
    let b = Buffer::from_bytes(text.as_bytes());
    let mut h = Highlighter::start(&b, "shell", &g, &pool(), LIMIT);
    settled(&mut h, &b).await;
    let mut frames = 0;
    loop {
        h.sync(&b);
        let before = h.query_work();
        for line in 0..200 {
            h.spans(b.line_chars(line).expect("a line"));
        }
        frames += 1;
        assert!(h.query_work() - before <= 500, "frame {frames}: {}", h.query_work() - before);
        if !h.waits() {
            break;
        }
        assert!(frames < 400, "the rows never all come");
    }
    assert!(frames > 1, "the text was meant to need more than one frame");
}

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
