//! The user's pause of a runner (runner faults, item 4) and this machine's own record: the registry's record is the one
//! store of every fact the user set on a runner, this machine's (`local`) too; the queue holds a copy that the registry
//! writes in the same turn. test-pattern: [D] the rig's registry over a memory store.

use super::*;
use crate::runners::link::Session;
use crate::runners::queue::LOCAL;
use crate::runners::transport::Channel;
use runstav::methods::runners::SwitchParams;

/// The record the store holds for NAME.
async fn record_of(r: &Rig, name: &str) -> Option<Record> {
    r.store
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.name == name)
}

// [D] the rig (the user, 2026-12-20: "runner pause NAME"): a pause is kept in the runner's record with who paused it, the
// queue holds the runner off, and the row says it; resume takes both away
#[test]
fn a_pause_is_kept_in_the_runners_record_and_resume_takes_it_away() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            until_ready(&r.q).await;
            let row = r.reg.pause("r1", "user").await;
            assert!(row.is_ok(), "{row:?}");
            assert_eq!(row.unwrap().paused_by.as_deref(), Some("user"));
            let kept = record_of(&r, "r1").await.unwrap();
            assert_eq!(kept.paused.as_ref().map(|p| p.by.as_str()), Some("user"));
            assert!(r.q.paused_on_owner("r1"), "the queue holds it off");
            let row = r.reg.resume("r1").await.unwrap();
            assert_eq!(row.paused_by, None);
            assert_eq!(record_of(&r, "r1").await.unwrap().paused, None);
            assert!(!r.q.paused_on_owner("r1"));
            assert!(
                r.reg.pause("nobody", "user").await.is_err(),
                "a runner that is not there"
            );
        })
    })
    .unwrap();
}

// [D] the rig: another hub's runner has the account of r1. The hub does not dial r1 again by itself; the row says who has
// the account and what to do, and `runner resume r1` links it again
#[test]
fn a_runner_whose_account_is_taken_is_linked_again_only_when_the_user_asks() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let who = "the runner in /other/runner of hub hub, process 7, serving";
            *saman::lock(&r.refused_serve) =
                Some(crate::runners::registry::budgeted::Refused::Taken(who));
            r.reg.connect(&r.rec).await.unwrap();
            let row = || async { r.reg.list().await.unwrap().remove(0) };
            let said = row().await.account_taken.expect("the row says why");
            assert!(
                said.contains(who) && said.contains("drgnx runner resume r1"),
                "{said}"
            );
            assert!(
                !r.q.needs_redial("r1").await.unwrap(),
                "it is dialled again by itself"
            );
            r.reg.resume("r1").await.unwrap();
            until_ready(&r.q).await;
            assert_eq!(row().await.account_taken, None);
        })
    })
    .unwrap();
}

