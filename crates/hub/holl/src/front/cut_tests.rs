//! The hub runs no job of its own: it asks the jobs service, and no answer is never "no job".

use crate::runners_jobs::tests::{Does, Double, with};
use crate::services::Services;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use stjorn::host::Host as _;

async fn front(dir: &std::path::Path) -> crate::front::Front {
    crate::runner::graph_plan_tests::front(dir).await
}

/// `status` of FRONT while its clock goes on: a call that hangs ends at its bound.
async fn status(front: &crate::front::Front) -> runstav::methods::hub::HubStatus {
    let mut asked = std::pin::pin!(front.status_async());
    loop {
        tokio::select! {
            biased;
            status = &mut asked => return status,
            () = tokio::task::yield_now() => {
                crate::clock::advance(Duration::from_secs(1)).await;
            }
        }
    }
}

fn not_known(status: &runstav::methods::hub::HubStatus) -> bool {
    status.busy.iter().any(|b| b.starts_with("jobs not known"))
        && status.degraded.iter().any(|d| d.part == "runners")
}

#[test]
fn with_no_jobs_service_status_says_the_jobs_are_not_known() {
    crate::clock::on_virtual(async {
        let dir = tempfile::tempdir().unwrap();
        let front = front(dir.path()).await;
        let said = status(&front).await;
        assert!(not_known(&said), "{:?} {:?}", said.busy, said.degraded);
        front.end(&saman::Cancel::new()).await;
    });
}

/// A front whose jobs service is DOUBLE.
async fn front_with(
    dir: &std::path::Path,
    double: &Arc<Double>,
) -> (crate::front::Front, Arc<Services>, saman::tree::Tree) {
    let mut front = front(dir).await;
    let (services, tree) = with(double).await;
    front.services = services.clone();
    front.runner_jobs = crate::runners_jobs::RunnerJobs::new(services.clone());
    (front, services, tree)
}

#[test]
fn a_jobs_service_that_does_not_answer_is_not_an_idle_one() {
    crate::clock::on_virtual(async {
        let dir = tempfile::tempdir().unwrap();
        let double = Double::new(|_, _| Does::Hangs);
        let (front, _services, tree) = front_with(dir.path(), &double).await;
        let said = status(&front).await;
        assert!(not_known(&said), "{:?} {:?}", said.busy, said.degraded);
        tree.stop(&saman::Cancel::new()).await;
        front.end(&saman::Cancel::new()).await;
    });
}

#[test]
fn status_names_the_job_that_the_service_runs() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let double =
            Double::new(|_, _| Does::Answers(json!({"busy": ["job:7"], "degraded": []}), 0));
        let (front, _services, tree) = front_with(dir.path(), &double).await;
        let said = front.status_async().await;
        assert!(said.busy.contains(&"job:7".to_string()), "{:?}", said.busy);
        tree.stop(&saman::Cancel::new()).await;
        front.end(&saman::Cancel::new()).await;
    });
}

// the hub has no runner to answer from: with no service a job is not known, never absent
#[test]
fn the_jobs_of_the_hub_are_those_of_the_service() {
    crate::clock::on_virtual(async {
        let dir = tempfile::tempdir().unwrap();
        let front = front(dir.path()).await;
        assert!(front.jobs().get("1").await.is_err(), "get");
        front.end(&saman::Cancel::new()).await;
    });
}

#[test]
fn a_disk_source_joins_with_no_runner() {
    crate::clock::on_virtual(async {
        let dir = tempfile::tempdir().unwrap();
        let front = front(dir.path()).await;
        let source = Arc::new(crate::models_disk::ModelsSource::new(
            dir.path().join("models"),
        ));
        let joined = front.add_disk_source(source);
        assert!(joined.is_ok(), "{joined:?}");
        assert_eq!(saman::lock(&front.disk_sources).len(), 1);
        front.end(&saman::Cancel::new()).await;
    });
}
