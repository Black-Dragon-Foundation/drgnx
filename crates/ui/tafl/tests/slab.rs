//! Slabs are freed whole: an instance made and dropped again and again leaves no cell behind.

use crate::common;

use tafl::{Origin, Stage};

/// 200 cycles of a slab with states and formulas that read each other, one named state written in each: the engine's cell
/// count after the cycles is the count before them (a replaced centre tree and a rebuilt presentation each make a slab
/// and drop one, so a leak here is a leak per resize).
#[test]
fn the_cells_stay_flat_over_slab_cycles() {
    let (_sb, mut e) = common::engine();
    let before = e.stats().cells;
    for n in 0..200u32 {
        let s = e.slab(common::key("tree", &[n % 3]));
        let a = e.state(s, n);
        let b = e.formula(s, Stage::Formula, move |r| a.get(r) + 1);
        let c = e.formula(s, Stage::Formula, move |r| b.get(r) * 2);
        e.write(Origin::User, |w| a.set(w, n + 10));
        assert_eq!(e.pull(c), (n + 11) * 2);
        assert!(e.stats().cells > before, "the slab holds its cells");
        e.drop_slab(s);
        assert_eq!(e.stats().cells, before, "cycle {n} left cells behind");
    }
}

/// A dropped slab's index is made again: the cycles do not grow the engine's slab table either (a cell made after the
/// cycles still works).
#[test]
fn a_slab_made_after_many_drops_works() {
    let (_sb, mut e) = common::engine();
    for n in 0..50u32 {
        let s = e.slab(common::key("x", &[]));
        e.state(s, n);
        e.drop_slab(s);
    }
    let s = e.slab(common::key("y", &[]));
    let a = e.state(s, 7u32);
    assert_eq!(e.peek(a), 7);
}
