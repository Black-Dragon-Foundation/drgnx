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

// an end that was missed and cannot be asked for: the run ends with the reason, it does not wait without an end
#[test]
fn a_debug_run_whose_end_was_missed_ends_with_the_reason() {
    use leidangr::port::{calls, live};
    crate::clock::on_virtual(async {
        let dir = tempfile::tempdir().unwrap();
        let double = Double::new(|method, _| {
            if method == calls::DONE {
                Does::Fails(villa::Kind::Unavailable)
            } else {
                Does::Answers(json!({"id": "7", "text": ""}), 0)
            }
        });
        let (front, services, tree) = front_with(dir.path(), &double).await;
        let front = Arc::new(front);
        front.mcp.bind_search(&front);
        services.live().set(live::Set {
            generation: 0,
            whole: true,
            sessions: Vec::new(),
            down: false,
        });
        let job = crate::debug::host::SealedSpec {
            label: "bisect".into(),
            tree: dir.path().to_owned(),
            argv: vec!["true".into()],
            timebox_s: 60,
            name: "bisect".into(),
        };
        let within = Duration::from_secs(10);
        let started = crate::debug_hub::sealed_start(&front, job);
        let sealed = crate::clock::real_timeout(within, started)
            .await
            .expect("started")
            .expect("the service takes it");
        services.live().gap();
        let mut end = sealed.end;
        // the run asks for the job's end at the gap; only then does the clock go past the bound of its wait
        let asked = async {
            while !double.methods().iter().any(|m| m == calls::DONE) {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            biased;
            ended = &mut end => panic!("ended before its bound: {ended:?}"),
            asked = crate::clock::real_timeout(within, asked) => asked.expect("asked"),
        }
        let past = Duration::from_secs(61) + crate::runners_port::CALL_WITHIN;
        crate::clock::advance(past).await;
        let ended = crate::clock::real_timeout(within, end)
            .await
            .expect("the run waits without an end");
        let said = ended.expect_err("no answer says how it ended").to_string();
        assert!(said.contains("missed"), "{said}");
        tree.stop(&saman::Cancel::new()).await;
        front.end(&saman::Cancel::new()).await;
    });
}

// with the service's jobs not readable, a change of what is known of them still starts a delivery pass
#[test]
fn a_change_of_the_jobs_starts_a_delivery_pass_when_they_cannot_be_read() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let double = Double::new(|_, _| Does::Fails(villa::Kind::Unavailable));
        let (front, _services, tree) = front_with(dir.path(), &double).await;
        let front = Arc::new(front);
        let (changes, seen) = tokio::sync::watch::channel(0);
        let watched = saman::spawn(
            "test:wake-watch",
            crate::agents::wake::watch(front.clone(), seen),
        );
        let within = Duration::from_secs(10);
        let passed =
            crate::clock::real_timeout(within, front.writer().signals.deliver.notified()).await;
        assert!(passed.is_ok(), "no delivery pass");
        drop(changes);
        saman::delivered(watched.await, "the watch");
        tree.stop(&saman::Cancel::new()).await;
        front.end(&saman::Cancel::new()).await;
    });
}

// an agent's job tools and its read of the runners go to the service, which has the runner
#[test]
fn an_agents_job_tools_reach_the_jobs_service() {
    use verk::Hub as _;
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let double = Double::new(|_, _| Does::Answers(json!({"said": "by the service"}), 0));
        let (front, _services, tree) = front_with(dir.path(), &double).await;
        let front = Arc::new(front);
        front.tool_hub.bind(&front);
        let answered = Ok(json!({"said": "by the service"}));
        let listed = front.tool_hub.exec("s1", "exec/list", json!({})).await;
        assert_eq!(listed, answered);
        assert_eq!(front.tool_hub.runners_graph(None).await, answered);
        tree.stop(&saman::Cancel::new()).await;
        front.end(&saman::Cancel::new()).await;
    });
}

// each row that a service serves, asked through an agent's tool, goes over that service's link: a row that moves to a
// service takes the tools with it
#[test]
fn a_tool_asks_each_row_of_a_service_over_its_link() {
    use runstav::service::Service;
    use verk::Hub as _;
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let double = Double::new(|_, _| Does::Answers(json!(null), 0));
        let (front, _services, tree) = front_with(dir.path(), &double).await;
        let front = Arc::new(front);
        front.tool_hub.bind(&front);
        let mut jobs_rows = Vec::new();
        let mut wrong = Vec::new();
        for row in runstav::registry::registry() {
            let Some(service) = row.served_by else {
                continue;
            };
            let said = front.tool_hub.exec("s1", row.name, json!({})).await;
            if service == Service::Runners {
                jobs_rows.push(row.name.to_string());
                if said != Ok(json!(null)) {
                    wrong.push(format!("{}: {said:?}", row.name));
                }
            } else if !matches!(&said, Err(why) if !why.message.contains("is not a job method")) {
                // this front keeps no other service: its row is refused as that service's
                wrong.push(format!("{}: {said:?}", row.name));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
        assert!(jobs_rows.len() > 30, "{jobs_rows:?}");
        assert_eq!(
            double.methods(),
            jobs_rows,
            "each went to the service, in order"
        );
        tree.stop(&saman::Cancel::new()).await;
        front.end(&saman::Cancel::new()).await;
    });
}
