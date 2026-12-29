//! What the hub checks before it leases a key to the jobs service, and what it writes down.

use crate::front::Front;
use crate::service_child::Handler;
use crate::settings::overrides::Override;
use leidangr::port::{KEY_NAMES, KeyNames, Lease, LeaseAsk, Leased, SecretLease, hub};
use runstav::methods::runners::{AuditKind, AuditRow, KeyPurpose};
use runstav::types::KeyName;
use runstav::wire::ErrorCode;
use secrecy::SecretString;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const WITHIN: Duration = Duration::from_secs(10);

/// A hub with a config folder, whose handler answers the jobs service.
struct Hub {
    dir: tempfile::TempDir,
    front: Arc<Front>,
    port: Arc<dyn Handler>,
    _runtime: urdr::Store,
}

impl Hub {
    /// It holds HELD, each with the value `value-of-NAME`.
    async fn new(held: &[&str]) -> Hub {
        let dir = tempfile::tempdir().unwrap();
        let front = crate::runner::graph_plan_tests::front(dir.path()).await;
        let config = dir.path().to_path_buf();
        let (_runtime, db) =
            crate::clock::blocking(move |b| vitni::runtime_db::open(b, &config).unwrap())
                .await
                .unwrap();
        front.settings.open(dir.path().to_path_buf(), db);
        front.settings.refresh().await;
        let front = Arc::new(front);
        front.core.job_keys.take(
            held.iter()
                .map(|n| (n.to_string(), SecretString::from(format!("value-of-{n}")))),
        );
        let port = crate::runners_port::handler(front.clone(), Default::default());
        Hub {
            dir,
            front,
            port,
            _runtime,
        }
    }

    /// The user's global `runners.job-keys` and `runners.origin-key`.
    async fn set(&self, listed: &[&str], origin: &str) {
        let one = |name: &str, value: Value| Override {
            name: name.into(),
            value,
            source: "test".into(),
        };
        let list = vec![
            one("runners.job-keys", json!(listed)),
            one("runners.origin-key", json!(origin)),
        ];
        self.front.settings.set_overrides(None, list).await.unwrap();
    }

    /// The user's global `runners.origin-key` in the user's file, which a project's own file is above.
    async fn global_origin(&self, name: &str) {
        let (settings, name) = (self.front.settings.clone(), json!(name));
        crate::clock::blocking(move |b| {
            settings.set_level(b, "runners.origin-key", name, "user", None)
        })
        .await
        .unwrap()
        .unwrap();
    }

    /// The project NAME, whose committed settings are COMMITTED, is served: its id, and how many of its keys were skipped.
    async fn serves(&self, name: &str, committed: &str) -> (String, usize) {
        let root = self.dir.path().join(name);
        let (settings, committed) = (self.front.settings.clone(), committed.to_string());
        crate::clock::blocking(move |b| {
            repo(b, &root, &committed);
            let (id, notices) = settings.serve(b, &root).unwrap();
            (id, notices.len())
        })
        .await
        .unwrap()
    }

    /// The user's own `runners.origin-key` for the project ID.
    async fn own_origin(&self, id: &str, name: &str) {
        let (settings, id, name) = (self.front.settings.clone(), id.to_string(), json!(name));
        crate::clock::blocking(move |b| {
            settings.set_project_local(b, &id, "runners.origin-key", name)
        })
        .await
        .unwrap()
        .unwrap();
    }

    async fn lease(
        &self,
        purpose: KeyPurpose,
        job: &str,
        name: &str,
        project: Option<&str>,
    ) -> Result<String, String> {
        let ask = LeaseAsk {
            lease: SecretLease {
                job: job.into(),
                name: name.into(),
                purpose,
            },
            project: project.map(String::from),
        };
        let served = self
            .port
            .clone()
            .call(hub::SECRET_LEASE.into(), json!(ask), None)
            .await
            .expect("answered");
        let leased: Leased = serde_json::from_value(served.result).expect("a lease's answer");
        match leased.answer {
            Lease::Value(v) => Ok(v),
            Lease::Refused(why) => Err(why),
        }
    }

