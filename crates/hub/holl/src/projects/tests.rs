//! The list of open projects over events.
//! test-pattern: pure state (D): no clock, no thread. The property tests run random events from a fixed seed.

use super::*;

fn asked_by(id: &str, by: Asker) -> Event {
    Event::Asked {
        id: id.into(),
        root: PathBuf::from(format!("/w/{id}")),
        by,
    }
}

fn asked(id: &str) -> Event {
    asked_by(id, Asker::Need)
}

fn sent(id: &str, epoch: u64) -> Event {
    Event::Sent {
        id: id.into(),
        epoch,
    }
}

fn opened(id: &str, epoch: u64) -> Event {
    Event::Opened {
        id: id.into(),
        epoch,
    }
}

fn closed(id: &str, epoch: u64) -> Event {
    Event::Closed {
        id: id.into(),
        epoch,
    }
}

fn reopen(id: &str, why: Again) -> Event {
    Event::Reopen { id: id.into(), why }
}

fn unopened(id: &str, kind: FailKind) -> Event {
    Event::Unopened {
        id: id.into(),
        root: PathBuf::from(format!("/w/{id}")),
        kind,
    }
}

fn session(checkout: &str) -> Holder {
    Holder::Session {
        id: "s1".into(),
        checkout: checkout.into(),
    }
}

fn hold(id: &str, holder: &Holder) -> Event {
    Event::Hold {
        id: id.into(),
        holder: holder.clone(),
    }
}

fn epoch_of(s: &State) -> u64 {
    match s {
        State::Opening { epoch, .. } | State::Open { epoch, .. } | State::Closing { epoch, .. } => {
            *epoch
        }
        State::Closed { .. } => 0,
    }
}

/// The epoch of ID's opening (0: it has none).
fn epoch(p: &OpenProjects, id: &str) -> u64 {
    p.get(id).map_or(0, |p| epoch_of(&p.state))
}

fn state(p: &OpenProjects, id: &str) -> Option<State> {
    p.get(id).map(|p| p.state)
}

fn followed(p: &OpenProjects, id: &str) -> Vec<String> {
    p.get(id)
        .map(|p| p.followed())
        .unwrap_or_default()
        .into_iter()
        .map(|c| c.to_string_lossy().into_owned())
        .collect()
}

/// Every opening that can be sent is sent; the ids.
fn send(p: &mut OpenProjects) -> Vec<String> {
    let mut ids = Vec::new();
    for (id, epoch) in p.to_send() {
        assert_eq!(p.transition(sent(&id, epoch)), Ok(vec![id.clone()]));
        ids.push(id);
    }
    ids
}

/// ID is asked for, sent and open.
fn open(p: &mut OpenProjects, id: &str) {
    assert_eq!(p.transition(asked(id)), Ok(vec![id.into()]));
    assert_eq!(send(p), [id]);
    let e = epoch(p, id);
    assert_eq!(p.transition(opened(id, e)), Ok(vec![id.into()]));
}

/// A list with the project "a" open.
fn open_a() -> OpenProjects {
    let mut p = OpenProjects::default();
    open(&mut p, "a");
    p
}

/// Catches: a project that opens again under its old epoch, or without its holders, so that whoever followed it cannot
/// tell the new opening from the old one and follows a project that is gone.
#[test]
fn a_project_that_opens_again_is_a_new_opening_with_its_holders() {
    let mut p = open_a();
    let first = epoch(&p, "a");
    let s = session("/w/a-wt");
    assert_eq!(p.transition(hold("a", &s)), Ok(vec!["a".into()]));
    assert_eq!(followed(&p, "a"), ["/w/a", "/w/a-wt"]);

    let why = Again::DenyListMoved;
    assert_eq!(p.transition(reopen("a", why)), Ok(vec!["a".into()]));
    assert!(followed(&p, "a").is_empty(), "a closing project");
    assert_eq!(p.transition(closed("a", first)), Ok(vec!["a".into()]));
    let second = epoch(&p, "a");
    assert!(second > first);
    assert_eq!(
        state(&p, "a"),
        Some(State::Opening {
            why: OpenWhy::Again(why),
            epoch: second,
            sent: false,
        })
    );
    assert_eq!(holders(&p, "a"), [s].into());
    // a report of the opening that is over, and one of an opening that nobody sent
    assert_eq!(p.transition(opened("a", first)), Err(Refused::Late));
    assert_eq!(p.transition(closed("a", first)), Err(Refused::Late));
    assert_eq!(p.transition(opened("a", second)), Err(Refused::Late));
    assert_eq!(send(&mut p), ["a"]);
    assert_eq!(p.transition(opened("a", second)), Ok(vec!["a".into()]));
    assert_eq!(followed(&p, "a"), ["/w/a", "/w/a-wt"]);
}

