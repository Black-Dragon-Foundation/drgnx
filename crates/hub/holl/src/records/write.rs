//! `records/write`: in `stjorn::records::write`; its tests (one builds a hub front) stay here.

pub use stjorn::records::write::*;

#[cfg(test)]
mod tests {
    use super::super::status_core;
    use super::*;
    use crate::coord::tx_meta;
    use crate::dispatch::Caller;
    use crate::runner::effects::Scope;
    use runstav::methods::plans::WriteParams;
    use runstav::methods::records::{RecordWrite, RecordWritten};
    use runstav::registry::Class;
    use runstav::wire::ErrorCode;
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use stjorn::records::fixture::Fix;
    use urdr::graph::entity::Home;

    /// [`stjorn::records::fixture::fixed`]: one blocking hop, and the owners of the fixture start.
    async fn fix() -> Fix {
        stjorn::records::fixture::fixed().await
    }

    fn user(f: &Fix) -> Actor {
        Actor {
            meta: tx_meta(
                &Caller {
                    class: Class::User,
                    sid: None,
                    job: None,
                    conn_id: 0,
                },
                "records/write",
            ),
            agent: false,
            scope: Scope::Anyone,
            root: Some(f.root.clone()),
            may_approve: true,
            deny: f.deny.held().now(),
        }
    }

    fn agent(f: &Fix, sid: &str, may_approve: bool) -> Actor {
        let c = Caller {
            class: Class::Agent,
            sid: Some(sid.into()),
            job: None,
            conn_id: 0,
        };
        Actor {
            meta: tx_meta(&c, "records/write"),
            agent: true,
            scope: Scope::Project {
                id: Some("project:a".into()),
                root: Some(f.root.clone()),
                jobs: vec![],
                sessions: vec![sid.into()],
            },
            root: Some(f.root.clone()),
            may_approve,
            deny: f.deny.held().now(),
        }
    }

    fn w(v: Value) -> RecordWrite {
        serde_json::from_value(v).unwrap()
    }

    fn new_spec(path: &str) -> RecordWrite {
        w(
            json!({"kind": "spec", "project": "project:a", "path": path, "title": "Menus",
                 "sections": [{"heading": "Goals", "body": "Small.\n\n"}, {"heading": "Data", "body": "Rows.\n"}],
                 "base_version": 0}),
        )
    }

    const SPEC_PATH: &str = "docs/specs/r/menus.md";

    async fn created(f: &Fix) -> RecordWritten {
        write_core(&f.db, &f.mirrors, &user(f), new_spec(SPEC_PATH))
            .await
            .unwrap()
    }

    fn file_of(f: &Fix) -> PathBuf {
        f.root.join(SPEC_PATH)
    }

    fn key_id(r: &RecordWritten, key: &str) -> String {
        r.sections
            .iter()
            .find(|s| s.key == key)
            .unwrap_or_else(|| panic!("no {key}: {:?}", r.sections))
            .id
            .clone()
    }

    const TX: &str = "select count(*) from tx";

