//! The one rule for the 2–3 buffers of a window: which of them the next picture is drawn into, how old its pixels are, and
//! which of them it lacks. It knows no platform: [`crate::pool`] uses it for the shared memory of Wayland, and the macOS
//! shell for its IOSurfaces.
//!
//! **Ages and what a slot owes.**  A slot's age counts the commits since its pixels were the window's: the newest
//! committed slot is 1, the one before it 2, and 0 means that its pixels are not known (a new slot, or one whose picture was
//! dropped).  A slot lacks the damage of every commit made since it was drawn, which it keeps as it goes (a bounded number
//! of rectangles, past which their bounding box).  So a slot that the pick leaves out for many commits (typing alternates the
//! other two) gets what changed meanwhile, not the whole surface.
//!
//! **The pick.**  The newest slot is on screen, and the next picture is made from it, so it is not drawn into while there is
//! any other way.  Among the others that nobody holds: the youngest known one, else one of unknown pixels, else a new slot
//! while there are fewer than [`Rules::size`].  When every other slot is held, [`Rules`] says what the platform does.

use crate::geom::Rect;
use kvardi::Px;

/// How many rectangles a slot keeps of what it owes; past it, their bounding box.
pub const OWED_RECTS: usize = 32;

/// What a platform may do when no slot is free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    /// The most slots there are.
    pub size: usize,
    /// The oldest slot that is still held may be drawn into: the window server takes its own copy in the end, and the
    /// caller waits for a time first.
    pub into_held: bool,
    /// The newest slot may be drawn into when it is the only one there may be.
    pub into_newest: bool,
}

/// What must be copied into a slot before it is committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fill {
    /// The whole surface.
    All,
    /// These rectangles, which do not overlap, inside the surface.
    Rects(Vec<Rect>),
}

impl Fill {
    /// The bytes the copy moves for a `w` x `h` surface of 4-byte pixels.
    pub fn bytes(&self, w: i32, h: i32) -> u64 {
        match self {
            Fill::All => Rect::new(Px(0), Px(0), Px(w), Px(h)).area() * 4,
            Fill::Rects(r) => r.iter().map(|r| r.area() * 4).sum(),
        }
    }
}

/// [`Slots::pick`]'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    /// The slot to draw into; equal to the slot count when a new one must be made.
    pub slot: usize,
    /// Every slot that may be drawn into was held: this one is reused all the same.
    pub busy: bool,
}

/// What is known of a slot's pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Known {
    /// The commits since they were the window's, itself included.
    age: u32,
    /// The damage of the commits since, newest first, not overlapping.
    owed: Vec<Rect>,
}

/// One window's slots.
#[derive(Debug)]
pub struct Slots {
    rules: Rules,
    /// Each slot's pixels; `None`: nothing is known of them.
    known: Vec<Option<Known>>,
    newest: Option<usize>,
}

/// `rects` clipped to `w` x `h` and cut so that none overlaps another (no pixel is copied twice).
pub fn disjoint(rects: &[Rect], w: i32, h: i32) -> Vec<Rect> {
    let all = Rect::new(Px(0), Px(0), Px(w), Px(h));
    crate::geom::disjoint(rects.iter().map(|r| r.intersect(&all)))
}

