//! Adoption: a file becomes the records once and is a mirror from then on.  The helpers here serve the render and
//! the mirror tests too.
//! test-pattern: D (a temp org folder and work.db; the records as the hub reads them).

use super::*;
use crate::records::fixture::{Fix, fixed};
use serde_json::Value;
use urdr::graph::entity::{self, Changes};
use urdr::graph::{Class, TxMeta};

include!("../../../../saga/tests/fixtures/runners_like.rs");

/// A plan of two tasks, the second waiting on the first, the first in review.
pub(crate) const SMALL: &str = "# W\n\n### Task 1: a\n\n**Status:** review — built\n\n- [ ] x\n\n### Task 2: b\n\n**Depends:** Task 1\n\n- [ ] y\n";

/// TEXT written at REL under the fixture's root, its folders made: its path.
pub(crate) async fn put(f: &Fix, rel: &str, text: &str) -> PathBuf {
    let p = f.root.join(rel);
    eitri::fs::create_dir_all_async(p.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(&p, text.to_owned()).await.unwrap();
    p
}

/// REL with TEXT, adopted: its path.
pub(crate) async fn adopted(f: &Fix, rel: &str, text: &str) -> PathBuf {
    let p = put(f, rel, text).await;
    let ledger = rel.ends_with(".ledger.md");
    let r = adopt(
        f.mirrors.lane(),
        &f.db,
        &f.root,
        std::slice::from_ref(&p),
        false,
        ledger,
    )
    .await
    .unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    assert_eq!(r.adopted.len(), 1, "{r:?}");
    p
}

/// The value of one SQL row's first column, as text ("" for null).
pub(crate) async fn one(f: &Fix, sql: &str, args: Vec<String>) -> String {
    let sql = sql.to_owned();
    f.db.read(move |c| {
        let v: Option<String> = match args.as_slice() {
            [] => c.query_row(&sql, [], |r| r.get::<_, Option<String>>(0)),
            [a] => c.query_row(&sql, [a], |r| r.get::<_, Option<String>>(0)),
            [a, b] => c.query_row(&sql, [a, b], |r| r.get::<_, Option<String>>(0)),
            _ => panic!("at most two arguments"),
        }
        .ok()
        .flatten();
        Ok(v.unwrap_or_default())
    })
    .await
    .unwrap()
}

/// The id of task NUMBER of the plan at PATH.
pub(crate) async fn task_id(f: &Fix, path: &Path, number: &str) -> String {
    one(
        f,
        "select id from entity where kind = 'task' and retired_tx is null \
         and json_extract(data, '$.records.file') = ?1 and json_extract(data, '$.number') = ?2",
        vec![path.to_string_lossy().into_owned(), number.to_owned()],
    )
    .await
}

pub(crate) async fn status(f: &Fix, path: &Path, number: &str) -> String {
    let id = task_id(f, path, number).await;
    one(f, "select status from entity where id = ?1", vec![id]).await
}

/// Task NUMBER of the plan at PATH set to STATUS by the hub (a record change, as a tool makes one).
pub(crate) async fn set_status(f: &Fix, path: &Path, number: &str, status: &str) {
    set_field(
        f,
        path,
        number,
        Changes {
            status: Some(Some(status.to_owned())),
            ..Default::default()
        },
    )
    .await;
}

pub(crate) async fn set_field(f: &Fix, path: &Path, number: &str, ch: Changes) {
    let id = task_id(f, path, number).await;
    f.db.write(TxMeta::new("hub", Class::System, "test"), move |tx| {
        let e = entity::by_id(tx.sql(), &id)?.unwrap();
        entity::update(tx, e.n, None, ch)?;
        Ok(())
    })
    .await
    .unwrap();
}

/// The notes about the entity ID: (kind, body).
pub(crate) async fn notes_about(f: &Fix, id: &str) -> Vec<(String, String)> {
    let id = id.to_owned();
    f.db.read(move |c| {
        let mut st = c.prepare(
            "select coalesce(json_extract(n.data, '$.kind'), ''), coalesce(n.body, '') from link l \
             join entity n on n.n = l.src join entity e on e.n = l.dst \
             where e.id = ?1 and l.kind = 'about' and n.kind = 'note' and n.retired_tx is null order by n.n",
        )?;
        Ok(st
            .query_map([&id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .await
    .unwrap()
}

/// The head of the file at PATH.
pub(crate) async fn head_id(f: &Fix, path: &Path) -> String {
    one(
        f,
        "select id from entity where retired_tx is null and json_extract(data, '$.records.file') = ?1 \
         and json_extract(data, '$.records.seq') = 0",
        vec![path.to_string_lossy().into_owned()],
    )
    .await
}

/// Pattern D. The 2026-11-27 scenario: a plan whose tasks say `**Status:** review` adopts with every one of them in
/// review, under the plan, and nothing refused.
#[test]
fn adopting_the_runners_fixture_counts_thirty_in_review() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/runners.md", &runners_like()).await;
        let head = head_id(&f, &p).await;
        let count = |s: &'static str| {
            one(
                &f,
                "select cast(count(*) as text) from node where kind = 'task' and parent = ?1 and status = ?2",
                vec![head.clone(), s.to_owned()],
            )
        };
        assert_eq!(count("in-review").await, "30");
        assert_eq!(count("done").await, "5");
        assert_eq!(count("open").await, "7");
        assert!(is_mirror(&f.db, &p).await.unwrap());
    })
}

/// Pattern D. A file with a status word that maps to none is not adopted: nothing of it reaches the graph, and the
/// problem names the file, the task and the word.
#[test]
fn a_file_with_an_unknown_word_is_not_adopted_and_the_cli_names_it() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = put(
            &f,
            "docs/plans/drgnx/bad.md",
            "# B\n\n### Task 1: a\n\n**Status:** wibble — hmm\n\n- [ ] x\n",
        )
        .await;
        let r = adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        assert!(r.adopted.is_empty(), "{r:?}");
        assert_eq!(r.problems.len(), 1, "{r:?}");
        let shown = r.problems[0].to_string();
        assert!(
            shown.contains("bad.md") && shown.contains("task 1") && shown.contains("wibble"),
            "{shown}"
        );
        assert_eq!(head_id(&f, &p).await, "", "nothing adopted");
        assert!(!is_mirror(&f.db, &p).await.unwrap());
    })
}

