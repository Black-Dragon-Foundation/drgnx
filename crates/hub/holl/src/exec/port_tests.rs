//! The rows of the jobs' handlers' port (`leidangr::host::Host`) that no other test holds: the handle of an ended call,
//! the one call that judges and writes the send mode, and a hub that does not answer.

use super::*;
use crate::call::{Call, Open};
use crate::dispatch::Caller;
use crate::front::Front;
use crate::runners::queue::Machine;
use hattr::host::{Base, Boxed, Reader};
use leidangr::host::Tell;
use leidangr::host::{Facts, HandlerSetting, Host, Verdict};
use runstav::methods::exec::StartParams;
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn agent_with_no_session() -> Caller {
    Caller {
        class: runstav::registry::Class::Agent,
        sid: None,
        job: None,
        conn_id: 0,
    }
}

fn user() -> Caller {
    Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 0,
    }
}

/// [D] A handle kept past its call is refused by every row that finds the caller.
#[test]
fn a_handle_of_an_ended_call_is_refused() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let f = crate::runner::graph_plan_tests::front(d.path()).await;
        let open = Open::new(&user());
        let kept: Call = (*open).clone();
        let action = norn::matrix::Action::JobMove;
        let held = f.judge(&kept, action, Facts::default()).await.unwrap();
        assert_eq!(
            held,
            Verdict::Allow {
                who: leidangr::runners::queue::USER.into()
            }
        );
        drop(open);
        f.judge(&kept, action, Facts::default())
            .await
            .expect_err("the call has ended");
        f.worktree(&kept).await.expect_err("the call has ended");
        f.set_send_mode(&kept, vec![], "all".into())
            .await
            .expect_err("the call has ended");
        f.end_now().await;
    })
}

/// [D] The hub judges the send mode in the call that writes it: a caller the matrix refuses changes no file.
#[test]
fn set_send_mode_writes_nothing_when_the_matrix_says_no() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let f = crate::runner::graph_plan_tests::front(d.path()).await;
        let at = d.path().join("alpha");
        eitri::fs::create_dir_async(&at).await.unwrap();
        let ok = crate::proc::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&at)
            .status_async()
            .await
            .unwrap();
        assert!(ok.success());
        // a project-local file needs the hub's config folder
        let config = d.path().join("config");
        eitri::fs::create_dir_async(&config).await.unwrap();
        let dir = d.path().to_path_buf();
        let (_store, runtime) = crate::clock::blocking(move |b| crate::runtime_db::open(b, &dir))
            .await
            .unwrap()
            .unwrap();
        f.settings.open(config, runtime);
        let call = Open::new(&agent_with_no_session());
        let answer = f
            .set_send_mode(&call, vec![at.clone()], "all".into())
            .await
            .unwrap();
        let refused = answer.expect_err("an agent with no session is refused");
        assert_eq!(refused.code, ErrorCode::NotAllowed, "{}", refused.message);
        assert_eq!(f.local_send_mode(&at).await.unwrap(), None);
        // the user's own call writes it
        let call = Open::new(&user());
        let by = f
            .set_send_mode(&call, vec![at.clone()], "all".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by, leidangr::runners::queue::USER);
        assert_eq!(f.local_send_mode(&at).await.unwrap(), Some(json!("all")));
        f.end_now().await;
    })
}

/// The row of the port that a [`Silent`] hub does not answer.
#[derive(Clone, Copy, PartialEq)]
enum Row {
    Judge,
    PushRefusal,
    ProjectNames,
    KeysProtected,
}

/// A hub that answers every row but one, as a hub at the end of a lost link would.
struct Silent {
    front: Front,
    row: Row,
}

impl Silent {
    fn or<'a, T: 'a>(
        &'a self,
        row: Row,
        answer: Boxed<'a, villa::Result<T>>,
    ) -> Boxed<'a, villa::Result<T>> {
        if self.row == row {
            return Box::pin(async { Err(villa::Error::internal("the link ended")) });
        }
        answer
    }
}

impl Base for Silent {
    fn settings(&self) -> &Arc<hattr::Settings> {
        Base::settings(&self.front)
    }
}

