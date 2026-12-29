//! test-pattern: [D] the relay's machine, stepped by hand, and a property over random orders of what happens to it.

use super::*;
use proptest::prelude::*;

fn jr() -> JobRef {
    JobRef {
        job: "x1".into(),
        attempt: 1,
        nonce: hofr::Nonce([1; 16]),
    }
}

fn send(f: Frame) -> Do {
    Do::Send(Box::new(f))
}

fn said(f: Frame) -> Input {
    Input::Runner(Box::new(f))
}
fn up() -> Machine {
    let mut m = Machine::new();
    m.step(Input::Started(jr()));
    m.step(said(Frame::StreamOpen { r: jr() }));
    m
}

fn data(offset: u64, bytes: &[u8]) -> Input {
    said(Frame::StreamData {
        r: jr(),
        offset,
        bytes: bytes.to_vec(),
    })
}

#[test]
fn the_hubs_first_bytes_wait_for_the_stream_and_go_in_order() {
    let mut m = Machine::new();
    assert_eq!(m.step(Input::Hub(b"init".to_vec())), vec![]);
    assert_eq!(
        m.step(Input::Started(jr())),
        vec![send(Frame::StreamOpen { r: jr() })]
    );
    assert_eq!(
        m.step(said(Frame::StreamOpen { r: jr() })),
        vec![send(Frame::StreamData {
            r: jr(),
            offset: 0,
            bytes: b"init".to_vec()
        })]
    );
    assert_eq!(
        m.step(data(0, b"ok")),
        vec![
            Do::Write(b"ok".to_vec()),
            send(Frame::StreamCredit { r: jr(), upto: 2 })
        ]
    );
}

#[test]
fn a_full_window_stops_the_reads_until_the_runner_credits() {
    let mut m = up();
    let chunk = m.room().min(MAX_CHUNK);
    while m.room() > 0 {
        let n = m.room().min(chunk);
        m.step(Input::Hub(vec![0; n]));
    }
    m.step(said(Frame::StreamCredit { r: jr(), upto: 100 }));
    assert_eq!(m.room(), 100);
}

#[test]
fn each_end_says_why_and_whether_the_job_stops() {
    let mut m = up();
    assert_eq!(
        m.step(Input::HubClosed),
        vec![
            send(Frame::StreamClose {
                r: jr(),
                why: StreamEnd::HubClosed
            }),
            Do::Stop,
            Do::Close
        ]
    );
    assert_eq!(m.state(), &State::Ended(StreamEnd::HubClosed));
    let mut m = up();
    let adapter = Frame::StreamClose {
        r: jr(),
        why: StreamEnd::AdapterEnded,
    };
    assert_eq!(m.step(said(adapter)), vec![Do::Close]);
    let mut m = up();
    assert_eq!(m.step(Input::JobEnded), vec![Do::Close]);
    let mut m = up();
    let gap = m.step(data(3, b"x"));
    assert!(matches!(
        m.state(),
        State::Ended(StreamEnd::Protocol { .. })
    ));
    assert_eq!(&gap[1..], &[Do::Stop, Do::Close]);
}

#[test]
fn a_frame_of_another_attempt_changes_nothing() {
    let mut m = up();
    let other = JobRef { attempt: 2, ..jr() };
    let f = Frame::StreamClose {
        r: other,
        why: StreamEnd::Busy,
    };
    assert_eq!(m.step(said(f)), vec![]);
    assert_eq!(m.state(), &State::Up(jr()));
}

#[derive(Clone, Debug)]
enum Step {
    Started,
    Open,
    Data(u8),
    Credit(u16),
    Hub(u16),
    HubClosed,
    RunnerClosed,
    JobEnded,
    LinkLost,
}

fn step_of() -> impl Strategy<Value = Step> {
    prop_oneof![
        Just(Step::Started),
        Just(Step::Open),
        any::<u8>().prop_map(Step::Data),
        any::<u16>().prop_map(Step::Credit),
        any::<u16>().prop_map(Step::Hub),
        Just(Step::HubClosed),
        Just(Step::RunnerClosed),
        Just(Step::JobEnded),
        Just(Step::LinkLost),
    ]
}

proptest! {
    // whatever the order: every byte of the hub goes to the runner once, in order, and none past the window; the runner's
    // bytes reach the hub in order; an end comes once, and after it nothing more is done
    #[test]
    fn a_relay_keeps_its_bytes_and_ends_once(steps in proptest::collection::vec(step_of(), 1..40)) {
        let mut m = Machine::new();
        let (mut fed, mut sent, mut got, mut closes, mut credited) = (0u64, 0u64, 0u64, 0, 0u64);
        for s in steps {
            let ended = matches!(m.state(), State::Ended(_));
            let input = match s {
                Step::Started => Input::Started(jr()),
                Step::Open => said(Frame::StreamOpen { r: jr() }),
                Step::Data(n) => data(got, &vec![1; usize::from(n)]),
                Step::Credit(n) => {
                    let upto = (credited + u64::from(n)).min(sent);
                    said(Frame::StreamCredit { r: jr(), upto })
                }
                Step::Hub(n) => {
                    let n = usize::from(n).min(m.room());
                    fed += n as u64;
                    Input::Hub(vec![2; n])
                }
                Step::HubClosed => Input::HubClosed,
                Step::RunnerClosed => said(Frame::StreamClose { r: jr(), why: StreamEnd::Busy }),
                Step::JobEnded => Input::JobEnded,
                Step::LinkLost => Input::LinkLost,
            };
            if let Input::Runner(f) = &input
                && let Frame::StreamCredit { upto, .. } = &**f
                && matches!(m.state(), State::Up(_))
            {
                credited = *upto;
            }
            let acts = m.step(input);
            if ended {
                prop_assert!(acts.is_empty());
            }
            for a in acts {
                match a {
                    Do::Send(f) => {
                        if let Frame::StreamData { offset, bytes, .. } = *f {
                            prop_assert_eq!(offset, sent);
                            sent += bytes.len() as u64;
                        }
                    }
                    Do::Write(bytes) => got += bytes.len() as u64,
                    Do::Close => closes += 1,
                    _ => {}
                }
            }
            prop_assert!(sent <= fed);
            prop_assert!(sent - credited <= WINDOW);
            prop_assert_eq!(closes, usize::from(matches!(m.state(), State::Ended(_))));
            if matches!(m.state(), State::Up(_)) {
                prop_assert_eq!(sent, fed);
            }
        }
    }
}