/// Pattern D. Once adopted, the walker (`records/import`) leaves the file alone: an edit made to it is not imported.
#[test]
fn an_adopted_file_is_not_imported_again_by_the_walker() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let text = eitri::fs::read_to_string_async(&p).await.unwrap();
        eitri::fs::write_async(&p, text.replace("### Task 2: b", "### Task 2: renamed"))
            .await
            .unwrap();
        let r = f.import(None, false).await;
        let row = r.files.iter().find(|x| Path::new(&x.path) == p);
        assert!(row.is_none_or(|x| x.entities == 0 && x.ops == 0), "{row:?}");
        let id = task_id(&f, &p, "2").await;
        let title = one(&f, "select title from entity where id = ?1", vec![id]).await;
        assert_eq!(title, "2 b", "the walker did not take the edit");
    })
}

/// Pattern D. A plan's ledger adopts like the plan: its head and sections become notes, each `about` the plan beside it
/// (`<x>.md`), and the mirror rendered from them is the file, byte for byte.
#[test]
fn a_ledger_adopts_into_notes_and_renders_byte_identical() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let plan = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let text = include_str!("../../../../saga/tests/fixtures/ledger-a.md");
        let ledger = adopted(&f, "docs/plans/drgnx/w.ledger.md", text).await;
        assert!(is_mirror(&f.db, &ledger).await.unwrap());
        let notes = notes_about(&f, &head_id(&f, &plan).await).await;
        let sections: Vec<&str> = notes
            .iter()
            .filter(|(k, _)| k == "ledger")
            .map(|(_, b)| b.as_str())
            .collect();
        assert!(
            sections
                .iter()
                .any(|b| b.starts_with("## Task 0 (manager)")),
            "{notes:?}"
        );
        assert!(
            sections.iter().any(|b| b.contains("Done at `def5678`")),
            "{notes:?}"
        );
        // rendered from the records, the file stays what it was (deleted, it is rendered again)
        eitri::fs::remove_file_async(&ledger).await.unwrap();
        crate::records::mirror::file_seen(
            f.mirrors.lane(),
            &f.db,
            &ledger,
            crate::records::mirror::Author::User,
        )
        .await
        .unwrap();
        assert_eq!(
            eitri::fs::read_to_string_async(&ledger).await.unwrap(),
            text
        );
    })
}

