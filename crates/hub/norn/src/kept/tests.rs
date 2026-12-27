//! Records judged for an answer to an agent. The files are fixtures under a temp HOME; nothing here reads `~`.

use std::path::{Path, PathBuf};

use serde_json::json;
use urdr::graph::TxMeta;
use urdr::graph::entity::{self, EntityNew, Home, Origin};

use super::*;
use crate::deny::DENY_FILE;
use runstav::registry::Class;

struct Fx {
    _dir: tempfile::TempDir,
    db: CoordDb,
    home: PathBuf,
    config: PathBuf,
}

impl Fx {
    async fn put(&self, id: &'static str, data: Value) {
        self.db
            .write(TxMeta::new("user", Class::User, "t"), move |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id: id.into(),
                        kind: "note".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some("a title".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data,
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    fn list(&self, b: &saman::Blocking) -> Arc<DenyList> {
        Arc::new(DenyList::load(b, &self.home, &self.config))
    }

    fn entries(&self, b: &saman::Blocking, text: &str) {
        eitri::replace_file(b, &self.config.join(DENY_FILE), text.as_bytes()).unwrap();
    }

    fn deny(&self, b: &saman::Blocking, file: &Path) {
        let text = json!({"version": 1, "entries": [{"kind": "file", "path": file}]});
        self.entries(b, &text.to_string());
    }
}

/// A store with a record tied to `secret.md`, one tied to `open.md` and one with no tie.
async fn fx() -> (Fx, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = dir.path().join("config");
    let work = dir.path().join("work");
    for d in [&home, &config, &work] {
        eitri::fs::create_dir_all_async(d).await.unwrap();
    }
    let work = eitri::fs::canonicalize_async(&work).await.unwrap();
    let db = crate::store::tests::coord_at(dir.path().join("work.db")).await;
    let fx = Fx {
        _dir: dir,
        db,
        home,
        config,
    };
    let secret = work.join("secret.md");
    fx.put("note:n-secret", json!({"path": secret})).await;
    fx.put("note:n-open", json!({"path": work.join("open.md")}))
        .await;
    fx.put("note:n-free", json!({})).await;
    (fx, secret)
}

#[test]
fn a_record_tied_to_a_denied_file_is_kept_out_and_counted() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let kept = kept_by(&fx.db, fx.list(b)).await.unwrap();
            assert!(kept.keeps("note:n-secret"));
            assert!(kept.keeps("note:n-secret"));
            assert!(!kept.keeps("note:n-open"));
            assert!(!kept.keeps("note:n-free"));
            assert_eq!(kept.left_out(), 1);
            assert_eq!(
                kept.noted("a".into()),
                "a\n1 record is kept out by your deny list"
            );
        })
    })
    .unwrap();
}

#[test]
fn a_broken_list_keeps_out_every_record_with_a_tie() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, _) = fx().await;
            fx.entries(b, "{ not json");
            let kept = kept_out(&fx.db, &SharedDeny::new(fx.list(b)))
                .await
                .unwrap();
            assert!(kept.keeps("note:n-secret"));
            assert!(kept.keeps("note:n-open"));
            assert!(!kept.keeps("note:n-free"));
        })
    })
    .unwrap();
}

/// The cost of one judgement: 5,000 records tied to 500 files. It is paid by every agent call that reads records. The
/// budget is a first guess: the figure of a quiet desktop sets it.
#[test]
#[ignore = "timing: kept_by_5000_tied_records"]
fn kept_by_5000_tied_records() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let (fx, secret) = fx().await;
            fx.deny(b, &secret);
            let work = secret.parent().unwrap().to_path_buf();
            let files: Vec<PathBuf> = (0..500).map(|i| work.join(format!("f{i}.md"))).collect();
            for f in &files {
                eitri::replace_file(b, f, b"x").unwrap();
            }
            fx.db
                .write(TxMeta::new("user", Class::User, "t"), move |tx| {
                    for i in 0..5000 {
                        entity::create(
                            tx,
                            EntityNew {
                                id: format!("note:n-{i}"),
                                kind: "note".into(),
                                home: Home::found(None, "a fixture"),
                                title: None,
                                status: None,
                                body: None,
                                priority: None,
                                assignee: None,
                                data: json!({"path": files[i % files.len()]}),
                                origin: Origin::Recorded,
                                source: None,
                            },
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            let list = fx.list(b);
            let mut times = Vec::new();
            for _ in 0..20 {
                let t = stund::real::instant();
                std::hint::black_box(kept_by(&fx.db, list.clone()).await.unwrap());
                times.push(t.elapsed().as_micros());
            }
            times.sort_unstable();
            let p95 = times[times.len() * 95 / 100];
            annall::err_line(&format!("kept_by 5000 tied records: p95 {p95} us"));
            assert!(p95 <= 200_000, "kept_by p95 {p95} us");
        })
    })
    .unwrap();
}
