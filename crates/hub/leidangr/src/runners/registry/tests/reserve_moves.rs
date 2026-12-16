//! The reserve an older hub kept in a runner's record moves into the machine's `jobs.sizing` key at the start
//! ([`Registry::move_reserves`]): copied when the setting has none, then taken out of the record; nothing is lost when
//! the write fails or the start stops half way. test-pattern: [D] the rig's registry, a writer that counts its calls.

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

/// A rig whose registry writes into TABLE, which its queue also reads as `jobs.sizing`; r1's record holds a legacy
/// reserve of 2048 MiB.
async fn legacy_rig(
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
    let mut rec = r.rec.clone();
    rec.reserve_mib = Some(2048);
    r.store.put(&rec).await.unwrap();
    (r, rec)
}

// [D] a reserve moves into the machine's key and out of the record
#[test]
fn a_legacy_reserve_moves_into_the_setting_and_out_of_the_record() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({})));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, rec) = legacy_rig(b, &table, &calls, false).await;
            let out = r.reg.move_reserves(vec![rec]).await;
            assert_eq!(out[0].reserve_mib, None);
            assert_eq!(stored(&r).await.reserve_mib, None);
            assert_eq!(saman::lock(&table)["machine"]["r1"]["reserve-mib"], 2048);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        })
    })
    .unwrap();
}

// [D] a write that fails loses nothing: the record keeps the value for the next start, and the setting is as it was
#[test]
fn a_reserve_that_cannot_be_written_stays_in_its_record() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({"stall-max": 1})));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, rec) = legacy_rig(b, &table, &calls, true).await;
            let out = r.reg.move_reserves(vec![rec]).await;
            assert_eq!(out[0].reserve_mib, Some(2048), "kept in the list");
            assert_eq!(
                stored(&r).await.reserve_mib,
                Some(2048),
                "kept in the store"
            );
            assert_eq!(*saman::lock(&table), json!({"stall-max": 1}), "untouched");
            assert_eq!(calls.load(Ordering::SeqCst), 1, "it was tried");
        })
    })
    .unwrap();
}

// [D] a setting that the user already made wins: it is never written over, and the record's old value is dropped
#[test]
fn a_reserve_the_setting_already_has_wins_over_the_record() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let set = json!({"machine": {"r1": {"reserve-mib": 4096}}});
            let table = Arc::new(Mutex::new(set.clone()));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, rec) = legacy_rig(b, &table, &calls, false).await;
            let out = r.reg.move_reserves(vec![rec]).await;
            assert_eq!(out[0].reserve_mib, None);
            assert_eq!(stored(&r).await.reserve_mib, None);
            assert_eq!(*saman::lock(&table), set, "the user's value stays");
            assert_eq!(calls.load(Ordering::SeqCst), 0, "nothing was written");
        })
    })
    .unwrap();
}

// [D] a stop between the write and the clearing of the record: the next start finds the setting made and only clears
// the record; it never writes a second time
#[test]
fn a_start_that_stopped_after_the_write_finishes_at_the_next_start() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({})));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, rec) = legacy_rig(b, &table, &calls, false).await;
            r.reg.move_reserves(vec![rec.clone()]).await;
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            // the stop: the setting was written, the record's clearing is lost
            r.store.put(&rec).await.unwrap();
            assert_eq!(stored(&r).await.reserve_mib, Some(2048));
            let out = r.reg.move_reserves(vec![rec]).await;
            assert_eq!(out[0].reserve_mib, None);
            assert_eq!(stored(&r).await.reserve_mib, None);
            assert_eq!(calls.load(Ordering::SeqCst), 1, "no second write");
            assert_eq!(saman::lock(&table)["machine"]["r1"]["reserve-mib"], 2048);
        })
    })
    .unwrap();
}

/// A writer into TABLE that notes, at each call, whether r1's stored record has the workstation profile already.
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
            saman::lock(&seen).push(rec.profile == Profile::Workstation);
            apply_reserve(&mut saman::lock(&table), &name, edit)
        })
    })
}

fn set_to_workstation() -> wire::SetParams {
    serde_json::from_value(json!({"name": "r1", "profile": "workstation", "reserve_mib": 2048}))
        .unwrap()
}

// [D] `runner profile` writes the setting once the record is kept: the writer finds the new profile stored already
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
            let after = r.reg.set(set_to_workstation()).await;
            assert!(after.is_ok(), "{after:?}");
            assert_eq!(*saman::lock(&seen), vec![true], "stored before written");
            assert_eq!(saman::lock(&table)["machine"]["r1"]["reserve-mib"], 2048);
        })
    })
    .unwrap();
}

// [D] a setting that cannot be written leaves the old record: no half change of a profile
#[test]
fn a_set_whose_setting_cannot_be_written_keeps_the_old_record() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let table = Arc::new(Mutex::new(json!({})));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, _) = legacy_rig(b, &table, &calls, true).await;
            let after = r.reg.set(set_to_workstation()).await;
            assert!(after.is_err(), "{after:?}");
            assert_eq!(stored(&r).await.profile, Profile::Dedicated);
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
                "reserve-mib": 2048, "reserve-threads": 2, "bundle-tries": 5}}})));
            let calls = Arc::new(AtomicU32::new(0));
            let (r, _) = legacy_rig(b, &table, &calls, false).await;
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
