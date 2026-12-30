//! The thread of each extension: it starts at the first call, and each call that is taken ends once with its outcome,
//! whatever ends the extension, its thread or the editor.
//! test-pattern: the real hosts and the real editor over a world of documents whose journal can be held; the outcomes
//! come on a channel, and each wait has a bound.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

use bod::Origin;
use mal::rights::Right;
use sattr::Place;
use sattr::fleet::{Done, Fleet, Outcome, Source};
use sattr::generated::drgnx_api_v0_2_0::types::ErrorKind;

use crate::world::{Rig, all, asked, at, place, rig};

const BOUND: Duration = Duration::from_secs(5);

/// Succeeds at once.
const FINE: &str = "return { run = function() return true end }";

/// Waits in document 9, whose journal a test holds, then calls the API again.
const HELD: &str = "return { run = function()
    drgnx.buffers.text(9, 0, 1, 0)
    assert(drgnx.buffers.language(9))
    return true
end }";

pub fn fleet_over(rig: &Rig) -> (Fleet, Receiver<Done>) {
    let api = Arc::clone(&rig.api);
    let (tx, rx) = channel();
    let fleet = Fleet::new(
        &rig.ex,
        Arc::new(move |_: &str| Arc::clone(&api)),
        Arc::new(move |done| {
            saman::delivered(tx.send(done), "the outcome of a call");
        }),
    )
    .expect("a fleet");
    (fleet, rx)
}

pub fn next(rx: &Receiver<Done>) -> Done {
    saman::entry(|b| saman::recv_timeout(b, rx, BOUND))
        .expect("a thread")
        .expect("the call ends")
}

/// Ends FLEET; the names of the extensions whose thread did not end.
pub fn end(fleet: &Fleet) -> Vec<String> {
    saman::entry(|b| fleet.end(b, BOUND)).expect("a thread")
}

fn load(fleet: &Fleet, name: &str, script: &str) {
    fleet
        .add(name, Source::Luau(script.to_string()))
        .expect("loads");
}

fn at_nine() -> sattr::Asked {
    asked(
        Origin::User,
        Place {
            document: 9,
            project: None,
            ..place()
        },
    )
}

#[test]
fn a_call_that_is_taken_ends_with_its_outcome() {
    let rig = rig(Vec::new());
    let (fleet, done) = fleet_over(&rig);
    load(&fleet, "x", FINE);
    let ticket = fleet.post("x", at(Origin::User), "go").expect("taken");
    let ran = next(&done);
    assert_eq!(
        (ran.extension.as_str(), ran.ticket, ran.outcome),
        ("x", ticket, Outcome::Ran)
    );
    assert_eq!(fleet.started(), 1);
    assert_eq!(end(&fleet), Vec::<String>::new());
    assert_eq!(fleet.started(), 0, "no thread after the end");
}

#[test]
fn a_call_to_an_extension_that_is_not_loaded_is_not_found() {
    let rig = rig(Vec::new());
    let (fleet, _done) = fleet_over(&rig);
    assert_eq!(
        fleet.post("nobody", at(Origin::User), "go"),
        Err(ErrorKind::NotFound)
    );
}

#[test]
fn init_runs_in_the_thread_before_the_first_call() {
    let rig = rig(Vec::new());
    let (fleet, done) = fleet_over(&rig);
    load(
        &fleet,
        "x",
        "local ready = false
         return {
             init = function()
                 assert(drgnx.commands.register({ id = 'go', title = 'T', doc = 'D', args = {}, exposure = 'palette' }))
                 ready = true
             end,
             run = function() assert(ready, 'no init') return true end,
         }",
    );
    fleet.post("x", at(Origin::User), "go").expect("taken");
    assert_eq!(next(&done).outcome, Outcome::Ran);
    let ui = saman::lock(&rig.api).ui_reads();
    assert!(ui.commands().get("ext/x/go").is_some(), "its command");
    end(&fleet);
    assert!(
        ui.commands().get("ext/x/go").is_none(),
        "the end of its thread takes its command"
    );
}

