//! A window's arrangement goes out and comes back equal, also in another run, and an id is never used twice.
//!
//! test-pattern: a property (P) over the random sequences of `sim` with fixed seeds, and cases on the fixture's
//! workbench. No I/O.
use std::collections::BTreeSet;

use crate::fixture::*;
use smidja::sim::{Rng, start, step};
use smidja::*;

/// An empty workbench of a later run, whose ids go on after LAST.
fn next_run(last: u64) -> Draft {
    let mut wb = Draft::new();
    for d in decls() {
        wb.declare(d);
    }
    wb.ids_after(last);
    wb
}

/// The windows of WB in a later run.
fn restarted(wb: &Draft) -> Draft {
    let mut new = next_run(wb.last_id());
    for w in wb.windows() {
        let win = wb.window(w).unwrap();
        new.window_again(w, &win.monitor, win.size, win.scale, win.tty);
        new.put_layout(w, wb.keep_layout(w).as_ref()).unwrap();
    }
    new
}

fn open_ids(wb: &Draft) -> BTreeSet<TabId> {
    let mut out = BTreeSet::new();
    for w in wb.windows() {
        for t in wb.keep_layout(w).unwrap().tabs() {
            assert!(out.insert(t.id), "tab {:?} stands twice", t.id);
        }
    }
    out
}

#[test]
fn a_random_arrangement_comes_back_equal() {
    for seed in 0..60 {
        let mut wb = start(&decls());
        let mut rng = Rng::new(seed);
        for i in 0..200 {
            step(&mut wb, &mut rng);
            if i % 10 != 0 {
                continue;
            }
            let new = restarted(&wb);
            check_rules(&new).unwrap();
            for w in wb.windows() {
                assert_eq!(
                    new.keep_layout(w),
                    wb.keep_layout(w),
                    "seed {seed} step {i}"
                );
            }
            assert_eq!(open_ids(&new), open_ids(&wb));
        }
    }
}

// Proves: what the caller keeps for an id can never be shown in another tab.
#[test]
fn no_id_is_used_again() {
    for seed in 0..40 {
        let mut wb = start(&decls());
        let mut rng = Rng::new(seed);
        for _ in 0..60 {
            step(&mut wb, &mut rng);
        }
        let mut had = open_ids(&wb);
        for w in wb.windows() {
            let closed = wb.keep_layout(w).unwrap().closed;
            had.extend(closed.iter().map(|t| t.id));
        }
        let mut new = restarted(&wb);
        let w = new.windows()[0];
        let r = file("/p/not-there-before.txt");
        let (_, t) = new.open(w, r, How::Pin, OpenOpts::default(), U).unwrap();
        assert!(!had.contains(&t.unwrap()), "seed {seed}: {t:?} was used");
    }
}

#[test]
fn a_reopened_tab_is_the_same_tab_also_after_a_restart() {
    let (mut wb, w) = wb_1920();
    let t = open(&mut wb, w, file("/p/a.txt"), How::Pin);
    open(&mut wb, w, file("/p/b.txt"), How::Pin);
    let named = TabFields {
        title: Some("notes".into()),
        ..TabFields::default()
    };
    wb.update_tab(t, named).unwrap();
    wb.close(t, U).unwrap();
    let mut new = restarted(&wb);
    new.reopen_closed(w, U).unwrap();
    let kept = new.keep_layout(w).unwrap();
    let tab = kept.tabs().into_iter().find(|x| x.id == t).cloned();
    let tab = tab.expect("the tab has its id again");
    assert_eq!((tab.r, tab.title.as_str()), (file("/p/a.txt"), "notes"));
    assert_eq!(kept.closed, Vec::new());
}

#[test]
fn an_undone_layout_does_not_leave_its_tab_closed_too() {
    let (mut wb, w) = wb_1920();
    let a = open(&mut wb, w, file("/p/a.txt"), How::Pin);
    open(&mut wb, w, file("/p/b.txt"), How::Pin);
    wb.split(ag(&wb, w), Side::Right, U).unwrap();
    wb.close(a, U).unwrap();
    wb.restore_previous_layout(w, U).unwrap();
    let kept = wb.keep_layout(w).unwrap();
    assert!(kept.tabs().iter().any(|t| t.id == a), "{kept:?}");
    assert!(kept.closed.iter().all(|t| t.id != a), "{kept:?}");
}

#[test]
fn a_window_takes_the_layout_of_another_project() {
    let (mut wb, w) = wb_1920();
    open(&mut wb, w, file("/a/one.txt"), How::Pin);
    let first = wb.keep_layout(w).unwrap();
    // with nothing kept: as a new window
    wb.put_layout(w, None).unwrap();
    assert_eq!(center_refs(&wb, w), Vec::<Ref>::new());
    assert_eq!(wb.keep_layout(w).unwrap().closed, Vec::new());
    open(&mut wb, w, file("/b/two.txt"), How::Pin);
    wb.put_layout(w, Some(&first)).unwrap();
    check_rules(&wb).unwrap();
    assert_eq!(wb.keep_layout(w).unwrap(), first);
}

#[test]
fn a_panel_and_a_place_that_are_gone_become_the_first_ones() {
    let (mut wb, w) = wb_1920();
    let mut kept = wb.keep_layout(w).unwrap();
    kept.arrangement.right_tab = "of-an-old-extension".into();
    kept.arrangement.left_place = Some("gone".into());
    wb.put_layout(w, Some(&kept)).unwrap();
    let win = wb.window(w).unwrap();
    assert_eq!(win.right.tab, "detail");
    assert_eq!(win.left.place.as_deref(), Some("files"));
}

#[test]
fn a_tree_that_cannot_be_made_changes_nothing() {
    let (mut wb, w) = wb_1920();
    open(&mut wb, w, file("/p/a.txt"), How::Pin);
    let before = wb.keep_layout(w).unwrap();
    let mut bad = before.clone();
    bad.arrangement.tree = SnapNode::Split {
        axis: Axis::Row,
        children: Vec::new(),
        weights: Vec::new(),
    };
    assert!(wb.put_layout(w, Some(&bad)).is_err());
    assert_eq!(wb.keep_layout(w).unwrap(), before);
}