// [D] the rig: this machine's switches are kept in its own record (`local`), never in the job store; the list of runners
// does not show it; a new hub's local runner seeded from that record has the switches as the user left them, and
// `runner pause local` is the same fact as `runner switch --jobs off`
#[test]
fn this_machines_switches_are_kept_in_its_record_and_seed_a_new_hub() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let s = r
                .reg
                .switch(
                    SwitchParams {
                        jobs: Some(false),
                        battery_ok: Some(false),
                        heavy_for_min: Some(90),
                    },
                    "user",
                    NOW,
                )
                .await
                .unwrap();
            assert!(!s.jobs && !s.battery_ok, "{s:?}");
            let local = record_of(&r, LOCAL).await.expect("a record for local");
            assert_eq!(local.paused.as_ref().map(|p| p.by.as_str()), Some("user"));
            assert!(local.battery_pause, "{local:?}");
            assert_eq!(local.local.heavy_until, Some(NOW + 90 * 60));
            let names: Vec<String> = r
                .reg
                .list()
                .await
                .unwrap()
                .into_iter()
                .map(|x| x.name)
                .collect();
            assert_eq!(names, vec!["r1".to_string()], "local is no row of the list");
            let dir = tempfile::tempdir().unwrap();
            let fresh = LocalRunner::new(b, Admission::Fixed(1), dir.path());
            seed_local(Some(&local), &fresh);
            assert!(!fresh.jobs_on(), "paused after the restart");
            assert_eq!(
                fresh.switches(),
                (false, Some(NOW + 90 * 60)),
                "as set, after the restart"
            );
            let row = r.reg.resume(LOCAL).await.unwrap();
            assert_eq!(row.name, LOCAL);
            assert_eq!(record_of(&r, LOCAL).await.unwrap().paused, None);
            let read = r
                .reg
                .switch(SwitchParams::default(), "user", NOW)
                .await
                .unwrap();
            assert!(read.jobs, "resume local is the jobs switch on");
            r.reg.pause(LOCAL, "user").await.unwrap();
            let read = r
                .reg
                .switch(SwitchParams::default(), "user", NOW)
                .await
                .unwrap();
            assert!(!read.jobs, "pause local is the jobs switch off");
            let defaults = LocalRunner::new(b, Admission::Fixed(1), dir.path());
            seed_local(None, &defaults);
            assert!(defaults.jobs_on(), "no record: the defaults");
        })
    })
    .unwrap();
}

// [D] the rig (the user, 2026-12-23: jobs run on battery unless the pause is switched on): the record of an older hub
// never pauses, as its off was the default and no choice; the pause that the user sets now stays off in a new hub, after
// an update too, until the user takes it back
#[test]
fn only_a_pause_that_the_user_sets_stops_this_machines_jobs_on_battery() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let dir = tempfile::tempdir().unwrap();
            // what a hub that starts over REC does with a job on battery
            let runs_on_battery = |rec: Option<&Record>| {
                let local = LocalRunner::new(b, Admission::Fixed(1), dir.path());
                seed_local(rec, &local);
                local.switches().0
            };
            assert!(runs_on_battery(None), "no record");
            let battery = |on: bool| SwitchParams {
                battery_ok: Some(on),
                ..SwitchParams::default()
            };
            r.reg.switch(battery(true), "user", NOW).await.unwrap();
            let kept = record_of(&r, LOCAL).await.unwrap();
            assert!(runs_on_battery(Some(&kept)), "switched on");
            for old in [true, false] {
                let mut json = serde_json::to_value(&kept).unwrap();
                json.as_object_mut().unwrap().remove("battery_pause");
                json["local"] = serde_json::json!({"battery_ok": old, "heavy_until": null});
                let rec: Record = serde_json::from_value(json).unwrap();
                assert!(runs_on_battery(Some(&rec)), "an older hub's {old}");
            }
            r.reg.switch(battery(false), "user", NOW).await.unwrap();
            let kept = record_of(&r, LOCAL).await.unwrap();
            assert!(!runs_on_battery(Some(&kept)), "the pause stays");
            // another switch leaves it
            r.reg
                .switch(
                    SwitchParams {
                        heavy_for_min: Some(5),
                        ..SwitchParams::default()
                    },
                    "user",
                    NOW,
                )
                .await
                .unwrap();
            let kept = record_of(&r, LOCAL).await.unwrap();
            assert!(!runs_on_battery(Some(&kept)), "and over another switch");
        })
    })
    .unwrap();
}

