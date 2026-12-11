//! Shared content (H16 overlay design §3, §9): chunks and symbols are keyed by `(path, blob)` and shared, a base write
//! leaves content another tree still names, and the last row to let go of a pair takes its chunks, FTS rows and
//! symbols with it.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::{ChunkIn, CodeStore, DoorKind, FileRow, SymbolIn, View, chunk_key};

fn chunk(text: &str, symbols: &str, body: &str) -> ChunkIn {
    ChunkIn {
        start: 0,
        end: text.len() as u32,
        line_start: 1,
        line_end: 1,
        symbol: None,
        key: chunk_key(text),
        embed: true,
        embed_text: text.into(),
        symbols: symbols.into(),
        doc: String::new(),
        body: body.into(),
    }
}

fn sym(name: &str) -> SymbolIn {
    SymbolIn {
        name: name.into(),
        kind: "function".into(),
        start: 0,
        end: 1,
        chunk: 0,
        definer: "defun".into(),
        doc1: None,
        ..SymbolIn::default()
    }
}

fn row(path: &str, blob: &str) -> FileRow {
    FileRow {
        path: path.into(),
        blob: Some(blob.into()),
        class: "code".into(),
        lang: "elisp".into(),
        generated: false,
        size: 3,
        indexed_at: 1,
        parsed: true,
    }
}

async fn count(s: &CodeStore, sql: &str) -> i64 {
    let sql = sql.to_string();
    s.handle()
        .read(move |c| Ok(c.query_row(&sql, [], |r| r.get::<_, i64>(0))?))
        .await
        .unwrap()
}

/// The ids of PATH's chunks whose text is TEXT.
async fn chunks_of(s: &CodeStore, path: &str, text: &str) -> i64 {
    let (p, t) = (path.to_string(), text.to_string());
    s.handle()
        .read(move |c| {
            Ok(c.query_row(
                "select count(*) from chunk c where c.embed_text = ?2 and exists
                   (select 1 from file f where f.parse = c.parse and f.path = ?1)",
                [p, t],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap()
}

/// Pattern D. A tree's row names `(p, X)`; the base rewrites p to Y: the chunks of `(p, X)` stay, the base's old
/// content goes.
#[test]
fn base_write_keeps_overlay_content() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
        let t = s
            .tree_open("wt-1", "/w/t", "/w/.git/worktrees/t", DoorKind::Cli)
            .await
            .unwrap();
        s.write_file(
            View::Base,
            row("p.el", "W"),
            vec![chunk("w-text", "", "w")],
            vec![],
        )
        .await
        .unwrap();
        s.write_file(
            View::Tree(t),
            row("p.el", "X"),
            vec![chunk("x-text", "", "x")],
            vec![],
        )
        .await
        .unwrap();
        s.write_file(
            View::Base,
            row("p.el", "Y"),
            vec![chunk("y-text", "", "y")],
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(chunks_of(&s, "p.el", "x-text").await, 1, "T's content kept");
        assert_eq!(
            chunks_of(&s, "p.el", "y-text").await,
            1,
            "the base's new content"
        );
        assert_eq!(
            chunks_of(&s, "p.el", "w-text").await,
            0,
            "the base's old content swept"
        );
        assert_eq!(
            count(
                &s,
                "select count(*) from chunk_fts where chunk_fts match 'body:x'"
            )
            .await,
            1
        );
    })
}

/// Pattern D. The last row naming `(p, b)` goes: its chunks, FTS rows and symbols go with it; content another row
/// names stays, and a pair two trees share is written once and outlives the first tree's row.
#[test]
fn unreferenced_content_is_swept() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
        let t1 = s
            .tree_open("wt-1", "/w/1", "/g/1", DoorKind::Cli)
            .await
            .unwrap();
        let t2 = s
            .tree_open("wt-2", "/w/2", "/g/2", DoorKind::Gix)
            .await
            .unwrap();
        assert_ne!(t1, t2);
        s.write_file(
            View::Base,
            row("p.el", "B"),
            vec![chunk("base-text", "base-fn", "basebody")],
            vec![sym("base-fn")],
        )
        .await
        .unwrap();
        let first = s
            .write_file(
                View::Tree(t1),
                row("p.el", "X"),
                vec![chunk("x-text", "x-fn", "xbody")],
                vec![sym("x-fn")],
            )
            .await
            .unwrap();
        let second = s
            .write_file(
                View::Tree(t2),
                row("p.el", "X"),
                vec![chunk("x-text", "x-fn", "xbody")],
                vec![sym("x-fn")],
            )
            .await
            .unwrap();
        assert_eq!(first, second, "a shared pair is written once");
        assert_eq!(chunks_of(&s, "p.el", "x-text").await, 1);
        s.remove_file(View::Tree(t1), "p.el").await.unwrap();
        assert_eq!(
            chunks_of(&s, "p.el", "x-text").await,
            1,
            "t2 still names it"
        );
        s.remove_file(View::Tree(t2), "p.el").await.unwrap();
        assert_eq!(chunks_of(&s, "p.el", "x-text").await, 0);
        assert_eq!(
            count(
                &s,
                "select count(*) from chunk_fts where chunk_fts match 'body:xbody'"
            )
            .await,
            0
        );
        assert_eq!(
            count(&s, "select count(*) from symbol where name = 'x-fn'").await,
            0
        );
        assert_eq!(
            count(
                &s,
                "select count(*) from symbol_fts where symbol_fts match '\"x-fn\"'"
            )
            .await,
            0
        );
        // the base's content was never touched
        assert_eq!(chunks_of(&s, "p.el", "base-text").await, 1);
        assert_eq!(
            count(&s, "select count(*) from symbol where name = 'base-fn'").await,
            1
        );
    })
}