#[test]
fn a_stop_answers_the_calls_that_wait_at_once_and_ends_the_one_that_runs() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    let (fleet, done) = fleet_over(&rig);
    load(&fleet, "x", HELD);
    let (waits, go) = rig.world.hold(9);
    let first = fleet.post("x", at_nine(), "go").expect("taken");
    saman::entry(|b| saman::recv_timeout(b, &waits, BOUND))
        .expect("a thread")
        .expect("the call is in the held journal");
    let second = fleet.post("x", at_nine(), "go").expect("taken");
    fleet.stop("x");
    // the first call still runs: the second one is answered with no wait for it
    let dropped = next(&done);
    assert_eq!(
        (dropped.ticket, dropped.outcome),
        (second, Outcome::Dropped(ErrorKind::Refused))
    );
    assert_eq!(fleet.post("x", at_nine(), "go"), Err(ErrorKind::Refused));
    drop(go);
    let ended = next(&done);
    assert_eq!(
        (ended.ticket, ended.outcome),
        (first, Outcome::Failed(ErrorKind::Refused))
    );
    assert_eq!(end(&fleet), Vec::<String>::new());
}

#[test]
fn an_extension_that_the_editor_turned_off_takes_no_call() {
    let rig = rig(Vec::new());
    let (fleet, done) = fleet_over(&rig);
    load(&fleet, "x", FINE);
    fleet.post("x", at(Origin::User), "go").expect("taken");
    assert_eq!(next(&done).outcome, Outcome::Ran);
    saman::lock(&rig.api).stop_extension("x");
    assert_eq!(
        fleet.post("x", at(Origin::User), "go"),
        Err(ErrorKind::Refused)
    );
    assert_eq!(end(&fleet), Vec::<String>::new());
}

#[test]
fn an_extension_that_fails_three_times_takes_no_more_calls() {
    let rig = rig(Vec::new());
    let (fleet, done) = fleet_over(&rig);
    load(&fleet, "x", "return { run = function() error('no') end }");
    for _ in 0..sattr::Limits::DEFAULT.failures {
        fleet.post("x", at(Origin::User), "go").expect("taken");
    }
    for _ in 0..sattr::Limits::DEFAULT.failures {
        assert_eq!(next(&done).outcome, Outcome::Failed(ErrorKind::Invalid));
    }
    assert_eq!(
        fleet.post("x", at(Origin::User), "go"),
        Err(ErrorKind::Refused)
    );
    end(&fleet);
}

#[test]
fn an_extension_that_does_not_load_answers_its_calls() {
    let rig = rig(Vec::new());
    let (fleet, done) = fleet_over(&rig);
    load(&fleet, "x", "return {");
    fleet.post("x", at(Origin::User), "go").expect("taken");
    let answer = next(&done);
    assert_eq!(answer.outcome, Outcome::Dropped(ErrorKind::Invalid));
    assert!(answer.detail.is_some(), "why it did not load");
    assert_eq!(
        fleet.post("x", at(Origin::User), "go"),
        Err(ErrorKind::Invalid)
    );
    end(&fleet);
}

#[test]
fn a_panic_in_the_thread_answers_the_call_and_ends_the_extension() {
    let rig = rig(Vec::new());
    saman::lock(&rig.api)
        .change_registry(|r| {
            r.register(
                bod::Command {
                    id: bod::CommandId::from("ext.boom"),
                    title: "Boom".to_string(),
                    doc: "Panics.".to_string(),
                    args: bod::ArgSpec::NONE,
                    source: bod::SourceLoc {
                        file: file!().to_string(),
                        line: line!(),
                    },
                    exposure: bod::Exposure::Extension,
                    needs: Some(Vec::new()),
                    group: None,
                },
                bod::handler(|_, _| panic!("a bug in a command")),
            )
        })
        .expect("registers");
    let (fleet, done) = fleet_over(&rig);
    load(
        &fleet,
        "x",
        "return { run = function() drgnx.commands.run('ext.boom', '') return true end }",
    );
    fleet.post("x", at(Origin::User), "go").expect("taken");
    assert_eq!(next(&done).outcome, Outcome::Failed(ErrorKind::Internal));
    assert_eq!(
        fleet.post("x", at(Origin::User), "go"),
        Err(ErrorKind::Internal)
    );
    assert_eq!(end(&fleet), Vec::<String>::new());
}