// [D] the rig: the older hub that `update --back` starts reads `local.battery_ok` in this machine's record. A hub of this
// build that writes the record again leaves it as the older hub wrote it, until the user sets the pause here: then it
// says that choice
#[test]
fn the_way_back_to_an_older_hub_keeps_this_machines_battery_switch() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.pause(LOCAL, "user").await.unwrap();
            let kept = record_of(&r, LOCAL).await.unwrap();
            let older_reads = async |r: &Rig| {
                let rec = record_of(r, LOCAL).await.unwrap();
                serde_json::to_value(&rec).unwrap()["local"]["battery_ok"].as_bool()
            };
            for old in [false, true] {
                let mut json = serde_json::to_value(&kept).unwrap();
                json.as_object_mut().unwrap().remove("battery_pause");
                json["local"] = serde_json::json!({"battery_ok": old, "heavy_until": null});
                let rec: Record = serde_json::from_value(json).unwrap();
                r.store.put(&rec).await.unwrap();
                r.reg.resume(LOCAL).await.unwrap();
                assert_eq!(older_reads(&r).await, Some(old), "written again");
            }
            for set in [false, true] {
                let p = SwitchParams {
                    battery_ok: Some(set),
                    ..SwitchParams::default()
                };
                r.reg.switch(p, "user", NOW).await.unwrap();
                assert_eq!(older_reads(&r).await, Some(set), "set here");
            }
        })
    })
    .unwrap();
}

// [D] the rig: `runner profile r1 --battery-ok off` keeps the pause in r1's record and gives it to the queue; another
// change of the profile leaves it, a hub's start gives it to the queue again, and `on` takes it away
#[test]
fn a_runners_battery_pause_is_kept_in_its_record_and_seeds_the_queue() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            until_ready(&r.q).await;
            let set =
                |v: serde_json::Value| -> wire::SetParams { serde_json::from_value(v).unwrap() };
            assert!(!r.q.battery_paused_on_owner("r1"), "the default");
            r.reg
                .set(set(serde_json::json!({"name": "r1", "battery_ok": false})))
                .await
                .unwrap();
            r.reg
                .set(set(serde_json::json!({"name": "r1", "accept": "all"})))
                .await
                .unwrap();
            assert!(record_of(&r, "r1").await.unwrap().battery_pause);
            assert!(r.q.battery_paused_on_owner("r1"));
            r.q.set_battery_pause_on_owner("r1", false);
            r.reg.seed_queue("r1").await.unwrap();
            assert!(r.q.battery_paused_on_owner("r1"), "a hub's start");
            r.reg
                .set(set(serde_json::json!({"name": "r1", "battery_ok": true})))
                .await
                .unwrap();
            assert!(!record_of(&r, "r1").await.unwrap().battery_pause);
            assert!(!r.q.battery_paused_on_owner("r1"));
        })
    })
    .unwrap();
}

// [D] (the org hub's step 9, 2026-11-28): this machine is the runner `local`: `runner feature local build-net on
// --project P` lets it build P's images, and off takes that back; the opt-in is kept in this machine's record
#[test]
fn runner_feature_local_switches_this_machines_build_net_per_project() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let p = |on: bool| -> wire::FeatureParams {
                serde_json::from_value(serde_json::json!(
                    {"name": "local", "project": "drgnx", "feature": "build-net", "on": on}
                ))
                .unwrap()
            };
            let row = r.reg.feature(p(true)).await;
            assert!(row.is_ok(), "{row:?}");
            let row = row.unwrap();
            assert_eq!(row.name, "local");
            assert!(
                row.features.contains(&"drgnx:build-net".to_string()),
                "{row:?}"
            );
            let drgnx = ProjectId::from("drgnx");
            assert!(r.q.local_feature_on_owner(&drgnx, Feature::BuildNet));
            assert!(!r.q.local_feature_on_owner(&ProjectId::from("other"), Feature::BuildNet));
            assert!(
                record_of(&r, LOCAL)
                    .await
                    .expect("a record for local")
                    .enabled
                    .contains(&(Feature::BuildNet, drgnx.clone())),
                "kept in the record"
            );
            r.reg.feature(p(false)).await.unwrap();
            assert!(!r.q.local_feature_on_owner(&drgnx, Feature::BuildNet));
            assert!(record_of(&r, LOCAL).await.unwrap().enabled.is_empty());
        })
    })
    .unwrap();
}

