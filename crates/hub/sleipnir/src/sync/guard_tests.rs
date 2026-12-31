//! Tests of the guard ([`super::guard`]).

use super::*;
use crate::sync::register::Change;
use forseti::JobTrust;
use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 10_000_000;
const DAY: u64 = 24 * 3600;

fn low() -> Df {
    Df {
        total: 500 * GB,
        avail: 10 * GB,
    }
}

/// Between the clean limit (40 GB) and the clean target (60 GB): a removal may wait for a quiet disk.
fn between() -> Df {
    Df {
        total: 500 * GB,
        avail: 50 * GB,
    }
}

fn high() -> Df {
    Df {
        total: 500 * GB,
        avail: 200 * GB,
    }
}

fn item(id: &str, kind: ItemKind, age_s: u64) -> DiskItem {
    DiskItem {
        id: id.into(),
        kind,
        owner: "p".into(),
        machine: String::new(),
        bytes: GB,
        last_used: NOW - age_s,
        created: NOW - age_s,
        name: None,
        budget_bytes: None,
        shared: 0,
        family: None,
        sizing: Default::default(),
        trust: JobTrust::Private,
    }
}

fn cache(id: &str, trust: JobTrust, bytes: u64, age_s: u64) -> DiskItem {
    DiskItem {
        trust,
        bytes,
        budget_bytes: Some(10 * GB),
        shared: 0,
        family: None,
        sizing: Default::default(),
        ..item(id, ItemKind::Cache, age_s)
    }
}

/// The policy of a dedicated 500 GB disk: S 10 GB, F_low 40, F_high 60, total 250, reserve 25; image share 15 %.
fn pol() -> DiskPolicy {
    forseti::disk::policy::resolve(
        500 * GB,
        forseti::MachineRole::Dedicated,
        &Default::default(),
        Default::default(),
    )
    .0
}

fn pass_at(avail: u64, idle: bool) -> Pass {
    Pass {
        df: fplan::Df {
            total: 500 * GB,
            avail,
        },
        trash_pending: 0,
        idle,
        now: NOW,
    }
}

fn plan_pins(active: &[&str], queued: &[&str], user: &[&str]) -> PlanPins {
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    PlanPins {
        active: set(active),
        queued: set(queued),
        user: set(user),
        ..Default::default()
    }
}

fn plan_ids(p: &[fplan::Evict]) -> Vec<&str> {
    p.iter().map(|e| e.id.as_str()).collect()
}

/// Each item of ITEMS with its cost (seconds to make again) in a register of their folders.
fn costed(b: &saman::Blocking, items: &[(DiskItem, f64)]) -> (tempfile::TempDir, Register) {
    let plain: Vec<DiskItem> = items.iter().map(|(i, _)| i.clone()).collect();
    let (t, mut reg) = folder(b, &plain);
    for (i, c) in items {
        reg.transition(b, &i.id, Change::Cost(*c), NOW).unwrap();
    }
    (t, reg)
}

fn sized(i: DiskItem, bytes: u64) -> DiskItem {
    DiskItem { bytes, ..i }
}

// [D] tmpfs root (runner disk spec §5.3 step 1): below the stop floor everything not active or user-pinned goes,
// what is cheap to make again first (job folder, then cache, then artifact), lowest value (cost per gigabyte)
// inside a class, a queued job's pin after every unpinned item; above the floors with no idle machine, nothing
#[test]
fn below_the_floor_it_evicts_in_the_designs_order() {
    saman::entry(|b| {
        let (_t, reg) = costed(
            b,
            &[
                (
                    sized(item("jobs/a.1", ItemKind::JobFolder, 4 * DAY), GB),
                    10.0,
                ),
                (
                    sized(item("artifact:c", ItemKind::Artifact, 4 * DAY), 2 * GB),
                    20.0,
                ),
                (sized(item("cache:b", ItemKind::Cache, 4 * DAY), GB), 100.0),
                (sized(item("slot:d", ItemKind::Slot, 4 * DAY), GB), 1.0),
                (
                    sized(item("jobs/run.1", ItemKind::JobFolder, 4 * DAY), GB),
                    1.0,
                ),
            ],
        );
        let pins = plan_pins(&["jobs/run.1"], &["slot:d"], &[]);
        let p = plan_pass(&reg, &pol(), &pass_at(0, false), &pins);
        assert_eq!(
            plan_ids(&p),
            ["jobs/a.1", "cache:b", "artifact:c", "slot:d"],
            "{p:?}"
        );
        assert!(
            p.iter()
                .all(|e| e.step == 1 && e.why == fplan::Why::Step(1))
        );
        // above every floor, with jobs starting: nothing
        assert!(plan_pass(&reg, &pol(), &pass_at(400 * GB, false), &pins).is_empty());
    })
    .unwrap();
}

/// A runner folder with one folder per id, all registered.
fn folder(b: &saman::Blocking, items: &[DiskItem]) -> (tempfile::TempDir, Register) {
    let t = tempfile::tempdir().unwrap();
    let mut reg = Register::open(b, t.path()).unwrap();
    for i in items {
        let rel = Path::new("jobs").join(i.id.replace(['/', ':'], "_"));
        eitri::fs::create_dir_all(b, t.path().join(&rel).join("x")).unwrap();
        reg.add(b, i.clone(), &rel).unwrap();
    }
    (t, reg)
}

/// A look whose every window is calm.
fn calm(_: Option<Duration>) -> Option<f64> {
    Some(0.0)
}

/// A look that gives IO full HOT for every window: a wait for the next window moves CLOCK by the whole bound (no window
/// closes under it before the re-read), and ASKS counts the waits.
fn hot_look<'a>(
    clock: &'a Fast,
    hot: f64,
    asks: &'a Cell<u32>,
) -> impl FnMut(Option<Duration>) -> Option<f64> + 'a {
    move |wait| {
        if let Some(d) = wait {
            asks.set(asks.get() + 1);
            clock.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
        }
        Some(hot)
    }
}

/// An old artifact item and an old job folder, registered with their folders; the plan of a pass far below the
/// stop floor names both.
fn artifact_and_job(b: &saman::Blocking) -> (tempfile::TempDir, Register, Vec<fplan::Evict>) {
    let (t, reg) = folder(
        b,
        &[
            item("artifact:gate:p:aa", ItemKind::Artifact, 4 * DAY),
            item("jobs/a.1", ItemKind::JobFolder, 4 * DAY),
        ],
    );
    let p = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
    assert_eq!(p.len(), 2, "{p:?}");
    (t, reg, p)
}

fn rel_of(id: &str) -> PathBuf {
    Path::new("jobs").join(id.replace(['/', ':'], "_"))
}