#[test]
fn after_the_end_no_call_is_taken() {
    let rig = rig(Vec::new());
    let (fleet, done) = fleet_over(&rig);
    load(&fleet, "x", FINE);
    load(&fleet, "never-called", FINE);
    fleet.post("x", at(Origin::User), "go").expect("taken");
    assert_eq!(next(&done).outcome, Outcome::Ran);
    assert_eq!(end(&fleet), Vec::<String>::new());
    for name in ["x", "never-called"] {
        assert_eq!(
            fleet.post(name, at(Origin::User), "go"),
            Err(ErrorKind::Unavailable),
            "{name}"
        );
    }
    assert!(fleet.add("late", Source::Luau(FINE.to_string())).is_err());
    assert_eq!(fleet.started(), 0);
}

#[test]
fn the_end_does_not_wait_for_a_call_that_does_not_end() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    let (fleet, done) = fleet_over(&rig);
    load(&fleet, "x", HELD);
    let (waits, go) = rig.world.hold(9);
    let first = fleet.post("x", at_nine(), "go").expect("taken");
    saman::entry(|b| saman::recv_timeout(b, &waits, BOUND))
        .expect("a thread")
        .expect("the call is in the held journal");
    let second = fleet.post("x", at_nine(), "go").expect("taken");
    // the journal is still held: the end says which thread it left
    let left = saman::entry(|b| fleet.end(b, Duration::from_millis(200))).expect("a thread");
    assert_eq!(left, ["x"]);
    let answers: Vec<_> = [next(&done), next(&done)]
        .into_iter()
        .map(|d| (d.ticket, d.outcome))
        .collect();
    assert_eq!(
        answers,
        [
            (second, Outcome::Dropped(ErrorKind::Unavailable)),
            (first, Outcome::Failed(ErrorKind::Unavailable)),
        ]
    );
    // the call returns late: it was answered, and it is not answered again
    drop(go);
    drop(fleet);
    let more = saman::entry(|b| saman::recv_timeout(b, &done, BOUND)).expect("a thread");
    assert_eq!(more.map(|d| d.ticket), Err(RecvTimeoutError::Disconnected));
}

/// Random posts, stops and ends, from fixed seeds: each call that is taken is answered exactly once.
#[test]
fn each_call_that_is_taken_is_answered_once_whatever_comes() {
    const NAMES: [&str; 4] = ["x", "y", "z", "nobody"];
    for seed in 1..=8u64 {
        let rig = rig(Vec::new());
        let (fleet, done) = fleet_over(&rig);
        load(&fleet, "x", FINE);
        load(&fleet, "y", "return { run = function() error('no') end }");
        load(&fleet, "z", "return {");
        let mut state = seed;
        let mut roll = move |n: u64| {
            // xorshift: the same sequence on every run
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut taken = BTreeSet::new();
        for _ in 0..300 {
            let name = NAMES[roll(4) as usize];
            match roll(100) {
                0 => fleet.stop(name),
                1 => saman::lock(&rig.api).stop_extension(name),
                2 if roll(4) == 0 => {
                    end(&fleet);
                }
                _ => {
                    if let Ok(ticket) = fleet.post(name, at(Origin::User), "go") {
                        assert!(taken.insert((name.to_string(), ticket)), "seed {seed}");
                    }
                }
            }
        }
        assert_eq!(end(&fleet), Vec::<String>::new(), "seed {seed}");
        assert_eq!(fleet.started(), 0, "seed {seed}");
        let mut answered = BTreeSet::new();
        for d in done.try_iter() {
            assert!(
                answered.insert((d.extension, d.ticket)),
                "seed {seed}: answered twice"
            );
        }
        assert!(!taken.is_empty(), "seed {seed}: the sequence posts");
        assert_eq!(answered, taken, "seed {seed}");
    }
}
