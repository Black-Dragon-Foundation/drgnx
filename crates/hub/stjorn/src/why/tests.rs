//! `why`: a record's tree down to the findings' grades and the sources' locators.
//! test-pattern: D (a temp org folder and work.db; the records as the hub reads them).

use super::*;
use crate::records::adopt::tests::put;
use crate::records::fixture::fixed;
use urdr::graph::entity::Home;
use urdr::graph::{Class, TxMeta};

#[test]
fn a_decision_rests_on_a_finding_with_its_grade_and_source() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let text = "# A study\n\n1. Keyword search wins on exact names [S1].\n\n## Sources\n\n- S1 https://example.org/one\n";
        let p = put(&f, "docs/research/drgnx/2026-11-28-a.md", text).await;
        crate::records::adopt::adopt(
            f.mirrors.lane(),
            &f.db,
            &f.root,
            std::slice::from_ref(&p),
            false,
            false,
        )
        .await
        .unwrap();
        let finding =
            f.db.read(|c| {
                Ok(norn::write::research::finding_list(c).unwrap()[0]
                    .id
                    .clone())
            })
            .await
            .unwrap();
        let fid = finding.clone();
        f.db.write(TxMeta::new("user", Class::User, "test"), move |tx| {
            let spec = norn::recorded::create(
                tx,
                norn::recorded::Record {
                    id: "spec:s1".into(),
                    kind: "spec".into(),
                    home: Home::found(None, "a fixture"),
                    title: Some("a spec".into()),
                    status: Some("accepted".into()),
                    body: None,
                    data: serde_json::json!({}),
                    origin: urdr::graph::entity::Origin::Recorded,
                    source: None,
                },
            )?;
            let target = urdr::graph::entity::by_id(tx.sql(), &fid)?.unwrap();
            norn::recorded::link(
                tx,
                spec.n,
                "rests_on",
                target.n,
                urdr::graph::entity::Origin::Recorded,
                None,
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let tree = why(&f.db, "spec:s1", Default::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tree.children.len(), 1, "{tree:?}");
        let finding = &tree.children[0];
        assert_eq!(finding.grade.as_deref(), Some("first-hand"));
        assert_eq!(finding.children[0].line, "https://example.org/one");
        assert!(tree.text().contains("[first-hand]"), "{}", tree.text());
        assert!(
            why(&f.db, "spec:nope", Default::default())
                .await
                .unwrap()
                .is_none()
        );
    })
}
