//! The cross-path test (runners rebuild, item 3): the same job on this machine's own runner and on any other runner ends
//! the same, because both are the same `serve`. Two queues, each with one runner: a real `serve` on the fake platform
//! behind a socket pair, named `local` in one and `r1` in the other. Each waits for the next event of its link and
//! never for a clock.
//! test-pattern: real serve on a fake platform, the link events fed to the queue by hand (no sleeps, no systemd).

use super::*;
use crate::runners::here::{self, Platforms};
use sleipnir::serve::Config;
use sleipnir::serve::platform::Platform;

/// The OS's double each `serve` runs on: its units command lists `u1` and `u2`, and each attempt it launches passes
/// with a row of each.
fn platform() -> Platforms {
    Arc::new(|b: &saman::Blocking, cfg: &Config| {
        let runtime = cfg.root.join("run");
        eitri::fs::create_dir_all(b, &runtime)
            .map_err(|e| villa::Error::io(format!("{}: {e}", runtime.display())))?;
        let mut fake = sleipnir::serve::platform::fake::Fake::healthy(runtime);
        fake.rows = vec!["u1::t".into(), "u2::t".into()];
        saman::lock(&fake.calls).units = Some("u1 u1\nu2 u2\n".into());
        Ok(Box::new(fake) as Box<dyn Platform>)
    })
}

/// What a queue's link events and its ticks said of the job, as the test saw them.
struct Run {
    q: TestQueue,
    rx: mpsc::UnboundedReceiver<LinkEvent>,
    outcomes: Vec<Outcome>,
}

impl Run {
    /// A queue whose one runner is NAME, a real `serve` on [`platform`].
    fn on(b: &saman::Blocking, name: &str, dir: &std::path::Path) -> Run {
        let (q, rx) = test_queue(b, dir, None, true);
        prove(&q, name);
        if name == LOCAL {
            start_here(
                b,
                &q,
                here::Spec {
                    root: dir.join("runner"),
                    bundles: None,
                    platform: Some(platform()),
                    probe: Default::default(),
                },
            )
            .unwrap();
        } else {
            let cfg = Config {
                root: dir.join("runner"),
                prefix: name.into(),
                hub_id: "h".into(),
                name: name.into(),
                watchdog: None,
                allow: Default::default(),
                io_pct: None,
                island: None,
                features: vec![],
                exe: None,
                light: true,
            };
            let link = here::link(&cfg, &platform(), &Default::default()).unwrap();
            let session = Session::start(
                name,
                Default::default(),
                link.channels,
                q.route(),
                q.link_events(),
            );
            q.add_runner_on_owner(remote(name, 600), session);
            // the serve thread ends with the test: its end is no event this test waits for
            drop(link.ended);
        }
        Run {
            q,
            rx,
            outcomes: vec![],
        }
    }

    /// Feeds the queue the link's events, a tick after each, until DONE holds; bounded, so a lost frame fails the row
    /// instead of hanging it.
    async fn until(&mut self, what: &str, done: impl Fn(&Queue) -> bool) {
        while !done(&self.q) {
            let now = crate::clock::wall_secs() as u64;
            let t = self.q.tick(now);
            self.outcomes.extend(t.outcomes);
            if done(&self.q) {
                break;
            }
            let ev = stund::real::timeout(std::time::Duration::from_secs(60), self.rx.recv())
                .await
                .unwrap_or_else(|_| panic!("no event of the link while waiting for {what}"))
                .unwrap_or_else(|| panic!("the link ended while waiting for {what}"));
            self.outcomes.extend(self.q.on_link(ev, now));
        }
    }