/// Catches: a last release that closes the project, and an ended connection that leaves its holds.
#[test]
fn the_last_release_of_a_checkout_ends_its_follow_and_not_the_project() {
    let mut p = open_a();
    let editor = |conn| Holder::Editor {
        conn,
        checkout: "/w/a-wt".into(),
    };
    for conn in [1, 2] {
        p.transition(hold("a", &editor(conn))).unwrap();
    }
    assert_eq!(
        p.transition(hold("a", &editor(1))),
        Ok(vec![]),
        "the same hold again"
    );
    assert_eq!(
        p.transition(Event::ConnGone { conn: 1 }),
        Ok(vec!["a".into()])
    );
    assert_eq!(followed(&p, "a"), ["/w/a", "/w/a-wt"]);
    assert_eq!(
        p.transition(Event::ConnGone { conn: 2 }),
        Ok(vec!["a".into()])
    );
    assert_eq!(followed(&p, "a"), ["/w/a"]);
    assert!(matches!(state(&p, "a"), Some(State::Open { .. })));
    assert_eq!(p.transition(Event::ConnGone { conn: 2 }), Ok(vec![]));
}

/// Catches: a reason that a later event overwrites: a delete while the project closes to open again stays a delete, and
/// a reopen does not bring back a project that is deleted.
#[test]
fn a_project_that_closes_for_good_stays_closed() {
    let mut p = open_a();
    let e = epoch(&p, "a");
    p.transition(reopen("a", Again::BaseMoved)).unwrap();
    let delete = Event::Delete { id: "a".into() };
    assert_eq!(p.transition(delete), Ok(vec!["a".into()]));
    assert_eq!(p.transition(asked("a")), Err(Refused::Closing));
    // a hold is known in each state, and opens nothing
    assert_eq!(
        p.transition(hold("a", &session("/w/a"))),
        Ok(vec!["a".into()])
    );
    assert_eq!(
        p.transition(hold("b", &session("/w/b"))),
        Err(Refused::NotAsked),
        "a project that nobody asked for"
    );
    assert_eq!(p.transition(reopen("a", Again::BaseMoved)), Ok(vec![]));
    assert_eq!(p.transition(closed("a", e)), Ok(vec!["a".into()]));
    let why = ClosedWhy::Deleted;
    assert_eq!(state(&p, "a"), Some(State::Closed { why }));
    assert_eq!(p.transition(reopen("a", Again::BaseMoved)), Ok(vec![]));
    // asked for again, it is a new opening, which can fail
    assert_eq!(p.transition(asked("a")), Ok(vec!["a".into()]));
    let next = epoch(&p, "a");
    assert!(next > e);
    let failed = Event::OpenFailed {
        id: "a".into(),
        epoch: next,
        kind: FailKind::Gone,
    };
    assert_eq!(p.transition(failed), Ok(vec!["a".into()]));
    let why = ClosedWhy::OpenFailed(FailKind::Gone);
    assert_eq!(state(&p, "a"), Some(State::Closed { why }));
}