    /// Whether the origin key NAME is leased for a job of PROJECT.
    async fn origin(&self, name: &str, project: Option<&str>) -> bool {
        self.lease(KeyPurpose::Origin, "x1", name, project)
            .await
            .is_ok()
    }

    fn rows(&self) -> Vec<AuditRow> {
        self.front.core.job_keys.audit(None, None)
    }
}

/// A repository at ROOT, whose one commit has the settings COMMITTED.
fn repo(b: &saman::Blocking, root: &Path, committed: &str) {
    eitri::fs::create_dir_all(b, root.join(".drgnx")).unwrap();
    eitri::fs::write(b, root.join(".drgnx/settings.toml"), committed).unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &["commit", "-q", "--allow-empty", "-m", name],
    ] {
        let done = crate::proc::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(root)
            .status(b)
            .unwrap();
        assert!(done.success(), "git {args:?}");
    }
}

// a name is leased only when it is on the user's list and held; each lease and each refusal has its row, with no value
#[test]
fn a_key_is_leased_only_when_it_is_listed_and_held() {
    saman::block_on_current(async {
        let h = Hub::new(&["TOKEN", "OTHER"]).await;
        h.set(&["TOKEN", "AWAY"], "").await;
        let job = KeyPurpose::Job;
        assert_eq!(
            h.lease(job, "x1", "TOKEN", Some("p1")).await.as_deref(),
            Ok("value-of-TOKEN")
        );
        let off = h.lease(job, "x1", "OTHER", None).await.unwrap_err();
        assert!(off.contains("runners.job-keys"), "{off}");
        let away = h.lease(job, "x1", "AWAY", None).await.unwrap_err();
        assert!(away.contains("does not hold"), "{away}");
        let rows = h.rows();
        let told: Vec<_> = rows
            .iter()
            .map(|r| (r.key.as_str(), r.refused.as_deref(), r.project.as_deref()))
            .collect();
        assert_eq!(
            told,
            [
                ("TOKEN", None, Some("p1")),
                ("OTHER", Some(off.as_str()), None),
                ("AWAY", Some(away.as_str()), None),
            ]
        );
        assert!(
            rows.iter()
                .all(|r| r.kind == AuditKind::Lease && r.purpose == Some(job) && r.job == "x1"),
            "{rows:?}"
        );
        assert!(!json!(rows).to_string().contains("value-of"), "a value");
        h.front.end_now().await;
    })
}

#[test]
fn a_job_with_an_id_that_no_job_has_gets_no_key() {
    saman::block_on_current(async {
        let h = Hub::new(&["TOKEN"]).await;
        h.set(&["TOKEN"], "").await;
        for id in ["", "../x1", "x1\nx2"] {
            let got = h.lease(KeyPurpose::Job, id, "TOKEN", None).await;
            assert!(got.is_err(), "leased for {id:?}");
        }
        let rows = h.rows();
        assert!(rows.iter().all(|r| r.job.is_empty()), "{rows:?}");
        assert_eq!(rows.len(), 1, "one row for one reason: {rows:?}");
        h.front.end_now().await;
    })
}

#[test]
fn an_origin_key_is_no_key_of_a_job() {
    saman::block_on_current(async {
        let h = Hub::new(&["DEPLOY"]).await;
        h.set(&[], "DEPLOY").await;
        assert!(h.origin("DEPLOY", None).await);
        let got = h.lease(KeyPurpose::Job, "x1", "DEPLOY", None).await;
        assert!(got.is_err(), "the deploy key as a variable of the job");
        h.front.end_now().await;
    })
}

#[test]
fn a_key_of_a_job_is_no_origin_key() {
    saman::block_on_current(async {
        let h = Hub::new(&["TOKEN"]).await;
        h.set(&["TOKEN"], "").await;
        let got = h.lease(KeyPurpose::Job, "x1", "TOKEN", None).await;
        assert!(got.is_ok(), "{got:?}");
        assert!(
            !h.origin("TOKEN", None).await,
            "a job's key as a deploy key"
        );
        h.front.end_now().await;
    })
}

