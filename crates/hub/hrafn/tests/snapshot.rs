//! The snapshot owner (Hrafn h6 T1): the epoch, the published snapshot, one version per answer, and the one writer of
//! the corpus tables. The property over random events and restarts is `ratatoskr/tests/search_state.rs`
//! (`snapshots_are_the_store_at_its_epoch`).
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::symbols::{Find, Match, find, outline};
use hrafn::{CodeStore, Listed, Scope, View, classify, refresh};
use std::collections::HashMap;
use std::io;
use std::path::Path;

const RS: &str = "pub fn make_widget() -> u32 {\n    1\n}\n";

fn listed(path: &str, text: &str, parsed: bool) -> Listed {
    let (lang, class) = classify(path, text.as_bytes());
    Listed {
        path: path.into(),
        blob: format!("b-{path}-{}", text.len()),
        class,
        lang,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed,
    }
}

async fn index(s: &CodeStore, files: &[(&str, &str, bool)]) {
    let l: Vec<Listed> = files.iter().map(|(p, t, k)| listed(p, t, *k)).collect();
    let texts: HashMap<String, String> = files
        .iter()
        .map(|(p, t, _)| (p.to_string(), t.to_string()))
        .collect();
    refresh(
        s,
        &l,
        &hrafn::read_with(move |_, p| {
            texts
                .get(p)
                .map(|t| t.as_bytes().to_vec())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }),
        &[],
    )
    .await
    .unwrap();
}

async fn open(p: &Path) -> CodeStore {
    crate::open_store_on(p.join("code.db")).await.unwrap()
}

/// Pattern D. The epoch moves with each published write, is the snapshot's, survives a reopen and never goes back,
/// a reset included.
#[test]
fn epoch_is_durable_and_monotonic() {
    saman::block_on_current(async {
        let d = tempfile::tempdir().unwrap();
        let mut s = open(d.path()).await;
        assert_eq!(s.epoch().await.unwrap(), 0, "a new store");
        index(&s, &[("src/a.rs", RS, true)]).await;
        let e1 = s.epoch().await.unwrap();
        assert!(e1 > 0, "the pass published");
        let snap = s.snapshot(View::Base).await.unwrap();
        assert_eq!(snap.epoch, e1);
        assert_eq!(
            snap.get("src/a.rs").map(|e| e.blob.clone()),
            Some(listed("src/a.rs", RS, true).blob)
        );
        // a reopen is an end, joined (the file's lease is free), then an open: a drop on a runtime frees the lease
        // only later, and the second open is refused (`Leased`, gate c54-all)
        crate::restart_store(&mut s).await;
        assert_eq!(s.epoch().await.unwrap(), e1, "read back from the store");
        hrafn::reset(&s).await.unwrap();
        let e2 = s.epoch().await.unwrap();
        assert!(e2 > e1, "a reset moves it on: {e1} -> {e2}");
        assert!(s.snapshot(View::Base).await.unwrap().is_empty());
    });
}

/// Pattern D. The store's instance is a UUID made with the store, kept across a reopen, and new after a rebuild.
#[test]
fn instance_id_is_new_only_at_a_rebuild() {
    saman::block_on_current(async {
        let d = tempfile::tempdir().unwrap();
        let mut s = open(d.path()).await;
        let a = s.instance_id().await.unwrap();
        assert_eq!(a.len(), 36, "a UUID: {a:?}");
        assert_eq!(a.as_bytes()[14], b'4', "version 4: {a}");
        // an end, joined, then an open (the lease rule), as in `epoch_is_durable_and_monotonic`
        crate::restart_store(&mut s).await;
        assert_eq!(s.instance_id().await.unwrap(), a, "kept across a reopen");
        hrafn::reset(&s).await.unwrap();
        let b = s.instance_id().await.unwrap();
        assert_eq!(b.len(), 36);
        assert_ne!(b, a, "a rebuilt store is another instance");
    });
}

/// Pattern D. A file listed but not parsed (over the parse cap, generated or vendored) is in the snapshot, for the
/// exact modes, and has no symbols.
#[test]
fn unparsed_files_are_in_the_snapshot_without_symbols() {
    saman::block_on_current(async {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path()).await;
        index(&s, &[("src/a.rs", RS, true), ("gen/b.rs", RS, false)]).await;
        let snap = s.snapshot(View::Base).await.unwrap();
        let b = snap.get("gen/b.rs").expect("listed");
        assert!(!b.parsed);
        assert!(snap.get("src/a.rs").is_some_and(|e| e.parsed));
        let f = Find {
            name: "make_widget".into(),
            mode: Match::Exact,
            kinds: vec![],
            glob: None,
            scope: Scope::All,
            k: 20,
        };
        let found = find(&s, View::Base, &f).await.unwrap();
        let paths: Vec<&str> = found.hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, ["src/a.rs"]);
    });
}

/// Pattern D. One version per answer: a find's and an outline's epoch is the store's, and each hit names the blob it
/// was read from, which is the snapshot's at that epoch.
#[test]
fn answers_carry_their_epoch_and_blob() {
    saman::block_on_current(async {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path()).await;
        index(&s, &[("src/a.rs", RS, true)]).await;
        let snap = s.snapshot(View::Base).await.unwrap();
        let blob = snap.get("src/a.rs").unwrap().blob.clone();
        let f = Find {
            name: "make_widget".into(),
            mode: Match::Exact,
            kinds: vec![],
            glob: None,
            scope: Scope::All,
            k: 20,
        };
        let found = find(&s, View::Base, &f).await.unwrap();
        assert_eq!(found.epoch, snap.epoch);
        assert!(found.epoch > 0);
        assert_eq!(found.hits[0].blob, blob);
        let o = outline(&s, View::Base, "src/a.rs").await.unwrap();
        assert_eq!((o.epoch, o.blob.as_str()), (snap.epoch, blob.as_str()));
    });
}

/// Pattern D (a source scan). The corpus tables are written by the one writer alone: no other source file of the
/// crate has a statement that inserts into, updates or deletes from them (`snapshot.rs` is the writer, `schema.rs`
/// the migrations).
#[test]
fn only_the_snapshot_owner_writes_the_corpus() {
    saman::entry(|b| {
        const TABLES: [&str; 8] = [
            "file",
            "tree",
            "chunk",
            "chunk_fts",
            "symbol",
            "symbol_fts",
            "ref",
            "path_key",
        ];
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for e in eitri::fs::read_dir(b, &dir).unwrap() {
                let p = e.unwrap().path();
                if eitri::fs::is_dir(b, &p) {
                    stack.push(p);
                    continue;
                }
                let name = p.strip_prefix(&src).unwrap().to_string_lossy().into_owned();
                if !name.ends_with(".rs") || name == "snapshot.rs" || name == "schema.rs" {
                    continue;
                }
                let text = eitri::read_string(b, &p, 1 << 20).unwrap().to_lowercase();
                let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                for t in TABLES {
                    for verb in [
                        format!("insert into {t}("),
                        format!("insert into {t} "),
                        format!("insert or ignore into {t}("),
                        format!("insert or replace into {t}("),
                        format!("update {t} set"),
                        format!("delete from {t} "),
                        format!("delete from {t}\""),
                    ] {
                        if flat.contains(&verb) {
                            found.push(format!("{name}: {verb}"));
                        }
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "corpus writes outside snapshot.rs: {found:#?}"
        );
    })
    .unwrap();
}
