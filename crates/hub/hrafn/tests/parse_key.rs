//! Rows keyed by the parse key (schema 12): chunks, symbols and references carry the content's key
//! (`<blob>:<lang>:<generated>`), never a path, and every file row with the same key shares one copy.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::snapshot::Change;
use hrafn::{ChunkIn, CodeStore, Content, FileRow, View, chunk_key};

fn chunk(text: &str) -> ChunkIn {
    ChunkIn {
        start: 0,
        end: text.len() as u32,
        line_start: 1,
        line_end: 1,
        symbol: None,
        key: chunk_key(text),
        embed: true,
        embed_text: text.into(),
        symbols: String::new(),
        doc: String::new(),
        body: text.into(),
    }
}

fn row(path: &str, blob: &str, lang: &str) -> FileRow {
    FileRow {
        path: path.into(),
        blob: Some(blob.into()),
        class: "code".into(),
        lang: lang.into(),
        generated: false,
        size: 3,
        indexed_at: 1,
        parsed: true,
    }
}

fn put(row: FileRow, content: Option<Content>) -> Change {
    Change::Put {
        view: View::Base,
        row,
        content,
        force: false,
        edit_at: None,
    }
}

fn content(text: &str) -> Content {
    Content {
        chunks: vec![chunk(text)],
        symbols: vec![],
        refs: vec![],
        grams: None,
    }
}

async fn count(s: &CodeStore, sql: &'static str) -> i64 {
    s.handle()
        .read(move |c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?))
        .await
        .unwrap()
}

async fn store() -> (tempfile::TempDir, CodeStore) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("p.db"))
        .await
        .unwrap();
    (dir, s)
}

/// Pattern D. The same bytes at a new path (a rename, a copy, a branch switch back) name content that is stored: the
/// row is published without it, and the two files share one chunk.
#[test]
fn the_same_content_at_another_path_is_stored_once() {
    saman::block_on_current(async {
        let (_d, s) = store().await;
        let first = s
            .apply(vec![put(row("a.el", "B1", "elisp"), Some(content("one")))])
            .await
            .unwrap();
        assert!(matches!(first, hrafn::Applied::Published { .. }));
        let second = s
            .apply(vec![put(row("b.el", "B1", "elisp"), None)])
            .await
            .unwrap();
        assert!(
            matches!(second, hrafn::Applied::Published { .. }),
            "a row without content publishes when its key is stored: {second:?}"
        );
        assert_eq!(count(&s, "select count(*) from chunk").await, 1);
        assert_eq!(
            count(&s, "select count(*) from file where tree = 0").await,
            2
        );
    })
}

/// Pattern D. The same bytes under another language are another parse: its content is not stored, so the row asks for
/// it (a bare blob key would hand it the first language's chunks).
#[test]
fn the_same_bytes_in_another_language_need_their_own_content() {
    saman::block_on_current(async {
        let (_d, s) = store().await;
        s.apply(vec![put(row("a.el", "B1", "elisp"), Some(content("one")))])
            .await
            .unwrap();
        let other = s
            .apply(vec![put(row("a.txt", "B1", "text"), None)])
            .await
            .unwrap();
        match other {
            hrafn::Applied::NeedsContent(paths) => assert_eq!(paths, ["a.txt"]),
            published => panic!("another language is another parse: {published:?}"),
        }
    })
}

/// Pattern D. A chunk row names its content by `parse` and has no path or blob column of its own.
#[test]
fn content_rows_carry_the_parse_key_and_no_path() {
    saman::block_on_current(async {
        let (_d, s) = store().await;
        let cols = |table: &'static str| {
            let h = s.handle().clone();
            async move {
                h.read(move |c| {
                    let mut st =
                        c.prepare(&format!("select name from pragma_table_info('{table}')"))?;
                    Ok(st
                        .query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?)
                })
                .await
                .unwrap()
            }
        };
        for table in ["chunk", "symbol", "ref"] {
            let names = cols(table).await;
            assert!(names.contains(&"parse".to_string()), "{table}: {names:?}");
            assert!(
                !names.contains(&"path".to_string()) && !names.contains(&"blob".to_string()),
                "{table}: {names:?}"
            );
        }
    })
}