/// Catches: a count that goes up at an end that is not the project's own (it was open, or it only waited), one that an
/// open does not clear, and a question that opens a project which ended the index process.
#[test]
fn a_project_that_ends_the_index_two_times_in_a_row_is_the_users_to_open() {
    let mut p = open_a();
    let suspect = |p: &OpenProjects, id: &str| p.get(id).is_some_and(|p| p.suspect);
    let end = |p: &mut OpenProjects| p.transition(Event::IndexEnded).unwrap();
    // an end while it is open, then one while it only waits
    assert_eq!(end(&mut p), ["a"]);
    assert_eq!(end(&mut p), Vec::<String>::new());
    assert!(!suspect(&p, "a"));
    // an end while it is opened, then an open: the next end is a first one again
    assert_eq!(send(&mut p), ["a"]);
    end(&mut p);
    assert!(suspect(&p, "a"));
    assert_eq!(send(&mut p), ["a"]);
    let e = epoch(&p, "a");
    p.transition(opened("a", e)).unwrap();
    assert!(!suspect(&p, "a"));
    for _ in 0..2 {
        end(&mut p);
        assert_eq!(send(&mut p), ["a"]);
    }
    assert_eq!(end(&mut p), ["a"]);
    let why = ClosedWhy::OpenFailed(FailKind::EndedIndex);
    assert_eq!(state(&p, "a"), Some(State::Closed { why }));

    assert_eq!(p.transition(asked("a")), Err(Refused::EndedIndex));
    assert_eq!(
        p.transition(reopen("a", Again::EngineInstalled)),
        Ok(vec![])
    );
    assert_eq!(
        p.transition(asked_by("a", Asker::User)),
        Ok(vec!["a".into()])
    );
    assert!(!suspect(&p, "a"), "the user's ask is a new start");
    assert_eq!(send(&mut p), ["a"]);
}

/// Catches: a holder that lives and is forgotten when its project closes: the project opens again later, for a question or
/// for the user, and nobody follows the checkout for the rest of the session. One that ends while the project is closed is
/// no holder of the next opening.
#[test]
fn a_holder_that_lives_holds_again_when_its_project_opens() {
    let failed = |p: &mut OpenProjects| {
        p.transition(reopen("a", Again::DenyListMoved)).unwrap();
        let e = epoch(p, "a");
        p.transition(closed("a", e)).unwrap();
        assert_eq!(send(p), ["a"]);
        let (id, epoch, kind) = ("a".into(), epoch(p, "a"), FailKind::Denied);
        p.transition(Event::OpenFailed { id, epoch, kind }).unwrap();
    };
    let ended_index = |p: &mut OpenProjects| {
        for _ in 0..3 {
            p.transition(Event::IndexEnded).unwrap();
            send(p);
        }
    };
    let deleted = |p: &mut OpenProjects| {
        let e = epoch(p, "a");
        p.transition(Event::Delete { id: "a".into() }).unwrap();
        p.transition(closed("a", e)).unwrap();
    };
    type Close<'a> = (&'a str, &'a dyn Fn(&mut OpenProjects));
    let closes: [Close; 3] = [
        ("the open failed", &failed),
        ("it ended the index process", &ended_index),
        ("its index was deleted", &deleted),
    ];
    let editor = Holder::Editor {
        conn: 1,
        checkout: "/w/a-ed".into(),
    };
    for (what, close) in closes {
        for gone in [false, true] {
            let mut p = open_a();
            for h in [&session("/w/a-wt"), &editor] {
                p.transition(hold("a", h)).unwrap();
            }
            close(&mut p);
            assert!(
                matches!(state(&p, "a"), Some(State::Closed { .. })),
                "{what}: {p:?}"
            );
            if gone {
                let session = "s1".into();
                p.transition(Event::SessionGone { session }).unwrap();
            }
            p.transition(asked_by("a", Asker::User)).unwrap();
            assert_eq!(send(&mut p), ["a"]);
            let e = epoch(&p, "a");
            p.transition(opened("a", e)).unwrap();
            let want: &[&str] = if gone {
                &["/w/a", "/w/a-ed"]
            } else {
                &["/w/a", "/w/a-ed", "/w/a-wt"]
            };
            assert_eq!(followed(&p, "a"), want, "{what}, the session gone: {gone}");
        }
    }
}