impl Reader for Silent {
    fn reads(&self) -> Arc<dyn hattr::reads::Reads> {
        self.front.reads()
    }
    fn bus(&self) -> &straumr::Bus {
        Reader::bus(&self.front)
    }
    fn broadcast(&self, event: &str, data: Value) {
        Reader::broadcast(&self.front, event, data);
    }
}

impl Host for Silent {
    type Call = Call;
    fn exec(&self) -> &Runner {
        Host::exec(&self.front)
    }
    fn local_day(&self, secs: u64) -> i64 {
        Host::local_day(&self.front, secs)
    }
    fn job_keys(&self) -> &Arc<leidangr::runners::keys::Keys> {
        Host::job_keys(&self.front)
    }
    #[cfg(all(unix, not(target_os = "android")))]
    fn registry(&self) -> Option<Arc<leidangr::runners::registry::Registry>> {
        self.front.registry()
    }
    fn worktree<'a>(&'a self, call: &'a Call) -> Boxed<'a, villa::Result<Option<PathBuf>>> {
        // every session of these rows is held, in the folder of the front's socket
        Box::pin(async move {
            call.caller()?;
            Ok(Some(PathBuf::from("/")))
        })
    }
    fn judge<'a>(
        &'a self,
        call: &'a Call,
        action: norn::matrix::Action,
        facts: Facts,
    ) -> Boxed<'a, villa::Result<Verdict>> {
        self.or(Row::Judge, self.front.judge(call, action, facts))
    }
    fn keys_protected(&self) -> Boxed<'_, villa::Result<Result<(), Error>>> {
        self.or(Row::KeysProtected, self.front.keys_protected())
    }
    fn key_env_names(&self) -> Boxed<'_, villa::Result<Vec<String>>> {
        self.front.key_env_names()
    }
    fn push_refusal<'a>(&'a self, argv: &'a [String]) -> Boxed<'a, villa::Result<Option<String>>> {
        self.or(Row::PushRefusal, self.front.push_refusal(argv))
    }
    fn project_names<'a>(&'a self, cwd: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>> {
        self.or(Row::ProjectNames, Host::project_names(&self.front, cwd))
    }
    fn setting<'a>(
        &'a self,
        projects: &'a [String],
        key: HandlerSetting,
    ) -> Boxed<'a, villa::Result<Option<Value>>> {
        self.front.setting(projects, key)
    }
    fn local_send_mode<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Option<Value>>> {
        self.front.local_send_mode(at)
    }
    fn set_send_mode<'a>(
        &'a self,
        call: &'a Call,
        folders: Vec<PathBuf>,
        mode: String,
    ) -> Boxed<'a, villa::Result<Result<String, Error>>> {
        self.front.set_send_mode(call, folders, mode)
    }
    fn checks_shown(&self) -> Boxed<'_, villa::Result<usize>> {
        self.front.checks_shown()
    }
    fn container_caps(&self) -> Boxed<'_, villa::Result<jord::linux::podman::Caps>> {
        self.front.container_caps()
    }
    fn key_audit(&self) -> Boxed<'_, villa::Result<Vec<runstav::methods::runners::AuditRow>>> {
        self.front.key_audit()
    }
    fn teller(&self) -> Arc<dyn Tell> {
        self.front.teller()
    }
    fn runners_changed(
        &self,
        runners: Vec<runstav::methods::runners::Runner>,
    ) -> Boxed<'_, villa::Result<()>> {
        self.front.runners_changed(runners)
    }
    fn runners_cursor(&self) -> Boxed<'_, villa::Result<straumr::Cursor>> {
        self.front.runners_cursor()
    }
}

async fn silent(dir: &Path, row: Row) -> Silent {
    Silent {
        front: crate::runner::graph_plan_tests::front(dir).await,
        row,
    }
}

fn unanswered_answer(e: Error) {
    assert_eq!(e.code, ErrorCode::Internal, "{}", e.message);
    assert!(
        e.message.starts_with("the hub does not answer"),
        "{}",
        e.message
    );
}