// [D] tmpfs root (artifact placement spec §7.2): the hub hears which artifact items go before any is removed: one
// `evicting` with the artifact (and its reason), never the job folder, while the artifact's folder is still there
#[test]
fn evicting_goes_out_before_the_removal() {
    saman::entry(|b| {
        let (t, mut reg, p) = artifact_and_job(b);
        let art = t.path().join(rel_of("artifact:gate:p:aa"));
        let heard: std::cell::RefCell<Vec<(Vec<String>, bool)>> = Default::default();
        let mut evicting = |items: &[Going]| {
            heard.borrow_mut().push((
                items.iter().map(|(id, _)| id.clone()).collect(),
                eitri::fs::present(b, &art),
            ));
        };
        let none = PlanPins::default();
        let mut told = Told {
            live: &|_| false,
            pins: &|| none.clone(),
            evicting: &mut evicting,
        };
        let below = Df {
            total: 500 * GB,
            avail: GB,
        };
        let done = carry_out_told(
            b,
            &mut reg,
            &p,
            &mut told,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(below),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(
            heard.into_inner(),
            vec![(vec!["artifact:gate:p:aa".to_string()], true)],
            "told once, before the removal"
        );
        assert!(done.iter().all(|d| d.refused.is_none()), "{done:?}");
        assert!(!eitri::fs::present(b, &art));
    })
    .unwrap();
}

// [D] tmpfs root (spec §7.2; F12): every artifact item the guard announces gets an answer, also when the disk is above
// the floor before the pass reaches it: the hub's copy waits in `evicting` for that answer (K: floor holds K reads).
#[test]
fn every_announced_artifact_is_answered_at_every_cut_point() {
    saman::entry(|b| {
        for k in 0..3usize {
            let (_t, mut reg, p) = artifact_and_job(b);
            let heard: std::cell::RefCell<Vec<String>> = Default::default();
            let mut evicting =
                |i: &[Going]| heard.borrow_mut().extend(i.iter().map(|g| g.0.clone()));
            let mut told = Told {
                live: &|_| false,
                pins: &PlanPins::default,
                evicting: &mut evicting,
            };
            let below = Df {
                avail: GB,
                ..high()
            };
            let mut reads = 0usize;
            let done = carry_out_told(
                b,
                &mut reg,
                &p,
                &mut told,
                &mut Means {
                    rates: &Rates::default(),
                    b,
                    df: &mut || {
                        reads += 1;
                        Ok(if reads <= k { below } else { high() })
                    },
                    look: &mut calm,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            );
            let heard = heard.into_inner();
            assert_eq!(heard, vec!["artifact:gate:p:aa".to_string()], "cut {k}");
            assert!(
                done.iter().any(|d| d.id == heard[0]),
                "cut {k}: unanswered: {done:?}"
            );
        }
    })
    .unwrap();
}

// [D] tmpfs root (spec §7.2, Review Focus 3): a consumer entered after the plan: the hub's pins now name the item
// queued; its removal is refused and the folder stays; an item no pin names goes
#[test]
fn a_newly_queued_item_is_refused_at_removal() {
    saman::entry(|b| {
        let (t, mut reg, p) = artifact_and_job(b);
        let now_pinned = plan_pins(&[], &["artifact:gate:p:aa"], &[]);
        let mut told = Told {
            live: &|_| false,
            pins: &|| now_pinned.clone(),
            evicting: &mut |_| {},
        };
        let below = Df {
            total: 500 * GB,
            avail: GB,
        };
        let done = carry_out_told(
            b,
            &mut reg,
            &p,
            &mut told,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(below),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        let art = done
            .iter()
            .find(|d| d.id == "artifact:gate:p:aa")
            .expect("the artifact's outcome");
        assert!(art.refused.is_some(), "{art:?}");
        assert!(eitri::fs::present(
            b,
            t.path().join(rel_of("artifact:gate:p:aa"))
        ));
        assert!(!eitri::fs::present(b, t.path().join(rel_of("jobs/a.1"))));
    })
    .unwrap();
}

// [D] tmpfs root (spec §6.2, §7.2): an item a copy reads is held: no pass plans it and an order for it is refused;
// once the copy ends it is at rest, and the next pass plans it
#[test]
fn an_exported_item_is_active_until_the_copy_ends() {
    saman::entry(|b| {
        let (t, mut reg, p) = artifact_and_job(b);
        let id = "artifact:gate:p:aa";
        crate::artifact::export::hold(b, &mut reg, id, "copy-1", NOW).unwrap();
        let planned = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
        assert!(!plan_ids(&planned).contains(&id), "{planned:?}");
        let below = Df {
            total: 500 * GB,
            avail: GB,
        };
        let done = carry_out(
            b,
            &mut reg,
            &p,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(below),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        let art = done.iter().find(|d| d.id == id).expect("its outcome");
        assert!(art.refused.is_some(), "{art:?}");
        assert!(eitri::fs::present(b, t.path().join(rel_of(id))));
        crate::artifact::export::release(b, &mut reg, id, NOW + 1).unwrap();
        let planned = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
        assert!(plan_ids(&planned).contains(&id), "{planned:?}");
    })
    .unwrap();
}

// [D] tmpfs root; a fixture df
#[test]
fn it_stops_once_the_floor_is_met() {
    saman::entry(|b| {
        let items = [
            item("jobs/a.1", ItemKind::JobFolder, 4 * DAY),
            item("jobs/b.1", ItemKind::JobFolder, 4 * DAY),
            item("jobs/c.1", ItemKind::JobFolder, 4 * DAY),
        ];
        let (t, mut reg) = folder(b, &items);
        let p = plan_pass(&reg, &pol(), &pass_at(0, false), &PlanPins::default());
        assert_eq!(p.len(), 3);
        // below the stop floor at first; the first removal frees enough: df reads above it from then on
        let below = Df {
            total: 500 * GB,
            avail: GB,
        };
        let mut reads = vec![high(), high(), below];
        let done = carry_out(
            b,
            &mut reg,
            &p,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(reads.pop().unwrap()),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].refused, None);
        assert_eq!(reg.items().len(), 2);
        let left = items
            .iter()
            .filter(|i| eitri::fs::present(b, t.path().join("jobs").join(i.id.replace('/', "_"))))
            .count();
        assert_eq!(left, 2);
        // a df that fails stops the floor's removals too
        let again = carry_out(
            b,
            &mut reg,
            &p[1..],
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Err(villa::Error::io("statvfs")),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert!(again.is_empty());
    })
    .unwrap();
}

// [D] tmpfs root, a manual clock (`disk.max-pass`): a pass that is over its time stops after a removal, and the rest is the
// next pass's; the hub's order (no time) is carried out whole
#[test]
fn a_pass_over_its_time_stops_and_an_order_does_not() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _clock = clock.on_this_thread();
        for (max_pass_s, removed) in [(60, 2), (0, 4)] {
            let items = ["jobs/a.1", "jobs/b.1", "jobs/c.1", "jobs/d.1"]
                .map(|id| item(id, ItemKind::JobFolder, 4 * DAY));
            let (_t, mut reg) = folder(b, &items);
            let policy = DiskPolicy {
                max_pass_s,
                ..pol()
            };
            let p = plan_pass(&reg, &policy, &pass_at(0, false), &PlanPins::default());
            assert_eq!(p.len(), 4);
            let below = Df {
                total: 500 * GB,
                avail: GB,
            };
            let done = carry_out(
                b,
                &mut reg,
                &p,
                &|_| false,
                &mut Means {
                    rates: &Rates::default(),
                    b,
                    df: &mut || Ok(below),
                    look: &mut calm,
                    policy: &policy,
                    // each removal takes half a minute
                    log: &mut |_| clock.advance(Duration::from_secs(30)),
                },
            );
            assert_eq!(done.len(), removed, "disk.max-pass {max_pass_s}");
            assert!(done.iter().all(|e| e.refused.is_none()), "{done:?}");
        }
    })
    .unwrap();
}

// [D] in-memory register (spec §5.3 step 3): the image class over its share below F_low: what the newest two of
// each name do not hold goes first, and it is enough here; with the disk free, nothing
#[test]
fn images_keep_the_newest_two_per_name() {
    saman::entry(|b| {
        let img = |id: &str, name: Option<&str>, created_ago: u64| DiskItem {
            name: name.map(String::from),
            bytes: 11 * GB,
            last_used: NOW - 4 * DAY,
            created: NOW - created_ago,
            ..item(id, ItemKind::Image, 4 * DAY)
        };
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        for i in [
            img("image:a1", Some("q.io/a"), 10),
            img("image:a2", Some("q.io/a"), 20),
            img("image:a3", Some("q.io/a"), 30),
            img("image:a4", Some("q.io/a"), 40),
            img("image:b1", Some("q.io/b"), 50),
            img("image:b2", Some("q.io/b"), 60),
            img("image:c1", Some("q.io/c"), 70),
            img("image:loose", None, 80),
        ] {
            reg.add(b, i, Path::new("")).unwrap();
        }
        let p = pol();
        // 1 GB under F_low: 21 GB to F_high; the two images no name's newest two hold give 22
        let none = PlanPins::default();
        let plan = plan_pass(&reg, &p, &pass_at(p.clean_below - GB, false), &none);
        assert_eq!(plan_ids(&plan), ["image:a3", "image:a4"], "{plan:?}");
        assert!(
            plan.iter()
                .all(|e| e.step == 3 && e.why == fplan::Why::Budget(ItemKind::Image))
        );
        // a queued job's pin keeps one of them; the free machine takes none
        let queued = plan_pins(&[], &["image:a4"], &[]);
        let plan = plan_pass(&reg, &p, &pass_at(p.clean_below - GB, false), &queued);
        assert!(!plan_ids(&plan).contains(&"image:a4"), "{plan:?}");
        assert!(plan_pass(&reg, &p, &pass_at(400 * GB, true), &none).is_empty());
    })
    .unwrap();
}

// [D] tmpfs root (spec §5.3, Task 9): a cache's tool keeps it at its share (`size-env`); only one past twice that
// goes whole, between jobs and above the floors; a user's pin keeps it
#[test]
fn a_cache_over_its_budget_is_trimmed_above_the_floor() {
    saman::entry(|b| {
        let items = [
            cache("cache:over2", JobTrust::Public, 21 * GB, 4 * DAY),
            cache("cache:over", JobTrust::Public, 15 * GB, 4 * DAY),
            DiskItem {
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                ..cache("cache:unbudgeted", JobTrust::Public, 90 * GB, 4 * DAY)
            },
            cache("cache:over2-pinned", JobTrust::Public, 21 * GB, 4 * DAY),
        ];
        let (t, mut reg) = folder(b, &items);
        let p = pol();
        let pins = plan_pins(&[], &[], &["cache:over2-pinned"]);
        let plan = plan_pass(&reg, &p, &pass_at(400 * GB, true), &pins);
        assert_eq!(plan_ids(&plan), ["cache:over2"], "{plan:?}");
        assert_eq!(
            (plan[0].step, &plan[0].why),
            (4, &fplan::Why::Budget(ItemKind::Cache))
        );
        // jobs start: steps 4 to 6 wait
        assert!(plan_pass(&reg, &p, &pass_at(400 * GB, false), &pins).is_empty());
        let done = carry_out(
            b,
            &mut reg,
            &plan,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(high()),
                look: &mut calm,
                policy: &p,
                log: &mut |_| {},
            },
        );
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].refused, None);
        assert!(!eitri::fs::present(b, t.path().join("jobs/cache_over2")));
        assert!(eitri::fs::present(b, t.path().join("jobs/cache_over/x")));
        assert!(reg.get("cache:over2").is_none());
    })
    .unwrap();
}

