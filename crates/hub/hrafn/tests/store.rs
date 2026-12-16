use hrafn::{ChunkIn, CodeStore, KeyKind, SymbolIn, chunk_key, encode_symbol};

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

/// The schema's version.
fn latest() -> String {
    hrafn::schema::SCHEMA_VERSION.to_string()
}

#[test]
fn open_creates_v1() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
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
        let s = crate::open_store_on(&p).await.unwrap();
        // a parsed row comes with its content (the snapshot owner refuses one without)
        s.replace_chunks("a.el", "b", vec![chunk("x", "", "alpha")], vec![])
            .await
            .unwrap();
        s.meta_set("chunker_version", "1").await.unwrap();
        saman::spawn_blocking("hrafn-test", move |_b| s.shutdown())
            .await
            .unwrap();
        let s = crate::open_store_on(&p).await.unwrap();
        assert_eq!(count(&s, "select count(*) from file").await, 1);
        assert_eq!(s.meta_get("schema").await.unwrap(), Some(latest()));
        assert_eq!(
            s.meta_get("chunker_version").await.unwrap().as_deref(),
            Some("1")
        );
    })
}

/// A store whose schema cannot be read when it opens is kept: the open fails and says why, and the file and its rows
/// stay. Only a schema read as another number resets a store (urdr's one rule). Here the WAL (empty after a checkpoint
/// into the file) is a folder, so SQLite cannot read the file; a restart that opened while the store before it still
/// closed its connection once read nothing the same way, and every row went (the snapshot epoch went back to 0).
#[test]
fn a_store_whose_schema_cannot_be_read_is_kept() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("p.db");
        let s = crate::open_store_on(&p).await.unwrap();
        s.meta_set("chunker_version", "1").await.unwrap();
        // every row in the file itself: the WAL is empty
        let busy: i64 = s
            .handle()
            .read(|c| Ok(c.query_row("pragma wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(busy, 0, "the checkpoint ran to its end");
        saman::spawn_blocking("hrafn-test", move |_b| s.shutdown())
            .await
            .unwrap();
        // no connection is open: the empty WAL goes, and a folder in its place cannot be read
        let wal = dir.path().join("p.db-wal");
        if eitri::fs::present_async(&wal).await {
            assert_eq!(
                eitri::fs::metadata_async(&wal).await.unwrap().len(),
                0,
                "the WAL is empty"
            );
            eitri::fs::remove_file_async(&wal).await.unwrap();
        }
        eitri::fs::create_dir_async(&wal).await.unwrap();
        assert!(
            crate::open_store_on(&p).await.is_err(),
            "an unreadable store does not open"
        );
        eitri::fs::remove_dir_async(&wal).await.unwrap();
        let s = crate::open_store_on(&p).await.unwrap();
        assert_eq!(
            s.meta_get("chunker_version").await.unwrap().as_deref(),
            Some("1"),
            "the store's rows are kept"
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
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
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
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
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
        let s = crate::open_store_on(&dir.path().join("p.db"))
            .await
            .unwrap();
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
        urdr::open_fixture(s.path())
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

/// The real producers of a store's pressure (the thread's commit and WAL events), with the limits of a real hub: one
/// write that leaves the WAL file past `journal_size_limit` (64 MiB). SQLite never cuts that file to nothing, so after
/// the checkpoint the file is still 64 MiB or more while no frame is pending. The store must read `normal` again after
/// fast commits (B4 of the Hrafn repair; B0 fixes it).
#[test]
fn a_wal_file_left_large_by_a_checkpoint_does_not_hold_the_store_saturated() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("p.db");
        let s = crate::open_store_on(&p).await.unwrap();
        // 72 chunks of 1 MiB in one transaction: more than 64 MiB of frames
        let chunks: Vec<ChunkIn> = (0..72)
            .map(|i| {
                let text = format!("{i:04}{}", "x".repeat(1 << 20));
                chunk(&text, "", "alpha")
            })
            .collect();
        s.replace_chunks("big.el", "b", chunks, vec![])
            .await
            .unwrap();
        let wal = dir.path().join("p.db-wal");
        let len =
            crate::on_class(move |b| eitri::fs::metadata(b, &wal).map(|m| m.len()).unwrap_or(0))
                .await;
        assert!(
            len >= 64 << 20,
            "the test's precondition: the WAL file is past journal_size_limit, it is {len} bytes"
        );
        // small, fast commits, as the producers of a hub send them (each one a commit event and a WAL reading)
        for i in 0..24 {
            s.meta_set("k", &i.to_string()).await.unwrap();
        }
        let mut rx = s.pressure_watch();
        // the state falls once the calm report has come AND it has held its hold (`Limits::hold`, with the deadline that ends
        // it): the bound is the hold and 10 s more, not a guess
        let seen = stund::real::timeout(
            urdr::pressure::Limits::DEFAULT.hold + std::time::Duration::from_secs(10),
            rx.wait_for(|r| r.pressure == urdr::pressure::Pressure::Normal),
        )
        .await;
        assert!(
            seen.is_ok(),
            "the store stays {:?} with no frame pending and 24 fast commits",
            s.pressure().pressure
        );
    })
}