/// Catches: a holder that nobody knows, because the project's opening never began: the user's deny file had a problem from
/// the hub's start. The project says why it is closed, and the next opening follows the held checkout. Of a project that
/// is in the list, such a report changes nothing.
#[test]
fn a_project_that_never_opened_can_be_held() {
    let mut p = OpenProjects::default();
    let denied = unopened("a", FailKind::Denied);
    assert_eq!(p.transition(denied.clone()), Ok(vec!["a".into()]));
    let why = ClosedWhy::OpenFailed(FailKind::Denied);
    assert_eq!(state(&p, "a"), Some(State::Closed { why }));
    p.transition(hold("a", &session("/w/a-wt"))).unwrap();
    p.transition(asked("a")).unwrap();
    assert_eq!(p.transition(denied.clone()), Ok(vec![]), "it opens");
    assert_eq!(send(&mut p), ["a"]);
    let e = epoch(&p, "a");
    p.transition(opened("a", e)).unwrap();
    assert_eq!(p.transition(denied), Ok(vec![]), "it is open");
    assert_eq!(followed(&p, "a"), ["/w/a", "/w/a-wt"]);
}

/// A small generator: the same events on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Catches: a good project closed for the ends of a bad one. The index process opens what it is told in a random order
/// and ends when it comes to a bad project. Each good project is open at the end and each bad one is closed, after one
/// end for all the bad ones together and one more for each.
#[test]
fn one_bad_project_never_closes_another_one() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    for round in 0..200u64 {
        let ids: Vec<String> = (0..6).map(|n| format!("p{n}")).collect();
        let bad: BTreeSet<&String> = ids
            .iter()
            .take(1 + (round % 3) as usize)
            .collect::<BTreeSet<_>>();
        let mut p = OpenProjects::default();
        for id in &ids {
            assert_eq!(p.transition(asked(id)), Ok(vec![id.clone()]));
        }
        let mut ends = 0;
        // the opens that the process was told and has not answered
        let mut inside: Vec<(String, u64)> = Vec::new();
        for _ in 0..200 {
            for (id, epoch) in p.to_send() {
                p.transition(sent(&id, epoch)).unwrap();
                inside.push((id, epoch));
            }
            if inside.is_empty() {
                break;
            }
            let (id, epoch) = inside.swap_remove(rng.below(inside.len() as u64) as usize);
            if bad.contains(&id) {
                p.transition(Event::IndexEnded).unwrap();
                inside.clear();
                ends += 1;
            } else {
                p.transition(opened(&id, epoch)).unwrap();
            }
        }
        for id in &ids {
            let s = state(&p, id);
            if bad.contains(id) {
                assert!(blamed(&p, id), "{id} is bad: {s:?}");
            } else {
                assert!(
                    matches!(s, Some(State::Open { .. })),
                    "{id} is good: {s:?}, bad: {bad:?}"
                );
            }
        }
        assert_eq!(ends, 1 + bad.len(), "the ends for {bad:?}");
    }
}

/// Whether the list says that ID ended the index process.
fn blamed(p: &OpenProjects, id: &str) -> bool {
    let why = ClosedWhy::OpenFailed(FailKind::EndedIndex);
    state(p, id) == Some(State::Closed { why })
}

