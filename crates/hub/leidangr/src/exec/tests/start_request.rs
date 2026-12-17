//! The start request of a queued job (`Pending`). test-pattern: [D] pure, a spec by hand.

use super::*;

/// [D] pure (audit finding 7, the job's lists held a second time): a job's start request holds no placement, which the job
/// keeps in the store once (`Job.place`): the request's JSON has no `place`, and the spec made of it takes the placement it
/// is given.
#[test]
fn a_start_request_holds_no_placement_and_takes_the_jobs_own() {
    let d = tempfile::tempdir().unwrap();
    let s = spec(Starter::User, d.path(), "true", Duration::from_secs(30));
    let json = serde_json::to_value(Pending::of(&s)).unwrap();
    assert!(json.get("place").is_none(), "{json}");
    let mut own = s.place.clone();
    own.heavy = true;
    let back: Pending = serde_json::from_value(json).unwrap();
    assert!(back.into_spec(own).place.heavy);
}