/// Pattern D. Ledgers are not adopted until the user turns that on: a `*.ledger.md` is refused by its name, the
/// problem says how to ask, nothing of it reaches the graph; asked for (`ledgers`), it adopts.
#[test]
fn a_ledger_is_refused_by_name_unless_asked() {
    saman::block_on_current(async move {
        let f = fixed().await;
        adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let text = include_str!("../../../../saga/tests/fixtures/ledger-a.md");
        let p = put(&f, "docs/plans/drgnx/w.ledger.md", text).await;
        let r = adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        assert!(r.adopted.is_empty(), "{r:?}");
        assert_eq!(r.problems.len(), 1, "{r:?}");
        let shown = r.problems[0].to_string();
        assert!(
            shown.contains("w.ledger.md") && shown.contains("--ledgers"),
            "{shown}"
        );
        assert_eq!(head_id(&f, &p).await, "", "nothing adopted");
        assert!(!is_mirror(&f.db, &p).await.unwrap());
        let r = adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            true,
        )
        .await
        .unwrap();
        assert!(r.problems.is_empty(), "{r:?}");
        assert!(is_mirror(&f.db, &p).await.unwrap());
    })
}

/// Pattern D. An agent's write to a mirror is refused with the tools that change its records; any other file (a plan
/// not adopted, a source file) is the agent's to write.
#[test]
fn an_agent_write_to_a_mirror_is_refused_with_the_tools() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let why = mirror_refusal(&f.db, &p).await.unwrap();
        let why = why.expect("a mirror is refused");
        assert!(
            why.contains("task_update") && why.contains("records_write") && why.contains("mirror"),
            "{why}"
        );
        let other = put(&f, "docs/plans/drgnx/free.md", SMALL).await;
        assert_eq!(mirror_refusal(&f.db, &other).await.unwrap(), None);
        assert_eq!(
            mirror_refusal(&f.db, &f.root.join("src/a.rs"))
                .await
                .unwrap(),
            None
        );
    })
}

/// Pattern D. A plan reached through a link is not adopted ("links are never followed"), so a mirror's path is always a
/// real one: the hub's `resolve_async` of an agent's path (before `mirror_refusal`) meets it.
#[test]
fn a_plan_reached_through_a_symlinked_root_is_not_adopted() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let real = put(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let link = f._dir.path().join("link");
        eitri::fs::symlink_async(&f.root, &link).await.unwrap();
        let via = link.join("docs/plans/drgnx/w.md");
        let r = adopt(
            f.mirrors.lane(),
            &f.db,
            &link,
            std::slice::from_ref(&via),
            false,
            false,
        )
        .await
        .unwrap();
        assert!(r.adopted.is_empty(), "{r:?}");
        assert!(
            r.problems
                .iter()
                .any(|p| p.message.contains("a link in the path")),
            "{r:?}"
        );
        assert_eq!(mirror_refusal(&f.db, &real).await.unwrap(), None);
        assert_eq!(mirror_refusal(&f.db, &via).await.unwrap(), None);
    })
}

/// Pattern D. The `node` view gives an adopted plan its view file and its status.
#[test]
fn node_view_has_path_and_plan_status() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/runners.md", &runners_like()).await;
        let head = head_id(&f, &p).await;
        let path = one(
            &f,
            "select path from node where id = ?1",
            vec![head.clone()],
        )
        .await;
        let status = one(&f, "select status from node where id = ?1", vec![head]).await;
        assert_eq!(path, p.to_string_lossy());
        assert_eq!(status, "running");
    })
}