/// Catches: a project that keeps the blame for a fault of the process itself. Every project ends the process, and after
/// some ends (of any number) its supervisor gives up: no project closed since the last open is blamed, the ones that
/// waited are closed with the same reason, and nothing opens any more. A project closed before that open keeps its
/// reason, and a deleted one stays deleted.
#[test]
fn a_process_that_is_down_blames_no_project_of_its_last_ends() {
    for ends in 1..=6usize {
        let mut p = OpenProjects::default();
        // an earlier series: two ends, both of "old", and then an open
        assert_eq!(p.transition(asked("old")), Ok(vec!["old".into()]));
        for _ in 0..2 {
            assert_eq!(send(&mut p), ["old"]);
            p.transition(Event::IndexEnded).unwrap();
        }
        assert!(blamed(&p, "old"));
        open(&mut p, "gone");
        let gone = epoch(&p, "gone");
        p.transition(Event::Delete { id: "gone".into() }).unwrap();
        p.transition(closed("gone", gone)).unwrap();

        let ids: Vec<String> = (0..6).map(|n| format!("p{n}")).collect();
        for id in &ids {
            p.transition(asked(id)).unwrap();
        }
        for _ in 0..ends {
            assert!(!send(&mut p).is_empty());
            p.transition(Event::IndexEnded).unwrap();
        }
        assert_eq!(ids.iter().filter(|id| blamed(&p, id)).count(), ends - 1);

        assert_eq!(p.transition(Event::IndexDown), Ok(ids.clone()));
        let why = ClosedWhy::IndexDown;
        for id in &ids {
            assert_eq!(state(&p, id), Some(State::Closed { why }), "{id}");
        }
        assert!(blamed(&p, "old"), "the earlier series");
        let why = ClosedWhy::Deleted;
        assert_eq!(state(&p, "gone"), Some(State::Closed { why }));
        assert_eq!(p.to_send(), []);
        for by in [Asker::Need, Asker::User] {
            assert_eq!(p.transition(asked_by("p0", by)), Err(Refused::IndexDown));
        }
        assert_eq!(p.transition(Event::IndexDown), Ok(vec![]));
    }
}

/// Catches: a search that only a restart of the hub, which ends the agents, brings back. After the user's action each
/// project that the end of the process closed opens again, as a new opening with its holders, and another one can be asked
/// for. A project that is closed for a reason of its own stays closed, and after a stop of the hub nothing opens.
#[test]
fn the_users_action_opens_what_the_end_of_the_process_closed() {
    let mut p = open_a();
    let first = epoch(&p, "a");
    p.transition(hold("a", &session("/w/a-wt"))).unwrap();
    open(&mut p, "gone");
    let gone = epoch(&p, "gone");
    p.transition(Event::Delete { id: "gone".into() }).unwrap();
    p.transition(closed("gone", gone)).unwrap();
    p.transition(unopened("denied", FailKind::Denied)).unwrap();
    let down = |p: &mut OpenProjects| {
        p.transition(Event::IndexEnded).unwrap();
        p.transition(Event::IndexDown).unwrap();
        let why = ClosedWhy::IndexDown;
        assert_eq!(state(p, "a"), Some(State::Closed { why }));
    };
    down(&mut p);

    assert_eq!(p.transition(Event::IndexUp), Ok(vec!["a".into()]));
    let second = epoch(&p, "a");
    assert!(second > first);
    assert_eq!(
        state(&p, "a"),
        Some(State::Opening {
            why: OpenWhy::Again(Again::IndexEnded),
            epoch: second,
            sent: false,
        })
    );
    for (id, why) in [
        ("gone", ClosedWhy::Deleted),
        ("denied", ClosedWhy::OpenFailed(FailKind::Denied)),
    ] {
        assert_eq!(state(&p, id), Some(State::Closed { why }), "{id}");
    }
    assert_eq!(p.transition(Event::IndexUp), Ok(vec![]), "it runs already");
    assert_eq!(p.transition(asked("b")), Ok(vec!["b".into()]));
    assert_eq!(send(&mut p), ["a", "b"]);
    p.transition(opened("a", second)).unwrap();
    assert_eq!(followed(&p, "a"), ["/w/a", "/w/a-wt"]);

    down(&mut p);
    p.transition(Event::Stop).unwrap();
    assert_eq!(p.transition(Event::IndexUp), Ok(vec![]), "the hub stops");
    assert_eq!(p.to_send(), []);
}

/// Catches: a text that sends the user to a restart of the hub, or names no way out.
#[test]
fn the_text_of_a_search_that_is_down_names_the_action() {
    for text in [
        ClosedWhy::IndexDown.to_string(),
        Refused::IndexDown.to_string(),
    ] {
        assert!(text.contains("ratatoskr services restart index"), "{text}");
    }
}