// [D] the rig: `nested-containers` is refused where the probe said that the runner folder mounts no overlay, with the reason,
// and nothing is kept, for this machine too; another reason of the machine does not refuse it, and turning it off is always
// allowed
#[test]
fn nested_containers_is_refused_where_the_runner_folder_mounts_no_overlay() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            until_ready(&r.q).await;
            let of = |name: &str, on: bool| -> wire::FeatureParams {
                serde_json::from_value(serde_json::json!(
                    {"name": name, "project": "drgnx", "feature": "nested-containers", "on": on}
                ))
                .unwrap()
            };
            let p = |on| of("r1", on);
            let says = |word: &str| {
                let f = format!("nested-containers-no:{word}");
                r.q.set_features_on_owner("r1", vec!["podman".into(), f]);
            };
            says("overlay");
            let no = r.reg.feature(p(true)).await;
            assert!(
                matches!(&no, Err(RegError::Refused(m)) if m.contains("mounts no overlay")),
                "{no:?}"
            );
            assert!(record_of(&r, "r1").await.unwrap().enabled.is_empty());
            assert!(r.reg.feature(p(false)).await.is_ok());
            until_ready(&r.q).await;
            says("subuid");
            assert!(r.reg.feature(p(true)).await.is_ok());
            assert_eq!(record_of(&r, "r1").await.unwrap().enabled.len(), 1);
            // this machine's own runner
            let channel =
                || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
            let channels = Channels {
                control: channel(),
                bulk_in: channel(),
                bulk_out: channel(),
            };
            let local = RemoteRunner {
                os: Default::default(),
                arch: "x86_64".into(),
                name: LOCAL.into(),
                trust: forseti::RunnerTrust::Mine,
                accept: forseti::Accept::All,
                grace_s: 600,
                image: None,
                role: forseti::MachineRole::Shared,
                enabled: Default::default(),
            };
            let events = r.q.link_events();
            let session = Session::start(LOCAL, Default::default(), channels, r.q.route(), events);
            r.q.add_runner_on_owner(local, session);
            r.q.set_features_on_owner(LOCAL, vec!["nested-containers-no:overlay".into()]);
            let no = r.reg.feature(of(LOCAL, true)).await;
            assert!(
                matches!(&no, Err(RegError::Refused(m)) if m.contains("mounts no overlay")),
                "{no:?}"
            );
            assert!(
                record_of(&r, LOCAL)
                    .await
                    .is_none_or(|x| x.enabled.is_empty())
            );
        })
    })
    .unwrap();
}

// [D] the rig (audit M2: one turn for every runner, so the dial of a host that does not answer held each change of every
// other runner): while r1's link at the hub's start stands still in its bundle copy, a pause of this machine answers at
// once. The copy cannot end here (its gate has no place until the test adds one); the bound is real time, for a failure
#[test]
fn a_pause_answers_while_another_runners_dial_stands_still() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            let r = rig_copying(b, gate.clone()).await;
            let mut start = Box::pin(r.reg.connect_all());
            until_copy_command(&mut start, &r, 1).await;
            let pause = r.reg.pause(LOCAL, "user");
            tokio::pin!(pause);
            let bound = stund::real::sleep(Duration::from_secs(30));
            tokio::pin!(bound);
            let row = tokio::select! {
                biased;
                row = &mut pause => row,
                () = &mut start => panic!("the start ended with its copy held"),
                () = &mut bound => panic!("the pause waited for r1's dial"),
            };
            assert!(row.is_ok(), "{row:?}");
            assert!(r.q.paused_on_owner(LOCAL), "the queue holds it off");
            gate.add_permits(100);
        })
    })
    .unwrap();
}

// [D] the rig (prevention B): a runner's turn is on the control plane in each of its steps, so a blocking call in it (not
// the async dial, which waits off the thread) is the plane's fault; the thread is free again after the turn
#[test]
fn a_registry_turn_is_on_the_control_plane() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let seen = r
                .reg
                .turn("r1", |_| async { Ok(saman::plane::on()) })
                .await
                .unwrap();
            assert_eq!(seen, Some("runners-registry"));
            assert_eq!(saman::plane::on(), None);
        })
    })
    .unwrap();
}
