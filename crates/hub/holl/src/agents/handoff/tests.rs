use super::*;
use urdr::graph::entity::Home;

/// A summary at a step of the conversation a revert began names nothing of the steps that revert abandoned, nor of
/// what came after the step: not their tools, snapshot, head or decisions.
// test-pattern: D
#[test]
fn summary_up_to_names_nothing_of_an_abandoned_line() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let d = tempfile::tempdir().unwrap();
        // with the graph store and the user's lists, as the hub has it: with no list to ask, the summary has nothing
        // of the graph
        let at = d.path().to_owned();
        let f = crate::clock::blocking(move |b| {
            eitri::fs::create_dir_all(b, at.join("hub")).unwrap();
            crate::runner::effects::tests::graph_front_in(b, &at)
        })
        .await
        .unwrap();
        f.start_owners();
        f.writer
            .db
            .write(
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test"),
                |tx| {
                    // steps 2 and 3 were abandoned by the revert (record 9) to step 1; step 4 is the new conversation's
                    tx.sql().execute(
                        "insert into step (session, seq, class, start, tool, snapshot, head, undone_by) values \
                         ('session:s1', 1, 'tool', 1.0, 'Read kept.txt', 'refs/kept/1', 'aaaa111', null), \
                         ('session:s1', 2, 'tool', 2.0, 'Write gone.txt', 'refs/gone/2', 'bbbb222', 9), \
                         ('session:s1', 3, 'tool', 3.0, 'Bash gone', 'refs/gone/3', 'cccc333', 9), \
                         ('session:s1', 4, 'tool', 4.0, 'Edit new.txt', 'refs/kept/4', null, null), \
                         ('session:s1', 5, 'tool', 5.0, 'Read after.txt', 'refs/after/5', 'eeee555', null)",
                        [],
                    )?;
                    let project = tx.meta().project;
                    for (n, seq, title, status) in [
                        (1, 1, "kept choice", None),
                        (2, 2, "gone choice", Some("withdrawn")),
                        (3, 5, "after choice", None),
                    ] {
                        let step: i64 = tx.sql().query_row(
                            "select id from step where session = 'session:s1' and seq = ?1",
                            [seq],
                            |r| r.get(0),
                        )?;
                        urdr::graph::entity::create(
                            tx,
                            urdr::graph::entity::EntityNew {
                                id: format!("decision:{n}"),
                                kind: "decision".into(),
                                home: Home::found(project, "a fixture"),
                                title: Some(title.into()),
                                status: status.map(Into::into),
                                body: None,
                                priority: None,
                                assignee: None,
                                data: serde_json::json!({"session": "s1", "step": step}),
                                origin: urdr::graph::entity::Origin::Recorded,
                                source: None,
                            },
                        )?;
                    }
                    Ok(())
                },
            )
            .await
            .unwrap();
        let (s, records) = summary(&f, "s1", d.path(), None, Some(4)).await;
        for want in [
            "2 steps; last tools (newest first): Edit new.txt, Read kept.txt",
            "refs/kept/4",
            "## Head\naaaa111",
            "kept choice",
        ] {
            assert!(s.contains(want), "{want:?} missing in {s}");
        }
        for gone in ["gone", "bbbb222", "cccc333", "after", "eeee555"] {
            assert!(!s.contains(gone), "{gone:?} named in {s}");
        }
        // the question at the send trusts this list: what the text shows, and nothing that it leaves out
        assert_eq!(records, ["decision:1"]);
        f.end_now().await;
    })
}
