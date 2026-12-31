//! Where a menu stands (logical px of its window). Pure.

use kvardi::Lp;
use mynd::LpRect;

/// The room between the pointer and the menu, and between the menu and the window's edge.
const GAP: f32 = 2.0;
const EDGE: f32 = 8.0;
/// A menu that the keys open: the room under its row, and how far it stands to the right of the start of the row.
const UNDER: f32 = 6.0;
const IN: f32 = 28.0;
/// How far the pointer moves from its press before the release runs a row: the height of a row.
pub(super) const MOVED: f32 = 26.0;

/// What a menu is opened at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum At {
    /// Beside the pointer.
    Pointer((Lp, Lp)),
    /// Under the row, the button or the cursor that has the keys.
    Row(LpRect),
    /// The same with the start of the menu under the start of the thing.
    Thing(LpRect),
    /// Over the thing, with its start over the start of the thing; under it where there is no room.
    Over(LpRect),
}

fn rect(x: f32, y: f32, (w, h): (f32, f32)) -> LpRect {
    LpRect::new(Lp(x), Lp(y), Lp(w), Lp(h))
}

/// The place of a menu that is SIZE at AT in a window that is WINDOW. REDS are the rows that delete something for good, each
/// from its top to its end in the menu. One that is too high for the window is as high as the window and scrolls.
pub(super) fn place(at: At, size: (f32, f32), window: (f32, f32), reds: &[(f32, f32)]) -> LpRect {
    let most = |of: f32| (of - 2.0 * EDGE).max(1.0);
    let size = (size.0.min(most(window.0)), size.1.min(most(window.1)));
    let last = (window.0 - EDGE - size.0, window.1 - EDGE - size.1);
    let into = |x: f32, y: f32| (x.clamp(EDGE, last.0), y.clamp(EDGE, last.1));
    let (px, py) = match at {
        At::Pointer((x, y)) => (x.0, y.0),
        At::Over(r) => {
            let over = r.y.0 - UNDER - size.1;
            let y = if over < EDGE {
                r.y.0 + r.h.0 + UNDER
            } else {
                over
            };
            let (x, y) = into(r.x.0, y);
            return rect(x, y, size);
        }
        At::Row(r) | At::Thing(r) => {
            let x = match at {
                At::Row(_) => r.x.0 + IN,
                _ => r.x.0,
            };
            let below = r.y.0 + r.h.0 + UNDER;
            let over = r.y.0 - UNDER - size.1;
            let y = if below <= last.1 || over < EDGE {
                below
            } else {
                over
            };
            let (x, y) = into(x, y);
            return rect(x, y, size);
        }
    };
    let (right, left) = (px + GAP, px - GAP - size.0);
    let (below, over) = (py + GAP, py - GAP - size.1);
    let fits = |x: f32, y: f32| into(x, y) == (x, y);
    let beside = [(right, below), (left, below), (right, over), (left, over)];
    if let Some((x, y)) = beside.into_iter().find(|(x, y)| fits(*x, *y)) {
        return rect(x, y, size);
    }
    // it lies over the pointer: at the nearest place where no row that deletes for good is within a slip of the hand
    let (x, y) = into(right, below);
    let over_x = x - MOVED < px && px < x + size.0 + MOVED;
    let safe = |y: f32| {
        !over_x
            || reds
                .iter()
                .all(|(from, to)| py < y + from - MOVED || y + to + MOVED < py)
    };
    let steps = (last.1 - EDGE).max(0.0) as i32;
    let near = (0..=steps).flat_map(|d| [y - d as f32, y + d as f32]);
    let mut near = near.filter(|y| *y >= EDGE && *y <= last.1);
    rect(x, near.find(|y| safe(*y)).unwrap_or(y), size)
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    const SIZE: (f32, f32) = (240.0, 276.0);

    fn at(x: f32, y: f32, window: (f32, f32)) -> (f32, f32) {
        let r = place(At::Pointer((Lp(x), Lp(y))), SIZE, window, &[]);
        (r.x.0, r.y.0)
    }

    /// Proves: the menu takes the first free one of the four places beside the pointer, 2 px from it.
    #[test]
    fn a_menu_stands_beside_the_pointer() {
        let window = (900.0, 600.0);
        assert_eq!(at(510.0, 302.0, window), (512.0, 304.0));
        assert_eq!(at(800.0, 302.0, window), (558.0, 304.0));
        assert_eq!(at(140.0, 500.0, window), (142.0, 222.0));
        assert_eq!(at(800.0, 500.0, window), (558.0, 222.0));
    }

    /// Proves: with no place beside the pointer the menu lies over it, inside the window, and the pointer is a row's
    /// height or more from each row that deletes for good.
    #[test]
    fn no_red_row_is_near_the_pointer() {
        let (size, window) = ((240.0, 300.0), (260.0, 420.0));
        let red = (265.0, 291.0);
        for y in 0..420 {
            let y = y as f32;
            let r = place(At::Pointer((Lp(130.0), Lp(y))), size, window, &[red]);
            assert!(r.y.0 >= EDGE && r.y.0 + r.h.0 <= 420.0 - EDGE, "{y}: {r:?}");
            let (from, to) = (r.y.0 + red.0, r.y.0 + red.1);
            assert!(y < from - 26.0 || y > to + 26.0, "{y}: {from}..{to}");
        }
    }

    /// Proves: a menu that is too high is as high as its window, less its edges.
    #[test]
    fn a_menu_is_not_higher_than_its_window() {
        let at = At::Pointer((Lp(50.0), Lp(50.0)));
        let r = place(at, (240.0, 900.0), (400.0, 300.0), &[]);
        assert_eq!((r.y.0, r.h.0), (8.0, 284.0));
    }

    /// Proves: the keys' menu stands under its row, and over it when there is no room under it.
    #[test]
    fn the_keys_menu_stands_at_its_row() {
        let row = |y: f32| At::Row(rect(12.0, y, (236.0, 26.0)));
        let of = |y: f32| place(row(y), SIZE, (900.0, 500.0), &[]);
        assert_eq!((of(178.0).x.0, of(178.0).y.0), (40.0, 210.0));
        assert_eq!(of(400.0).y.0, 400.0 - 6.0 - SIZE.1);
    }
}
