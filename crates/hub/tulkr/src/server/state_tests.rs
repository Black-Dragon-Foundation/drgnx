//! The rules of the step, a property test over random orders of events, and a simulation of a morning's work.

use super::state::*;
use proptest::prelude::*;
use styri::Loop;

const SETTINGS: Settings = Settings {
    idle_ms: 600_000,
    restarts: 2,
    window_ms: 600_000,
    stop_deadline_ms: 5_000,
};

/// The owner of one key: the state, the clock and whether the process is there, as the actor keeps them.
#[derive(Default)]
struct Owner {
    state: State,
    now_ms: u64,
    alive: bool,
    idle: Option<u64>,
    starts: u32,
}

impl Owner {
    fn give(&mut self, event: Event) -> Vec<Action> {
        let facts = Facts {
            now_ms: self.now_ms,
        };
        let (next, decisions) = Server::step(&self.state, &facts, &event, &(), &SETTINGS);
        self.state = next;
        let actions: Vec<Action> = decisions.iter().map(|d| d.action().clone()).collect();
        for action in &actions {
            match action {
                Action::Start => {
                    assert!(!self.alive, "a second process on {event:?}");
                    self.alive = true;
                    self.starts += 1;
                }
                Action::Stop | Action::Kill => assert!(self.alive, "no process to end"),
                Action::ArmIdle { number, .. } => self.idle = Some(*number),
                Action::ArmStopDeadline { .. } => {}
            }
        }
        actions
    }

    /// The process is gone, as the actor would report it.
    fn exit(&mut self) -> Vec<Action> {
        assert!(self.alive);
        self.alive = false;
        self.give(Event::Exited {
            log: "gone".into(),
            killed_for_memory: None,
        })
    }

    fn phase(&self) -> &Phase {
        self.state.phase()
    }

    fn ready(&mut self) {
        self.give(Event::Question(None));
        self.give(Event::Ready);
    }
}

#[test]
fn the_first_question_starts_the_server_and_a_second_starts_none() {
    let mut o = Owner::default();
    assert_eq!(o.give(Event::Question(None)), [Action::Start]);
    for _ in 0..9 {
        assert_eq!(o.give(Event::Question(None)), []);
    }
    assert_eq!((o.phase(), o.starts), (&Phase::Starting, 1));
}

#[test]
fn a_crash_starts_again_two_times_and_then_waits_for_the_user() {
    let mut o = Owner::default();
    o.ready();
    for _ in 0..2 {
        assert_eq!(o.exit(), [Action::Start]);
    }
    assert_eq!(o.exit(), []);
    assert!(matches!(o.phase(), Phase::Crashed { count: 3, .. }));
    assert_eq!(
        o.give(Event::Question(None)),
        [],
        "a question starts nothing"
    );
    assert_eq!(o.give(Event::UserStart(None)), [Action::Start]);
}

#[test]
fn an_old_crash_does_not_count() {
    let mut o = Owner::default();
    o.ready();
    for _ in 0..5 {
        assert_eq!(o.exit(), [Action::Start]);
        o.now_ms += SETTINGS.window_ms;
    }
}

#[test]
fn an_idle_server_stops_and_an_open_file_holds_it() {
    let mut o = Owner::default();
    o.ready();
    let first = o.idle.expect("a ready server has its timer");
    o.give(Event::Hold("window 1".into(), "a.rs".into()));
    assert_eq!(o.give(Event::IdleFired(first)), [], "held");
    o.give(Event::Release("window 1".into(), "a.rs".into()));
    let now = o.idle.unwrap();
    assert_eq!(o.give(Event::IdleFired(first)), [], "an older timer");
    assert!(o.give(Event::IdleFired(now)).contains(&Action::Stop));
    o.exit();
    assert_eq!(o.phase(), &Phase::Off(Off::Idle));
    assert_eq!(o.give(Event::Question(None)), [Action::Start]);
}

#[test]
fn a_closed_window_lets_go_only_its_own_holds() {
    let mut o = Owner::default();
    o.ready();
    o.give(Event::Hold("window 1".into(), "a.rs".into()));
    o.give(Event::Hold("window 2".into(), "a.rs".into()));
    o.give(Event::Closed("window 1".into()));
    assert_eq!(o.state.holds(), 1);
}

#[test]
fn a_stop_by_the_user_is_not_undone_by_a_question() {
    let mut o = Owner::default();
    o.ready();
    assert!(o.give(Event::UserStop).contains(&Action::Stop));
    assert_eq!(o.give(Event::Question(None)), [], "while it stops");
    o.exit();
    assert_eq!(o.give(Event::Question(None)), []);
    assert_eq!(o.phase(), &Phase::Off(Off::User));
    assert_eq!(o.give(Event::UserStart(None)), [Action::Start]);
}

#[test]
fn a_refused_server_starts_when_the_fact_changes() {
    let mut o = Owner::default();
    assert_eq!(o.give(Event::Question(Some(Refusal::NotTrusted))), []);
    assert_eq!(o.phase(), &Phase::Refused(Refusal::NotTrusted));
    assert_eq!(o.give(Event::Facts(None)), [Action::Start]);
}

#[test]
fn a_fact_that_refuses_a_running_server_ends_it() {
    let mut o = Owner::default();
    o.ready();
    let broken = Refusal::DenyListBroken {
        why: "a line".into(),
    };
    assert!(
        o.give(Event::Facts(Some(broken.clone())))
            .contains(&Action::Stop)
    );
    o.exit();
    assert_eq!(o.phase(), &Phase::Refused(broken));
}

