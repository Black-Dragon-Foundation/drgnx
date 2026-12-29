//! The personal-notes canary over the Rust-only doors (Urdr Task 19; storage §5.6): `graph/put-parsed` with crafted
//! payloads (door 1, without the Lisp scan in front of it), `graph/import` of a tampered export (door 2), `graph/export` (door 5) and
//! the hub's entity embedder (door 4, `muninn::embed::fill`, a dev-dependency) over everything stored.
//! The Lisp scan and indexer are the row `privacy/personal-notes-canary`'s.
//!
//! Everything lives under a temp HOME. The canaries are random bytes generated here, written only into fixture files
//! under that HOME's `org/`; nothing reads the real `~`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use urdr::graph::entity::Home;

use mimir::{BoxFuture, ToolResult};
use norn::deny::{DenyList, SharedDeny, may_export, may_import};
use norn::identity::Identity;
use norn::parsed::{self, DENIED, PutAnswer, PutParsed};
use norn::store::CoordDb;
use serde_json::{Value, json};
use urdr::graph::entity::{self, Ent, EntityNew, Origin};
use urdr::graph::export::{self, Allow, Opts};
use urdr::graph::search::{EmbedError, Embedder};
use urdr::graph::{Class, ReadPool, TxMeta};
use verk::{Coord, GraphStore, Hub, SessionRow, tools};

/// 32 random bytes as hex: a canary no fixture, code or test text holds.
fn canary(b2: &saman::Blocking) -> String {
    use std::io::Read;
    let mut bytes = [0u8; 32];
    eitri::fs::open(b2, "/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .expect("random bytes");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Fx {
    _dir: tempfile::TempDir,
    /// The temp dir: `work.db`, `home/`, `config/`, `backup/` (`CoordDb::spawn`'s layout).
    root: PathBuf,
    home: PathBuf,
    /// In `org/notes.org` (hard tier) and `org/other.md` (soft tier).
    notes: String,
    other: String,
}

impl Fx {
    fn new(b: &saman::Blocking) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
        let home = root.join("home");
        let (notes, other) = (canary(b), canary(b));
        let fx = Fx {
            _dir: dir,
            home,
            root,
            notes,
            other,
        };
        fx.write(b, "org/notes.org", &format!("* {}\n", fx.notes));
        fx.write(b, "org/other.md", &format!("# {}\n", fx.other));
        fx.write(b, "org/board.org", "* TODO a board task\n");
        fx.write(
            b,
            "proj/plans/old.md",
            "# An old plan\n### Task 1: An old task\n",
        );
        fx.write(b, "proj/plans/p.md", "# P\n### Task 1: one\n");
        fx.write(b, "proj/notes.md", "P\n- [ ] one\n");
        eitri::fs::symlink(b, fx.home.join("org/notes.org"), fx.home.join("proj/n.org")).unwrap();
        eitri::fs::create_dir_all(b, fx.root.join("config")).unwrap();
        fx
    }

    fn write(&self, b: &saman::Blocking, rel: &str, text: &str) {
        let path = self.home.join(rel);
        eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
        crate::put_file(b, path, text);
    }

    fn at(&self, rel: &str) -> String {
        self.home.join(rel).to_string_lossy().into_owned()
    }

    fn db(&self) -> PathBuf {
        self.root.join("work.db")
    }

    fn deny(&self, b: &saman::Blocking) -> Arc<DenyList> {
        Arc::new(DenyList::load(b, &self.home, &self.root.join("config")))
    }

    /// An empty `work.db`, made whole.
    fn fresh(&self, b: &saman::Blocking) {
        eitri::create_new(b, &self.db(), 0o600).unwrap();
        let mut conn = urdr::open_scratch(&self.db()).unwrap();
        urdr::schema::make_on(&mut conn, &norn::schema::CHAIN).unwrap();
    }

    /// Every file under `HOME/org` with its bytes and time: the hub writes none of them.
    fn org_snapshot(&self, b: &saman::Blocking) -> Vec<(PathBuf, Vec<u8>, SystemTime, u32)> {
        let mut out = Vec::new();
        for f in files_under(b, &self.home.join("org")) {
            let meta = eitri::fs::symlink_metadata(b, &f).unwrap();
            out.push((
                f.clone(),
                eitri::fs::read(b, &f).unwrap(),
                meta.modified().unwrap(),
                meta.permissions().mode(),
            ));
        }
        out
    }
}