    /// The gate job `x1` (stage `nextest`, units `u1` and `u2`) run to its end on this queue's runner.
    async fn gate_job(&mut self, name: &str) {
        self.until("the runner to be ready", |q| {
            let name = name.to_string();
            q.core(move |st| {
                st.runners.get(&name).is_some_and(|r| r.ready.is_some())
                    && st.state_of(&name) == Some(RunnerState::Ready)
            })
        })
        .await;
        self.q.submit_on_owner(
            unit_job_as("x1", forseti::Role::Gate),
            crate::clock::wall_secs() as u64,
        );
        self.until("the job to end", |q| {
            q.job_on_owner("x1")
                .is_some_and(|j| j.phase.ended().is_some())
        })
        .await;
        // the end is in the store, but what the owner tells with it goes out after the writer's ack of its batch (a look at
        // the store is no drain of the output): settle until the job layer's end is in, so both paths show it
        stund::real::timeout(std::time::Duration::from_secs(30), async {
            while !self
                .outcomes
                .iter()
                .any(|o| matches!(o, Outcome::Done { id, .. } if id == "x1"))
            {
                self.outcomes.extend(self.q.settle_owner(false).outcomes);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the job layer was not told the end of x1"));
    }

    /// The job's end without the site it ran on: its verdict, and that it ran to it.
    fn end(&self) -> (forseti::Verdict, bool) {
        let end = self
            .q
            .job_on_owner("x1")
            .and_then(|j| j.phase.ended().cloned());
        let end = end.expect("the job ended");
        (end.verdict, matches!(end.how, jb::How::Ran(_)))
    }

    /// The unit passes the store holds for the stage, at the keys the units' files make: unit, and whether it passed.
    fn passes(&self) -> Vec<(String, bool)> {
        let id = unit_stage(forseti::Role::Gate);
        let units = ["u1", "u2"].map(|n| forseti::passkey::UnitDef {
            name: n.into(),
            dir: n.into(),
            deps: vec![],
        });
        let keys = id.unit_keys(&units, &unit_files());
        self.q.core(move |st| {
            ["u1", "u2"]
                .iter()
                .map(|u| {
                    (
                        u.to_string(),
                        st.store.pass(&id.digest(), u, &keys[*u]).is_some(),
                    )
                })
                .collect()
        })
    }

    /// The runs placement learned from, without the machine each ran on: verdict and how many.
    fn history(&self) -> Vec<String> {
        self.q.core(|st| {
            let key = forseti::history_key(&st.store.get("x1").unwrap().spec);
            st.history_of(&key)
                .iter()
                .map(|r| format!("{:?}", r.verdict))
                .collect()
        })
    }

    /// What the history holds and what the job's key is, for a failure's message: every key with its rows' machines and
    /// verdicts, the job's own key, and the attempts the job layer was told of.
    fn why_history(&self) -> String {
        let held = self.q.core(|st| {
            let own = forseti::history_key(&st.store.get("x1").unwrap().spec);
            let rows: Vec<String> = st
                .history
                .iter()
                .flat_map(|(k, m)| {
                    m.iter().map(move |(machine, runs)| {
                        format!("{k} on {machine}: {} rows", runs.len())
                    })
                })
                .collect();
            // every attempt the protocol holds, so a second attempt names how the first one ended
            let attempts: Vec<String> = st
                .attempts
                .attempts()
                .map(|((job, n), a)| format!("{job}.{n} on {}: {:?}", a.runner, a.state))
                .collect();
            format!("the job's key {own}; held: {rows:?}; attempts: {attempts:?}")
        });
        format!("{held}; told: {:?}", self.done())
    }

    /// The runs' machines.
    fn machines(&self) -> Vec<String> {
        self.q.core(|st| {
            let key = forseti::history_key(&st.store.get("x1").unwrap().spec);
            st.history_of(&key)
                .iter()
                .map(|r| r.machine.clone())
                .collect()
        })
    }

    /// What the job layer was told of its end: the attempt, the verdict and each row, without the machine.
    fn done(&self) -> Vec<(String, u32, Value)> {
        self.outcomes
            .iter()
            .filter_map(|o| match o {
                Outcome::Done {
                    id,
                    attempt,
                    result,
                    shared: None,
                    ..
                } => Some((
                    id.clone(),
                    *attempt,
                    json!({
                        "verdict": result["verdict"],
                        "rows": result["rows"].as_array().map(|rows| rows
                            .iter()
                            .map(|r| json!({"name": r["name"], "verdict": r["verdict"]}))
                            .collect::<Vec<_>>()),
                    }),
                )),
                _ => None,
            })
            .collect()
    }
}

// [D] the hub's start registers this machine's own runner as a setup message: the owner takes it before the restore
// (a queue nobody restored, as every hand-fed one, holds every other message), so the runner is there for the next call
// and gets ready (the cross-path row below then does not wait for ever)
#[test]
fn the_local_runner_is_registered_when_start_returns() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, d.path(), None, true);
            start_here(
                b,
                &q,
                here::Spec {
                    root: d.path().join("runner"),
                    bundles: None,
                    platform: Some(platform()),
                    probe: Default::default(),
                },
            )
            .unwrap();
            assert!(q.runner_on_owner(LOCAL).is_some());
        })
    })
    .unwrap();
}

// [D] real serve on a fake platform (runners rebuild, item 3: one path): the same gate job run on this machine's own
// runner and on another runner ends with the same verdict, the same unit passes, the same history (but for the
// machine) and the same end told to the job layer; the only difference is where it says it ran
#[test]
fn the_same_job_run_by_the_local_runner_and_by_another_ends_the_same() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (dl, dr) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let mut local = Run::on(b, LOCAL, dl.path());
            let mut other = Run::on(b, "r1", dr.path());
            local.gate_job(LOCAL).await;
            other.gate_job("r1").await;
            assert_eq!(local.end(), other.end());
            assert_eq!(local.end(), (forseti::Verdict::Pass, true));
            assert_eq!(local.passes(), other.passes());
            assert_eq!(
                local.passes(),
                vec![("u1".to_string(), true), ("u2".to_string(), true)]
            );
            assert_eq!(
                local.history(),
                other.history(),
                "local: {}; other: {}",
                local.why_history(),
                other.why_history()
            );
            assert_eq!(local.history().len(), 1);
            assert_eq!(local.machines(), vec![LOCAL.to_string()]);
            assert_eq!(other.machines(), vec!["r1".to_string()]);
            assert_eq!(local.done(), other.done());
            assert_eq!(local.done().len(), 1, "{:?}", local.done());
        })
    })
    .unwrap();
}