#[test]
fn a_server_above_its_mark_restarts_once_and_then_is_too_large() {
    let mut o = Owner::default();
    o.ready();
    let mark = Event::HighMark {
        peak: 900,
        limit: 1000,
    };
    assert!(o.give(mark.clone()).contains(&Action::Stop));
    assert_eq!(o.exit(), [Action::Start]);
    o.give(Event::Ready);
    o.now_ms += 1;
    assert!(o.give(mark).contains(&Action::Stop));
    assert_eq!(o.exit(), []);
    assert_eq!(
        o.phase(),
        &Phase::TooLarge {
            peak: 900,
            limit: 1000
        }
    );
    assert_eq!(o.give(Event::Question(None)), []);
    o.give(Event::Limit);
    assert_eq!(o.give(Event::Question(None)), [Action::Start]);
}

#[test]
fn an_end_by_the_kernel_for_memory_is_too_large_at_once() {
    let mut o = Owner::default();
    o.ready();
    o.alive = false;
    o.give(Event::Exited {
        log: String::new(),
        killed_for_memory: Some((1000, 1000)),
    });
    assert!(matches!(o.phase(), Phase::TooLarge { .. }));
}

#[derive(Clone, Debug)]
enum Step {
    Give(Event),
    /// The process ends, when there is one.
    Exit,
    /// The start fails: there is no process. Only a server that starts, or stops while it starts, can say so.
    StartFails,
    Wait(u64),
    /// The newest idle timer fires.
    Idle,
    /// The hub starts again: the state is new, and the process that was left is ended.
    Restart,
}

fn refusal() -> impl Strategy<Value = Option<Refusal>> {
    prop_oneof![
        3 => Just(None),
        1 => Just(Some(Refusal::NotTrusted)),
        1 => Just(Some(Refusal::TurnedOff)),
    ]
}

fn step_strategy() -> impl Strategy<Value = Step> {
    let event = prop_oneof![
        refusal().prop_map(Event::Question),
        refusal().prop_map(Event::Facts),
        refusal().prop_map(Event::UserStart),
        Just(Event::UserStop),
        Just(Event::Limit),
        Just(Event::Loading("indexing".into())),
        Just(Event::Ready),
        Just(Event::Failed("no".into())),
        Just(Event::TurnBegan(7)),
        Just(Event::TurnEnded),
        Just(Event::HighMark { peak: 9, limit: 10 }),
        Just(Event::Hold("w".into(), "f".into())),
        Just(Event::Release("w".into(), "f".into())),
        Just(Event::Closed("w".into())),
        Just(Event::StopDeadline),
    ];
    prop_oneof![
        8 => event.prop_map(Step::Give),
        2 => Just(Step::Exit),
        1 => Just(Step::StartFails),
        1 => (0..1_000_000u64).prop_map(Step::Wait),
        1 => Just(Step::Idle),
        1 => Just(Step::Restart),
    ]
}

proptest! {
    #[test]
    fn server_property_one_process_and_every_state_has_a_way_out(
        steps in proptest::collection::vec(step_strategy(), 0..60),
    ) {
        let mut o = Owner::default();
        for step in steps {
            match step {
                Step::Give(event) => { o.give(event); }
                Step::Exit => { if o.alive { o.exit(); } }
                Step::StartFails => {
                    if o.alive && matches!(o.phase(), Phase::Starting | Phase::Stopping(_)) {
                        o.alive = false;
                        o.give(Event::StartFailed(Refusal::NotTrusted));
                    }
                }
                Step::Wait(ms) => o.now_ms += ms,
                Step::Idle => { if let Some(n) = o.idle { o.give(Event::IdleFired(n)); } }
                Step::Restart => o = Owner { now_ms: o.now_ms, ..Owner::default() },
            }
            prop_assert_eq!(o.alive, o.phase().runs(), "{:?}", o.phase());
        }
        // the way out, from wherever it is: the process ends, the facts are good and the user starts it
        o.give(Event::UserStart(None));
        if matches!(o.phase(), Phase::Stopping(_)) {
            o.exit();
        }
        o.give(Event::Ready);
        prop_assert!(matches!(o.phase(), Phase::Ready { .. } | Phase::Turn { .. } | Phase::Loading(_)), "{:?}", o.phase());
        o.give(Event::UserStop);
        if o.alive {
            o.exit();
        }
        prop_assert_eq!(o.phase(), &Phase::Off(Off::User));
    }
}

#[test]
fn a_simulation_of_a_morning_starts_the_server_once_for_each_busy_time() {
    let mut o = Owner::default();
    for _ in 0..3 {
        // a busy time: a question each minute
        for _ in 0..20 {
            o.give(Event::Question(None));
            if o.phase() == &Phase::Starting {
                o.give(Event::Ready);
            }
            o.give(Event::TurnBegan(1));
            o.give(Event::TurnEnded);
            o.now_ms += 60_000;
        }
        // then nobody asks: the newest timer fires
        o.now_ms += SETTINGS.idle_ms;
        let number = o.idle.unwrap();
        o.give(Event::IdleFired(number));
        o.exit();
    }
    assert_eq!(o.starts, 3);
}