/// Pattern D. Two plans with the same tasks keep their own records: the identity is the file and the task's number,
/// never the text.
#[test]
fn two_plans_with_equal_tasks_keep_their_own_records() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let a = adopted(&f, "docs/plans/drgnx/a.md", SMALL).await;
        let b = adopted(&f, "docs/plans/drgnx/b.md", SMALL).await;
        let (ia, ib) = (task_id(&f, &a, "1").await, task_id(&f, &b, "1").await);
        assert!(!ia.is_empty() && !ib.is_empty() && ia != ib, "{ia} {ib}");
        set_status(&f, &a, "1", "done").await;
        assert_eq!(status(&f, &a, "1").await, "done");
        assert_eq!(status(&f, &b, "1").await, "in-review");
        let data = one(&f, "select data from entity where id = ?1", vec![ib]).await;
        let d: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(d["records"]["mirror"], true);
    })
}

/// A plan with a lane table and a task with a `**Files:**` line.
const OWNED: &str = "# O\n\n| Lane | Owns | Waits for |\n|---|---|---|\n| A | `crates/hub/norn/`, `docs/a.md` | — |\n\
                     | B | `crates/hub/starf/` | A |\n\n### Task 1: a\n\n**Files:** create `crates/hub/norn/src/x.rs`; \
                     modify `docs/a.md`\n\n- [ ] x\n";

/// Pattern D. Task 1's fields reach the records: a task keeps the paths its `**Files:**` line names, and the plan's
/// head keeps what each lane owns (backticks dropped).
#[test]
fn task_files_and_lane_owns_are_stored() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/o.md", OWNED).await;
        let task = task_id(&f, &p, "1").await;
        let data = one(&f, "select data from entity where id = ?1", vec![task]).await;
        let d: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(
            d["files"],
            serde_json::json!(["crates/hub/norn/src/x.rs", "docs/a.md"]),
            "{d}"
        );
        let head = head_id(&f, &p).await;
        let data = one(&f, "select data from entity where id = ?1", vec![head]).await;
        let d: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(
            d["owns"],
            serde_json::json!({"A": ["crates/hub/norn/", "docs/a.md"], "B": ["crates/hub/starf/"]}),
            "{d}"
        );
    })
}

/// A ledger with a moved-file map under two waves (the 2026-11-24 split's shape).
const MOVES: &str = "# L\n\n## Wave 3 — eykt\n\n- Moved (`git mv`): `clock.rs`, `disk.rs` -> `crates/hub/eykt/src/`. \
                     Stays: `stall.rs`.\n\n## Wave 4 — hattr\n\n- Moved (`git mv`):\n  - `ratatoskr/src/settings/load.rs` \
                     -> `crates/hub/hattr/src/load.rs`;\n- Notes: `a.rs` -> `b.rs` is no move.\n";

/// Pattern D. An adopted ledger's moved-file map becomes `move` records: one per file, with its wave and its plan,
/// a folder target keeping the file's name; a bullet that is no `Moved` one moves nothing.
#[test]
fn a_moved_file_map_becomes_move_records() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let plan = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        adopted(&f, "docs/plans/drgnx/w.ledger.md", MOVES).await;
        let head = head_id(&f, &plan).await;
        let moves = f.db.read(crate::records::moves::list).await.unwrap();
        let got: Vec<(&str, &str, &str)> = moves
            .iter()
            .map(|m| (m.from.as_str(), m.to.as_str(), m.wave.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("clock.rs", "crates/hub/eykt/src/clock.rs", "Wave 3"),
                ("disk.rs", "crates/hub/eykt/src/disk.rs", "Wave 3"),
                (
                    "ratatoskr/src/settings/load.rs",
                    "crates/hub/hattr/src/load.rs",
                    "Wave 4"
                ),
            ]
        );
        assert!(
            moves
                .iter()
                .all(|m| m.plan.as_deref() == Some(head.as_str()))
        );
    })
}

