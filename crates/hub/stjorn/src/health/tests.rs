//! The weekly check: a gone anchor, a once-a-week run with notes written once, derived candidates, and recall@5.
//! test-pattern: D (a temp org folder and work.db; the records as the hub reads them).

use super::*;
use crate::records::fixture::{Fix, fix};
use norn::write::memory::MemType;
use urdr::graph::{Class, TxMeta};

fn user() -> TxMeta {
    TxMeta::new("user", Class::User, "test")
}

fn fields(name: &str, body: &str, anchors: Vec<Anchor>) -> MemoryFields {
    MemoryFields {
        name: name.into(),
        mem_type: MemType::Project,
        description: format!("what {name} says"),
        body: body.into(),
        why: None,
        how: None,
        source: Source {
            session: None,
            actor: "user".into(),
            words: None,
        },
        scope: Scope::Org,
        authority: Authority::Fact,
        anchors,
        do_not_recall: false,
        derived_from: Vec::new(),
        mirror: None,
    }
}

async fn add(f: &Fix, name: &str, body: &str, anchors: Vec<Anchor>) -> String {
    let (n, b) = (name.to_owned(), body.to_owned());
    f.db.write(user(), move |tx| {
        let caller = norn::lifecycle::caller_of(tx);
        Ok(mem::write(tx, fields(&n, &b, anchors), None, &caller)?.id)
    })
    .await
    .unwrap()
}

#[test]
fn a_memory_whose_anchor_file_is_gone_is_found() {
    saman::block_on_current(async move {
        let f = fix();
        let id = add(
            &f,
            "gone-anchor",
            "The old module keeps the table of the slot queue for builds.",
            vec![Anchor::File("crates/nothing/src/lib.rs".into())],
        )
        .await;
        let found = memory_check(&f.db, &f.root, 2_000_000_000.0).await.unwrap();
        assert!(
            found
                .iter()
                .any(|(i, x)| *i == id
                    && matches!(x, Finding::AnchorGone(a) if a.contains("nothing"))),
            "{found:?}"
        );
    })
}

#[test]
fn the_weekly_run_writes_its_notes_once_and_waits_a_week() {
    saman::block_on_current(async move {
        let f = fix();
        add(
            &f,
            "gone-anchor",
            "The old module keeps the table of the slot queue for builds.",
            vec![Anchor::File("crates/nothing/src/lib.rs".into())],
        )
        .await;
        let now = 2_000_000_000.0;
        let first = weekly(&f.db, &f.root, now).await.unwrap();
        assert_eq!(first.len(), 1, "{first:?}");
        // not due again within the week
        assert!(
            weekly(&f.db, &f.root, now + 3_600.0)
                .await
                .unwrap()
                .is_empty()
        );
        // after a week the finding is found again, but its note is not written twice
        let again = weekly(&f.db, &f.root, now + WEEK_SECS + 1.0).await.unwrap();
        assert_eq!(again.len(), 1);
        let notes: i64 =
            f.db.read(|c| {
                Ok(c.query_row(
                    "select count(*) from entity where kind = 'note' and id like 'note:health:%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap())
            })
            .await
            .unwrap();
        assert_eq!(notes, 1);
    })
}

#[test]
fn recall_at_5_counts_the_expected_ids_in_the_top_five() {
    struct No;
    impl crate::recall::Search for No {
        fn files<'a>(
            &'a self,
            _: &'a Path,
            _: &'a str,
            _: usize,
        ) -> crate::recall::Boxed<'a, Vec<PathBuf>> {
            Box::pin(async { Vec::new() })
        }
    }
    saman::block_on_current(async move {
        let f = fix();
        let id = add(
            &f,
            "slot-queue",
            "The slot queue holds every build run of the desktop.",
            Vec::new(),
        )
        .await;
        let set = format!(
            "{{\"question\": \"slot queue build\", \"expected\": [\"{id}\"]}}\n{{\"question\": \"slot queue build\", \"expected\": [\"memory:missing\"]}}\n"
        );
        let r = recall_at_5(&f.db, &No, &f.root, &set).await.unwrap();
        assert!((r - 0.5).abs() < 1e-9, "{r}");
        assert_eq!(recall_at_5(&f.db, &No, &f.root, "").await.unwrap(), 0.0);
    })
}