fn files_under(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in eitri::fs::read_dir(b, dir).into_iter().flatten().flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) && !eitri::fs::is_symlink(b, &p) {
            out.extend(files_under(b, &p));
        } else {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// Whether the file at PATH (absent: no) holds NEEDLE's bytes.
fn holds(b2: &saman::Blocking, path: &Path, needle: &str) -> bool {
    eitri::fs::read(b2, path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

/// Door 4's provider: it keeps every text it is sent and answers a vector for each.
#[derive(Default)]
struct Recorder {
    sent: std::sync::Mutex<Vec<String>>,
}

impl muninn::embed::RecordEmbedder for Recorder {
    fn embed_records<'a>(
        &'a self,
        texts: &'a [String],
        judged: &'a muninn::embed::Judged,
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let may = judged.gate().may().await;
            let _permit = may.map_err(|held| EmbedError(held.0))?;
            self.embed(texts).await
        })
    }
}

impl Embedder for Recorder {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> urdr::graph::search::BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        saman::lock(&self.sent).extend(texts.iter().cloned());
        let n = texts.len();
        Box::pin(async move { Ok(vec![vec![1.0, 0.0, 0.5, 0.25]; n]) })
    }

    fn model(&self) -> String {
        "canary".to_owned()
    }
}

struct QuietHub;

impl Hub for QuietHub {
    fn sessions(&self) -> BoxFuture<'_, Option<Vec<SessionRow>>> {
        Box::pin(async { None::<Vec<SessionRow>> })
    }
    fn notify(&self) {}
}

/// The store after every Rust door ran, and what the doors answered.
struct Ran {
    /// The hub's tools over the store (it holds the store open).
    coord: Arc<Coord>,
    /// The store the tools write.
    db: CoordDb,
    /// The canary of the record stored before the user's deny file kept its folder out (door 5's).
    kept_out: String,
    /// Door 1's answers to the crafted payloads (each must refuse its source), then the allowed notes file's and the
    /// board's.
    refused: Vec<PutAnswer>,
    allowed: PutAnswer,
    imported: export::Report,
    exported: export::Report,
    export_dir: PathBuf,
}

async fn put(db: &CoordDb, deny: &Arc<DenyList>, req: Value) -> PutAnswer {
    let req: PutParsed = serde_json::from_value(req).unwrap();
    let deny = Arc::clone(deny);
    db.graph_writer()
        .unwrap()
        .write(TxMeta::new("scan:/w", Class::System, "scan"), move |tx| {
            // the writer's thread is no runtime's: it takes its own token
            saman::entry(|b| parsed::put(b, tx, &deny, req)).unwrap()
        })
        .await
        .unwrap()
        .value
}

/// A file or spec source holding ENTITIES.
fn source(kind: &str, path: &str, entities: Value) -> Value {
    json!({"sources": [{"source": {"kind": kind, "path": path}, "mtime": 1.0, "entities": entities}]})
}

/// One `entities.jsonl` line, as an export writes it.
fn line(id: &str, kind: &str, title: &str, data: Value, source: Option<&str>) -> String {
    json!({"id": id, "kind": kind, "project": null, "title": title, "status": null, "body": null,
           "priority": null, "assignee": null, "data": data, "origin": "imported", "source": source, "ver": 1})
    .to_string()
}