#[test]
fn a_plan_whose_records_are_deleted_is_left_out_of_both_runs() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = put(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let meta = TxMeta::new("user", Class::User, "test");
        crate::records::structure::apply_text(&f.db, &p, SMALL, meta)
            .await
            .unwrap();
        let ids: Vec<String> = crate::records::structure::pieces(&f.db, &p)
            .await
            .unwrap()
            .into_iter()
            .map(|x| x.id)
            .collect();
        f.db.write(TxMeta::new("user", Class::User, "test"), move |tx| {
            for id in &ids {
                let n = entity::by_id(tx.sql(), id)?
                    .ok_or_else(|| norn::store::CoordError::Refused("no piece".into()))?
                    .n;
                norn::recorded::retire(tx, n)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        for dry in [true, false] {
            let r = adopt(
                f.mirrors.lane(),
                &f.db,
                &f.root,
                std::slice::from_ref(&p),
                dry,
                false,
            )
            .await
            .unwrap();
            assert!(r.adopted.is_empty(), "dry {dry}: {:?}", r.adopted);
            assert_eq!(r.problems.len(), 1, "dry {dry}: {:?}", r.problems);
            assert!(
                r.problems[0].message.contains("deleted"),
                "{:?}",
                r.problems
            );
        }
    })
}

/// The mtime of the file at PATH set to an hour before now: the file is older than any record made in this test.
pub(crate) async fn backdate(path: &Path) {
    let hour = std::time::Duration::from_secs(3600);
    let before = eitri::fs::metadata_async(path)
        .await
        .unwrap()
        .modified()
        .unwrap()
        - hour;
    eitri::open_existing_async(path)
        .await
        .map_err(std::io::Error::from)
        .unwrap()
        .set_modified(before)
        .unwrap();
}

/// PATH, adopted or rehearsed: nothing is adopted, one problem names PIECE and says WHY, and the file keeps TEXT.
async fn left_alone(f: &Fix, p: &Path, text: &str, piece: &str, why: &str) {
    for dry in [true, false] {
        let r = adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            &[p.to_path_buf()],
            dry,
            false,
        )
        .await
        .unwrap();
        assert!(r.adopted.is_empty(), "dry {dry}: {:?}", r.adopted);
        assert_eq!(r.problems.len(), 1, "dry {dry}: {:?}", r.problems);
        let said = &r.problems[0].message;
        assert!(said.contains(why) && said.contains(piece), "{said}");
        assert_eq!(eitri::fs::read_to_string_async(p).await.unwrap(), text);
    }
}

/// SMALL at `w.md` with its records made and no mirror, as the import of the docs leaves a plan.
async fn imported(f: &Fix) -> PathBuf {
    let p = put(f, "docs/plans/drgnx/w.md", SMALL).await;
    let meta = TxMeta::new("user", Class::User, "test");
    crate::records::structure::apply_text(&f.db, &p, SMALL, meta)
        .await
        .unwrap();
    p
}

#[test]
fn a_plan_with_a_deleted_task_keeps_its_file_and_both_runs_name_the_task() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = imported(&f).await;
        let id = task_id(&f, &p, "2").await;
        let gone = id.clone();
        f.db.write(TxMeta::new("user", Class::User, "test"), move |tx| {
            let n = entity::by_id(tx.sql(), &gone)?
                .ok_or_else(|| norn::store::CoordError::Refused("no piece".into()))?
                .n;
            norn::recorded::retire(tx, n)?;
            Ok(())
        })
        .await
        .unwrap();
        left_alone(&f, &p, SMALL, &id, "deleted").await;
    })
}

#[test]
fn a_record_newer_than_the_plan_file_is_not_overwritten() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = imported(&f).await;
        backdate(&p).await;
        // a title, which the run writes; a task's status is its writer's and no run writes it
        set_field(
            &f,
            &p,
            "2",
            Changes {
                title: Some(Some("renamed".to_owned())),
                ..Default::default()
            },
        )
        .await;
        let id = task_id(&f, &p, "2").await;
        left_alone(&f, &p, SMALL, &id, "newer").await;
        let title = one(&f, "select title from entity where id = ?1", vec![id]).await;
        assert_eq!(title, "renamed");
    })
}

