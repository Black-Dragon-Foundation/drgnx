//! A machine's role (allocator design: "the role replaces the profile"): the default each kind of machine gets, a change
//! of role that needs no restart, and the reserves of both roles. test-pattern: [D] the rig's registry, a writer that
//! keeps the table.

use super::*;
use serde_json::{Value, json};

/// How many `serve` commands the rig's transport has opened.
fn serves(r: &Rig) -> usize {
    saman::lock(&r.opened)
        .iter()
        .filter(|c| c.get(1).is_some_and(|w| w == "serve"))
        .count()
}

/// A writer into TABLE, the user's `jobs.sizing`.
fn into(table: &Arc<Mutex<Value>>) -> ReserveWriter {
    let table = table.clone();
    Arc::new(move |name, edit| {
        let table = table.clone();
        Box::pin(async move { apply_reserve(&mut saman::lock(&table), &name, edit) })
    })
}

fn set(v: Value) -> wire::SetParams {
    serde_json::from_value(v).unwrap()
}

// [D] pure: a machine added with no role is shared when it is the user's ssh machine or another person's, and
// dedicated when drgnx started it in the user's cloud
#[test]
fn a_new_ssh_runner_is_shared_and_a_cloud_runner_is_dedicated() {
    assert_eq!(default_role(Trust::Mine), Role::Shared);
    assert_eq!(default_role(Trust::Shared), Role::Shared);
    assert_eq!(default_role(Trust::MyCloud), Role::Dedicated);
}

// [D] `runner profile NAME --role shared` changes the record at once and starts no `serve` again: the role goes to the
// linked runner in a `machine` frame on the same session
#[test]
fn a_role_change_is_at_once_and_starts_no_new_serve() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({})));
            let r = rig_gated(b, None, None, None, Some(into(&table))).await;
            r.reg.connect(&r.rec).await.unwrap();
            until_ready(&r.q).await;
            let before = serves(&r);
            let after = r
                .reg
                .set(set(json!({"name": "r1", "role": "shared"})))
                .await;
            assert!(after.is_ok(), "{after:?}");
            assert_eq!(after.unwrap().role, Role::Shared);
            assert_eq!(stored(&r).await.role, Role::Shared);
            assert_eq!(serves(&r), before, "no restart");
        })
    })
    .unwrap();
}

// [D] the user sets a reserve on both kinds of machine: the dedicated keys on a dedicated machine, and the shared keys
// stay as they were
#[test]
fn a_reserve_can_be_set_on_both_roles() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({})));
            let r = rig_gated(b, None, None, None, Some(into(&table))).await;
            // the registry's rows read the keys back from the queue's `jobs.sizing`
            let read = table.clone();
            r.reg
                .cfg
                .queue
                .read_sizing(Arc::new(move || saman::lock(&read).clone()));
            let row = r
                .reg
                .set(set(
                    json!({"name": "r1", "dedicated_reserve_mib": 2048, "dedicated_reserve_threads": 2}),
                ))
                .await
                .unwrap();
            assert_eq!(row.role, Role::Dedicated);
            assert_eq!(row.dedicated_reserve_mib, Some(2048));
            assert_eq!(row.dedicated_reserve_threads, Some(2));
            let row = r
                .reg
                .set(set(json!({"name": "r1", "role": "shared", "reserve_mib": 4096})))
                .await
                .unwrap();
            assert_eq!(row.role, Role::Shared);
            assert_eq!(row.reserve_mib, Some(4096));
            assert_eq!(row.dedicated_reserve_mib, Some(2048), "the other role's key stays");
            let t = saman::lock(&table).clone();
            assert_eq!(t["machine"]["r1"]["dedicated-reserve-mib"], 2048);
            assert_eq!(t["machine"]["r1"]["reserve-mib"], 4096);
        })
    })
    .unwrap();
}