fn evict(id: &str, step: u8) -> fplan::Evict {
    fplan::Evict {
        id: id.into(),
        step,
        why: fplan::Why::Step(step),
        score: None,
        rule: "disk.clean-below".into(),
    }
}

fn trashed(reg: &Register, id: &str) -> Option<String> {
    match reg.state(id) {
        Some(forseti::disk::state::ItemState::Trashed { trash, .. }) => Some(trash),
        _ => None,
    }
}

// [D] tmpfs root (spec §6.1): a removal records its intent first, then renames the folder into the trash, then
// empties the trash; only then is the item gone
#[test]
fn a_removal_is_a_rename_then_an_empty() {
    saman::entry(|b| {
        let items = [item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)];
        let (t, mut reg) = folder(b, &items);
        let e = evict("jobs/a.1", 3);
        let tr = trash(b, &mut reg, "jobs/a.1", &e).unwrap();
        assert_eq!(trashed(&reg, "jobs/a.1").as_deref(), Some(tr.as_str()));
        assert!(tr.starts_with("trash/"), "{tr}");
        assert!(
            !eitri::fs::present(b, t.path().join("jobs/jobs_a.1")),
            "renamed away"
        );
        assert!(
            eitri::fs::present(b, t.path().join(&tr).join("0/x")),
            "into the trash"
        );
        // the record is on disk: another process reads it
        assert!(trashed(&Register::open(b, t.path()).unwrap(), "jobs/a.1").is_some());
        empty(b, &mut reg, "jobs/a.1").unwrap();
        assert!(
            !eitri::fs::present(b, t.path().join(&tr)),
            "the trash is emptied"
        );
        assert!(reg.get("jobs/a.1").is_none(), "and the item is gone");
    })
    .unwrap();
}

// [D] tmpfs root (spec §6.4): a crash after the record and before the rename: the restart renames again and empties;
// a planned item no file of which moved is kept again; one being made goes into the trash
#[test]
fn a_crash_between_record_and_rename_renames_again() {
    saman::entry(|b| {
        use forseti::disk::state::{Event, ItemState, KeptWhy};
        let items = [
            item("jobs/a.1", ItemKind::JobFolder, 4 * DAY),
            item("jobs/b.1", ItemKind::JobFolder, 4 * DAY),
        ];
        let (t, mut reg) = folder(b, &items);
        let e = evict("jobs/a.1", 3);
        reg.transition(b, "jobs/a.1", Change::State(Event::Plan(e.clone())), NOW)
            .unwrap();
        let name = reg.next_trash(b).unwrap();
        reg.transition(
            b,
            "jobs/a.1",
            Change::State(Event::Renamed(name.clone())),
            NOW,
        )
        .unwrap();
        reg.transition(
            b,
            "jobs/b.1",
            Change::State(Event::Plan(evict("jobs/b.1", 3))),
            NOW,
        )
        .unwrap();
        eitri::fs::create_dir_all(b, t.path().join("jobs/half")).unwrap();
        reg.transition(
            b,
            "jobs/half",
            Change::Add {
                item: item("jobs/half", ItemKind::JobFolder, 0),
                rel: PathBuf::from("jobs/half"),
                making: true,
            },
            NOW,
        )
        .unwrap();
        // the crash: nothing was renamed
        assert!(eitri::fs::present(b, t.path().join("jobs/jobs_a.1/x")));
        let mut again = Register::open(b, t.path()).unwrap();
        assert_eq!(restart(b, &mut again), 3);
        assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_a.1")));
        assert!(!eitri::fs::present(b, t.path().join(&name)));
        assert!(again.get("jobs/a.1").is_none());
        assert_eq!(
            again.state("jobs/b.1"),
            Some(ItemState::Kept {
                why: KeptWhy::InBudget
            })
        );
        assert!(eitri::fs::present(b, t.path().join("jobs/jobs_b.1/x")));
        assert!(!eitri::fs::present(b, t.path().join("jobs/half")));
        assert!(again.get("jobs/half").is_none());
        // a second restart finds nothing to do
        assert_eq!(restart(b, &mut again), 0);
    })
    .unwrap();
}

// [D] tmpfs root (desktop restart, 2026-12-21: "an item's restart step failed", jobs/x1a292cfc2fa18.1, "Directory not
// empty (os error 39)": its trash name `trash/4107` was given twice, and the other removal's `0` was in it) A trash name
// whose folder is on disk is never given, and a restart that finishes a removal into a trash folder another removal
// holds still moves the item there and empties it.
#[test]
fn a_taken_trash_name_is_not_given_and_a_restart_into_one_ends_the_removal() {
    saman::entry(|b| {
        use forseti::disk::state::Event;
        let items = [item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)];
        let (t, mut reg) = folder(b, &items);
        // a trash folder of another removal that did not end, at the name the counter gives next
        let first = reg.next_trash(b).unwrap();
        let n: u64 = first.trim_start_matches("trash/").parse().unwrap();
        let taken = format!("trash/{}", n + 1);
        eitri::fs::create_dir_all(b, t.path().join(&taken).join("0/y")).unwrap();
        let next = reg.next_trash(b).unwrap();
        assert_ne!(next, taken, "a name whose folder is on disk is not given");
        assert!(!eitri::fs::present(b, t.path().join(&next)));
        // a removal recorded into the taken name (a register from before the fix), then a crash before its rename
        let e = evict("jobs/a.1", 3);
        reg.transition(b, "jobs/a.1", Change::State(Event::Plan(e)), NOW)
            .unwrap();
        reg.transition(
            b,
            "jobs/a.1",
            Change::State(Event::Renamed(taken.clone())),
            NOW,
        )
        .unwrap();
        let mut again = Register::open(b, t.path()).unwrap();
        restart(b, &mut again);
        assert!(
            again.get("jobs/a.1").is_none(),
            "the removal ended: {:?}",
            again.state("jobs/a.1")
        );
        assert!(!eitri::fs::present(b, t.path().join(rel_of("jobs/a.1"))));
    })
    .unwrap();
}

// [D] tmpfs root (desktop, 2026-12-21: 9 `jobs/healthdesktop*` folders on disk with no register entry, left by a copy of
// the runner root while a `serve` ran) A job folder that no register entry names joins the register at the reconcile (the
// guard's read at the start and at each free-space check: `Register::reconcile`, the one writer of what the folder holds
// unregistered), as a job folder last used at its own time, so the guard removes it by its kind's rules like any job
// folder; a second pass adds nothing.
#[test]
fn a_job_folder_the_register_does_not_name_joins_it_at_the_reconcile() {
    saman::entry(|b| {
        let (t, _) = folder(b, &[item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)]);
        eitri::fs::create_dir_all(b, t.path().join("jobs/lost.1/log")).unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        reg.reconcile(b);
        let reg = Register::open(b, t.path()).unwrap();
        let (lost, rel) = reg
            .get("jobs/lost.1")
            .expect("the unnamed job folder is in the register");
        assert_eq!(lost.kind, ItemKind::JobFolder);
        assert_eq!(rel, Path::new("jobs/lost.1"));
        assert!(lost.last_used > 0, "its last use is its own time");
        assert!(reg.get("jobs/a.1").is_some(), "a named one stays as it was");
        let mut again = Register::open(b, t.path()).unwrap();
        let before = again.items().len();
        again.reconcile(b);
        assert_eq!(again.items().len(), before, "a second pass adds nothing");
    })
    .unwrap();
}

// [D] tmpfs root (spec §6.1): an image goes by podman's `image rm`, never through the trash
#[test]
fn an_image_goes_by_podman_and_never_through_trash() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        let hex = "ab".repeat(32);
        reg.add(
            b,
            image_item(&hex, "q.io/a@sha256:00", "p", NOW - 4 * DAY),
            Path::new(""),
        )
        .unwrap();
        let id = format!("image:{hex}");
        let asked = std::cell::RefCell::new(Vec::new());
        remove_one(b, &mut reg, &id, &evict(&id, 3), &|i| {
            asked.borrow_mut().push(i.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(*asked.borrow(), std::slice::from_ref(&hex));
        assert!(reg.get(&id).is_none());
        assert!(
            !eitri::fs::present(b, t.path().join("trash")),
            "no trash for an image"
        );
        // podman refuses: the image is kept, with the reason
        reg.add(
            b,
            image_item(&hex, "q.io/a@sha256:00", "p", NOW - 4 * DAY),
            Path::new(""),
        )
        .unwrap();
        let r = remove_one(b, &mut reg, &id, &evict(&id, 3), &|_| {
            Err(io::Error::other("image is in use by a container"))
        });
        assert!(r.is_err());
        assert!(matches!(
            reg.state(&id),
            Some(forseti::disk::state::ItemState::Kept {
                why: forseti::disk::state::KeptWhy::Refused(_)
            })
        ));
    })
    .unwrap();
}

