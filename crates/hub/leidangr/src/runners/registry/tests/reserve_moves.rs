//! The reserve keys of a machine's `jobs.sizing` as the registry writes them (`runner add`, `runner profile`): written
//! once the record is kept, taken back with the record, and gone with a removed runner. test-pattern: [D] the rig's
//! registry, a writer that counts its calls.

use super::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU32, Ordering};

/// A writer into TABLE (the user's `jobs.sizing`) that counts its calls in CALLS, and fails when FAIL holds.
fn writer(table: &Arc<Mutex<Value>>, calls: &Arc<AtomicU32>, fail: bool) -> ReserveWriter {
    let (table, calls) = (table.clone(), calls.clone());
    Arc::new(move |name, edit| {
        calls.fetch_add(1, Ordering::SeqCst);
        let table = table.clone();
        Box::pin(async move {
            if fail {
                return Err(villa::Error::io("the settings are read-only"));
            }
            apply_reserve(&mut saman::lock(&table), &name, edit)
        })
    })
}

/// A rig whose registry writes into TABLE, which its queue also reads as `jobs.sizing`.
async fn rig_over(
    b: &saman::Blocking,
    table: &Arc<Mutex<Value>>,
    calls: &Arc<AtomicU32>,
    fail: bool,
) -> (Rig, Record) {
    let r = rig_gated(b, None, None, None, Some(writer(table, calls, fail))).await;
    let read = table.clone();
    r.reg
        .cfg
        .queue
        .read_sizing(Arc::new(move || saman::lock(&read).clone()));
    let rec = r.rec.clone();
    (r, rec)
}

/// A writer into TABLE that notes, at each call, whether r1's stored record has the shared role already.
fn spying(
    table: &Arc<Mutex<Value>>,
    store: &Arc<Mutex<Option<Arc<MemStore>>>>,
    seen: &Arc<Mutex<Vec<bool>>>,
) -> ReserveWriter {
    let (table, store, seen) = (table.clone(), store.clone(), seen.clone());
    Arc::new(move |name, edit| {
        let (table, store, seen) = (table.clone(), store.clone(), seen.clone());
        Box::pin(async move {
            let kept = saman::lock(&store).clone().expect("the rig's store");
            let rec = kept.list().await.map_err(villa::Error::internal)?.remove(0);
            saman::lock(&seen).push(rec.role == Role::Shared);
            apply_reserve(&mut saman::lock(&table), &name, edit)
        })
    })
}

fn set_to_shared() -> wire::SetParams {
    serde_json::from_value(json!({"name": "r1", "role": "shared", "reserve_mib": 2048})).unwrap()
}

// [D] `runner profile` writes the setting once the record is kept: the writer finds the new role stored already
#[test]
fn the_setting_is_written_after_the_record_is_stored() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({})));
            let (slot, seen) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(vec![])));
            let r = rig_gated(b, None, None, None, Some(spying(&table, &slot, &seen))).await;
            *saman::lock(&slot) = Some(r.store.clone());
            r.reg.connect(&r.rec).await.unwrap();
            until_ready(&r.q).await;
            let after = r.reg.set(set_to_shared()).await;
            assert!(after.is_ok(), "{after:?}");
            assert_eq!(*saman::lock(&seen), vec![true], "stored before written");
            assert_eq!(saman::lock(&table)["machine"]["r1"]["reserve-mib"], 2048);
        })
    })
    .unwrap();
}

// [D] a setting that cannot be written leaves the old record: no half change of a role
#[test]
fn a_set_whose_setting_cannot_be_written_keeps_the_old_record() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({})));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, _) = rig_over(b, &table, &calls, true).await;
            let after = r.reg.set(set_to_shared()).await;
            assert!(after.is_err(), "{after:?}");
            assert_eq!(stored(&r).await.role, Role::Dedicated);
            assert_eq!(*saman::lock(&table), json!({}));
        })
    })
    .unwrap();
}

// [D] a removed runner takes its reserve keys with it, and only those: the machine's other keys stay
#[test]
fn a_removed_runner_leaves_no_reserve_keys() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({"stall-max": 1, "machine": {"r1": {
                "reserve-mib": 2048, "reserve-threads": 2, "away-reserve-mib": 8192,
                "dedicated-reserve-mib": 2048, "dedicated-reserve-threads": 2, "bundle-tries": 5}}})));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, _) = rig_over(b, &table, &calls, false).await;
            r.reg.remove("r1").await.unwrap();
            assert_eq!(
                *saman::lock(&table),
                json!({"stall-max": 1, "machine": {"r1": {"bundle-tries": 5}}})
            );
            assert!(r.store.list().await.unwrap().is_empty());
        })
    })
    .unwrap();
}
