//! The unit jobs of the queue's tests: jobs of a stage that keeps a pass for each unit, up to their listing and through
//! their end. test-pattern: [D] the harness of the queue's tests (the frames are the test's own).

use super::*;

/// The `units-plan` frames RUNNER was sent up to now (read up to a `ping` sent after them), as JSON.
pub(super) async fn plans_heard(
    b: &saman::Blocking,
    q: &Queue,
    runner: &str,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    mark: u64,
) -> Vec<Value> {
    // the plan is answered from the writer's read of the passes: let it come before the ping
    q.settle(b);
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut plans = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return plans;
        }
        if f["t"] == "units-plan" {
            plans.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

/// The identity of the stage `nextest` of the unit jobs, in ROLE: x86_64, listing its units.
pub(super) fn unit_stage(role: forseti::Role) -> forseti::stage::StageId {
    forseti::stage::StageId {
        project: String::new(),
        role,
        stage: "nextest".into(),
        entry_hash: "e".into(),
        toolchain: "tc".into(),
        env_stamp: "s".into(),
        arch: "x86_64".into(),
        key: forseti::stage::KeyCfg {
            lists: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The files of the unit jobs' tree.
pub(super) fn unit_files() -> Vec<forseti::passkey::TreeFile> {
    use forseti::passkey::TreeFile;
    vec![
        TreeFile::new("u1/f", 0o100644, "b1"),
        TreeFile::new("u2/f", 0o100644, "b2"),
    ]
}

/// A job of stage `nextest` that keeps a pass per unit (`u1` and `u2`, each with one file), in ROLE.
pub(super) fn unit_job_as(id: &str, role: forseti::Role) -> Submit {
    let mut s = job(id, Priority::P3, 64);
    s.spec.role = role;
    s.place.pack = Some(crate::runners::check::PackJob {
        stage: "nextest".into(),
        role,
        stage_id: unit_stage(role),
        tree_key: "t1".into(),
        units: Some(crate::runners::unitcache::UnitCache {
            list: vec!["units".into()],
            reader: "lines".into(),
            dialect: Some("args:--package={name}".into()),
            template: vec!["run".into(), ROWS.into()],
            tree_key: "t1".into(),
            files: Some(Arc::new(unit_files())),
            ..Default::default()
        }),
        ..Default::default()
    });
    s
}

/// Runs unit job ID on r1 up to its listing: the runner's `units` frame (TEXT, or ERR) and the plan it is sent.
pub(super) async fn listed_plan(
    b: &saman::Blocking,
    q: &Queue,
    heard: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    id: &str,
    text: &str,
    err: Option<&str>,
    mark: u64,
) -> (JobRef, Value) {
    let s = unit_job_as(id, forseti::Role::Author);
    listed_plan_of(b, q, heard, s, text, err, mark).await
}

/// [`listed_plan`] for the job S.
pub(super) async fn listed_plan_of(
    b: &saman::Blocking,
    q: &Queue,
    heard: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    s: Submit,
    text: &str,
    err: Option<&str>,
    mark: u64,
) -> (JobRef, Value) {
    let units = Listing { text, err };
    listed_plan_on(b, q, heard, "r1", s, units, mark).await
}

/// What a runner's `units` frame says of a listing: its TEXT, or its ERR.
#[derive(Clone, Copy)]
pub(super) struct Listing<'a> {
    pub(super) text: &'a str,
    pub(super) err: Option<&'a str>,
}

/// [`listed_plan_of`] on runner RUNNER, which the job is placed on.
pub(super) async fn listed_plan_on(
    b: &saman::Blocking,
    q: &Queue,
    heard: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    runner: &str,
    s: Submit,
    Listing { text, err }: Listing<'_>,
    mark: u64,
) -> (JobRef, Value) {
    let id = s.id.clone();
    let id = id.as_str();
    q.submit_on_owner(s, 100);
    // the runner pulls (the jobs before this one used up the pull it had); a job that died and was queued again is
    // ahead of this one and takes the first pull
    pull_now(q, runner, 100);
    tick_pulling(q, runner, 100, 3);
    let r = current(q, id);
    admitted(q, runner, &r, 64, 100);
    started(q, runner, &r, 100);
    let f = Frame::units_listed(r.clone(), text.into(), err.map(String::from));
    frame(q, runner, f, 101);
    let plans = plans_heard(b, q, runner, heard, mark).await;
    assert_eq!(plans.len(), 1, "{plans:?}");
    (r, plans[0].clone())
}

pub(super) fn passed(q: &Queue, r: &JobRef, rows: &[&str]) {
    passed_on(q, "r1", r, rows)
}

/// [`passed`] as runner RUNNER's `finished` frame.
pub(super) fn passed_on(q: &Queue, runner: &str, r: &JobRef, rows: &[&str]) {
    let rows: Vec<Value> = rows
        .iter()
        .map(|n| json!({"name": n, "verdict": "pass"}))
        .collect();
    let result = json!({"verdict": "Pass", "wall_s": 1.0, "rows": rows});
    frame(
        q,
        runner,
        Frame::Finished {
            r: r.clone(),
            result,
        },
        110,
    );
}

/// What `jobs green` asks of the queue's store for the unit jobs' stage in ROLE at their tree: the units without a pass.
pub(super) fn missing(q: &Queue, role: forseti::Role, now: u64) -> Option<Vec<String>> {
    q.core(move |st| {
        st.store
            .green(&unit_stage(role), "t1", &unit_files(), now, None)
    })
}