// [D] tmpfs root (the proof run 10g of 2026-12-13: a 109 GB folder held over a 100 GB quota, and every pass removed
// the running proof's job folders, its cargo home, its artifacts and its git mirror) A quota that what may go cannot
// meet takes nothing: a running job's folder, its queued inputs and the biggest holder are never in the plan, and
// the holder is named.
#[test]
fn a_quota_the_removable_cannot_meet_removes_no_live_work() {
    saman::entry(|b| {
        let (_t, reg) = folder(
            b,
            &[
                sized(
                    item(
                        "output:pool/p/private/author/sha256%3Aold/target/o1",
                        ItemKind::Output,
                        4 * DAY,
                    ),
                    109 * GB,
                ),
                sized(item("jobs/x.29", ItemKind::JobFolder, 4 * DAY), 2 * GB),
                sized(item("cache:cargo-home", ItemKind::Cache, 4 * DAY), 5 * GB),
                sized(item("artifact:gate:p:k", ItemKind::Artifact, 4 * DAY), GB),
                sized(item("jobs/run.1", ItemKind::JobFolder, 4 * DAY), GB),
            ],
        );
        let mut policy = pol();
        policy.quota = Some(100 * GB);
        // the output item is a queued pin; the rest is a running job's and its inputs
        let pins = plan_pins(
            &["jobs/run.1"],
            &[
                "output:pool/p/private/author/sha256%3Aold/target/o1",
                "jobs/x.29",
                "cache:cargo-home",
                "artifact:gate:p:k",
            ],
            &[],
        );
        // a queued pin holds an output item over the quota:
        // nothing goes, and the shortfall is told
        let (p, short) = plan_pass_noted(
            &reg,
            &policy,
            &pass_at(400 * GB, true),
            &pins,
            &Rates::default(),
        );
        assert!(p.is_empty(), "{p:?}");
        assert!(short.is_some());
        // a user's pin on it holds: nothing goes, and the holder is named
        let pins = plan_pins(
            &["jobs/run.1"],
            &["jobs/x.29", "cache:cargo-home", "artifact:gate:p:k"],
            &["output:pool/p/private/author/sha256%3Aold/target/o1"],
        );
        let (p, short) = plan_pass_noted(
            &reg,
            &policy,
            &pass_at(400 * GB, true),
            &pins,
            &Rates::default(),
        );
        assert!(p.is_empty(), "{p:?}");
        let short = short.expect("the shortfall is told");
        assert_eq!(
            short.holder,
            Some(forseti::disk::plan::Holder {
                id: "output:pool/p/private/author/sha256%3Aold/target/o1".to_string(),
                bytes: 109 * GB,
                by: forseti::disk::plan::HeldBy::UserPin,
                ..Default::default()
            })
        );
        // the pool folder not a pin (dead): it goes first and alone
        let pins = plan_pins(
            &["jobs/run.1"],
            &["jobs/x.29", "cache:cargo-home", "artifact:gate:p:k"],
            &[],
        );
        let (p, short) = plan_pass_noted(
            &reg,
            &policy,
            &pass_at(400 * GB, true),
            &pins,
            &Rates::default(),
        );
        assert_eq!(
            plan_ids(&p),
            ["output:pool/p/private/author/sha256%3Aold/target/o1"]
        );
        assert_eq!(short, None);
    })
    .unwrap();
}

// [D] tmpfs root (the proof run 10g, after the user removed a 109 GB pool folder by hand: every pass planned its
// recorded folders, got "No such file or directory", kept them, stayed over the quota and removed other items) An
// item whose folder is gone leaves the register at once, counts as removed with 0 bytes, teaches no ratio, and the
// quota read from the register again is met: no other item goes.
#[test]
fn an_item_whose_folder_is_gone_leaves_the_register_and_the_quota_is_met_without_another_item() {
    saman::entry(|b| {
        let (t, mut reg) = folder(
            b,
            &[
                sized(item("jobs/big.1", ItemKind::JobFolder, 4 * DAY), 50 * GB),
                sized(item("jobs/other.1", ItemKind::JobFolder, 4 * DAY), 5 * GB),
            ],
        );
        // removed by hand, behind the register's back
        eitri::remove_tree(b, t.path(), &rel_of("jobs/big.1")).unwrap();
        let mut policy = pol();
        policy.quota = Some(10 * GB);
        let plan = [evict("jobs/big.1", 2), evict("jobs/other.1", 2)];
        let done = carry_out(
            b,
            &mut reg,
            &plan,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(high()),
                look: &mut calm,
                policy: &policy,
                log: &mut |_| {},
            },
        );
        assert_eq!(done.len(), 1, "the second removal is not needed: {done:?}");
        assert_eq!((done[0].refused.clone(), done[0].bytes), (None, 0));
        assert_eq!(done[0].freed, None, "no ratio learns from it");
        assert!(reg.get("jobs/big.1").is_none(), "it left the register");
        assert!(reg.get("jobs/other.1").is_some());
        assert!(eitri::fs::present(b, t.path().join(rel_of("jobs/other.1"))));
    })
    .unwrap();
}

// [D] tmpfs root (the proof run 10g: `podman image rm` of three images failed) An image that podman will not remove
// is kept with its reason, and the plan goes on with the items after it.
#[test]
fn a_failed_image_removal_does_not_stop_the_plan() {
    saman::entry(|b| {
        let (t, mut reg) = folder(b, &[item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)]);
        // an image id no podman has: its removal fails, whether or not podman is installed
        let hex = "0f".repeat(32);
        reg.add(
            b,
            image_item(&hex, "q.io/a@sha256:00", "p", NOW - 4 * DAY),
            Path::new(""),
        )
        .unwrap();
        let image = format!("image:{hex}");
        let plan = [evict(&image, 3), evict("jobs/a.1", 3)];
        let done = carry_out(
            b,
            &mut reg,
            &plan,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(low()),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(done.len(), 2, "{done:?}");
        assert!(done[0].refused.is_some(), "the image stays: {:?}", done[0]);
        assert_eq!(
            done[1].refused, None,
            "the folder after it goes: {:?}",
            done[1]
        );
        assert!(!eitri::fs::present(b, t.path().join(rel_of("jobs/a.1"))));
    })
    .unwrap();
}

/// An artifact item ID that names podman image HEX, with its folder.
fn artifact_with_image(b: &saman::Blocking, reg: &mut Register, id: &str, hex: &str) {
    let rel = rel_of(id);
    eitri::fs::create_dir_all(b, reg.root().join(&rel).join("x")).unwrap();
    reg.add(b, item(id, ItemKind::Artifact, 4 * DAY), &rel)
        .unwrap();
    reg.transition(b, id, Change::Image(hex.into()), NOW)
        .unwrap();
}

// [D] tmpfs root (runner disk owners design, test 15; B6; R4) An artifact whose podman image would not go leaves an
// `image:<id>` item of its own, made before the removal and `Kept` with the refusal; a later pass removes it.
#[test]
fn a_failed_image_removal_keeps_an_image_item() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        let hex = "1f".repeat(32);
        artifact_with_image(b, &mut reg, "artifact:gate:p:a1", &hex);
        let id = "artifact:gate:p:a1";
        remove_one(b, &mut reg, id, &evict(id, 3), &|_| {
            Err(io::Error::other("image is in use by a container"))
        })
        .unwrap();
        assert!(reg.get(id).is_none(), "the artifact is gone");
        let image = format!("image:{hex}");
        assert!(matches!(
            reg.state(&image),
            Some(forseti::disk::state::ItemState::Kept {
                why: forseti::disk::state::KeptWhy::Refused(_)
            })
        ));
        // the next pass plans the image item and podman lets it go
        remove_one(b, &mut reg, &image, &evict(&image, 3), &|_| Ok(())).unwrap();
        assert!(reg.get(&image).is_none());
    })
    .unwrap();
}

// [D] tmpfs root (test 16; R4) An image that two entries name goes only when the last of them goes.
#[test]
fn an_image_two_entries_name_stays_until_the_last_goes() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        let hex = "2f".repeat(32);
        artifact_with_image(b, &mut reg, "artifact:gate:p:a1", &hex);
        artifact_with_image(b, &mut reg, "artifact:gate:q:a1", &hex);
        let asked = std::cell::RefCell::new(Vec::new());
        let rm = |i: &str| {
            asked.borrow_mut().push(i.to_string());
            Ok(())
        };
        remove_one(
            b,
            &mut reg,
            "artifact:gate:p:a1",
            &evict("artifact:gate:p:a1", 3),
            &rm,
        )
        .unwrap();
        assert!(
            asked.borrow().is_empty(),
            "the image went while another entry names it: {:?}",
            asked.borrow()
        );
        remove_one(
            b,
            &mut reg,
            "artifact:gate:q:a1",
            &evict("artifact:gate:q:a1", 3),
            &rm,
        )
        .unwrap();
        assert_eq!(*asked.borrow(), std::slice::from_ref(&hex));
    })
    .unwrap();
}

