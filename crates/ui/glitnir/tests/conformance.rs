//! The lists-views standard (docs/develop/standards/lists-views.md): a drawing primitive is built here, in the list and
//! view layer, and reaches pixels through its compositor. Outside it, `prim-outside-owner` rejects a `Prim` built by
//! hand (xtask's `prim_outside_owner_fails_the_scan`).

use glitnir::atlas::Atlases;
use glitnir::geom::Rect;
use glitnir::prim::{Prim, Target, compose};
use kvardi::Px;

const W: i32 = 16;
const H: i32 = 8;
const BG: u32 = 0xff20_2020;
const FILL: u32 = 0xff40_8040;

#[test]
fn a_primitive_built_by_the_owner_reaches_the_pixels() {
    let mut px = vec![BG; (W * H) as usize];
    let quad = Prim::Quad {
        id: 1,
        rect: Rect::new(Px(2), Px(2), Px(4), Px(4)),
        radius: 0.0,
        fill: FILL,
    };
    let all = Rect::new(Px(0), Px(0), Px(W), Px(H));
    let mut t = Target {
        px: &mut px,
        w: W,
        h: H,
        stride: W as usize,
        origin: (0, 0),
    };
    compose(&[quad], &mut Atlases::default(), all, &mut t);
    assert_eq!(px[(3 * W + 3) as usize], FILL, "inside the quad");
    assert_eq!(px[(7 * W + 10) as usize], BG, "outside it");
}
