//! A networked job whose entry runs a script that the user has not let run waits for him, with the script's name; the
//! permission is for the content, whoever asks.
//! test-pattern: [D] pure, the queue fed by hand.

use super::pure::networked;
use super::*;
use runstav::methods::runners::NeedsUser;

const HOST: &str = "crates.io:443";

/// The identity of one entry that runs `tools/get.sh` with the content BLOB, and `tools/pin.sh`, always the same.
fn runs(blob: &str) -> String {
    format!("{}+tools/get.sh={blob}+tools/pin.sh=p1", "a".repeat(64))
}

/// A job ID of that entry with the content BLOB, whose base has the content BASE.
fn job_of(id: &str, blob: &str, base: &str) -> Submit {
    let mut s = networked(&[HOST], 'a', None);
    s.id = id.into();
    s.spec.derived.net_hash = runs(blob);
    s.spec.derived.net_base = Some(runs(base));
    s
}

fn project() -> ProjectId {
    ProjectId::from("drgnx")
}

/// A queue with one runner, whose project may reach [`HOST`].
fn open(
    b: &saman::Blocking,
    dir: &std::path::Path,
) -> (TestQueue, mpsc::UnboundedReceiver<LinkEvent>) {
    let (q, rx) = test_queue(b, dir, None, true);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    q.set_allow_on_owner(&project(), "net", HOST, true).unwrap();
    (q, rx)
}

fn waiting(q: &Queue, id: &str) -> String {
    q.row_on_owner(id).unwrap().waiting.unwrap_or_default()
}

/// The value that the user must allow for job ID, from the typed need that `jobs` shows.
fn value_asked(q: &Arc<Queue>, id: &str) -> String {
    let (q2, id2) = (q.clone(), id.to_string());
    let needs = q.core(move |st| q2.needs_user_in(st, &id2));
    let [NeedsUser::Allow { entry, .. }] = &needs[..] else {
        panic!("{id} needs one permission: {needs:?}");
    };
    entry.strip_prefix("net ").unwrap_or(entry).to_string()
}

// [D] pure: a changed script asks, names itself and not the unchanged one, and says the hosts; a permission for the content
// lets the job run, and the next content asks again, against that permission
#[test]
fn a_changed_script_asks_again_and_is_named() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = open(b, dir.path());
            q.submit_on_owner(job_of("x1", "b2", "b1"), 100);
            assert_eq!(placed(&q, 100), None);
            let why = waiting(&q, "x1");
            for has in ["`lint`", "`tools/get.sh`", "changed from the base's", HOST] {
                assert!(why.contains(has), "{has}: {why}");
            }
            assert!(!why.contains("tools/pin.sh"), "it did not change: {why}");
            let first = value_asked(&q, "x1");
            q.set_allow_on_owner(&project(), "net", &first, true)
                .unwrap();
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
            q.submit_on_owner(job_of("x2", "b3", "b1"), 102);
            q.tick(102);
            let why = waiting(&q, "x2");
            for has in ["`tools/get.sh`", "what you allowed last"] {
                assert!(why.contains(has), "{has}: {why}");
            }
            assert_ne!(value_asked(&q, "x2"), first);
        })
    })
    .unwrap();
}

// [D] pure: the answer to a question is for the content of the job that asked: a job of the same entry with another content,
// submitted while the question was open, does not run under it
#[test]
fn an_answer_does_not_cover_a_script_that_changed_since_the_question() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = open(b, dir.path());
            q.submit_on_owner(job_of("x1", "b2", "b1"), 100);
            assert_eq!(placed(&q, 100), None);
            let asked = value_asked(&q, "x1");
            q.submit_on_owner(job_of("x2", "b3", "b1"), 101);
            q.stop_on_owner("x1", "the user", 101).unwrap();
            q.set_allow_on_owner(&project(), "net", &asked, true)
                .unwrap();
            q.tick(102);
            assert!(waiting(&q, "x2").contains("`tools/get.sh`"));
        })
    })
    .unwrap();
}

// [D] pure: a gate of a branch with a changed script asks too, where the user looks (the job's row and its typed need), and
// the permission that he gave for the author's run of the same content answers it
#[test]
fn a_gate_with_a_changed_script_asks_and_the_authors_permission_answers_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = open(b, dir.path());
            let mut gate = job_of("x1", "b2", "b1");
            gate.spec.role = forseti::Role::Gate;
            q.submit_on_owner(gate, 100);
            assert_eq!(placed(&q, 100), None);
            let author = super::super::allowed::net_value(&job_of("x9", "b2", "b1").spec);
            let why = waiting(&q, "x1");
            assert!(
                why.contains(&format!("ratatoskr jobs allow drgnx net {author}")),
                "{why}"
            );
            assert_eq!(value_asked(&q, "x1"), author);
            q.set_allow_on_owner(&project(), "net", &author, true)
                .unwrap();
            assert_eq!(placed(&q, 101).as_deref(), Some("r1"));
        })
    })
    .unwrap();
}