// [D] tmpfs root (test 18; B7) A job folder of an image build that crashed before `done` holds the iidfile: its
// removal reads the id first and drops the image, when no entry names it.
#[test]
fn a_job_folder_with_an_iidfile_drops_its_image() {
    saman::entry(|b| {
        let (t, mut reg) = folder(b, &[item("job:b.1", ItemKind::JobFolder, 4 * DAY)]);
        let hex = "3f".repeat(32);
        let dir = t.path().join(rel_of("job:b.1"));
        eitri::replace_file(
            b,
            &dir.join(crate::artifact::image::IIDFILE),
            format!("sha256:{hex}\n").as_bytes(),
        )
        .unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        remove_one(b, &mut reg, "job:b.1", &evict("job:b.1", 3), &|i| {
            asked.borrow_mut().push(i.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(*asked.borrow(), std::slice::from_ref(&hex));
    })
    .unwrap();
}

/// An export staging item for key K with its folder (`claim`, `stream.tar`).
fn staging(b: &saman::Blocking, reg: &mut Register, k: &str) -> (String, PathBuf) {
    let key = forseti::ArtifactKey(k.repeat(64));
    let id = crate::artifact::export::staging_id(forseti::artifact::Variant::Gate, "p", &key);
    let rel = Path::new("exports").join(format!("gate@{k}"));
    eitri::fs::create_dir_all(b, reg.root().join(&rel)).unwrap();
    eitri::replace_file(b, &reg.root().join(&rel).join("stream.tar"), b"tar").unwrap();
    reg.add(b, item(&id, ItemKind::Artifact, 4 * DAY), &rel)
        .unwrap();
    (id, rel)
}

// [D] tmpfs root, real flock (test 21; B9) A staging item that a copy still reads (its claim is held) is not removed,
// though the first copy's release made it `Kept`.
#[test]
fn the_guard_keeps_a_staging_file_a_copy_still_reads() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        let (id, rel) = staging(b, &mut reg, "a");
        let claim = eitri::claim::take(b, &t.path().join(&rel).join("claim")).unwrap();
        let r = remove_one(b, &mut reg, &id, &evict(&id, 3), &|_| Ok(()));
        assert!(r.is_err(), "removed while a copy reads it");
        assert!(eitri::fs::present(
            b,
            t.path().join(&rel).join("stream.tar")
        ));
        drop(claim);
        remove_one(b, &mut reg, &id, &evict(&id, 3), &|_| Ok(())).unwrap();
        assert!(!eitri::fs::present(b, t.path().join(&rel)));
    })
    .unwrap();
}
// [D] tmpfs root, real flock (test 22; 2.3) A restart of this serve leaves a pool clone that another serve makes
// (its folder's `hold` is held): the `Making` item stays.
#[test]
fn restart_keeps_a_pool_clone_another_serve_makes() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        let rel = Path::new("pool/p/private/author/tc/target/o1");
        eitri::fs::create_dir_all(b, t.path().join(rel).join("data")).unwrap();
        let id = "output:p/private/author/tc/target/o1";
        reg.transition(
            b,
            id,
            Change::Add {
                item: item(id, ItemKind::Output, 0),
                rel: rel.to_path_buf(),
                making: true,
            },
            NOW,
        )
        .unwrap();
        let claim = eitri::claim::take(b, &t.path().join(rel).join("hold")).unwrap();
        restart(b, &mut reg);
        assert_eq!(
            reg.state(id),
            Some(forseti::disk::state::ItemState::Making),
            "a live maker's clone was trashed"
        );
        drop(claim);
        restart(b, &mut reg);
        assert_eq!(reg.state(id), None, "no live maker: the folder goes");
    })
    .unwrap();
}

// [D] tmpfs root, real flock (test 23; 2.3) A restart leaves a staging item that another serve's copy holds (its claim
// is held), and releases it when no claim is.
#[test]
fn restart_keeps_an_export_another_serve_holds() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        let (id, rel) = staging(b, &mut reg, "b");
        reg.transition(b, &id, Change::State(Event::Hold("copy c1".into())), NOW)
            .unwrap();
        let claim = eitri::claim::take(b, &t.path().join(&rel).join("claim")).unwrap();
        restart(b, &mut reg);
        assert!(
            matches!(
                reg.state(&id),
                Some(forseti::disk::state::ItemState::Held { .. })
            ),
            "another serve's copy lost its hold: {:?}",
            reg.state(&id)
        );
        drop(claim);
        restart(b, &mut reg);
        assert!(matches!(
            reg.state(&id),
            Some(forseti::disk::state::ItemState::Kept { .. })
        ));
    })
    .unwrap();
}

// [D] tmpfs root, real flocks (spec §6.1): a slot's checkout, git dir and build dir go into one trash folder, its
// build dir's item with it
#[test]
fn a_slot_and_its_git_and_build_dirs_go_together() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let mut reg = Register::open(b, root).unwrap();
        for d in ["slots", "slots-git", "slots-target"] {
            eitri::fs::create_dir_all(b, root.join(d).join("s1").join("x")).unwrap();
        }
        reg.add(
            b,
            item("slot:s1", ItemKind::Slot, 4 * DAY),
            Path::new("slots/s1"),
        )
        .unwrap();
        reg.add(
            b,
            item("build:s1", ItemKind::BuildDir, 4 * DAY),
            Path::new("slots-target/s1"),
        )
        .unwrap();
        // a job reads the slot: nothing moves
        let reader = Locks::of(&slot_paths(root, "s1").unwrap()).read(b).unwrap();
        assert!(trash(b, &mut reg, "slot:s1", &evict("slot:s1", 3)).is_err());
        assert!(eitri::fs::present(b, root.join("slots/s1/x")));
        drop(reader);
        let tr = trash(b, &mut reg, "slot:s1", &evict("slot:s1", 3)).unwrap();
        for d in ["slots", "slots-git", "slots-target"] {
            assert!(!eitri::fs::present(b, root.join(d).join("s1")), "{d}");
        }
        let moved: Vec<bool> = (0..3)
            .map(|i| eitri::fs::present(b, root.join(&tr).join(i.to_string()).join("x")))
            .collect();
        assert_eq!(moved, [true, true, true]);
        empty(b, &mut reg, "slot:s1").unwrap();
        assert!(reg.get("slot:s1").is_none());
        assert!(reg.get("build:s1").is_none());
        assert!(!eitri::fs::present(b, root.join(&tr)));
    })
    .unwrap();
}

// [D] a folder of the old output pool stays while a job of an earlier `serve` holds it: by its own lock, or by the lock of a
// layer over it (such a job holds nothing else)
#[test]
fn an_old_pool_folder_stays_while_a_job_is_in_it_or_in_its_layer() {
    for lock in ["hold", "layers/l1/lock"] {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let mut reg = Register::open(b, root).unwrap();
            let rel = Path::new("pool/p/private/author/tc/target/o1");
            let dir = root.join(rel);
            eitri::fs::create_dir_all(b, dir.join("layers/l1")).unwrap();
            let id = "output:p/private/author/tc/target/o1";
            reg.add(b, item(id, ItemKind::Output, 0), rel).unwrap();
            let job = eitri::claim::take(b, &dir.join(lock)).unwrap();
            reg.transition(b, id, Change::State(Event::Hold("job".into())), NOW)
                .unwrap();
            restart(b, &mut reg);
            assert!(
                matches!(reg.state(id), Some(ItemState::Held { .. })),
                "{lock}: a job is in it"
            );
            assert!(trash(b, &mut reg, id, &evict(id, 3)).is_err(), "{lock}");
            assert!(eitri::fs::present(b, &dir));
            drop(job);
            restart(b, &mut reg);
            remove_one(b, &mut reg, id, &evict(id, 3), &|_| Ok(())).unwrap();
            assert!(!eitri::fs::present(b, &dir));
            assert!(reg.get(id).is_none());
        })
        .unwrap();
    }
}

/// A removal the hub ordered (no floor: carried out whatever the free space).
fn ordered(id: &str) -> fplan::Evict {
    fplan::Evict {
        id: id.into(),
        step: 0,
        why: fplan::Why::Ordered("test".into()),
        score: None,
        rule: "reclaim".into(),
    }
}