/// Catches: a held project that did not open for a settings file that is now repaired, and is never tried again (a merge
/// that waits for it never lands).
#[test]
fn a_change_of_the_settings_tries_again_a_held_project_that_did_not_open() {
    let mut p = OpenProjects::default();
    let editor = Holder::Editor {
        conn: 1,
        checkout: "/w/a".into(),
    };
    for id in ["a", "b"] {
        p.transition(unopened(id, FailKind::Index)).unwrap();
    }
    p.transition(unopened("c", FailKind::Denied)).unwrap();
    p.transition(hold("a", &editor)).unwrap();
    p.transition(hold("c", &editor)).unwrap();
    assert_eq!(
        p.transition(Event::SettingsMoved),
        Ok(vec!["a".into(), "b".into()])
    );
    let may = State::Closed {
        why: ClosedWhy::MayOpen,
    };
    assert_eq!(state(&p, "b"), Some(may), "nobody holds it");
    assert!(matches!(
        p.get("a").map(|e| e.state),
        Some(State::Opening {
            why: OpenWhy::Again(Again::SettingsMoved),
            sent: false,
            ..
        })
    ));
}

/// A question that was answered with "not now" opens the project for the ones after it: one opening, however many ask. One
/// that failed is not tried at each question, and its reason is the refusal; it is tried again after a change of the
/// settings, and at once when the question itself has looked at the cause (the folder, the list of blocked files).
#[test]
fn a_project_that_nobody_waits_for_is_opened_once_until_the_cause_of_its_failure_can_be_gone() {
    let mut p = OpenProjects::default();
    let look = |p: &mut OpenProjects| p.transition(asked_by("a", Asker::Nobody));
    let fail = |p: &mut OpenProjects, kind| {
        send(p);
        let epoch = epoch(p, "a");
        let id = "a".into();
        p.transition(Event::OpenFailed { id, epoch, kind }).unwrap();
    };
    assert_eq!(look(&mut p), Ok(vec!["a".into()]));
    assert_eq!(look(&mut p), Err(Refused::Works), "it is being opened");
    send(&mut p);
    let begun = epoch(&p, "a");
    p.transition(opened("a", begun)).unwrap();
    assert_eq!(look(&mut p), Err(Refused::Works), "it is open");

    p.transition(reopen("a", Again::BaseMoved)).unwrap();
    assert_eq!(look(&mut p), Err(Refused::Works), "it opens again");
    let ends = epoch(&p, "a");
    p.transition(closed("a", ends)).unwrap();
    fail(&mut p, FailKind::Index);
    let why = ClosedWhy::OpenFailed(FailKind::Index);
    for _ in 0..2 {
        assert_eq!(look(&mut p), Err(Refused::Closed(why)));
    }
    p.transition(Event::SettingsMoved).unwrap();
    assert_eq!(look(&mut p), Ok(vec!["a".into()]));
    for kind in [FailKind::Gone, FailKind::Denied] {
        fail(&mut p, kind);
        assert_eq!(look(&mut p), Ok(vec!["a".into()]), "{kind:?}");
    }

    p.transition(Event::Delete { id: "a".into() }).unwrap();
    let ends = epoch(&p, "a");
    p.transition(closed("a", ends)).unwrap();
    let deleted = Refused::Closed(ClosedWhy::Deleted);
    assert_eq!(look(&mut p), Err(deleted));
    // a question that waits for its answer opens it, as before
    assert_eq!(p.transition(asked("a")), Ok(vec!["a".into()]));
}

const IDS: [&str; 3] = ["a", "b", "c"];

fn holders(p: &OpenProjects, id: &str) -> BTreeSet<Holder> {
    p.get(id).map(|p| p.holders.clone()).unwrap_or_default()
}

