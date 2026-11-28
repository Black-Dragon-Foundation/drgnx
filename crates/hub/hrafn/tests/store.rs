use hrafn::{ChunkIn, CodeStore, FileRow, KeyKind, SymbolIn, chunk_key, encode_symbol};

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

async fn count(s: &CodeStore, sql: &'static str) -> i64 {
    s.handle()
        .read(move |c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?))
        .await
        .unwrap()
}

fn file(path: &str) -> FileRow {
    FileRow {
        path: path.into(),
        blob: Some("b".into()),
        class: "code".into(),
        lang: "elisp".into(),
        generated: false,
        size: 3,
        indexed_at: 1,
        parsed: true,
    }
}

/// The schema the store's last migration makes.
fn latest() -> String {
    hrafn::schema::MIGRATIONS.last().unwrap().0.to_string()
}

#[test]
fn open_creates_v1() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = CodeStore::open(&dir.path().join("p.db")).unwrap();
        assert_eq!(s.meta_get("schema").await.unwrap(), Some(latest()));
        for t in [
            "tree",
            "file",
            "chunk",
            "chunk_fts",
            "symbol",
            "symbol_fts",
            "path_key",
            "meta",
        ] {
            let n = s
                .handle()
                .read(move |c| {
                    Ok(c.query_row(
                        "select count(*) from sqlite_master where name = ?1",
                        [t],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(n, 1, "{t}");
        }
        let mode: String = s
            .handle()
            .read(|c| Ok(c.pragma_query_value(None, "journal_mode", |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(mode, "wal");
    })
}

#[test]
fn reopen_is_idempotent() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("p.db");
        let s = CodeStore::open(&p).unwrap();
        s.put_file(file("a.el")).await.unwrap();
        s.meta_set("chunker_version", "1").await.unwrap();
        saman::spawn_blocking("hrafn-test", move || s.shutdown())
            .await
            .unwrap();
        let s = CodeStore::open(&p).unwrap();
        assert_eq!(count(&s, "select count(*) from file").await, 1);
        assert_eq!(s.meta_get("schema").await.unwrap(), Some(latest()));
        assert_eq!(
            s.meta_get("chunker_version").await.unwrap().as_deref(),
            Some("1")
        );
    })
}

#[test]
fn keys_change_with_the_text_and_its_kind() {
    let a = chunk_key("text");
    assert_eq!(a, chunk_key("text"));
    assert_eq!(a, KeyKind::Chunk.key("text"));
    assert_ne!(a, chunk_key("text2"));
    assert_ne!(a, KeyKind::Path.key("text"), "another version, another key");
}

#[test]
fn symbols_column_keeps_whole_names_and_body_splits_them() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = CodeStore::open(&dir.path().join("p.db")).unwrap();
        let c = chunk(
            "(defun drgnx-timer--fire ())",
            "drgnx-timer--fire",
            "defun drgnx-timer--fire",
        );
        s.replace_chunks("a.el", "b", vec![c], vec![])
            .await
            .unwrap();
        let whole = format!(
            "select count(*) from chunk_fts where chunk_fts match 'symbols:\"{}\"'",
            encode_symbol("drgnx-timer--fire")
        );
        let whole: &'static str = Box::leak(whole.into_boxed_str());
        assert_eq!(count(&s, whole).await, 1);
        assert_eq!(
            count(
                &s,
                "select count(*) from chunk_fts where chunk_fts match 'symbols:timer'"
            )
            .await,
            0
        );
        assert_eq!(
            count(
                &s,
                "select count(*) from chunk_fts where chunk_fts match 'body:timer'"
            )
            .await,
            1
        );
    })
}

#[test]
fn fts_row_deleted_with_chunk() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = CodeStore::open(&dir.path().join("p.db")).unwrap();
        s.put_file(file("a.el")).await.unwrap();
        let sym = SymbolIn {
            name: "foo-bar".into(),
            kind: "function".into(),
            start: 0,
            end: 5,
            chunk: 0,
            definer: "defun".into(),
            doc1: None,
            ..SymbolIn::default()
        };
        s.replace_chunks("a.el", "b", vec![chunk("x", "foo-bar", "alpha")], vec![sym])
            .await
            .unwrap();
        let match_alpha = "select count(*) from chunk_fts where chunk_fts match 'body:alpha'";
        assert_eq!(count(&s, match_alpha).await, 1);
        assert_eq!(
            count(
                &s,
                "select count(*) from symbol_fts where symbol_fts match '\"o-ba\"'"
            )
            .await,
            1
        );
        s.delete_file("a.el").await.unwrap();
        assert_eq!(count(&s, match_alpha).await, 0);
        assert_eq!(count(&s, "select count(*) from symbol").await, 0);
        assert_eq!(
            count(
                &s,
                "select count(*) from symbol_fts where symbol_fts match '\"o-ba\"'"
            )
            .await,
            0
        );
        // The replace path removes the old rows too.
        s.replace_chunks("b.el", "b", vec![chunk("y", "", "beta")], vec![])
            .await
            .unwrap();
        s.replace_chunks("b.el", "b", vec![chunk("z", "", "gamma")], vec![])
            .await
            .unwrap();
        assert_eq!(
            count(
                &s,
                "select count(*) from chunk_fts where chunk_fts match 'body:beta'"
            )
            .await,
            0
        );
        assert_eq!(count(&s, "select count(*) from chunk").await, 1);
    })
}

#[test]
fn vacuum_keeps_chunk_ids() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = CodeStore::open(&dir.path().join("p.db")).unwrap();
        let ids = s
            .replace_chunks(
                "a.el",
                "b",
                vec![
                    chunk("1", "", "one"),
                    chunk("2", "", "two"),
                    chunk("3", "", "three"),
                ],
                vec![],
            )
            .await
            .unwrap();
        let first = ids[0];
        // a row gone from outside the hub, to leave a hole for the vacuum
        rusqlite::Connection::open(s.path())
            .unwrap()
            .execute("delete from chunk where id = ?1", [first])
            .unwrap();
        s.vacuum().await.unwrap();
        let left: Vec<i64> = s
            .handle()
            .read(|c| {
                let mut st = c.prepare("select id from chunk order by id")?;
                Ok(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(left, vec![ids[1], ids[2]]);
        let hit: i64 = s
            .handle()
            .read(|c| {
                Ok(c.query_row(
                    "select rowid from chunk_fts where chunk_fts match 'body:three'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(hit, ids[2]);
    })
}