// [D] tmpfs root, real flocks (RF1)
#[test]
fn a_held_slot_is_never_evicted_even_when_ordered() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let mut reg = Register::open(b, root).unwrap();
        for sid in ["read", "built", "live", "free"] {
            for d in ["slots", "slots-git", "slots-target"] {
                eitri::fs::create_dir_all(b, root.join(d).join(sid).join("x")).unwrap();
            }
            reg.add(
                b,
                item(&format!("slot:{sid}"), ItemKind::Slot, 9 * DAY),
                &Path::new("slots").join(sid),
            )
            .unwrap();
            reg.add(
                b,
                item(&format!("build:{sid}"), ItemKind::BuildDir, 9 * DAY),
                &Path::new("slots-target").join(sid),
            )
            .unwrap();
        }
        let p = |sid: &str| slot_paths(root, sid).unwrap();
        let reader = Locks::of(&p("read")).read(b).unwrap();
        let builder = Locks::of(&p("built")).target(b).unwrap();
        let order: Vec<fplan::Evict> = ["read", "built", "live", "free"]
            .iter()
            .flat_map(|sid| {
                [
                    ordered(&format!("build:{sid}")),
                    ordered(&format!("slot:{sid}")),
                ]
            })
            .collect();
        let mut logged = Vec::new();
        let done = carry_out(
            b,
            &mut reg,
            &order,
            &|id| id.ends_with(":live"),
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(low()),
                look: &mut calm,
                policy: &pol(),
                log: &mut |e| logged.push(e.clone()),
            },
        );
        drop((reader, builder));
        assert_eq!(done, logged, "every outcome is logged");
        let kept: Vec<&str> = done
            .iter()
            .filter(|e| e.refused.is_some())
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(
            kept,
            [
                "build:read",
                "slot:read",
                "build:built",
                "slot:built",
                "build:live",
                "slot:live"
            ]
        );
        for sid in ["read", "built", "live"] {
            for d in ["slots", "slots-git", "slots-target"] {
                assert!(
                    eitri::fs::present(b, root.join(d).join(sid).join("x")),
                    "{d}/{sid}"
                );
            }
        }
        for d in ["slots", "slots-git", "slots-target"] {
            assert!(
                !eitri::fs::present(b, root.join(d).join("free")),
                "{d}/free"
            );
        }
        assert!(reg.get("slot:free").is_none() && reg.get("build:free").is_none());
        assert!(reg.get("slot:read").is_some());
    })
    .unwrap();
}

// [D] tmpfs root
#[test]
fn an_item_behind_a_symlink_or_outside_the_root_is_never_removed() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("runner");
        let outside = t.path().join("outside");
        eitri::fs::create_dir_all(b, outside.join("x")).unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&outside.join("sentinel")),
            "keep\n".as_bytes(),
        )
        .unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&outside.join("x/sentinel")),
            "keep\n".as_bytes(),
        )
        .unwrap();
        eitri::fs::create_dir_all(b, root.join("jobs/a.1")).unwrap();
        // links a job could leave in its folder: removed as links, never followed
        eitri::fs::symlink(b, &outside, root.join("jobs/a.1/dir-link")).unwrap();
        eitri::fs::symlink(b, outside.join("sentinel"), root.join("jobs/a.1/file-link")).unwrap();
        // a link where the runner's own folder belongs
        eitri::fs::symlink(b, &outside, root.join("artifacts")).unwrap();
        let mut reg = Register::open(b, &root).unwrap();
        reg.add(
            b,
            item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
            Path::new("jobs/a.1"),
        )
        .unwrap();
        reg.add(
            b,
            item("artifacts/x", ItemKind::Artifact, 9 * DAY),
            Path::new("artifacts/x"),
        )
        .unwrap();
        reg.add(
            b,
            item("slot:x", ItemKind::Slot, 9 * DAY),
            Path::new("slots/x"),
        )
        .unwrap();
        // a register edited by hand to name paths outside the folder: the guard refuses them as it finds them
        let text = eitri::read_string(
            b,
            std::path::Path::new(&root.join(super::super::register::FILE)),
            eitri::SMALL_FILE,
        )
        .unwrap();
        let text = text.replacen("\"slots/x\"", "\"../outside/x\"", 1);
        eitri::replace_file(
            b,
            std::path::Path::new(&root.join(super::super::register::FILE)),
            AsRef::<[u8]>::as_ref(&text),
        )
        .unwrap();
        let mut reg = Register::open(b, &root).unwrap();
        let mut hand = reg.get("slot:x").unwrap().0;
        hand.id = "abs".into();
        hand.kind = ItemKind::Output;
        let text = eitri::read_string(
            b,
            std::path::Path::new(&root.join(super::super::register::FILE)),
            eitri::SMALL_FILE,
        )
        .unwrap();
        let entry = serde_json::json!({"item": hand, "rel": outside.join("x")});
        let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v["items"].as_array_mut().unwrap().push(entry);
        eitri::replace_file(
            b,
            std::path::Path::new(&root.join(super::super::register::FILE)),
            AsRef::<[u8]>::as_ref(&v.to_string()),
        )
        .unwrap();
        reg = Register::open(b, &root).unwrap();

        let order: Vec<fplan::Evict> = ["jobs/a.1", "artifacts/x", "slot:x", "abs"]
            .iter()
            .map(|id| ordered(id))
            .collect();
        let done = carry_out(
            b,
            &mut reg,
            &order,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(low()),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        let refused: Vec<&str> = done
            .iter()
            .filter(|e| e.refused.is_some())
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(refused, ["artifacts/x", "slot:x", "abs"], "{done:?}");
        assert!(
            !eitri::fs::present(b, root.join("jobs/a.1")),
            "the job folder goes"
        );
        assert_eq!(
            eitri::read_string(
                b,
                std::path::Path::new(&outside.join("sentinel")),
                eitri::SMALL_FILE
            )
            .unwrap(),
            "keep\n"
        );
        assert_eq!(
            eitri::read_string(
                b,
                std::path::Path::new(&outside.join("x/sentinel")),
                eitri::SMALL_FILE
            )
            .unwrap(),
            "keep\n"
        );
        assert_eq!(eitri::fs::read_dir(b, &outside).unwrap().count(), 2);
    })
    .unwrap();
}

/// A clock whose sleeps pass at once and move it by their length.
struct Fast(AtomicU64);

impl stund::Provider for Fast {
    fn sleep(
        &self,
        d: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        self.0.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
        Box::pin(std::future::ready(()))
    }
    fn now(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::SeqCst))
    }
}

// [D] tmpfs root, a scripted look, a test clock: a removal over the quota (step 2) waits on IO pressure as the ones of
// steps 4 to 6 do; one for the stop floor (step 1) does not
#[test]
fn a_removal_over_the_quota_waits_on_io_pressure() {
    saman::entry(|b| {
        let clock = Arc::new(Fast(AtomicU64::new(0)));
        let _c = stund::on_this_thread(clock.clone());
        let items = [
            item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
            item("jobs/b.1", ItemKind::JobFolder, 9 * DAY),
        ];
        let (_t, mut reg) = folder(b, &items);
        let asks = Cell::new(0);
        let mut look = hot_look(&clock, 90.0, &asks);
        let mut run = |id: &str, step: u8| {
            carry_out(
                b,
                &mut reg,
                &[evict(id, step)],
                &|_| false,
                &mut Means {
                    rates: &Rates::default(),
                    b,
                    // over the clean limit: below it no removal waits
                    df: &mut || Ok(between()),
                    look: &mut look,
                    policy: &pol(),
                    log: &mut |_| {},
                },
            )
        };
        run("jobs/b.1", 1);
        assert_eq!(stund::now(), Duration::ZERO);
        run("jobs/a.1", 2);
        assert_eq!(stund::now(), Duration::from_secs(60));
        assert_eq!(asks.get(), 30, "one wait per window of 2 s");
    })
    .unwrap();
}

