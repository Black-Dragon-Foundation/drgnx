//! Pending damage: what changed on a picture since its damage was last taken.
//!
//! The caller reports the rectangles its drawing touched (device pixels), whole-picture damage and scrolls.
//! Whole-picture damage is kept as [`ALL`], which the reader clips to the picture (the damage does not know its size).
//! A rectangle that an earlier one already contains adds nothing, and a new rectangle drops the ones it contains, so a
//! picture cleared whole reads back as one rectangle.

use crate::geom::Rect;
use crate::region::Region;
use kvardi::Px;

/// Whole-picture damage: contains every rectangle a picture can have.
pub const ALL: Rect = Rect::new(Px(0), Px(0), Px(i32::MAX), Px(i32::MAX));

/// The pending damage of one picture, and the last damage taken (borrowed by the caller until the next take).
#[derive(Debug, Default)]
pub struct Damage {
    region: Region,
    taken: Vec<Rect>,
}

fn contains(outer: &Rect, inner: &Rect) -> bool {
    !outer.is_empty()
        && inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x as i64 + inner.w as i64 <= outer.x as i64 + outer.w as i64
        && inner.y as i64 + inner.h as i64 <= outer.y as i64 + outer.h as i64
}

impl Damage {
    /// Add `r`; an empty rectangle, or one the damage already contains, adds nothing.
    pub fn add(&mut self, r: Rect) {
        if r.is_empty() || self.region.iter().any(|x| contains(x, &r)) {
            return;
        }
        if self.region.iter().any(|x| contains(&r, x)) {
            let keep: Vec<Rect> = self
                .region
                .iter()
                .filter(|x| !contains(&r, x))
                .copied()
                .collect();
            self.rebuild(keep);
        }
        let full = self.region.iter().count() >= crate::region::MAX_RECTS;
        self.region.add(r);
        if full {
            // The region merged two rectangles into their bounding box, which may hold others.
            let mut keep: Vec<Rect> = Vec::new();
            for a in self.region.iter() {
                if keep.iter().any(|k| contains(k, a)) {
                    continue;
                }
                keep.retain(|k| !contains(a, k));
                keep.push(*a);
            }
            self.rebuild(keep);
        }
    }

    fn rebuild(&mut self, rects: Vec<Rect>) {
        self.region = Region::new();
        for k in rects {
            self.region.add(k);
        }
    }

    /// A scroll of `area`'s pixels; `exposed` is the part the scroll left stale. Without a picture to move, the whole
    /// area changed on screen.
    pub fn scroll(&mut self, area: Rect, exposed: Rect) {
        self.add(area);
        self.add(exposed);
    }

    /// Move the pending damage out (the picture then has none) and return it.
    pub fn take(&mut self) -> &[Rect] {
        self.taken.clear();
        self.taken.extend(self.region.iter().copied());
        self.region = Region::new();
        &self.taken
    }

    pub fn is_empty(&self) -> bool {
        self.region.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::XorShift;
    use kvardi::Px;

    const N: i32 = 64;

    fn rand_rect(g: &mut XorShift) -> Rect {
        Rect::new(
            Px(g.below(N as u32 + 8) as i32 - 4),
            Px(g.below(N as u32 + 8) as i32 - 4),
            Px(g.below(24) as i32 - 3),
            Px(g.below(24) as i32 - 3),
        )
    }

    #[test]
    fn damage_covers_every_added_pixel() {
        for seed in 1..=500u64 {
            let mut g = XorShift::new(seed);
            let mut d = Damage::default();
            let mut added = Vec::new();
            for _ in 0..g.below(80) {
                let r = rand_rect(&mut g);
                if g.below(10) == 0 {
                    let e = rand_rect(&mut g);
                    d.scroll(r, e);
                    added.push(e);
                } else {
                    d.add(r);
                }
                added.push(r);
            }
            let out = d.take().to_vec();
            assert!(out.len() <= crate::region::MAX_RECTS, "seed {seed}");
            for r in &added {
                for y in r.y..r.y + r.h.max(0) {
                    for x in r.x..r.x + r.w.max(0) {
                        assert!(
                            out.iter().any(|o| o.contains(Px(x), Px(y))),
                            "seed {seed}: pixel {x},{y} lost"
                        );
                    }
                }
            }
            // no rectangle taken lies inside another one
            for (i, a) in out.iter().enumerate() {
                for (j, b) in out.iter().enumerate() {
                    assert!(i == j || !contains(a, b), "seed {seed}: {b:?} inside {a:?}");
                }
            }
        }
    }

    #[test]
    fn whole_frame_damage_absorbs_the_rest() {
        let mut d = Damage::default();
        d.add(Rect::new(Px(5), Px(5), Px(10), Px(10)));
        d.add(ALL);
        d.add(Rect::new(Px(100), Px(200), Px(30), Px(4)));
        assert_eq!(d.take(), &[ALL]);
    }

    #[test]
    fn a_frame_cleared_whole_reads_back_as_one_rect() {
        let mut d = Damage::default();
        d.add(Rect::new(Px(0), Px(0), Px(800), Px(600)));
        for y in 0..30 {
            d.add(Rect::new(Px(8), Px(y * 20), Px(600), Px(20)));
        }
        assert_eq!(d.take(), &[Rect::new(Px(0), Px(0), Px(800), Px(600))]);
    }

    #[test]
    fn take_empties_the_damage() {
        let mut d = Damage::default();
        d.add(Rect::new(Px(1), Px(2), Px(3), Px(4)));
        d.add(Rect::new(Px(0), Px(0), Px(0), Px(9)));
        assert!(!d.is_empty());
        assert_eq!(d.take(), &[Rect::new(Px(1), Px(2), Px(3), Px(4))]);
        assert!(d.is_empty());
        assert!(d.take().is_empty());
    }

    #[test]
    fn scroll_damages_the_area_and_the_exposed_strip() {
        let mut d = Damage::default();
        d.scroll(
            Rect::new(Px(0), Px(20), Px(400), Px(300)),
            Rect::new(Px(0), Px(280), Px(400), Px(40)),
        );
        let out = d.take().to_vec();
        assert!(out.contains(&Rect::new(Px(0), Px(20), Px(400), Px(300))));
        assert!(
            out.iter()
                .any(|o| o.contains(Px(0), Px(319)) && o.contains(Px(399), Px(300)))
        );
    }
}
