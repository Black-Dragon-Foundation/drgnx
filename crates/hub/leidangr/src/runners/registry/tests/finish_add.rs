//! The order of `Registry::finish_add` (the end of `runners/add`): what happens before what, and that a failure in the
//! middle leaves no half-added runner. test-pattern: [D] the rig's registry over its fake transport; the reserve writer is
//! the probe, for it is called between the steps and sees the state each one left.
//!
//! The order is: the refusals first (the hub's own machine, the contract's missing items), which touch nothing; then the
//! record is kept (`store.put`); then the machine's reserve is written, once the record is kept and before the first start
//! reads it; then the runner is marked unproven (no job goes there before its canary); last the link (`connect`). A reserve
//! that cannot be written, or a link that cannot be made, takes the record back, and the reserve with it.

use super::*;
use crate::runners::registry::reserve::{Edit, ReserveEdit};
use std::sync::atomic::{AtomicU32, Ordering};

/// What a probe of a host that meets the contract says.
fn probe_ok() -> Probe {
    Probe {
        boot_id: "other-boot".into(),
        linger: true,
        facts: Some(sleipnir::proto::Facts::default()),
        missing: vec![],
        limits: None,
        features: vec![],
    }
}

fn add_params() -> AddParams {
    serde_json::from_value(serde_json::json!({
        "host": "h2", "name": "r2", "trust": "mine", "reserve_mib": 4096
    }))
    .unwrap()
}

/// What the writer saw each time it was called: the edit, whether the record was in the store, and how many `serve`s
/// had been opened.
type Seen = Arc<Mutex<Vec<(ReserveEdit, bool, usize)>>>;

/// The probe cell: filled with the rig's store and opened list once the rig is built (the writer is made before it).
type Cell = Arc<Mutex<Option<(Arc<MemStore>, Arc<Mutex<Vec<Vec<String>>>>)>>>;

/// A writer that records what it sees. It fails for a SET edit when FAIL holds (an undo always works, as it must).
fn spy(seen: &Seen, cell: &Cell, calls: &Arc<AtomicU32>, fail: bool) -> ReserveWriter {
    let (seen, cell, calls) = (seen.clone(), cell.clone(), calls.clone());
    Arc::new(move |name, edit| {
        calls.fetch_add(1, Ordering::SeqCst);
        let (seen, cell) = (seen.clone(), cell.clone());
        Box::pin(async move {
            let (store, opened) = saman::lock(&cell).clone().expect("the rig is built");
            let kept = store.list().await.unwrap().iter().any(|r| r.name == name);
            let serves = saman::lock(&opened)
                .iter()
                .filter(|c| c.get(1).is_some_and(|w| w == "serve"))
                .count();
            saman::lock(&seen).push((edit, kept, serves));
            if fail && matches!(edit.mib, Edit::Set(_)) {
                return Err(villa::Error::io("the settings are read-only"));
            }
            Ok(())
        })
    })
}

async fn rig_spying(b: &saman::Blocking, fail: bool) -> (Rig, Seen, Arc<AtomicU32>) {
    let seen: Seen = Arc::default();
    let cell: Cell = Arc::default();
    let calls = Arc::new(AtomicU32::new(0));
    let r = rig_gated(b, None, None, None, Some(spy(&seen, &cell, &calls, fail))).await;
    *saman::lock(&cell) = Some((r.store.clone(), r.opened.clone()));
    (r, seen, calls)
}

/// r2: the record `stage` would have made, a copy of r1's.
fn staged(r: &Rig) -> Record {
    let mut rec = r.rec.clone();
    rec.name = "r2".into();
    rec.host = "h2".into();
    rec
}

async fn names(r: &Rig) -> Vec<String> {
    r.store
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.name)
        .collect()
}

// [D] the order: the record is kept before the reserve is written, and the reserve is written before the first start
// (`serve` is not yet opened when the writer is called); the link is made last
#[test]
fn the_record_is_kept_then_the_reserve_written_then_the_runner_linked() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (r, seen, _) = rig_spying(b, false).await;
            let mut rec = staged(&r);
            r.reg
                .finish_add(&mut rec, &probe_ok(), &add_params())
                .await
                .unwrap();
            let seen = saman::lock(&seen).clone();
            assert_eq!(seen.len(), 1, "the reserve is written once: {seen:?}");
            let (edit, kept, serves) = seen[0];
            assert_eq!(edit.mib, Edit::Set(4096));
            assert!(kept, "the record is kept before the reserve is written");
            assert_eq!(
                serves, 0,
                "no `serve` is opened before the reserve is written"
            );
            assert_eq!(names(&r).await, ["r1", "r2"]);
            assert_eq!(serves_of(&r), 1, "the link is made last");
        })
    })
    .unwrap();
}