/// The guard of the rule: a file that was edited after its records were made is taken.  It only adds a line: a file
/// with no mirror takes no text away from a record.
#[test]
fn a_file_newer_than_its_records_is_adopted() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = imported(&f).await;
        let edited = SMALL.replace("- [ ] y\n", "- [ ] y\n- [ ] z\n");
        adopted(&f, "docs/plans/drgnx/w.md", &edited).await;
        let id = task_id(&f, &p, "2").await;
        let body = one(&f, "select body from entity where id = ?1", vec![id]).await;
        assert!(body.contains("- [ ] z"), "{body}");
    })
}

/// PATH adopted, or rehearsed when DRY.
async fn report(f: &Fix, p: &Path, dry: bool) -> AdoptReport {
    adopt(
        f.mirrors.lane(),
        &f.db,
        &f.root,
        &[p.to_path_buf()],
        dry,
        false,
    )
    .await
    .unwrap()
}

/// The plan SMALL adopted, task 1 then done in the records and the mirror rendered: its path and the text the file had.
async fn moved_on(f: &Fix) -> (PathBuf, String) {
    let p = adopted(f, "docs/plans/drgnx/w.md", SMALL).await;
    let first = eitri::fs::read_to_string_async(&p).await.unwrap();
    set_status(f, &p, "1", "done").await;
    crate::records::mirror::records_changed(f.mirrors.lane(), &f.db, &p)
        .await
        .unwrap();
    assert_ne!(eitri::fs::read_to_string_async(&p).await.unwrap(), first);
    (p, first)
}

/// The mirror's own path holds an earlier render; adopt does not go around it.
#[test]
fn an_old_text_of_a_live_mirror_is_not_taken_back() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, first) = moved_on(&f).await;
        eitri::fs::write_async(&p, first.clone()).await.unwrap();
        left_alone(&f, &p, &first, "", "a mirror already").await;
        assert_eq!(status(&f, &p, "1").await, "done");
    })
}

#[test]
fn an_ended_mirrors_own_text_does_not_take_the_records_back() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let (p, first) = moved_on(&f).await;
        let why = crate::records::mirror::DetachWhy::Forgot;
        crate::records::mirror::forget(f.mirrors.lane(), &f.db, &p, why)
            .await
            .unwrap();
        eitri::fs::write_async(&p, first.clone()).await.unwrap();
        let r = report(&f, &p, false).await;
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert!(r.adopted[0].updated.is_empty(), "{:?}", r.adopted);
        assert_eq!(status(&f, &p, "1").await, "done");
        assert_ne!(eitri::fs::read_to_string_async(&p).await.unwrap(), first);
    })
}

/// With no mirror, only the file's time says that it is newer: it takes no state from a record.
#[test]
fn a_file_that_was_never_a_mirror_takes_no_state_from_a_record() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = imported(&f).await;
        set_status(&f, &p, "1", "done").await;
        let edited = SMALL.replace("- [ ] x\n", "- [ ] x\n- [ ] w\n");
        eitri::fs::write_async(&p, edited.clone()).await.unwrap();
        let later = eitri::fs::metadata_async(&p)
            .await
            .unwrap()
            .modified()
            .unwrap()
            + std::time::Duration::from_secs(3600);
        eitri::open_existing_async(&p)
            .await
            .map_err(std::io::Error::from)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let id = task_id(&f, &p, "1").await;
        left_alone(
            &f,
            &p,
            &edited,
            &id,
            "would change their state or lose text",
        )
        .await;
        assert_eq!(status(&f, &p, "1").await, "done");
    })
}