async fn run_doors(b: &saman::Blocking, fx: &Fx) -> Ran {
    fx.fresh(b);
    let db = CoordDb::spawn(b, fx.db());
    db.write(TxMeta::new("hub", Class::System, "test"), |_| Ok(()))
        .await
        .unwrap();
    let deny = fx.deny(b);

    // Door 1, put-parsed with what a scan without its own door (or a forged one) could send.
    let (notes, other, link) = (
        fx.at("org/notes.org"),
        fx.at("org/other.md"),
        fx.at("proj/n.org"),
    );
    let file = fx.at("proj/notes.md");
    let dotted = format!("{}/../org/notes.org", fx.at("proj"));
    let crafted = [
        // the notes as a file source
        source(
            "file",
            &notes,
            json!([{"id": format!("todo:{notes}#1"), "kind": "todo", "title": fx.notes, "data": {"path": notes}}]),
        ),
        // the "spec /path" form, the path given as written, through `..`, and through a link in the project
        source(
            "spec",
            &notes,
            json!([{"id": format!("spec:{notes}"), "kind": "spec", "title": fx.notes, "data": {"path": notes}}]),
        ),
        source(
            "spec",
            &dotted,
            json!([{"id": format!("spec:{dotted}"), "kind": "spec", "title": fx.notes}]),
        ),
        source(
            "spec",
            &link,
            json!([{"id": format!("spec:{link}"), "kind": "spec", "title": fx.notes, "data": {"path": link}}]),
        ),
        // the second file under org/
        source(
            "file",
            &other,
            json!([{"id": format!("todo:{other}#1"), "kind": "todo", "title": fx.other}]),
        ),
        // an allowed source whose entity names org/: as its parent, or as its worktree
        source(
            "file",
            &file,
            json!([{"id": format!("file:{file}"), "kind": "file", "title": "P"},
                   {"id": format!("todo:{file}#1"), "kind": "todo", "title": fx.notes,
                    "data": {"parent": format!("spec:{notes}")}}]),
        ),
        source(
            "file",
            &file,
            json!([{"id": format!("file:{file}"), "kind": "file", "title": "P"},
                   {"id": format!("todo:{file}#2"), "kind": "todo", "title": fx.other,
                    "data": {"worktree": fx.at("org")}}]),
        ),
        // a link from the file to the notes' spec
        json!({"sources": [{"source": {"kind": "file", "path": file}, "mtime": 1.0,
                            "entities": [{"id": format!("file:{file}"), "kind": "file", "title": "P"}],
                            "links": [{"src": format!("file:{file}"), "kind": "relates", "dst": format!("spec:{notes}")}]}]}),
    ];
    let mut refused = Vec::new();
    for req in crafted {
        refused.push(put(&db, &deny, req).await);
    }
    // the allowed file, and the board's TODO under it
    let board = fx.at("org/board.org");
    let allowed = put(
        &db,
        &deny,
        json!({"sources": [
            {"source": {"kind": "file", "path": file}, "mtime": 2.0,
             "entities": [{"id": format!("file:{file}"), "kind": "file", "title": "P",
                           "data": {"path": file, "line": 1}}]},
            {"source": {"kind": "file", "path": board}, "mtime": 2.0,
             "entities": [{"id": format!("todo:{board}#1"), "kind": "todo", "title": "a board task", "status": "open",
                           "data": {"path": board, "line": 1, "parent": format!("file:{file}")}}]}]}),
    )
    .await;

    // Door 2, import: an export a fixture tampered with to carry the notes, beside one plain record.
    let tampered = fx.root.join("tampered");
    eitri::fs::create_dir_all_async(&tampered).await.unwrap();
    let lines = [
        line(
            "note:from-notes",
            "note",
            &fx.notes,
            json!({"path": notes}),
            None,
        ),
        line(
            &format!("spec:{other}"),
            "spec",
            &fx.other,
            json!({}),
            Some(&format!("spec {other}")),
        ),
        line(
            "note:through-a-link",
            "note",
            &fx.notes,
            json!({"path": link}),
            None,
        ),
        line(
            "note:an-unknown-source",
            "note",
            &fx.other,
            json!({}),
            Some("notes"),
        ),
        line(
            "note:plain",
            "note",
            "a plain imported note",
            json!({}),
            None,
        ),
    ];
    crate::put_file(b, tampered.join("entities.jsonl"), lines.join("\n") + "\n");
    let writer = db.graph_writer().unwrap().clone();
    let import_deny = Arc::clone(&deny);
    let allow: Allow = Arc::new(move |b: &saman::Blocking, e: &Ent| {
        may_import(b, &import_deny, e.source.as_deref(), &e.id, &e.data)
    });
    let imported = export::import(&writer, tampered, allow).await;

    // Door 5, export: a record stored before the user kept its folder out (a new entry in the deny file) must not
    // leave; its own canary is in the store by design, so only the export is searched for it.
    let kept_out = canary(b);
    let private = fx.at("docs/private.txt");
    fx.write(b, "docs/private.txt", "a private file\n");
    let title = kept_out.clone();
    writer
        .write(TxMeta::new("user", Class::User, "test"), move |tx| {
            for (id, title, data) in [
                ("note:kept-out", title, json!({"path": private})),
                ("note:recorded", "a recorded note".to_string(), json!({})),
            ] {
                entity::create(
                    tx,
                    EntityNew {
                        id: id.into(),
                        kind: "note".into(),
                        home: Home::found(None, "a fixture"),
                        title: Some(title),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data,
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let config = fx.root.join("config/personal-notes-deny.json");
    crate::put_file(
        b,
        &config,
        json!({"version": 1, "entries": [{"kind": "folder", "path": "~/docs"}]}).to_string(),
    );
    eitri::fs::set_permissions_async(&config, fs::Permissions::from_mode(0o600))
        .await
        .unwrap();
    let now_deny = fx.deny(b);
    let export_dir = fx.root.join("export").join("all");
    let pool = ReadPool::open(fx.db(), 2);
    let allow: Allow = Arc::new(move |b: &saman::Blocking, e: &Ent| {
        may_export(b, &now_deny, e.source.as_deref(), &e.id, &e.data)
    });
    let exported = export::export(&pool, export_dir.clone(), Opts::default(), allow).await;
    assert!(
        !files_under(b, &export_dir)
            .iter()
            .any(|f| holds(b, f, &kept_out)),
        "door 5: a record the deny-list now refuses left the store"
    );

    let graph = GraphStore {
        writer,
        pool,
        deny: SharedDeny::new(Arc::clone(&deny)),
    };
    let coord = Arc::new(Coord::new(db.clone(), Arc::new(QuietHub)).with_graph(graph));
    Ran {
        coord,
        db,
        kept_out,
        refused,
        allowed,
        imported,
        exported,
        export_dir,
    }
}

fn count(db: &Path, sql: &str, args: [String; 2]) -> i64 {
    urdr::open_readonly(db)
        .unwrap()
        .query_row(sql, args, |r| r.get(0))
        .unwrap()
}

#[test]
fn rust_doors_never_store_the_canary() {
    saman::entry(|b| saman::block_on_current(async {
        let fx = Fx::new(b);
        let ran = run_doors(b, &fx).await;
        let db = fx.db();

        // The doors refused what they had to, and let the rest through (so the absence below means something).
        for (i, a) in ran.refused.iter().enumerate() {
            assert_eq!(
                a.refused.iter().map(|r| r.why.as_str()).collect::<Vec<_>>(),
                vec![DENIED],
                "crafted payload {i} was not refused by the deny-list: {a:?}"
            );
            assert_eq!(a.changed, 0, "crafted payload {i} changed the store");
        }
        assert!(ran.allowed.refused.is_empty(), "{:?}", ran.allowed);
        assert!(ran.allowed.changed >= 2);
        assert_eq!(
            (
                ran.imported.entities,
                ran.imported.skipped,
                ran.imported.error.as_deref()
            ),
            (1, 4, None),
            "import: {:?}",
            ran.imported
        );
        assert_eq!(ran.exported.error, None);
        assert_eq!(
            count(
                &db,
                "select count(*) from entity where id in (?1, ?2, 'note:plain', 'note:recorded')",
                ["x".to_string(), "y".to_string()],
            ),
            2,
            "the imported note and the recorded note are kept"
        );
        let exported = crate::read_file(b, ran.export_dir.join("entities.jsonl"));
        assert!(exported.contains("note:recorded") && exported.contains("note:plain"));
        assert!(!exported.contains("note:kept-out"));

        // The canaries are nowhere: not in work.db, its WAL, or the export.
        let mut places = vec![db.clone(), fx.root.join("work.db-wal")];
        places.extend(files_under(b, &ran.export_dir));
        for place in &places {
            for (name, c) in [("notes.org", &fx.notes), ("org/other.md", &fx.other)] {
                assert!(
                    !holds(b, place, c),
                    "the canary of {name} is in {}",
                    place.display()
                );
            }
        }
        // …nor any path into org/ but the board's.
        assert_eq!(
            count(
                &db,
                "select count(*) from entity where instr(id || ' ' || coalesce(source, '') || ' ' || data, ?1) > 0 \
             and instr(id, ?2) = 0",
                [fx.at("org/"), fx.at("org/board.org")],
            ),
            0,
            "an entity names a path into org/"
        );

        // Door 4, the embedder: a round over every stale entity sends none of the canaries, nor the record the user's deny
        // file kept out after it was stored (it stays in the store, unsent), and the allowed ones are sent.
        let recorder = Recorder::default();
        let list = SharedDeny::new(fx.deny(b));
        let out = muninn::embed::fill(&ran.db, &recorder, &list).await;
        assert!(
            matches!(out, muninn::embed::Outcome::Filled { embedded, denied: 1 } if embedded >= 4),
            "door 4: {out:?}"
        );
        let sent = saman::lock(&recorder.sent).join("\n");
        for (name, c) in [
            ("notes.org", &fx.notes),
            ("org/other.md", &fx.other),
            ("docs/private.txt", &ran.kept_out),
        ] {
            assert!(
                !sent.contains(c.as_str()),
                "door 4 sent the canary of {name}"
            );
        }
        assert!(sent.contains("a recorded note") && sent.contains("a plain imported note"));
    })).unwrap()
}

#[test]
fn the_hub_never_writes_org() {
    saman::entry(|b| saman::block_on_current(async {
        let fx = Fx::new(b);
        let before = fx.org_snapshot(b);
        let ran = run_doors(b, &fx).await;
        let todo = format!("todo:{}#1", fx.at("org/board.org"));
        let row = || {
            urdr::open_readonly(&fx.db())
            .unwrap()
            .query_row(
                "select kind, coalesce(status, ''), coalesce(assignee, ''), ver from entity where id = ?1",
                [&todo],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)),
            )
            .unwrap()
        };
        let read = row();
        assert_eq!(read.0, "todo", "the board is read");
        // An agent's task_write on the board's TODO is refused (parsed entities are read-only, call 6).
        let agent = Identity::Session {
            agent: "s1".into(),
            sid: "s1".into(),
            profile: None,
            job: None,
            task: None,
            home: fx.home.join("proj"),
        };
        let list = tools();
        let task_write = list.iter().find(|t| t.name() == "task_write").unwrap();
        for args in [
            json!({"op": "claim", "id": todo}),
            json!({"op": "update", "id": todo, "ver": read.3, "status": "done"}),
        ] {
            let answer = match task_write.check(&args) {
                Err(e) => ToolResult::Err(e.into()),
                Ok(()) => {
                    task_write
                        .call(&(Arc::clone(&ran.coord), agent.clone()), args.clone())
                        .await
                }
            };
            assert!(
                matches!(answer, ToolResult::Err(_)),
                "task_write {args} was not refused"
            );
        }
        assert_eq!(row(), read, "the board's TODO is as the scan left it");
        // No file under HOME/org changed: the same files, bytes, times and modes.
        assert_eq!(fx.org_snapshot(b), before);
    })).unwrap()
}
