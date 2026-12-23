//! test-pattern: pure (D): a queue on a file with a bad row of an allow-list, as a restarted hub opens it: nothing on the
//! list counts, and each job that waits for it says that the list cannot be read.

use super::super::super::job::store::{Store, db, row_op};
use super::*;

/// A queue on DIR's file whose allow-list (project `drgnx`, CLASS) cannot be read, with the runner r1 up.
async fn queue_with_a_lost_list(
    b: &saman::Blocking,
    dir: &std::path::Path,
    class: &'static str,
) -> (TestQueue, mpsc::UnboundedReceiver<LinkEvent>) {
    {
        let mut s = Store::open(b, &dir.join("jobs.db")).unwrap();
        s.write_rows(row_op(move |c| {
            c.execute(
                "insert into runner_allow(project, class, body) values ('drgnx', ?1, '{')",
                [class],
            )
            .map(drop)
            .map_err(db)
        }))
        .unwrap();
        assert_eq!(s.failure(), None, "the damage is written");
    }
    let (q, rx) = test_queue_unrestored(b, dir, None, true);
    let alive = ["xbusy".to_string()].into_iter().collect();
    // bounded: a load that fails leaves the queue with no store, and the restore waits for it
    let restored = q.restore_owned(Kept::default(), alive);
    stund::real::timeout(std::time::Duration::from_secs(20), restored)
        .await
        .expect("the store loads with one bad list")
        .unwrap();
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    (q, rx)
}

/// The project of every job here.
fn drgnx() -> ProjectId {
    ProjectId::from("drgnx")
}

// [D] pure: a `host` stage that was allowed before its list was lost waits; `jobs why` says that the list cannot be read and
// how to set it again. A removal from a list nobody can read is refused, and the user's next entry is the new list
#[test]
fn a_job_that_waits_for_a_lost_allow_list_says_so() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = queue_with_a_lost_list(b, dir.path(), "host").await;
            let mut s = job("x1", Priority::P3, 64);
            s.spec.project = drgnx();
            s.spec.name = "bench".into();
            s.spec.derived.host = true;
            let value = host_value(&s.spec);
            q.submit_on_owner(s, 100);
            assert_eq!(placed(&q, 100), None);
            let why = q.why("x1").await.unwrap();
            for word in ["cannot be read", "ratatoskr jobs allow drgnx host"] {
                assert!(why[0].text.contains(word), "{word:?} is not in {why:?}");
            }
            let e = q
                .set_allow_on_owner(&drgnx(), "host", &value, false)
                .expect_err("a removal from a list that cannot be read");
            assert!(e.message().contains("cannot be read"), "{}", e.message());
            assert_eq!(
                q.set_allow_on_owner(&drgnx(), "host", &value, true)
                    .unwrap(),
                vec![value]
            );
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

// [D] pure: the same for the hosts of a networked job and for an image that a build pulls
#[test]
fn a_lost_net_or_image_list_is_named_in_the_wait() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let image = forseti::ArtifactBuild {
                kind: "image".into(),
                key: forseti::ArtifactKey("a".repeat(64)),
                name: "ci".into(),
                steps: vec![],
                keep: None,
                image: Some(forseti::ImageBuild {
                    containerfile: "Containerfile".into(),
                    context: ".".into(),
                    repo: "registry.example/img".into(),
                    digest: Some(format!("sha256:{}", "c".repeat(64))),
                    index: None,
                    allow: vec![],
                }),
            };
            for class in ["net", "image"] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = queue_with_a_lost_list(b, dir.path(), class).await;
                let mut s = job("x1", Priority::P3, 64);
                s.spec.project = drgnx();
                if class == "net" {
                    s.spec.derived.hosts = vec!["example.test:443".into()];
                } else {
                    s.spec.derived.build = Some(image.clone());
                }
                q.submit_on_owner(s, 100);
                assert_eq!(placed(&q, 100), None);
                let why = q.why("x1").await.unwrap();
                for word in ["cannot be read", class] {
                    assert!(
                        why[0].text.contains(word),
                        "{class}: {word:?} is not in {why:?}"
                    );
                }
            }
        })
    })
    .unwrap();
}
