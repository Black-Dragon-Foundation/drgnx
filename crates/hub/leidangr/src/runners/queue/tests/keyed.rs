//! The queue of the jobs service, whose keys are leased from the hub: what it asks for and when, and that no job waits
//! for ever for a key that it does not get. test-pattern: [D] pure, the queue and the hub's answers fed by hand.

use super::late_cancel::{Heard, ended_on_r2, rows_job, runs_on, told, trusted, up_heard};
use super::*;
use crate::port::{KeyNames, SecretLease};
use crate::runners::keys::Look;
use runstav::methods::runners::KeyPurpose;
use secrecy::SecretString;

const VALUE: &str = "a-long-value-0123456789";
const GONE: &str = "it is not on the list";

/// A restored queue with leased keys, and what its hub is asked and its user is told.
struct Leasing {
    q: TestQueue,
    _rx: mpsc::UnboundedReceiver<LinkEvent>,
    asked: Arc<std::sync::Mutex<Vec<SecretLease>>>,
    told: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
}

impl Leasing {
    /// The hub's names of generation 1: it holds HELD, and `TOKEN` is on the list.
    fn new(b: &saman::Blocking, dir: &std::path::Path, held: &[&str]) -> Leasing {
        let keys = Arc::new(Keys::leased());
        let (asked, told): (Arc<std::sync::Mutex<Vec<_>>>, Arc<std::sync::Mutex<Vec<_>>>) =
            Default::default();
        let (a, t) = (asked.clone(), told.clone());
        keys.set_lease(move |want| saman::lock(&a).push(want));
        keys.set_tell(move |event, data| saman::lock(&t).push((event.to_string(), data)));
        let (q, _rx) = Queue::for_test_keyed(
            b,
            QueueCfg {
                hub_id: "h".into(),
                exec_root: dir.to_path_buf(),
                local: one_slot_runner(b, dir),
                store: dir.join("jobs.db"),
                store_must_exist: false,
                disks: urdr::disk::Disks::default(),
            },
            keys,
        );
        let restored = crate::runners::queue::hand::block(q.restore_owned(
            Kept::default(),
            std::iter::once("xbusy".to_string()).collect(),
        ));
        assert!(restored.is_ok(), "the test queue's restore: {restored:?}");
        q.adopt_on_owner("xbusy", Priority::P1, 100);
        let new = Leasing {
            q,
            _rx,
            asked,
            told,
        };
        new.names(1, held);
        new
    }

    fn names(&self, generation: u64, held: &[&str]) {
        self.q.keys.leases(|l| {
            l.told(KeyNames {
                generation,
                held: held.iter().map(|n| n.to_string()).collect(),
                listed: std::iter::once("TOKEN".to_string()).collect(),
            });
        });
    }

    /// What the hub was asked since the last look.
    fn asked(&self) -> Vec<SecretLease> {
        std::mem::take(&mut *saman::lock(&self.asked))
    }

    /// The hub's ANSWER to WANT, at the names of GENERATION, and the queue's look at it at NOW.
    async fn answer(
        &self,
        want: &SecretLease,
        generation: u64,
        answer: Result<&str, &str>,
        now: u64,
    ) {
        let answer = answer
            .map(|v| SecretString::from(v.to_string()))
            .map_err(String::from);
        assert!(
            self.q.keys.leases(|l| l.settle(want, generation, answer)),
            "nobody waits for {want:?}"
        );
        self.q.keys_came(now).await.expect("the queue looks");
    }

    /// The first line about a notice that was told, if any.
    fn notice(&self) -> Option<String> {
        saman::lock(&self.told)
            .iter()
            .find(|(event, _)| event == "notice")
            .and_then(|(_, data)| data["text"].as_str().map(String::from))
    }

    /// Whether x1 has ended, with the class of its infra end.
    fn ended(&self) -> Option<Value> {
        self.q
            .core(|st| st.store.get("x1"))
            .and_then(|j| j.phase.ended().map(|e| json!(e)))
    }
}

fn token() -> SecretLease {
    SecretLease {
        job: "x1".into(),
        name: "TOKEN".into(),
        purpose: KeyPurpose::Job,
    }
}

fn deploy() -> SecretLease {
    SecretLease {
        name: "DEPLOY".into(),
        purpose: KeyPurpose::Origin,
        ..token()
    }
}

fn with_token(mut s: Submit) -> Submit {
    s.spec.keys = vec!["TOKEN".into()];
    s.spec.trust = JobTrust::PrivateKeys;
    s.place.keys = vec!["TOKEN".into()];
    s
}

/// Job x1, with the key `TOKEN`, started on r1 at 100; what r1 is sent.
fn started_with_token(l: &Leasing) -> (JobRef, Heard, tokio::io::DuplexStream) {
    let (heard, answer) = up_heard(&l.q, "r1", &[], 100);
    l.q.submit_on_owner(with_token(rows_job()), 100);
    let r = runs_on(&l.q, "r1", 100);
    (r, heard, answer)
}

fn log_of(b: &saman::Blocking, dir: &std::path::Path) -> String {
    eitri::fs::read_to_string(b, dir.join("x1/log")).unwrap_or_default()
}

