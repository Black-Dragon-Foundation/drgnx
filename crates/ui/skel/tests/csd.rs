//! Client-side decoration geometry (`skel::csd`): the resize bands and their cursors at scale 1 and 2.
//! test-pattern: table rows of (point, edges grabbed) on a surface.

use kvardi::Scale;
use skel::csd::{Csd, cursor};
use skel::resize::{BOTTOM, LEFT, RIGHT, TOP};

fn csd(output: f32) -> Csd {
    Csd::new(&Scale {
        output,
        ..Scale::default()
    })
}

#[test]
fn resize_margins_hit_at_s1_and_s2() {
    // (output scale, surface, point, the edges grabbed): the shadow is 8 lp, the band inside the content 4 lp
    type Row = (f32, (i32, i32), (f64, f64), Option<u8>);
    let rows: [Row; 12] = [
        (1.0, (1000, 800), (4.0, 400.0), Some(LEFT)),
        (1.0, (1000, 800), (11.0, 400.0), Some(LEFT)),
        (1.0, (1000, 800), (12.0, 400.0), None),
        (1.0, (1000, 800), (500.0, 4.0), Some(TOP)),
        (1.0, (1000, 800), (500.0, 796.0), Some(BOTTOM)),
        (1.0, (1000, 800), (996.0, 400.0), Some(RIGHT)),
        (1.0, (1000, 800), (500.0, 400.0), None),
        (2.0, (2000, 1600), (23.0, 800.0), Some(LEFT)),
        (2.0, (2000, 1600), (24.0, 800.0), None),
        (2.0, (2000, 1600), (1000.0, 8.0), Some(TOP)),
        (2.0, (2000, 1600), (1000.0, 23.0), Some(TOP)),
        (2.0, (2000, 1600), (1000.0, 24.0), None),
    ];
    for (output, surface, p, want) in rows {
        assert_eq!(
            csd(output).hit(surface, p),
            want,
            "{output} {surface:?} {p:?}"
        );
    }
    // a point outside the surface grabs nothing
    assert_eq!(csd(1.0).hit((1000, 800), (-1.0, 400.0)), None);
    assert_eq!(csd(1.0).hit((1000, 800), (1000.0, 400.0)), None);
}

#[test]
fn corners_grab_two_edges() {
    let c = csd(1.0);
    let s = (1000, 800);
    assert_eq!(c.hit(s, (2.0, 2.0)), Some(LEFT | TOP));
    assert_eq!(
        c.hit(s, (11.0, 8.0 + 10.0)),
        Some(LEFT | TOP),
        "near the corner along the edge"
    );
    assert_eq!(c.hit(s, (11.0, 8.0 + 16.0)), Some(LEFT), "past the corner");
    assert_eq!(c.hit(s, (997.0, 797.0)), Some(RIGHT | BOTTOM));
    assert_eq!(c.hit(s, (990.0, 2.0)), Some(RIGHT | TOP));
    assert_eq!(c.hit(s, (3.0, 790.0)), Some(LEFT | BOTTOM));
    // at 2 the corner is as large to the eye: 32 px
    let c2 = csd(2.0);
    assert_eq!(c2.hit((2000, 1600), (23.0, 16.0 + 30.0)), Some(LEFT | TOP));
    assert_eq!(c2.hit((2000, 1600), (23.0, 16.0 + 32.0)), Some(LEFT));
}

#[test]
fn csd_cursors_follow_the_margins() {
    let c = csd(1.0);
    let s = (1000, 800);
    let rows = [
        ((4.0, 400.0), "w-resize"),
        ((996.0, 400.0), "e-resize"),
        ((500.0, 4.0), "n-resize"),
        ((500.0, 796.0), "s-resize"),
        ((2.0, 2.0), "nw-resize"),
        ((997.0, 2.0), "ne-resize"),
        ((3.0, 797.0), "sw-resize"),
        ((997.0, 797.0), "se-resize"),
        ((500.0, 400.0), "default"),
    ];
    for (p, name) in rows {
        assert_eq!(cursor(c.hit(s, p)), name, "{p:?}");
    }
}

#[test]
fn the_content_sits_inside_the_shadow_margin() {
    let c = csd(2.0);
    assert_eq!(c.offsets(), (16, 16, 16, 16));
    let r = c.layout((2000, 1600));
    assert_eq!((r.x, r.y, r.w, r.h), (16, 16, 1968, 1568));
}