/// A dry run does all that the real run does and then takes it back: it names the same records and the same effects,
/// and leaves the file, the records and the mirrors as they were.
#[test]
fn a_dry_run_reports_what_the_real_run_does_and_writes_nothing() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let text = "# B\n\n### Task 1: a\n\n**Status:** blocked — needs the key\n\n- [ ] x\n";
        let p = put(&f, "docs/plans/drgnx/b.md", text).await;
        let dry = report(&f, &p, true).await;
        assert_eq!(eitri::fs::read_to_string_async(&p).await.unwrap(), text);
        let records = "select cast(count(*) as text) from entity where kind = 'task'";
        assert_eq!(one(&f, records, Vec::new()).await, "0");
        assert!(
            crate::records::mirror::state(&f.db, &p)
                .await
                .unwrap()
                .is_none()
        );
        let real = report(&f, &p, false).await;
        assert!(real.problems.is_empty(), "{:?}", real.problems);
        assert_eq!(dry.adopted[0].created, real.adopted[0].created);
        assert_eq!(dry.adopted[0].effects, real.adopted[0].effects);
        assert!(!real.adopted[0].effects.is_empty(), "{:?}", real.adopted);
    })
}

/// A plan that an adopt writes again, so its run passes every step of a render.
const BLOCKED: &str = "# B\n\n### Task 1: a\n\n**Status:** blocked — needs the key\n\n- [ ] x\n";

/// The user saves P at STEP of the next work on it, with SAVED.
fn save_at(f: &Fix, p: &Path, step: crate::records::mirror::Step, saved: &str) {
    let (at, saved) = (p.to_path_buf(), saved.to_owned());
    crate::records::mirror::on_step(f.mirrors.lane(), p, step, move || {
        let (at, saved) = (at.clone(), saved.clone());
        async move {
            eitri::fs::write_async(&at, saved).await.unwrap();
            crate::records::mirror::Hook::Go
        }
    });
}

/// Whether the file at P, or a save file beside it, holds LINE.
async fn kept_somewhere(p: &Path, line: &str) -> bool {
    let dir = p.parent().unwrap().to_path_buf();
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    let found = crate::clock::blocking(move |b| {
        eitri::fs::read_dir(b, &dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|f| f.to_string_lossy().contains(name.as_str()))
            .filter_map(|f| eitri::fs::read_to_string(b, f).ok())
            .collect::<Vec<_>>()
    })
    .await
    .unwrap();
    found.iter().any(|t| t.contains(line))
}

/// A save between the read of the file and the transaction: nothing is taken and the file is left alone.
#[test]
fn a_save_after_the_read_refuses_the_adopt() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = put(&f, "docs/plans/drgnx/b.md", BLOCKED).await;
        let saved = format!("{BLOCKED}- [ ] saved\n");
        save_at(&f, &p, crate::records::mirror::Step::AdoptRead, &saved);
        let r = report(&f, &p, false).await;
        assert!(r.adopted.is_empty(), "{:?}", r.adopted);
        assert!(
            format!("{:?}", r.problems).contains("the file changed: run again"),
            "{:?}",
            r.problems
        );
        assert_eq!(eitri::fs::read_to_string_async(&p).await.unwrap(), saved);
        let records = "select cast(count(*) as text) from entity where kind in ('task', 'plan')";
        assert_eq!(one(&f, records, Vec::new()).await, "0");
    })
}

/// A save between the transaction and the swap is never written over and lost.
#[test]
fn a_save_between_the_transaction_and_the_swap_is_kept() {
    use crate::records::mirror::Step;
    for step in [Step::RenderingCommitted, Step::BeforeSwap] {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = put(&f, "docs/plans/drgnx/b.md", BLOCKED).await;
            save_at(&f, &p, step, &format!("{BLOCKED}- [ ] saved\n"));
            let r = report(&f, &p, false).await;
            // in the file or a save file, or held by the mirror for the user: never gone
            let sql = "select cast(count(*) as text) from mirror_edit where instr(text, '- [ ] saved') > 0";
            let held = one(&f, sql, Vec::new()).await;
            let file = eitri::fs::read_to_string_async(&p).await.unwrap();
            let state = crate::records::mirror::state(&f.db, &p).await.unwrap();
            assert!(
                held != "0" || kept_somewhere(&p, "- [ ] saved").await,
                "{step:?}: {held} {state:?} {:?}\n{file}",
                r.problems
            );
        })
    }
}