// [D] (the runner faults of 2026-12-20: `runner list` said 90 GB free where `runner disk` said 120.8, and no `fs-matrix`
// that the runner's config names) the machine's facts are the queue's alone: the add's probe goes to the queue, the row
// reads them there, and the kept record holds none of them
#[test]
fn the_adds_probe_facts_are_the_queues_and_not_the_records() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (r, _, _) = rig_spying(b, false).await;
            let mut rec = staged(&r);
            let mut probe = probe_ok();
            probe.facts = Some(sleipnir::proto::Facts {
                cores: 24,
                mem_mib: 65536,
                disk_free_gb: 120,
                ..Default::default()
            });
            probe.features = vec!["podman".into(), "fs-matrix".into()];
            r.reg
                .finish_add(&mut rec, &probe, &add_params())
                .await
                .unwrap();
            let row = r.reg.view(&rec).await.unwrap();
            assert_eq!((row.cores, row.mem_mib, row.disk_free_gb), (24, 65536, 120));
            assert!(
                row.features.contains(&"fs-matrix".to_string()),
                "{:?}",
                row.features
            );
            let kept = r.store.list().await.unwrap();
            let kept = kept.iter().find(|x| x.name == "r2").expect("r2 is kept");
            let json = serde_json::to_value(kept).unwrap();
            for fact in [
                "cores",
                "mem_mib",
                "disk_free_gb",
                "podman",
                "landlock_abi",
                "features",
            ] {
                assert!(json.get(fact).is_none(), "the record keeps {fact}: {json}");
            }
        })
    })
    .unwrap();
}

/// How many `serve`s the rig opened.
fn serves_of(r: &Rig) -> usize {
    saman::lock(&r.opened)
        .iter()
        .filter(|c| c.get(1).is_some_and(|w| w == "serve"))
        .count()
}

// [D] a refusal (the host misses what the contract asks) comes before every step: nothing is kept, written or opened
#[test]
fn a_refused_host_changes_nothing() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (r, seen, calls) = rig_spying(b, false).await;
            let mut rec = staged(&r);
            let mut probe = probe_ok();
            probe.missing = vec![Missing {
                what: "git".into(),
                fix: "install git".into(),
            }];
            let e = r
                .reg
                .finish_add(&mut rec, &probe, &add_params())
                .await
                .unwrap_err();
            assert!(e.to_string().contains("git"), "{e}");
            assert_eq!(names(&r).await, ["r1"]);
            assert_eq!(calls.load(Ordering::SeqCst), 0, "no reserve written");
            assert!(saman::lock(&seen).is_empty());
            assert!(saman::lock(&r.opened).is_empty(), "nothing opened");
        })
    })
    .unwrap();
}

// [D] a reserve that cannot be written takes the record back: no half-added runner is left, and nothing is linked
#[test]
fn a_reserve_that_cannot_be_written_leaves_no_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (r, seen, _) = rig_spying(b, true).await;
            let mut rec = staged(&r);
            let e = r
                .reg
                .finish_add(&mut rec, &probe_ok(), &add_params())
                .await
                .unwrap_err();
            assert!(e.to_string().contains("read-only"), "{e}");
            assert_eq!(names(&r).await, ["r1"], "the record is taken back");
            assert_eq!(serves_of(&r), 0, "nothing linked");
            assert_eq!(
                saman::lock(&seen).len(),
                1,
                "the failed write is the only one"
            );
        })
    })
    .unwrap();
}

// [D] a link that cannot be made (its sessions are taken) takes the record back and the reserve with it: the write that
// set the reserve is followed by the one that clears it
#[test]
fn a_link_that_cannot_be_made_takes_the_record_and_the_reserve_back() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (r, seen, _) = rig_spying(b, false).await;
            let mut rec = staged(&r);
            // r2's three sessions are open already, held here: the link's own open is refused
            let held = r
                .reg
                .cfg
                .transport
                .open(&r.reg.base_cfg("r2", "h2"))
                .await
                .unwrap();
            let e = r
                .reg
                .finish_add(&mut rec, &probe_ok(), &add_params())
                .await
                .unwrap_err();
            drop(held);
            assert!(e.to_string().contains("sessions are open"), "{e}");
            assert_eq!(names(&r).await, ["r1"], "the record is taken back");
            let seen = saman::lock(&seen).clone();
            assert_eq!(seen.len(), 2, "set, then undo: {seen:?}");
            assert_eq!(seen[0].0.mib, Edit::Set(4096));
            assert_eq!(
                seen[1].0.mib,
                Edit::Clear,
                "the undo clears what the add set"
            );
        })
    })
    .unwrap();
}