// two keys are held and the job names one: that one alone is leased. When it comes it is sent once, its log is masked, and
// the end of the attempt drops it
#[test]
fn the_jobs_own_key_is_leased_sent_masked_and_dropped_at_its_end() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["TOKEN", "OTHER"]);
            let (r, mut heard, _answer) = started_with_token(&l);
            assert_eq!(l.asked(), [token()]);
            let before = told(b, &l.q, "r1", &mut heard, 1).await;
            assert!(!before.contains(&"key".to_string()), "{before:?}");
            l.answer(&token(), 1, Ok(VALUE), 110).await;
            l.q.keys_came(111).await.unwrap();
            assert_eq!(told(b, &l.q, "r1", &mut heard, 2).await, ["key"]);
            let shown = {
                let mut masks = l.q.redactors();
                let mask = &mut masks
                    .get_mut(&("x1".to_string(), r.attempt))
                    .expect("its mask")
                    .r;
                let mut shown = mask.redact(format!("say {VALUE}\n").as_bytes());
                shown.extend(mask.finish());
                String::from_utf8(shown).unwrap()
            };
            assert!(
                shown.starts_with("say ") && !shown.contains(VALUE),
                "{shown}"
            );
            let result = json!({ "verdict": "Pass" });
            frame(&l.q, "r1", Frame::Finished { r, result }, 120);
            assert!(l.ended().is_some(), "x1 has not ended");
            assert!(
                matches!(l.q.keys.look("x1", "TOKEN", KeyPurpose::Job), Look::Missing),
                "the value outlives the attempt"
            );
        })
    })
    .unwrap();
}

// the hub refuses the key (its name left the list): the job ends with the reason, its attempt is stopped, and its runner
// gets no strike
#[test]
fn a_job_whose_key_is_refused_ends_with_the_reason() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["TOKEN"]);
            let (_r, mut heard, _answer) = started_with_token(&l);
            told(b, &l.q, "r1", &mut heard, 1).await;
            l.answer(&token(), 1, Err(GONE), 110).await;
            let end = l.ended().expect("the job waits for ever").to_string();
            assert!(end.contains(GONE), "{end}");
            assert_eq!(told(b, &l.q, "r1", &mut heard, 2).await, ["cancel"]);
            assert_eq!(l.q.core(|st| st.store.fitness("r1").count()), 0, "a strike");
            l.q.settle(b);
            let log = log_of(b, dir.path());
            assert!(log.contains(GONE), "the log does not say why: {log:?}");
            // no result comes for it, and its row in the disk's recording ends all the same
            // (a row that was still open is marked, as the report gives an end to such a row too)
            let mark = "update rq_disk set by_hand = 1 where ended is null";
            super::disk_runs::change(&l.q, mark).await;
            let runs = l.q.disk_runs(0).await.unwrap().of;
            let run = &runs["r1"][0];
            assert_eq!((run.ended, run.by_hand), (Some(110), false));
        })
    })
    .unwrap();
}

/// x1 runs on r1 and its log has no mask, as after a restart; r1 is linked again. What r1 is sent.
fn linked_again(l: &Leasing) -> (Heard, tokio::io::DuplexStream) {
    let (r, _heard, _answer) = started_with_token(l);
    lost(&l.q, "r1", 105);
    l.q.redactors().clear();
    up_heard(&l.q, "r1", &[&r], 106)
}

// after a restart the log of a running attempt is taken in only once its key is here again
#[test]
fn a_log_with_no_mask_waits_for_the_lease() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["TOKEN"]);
            let (mut heard, _answer) = linked_again(&l);
            let before = told(b, &l.q, "r1", &mut heard, 1).await;
            assert!(!before.contains(&"attach".to_string()), "{before:?}");
            l.answer(&token(), 1, Ok(VALUE), 110).await;
            let after = told(b, &l.q, "r1", &mut heard, 2).await;
            assert!(after.contains(&"attach".to_string()), "{after:?}");
            assert!(l.ended().is_none());
        })
    })
    .unwrap();
}

#[test]
fn a_job_whose_log_can_never_be_masked_ends_with_the_reason() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["TOKEN"]);
            let (mut heard, _answer) = linked_again(&l);
            told(b, &l.q, "r1", &mut heard, 1).await;
            l.answer(&token(), 1, Err(GONE), 110).await;
            let end = l.ended().expect("the job waits for ever").to_string();
            assert!(end.contains(GONE), "{end}");
            assert_eq!(told(b, &l.q, "r1", &mut heard, 2).await, ["cancel"]);
        })
    })
    .unwrap();
}

// new names drop the lease that a waiting log asked for: it is asked for again, and the old answer counts no more
#[test]
fn new_names_lead_to_a_new_lease_for_what_still_waits() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["TOKEN"]);
            let (_heard, _answer) = linked_again(&l);
            l.asked();
            l.names(2, &["TOKEN"]);
            l.q.keys_came(110).await.unwrap();
            assert_eq!(l.asked(), [token()]);
            let old = Ok(SecretString::from("old-value".to_string()));
            assert!(!l.q.keys.leases(|x| x.settle(&token(), 1, old)));
        })
    })
    .unwrap();
}

