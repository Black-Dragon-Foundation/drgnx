//! Where a picture is cut into bands, and how many threads it is worth.
//!
//! The cost of each row of the target is estimated from counts, and the cuts give each band about the same cost. So the
//! rows of a jump with much text are cut finer than those that are only copied. Near the place that a cut should have, it
//! goes where it passes through the fewest items: between two lines of text most of the time.

use super::{Painters, Picture};
use crate::geom::Rect;
use crate::prim::Prim;

/// Bands for each thread. A thread that is slow, or that comes late, holds one of them only, and the others paint the rest.
const PER_THREAD: usize = 6;

/// What a glyph costs beside a pixel that is filled.
const GLYPH: u64 = 800;

/// What a pixel of a soft shadow, a path or an icon costs beside a pixel that is filled.
const SHADED: u64 = 4;

/// The threads for PICTURE in a target of H rows, and the rows below which its bands end (the last one is H).
pub(super) fn cut(picture: &Picture<'_>, h: i32, painters: &Painters) -> (usize, Vec<i32>) {
    let mut rows = Rows::new(h);
    if let Some((_, parts)) = &picture.source {
        for r in parts.moved.iter().map(|(r, _)| r).chain(&parts.owed) {
            rows.add(*r, r.area());
        }
    }
    for piece in &picture.pieces {
        if piece.ground {
            rows.add(piece.part, piece.part.area());
        }
        for (l, items) in &piece.lists {
            for i in items {
                rows.add(i.area, cost(&l.prims[i.at], i.area));
                rows.item(i.area);
            }
        }
    }
    rows.cut(painters)
}

/// What P costs in AREA, in filled pixels.
fn cost(p: &Prim, area: Rect) -> u64 {
    match p {
        Prim::Text { run, .. } => {
            // a long line is cut by the damage: only the glyphs that show count
            let all = run.glyphs.len() as u64;
            let wide = u64::from(run.width().max(1).unsigned_abs());
            GLYPH * (all * area.w as u64).div_ceil(wide).min(all)
        }
        Prim::Shadow { .. } | Prim::Sprite { .. } | Prim::Path { .. } => SHADED * area.area(),
        _ => area.area(),
    }
}

/// The rows of a target. Each list holds the difference of a row from the one above it.
struct Rows {
    cost: Vec<i64>,
    /// The items that a cut above the row goes through.
    through: Vec<i64>,
}

impl Rows {
    fn new(h: i32) -> Rows {
        let n = h.max(0) as usize + 1;
        Rows {
            cost: vec![0; n],
            through: vec![0; n],
        }
    }

    /// All of R (rows of the target, not empty) costs COST.
    fn add(&mut self, r: Rect, cost: u64) {
        let each = (cost / r.h as u64) as i64;
        self.cost[r.y as usize] += each;
        self.cost[(r.y + r.h) as usize] -= each;
    }

    /// There is an item in R.
    fn item(&mut self, r: Rect) {
        self.through[r.y as usize + 1] += 1;
        self.through[(r.y + r.h) as usize] -= 1;
    }

    fn cut(mut self, painters: &Painters) -> (usize, Vec<i32>) {
        let h = self.cost.len() - 1;
        sum_up(&mut self.through);
        // the cost of each row, and then of all rows above it
        sum_up(&mut self.cost);
        let mut all = 0;
        for c in &mut self.cost {
            all += std::mem::replace(c, all);
        }
        let above = &self.cost;
        let threads = (all as u64 / painters.share).clamp(1, painters.most as u64) as usize;
        let mut ends = Vec::new();
        if threads > 1 {
            let bands = (threads * PER_THREAD).min(h) as i64;
            let near = all / bands / 3;
            let mut last = 0;
            for n in 1..bands {
                let want = (i128::from(all) * i128::from(n) / i128::from(bands)) as i64;
                let from = above.partition_point(|a| *a < want - near).max(last + 1);
                let to = above.partition_point(|a| *a <= want + near).min(h);
                let best = (from..to).min_by_key(|y| (self.through[*y], above[*y].abs_diff(want)));
                // a row that costs more than a band has no cut near the right place: the next one is taken
                if let Some(y) = best.or((from < h).then_some(from)) {
                    ends.push(y as i32);
                    last = y;
                }
            }
        }
        ends.push(h as i32);
        (threads, ends)
    }
}

/// Each value becomes the sum of those up to it.
fn sum_up(of: &mut [i64]) {
    let mut sum = 0;
    for v in of {
        sum += *v;
        *v = sum;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvardi::Px;

    fn rect(y: i32, h: i32) -> Rect {
        Rect::new(Px(0), Px(y), Px(100), Px(h))
    }

    /// Lines of text of 20 rows, 40 of them, each worth the same.
    fn lines(painters: &Painters) -> (usize, Vec<i32>) {
        let mut rows = Rows::new(900);
        for n in 0..40 {
            let line = rect(30 + 20 * n, 20);
            rows.add(line, 20 * GLYPH);
            rows.item(line);
        }
        rows.cut(painters)
    }

    #[test]
    fn a_cut_goes_between_two_lines() {
        let (threads, ends) = lines(&Painters::exactly(3));
        assert_eq!(threads, 3);
        assert!((12..=18).contains(&ends.len()), "{ends:?}");
        let (last, cuts) = ends.split_last().unwrap();
        assert_eq!(*last, 900);
        assert!(cuts.iter().all(|y| (y - 30) % 20 == 0), "{cuts:?}");
        assert!(ends.is_sorted_by(|a, b| a < b), "{ends:?}");
    }

    #[test]
    fn small_work_is_one_band_of_one_thread() {
        assert_eq!(lines(&Painters::up_to(4)), (1, vec![900]));
        assert_eq!(
            Rows::new(50).cut(&Painters::exactly(4)),
            (1, vec![50]),
            "nothing to write"
        );
    }

    /// A picture never takes more than half of the cores.
    #[test]
    fn a_small_machine_keeps_half_of_its_cores() {
        let most = [1, 2, 3, 4, 6, 8, 32].map(|cores| Painters::for_cores(cores).most);
        assert_eq!(most, [1, 1, 1, 2, 3, 4, 4]);
    }

    #[test]
    fn each_thread_is_worth_its_share() {
        let threads = |cost| {
            let mut rows = Rows::new(1000);
            rows.add(rect(0, 1000), cost);
            rows.cut(&Painters::up_to(4)).0
        };
        let share = super::super::SHARE + 1000;
        assert_eq!([1, 2, 3, 4, 9].map(|n| threads(n * share)), [1, 2, 3, 4, 4]);
        assert_eq!(threads(2 * share - 10_000), 1);
    }
}