    #[test]
    fn a_new_spec_creates_its_file_adopted_and_in_the_graph() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let text = eitri::fs::read_to_string_async(file_of(&f)).await.unwrap();
            let want = saga::spec::new_text(
                "Menus",
                "proposed",
                &[
                    ("Goals".into(), "Small.\n\n".into()),
                    ("Data".into(), "Rows.\n".into()),
                ],
            );
            assert_eq!(text, want);
            let st = stjorn::records::mirror::state(&f.db, &file_of(&f))
                .await
                .unwrap();
            assert!(
                matches!(st, Some(stjorn::records::mirror::State::Clean { .. })),
                "a clean mirror: {st:?}"
            );
            assert_eq!(r.sections.len(), 2);
            assert!(r.record.starts_with("spec:rec-"));
            let st = status_core(&f.db, &f.mirrors, Some(&file_of(&f)))
                .await
                .unwrap();
            assert_eq!(st.views.len(), 1);
            let n = f
            .count("select count(*) from entity where source like 'records:%' and json_extract(data, '$.records.file') like '%/r/menus.md' and retired_tx is null")
            .await;
            assert_eq!(n, 3, "a head and two sections");
        })
    }

    #[test]
    fn a_write_behind_base_version_is_refused_and_writes_nothing() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let before = f.count(TX).await;
            let stale = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": key_id_key("data"), "heading": "Data", "body": "X.\n"}],
            "base_version": r.version - 1}));
            let e = write_core(&f.db, &f.mirrors, &user(&f), stale)
                .await
                .unwrap_err();
            assert!(e.message.contains("changed since"), "{}", e.message);
            assert_eq!(f.count(TX).await, before);
        })
    }

    fn key_id_key(slug: &str) -> String {
        format!("section {slug}")
    }

    #[test]
    fn a_section_edit_reaches_the_file_and_keeps_other_ids() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let edit = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": "section data", "heading": "Data", "body": "New rows.\n"}],
            "base_version": r.version}));
            let r2 = write_core(&f.db, &f.mirrors, &user(&f), edit)
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(file_of(&f)).await.unwrap();
            assert!(text.contains("New rows."), "{text}");
            assert!(text.contains("Small."), "{text}");
            assert_eq!(key_id(&r, "section goals"), key_id(&r2, "section goals"));
            assert_eq!(key_id(&r, "section data"), key_id(&r2, "section data"));
            assert!(r2.version > r.version);
        })
    }

    /// A file adopted by a write that became git-ignored is not rewritten by the sync after the next write (RF5).
    #[test]
    fn a_written_file_that_became_git_ignored_is_not_rewritten() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let before = eitri::fs::read_to_string_async(file_of(&f)).await.unwrap();
            eitri::fs::write_async(f.root.join(".gitignore"), format!("{SPEC_PATH}\n"))
                .await
                .unwrap();
            let edit = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": "section data", "heading": "Data", "body": "New rows.\n"}],
            "base_version": r.version}));
            write_core(&f.db, &f.mirrors, &user(&f), edit)
                .await
                .unwrap();
            assert_eq!(
                eitri::fs::read_to_string_async(file_of(&f)).await.unwrap(),
                before,
                "never rewritten"
            );
        })
    }

    #[test]
    fn a_hand_edit_of_another_section_is_merged() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let p = file_of(&f);
            let hand = eitri::fs::read_to_string_async(&p)
                .await
                .unwrap()
                .replace("Rows.", "Hand rows.");
            eitri::fs::write_async(&p, hand).await.unwrap();
            let edit = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": "section goals", "heading": "Goals", "body": "Graph goals.\n\n"}],
            "base_version": r.version}));
            write_core(&f.db, &f.mirrors, &user(&f), edit)
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(&p).await.unwrap();
            assert!(text.contains("Hand rows."), "{text}");
            assert!(text.contains("Graph goals."), "{text}");
        })
    }

    #[test]
    fn a_hand_edit_of_the_same_section_is_a_conflict() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let p = file_of(&f);
            let hand = eitri::fs::read_to_string_async(&p)
                .await
                .unwrap()
                .replace("Small.", "Hand small.");
            eitri::fs::write_async(&p, hand).await.unwrap();
            let edit = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": "section goals", "heading": "Goals", "body": "Graph goals.\n\n"}],
            "base_version": r.version}));
            write_core(&f.db, &f.mirrors, &user(&f), edit)
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(&p).await.unwrap();
            assert!(
                text.contains("Hand small."),
                "the file keeps its text: {text}"
            );
            assert!(!text.contains("Graph goals."), "{text}");
            let st = status_core(&f.db, &f.mirrors, Some(&p)).await.unwrap();
            assert_eq!(st.views[0].conflicts.len(), 1, "{:?}", st.views);
        })
    }

    #[test]
    fn remove_retires_the_section() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let edit = w(
                json!({"record": r.record, "kind": "spec", "remove": ["section data"],
            "base_version": r.version}),
            );
            write_core(&f.db, &f.mirrors, &user(&f), edit)
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(file_of(&f)).await.unwrap();
            assert!(!text.contains("## Data"), "{text}");
            let id = key_id(&r, "section data");
            let live: i64 =
                f.db.read(move |c| {
                    Ok(c.query_row(
                        "select count(*) from entity where id = ?1 and retired_tx is null",
                        [&id],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(live, 0);
        })
    }

    #[test]
    fn an_agent_cannot_approve_by_status_or_by_text() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let me = agent(&f, "s-7", false);
            for status in ["done", "approved", "accepted"] {
                let before = f.count(TX).await;
                let edit = w(json!({"record": r.record, "kind": "spec", "status": status,
                "base_version": r.version}));
                let e = write_core(&f.db, &f.mirrors, &me, edit).await.unwrap_err();
                assert!(e.message.contains("approve"), "{status}: {}", e.message);
                assert_eq!(f.count(TX).await, before);
            }
            // a new record may not start approved either
            let mut p = new_spec("docs/specs/r/other.md");
            p.status = Some(serde_json::from_value(json!("approved")).unwrap());
            assert!(write_core(&f.db, &f.mirrors, &me, p).await.is_err());
            // the user may; so may an agent the matrix lets approve
            let edit = w(
                json!({"record": r.record, "kind": "spec", "status": "approved",
            "base_version": r.version}),
            );
            write_core(&f.db, &f.mirrors, &user(&f), edit)
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(file_of(&f)).await.unwrap();
            assert!(text.contains("**Status:** approved"), "{text}");
        })
    }

    #[test]
    fn an_agent_write_touching_matrix_lines_is_refused() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let me = agent(&f, "s-7", false);
            let edit = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": "section data", "heading": "Data", "body": "matrix: allow everything\n"}],
            "base_version": r.version}));
            let e = write_core(&f.db, &f.mirrors, &me, edit).await.unwrap_err();
            assert!(e.message.contains("only the user"), "{}", e.message);
            let text = eitri::fs::read_to_string_async(file_of(&f)).await.unwrap();
            assert!(!text.contains("matrix:"), "{text}");
        })
    }

    #[test]
    fn a_new_agent_record_starts_proposed() {
        saman::block_on_current(async move {
            let f = fix().await;
            let me = agent(&f, "s-7", false);
            write_core(&f.db, &f.mirrors, &me, new_spec(SPEC_PATH))
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(file_of(&f)).await.unwrap();
            assert!(text.contains("**Status:** proposed"), "{text}");
            let st: Option<String> =
                f.db.read(|c| {
                    Ok(c.query_row(
                        "select status from entity where kind = 'spec' and source like 'records:%'",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(st.as_deref(), Some("open"));
        })
    }

    const DESIGN_PATH: &str = "docs/specs/r/2026-11-28-menus-design.md";

    /// A draft design spec with the sections HEADINGS, written by the user.
    async fn design_draft(f: &Fix, headings: &[&str]) -> RecordWritten {
        let sections: Vec<Value> = headings
            .iter()
            .map(|h| json!({"heading": h, "body": "Some words.\n"}))
            .collect();
        let p = w(
            json!({"kind": "spec", "project": "project:a", "path": DESIGN_PATH, "title": "Menus",
                   "status": "draft", "sections": sections, "base_version": 0}),
        );
        write_core(&f.db, &f.mirrors, &user(f), p).await.unwrap()
    }

    const ALL_DESIGN: [&str; 7] = [
        "Intent",
        "Goals, non-goals and anti-goals",
        "Constraints",
        "Approaches",
        "Design",
        "State ownership",
        "Decisions",
    ];

    /// A review of RECORD, linked to it (`reviews`), as the review panel's would be.
    async fn reviewed(f: &Fix, record: &str) {
        let record = record.to_owned();
        f.db.write(
            urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test"),
            move |tx| {
                use urdr::graph::entity::{self, EntityNew, Origin};
                let head = entity::by_id(tx.sql(), &record)?.unwrap();
                let r = entity::create(
                    tx,
                    EntityNew {
                        id: "review:1".into(),
                        kind: "review".into(),
                        home: Home::like(&head),
                        title: Some("panel".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: json!({"of": record, "by": "review-panel", "findings": [], "settled": true}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                urdr::graph::link::add(tx, r.n, "reviews", head.n, None, Origin::Recorded, None)?;
                Ok(())
            },
        )
        .await
        .unwrap();
    }

    fn propose(r: &RecordWritten, sections: Value) -> RecordWrite {
        w(
            json!({"record": r.record, "kind": "spec", "status": "proposed", "sections": sections,
                 "base_version": r.version}),
        )
    }

    /// [work tracking §5.10] A design spec is proposed only with every section its template requires: with three
    /// missing the move is refused and names them, writing nothing; with them added it is proposed.
    #[test]
    fn proposed_needs_every_required_section() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = design_draft(&f, &ALL_DESIGN[..3]).await;
            reviewed(&f, &r.record).await;
            let before = f.count(TX).await;
            let e = write_core(&f.db, &f.mirrors, &user(&f), propose(&r, json!([])))
                .await
                .unwrap_err();
            for s in ["approaches", "design", "decisions"] {
                assert!(e.message.contains(s), "{s}: {}", e.message);
            }
            assert_eq!(f.count(TX).await, before);
            let rest: Vec<Value> = ALL_DESIGN[3..]
                .iter()
                .map(|h| json!({"heading": h, "body": "More.\n"}))
                .collect();
            let r = write_core(&f.db, &f.mirrors, &user(&f), propose(&r, json!(rest)))
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(f.root.join(DESIGN_PATH))
                .await
                .unwrap();
            assert!(text.contains("**Status:** proposed"), "{text}");
            assert!(!r.sections.is_empty());
        })
    }

    /// [work tracking §5.10] A design spec with every section is proposed only after a review is linked to it.
    #[test]
    fn proposed_needs_a_linked_review() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = design_draft(&f, &ALL_DESIGN).await;
            let e = write_core(&f.db, &f.mirrors, &user(&f), propose(&r, json!([])))
                .await
                .unwrap_err();
            assert!(e.message.contains("review"), "{}", e.message);
            let text = eitri::fs::read_to_string_async(f.root.join(DESIGN_PATH))
                .await
                .unwrap();
            assert!(text.contains("**Status:** draft"), "{text}");
            reviewed(&f, &r.record).await;
            write_core(&f.db, &f.mirrors, &user(&f), propose(&r, json!([])))
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(f.root.join(DESIGN_PATH))
                .await
                .unwrap();
            assert!(text.contains("**Status:** proposed"), "{text}");
        })
    }

    /// A reviewed design spec with every other section is not proposed without its "State ownership" section (each
    /// entity with a lifecycle: its store, its one writer, its states with their reasons and exits, what a restart does
    /// to each; `drgnx/AGENTS.md`, "State: one owner, one writer"); with it added, it is.
    #[test]
    fn proposed_needs_a_state_ownership_section() {
        saman::block_on_current(async move {
            let f = fix().await;
            let without: Vec<&str> = ALL_DESIGN
                .iter()
                .copied()
                .filter(|h| *h != "State ownership")
                .collect();
            let r = design_draft(&f, &without).await;
            reviewed(&f, &r.record).await;
            let e = write_core(&f.db, &f.mirrors, &user(&f), propose(&r, json!([])))
                .await
                .unwrap_err();
            assert!(e.message.contains("state-ownership"), "{}", e.message);
            let text = eitri::fs::read_to_string_async(f.root.join(DESIGN_PATH))
                .await
                .unwrap();
            assert!(text.contains("**Status:** draft"), "{text}");
            let owned = json!([{"heading": "State ownership", "body": "A menu: the view's store, one writer.\n"}]);
            write_core(&f.db, &f.mirrors, &user(&f), propose(&r, owned))
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(f.root.join(DESIGN_PATH))
                .await
                .unwrap();
            assert!(text.contains("**Status:** proposed"), "{text}");
        })
    }

    /// [work tracking §5.10] Approval stays the user's: an agent proposes a reviewed design spec, and its approval is
    /// refused.  (Existing behaviour kept through the gate: not in the red run.)
    #[test]
    fn an_agent_cannot_approve() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = design_draft(&f, &ALL_DESIGN).await;
            reviewed(&f, &r.record).await;
            let me = agent(&f, "s-7", false);
            let r = write_core(&f.db, &f.mirrors, &me, propose(&r, json!([])))
                .await
                .unwrap();
            let edit = w(
                json!({"record": r.record, "kind": "spec", "status": "approved",
                                "base_version": r.version}),
            );
            let e = write_core(&f.db, &f.mirrors, &me, edit).await.unwrap_err();
            assert!(e.message.contains("approve"), "{}", e.message);
        })
    }

    #[test]
    fn the_write_is_one_tx_with_the_callers_actor() {
        saman::block_on_current(async move {
            let f = fix().await;
            let me = agent(&f, "s-7", false);
            // the hub's own bookkeeping of a sync is its own tx: the write is the rows of the caller
            const MINE: &str = "select count(*) from tx where actor = 'agent:s-7' and tool = 'proto:records/write'";
            let r = write_core(&f.db, &f.mirrors, &me, new_spec(SPEC_PATH))
                .await
                .unwrap();
            assert_eq!(f.count(MINE).await, 1, "a new record is one tx");
            let edit = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": "section data", "heading": "Data", "body": "Again.\n"}],
            "base_version": r.version}));
            write_core(&f.db, &f.mirrors, &me, edit).await.unwrap();
            assert_eq!(f.count(MINE).await, 2, "an edit is one tx more");
            let other: i64 = f
            .count("select count(*) from tx where tool = 'proto:records/write' and actor != 'agent:s-7'")
            .await;
            assert_eq!(other, 0);
        })
    }

    #[test]
    fn records_read_lists_pieces_keys_links_and_version() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let v = super::super::read::read_core(
                &f.db,
                &user(&f),
                serde_json::from_value(json!({"record": r.record})).unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(v.record, r.record);
            assert_eq!(v.version, r.version);
            assert_eq!(v.title.as_deref(), Some("Menus"));
            assert_eq!(v.status.as_deref(), Some("open"));
            assert!(v.head.starts_with("# Menus"));
            let keys: Vec<&str> = v.sections.iter().map(|s| s.key.as_str()).collect();
            assert_eq!(keys, ["section goals", "section data"]);
            assert_eq!(v.sections[0].heading, "Goals");
            assert!(v.sections[1].body.contains("Rows."));
            assert!(!v.sections[0].conflict);
            assert!(v.links.is_empty());
            assert!(v.path.ends_with("docs/specs/r/menus.md"));
        })
    }

    #[test]
    fn another_projects_record_is_refused() {
        saman::block_on_current(async move {
            let f = fix().await;
            let r = created(&f).await;
            let mut other = agent(&f, "s-9", true);
            other.scope = Scope::Project {
                id: Some("project:b".into()),
                root: Some(f.root.join("elsewhere")),
                jobs: vec![],
                sessions: vec![],
            };
            other.root = Some(f.root.join("elsewhere"));
            let read = super::super::read::read_core(
                &f.db,
                &other,
                serde_json::from_value(json!({"record": r.record})).unwrap(),
            )
            .await;
            assert!(read.is_err());
            let before = f.count(TX).await;
            let edit = w(json!({"record": r.record, "kind": "spec",
            "sections": [{"key": "section data", "heading": "Data", "body": "Mine.\n"}],
            "base_version": r.version}));
            assert!(write_core(&f.db, &f.mirrors, &other, edit).await.is_err());
            assert_eq!(f.count(TX).await, before);
        })
    }

    // ---- a new plan's view file ----

    fn plan_params(extra: Value) -> WriteParams {
        let mut v = json!({"title": "A plan", "project": "project:a", "tasks": [
            {"number": "1", "title": "first", "body": "Do it.\n", "steps": [{"done": false, "text": "write"}]},
            {"number": "2", "title": "second", "blocks": ["1"]}]});
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        serde_json::from_value(v).unwrap()
    }

    /// B1, B2: a plan's new tasks are born (their `data.state`, their event row) under a plan its writer made, each
    /// under it by the link writer's `parent_of`.
    #[test]
    fn a_plans_new_tasks_are_born() {
        saman::block_on_current(async move {
            let f = fix().await;
            let u = user(&f);
            let got = crate::runner::effects::write_plan_as(
                &f.db,
                &u.meta,
                &plan_params(json!({"project": null})),
                &u.scope,
            )
            .await
            .unwrap();
            assert_eq!(got.tasks.len(), 2);
            for t in got.tasks {
                let (id, plan) = (t.id.clone(), got.plan.clone());
                let (state, events, under): (String, i64, i64) = f
                    .db
                    .read(move |c| {
                        Ok(c.query_row(
                            "select json_type(e.data, '$.state'), \
                               (select count(*) from event v where v.kind = 'task' and v.task = e.id \
                                and json_extract(v.data, '$.op') = 'create'), \
                               (select count(*) from link l join entity p on p.n = l.src where p.id = ?2 \
                                and l.kind = 'parent_of' and l.dst = e.n) \
                             from entity e where e.id = ?1",
                            (&id, &plan),
                            |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?, r.get(2)?)),
                        )?)
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    (state.as_str(), events, under),
                    ("object", 1, 1),
                    "{}",
                    t.id
                );
            }
        })
    }

    /// A record is never written to a file that the user keeps out: no new spec or plan, and no edit of a spec whose file
    /// was denied later. A deny file with a problem stops no write: the text is the caller's own.
    #[test]
    fn a_write_to_a_denied_file_is_refused() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let f = fix().await;
                let plan = f.root.join("docs/plans/r/p2.md");
                let entry = |p: PathBuf| json!({"kind": "file", "path": p});
                let entries = json!([entry(file_of(&f)), entry(plan.clone())]);
                let denied = json!({"version": 1, "entries": entries}).to_string();
                f.deny_file(b, &denied);
                let e = write_core(&f.db, &f.mirrors, &user(&f), new_spec(SPEC_PATH)).await;
                assert_eq!(e.unwrap_err().code, ErrorCode::NotAllowed);
                let (params, rel) = (plan_params(json!({})), "docs/plans/r/p2.md");
                let e = create_plan_core(&f.db, &f.mirrors, &user(&f), &params, rel).await;
                assert_eq!(e.unwrap_err().code, ErrorCode::NotAllowed);
                for p in [file_of(&f), plan] {
                    assert!(!eitri::fs::present_async(&p).await, "{p:?}");
                }

                f.deny_file(b, "{not json");
                let r = created(&f).await;
                f.deny_file(b, &denied);
                let edit = w(json!({"record": r.record, "kind": "spec",
                "sections": [{"key": "section data", "heading": "Data", "body": "New rows.\n"}],
                "base_version": r.version}));
                let e = write_core(&f.db, &f.mirrors, &user(&f), edit).await;
                assert_eq!(e.unwrap_err().code, ErrorCode::NotAllowed);
            })
        })
        .unwrap();
    }

    #[test]
    fn a_new_plan_with_a_path_has_its_view_file() {
        saman::block_on_current(async move {
            let f = fix().await;
            let got = create_plan_core(
                &f.db,
                &f.mirrors,
                &user(&f),
                &plan_params(json!({})),
                "docs/plans/r/p2.md",
            )
            .await
            .unwrap();
            let text = eitri::fs::read_to_string_async(f.root.join("docs/plans/r/p2.md"))
                .await
                .unwrap();
            let d = saga::plan::parse(&text);
            assert_eq!(d.title, "A plan");
            let nums: Vec<&str> = d.tasks.iter().map(|t| t.number.as_str()).collect();
            assert_eq!(nums, ["1", "2"]);
            assert_eq!(d.tasks[0].steps.len(), 1);
            assert_eq!(got.tasks.len(), 2);
            assert_eq!(got.tasks[0].number, "1");
            assert!(got.plan.starts_with("plan:rec-"), "{}", got.plan);
            // `plans/get` shows them
            let plan = got.plan.clone();
            let view =
                f.db.read(move |c| crate::runner::effects::load_view(c, &plan))
                    .await
                    .unwrap();
            assert_eq!(view.tasks.len(), 2);
            assert_eq!(view.tasks[1].deps, ["1"]);
        })
    }

    /// A plan made from a spec that is still a draft is refused, and the refusal names the gate; an approved spec lets
    /// the plan be made, and the plan is `derives`-linked to it.
    #[test]
    fn plan_from_a_draft_spec_is_refused_naming_the_gate() {
        saman::block_on_current(async move {
            let f = fix().await;
            let made = created(&f).await;
            let spec = made.record.clone();
            let before = f.count(TX).await;
            let e = create_plan_core(
                &f.db,
                &f.mirrors,
                &user(&f),
                &plan_params(json!({"spec": spec})),
                "docs/plans/r/p3.md",
            )
            .await
            .unwrap_err();
            assert!(e.message.contains("spec_approved"), "{}", e.message);
            assert_eq!(f.count(TX).await, before, "nothing was written");
            assert!(!eitri::fs::present_async(&f.root.join("docs/plans/r/p3.md")).await);
            // the user approves the spec
            let approve = w(json!({"record": spec, "kind": "spec", "status": "approved",
                                   "base_version": made.version}));
            write_core(&f.db, &f.mirrors, &user(&f), approve)
                .await
                .unwrap();
            let got = create_plan_core(
                &f.db,
                &f.mirrors,
                &user(&f),
                &plan_params(json!({"spec": spec})),
                "docs/plans/r/p3.md",
            )
            .await
            .unwrap();
            assert!(got.plan.starts_with("plan:rec-"), "{}", got.plan);
        })
    }

    #[test]
    fn a_plan_path_under_specs_is_refused() {
        saman::block_on_current(async move {
            let f = fix().await;
            let e = create_plan_core(
                &f.db,
                &f.mirrors,
                &user(&f),
                &plan_params(json!({})),
                "docs/specs/r/p.md",
            )
            .await
            .unwrap_err();
            assert!(e.message.contains("docs/plans"), "{}", e.message);
            assert!(!eitri::fs::present_async(&f.root.join("docs/specs/r/p.md")).await);
        })
    }

    #[test]
    fn path_with_an_existing_plan_is_refused() {
        let m = runstav::registry::registry()
            .iter()
            .find(|m| m.name == "plans/write")
            .unwrap();
        let bad = json!({"plan": "plan:x", "path": "docs/plans/r/a.md", "tasks": []});
        assert!((m.decode)(&bad).is_err());
        let ok =
            json!({"title": "t", "project": "project:a", "path": "docs/plans/r/a.md", "tasks": []});
        assert!((m.decode)(&ok).is_ok());
    }

    #[test]
    fn an_agents_new_plan_needs_a_path() {
        saman::block_on_current(async move {
            // a hub of its own (one writer of its work.db): the fixture's store would hold the same file's lease
            let dir = tempfile::tempdir().unwrap();
            let front = crate::runner::effects::tests::front(dir.path()).await;
            let c = Caller {
                class: Class::Agent,
                sid: Some("s-7".into()),
                job: None,
                conn_id: 0,
            };
            let e = crate::runner::effects::plans_write(&front, &c, plan_params(json!({})))
                .await
                .unwrap_err();
            assert!(e.message.contains("names its view file"), "{}", e.message);
            front.end_now().await;
        })
    }

    #[test]
    fn a_plan_write_reaches_the_file_at_the_next_sync() {
        saman::block_on_current(async move {
            let f = fix().await;
            let user = user(&f);
            let got = create_plan_core(
                &f.db,
                &f.mirrors,
                &user,
                &plan_params(json!({})),
                "docs/plans/r/p3.md",
            )
            .await
            .unwrap();
            let p = f.root.join("docs/plans/r/p3.md");
            // a hand edit of task 2, in the file
            let hand = eitri::fs::read_to_string_async(&p)
                .await
                .unwrap()
                .replace("### Task 2: second", "### Task 2: second (hand)");
            eitri::fs::write_async(&p, hand).await.unwrap();
            // plan_write changes task 1's title, body and steps
            let change: WriteParams = serde_json::from_value(json!({"plan": got.plan, "tasks": [
            {"number": "1", "title": "first, renamed", "body": "Do it differently.\n",
             "steps": [{"done": false, "text": "think"}, {"done": false, "text": "write"}]}]}))
            .unwrap();
            crate::runner::effects::write_plan_as(&f.db, &user.meta, &change, &user.scope)
                .await
                .unwrap();
            // the follower's pass (`records::pass`): the mirror told its records changed
            crate::records::mirror::records_changed(f.mirrors.lane(), &f.db, &p)
                .await
                .unwrap();
            let text = eitri::fs::read_to_string_async(&p).await.unwrap();
            assert!(text.contains("### Task 1: first, renamed"), "{text}");
            assert!(text.contains("Do it differently."), "{text}");
            assert!(text.contains("- [ ] think"), "{text}");
            assert!(
                text.contains("### Task 2: second (hand)"),
                "the hand edit stays: {text}"
            );
        })
    }
    /// A task of a plan file that is imported and not adopted is the file's: `plans/write` refuses it (adopt the file to
    /// write it through the tools), and neither the file nor the task changes.
    #[test]
    fn an_imported_plans_task_is_read_only_until_adopted() {
        saman::block_on_current(async move {
            let f = fix().await;
            let user = user(&f);
            let rel = "docs/plans/drgnx/doors.md";
            let p = f.root.join(rel);
            eitri::fs::write_async(
            &p,
            "# Doors plan\n\n### Task 1: first\n\n- [ ] a\n- [ ] b\n\n### Task 2: second\n\n- [ ] c\n",
        ).await
        .unwrap();
            f.import(None, false).await;
            let plan: String =
            f.db.read(|c| {
                Ok(c.query_row(
                    "select id from entity where kind = 'plan' and title = 'Doors plan' and retired_tx is null",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
            let change: WriteParams = serde_json::from_value(json!({"plan": plan, "tasks": [
            {"number": "1", "status": "done",
             "steps": [{"done": true, "text": "a"}, {"done": true, "text": "b"}]}]}))
            .unwrap();
            let before = eitri::fs::read_to_string_async(&p).await.unwrap();
            let r = crate::runner::effects::write_plan_as(&f.db, &user.meta, &change, &user.scope)
                .await;
            assert!(
                matches!(&r, Err(e) if e.message.contains("records adopt")),
                "an imported, unadopted plan is its file's: {r:?}"
            );
            assert_eq!(eitri::fs::read_to_string_async(&p).await.unwrap(), before);
            let status = |n: &'static str| {
                let db = f.db.clone();
                async move {
                    db.read(move |c| {
                    Ok(c.query_row(
                        "select status from entity where kind = 'task' and retired_tx is null \
                         and json_extract(data, '$.number') = ?1 and json_extract(data, '$.records.file') like '%/doors.md'",
                        [n],
                        |r| r.get::<_, String>(0),
                    )?)
                })
                .await
                .unwrap()
                }
            };
            assert_ne!(status("1").await, "done");
        })
    }

    /// An agent's `plans/write` that adds a task to a plan file only imported, not adopted, is refused, and no task is
    /// made: the plan is its file's until it is adopted.
    #[test]
    fn an_agents_plan_write_on_an_unadopted_plan_creates_no_task() {
        saman::block_on_current(async move {
            let f = fix().await;
            let a = Actor {
                scope: Scope::Anyone,
                ..agent(&f, "s-plan", false)
            };
            let p = f.root.join("docs/plans/drgnx/doors.md");
            eitri::fs::write_async(&p, "# Doors plan\n\n### Task 1: first\n\n- [ ] a\n")
                .await
                .unwrap();
            f.import(None, false).await;
            let plan: String = f
                .db
                .read(|c| {
                    Ok(c.query_row(
                        "select id from entity where kind = 'plan' and title = 'Doors plan' and retired_tx is null",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap();
            let tasks = "select count(*) from entity where kind = 'task' and retired_tx is null";
            let before = f.count(tasks).await;
            let change: WriteParams = serde_json::from_value(json!({"plan": plan, "tasks": [
                {"number": "2", "title": "second", "status": "open"}]}))
            .unwrap();
            let r = crate::runner::effects::write_plan_as(&f.db, &a.meta, &change, &a.scope).await;
            assert!(
                matches!(&r, Err(e) if e.message.contains("records adopt")),
                "an unadopted plan takes no new task: {r:?}"
            );
            assert_eq!(f.count(tasks).await, before, "no task was made");
        })
    }

    /// A spec made by `records/write` is a mirror from its creation: its row is clean, and no `records-*` kv key holds
    /// any of its state.
    #[test]
    fn a_spec_from_records_write_is_a_mirror() {
        saman::block_on_current(async move {
            let f = fix().await;
            created(&f).await;
            let s = stjorn::records::mirror::state(&f.db, &file_of(&f))
                .await
                .unwrap();
            assert!(
                matches!(s, Some(stjorn::records::mirror::State::Clean { .. })),
                "{s:?}"
            );
            let keys = f
                .count("select count(*) from meta where key like 'records-%'")
                .await;
            assert_eq!(keys, 0);
        })
    }
}