fn random(rng: &mut Rng, p: &OpenProjects) -> Event {
    let id = IDS[rng.below(3) as usize].to_owned();
    // mostly the epoch that runs, sometimes one that is over or never was
    let epoch = (epoch(p, &id) + rng.below(8) / 7).saturating_sub(rng.below(8) / 7);
    let checkout = PathBuf::from(format!("/w/{id}-{}", rng.below(2)));
    let conn = rng.below(2);
    let holder = if rng.below(2) == 0 {
        Holder::Editor { conn, checkout }
    } else {
        Holder::Session {
            id: format!("s{conn}"),
            checkout,
        }
    };
    let again = [
        Again::DenyListMoved,
        Again::EngineInstalled,
        Again::BaseMoved,
        Again::SettingsMoved,
    ][rng.below(4) as usize];
    if rng.below(20) == 0 {
        return Event::IndexUp;
    }
    if rng.below(20) == 0 {
        return Event::SettingsMoved;
    }
    // nothing opens after a stop, or between a `Down` and the user's action, so both are rare
    if rng.below(100) == 0 {
        return if rng.below(2) == 0 {
            Event::IndexDown
        } else {
            Event::Stop
        };
    }
    match rng.below(51) {
        0..=4 => asked(&id),
        5 => asked_by(&id, Asker::Nobody),
        6 => asked_by(&id, Asker::User),
        7..=14 => sent(&id, epoch),
        15..=22 => opened(&id, epoch),
        23..=24 => Event::OpenFailed {
            id,
            epoch,
            kind: FailKind::Index,
        },
        25..=27 => reopen(&id, again),
        28 => Event::Delete { id },
        29..=34 => closed(&id, epoch),
        35..=39 => Event::Hold { id, holder },
        40..=41 => Event::Release { id, holder },
        42..=43 => Event::ConnGone { conn },
        44..=45 => Event::SessionGone {
            session: format!("s{conn}"),
        },
        46..=47 => unopened(&id, FailKind::Denied),
        _ => Event::IndexEnded,
    }
}

