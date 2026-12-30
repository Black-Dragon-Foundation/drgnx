//! The minimap's bars: marks through folds and wrap to display rows to pixels, one pixel at least, merged where they
//! touch, bounded by the height.
//!
//! test-pattern: pure (D) over a `vefr::Buffer` and a `skjal::View`; the bars are compared with the pixel arithmetic.

use kvardi::Lp;
use skjal::View;
use skra::DocId;
use skuggsja::minimap::{Mark, MarkLayer, bars};
use skuggsja::{DisplayCfg, DisplayMap};
use vefr::Buffer;

fn cfg() -> DisplayCfg {
    DisplayCfg {
        tab_width: 4,
        width: Lp(640.0),
        cell: Lp(8.0),
        last_empty: false,
        words: None,
        hang: false,
    }
}

fn lines(n: usize) -> Buffer {
    let mut t = String::new();
    for i in 0..n {
        t.push_str(&format!("line {i}\n"));
    }
    Buffer::from_bytes(t.as_bytes())
}

fn mark(layer: MarkLayer, from: usize, to: usize) -> Mark {
    Mark {
        layer,
        lines: from..to,
    }
}

#[test]
fn a_mark_maps_to_its_display_rows_through_wrap_and_folds() {
    let b = lines(100);
    let plain = DisplayMap::new(&b, &View::new(DocId(1)), cfg()).expect("map");
    let mut v = View::new(DocId(1));
    // from the end of line 10 to the end of line 20: lines 11 to 20 are hidden
    let from = b.line_chars(10).expect("line").end;
    let to = b.line_chars(20).expect("line").end;
    v.folds.fold(&b, from, to);
    let folded = DisplayMap::new(&b, &v, cfg()).expect("map");
    let marks = [mark(MarkLayer::Search, 30, 31)];
    let a = bars(&plain, &marks, 0..40, 800);
    let f = bars(&folded, &marks, 0..40, 800);
    assert_eq!(a.version, plain.version());
    assert_eq!(
        a.bars.first().map(|x| x.y),
        Some(240),
        "row 30 of 100 at 800 px"
    );
    assert_eq!(
        f.bars.first().map(|x| x.y),
        Some(177),
        "row 20 of 90 at 800 px"
    );
}

#[test]
fn every_mark_is_at_least_one_pixel_high() {
    let b = lines(1_000_000);
    let m = DisplayMap::new(&b, &View::new(DocId(1)), cfg()).expect("map");
    let r = bars(&m, &[mark(MarkLayer::Diff, 500_000, 500_001)], 0..40, 800);
    assert_eq!(r.bars.len(), 1);
    assert!(r.bars[0].h >= 1);
}

#[test]
fn marks_of_one_layer_that_touch_merge_into_one_bar() {
    let b = lines(100);
    let m = DisplayMap::new(&b, &View::new(DocId(1)), cfg()).expect("map");
    let touching = [
        mark(MarkLayer::Search, 10, 13),
        mark(MarkLayer::Search, 13, 16),
    ];
    let one = bars(&m, &touching, 0..40, 800);
    assert_eq!(one.bars.len(), 1);
    assert_eq!(
        (one.bars[0].y, one.bars[0].h),
        (80, 48),
        "lines 10 to 15 at 8 px a row"
    );
    // a gap keeps two bars; another layer never merges
    let apart = [
        mark(MarkLayer::Search, 10, 11),
        mark(MarkLayer::Search, 12, 13),
        mark(MarkLayer::Selection, 10, 11),
    ];
    let three = bars(&m, &apart, 0..40, 800);
    assert_eq!(three.bars.len(), 3);
    let layers: Vec<_> = three.bars.iter().map(|x| x.layer).collect();
    assert_eq!(
        layers,
        [MarkLayer::Search, MarkLayer::Search, MarkLayer::Selection],
        "in draw order: the last layer is on top"
    );
}

#[test]
fn the_bar_count_is_bounded_by_the_height_not_the_marks() {
    let b = lines(200_000);
    let m = DisplayMap::new(&b, &View::new(DocId(1)), cfg()).expect("map");
    let marks: Vec<Mark> = (0..100_000)
        .map(|i| mark(MarkLayer::Search, i * 2, i * 2 + 1))
        .collect();
    let r = bars(&m, &marks, 0..40, 800);
    assert!(!r.bars.is_empty());
    assert!(r.bars.len() <= 800, "{} bars", r.bars.len());
}

#[test]
fn the_viewport_covers_the_visible_rows() {
    let b = lines(100);
    let m = DisplayMap::new(&b, &View::new(DocId(1)), cfg()).expect("map");
    let r = bars(&m, &[mark(MarkLayer::Problems, 25, 26)], 20..40, 800);
    assert_eq!(r.viewport, (160, 160), "rows 20 to 40 of 100 at 800 px");
    let bar = r.bars[0];
    assert!(bar.y >= r.viewport.0 && bar.y + bar.h <= r.viewport.0 + r.viewport.1);
}