impl Slots {
    /// No slots yet, and at most as many as RULES say.
    pub fn new(rules: Rules) -> Slots {
        Slots {
            rules,
            known: Vec::new(),
            newest: None,
        }
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    /// 0: the slot's pixels are not known.
    pub fn age(&self, slot: usize) -> u32 {
        self.known(slot).map_or(0, |k| k.age)
    }

    fn known(&self, slot: usize) -> Option<&Known> {
        self.known.get(slot)?.as_ref()
    }

    /// The slot that was committed last.
    pub fn newest(&self) -> Option<usize> {
        self.newest
    }

    /// A new slot, whose pixels are not known, at the end.
    pub fn add(&mut self) {
        self.known.push(None);
    }

    /// `slot` goes; the ones after it move down by one.
    pub fn remove(&mut self, slot: usize) {
        self.known.remove(slot);
        self.newest = match self.newest {
            Some(n) if n == slot => None,
            Some(n) if n > slot => Some(n - 1),
            n => n,
        };
    }

    /// The pixels of `slot` are not known any more: somebody wrote into it, and no commit followed.
    pub fn forget(&mut self, slot: usize) {
        self.known[slot] = None;
        if self.newest == Some(slot) {
            self.newest = None;
        }
    }

    /// Every slot goes (the window's size changed: the surfaces are made again).
    pub fn clear(&mut self) {
        self.known.clear();
        self.newest = None;
    }

    /// The slot the next commit draws into; `held` says whether somebody holds slot `i`. `None`: none may be drawn into.
    pub fn pick(&self, held: impl Fn(usize) -> bool) -> Option<Pick> {
        let free = |slot| Some(Pick { slot, busy: false });
        let others = || (0..self.len()).filter(|&i| Some(i) != self.newest);
        let youngest = others()
            .filter(|&i| !held(i))
            .min_by_key(|&i| match self.age(i) {
                0 => u32::MAX,
                a => a,
            });
        if let Some(i) = youngest {
            return free(i);
        }
        if self.len() < self.rules.size {
            return free(self.len());
        }
        // every other slot is held (or there is none): the oldest, or the newest when it is alone
        let oldest = others().max_by_key(|&i| match self.age(i) {
            0 => u32::MAX,
            a => a,
        });
        match (oldest, self.newest) {
            (Some(slot), _) => self.rules.into_held.then_some(Pick { slot, busy: true }),
            (None, Some(slot)) if self.rules.into_newest => Some(Pick {
                slot,
                busy: held(slot),
            }),
            _ => None,
        }
    }

    /// What must be copied into `slot` for a commit whose own damage is `damage` (clipped to `w` x `h`; a rectangle
    /// that covers the surface makes it all).  A new slot (`slot` = the slot count) is copied whole.
    pub fn fill(&self, slot: usize, damage: &[Rect], w: i32, h: i32) -> Fill {
        let Some(owed) = self.owed(slot) else {
            return Fill::All;
        };
        let mut rects = owed.to_vec();
        rects.extend_from_slice(damage);
        let out = disjoint(&rects, w, h);
        let area: u64 = out.iter().map(Rect::area).sum();
        if area >= Rect::new(Px(0), Px(0), Px(w), Px(h)).area() {
            Fill::All
        } else {
            Fill::Rects(out)
        }
    }

    /// `slot` (or a new one, at the slot count) was committed with `damage`: it is the newest now, and every other known
    /// slot owes the damage.  True when it already was the newest, so the layer's contents must be set to nil before they
    /// are set to it again.
    pub fn commit(&mut self, slot: usize, damage: &[Rect]) -> bool {
        if slot >= self.known.len() {
            self.known.resize(slot + 1, None);
        }
        let same = self.newest == Some(slot);
        for (_, k) in self
            .known
            .iter_mut()
            .enumerate()
            .filter(|(i, _)| *i != slot)
        {
            if let Some(k) = k {
                k.age = k.age.saturating_add(1);
                owe(&mut k.owed, damage);
            }
        }
        self.known[slot] = Some(Known {
            age: 1,
            owed: Vec::new(),
        });
        self.newest = Some(slot);
        same
    }

    /// What `slot` owes (`None`: its pixels are not known, or there is no such slot).
    pub fn owed(&self, slot: usize) -> Option<&[Rect]> {
        self.known(slot).map(|k| k.owed.as_slice())
    }
}

/// Add a commit's `damage` (inside the surface) to what a slot owes, newest first: cut so none overlaps, and past
/// [`OWED_RECTS`] rectangles their bounding box (it copies more, never less).
fn owe(owed: &mut Vec<Rect>, damage: &[Rect]) {
    if damage.is_empty() {
        return;
    }
    let mut all = damage.to_vec();
    all.append(owed);
    let bound = all.iter().fold(Rect::default(), |b, r| b.bounds(r));
    let all = disjoint(&all, bound.x + bound.w, bound.y + bound.h);
    *owed = if all.len() > OWED_RECTS {
        vec![bound]
    } else {
        all
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvardi::Px;

    const W: i32 = 100;
    const H: i32 = 50;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(Px(x), Px(y), Px(w), Px(h))
    }

    fn pk(slot: usize, busy: bool) -> Option<Pick> {
        Some(Pick { slot, busy })
    }

    /// SIZE slots, with the rules of a platform that copies its picture into them.
    fn copied(size: usize) -> Slots {
        Slots::new(Rules {
            size,
            into_held: true,
            into_newest: true,
        })
    }

    /// SIZE slots, with the rules of a platform that paints straight into them.
    fn painted(size: usize) -> Slots {
        Slots::new(Rules {
            size,
            into_held: false,
            into_newest: false,
        })
    }

    fn area(f: &Fill) -> u64 {
        f.bytes(W, H) / 4
    }

    /// Commit `damage` into whatever is picked with nothing held; the slot.
    fn step(s: &mut Slots, damage: &[Rect]) -> usize {
        let p = s.pick(|_| false).unwrap();
        s.commit(p.slot, damage);
        p.slot
    }

    #[test]
    fn a_new_slot_is_copied_whole() {
        let s = copied(3);
        assert_eq!(s.pick(|_| false), pk(0, false));
        assert_eq!(s.fill(0, &[r(0, 0, 1, 1)], W, H), Fill::All);
    }

    #[test]
    fn the_damage_union_over_ages_one_to_three() {
        // 3 slots, nothing held: 0 and 1 are made, then the youngest free one is reused
        let mut s = copied(3);
        let a = r(0, 0, 10, 10);
        let b = r(20, 0, 10, 10);
        let c = r(40, 0, 10, 10);
        let d = r(60, 0, 10, 10);
        assert_eq!(step(&mut s, &[a]), 0);
        assert_eq!(step(&mut s, &[b]), 1);
        // age 2 (slot 0 after slot 1): the latest commit's damage plus this one's
        assert_eq!(s.pick(|_| false), pk(0, false));
        assert_eq!(s.age(0), 2);
        assert_eq!(s.fill(0, &[c], W, H), Fill::Rects(vec![b, c]));
        // age 1 (the newest, alone): only this commit's damage
        let mut one = copied(1);
        step(&mut one, &[a]);
        assert_eq!(one.pick(|_| false), pk(0, false));
        assert_eq!(one.age(0), 1);
        assert_eq!(one.fill(0, &[d], W, H), Fill::Rects(vec![d]));
        // age 3: slot 0 waited two commits
        let mut s = copied(3);
        step(&mut s, &[a]); // 0
        step(&mut s, &[b]); // 1
        s.commit(2, &[c]);
        assert_eq!((s.age(0), s.age(1)), (3, 2));
        assert_eq!(s.pick(|i| i == 1), pk(0, false));
        assert_eq!(s.fill(0, &[d], W, H), Fill::Rects(vec![c, b, d]));
        assert_eq!(area(&s.fill(0, &[d], W, H)), 300);
    }

    #[test]
    fn overlapping_damage_is_copied_once() {
        let mut s = copied(2);
        step(&mut s, &[r(0, 0, 10, 10)]);
        step(&mut s, &[r(0, 0, 10, 10)]);
        let p = s.pick(|_| false).unwrap();
        assert_eq!(s.age(p.slot), 2);
        let f = s.fill(p.slot, &[r(5, 5, 10, 10)], W, H);
        assert_eq!(area(&f), 100 + 75);
    }

    #[test]
    fn damage_over_the_whole_surface_is_a_full_copy() {
        let mut s = copied(2);
        step(&mut s, &[r(0, 0, 1, 1)]);
        step(&mut s, &[r(0, 0, W, H)]);
        let p = s.pick(|_| false).unwrap();
        assert_eq!(s.fill(p.slot, &[], W, H), Fill::All);
        assert_eq!(s.fill(p.slot, &[r(-5, -5, 1000, 1000)], W, H), Fill::All);
    }

    #[test]
    fn the_oldest_is_reused_when_all_are_busy() {
        let mut s = copied(3);
        for i in 0..3 {
            s.commit(i, &[]); // slots 0, 1, 2; 2 newest, 0 oldest
        }
        assert_eq!(s.len(), 3);
        assert_eq!(s.pick(|_| true), pk(0, true));
        // a free one is preferred to the held ones, however old
        assert_eq!(s.pick(|i| i != 1), pk(1, false));
        // there are never more than the rules allow
        s.commit(0, &[]);
        assert_eq!(s.len(), 3);
    }

    /// A platform that paints straight into its slots waits: a held slot is on the screen, and the newest one is what the
    /// next picture is made from.
    #[test]
    fn no_held_slot_and_not_the_newest_is_painted() {
        let mut s = painted(3);
        for i in 0..3 {
            assert_eq!(s.pick(|_| true), pk(i, false), "a new one");
            s.commit(i, &[]);
        }
        assert_eq!(s.pick(|_| true), None);
        // the newest is free: it is still the source
        assert_eq!(s.pick(|i| i != 2), None);
        assert_eq!(s.pick(|i| i == 1), pk(0, false));
        let mut one = painted(1);
        one.commit(0, &[]);
        assert_eq!(one.pick(|_| false), None);
    }

    #[test]
    fn a_forgotten_slot_owes_everything_and_comes_last() {
        let mut s = painted(3);
        for i in 0..3 {
            s.commit(i, &[r(0, i as i32, 1, 1)]);
        }
        assert_eq!(s.pick(|_| false), pk(1, false), "the youngest");
        s.forget(1);
        assert_eq!((s.age(1), s.owed(1)), (0, None));
        assert_eq!(s.pick(|_| false), pk(0, false), "a known one first");
        assert_eq!(s.pick(|i| i == 0), pk(1, false));
        s.forget(2);
        assert_eq!(s.newest(), None);
    }

    #[test]
    fn a_slot_that_goes_moves_the_others_down() {
        let mut s = painted(3);
        for i in 0..3 {
            s.commit(i, &[]);
        }
        s.remove(0);
        assert_eq!((s.newest(), s.age(0), s.age(1)), (Some(1), 2, 1));
        s.remove(1);
        assert_eq!((s.newest(), s.len()), (None, 1));
    }

    #[test]
    fn a_held_newest_makes_a_new_slot_before_any_reuse() {
        let mut s = copied(2);
        step(&mut s, &[]);
        assert_eq!(s.pick(|_| true), pk(1, false));
    }

    #[test]
    fn same_surface_handling() {
        // the only slot is committed again: contents go to nil first
        let mut one = copied(1);
        assert!(!one.commit(0, &[]));
        assert_eq!(one.pick(|_| false), pk(0, false));
        assert!(one.commit(0, &[]));
        // held, it is still the only choice, counted busy
        assert_eq!(one.pick(|_| true), pk(0, true));
        // of 2, the newest is never picked
        let mut two = copied(2);
        for _ in 0..5 {
            let p = two.pick(|_| false).unwrap();
            assert_ne!(Some(p.slot), two.newest());
            assert!(!two.commit(p.slot, &[]));
        }
    }

    #[test]
    fn a_slot_left_out_for_many_commits_copies_only_their_damage() {
        // typing: slots 0 and 1 alternate (the youngest free one is picked) while 2 waits, then 0 and 1 are held
        let mut s = copied(3);
        step(&mut s, &[]); // 0
        step(&mut s, &[]); // 1
        s.commit(2, &[]);
        for k in 0..40 {
            let p = s.pick(|i| i == 2).unwrap();
            s.commit(p.slot, &[r(k, 0, 1, 1)]);
        }
        assert_eq!(s.pick(|i| i != 2), pk(2, false));
        // the 40 cells it missed and this commit's, not the whole surface
        let f = s.fill(2, &[r(0, 10, 1, 1)], W, H);
        assert_eq!(area(&f), 41);
    }

    #[test]
    fn a_slot_owing_the_whole_surface_is_copied_whole() {
        let mut s = copied(3);
        step(&mut s, &[]);
        step(&mut s, &[]);
        s.commit(2, &[]);
        for k in 0..H {
            let p = s.pick(|i| i == 2).unwrap();
            s.commit(p.slot, &[r(0, k, W, 1)]);
        }
        assert_eq!(s.fill(2, &[], W, H), Fill::All);
    }

    #[test]
    fn many_scattered_cells_owed_stay_bounded() {
        // what a slot owes is kept in a bounded number of rectangles: past it, their bounding box
        let mut s = copied(3);
        step(&mut s, &[]);
        step(&mut s, &[]);
        s.commit(2, &[]);
        for k in 0..400 {
            let p = s.pick(|i| i == 2).unwrap();
            s.commit(p.slot, &[r((k * 7) % W, (k * 3) % H, 1, 1)]);
        }
        assert!(s.owed(2).is_some_and(|o| o.len() <= OWED_RECTS));
        // all of it still covered
        let f = s.fill(2, &[], W, H);
        assert!(area(&f) >= 400);
    }

    #[test]
    fn scroll_carry_over_bytes_equal_the_scrolled_rows() {
        // a scroll of rows 10..40 by 5 in a 100-wide window damages the area it moved:
        // the next slot copies those rows and nothing else
        let mut s = copied(2);
        step(&mut s, &[r(0, 0, W, H)]);
        step(&mut s, &[]);
        let area_rows = r(0, 5, W, 35);
        let p = s.pick(|_| false).unwrap();
        assert_eq!(s.age(p.slot), 2);
        let f = s.fill(p.slot, &[area_rows], W, H);
        assert_eq!(f.bytes(W, H), 35 * W as u64 * 4);
        s.commit(p.slot, &[area_rows]);
        // and the slot after it carries the same rows over, no more
        let p = s.pick(|_| false).unwrap();
        assert_eq!(s.fill(p.slot, &[], W, H).bytes(W, H), 35 * W as u64 * 4);
    }

    #[test]
    fn clear_forgets_every_slot() {
        let mut s = copied(2);
        step(&mut s, &[]);
        s.clear();
        assert_eq!(s.len(), 0);
        assert_eq!(s.newest(), None);
        assert_eq!(s.pick(|_| false), pk(0, false));
    }
}