/// [D] No answer is not a yes: a start that cannot ask whether its command pushes, or what the matrix says, or which
/// project it is in, and a key handover that cannot ask whether keys are protected, are all refused before any job.
#[test]
fn a_hub_that_does_not_answer_starts_no_job() {
    saman::block_on_current(async move {
        let agent = Caller {
            class: runstav::registry::Class::Agent,
            sid: Some("s1".into()),
            job: None,
            conn_id: 0,
        };
        let d = tempfile::tempdir().unwrap();
        let start_params: StartParams =
            serde_json::from_value(json!({"argv": ["true"], "cwd": "/"})).unwrap();

        let h = silent(d.path(), Row::PushRefusal).await;
        let call = Open::new(&agent);
        let e = start(&h, &call, &agent, start_params.clone())
            .await
            .expect_err("no answer on the push");
        unanswered_answer(e);
        h.front.end_now().await;

        let h = silent(d.path(), Row::Judge).await;
        let e = crate::runners::controls::gate_control(&h, &call, norn::matrix::Action::JobMove)
            .await
            .expect_err("no answer on the matrix");
        unanswered_answer(e);
        h.front.end_now().await;

        let h = silent(d.path(), Row::ProjectNames).await;
        let c = user();
        let e = placement(
            &h,
            &Open::new(&c),
            &c,
            &Ask::from(&start_params),
            Machine::Auto,
            false,
        )
        .await
        .expect_err("no answer on the project");
        unanswered_answer(e);
        h.front.end_now().await;

        let h = silent(d.path(), Row::KeysProtected).await;
        let p = serde_json::from_value(json!({"keys": {}})).unwrap();
        let e = crate::runners::methods::keys(&h, &user(), p)
            .await
            .expect_err("no answer on the keys");
        unanswered_answer(e);
        h.front.end_now().await;
    })
}

/// [D] The matrix is judged before anything about a project is answered: a refused agent gets the same answer for any
/// name, so it cannot learn which projects the hub knows.
#[test]
fn a_refused_agent_learns_nothing_of_the_projects_from_project_send() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let f = crate::runner::graph_plan_tests::front(d.path()).await;
        let c = agent_with_no_session();
        let ask = async |project: &str| {
            let p = serde_json::from_value(json!({"project": project, "mode": "all"})).unwrap();
            crate::runners::methods::project_send(&f, &Open::new(&c), &c, p)
                .await
                .expect_err("the agent is refused")
        };
        let (one, other) = (ask("alpha").await, ask("no-such-project").await);
        assert_eq!(one.code, ErrorCode::NotAllowed, "{}", one.message);
        assert_eq!(
            (one.code, &one.message, &one.path),
            (other.code, &other.message, &other.path)
        );
        f.end_now().await;
    })
}

/// [D] The days of the disk's report are the local ones of the hub's machine, from the real host: five starts split by its
/// midnight are no day with enough load, and five after it are one.
#[test]
fn the_days_of_the_disk_report_change_at_the_local_midnight() {
    use forseti::disk_learn::{Acting, Minute, Rule, Run, Span, report};
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let f = crate::runner::graph_plan_tests::front(d.path()).await;
        let day = |secs: u64| Host::local_day(&f, secs);
        // no zone has its midnight inside a quarter of an hour
        let noon = 1_700_000_100;
        let midnight = (1..=100)
            .map(|i| noon + i * 900)
            .find(|t| day(*t) != day(*t - 1))
            .expect("a midnight in 25 hours");
        let run = |job: String, from: u64| Run {
            job,
            priority: 3,
            started: from,
            ended: Some(midnight + 3600),
            disk_job: true,
            io_mib: Some((2000, 0)),
            minutes: Some(
                (from / 60 + 1..=midnight / 60 + 60)
                    .map(|m| Minute {
                        at: m * 60,
                        ms: 60_000,
                        read_mib: 100,
                        machine_mib: 100,
                        ..Minute::default()
                    })
                    .collect(),
            ),
            ..Run::default()
        };
        let load = |first: u64| {
            let long = (0..3).map(|i| run(format!("h{i}"), midnight - 3600));
            let short = (0..5).map(|i| run(format!("s{i}"), first + i * 60));
            let runs: Vec<Run> = long.chain(short).collect();
            let span = Span {
                now: midnight + 7200,
                days: 30,
                day_of: &day,
            };
            report("r1", &runs, &span, &Acting::default(), &Rule::default()).join("\n")
        };
        let split = load(midnight - 120);
        assert!(split.contains("0 of 7 days"), "{split}");
        let whole = load(midnight);
        assert!(whole.contains("1 of 7 days"), "{whole}");
        f.end_now().await;
    })
}