// the user's origin key of one project is leased for a job of that project alone; the global one for each job
#[test]
fn an_origin_key_of_a_project_is_leased_for_its_jobs_alone() {
    saman::block_on_current(async {
        let h = Hub::new(&["DEPLOY_A", "DEPLOY"]).await;
        h.global_origin("DEPLOY").await;
        let (a, _) = h.serves("a", "").await;
        let (b, _) = h.serves("b", "").await;
        assert_ne!(a, b);
        h.own_origin(&a, "DEPLOY_A").await;
        assert!(h.origin("DEPLOY_A", Some(&a)).await, "A's own key for A");
        assert!(!h.origin("DEPLOY_A", Some(&b)).await, "A's key for B");
        assert!(!h.origin("DEPLOY_A", None).await, "A's key for no project");
        for project in [Some(a.as_str()), Some(&b), Some("unknown"), None] {
            assert!(h.origin("DEPLOY", project).await, "global: {project:?}");
        }
        assert!(!h.origin("DEPLOY_A", Some("unknown")).await);
        h.front.end_now().await;
    })
}

// a repository that names keys in its committed settings gets none of them, though the hub holds them
#[test]
fn the_committed_settings_of_a_repository_give_no_lease() {
    saman::block_on_current(async {
        let h = Hub::new(&["TOKEN", "DEPLOY"]).await;
        let committed = "runners.job-keys = [\"TOKEN\"]\nrunners.origin-key = \"DEPLOY\"\n";
        let (id, skipped) = h.serves("a", committed).await;
        assert_eq!(skipped, 2, "the file was not read");
        let got = h.lease(KeyPurpose::Job, "x1", "TOKEN", Some(&id)).await;
        assert!(got.is_err(), "a job's key by a committed file");
        assert!(
            !h.origin("DEPLOY", Some(&id)).await,
            "a deploy key by a committed file"
        );
        h.front.end_now().await;
    })
}

// the row of a lease is the hub's word alone
#[test]
fn the_service_cannot_write_the_row_of_a_lease() {
    saman::block_on_current(async {
        let h = Hub::new(&[]).await;
        let row = |kind| AuditRow {
            kind,
            job: "x1".into(),
            attempt: 1,
            key: KeyName::new("TOKEN").unwrap(),
            runner: "r1".into(),
            at: 7,
            runner_reported: false,
            purpose: None,
            project: None,
            refused: None,
        };
        let write = |kind| {
            let port = h.port.clone();
            port.call(hub::KEY_AUDIT_WRITE.into(), json!(row(kind)), None)
        };
        let e = write(AuditKind::Lease).await.err().expect("refused");
        assert_eq!(e.code, ErrorCode::NotAllowed, "{}", e.message);
        assert!(h.rows().is_empty());
        assert!(write(AuditKind::Sent).await.is_ok());
        assert_eq!(h.rows().len(), 1);
        h.front.end_now().await;
    })
}

// the service hears of each change that makes a lease old: a list, and a key that is taken again with the same name
#[test]
fn the_names_move_with_a_list_and_with_each_key_that_is_taken() {
    saman::block_on_current(async {
        let h = Hub::new(&["TOKEN"]).await;
        h.set(&["TOKEN"], "").await;
        let (name, mut feed) = super::feed(&h.front);
        assert_eq!(name, KEY_NAMES);
        let now = |data: Value| serde_json::from_value::<KeyNames>(data).unwrap();
        let first = now((feed.data)());
        assert_eq!(first, now((feed.data)()), "it moves with no change");
        assert!(first.held.contains("TOKEN") && first.listed.contains("TOKEN"));
        feed.moved.borrow_and_update();
        let again = [("TOKEN".to_string(), SecretString::from("new".to_string()))];
        h.front.core.job_keys.take(again);
        crate::clock::real_timeout(WITHIN, feed.moved.changed())
            .await
            .expect("a new value is not told")
            .unwrap();
        let second = now((feed.data)());
        assert!(second.generation > first.generation);
        feed.moved.borrow_and_update();
        h.set(&[], "").await;
        crate::clock::real_timeout(WITHIN, feed.moved.changed())
            .await
            .expect("a new list is not told")
            .unwrap();
        let third = now((feed.data)());
        assert!(third.generation > second.generation && third.listed.is_empty());
        h.front.end_now().await;
    })
}