/// Random events, ends of the index process and stops included. After each: the answer names exactly the entries that
/// changed, and a refusal changes nothing; no epoch is used twice; the holders are those of a simple model, which only a
/// release or the end of the holder makes smaller, and an open project follows the checkout of each; a suspect is
/// opened alone; an end of the process leaves nothing open, sent or closing, and a second one changes nothing. At the
/// end, the reports that the list waits for bring each project to `Open` or `Closed`, and after a stop to `Closed`;
/// nothing opens after a stop.
#[test]
fn the_list_over_random_events() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut seen_open = 0;
    for _ in 0..400 {
        let mut p = OpenProjects::default();
        let mut model: BTreeMap<String, BTreeSet<Holder>> = BTreeMap::new();
        let mut epochs: BTreeSet<u64> = BTreeSet::new();
        let mut stopped = false;
        for _ in 0..120 {
            let ev = random(&mut rng, &p);
            let before: BTreeMap<String, Project> =
                p.iter().map(|(id, e)| (id.to_owned(), e.clone())).collect();
            let got = p.transition(ev.clone());
            let changed: Vec<String> = p
                .iter()
                .filter(|(id, e)| before.get(*id) != Some(e))
                .map(|(id, _)| id.to_owned())
                .collect();
            assert_eq!(got.clone().unwrap_or_default(), changed, "{ev:?}");
            assert!(
                before.keys().all(|id| p.get(id).is_some()),
                "an entry is gone"
            );
            // an epoch that an entry did not have before is one that no opening had
            for id in &changed {
                let now = epoch(&p, id);
                if now != 0 && before.get(id).map(|e| epoch_of(&e.state)) != Some(now) {
                    assert!(epochs.insert(now), "{ev:?}: the epoch {now} again");
                }
            }
            if let Event::Unopened { id, .. } = &ev {
                let now = p.get(id);
                assert!(now.is_some(), "{ev:?}: nobody can hold {id}");
                if before.contains_key(id) {
                    assert_eq!(now, before.get(id), "{ev:?}: a project of the list");
                }
            }
            // the model of the holders
            match (&ev, &got) {
                (Event::Hold { id, holder }, Ok(_)) => {
                    model.entry(id.clone()).or_default().insert(holder.clone());
                }
                (Event::Release { id, holder }, _) => {
                    model.entry(id.clone()).or_default().remove(holder);
                }
                (Event::ConnGone { conn }, _) => {
                    for set in model.values_mut() {
                        set.retain(|h| !matches!(h, Holder::Editor { conn: c, .. } if c == conn));
                    }
                }
                (Event::SessionGone { session }, _) => {
                    for set in model.values_mut() {
                        set.retain(|h| !matches!(h, Holder::Session { id, .. } if id == session));
                    }
                }
                (Event::Stop, _) => stopped = true,
                _ => {}
            }
            for (id, e) in p.iter() {
                let held = model.get(id).cloned().unwrap_or_default();
                assert_eq!(e.holders, held, "{ev:?}: the holders of {id}");
                if matches!(e.state, State::Open { .. }) {
                    seen_open += 1;
                    // a holder that lives is a holder again when the project opens, whatever came between
                    let mut want: BTreeSet<&Path> = held.iter().map(Holder::checkout).collect();
                    want.insert(&e.root);
                    assert_eq!(e.followed(), want, "{ev:?}: the checkouts of {id}");
                }
                if stopped {
                    assert!(
                        matches!(e.state, State::Closing { .. } | State::Closed { .. }),
                        "{ev:?}: {id} after a stop"
                    );
                }
            }
            let out: Vec<bool> = p
                .iter()
                .filter(|(_, e)| matches!(e.state, State::Opening { sent: true, .. }))
                .map(|(_, e)| e.suspect)
                .collect();
            assert!(
                out.len() <= 1 || !out.contains(&true),
                "{ev:?}: a suspect is opened beside another: {p:?}"
            );
            if ev == Event::IndexDown {
                assert!(
                    p.iter()
                        .all(|(_, e)| matches!(e.state, State::Closed { .. })),
                    "{p:?}"
                );
            }
            if ev == Event::SettingsMoved && !stopped && !p.down {
                let failed = ClosedWhy::OpenFailed(FailKind::Index);
                assert!(
                    p.iter()
                        .all(|(_, e)| e.state != State::Closed { why: failed }
                            || e.holders.is_empty()),
                    "a held project stays closed for a settings file: {p:?}"
                );
            }
            if ev == Event::IndexUp {
                let why = ClosedWhy::IndexDown;
                assert!(
                    stopped || p.iter().all(|(_, e)| e.state != State::Closed { why }),
                    "closed for a process that runs: {p:?}"
                );
            }
            if ev == Event::IndexEnded {
                assert!(
                    p.iter().all(|(_, e)| matches!(
                        e.state,
                        State::Opening { sent: false, .. } | State::Closed { .. }
                    )),
                    "{p:?}"
                );
                assert_eq!(p.transition(Event::IndexEnded), Ok(vec![]), "a second end");
            }
        }
        // each report that the list waits for comes
        let reports = |p: &mut OpenProjects| {
            for _ in 0..4 * IDS.len() {
                send(p);
                for id in IDS {
                    match state(p, id) {
                        Some(State::Closing { epoch, .. }) => {
                            p.transition(closed(id, epoch)).unwrap();
                        }
                        Some(State::Opening {
                            epoch, sent: true, ..
                        }) => {
                            p.transition(opened(id, epoch)).unwrap();
                        }
                        _ => {}
                    }
                }
            }
        };
        reports(&mut p);
        assert!(
            p.iter()
                .all(|(_, e)| matches!(e.state, State::Open { .. } | State::Closed { .. })),
            "{p:?}"
        );
        p.transition(Event::Stop).unwrap();
        assert_eq!(p.transition(asked("a")), Err(Refused::Stopping));
        reports(&mut p);
        assert!(
            p.iter()
                .all(|(_, e)| matches!(e.state, State::Closed { .. })),
            "{p:?}"
        );
    }
    assert!(seen_open > 1000, "the events reach the open state");
}