// [D] tmpfs root, a scripted look, a test clock (R3 of the control-loops standard: the pace decides on the closed windows
// of the runner's one look, never on `avg10` read by itself): IO that stays pressed holds the removal `pace-max`, with one
// re-read per window; a window that closes calm ends the wait at once
#[test]
fn removal_waits_on_io_pressure_at_most_60s() {
    saman::entry(|b| {
        let clock = Arc::new(Fast(AtomicU64::new(0)));
        let _c = stund::on_this_thread(clock.clone());
        let items = [
            item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
            item("jobs/b.1", ItemKind::JobFolder, 9 * DAY),
        ];
        let (t, mut reg) = folder(b, &items);
        let asks = Cell::new(0);
        // a removal of a disk over its clean limit is paced
        let p = [evict("jobs/a.1", 4)];
        let done = carry_out(
            b,
            &mut reg,
            &p,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(between()),
                look: &mut hot_look(&clock, 90.0, &asks),
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(done[0].refused, None);
        assert_eq!(stund::now(), Duration::from_secs(60));
        assert_eq!(asks.get(), 30);
        assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_a.1")));
        // the windows close each second: 30 %, 30 %, then 10 %: the removal goes after two windows
        let mut windows = vec![10.0, 30.0, 30.0];
        let waits = Cell::new(Vec::<Duration>::new());
        let mut look = |wait: Option<Duration>| {
            if let Some(d) = wait {
                let mut w = waits.take();
                w.push(d);
                waits.set(w);
                clock.0.fetch_add(1000, Ordering::SeqCst);
            }
            windows.pop()
        };
        let p = [evict("jobs/b.1", 4)];
        carry_out(
            b,
            &mut reg,
            &p,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(between()),
                look: &mut look,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(stund::now(), Duration::from_secs(62));
        assert_eq!(
            waits.take(),
            vec![Duration::from_secs(2), Duration::from_secs(2)],
            "each wait is bounded by one window, from the last window's time"
        );
        assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_b.1")));
    })
    .unwrap();
}

// [D] tmpfs root, a scripted look (2026-12-31: a full disk stayed full and got slower) Below the clean limit no removal
// waits, however busy the disk is, in the steps that are paced over it
#[test]
fn a_disk_under_its_clean_limit_never_waits_for_a_quiet_one() {
    saman::entry(|b| {
        let items = [
            item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
            item("jobs/b.1", ItemKind::JobFolder, 9 * DAY),
        ];
        let (t, mut reg) = folder(b, &items);
        let looks = Cell::new(0);
        let mut look = |_: Option<Duration>| {
            looks.set(looks.get() + 1);
            Some(85.0)
        };
        let done = carry_out(
            b,
            &mut reg,
            &[evict("jobs/a.1", 3), evict("jobs/b.1", 4)],
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(low()),
                look: &mut look,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(done.iter().filter(|e| e.refused.is_none()).count(), 2);
        assert_eq!(looks.get(), 0);
        assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_b.1")));
    })
    .unwrap();
}

// [D] tmpfs root, a scripted look (2026-12-31) Over `total` no removal waits for a quiet disk, also with free space over
// the clean limit and IO full at 85 %
#[test]
fn over_total_a_removal_waits_for_no_quiet_disk() {
    saman::entry(|b| {
        let items = [
            item("jobs/a.1", ItemKind::JobFolder, 9 * DAY),
            item("jobs/b.1", ItemKind::JobFolder, 9 * DAY),
        ];
        let (t, mut reg) = folder(b, &items);
        let looks = Cell::new(0);
        let mut look = |_: Option<Duration>| {
            looks.set(looks.get() + 1);
            Some(85.0)
        };
        // 2 GB kept: both removals start over a limit of half a GB
        let mut policy = pol();
        policy.total = GB / 2;
        let done = carry_out(
            b,
            &mut reg,
            &[evict("jobs/a.1", 5), evict("jobs/b.1", 5)],
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(between()),
                look: &mut look,
                policy: &policy,
                log: &mut |_| {},
            },
        );
        assert_eq!(done.iter().filter(|e| e.refused.is_none()).count(), 2);
        assert_eq!(looks.get(), 0);
        assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_b.1")));
    })
    .unwrap();
}

/// The removal of `jobs/a.1`, last used at USED, carried out with the pins PINS that the hub has at that moment and LIVE
/// for what a job holds; whether its folder is still there.
fn kept_at_removal(used: Option<u64>, live: bool, pins: PlanPins) -> bool {
    let mut kept = false;
    saman::entry(|b| {
        let mut it = item("jobs/a.1", ItemKind::JobFolder, 9 * DAY);
        it.last_used = used.unwrap_or(it.last_used);
        let (t, mut reg) = folder(b, &[it]);
        let done = carry_out_told(
            b,
            &mut reg,
            &[evict("jobs/a.1", 5)],
            &mut Told {
                live: &|_| live,
                pins: &|| pins.clone(),
                evicting: &mut |_| {},
            },
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(low()),
                look: &mut |_| None,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        kept = done.iter().all(|e| e.refused.is_some())
            && eitri::fs::present(b, t.path().join("jobs/jobs_a.1"));
    })
    .unwrap();
    kept
}

// [D] tmpfs root: the control of the four below, with nothing that holds the item
#[test]
fn an_item_that_nothing_holds_at_its_removal_goes() {
    assert!(!kept_at_removal(None, false, PlanPins::default()));
}

// [D] tmpfs root: a job that took the item after the plan was made keeps it
#[test]
fn an_item_that_a_job_holds_since_the_plan_stays() {
    assert!(kept_at_removal(None, true, PlanPins::default()));
}

// [D] tmpfs root: a job that was queued after the plan and needs the item keeps it
#[test]
fn an_item_that_a_queued_job_needs_since_the_plan_stays() {
    assert!(kept_at_removal(
        None,
        false,
        plan_pins(&[], &["jobs/a.1"], &[])
    ));
}

// [D] tmpfs root: a pin that the user set after the plan keeps the item
#[test]
fn an_item_that_the_user_pinned_since_the_plan_stays() {
    assert!(kept_at_removal(
        None,
        false,
        plan_pins(&[], &[], &["jobs/a.1"])
    ));
}

// [D] tmpfs root: a job that used the item after the plan and ended again leaves no lock and no pin, only the use
#[test]
fn an_item_that_was_used_since_the_plan_stays() {
    assert!(kept_at_removal(
        Some(crate::sync::register::epoch_s()),
        false,
        PlanPins::default()
    ));
}

// [D] tmpfs root, a scripted look: a machine with no IO pressure (the look gives none) never waits
#[test]
fn a_look_with_no_pressure_never_holds_a_removal() {
    saman::entry(|b| {
        let clock = Arc::new(Fast(AtomicU64::new(0)));
        let _c = stund::on_this_thread(clock.clone());
        let (t, mut reg) = folder(b, &[item("jobs/a.1", ItemKind::JobFolder, 9 * DAY)]);
        let waits = Cell::new(0);
        let mut look = |wait: Option<Duration>| {
            if wait.is_some() {
                waits.set(waits.get() + 1);
            }
            None
        };
        carry_out(
            b,
            &mut reg,
            &[evict("jobs/a.1", 4)],
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(low()),
                look: &mut look,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(waits.get(), 0);
        assert_eq!(stund::now(), Duration::ZERO);
        assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_a.1")));
    })
    .unwrap();
}

// [D] tmpfs root (C22 7c: one tree removal ran whole, and the wait for IO pressure was only between items) A tree
// larger than the policy's slice is removed in slices, and the wait for a quiet disk runs between them, so one big
// folder never holds the pass for as long as its removal takes; one under the floor goes without a wait
#[test]
fn a_tree_larger_than_a_slice_is_removed_in_slices_with_the_io_wait_between_them() {
    saman::entry(|b| {
        let (t, mut reg) = folder(b, &[item("jobs/a.1", ItemKind::JobFolder, 9 * DAY)]);
        for f in 0..6 {
            eitri::fs::write(
                b,
                t.path().join(format!("jobs/jobs_a.1/x/f{f}")),
                vec![1u8; 16 * 1024],
            )
            .unwrap();
        }
        let mut policy = pol();
        policy.slice_bytes = 32 * 1024;
        let reads = Cell::new(0);
        let mut calm_counted = |_: Option<Duration>| {
            reads.set(reads.get() + 1);
            Some(0.0)
        };
        let done = carry_out(
            b,
            &mut reg,
            &[evict("jobs/a.1", 4)],
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(between()),
                look: &mut calm_counted,
                policy: &policy,
                log: &mut |_| {},
            },
        );
        assert_eq!(done[0].refused, None);
        assert!(!eitri::fs::present(b, t.path().join("jobs/jobs_a.1")));
        // one read before the item, then one after each slice but the last: 6 files of 16 KiB in slices of 32 KiB
        assert!(
            (3..=8).contains(&reads.get()),
            "the IO pressure was read {} times",
            reads.get()
        );
    })
    .unwrap();
}

// [D] tmpfs root
#[test]
fn an_unknown_item_is_never_removed_even_when_ordered() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        // under `exports/`: a folder under `jobs/` is a job folder, never unknown (the reconcile's rule)
        eitri::fs::create_dir_all(b, t.path().join("exports/stray/x")).unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        assert_eq!(reg.reconcile(b).len(), 1);
        let done = carry_out(
            b,
            &mut reg,
            &[ordered("unknown:exports/stray")],
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Ok(low()),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert!(done[0].refused.is_some());
        assert!(eitri::fs::present(b, t.path().join("exports/stray/x")));
        // no free space, a zero quota, every age past: still never planned
        let quota = DiskPolicy {
            quota: Some(0),
            ..pol()
        };
        let pass = Pass {
            now: NOW + 99 * DAY,
            ..pass_at(0, true)
        };
        assert!(plan_pass(&reg, &quota, &pass, &PlanPins::default()).is_empty());
    })
    .unwrap();
}

// [D] pure: an image artifact's pull of a digest the project's list lacks is refused, naming the list
#[test]
fn a_pull_outside_the_allow_list_is_refused() {
    let d = "b".repeat(64);
    let e = check_pull(
        &format!("good.example/x@sha256:{d}"),
        None,
        &[format!("sha256:{}", "c".repeat(64))],
    )
    .unwrap_err();
    assert!(e.to_string().contains("allow-list"), "{e}");
    assert!(
        check_pull(&format!("good.example/x@sha256:{d}"), None, &[]).is_err(),
        "an empty list allows nothing"
    );
}

// [D] pure (runners batch 2): the runner reads the hub's own `image` list, digests, as the hub does: a pull is
// allowed by its digest on the list, or by the index that lists it; a list of repositories (the old runner-side
// format) allows nothing
#[test]
fn a_pull_is_allowed_by_its_digest_or_its_index_on_the_hubs_list() {
    let d = "a".repeat(64);
    let idx = format!("sha256:{}", "e".repeat(64));
    let reference = format!("registry.example/img@sha256:{d}");
    check_pull(&reference, None, &[format!("sha256:{d}")]).unwrap();
    check_pull(&reference, Some(&idx), std::slice::from_ref(&idx)).unwrap();
    assert!(check_pull(&reference, None, std::slice::from_ref(&idx)).is_err());
    assert!(
        check_pull(&reference, None, &["registry.example/img".to_string()]).is_err(),
        "a repository is not an entry"
    );
}

// [D] pure: the entry `any` opens the permission only: the runner still pulls by digest, never by tag
#[test]
fn any_on_the_list_allows_a_pull_by_digest_and_no_tag() {
    let any = ["any".to_string()];
    let d = "a".repeat(64);
    check_pull(&format!("registry.example/img@sha256:{d}"), None, &any).unwrap();
    for bad in ["registry.example/img:45", "registry.example/img", "any"] {
        let e = check_pull(bad, None, &any).unwrap_err();
        assert!(e.to_string().contains("by digest only"), "{bad}: {e}");
    }
}

// [D] pure
#[test]
fn pulls_take_digests_from_the_allow_list_only() {
    let d = "a".repeat(64);
    let allow = vec![format!("sha256:{d}")];
    check_pull(
        &format!("registry.fedoraproject.org/fedora@sha256:{d}"),
        None,
        &allow,
    )
    .unwrap();
    for bad in [
        "registry.fedoraproject.org/fedora:45".to_string(),
        "registry.fedoraproject.org/fedora".to_string(),
        format!(
            "registry.fedoraproject.org/fedora@sha256:{}",
            "a".repeat(63)
        ),
        format!("-registry.fedoraproject.org/fedora@sha256:{d}"),
    ] {
        assert!(check_pull(&bad, None, &allow).is_err(), "{bad}");
    }
    let i = image_item("ab12", &format!("q.io/x@sha256:{d}"), "p", 5);
    assert_eq!(
        (i.id.as_str(), i.name.as_deref()),
        ("image:ab12", Some("q.io/x"))
    );
}

/// A `df` that reads from SEQ, last element first, then keeps the first read.
fn seq(mut reads: Vec<Df>) -> impl FnMut() -> villa::Result<Df> {
    move || {
        Ok(if reads.len() > 1 {
            reads.pop().unwrap()
        } else {
            reads[0]
        })
    }
}

// [D] tmpfs root, a fixture df
#[test]
fn freed_is_the_statvfs_delta() {
    saman::entry(|b| {
        let items = [item("jobs/a.1", ItemKind::JobFolder, 4 * DAY)];
        let (_t, mut reg) = folder(b, &items);
        let p = [ordered("jobs/a.1")];
        // the folder measured 1 GB; the filesystem gave back 4 GB around the removal (shared extents, say)
        let after = Df {
            total: 500 * GB,
            avail: 14 * GB,
        };
        let mut df = seq(vec![after, low()]);
        let done = carry_out(
            b,
            &mut reg,
            &p,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut df,
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(done.len(), 1);
        assert_eq!((done[0].bytes, done[0].freed), (GB, Some(4 * GB)));
        // a refusal frees nothing and reads nothing
        let (_t2, mut reg2) = folder(b, &items);
        let kept = carry_out(
            b,
            &mut reg2,
            &p,
            &|_| true,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut seq(vec![low()]),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!((kept[0].refused.is_some(), kept[0].freed), (true, None));
        // a failing statvfs leaves it unread, and the removal stands
        let (_t3, mut reg3) = folder(b, &items);
        let unread = carry_out(
            b,
            &mut reg3,
            &p,
            &|_| false,
            &mut Means {
                rates: &Rates::default(),
                b,
                df: &mut || Err(villa::Error::io("statvfs")),
                look: &mut calm,
                policy: &pol(),
                log: &mut |_| {},
            },
        );
        assert_eq!(
            (unread[0].refused.as_deref(), unread[0].freed),
            (None, None)
        );
    })
    .unwrap();
}

// [D] tmpfs root
#[test]
fn a_read_only_tree_is_removed() {
    saman::entry(|b| {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        // an elpa-like tree: files and folders without write permission, one folder without any
        let tree = root.join("slots-target/s1/pkg/sub");
        eitri::fs::create_dir_all(b, &tree).unwrap();
        eitri::replace_file(b, std::path::Path::new(&tree.join("a.el")), "x".as_bytes()).unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&root.join("slots-target/s1/pkg/b.el")),
            "y".as_bytes(),
        )
        .unwrap();
        let mode =
            |p: &Path, m| eitri::fs::set_permissions(b, p, fs::Permissions::from_mode(m)).unwrap();
        mode(&tree.join("a.el"), 0o444);
        mode(&tree, 0o555);
        let closed = root.join("slots-target/s1/pkg/closed");
        eitri::fs::create_dir_all(b, closed.join("in")).unwrap();
        mode(&closed.join("in"), 0o500);
        mode(&closed, 0o000);
        mode(&root.join("slots-target/s1/pkg"), 0o555);
        remove_beneath(b, root, Path::new("slots-target/s1")).expect("a read-only tree goes");
        assert!(!eitri::fs::present(b, root.join("slots-target/s1")));
        // a link is still removed as a link, and what it pointed at stays
        let keep = root.join("keep");
        eitri::fs::create_dir_all(b, &keep).unwrap();
        eitri::fs::create_dir_all(b, root.join("slots-target/s2")).unwrap();
        eitri::fs::symlink(b, &keep, root.join("slots-target/s2/l")).unwrap();
        remove_beneath(b, root, Path::new("slots-target/s2")).unwrap();
        assert!(eitri::fs::present(b, &keep));
    })
    .unwrap();
}

// [D] a tree another uid of the user's range owns is removed in the user's namespace, one file system only
#[test]
fn a_tree_of_another_uid_is_removed_through_podman_unshare() {
    assert_eq!(
        unshare_rm_args("/r/jobs/x1.1"),
        [
            "unshare",
            "rm",
            "-rf",
            "--one-file-system",
            "--",
            "/r/jobs/x1.1"
        ]
    );
}

// [D] tmpfs root, real flock (R1: the entry comes before the folder) An entry whose folder is not made yet is not gone: the
// maker holds its lock from before the entry until the folder's own claim is taken, so a pass between the entry and the
// folder keeps it, and drops it once no maker is alive and the folder is still missing.
#[test]
fn a_pass_between_an_entry_and_its_folder_keeps_the_entry() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let mut reg = Register::open(b, t.path()).unwrap();
        let id = "artifact:p:k";
        let maker = take_lock(b, t.path(), id, false).unwrap();
        reg.add(b, item(id, ItemKind::Artifact, 0), Path::new("artifacts/k"))
            .unwrap();
        assert!(reg.forget_gone(b).is_empty(), "the maker is alive");
        assert!(reg.get(id).is_some(), "an entry being made was dropped");
        drop(maker);
        assert_eq!(reg.forget_gone(b), [id.to_string()], "no maker: it is gone");
    })
    .unwrap();
}

