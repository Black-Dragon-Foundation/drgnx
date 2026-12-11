//! Births through the importer and adoption: an imported file's task is born in its file's state, a re-import's
//! status change is the file's event through the task's writer, and a kept wait becomes a wait at adoption.
//!
//! test-pattern: D (a real store and org folder from `fixture::fix`, the importer and `adopt` as the hub runs them).

use super::fixture::{Fix, fixed};
use serde_json::{Value, json};

const REL: &str = "docs/plans/drgnx/births.md";

async fn write(f: &Fix, text: &str) {
    let p = f.root.join(REL);
    eitri::fs::create_dir_all_async(p.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(&p, text.to_owned()).await.unwrap();
}

/// Task NUMBER of the file: its id, status and data.
async fn task(f: &Fix, number: &'static str) -> (String, String, Value) {
    f.db.read(move |c| {
        Ok(c.query_row(
            "select id, status, data from entity where kind = 'task' and retired_tx is null \
             and json_extract(data, '$.number') = ?1 and json_extract(data, '$.records.file') like '%/births.md'",
            [number],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(Value::Null),
                ))
            },
        )?)
    })
    .await
    .unwrap()
}

/// The task events of ID with op OP.
async fn events(f: &Fix, id: &str, op: &'static str) -> i64 {
    let id = id.to_owned();
    f.db.read(move |c| {
        Ok(c.query_row(
            "select count(*) from event where kind = 'task' and task = ?1 and json_extract(data, '$.op') = ?2",
            (id, op),
            |r| r.get(0),
        )?)
    })
    .await
    .unwrap()
}

/// Q2: an imported file's task is born in the state its file says: `data.state` written and its event row there
/// from birth.
#[test]
fn an_imported_files_task_is_born_with_its_state_and_event_row() {
    saman::block_on_current(async move {
        let f = fixed().await;
        write(
            &f,
            "# B\n\n### Task 1: a\n\n**Status:** done — merged\n\n- [x] x\n",
        )
        .await;
        f.import(None, false).await;
        let (id, status, data) = task(&f, "1").await;
        assert_eq!(status, "done");
        assert!(data["state"].is_object(), "born with data.state: {data}");
        assert_eq!(events(&f, &id, "create").await, 1);
    })
}

/// Q2: re-importing a file whose task went from open to done moves the task through its writer (the file's event),
/// with an event row; no direct status write.
#[test]
fn a_reimport_moves_a_task_through_its_writer() {
    saman::block_on_current(async move {
        let f = fixed().await;
        write(&f, "# B\n\n### Task 1: a\n\n- [ ] x\n").await;
        f.import(None, false).await;
        let (id, status, _) = task(&f, "1").await;
        assert_eq!(status, "open");
        write(
            &f,
            "# B\n\n### Task 1: a\n\n**Status:** done — merged\n\n- [x] x\n",
        )
        .await;
        f.import(None, false).await;
        let (_, status, data) = task(&f, "1").await;
        assert_eq!(status, "done");
        assert_eq!(
            data["state"]["by"],
            json!(f.root.join(REL).to_string_lossy())
        );
        assert_eq!(events(&f, &id, "file").await, 1);
    })
}

/// Q2: an imported `waiting — on T` task is open with its word kept while the file is only imported (no bound on a
/// file the hub does not own), and becomes a wait on T at adoption, in the adoption's own move.
#[test]
fn an_imported_wait_becomes_a_wait_at_adoption_not_before() {
    saman::block_on_current(async move {
        let f = fixed().await;
        write(
            &f,
            "# B\n\n### Task 1: a\n\n- [ ] x\n\n### Task 2: b\n\n- [ ] y\n",
        )
        .await;
        f.import(None, false).await;
        let (first, _, _) = task(&f, "1").await;
        write(
            &f,
            &format!(
                "# B\n\n### Task 1: a\n\n- [ ] x\n\n### Task 2: b\n\n**Status:** waiting — on {first}\n\n- [ ] y\n"
            ),
        )
        .await;
        f.import(None, false).await;
        let (_, status, data) = task(&f, "2").await;
        assert_eq!(status, "open", "no wait on a file only imported: {data}");
        assert_eq!(data["records"]["status_word"], json!("waiting"));
        let p = f.root.join(REL);
        super::adopt::adopt(f.mirrors.lane(), &f.db, &f.root, &[p], false, false)
            .await
            .unwrap();
        let (_, status, data) = task(&f, "2").await;
        assert_eq!(status, "waiting", "{data}");
        assert_eq!(data["state"]["on"][1], json!(first), "{data}");
    })
}