// nothing is leased for a job that has ended: the log of its late attempt can never be masked, so it is let go
#[test]
fn no_lease_is_asked_after_the_end_of_the_job() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["TOKEN"]);
            let r = ended_on_r2(b, &l.q, with_token(rows_job())).await;
            l.asked();
            let (mut heard, _answer) = up_heard(&l.q, "r1", &[&r], 720);
            assert_eq!(told(b, &l.q, "r1", &mut heard, 1).await, ["cancel"]);
            assert_eq!(l.asked(), []);
            assert!(l.q.routes.find("r1", &r).is_none(), "its route stays");
        })
    })
    .unwrap();
}

/// Job x1 of a commit on a private origin, whose deploy key is `DEPLOY`.
fn with_origin() -> Submit {
    let mut s = rows_job();
    s.place.origin_key = Some("DEPLOY".into());
    let mut inputs = frozen("K", 0);
    inputs.manifest.clear();
    inputs.origin_url = Some("https://example.invalid/p.git".into());
    s.inputs = Some(inputs);
    s
}

fn lacks_the_commit(l: &Leasing, now: u64) {
    let f = Frame::SyncNeed {
        r: current(&l.q, "x1"),
        blobs: vec![],
        commit: true,
        refs: vec![],
    };
    frame(&l.q, "r1", f, now);
}

// the deploy key is leased as an origin key when its job is offered, before the runner asks for the commit
#[test]
fn the_deploy_key_is_asked_for_with_the_offer() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["DEPLOY"]);
            let (_heard, _answer) = up_heard(&l.q, "r1", &[], 100);
            l.q.submit_on_owner(with_origin(), 100);
            assert_eq!(placed(&l.q, 100).as_deref(), Some("r1"));
            assert_eq!(l.asked(), [deploy()]);
        })
    })
    .unwrap();
}

/// Job x1 of a public commit, with the deploy key `DEPLOY`, is offered to r1, which is `shared`.
fn offered_to_shared(l: &Leasing) -> (Heard, tokio::io::DuplexStream) {
    let link = up_heard(&l.q, "r1", &[], 100);
    trusted(&l.q, "r1", Some(RunnerTrust::Shared));
    let mut s = with_origin();
    if let Some(inputs) = &mut s.inputs {
        inputs.visibility = sync::Visibility::Public;
    }
    l.q.submit_on_owner(s, 100);
    assert_eq!(placed(&l.q, 100).as_deref(), Some("r1"));
    link
}

// a runner that is `shared` gets no key, so none is asked for it, of the hub or of the user
#[test]
fn no_deploy_key_is_asked_for_with_the_offer_to_a_shared_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["DEPLOY"]);
            let _link = offered_to_shared(&l);
            assert_eq!(l.asked(), []);
            assert!(saman::lock(&l.told).is_empty(), "the user is asked");
        })
    })
    .unwrap();
}

#[test]
fn no_deploy_key_is_asked_for_the_commit_of_a_shared_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["DEPLOY"]);
            let _link = offered_to_shared(&l);
            l.asked();
            // new names: what the offer asked for, if anything, hides no second one
            l.names(2, &["DEPLOY"]);
            lacks_the_commit(&l, 101);
            assert_eq!(l.asked(), []);
            assert!(saman::lock(&l.told).is_empty(), "the user is asked");
        })
    })
    .unwrap();
}

/// The hub refuses the deploy key of x1, which is offered to r1.
async fn refused_deploy(l: &Leasing) -> (Heard, tokio::io::DuplexStream) {
    let link = up_heard(&l.q, "r1", &[], 100);
    l.q.submit_on_owner(with_origin(), 100);
    assert_eq!(placed(&l.q, 100).as_deref(), Some("r1"));
    l.answer(&deploy(), 1, Err(GONE), 101).await;
    assert!(l.ended().is_none(), "the job runs without it");
    link
}

// a deploy key that the hub refuses stops no job, and it is not silent: a notice when the commit goes another way
#[test]
fn a_refused_deploy_key_is_told_in_a_notice() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["DEPLOY"]);
            let _link = refused_deploy(&l).await;
            assert_eq!(l.notice(), None);
            lacks_the_commit(&l, 102);
            let notice = l.notice().expect("a notice");
            assert!(
                notice.contains("DEPLOY") && notice.contains(GONE),
                "{notice}"
            );
        })
    })
    .unwrap();
}

// and the log of the job says it at its end
#[test]
fn a_refused_deploy_key_is_told_in_the_log() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let l = Leasing::new(b, dir.path(), &["DEPLOY"]);
            let _link = refused_deploy(&l).await;
            let r = current(&l.q, "x1");
            admitted(&l.q, "r1", &r, 64, 103);
            started(&l.q, "r1", &r, 103);
            let result = json!({ "verdict": "Pass" });
            frame(&l.q, "r1", Frame::Finished { r, result }, 104);
            l.q.settle(b);
            let log = log_of(b, dir.path());
            assert!(
                log.contains("DEPLOY") && log.contains(GONE),
                "the log does not say it: {log:?}"
            );
        })
    })
    .unwrap();
}