// [D] (the desktop, 2026-12-23: 31 `.eitri-*` files and 13 `.share-probe-*` folders in the runner folder, the oldest 15 days old)
// A process that a power loss or a kill ended in a write or in a probe leaves its temporary entry. The restart removes each
// that no live process owns, by its lock, and no other entry.
#[test]
fn a_restart_removes_the_temporary_entries_that_no_process_owns() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let dead = root.join(".eitri-0123456789abcdef");
        let live = root.join(".eitri-fedcba9876543210");
        let probe = root.join(".share-probe-1-0");
        let running = root.join(".share-probe-1-1");
        let other = root.join(".eitri-notes");
        for f in [&dead, &live, &other] {
            eitri::fs::write(b, f, b"{}").unwrap();
        }
        // what a killed overlay probe leaves: the kernel's own work folder with mode 0
        let work = probe.join("work/work");
        eitri::fs::create_dir_all(b, &work).unwrap();
        let none = std::os::unix::fs::PermissionsExt::from_mode(0o000);
        eitri::fs::set_permissions(b, &work, none).unwrap();
        eitri::fs::create_dir(b, &running).unwrap();
        let _writer = eitri::claim::take(b, &live).unwrap();
        let _prober = eitri::claim::take(b, &running).unwrap();
        let mut reg = Register::open(b, root).unwrap();
        restart(b, &mut reg);
        let here = |p: &PathBuf| eitri::fs::present(b, p);
        assert!(!here(&dead), "a dead writer's file stays");
        assert!(!here(&probe), "a dead probe's folder stays");
        assert!(here(&live), "a live writer's file went");
        assert!(here(&running), "a live probe's folder went");
        assert!(here(&other), "a file that is no temporary one went");
    })
    .unwrap();
}
