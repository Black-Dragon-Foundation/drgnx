//! The buffers of a window that is painted straight into the compositor's memory ([`glitnir::pool`]), and the paint that
//! writes into them ([`glitnir::paint`]): who may write where, what an older buffer gets, and how each picture ends.
//! test-pattern: real pixels in plain memory; each picture is compared with one that is painted whole ([`Backing`]), and the
//! compositor is the test, which says when a buffer is released.

use glitnir::atlas::Atlases;
use glitnir::backing::Backing;
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::Move;
use glitnir::paint::{By, Painters, Parts, paint, rects};
use glitnir::pool::{IDLE_NS, Leases, MAX_BUFFERS, Memory, Pool, Refused};
use glitnir::prim::{Prim, Target, Work, compose};
use kvardi::Px;
use std::sync::{Arc, Weak};

const SIZE: (i32, i32) = (240, 160);
/// The pane that scrolls: inside the card, between its round corners.
const BAND: Rect = rect(76, 16, 156, 128);
const NOTICE: Rect = rect(120, 40, 60, 30);
/// The height of a line of the pane.
const LINE: i32 = 8;

const fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(Px(x), Px(y), Px(w), Px(h))
}

/// What the window shows: its first line, the row that is marked beside the pane, and a notice over the pane.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Looks {
    top: i32,
    side: i32,
    notice: bool,
}

fn looks(top: i32, side: i32, notice: bool) -> Looks {
    Looks { top, side, notice }
}

fn quad(id: u64, rect: Rect, radius: f32, fill: u32) -> Prim {
    Prim::Quad {
        id,
        rect,
        radius,
        fill,
    }
}

fn mark(side: i32) -> Rect {
    rect(16, 20 + 10 * side, 40, 6)
}

fn prims(l: Looks, (w, h): (i32, i32)) -> Vec<Prim> {
    let mut out = vec![
        quad(1, rect(0, 0, w, h), 0.0, 0xff20_2024),
        quad(2, rect(8, 8, 60, 144), 6.0, 0xff30_3040),
        quad(3, mark(l.side), 0.0, 0xff80_9010),
        quad(4, rect(76, 8, 156, 144), 6.0, 0xff10_1018),
        Prim::Clip { id: 5, rect: BAND },
    ];
    for row in 0..BAND.h / LINE {
        let n = l.top + row;
        let r = rect(82, BAND.y + row * LINE, 10 + n * 37 % 130, LINE - 2);
        let fill = 0xff00_0000 | (n as u32).wrapping_mul(0x0012_3457);
        out.push(quad(100 + row as u64, r, 0.0, fill));
    }
    out.push(Prim::Unclip { id: 6 });
    if l.notice {
        out.push(quad(7, NOTICE, 4.0, 0x8040_2010));
    }
    out
}

fn scene(l: Looks, size: (i32, i32)) -> Arc<Committed> {
    Committed::one(rect(0, 0, size.0, size.1), prims(l, size))
}

/// The picture of L painted whole, in memory of its own.
fn whole(l: Looks, size: (i32, i32)) -> Vec<u32> {
    let mut b = Backing::new(size.0, size.1);
    b.compose(Some(&*scene(l, size)), 0);
    b.pixels().to_vec()
}

/// What a window that showed FROM and shows TO now says of it: what moved, and what else is not the same.
fn changes(from: Looks, to: Looks) -> (Vec<Move>, Vec<Rect>) {
    let (mut moves, mut damage) = (Vec::new(), Vec::new());
    if from.top != to.top {
        let dy = (from.top - to.top) * LINE;
        moves.push(Move {
            band: BAND,
            dy: Px(dy),
        });
        if from.notice {
            damage.push(NOTICE.translate(Px(0), Px(dy)).intersect(&BAND));
        }
        if to.notice {
            damage.push(NOTICE);
        }
    } else if from.notice != to.notice {
        damage.push(NOTICE);
    }
    if from.side != to.side {
        damage.extend([mark(from.side), mark(to.side)]);
    }
    (moves, damage)
}

/// The buffer for the next picture, in plain memory.
fn begin(pool: &mut Pool, size: (i32, i32), now: u64) -> Result<Leases, Refused<()>> {
    pool.begin(size, now, |_| Ok(Memory::plain(size.0, size.1)))
}

fn next(pool: &mut Pool) -> Leases {
    begin(pool, SIZE, 0).expect("a buffer")
}

/// Paint TO into the target of LEASES, whose source shows FROM; what changed. The source stays as it was.
fn painted(leases: &mut Leases, from: Looks, to: Looks) -> (Vec<Rect>, Work) {
    let size = leases.size();
    let source = leases.source_pixels();
    let scene = scene(to, size);
    let (moves, damage) = changes(from, to);
    let mut canvas = leases.canvas();
    let parts = Parts::of(&canvas, &moves, &damage);
    let by = By::Painters(&Painters::exactly(3));
    let (work, missing) = paint(&parts, &[&scene], 0, &mut canvas, by).expect("it was painted");
    assert!(missing.is_empty(), "{missing:?}");
    assert!(
        leases.source_pixels() == source,
        "a paint wrote into its source"
    );
    (parts.changed, work)
}

/// The window goes from FROM to TO: its number of the buffer, and the age that the buffer had. The picture is right.
fn show(pool: &mut Pool, from: Looks, to: Looks) -> (usize, u32) {
    let mut leases = next(pool);
    let age = leases.age();
    let (changed, _) = painted(&mut leases, from, to);
    assert!(
        leases.pixels() == whole(to, SIZE),
        "{from:?} to {to:?}, age {age}"
    );
    let shown = pool.commit(leases, &changed).expect("it is open");
    (shown.id, age)
}

fn same(a: &Weak<Memory>, b: &Weak<Memory>) -> bool {
    Weak::ptr_eq(a, b)
}

/// Also when the compositor gives the newest buffer back before the next picture: that one is what the picture is made of.
#[test]
fn the_target_is_never_the_source() {
    let mut pool = Pool::new();
    let mut at = looks(0, 0, false);
    let (mut id, _) = show(&mut pool, at, at);
    for step in 1..12 {
        // early: nothing of it was replaced yet
        pool.released(id);
        let leases = next(&mut pool);
        let source = leases.source_memory().expect("there is a picture");
        assert!(!same(&leases.memory(), &source), "step {step}");
        assert!(pool.give_back(leases));
        let to = looks(step, step % 5, step % 3 == 0);
        let (new, _) = show(&mut pool, at, to);
        assert_ne!(new, id, "step {step}");
        (id, at) = (new, to);
    }
    assert_eq!(
        pool.live(),
        2,
        "two buffers are enough when each comes back"
    );
}

/// The pixels of a picture that was painted and not shown are described by no commit: the buffer is as good as new, though
/// it was a known one before.
#[test]
fn a_dropped_picture_leaves_an_unknown_buffer() {
    let mut pool = Pool::new();
    let (a, b) = (looks(0, 0, false), looks(1, 1, false));
    let (first, _) = show(&mut pool, a, a);
    show(&mut pool, a, b);
    pool.released(first);
    let mut leases = next(&mut pool);
    let memory = leases.memory();
    assert_eq!(leases.age(), 2, "it was known");
    painted(&mut leases, b, looks(9, 4, true));
    assert!(pool.give_back(leases));
    let again = next(&mut pool);
    assert!(same(&again.memory(), &memory), "it is the same buffer");
    assert_eq!((again.age(), again.owed()), (0, None));
    // nothing was written this time, and it is as unknown as before
    assert!(pool.give_back(again));
    show(&mut pool, b, looks(1, 2, false));
}

/// A buffer that the compositor kept for one commit, or for two, gets what changed in all of them, also outside the pane.
#[test]
fn an_older_buffer_gets_all_that_it_owes() {
    let mut pool = Pool::new();
    let mut at = looks(0, 0, false);
    let mut ages = Vec::new();
    let mut held: Vec<usize> = Vec::new();
    for step in 1..40 {
        let to = match step % 4 {
            0 => looks(at.top + 1, at.side, at.notice),
            1 => looks(at.top, (at.side + 1) % 9, at.notice),
            2 => looks(at.top, at.side, !at.notice),
            _ => looks(at.top + 3, (at.side + 4) % 9, at.notice),
        };
        let (id, age) = show(&mut pool, at, to);
        ages.push(age);
        held.push(id);
        at = to;
        // the compositor gives back the oldest, and keeps the one before the newest in half of the time
        let keep = if step % 8 < 4 { 1 } else { 2 };
        while held.len() > keep {
            pool.released(held.remove(0));
        }
    }
    assert!(ages.contains(&2) && ages.contains(&3), "{ages:?}");
}

#[test]
fn begin_is_refused_while_a_target_is_open() {
    let mut pool = Pool::new();
    let at = looks(0, 0, false);
    let mut first = next(&mut pool);
    let refused = begin(&mut pool, SIZE, 0).err();
    assert_eq!(refused, Some(Refused::Open));
    assert_eq!(
        begin(&mut pool, (99, 9), 0).err(),
        Some(Refused::Open),
        "nor for another size"
    );
    assert!(pool.is_open(&first), "the first one is open still");
    let (changed, _) = painted(&mut first, at, at);
    assert!(pool.commit(first, &changed).is_some());
    assert!(begin(&mut pool, SIZE, 0).is_ok(), "now there may be one");
}

/// The compositor says "released" of a buffer that it does not have: one that is free, the one that is painted, one that
/// went with an old connection, one that never was. Nothing changes.
#[test]
fn a_late_release_is_harmless() {
    let mut pool = Pool::new();
    let (a, b) = (looks(0, 0, false), looks(1, 1, true));
    let (first, _) = show(&mut pool, a, a);
    let (second, _) = show(&mut pool, a, b);
    let mut sent = 0;
    let mut release = |pool: &mut Pool, id: usize| {
        pool.released(id);
        sent += 1;
    };
    release(&mut pool, first);
    release(&mut pool, first);
    let mut leases = next(&mut pool);
    assert_eq!(leases.age(), 2, "the first buffer");
    painted(&mut leases, b, looks(2, 2, false));
    // the target's own number
    release(&mut pool, first);
    assert!(pool.is_open(&leases), "a release ended a paint");
    assert_eq!(begin(&mut pool, SIZE, 0).err(), Some(Refused::Open));
    pool.lost();
    assert!(!pool.is_open(&leases));
    for id in [first, second, 77] {
        release(&mut pool, id);
    }
    assert_eq!(
        (pool.live(), sent),
        (0, 6),
        "the open picture had both buffers"
    );
    let (new, _) = show(&mut pool, b, b);
    assert!(new > second, "a number is not used again");
}

/// The connection goes while a picture is painted. Its answer shows nothing, and it is not taken for the picture that the
/// new connection waits for. The next picture is a whole one.
#[test]
fn an_answer_of_an_old_connection_is_dropped() {
    let mut pool = Pool::new();
    let (a, b) = (looks(0, 0, false), looks(1, 1, false));
    show(&mut pool, a, a);
    let mut old = next(&mut pool);
    pool.lost();
    let live = pool.live();
    pool.lost();
    assert_eq!(pool.live(), live, "a second loss changes nothing");
    let mut new = next(&mut pool);
    assert!(!same(&new.memory(), &old.memory()));
    assert!(
        !same(&new.memory(), &old.source_memory().unwrap()),
        "read by the old paint"
    );
    assert_eq!((new.age(), new.owed()), (0, None));
    assert!(new.source_memory().is_none(), "nothing is on the screen");
    let (changed, _) = painted(&mut old, a, b);
    assert!(!pool.is_open(&old));
    assert_eq!(pool.commit(old, &changed), None, "the old answer was shown");
    assert!(pool.is_open(&new), "the old answer ended the new picture");
    let (changed, _) = painted(&mut new, a, b);
    assert!(new.pixels() == whole(b, SIZE));
    let shown = pool.commit(new, &changed).unwrap();
    assert!(shown.whole);
}

/// Each way in which a buffer can go while it is painted into or read from: its memory is there until the paint ends, and
/// gone after it.
#[test]
fn memory_stays_until_the_last_lease_ends() {
    let (a, b) = (looks(0, 0, false), looks(1, 1, false));
    let held = || {
        let mut pool = Pool::new();
        show(&mut pool, a, a);
        let leases = next(&mut pool);
        let both = [leases.memory(), leases.source_memory().unwrap()];
        (pool, leases, both)
    };
    let there = |m: &[Weak<Memory>]| m.iter().filter(|m| m.upgrade().is_some()).count();
    // the window closes
    let (pool, mut leases, both) = held();
    drop(pool);
    assert_eq!(there(&both), 2, "closed");
    painted(&mut leases, a, b);
    drop(leases);
    assert_eq!(there(&both), 0, "closed");
    // the connection goes, and with the new one comes another size
    let (mut pool, mut leases, both) = held();
    pool.lost();
    let other = begin(&mut pool, (64, 48), 0).unwrap();
    assert_eq!(there(&both), 2, "reconnected");
    painted(&mut leases, a, b);
    drop(leases);
    assert_eq!(there(&both), 0, "reconnected");
    assert!(pool.give_back(other));
    // nothing happens for a long time
    let (mut pool, mut leases, both) = held();
    assert_eq!(pool.trim(IDLE_NS + 1), [] as [usize; 0]);
    assert_eq!(there(&both), 2, "idle");
    let (changed, _) = painted(&mut leases, a, b);
    let shown = pool.commit(leases, &changed).unwrap();
    pool.released(shown.id - 1);
    assert_eq!(pool.trim(IDLE_NS + 1), [shown.id - 1], "all but the newest");
    assert_eq!(there(&both), 1, "idle");
    // the window has another size: the picture is shown all the same, and the next one frees the old buffers
    let (mut pool, mut leases, both) = held();
    let (changed, _) = painted(&mut leases, a, b);
    let shown = pool.commit(leases, &changed).unwrap();
    pool.released(shown.id - 1);
    let other = begin(&mut pool, (64, 48), 0).unwrap();
    assert!(other.source_memory().is_none(), "nothing of this size");
    assert_eq!(there(&both), 1, "the one on the screen");
    pool.released(shown.id);
    assert_eq!(there(&both), 0, "resized");
    drop(other);
}

/// Two bands that overlap have no order in which a copy could move them: they are painted.
#[test]
fn bands_that_overlap_are_painted() {
    let mut pool = Pool::new();
    let (a, b) = (looks(0, 0, false), looks(1, 0, false));
    show(&mut pool, a, a);
    let mut leases = next(&mut pool);
    let m = |band| Move {
        band,
        dy: Px(-LINE),
    };
    let moves = [m(BAND), m(rect(76, 100, 156, 40))];
    let scene = scene(b, SIZE);
    let mut canvas = leases.canvas();
    let parts = Parts::of(&canvas, &moves, &[]);
    assert!(parts.moved.is_empty(), "{parts:?}");
    let by = By::Painters(&Painters::exactly(3));
    paint(&parts, &[&scene], 0, &mut canvas, by).expect("it was painted");
    assert!(leases.pixels() == whole(b, SIZE));
}

/// Numbers that look random, the same in each run.
pub(crate) struct Dice(pub(crate) u32);

impl Dice {
    pub(crate) fn roll(&mut self, sides: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) % sides
    }

    pub(crate) fn upto(&mut self, max: i32) -> i32 {
        self.roll(max as u32) as i32
    }
}

/// PRIMS painted into PARTS over BG: with the rule that hidden items are not visited, and without it.
fn both_ways(list: &[Prim], parts: &[Rect], bg: u32) -> [(Vec<u32>, Work); 2] {
    let all = rect(0, 0, SIZE.0, SIZE.1);
    let scene = Committed::one(all, list.to_vec());
    let mut out = [(); 2].map(|()| (vec![1u32; (SIZE.0 * SIZE.1) as usize], Work::default()));
    for (rule, (px, work)) in out.iter_mut().enumerate() {
        let mut t = Target {
            px,
            w: SIZE.0,
            h: SIZE.1,
            stride: SIZE.0 as usize,
            origin: (0, 0),
        };
        if rule == 0 {
            *work = rects(parts, &[&scene], bg, &mut t, None).0;
            continue;
        }
        for r in parts {
            for y in r.y..r.y + r.h {
                let at = (y * SIZE.0 + r.x) as usize;
                t.px[at..at + r.w as usize].fill(bg);
            }
            *work += compose(list, &mut Atlases::default(), *r, &mut t);
        }
    }
    out
}

/// What lies below an opaque item is not visited, nor what is outside the damage, and the pixels are the same.
#[test]
fn a_hidden_item_is_not_visited() {
    // an opaque notice over the text: it alone is painted
    let mut list = prims(looks(3, 1, false), SIZE);
    list.push(quad(8, NOTICE, 0.0, 0xff44_5566));
    let [(with, few), (without, many)] = both_ways(&list, &[NOTICE], 0);
    assert!(with == without);
    assert_eq!((few.items, few.laid_px), (1, NOTICE.area()));
    assert!(many.items > 6, "{many:?}");
    // one line of the pane: the card and the line, and not the window below the card
    let line = rect(76, BAND.y + LINE, 156, LINE);
    let [(with, few), (without, many)] = both_ways(&prims(looks(3, 1, false), SIZE), &[line], 0);
    assert!(with == without);
    assert_eq!((few.items, many.items), (2, 3));
    // the whole window: the parts below the card and the panel are cut out of the background
    let all = rect(0, 0, SIZE.0, SIZE.1);
    let [(with, few), (without, many)] = both_ways(&prims(looks(3, 1, true), SIZE), &[all], 0);
    assert!(with == without);
    assert!(few.laid_px + 20_000 < many.laid_px, "{few:?}, {many:?}");
    // any items, of any strength and shape, in any parts
    let mut dice = Dice(5);
    let mut fewer = 0;
    for round in 0..300 {
        let mut list = Vec::new();
        for id in 0..3 + u64::from(dice.roll(6)) {
            let r = rect(
                dice.upto(200) - 20,
                dice.upto(140) - 20,
                1 + dice.upto(240),
                1 + dice.upto(160),
            );
            let strength = [0xff, 0xff, 0x80, 0x00][dice.roll(4) as usize];
            let fill = (strength << 24) | (dice.roll(0x100) * strength / 0xff);
            let radius = [0.0, 0.0, 5.0, 12.0][dice.roll(4) as usize];
            match dice.roll(8) {
                0 => list.push(Prim::Clip { id, rect: r }),
                1 => list.push(Prim::Unclip { id }),
                2 => list.push(Prim::Ring {
                    id,
                    rect: r,
                    radius,
                    width: 2,
                    argb: fill,
                }),
                _ => list.push(quad(id, r, radius, fill)),
            }
        }
        let any = (0..1 + dice.roll(3)).map(|_| {
            rect(
                dice.upto(200),
                dice.upto(120),
                1 + dice.upto(240),
                1 + dice.upto(160),
            )
            .intersect(&all)
        });
        let parts = glitnir::geom::disjoint(any);
        let [(with, few), (without, many)] = both_ways(&list, &parts, 0xff01_0203);
        assert!(with == without, "round {round}: {list:?} in {parts:?}");
        // the plain way lays the background everywhere too, which its count does not say
        let plain = many.laid_px + few.composed_px;
        assert!(few.laid_px <= plain, "round {round}");
        fewer += usize::from(few.laid_px < plain);
    }
    assert!(fewer > 30, "only {fewer} rounds had something hidden");
}

/// The compositor and the window of the random test: what each of them knows.
struct Model {
    pool: Pool,
    /// The buffers that the compositor has, oldest first: number, memory.
    held: Vec<(usize, Weak<Memory>)>,
    /// What the newest commit shows.
    at: Looks,
    size: (i32, i32),
    now: u64,
    /// The picture that is painted now.
    open: Option<Leases>,
    /// Paints of connections that went, which run still.
    old: Vec<Leases>,
    /// How often each event had something to do.
    did: [u32; 8],
}

impl Model {
    fn begin(&mut self) {
        match begin(&mut self.pool, self.size, self.now) {
            Ok(leases) => {
                assert!(self.open.is_none(), "two targets");
                let target = leases.memory();
                let source = leases.source_memory();
                let of_old = |o: &Leases| {
                    same(&o.memory(), &target)
                        || o.source_memory().is_some_and(|m| same(&m, &target))
                };
                assert!(!source.is_some_and(|s| same(&s, &target)), "the source");
                assert!(!self.held.iter().any(|(_, m)| same(m, &target)), "held");
                assert!(!self.old.iter().any(of_old), "an old paint has it");
                self.open = Some(leases);
                self.did[0] += 1;
            }
            Err(Refused::Open) => assert!(self.open.is_some()),
            Err(Refused::Busy) => {
                assert_eq!(self.pool.live(), MAX_BUFFERS, "no picture too early");
                self.did[1] += 1;
            }
            Err(e) => panic!("{e:?}"),
        }
    }

    /// The picture is painted, and SHOWN or dropped.
    fn answer(&mut self, dice: &mut Dice, shown: bool) {
        let Some(mut leases) = self.open.take() else {
            return;
        };
        let to = looks(dice.upto(12), dice.upto(9), dice.roll(3) == 0);
        let (changed, _) = painted(&mut leases, self.at, to);
        let size = leases.size();
        assert!(
            leases.pixels() == whole(to, size),
            "{:?} to {to:?}",
            self.at
        );
        assert!(self.pool.is_open(&leases));
        if !shown {
            assert!(self.pool.give_back(leases));
            self.did[2] += 1;
            return;
        }
        let memory = leases.memory();
        let shown = self.pool.commit(leases, &changed).expect("it is open");
        self.held.push((shown.id, memory));
        self.at = to;
        self.did[3] += 1;
    }

    fn event(&mut self, dice: &mut Dice) {
        match dice.roll(16) {
            0..5 => self.begin(),
            5..9 => self.answer(dice, true),
            9 => self.answer(dice, false),
            10..13 if !self.held.is_empty() => {
                // the newest one too: some compositors copy it
                let at = dice.roll(self.held.len() as u32) as usize;
                self.pool.released(self.held.remove(at).0);
                self.did[4] += 1;
            }
            13 => {
                self.pool.lost();
                let live = self.pool.live();
                self.pool.lost();
                assert_eq!(self.pool.live(), live);
                self.held.clear();
                self.old.extend(self.open.take());
                self.did[5] += 1;
            }
            14 => {
                self.now += IDLE_NS + 1;
                self.pool.trim(self.now);
                let held = self.held.len() + usize::from(self.open.is_some());
                assert!(self.pool.live() <= held + 1, "idle");
                self.did[6] += 1;
            }
            15 => {
                self.size = [SIZE, (256, 160)][dice.roll(2) as usize];
                if let Some(mut old) = self.old.pop() {
                    // it writes to its end, and nobody waits for it
                    old.canvas().target.px.fill(7);
                    assert_eq!(self.pool.commit(old, &[]), None);
                    self.did[7] += 1;
                }
            }
            _ => self.pool.released(1000),
        }
        assert!(self.pool.live() <= MAX_BUFFERS);
        for (_, m) in &self.held {
            assert!(
                m.upgrade().is_some(),
                "the compositor reads memory that went"
            );
        }
    }
}

/// Pictures, drops, releases in any order, lost connections, new sizes and quiet times in any order: each picture that is
/// painted is the right one, nobody writes into what another reads, and from every state the window gets to its end.
#[test]
fn any_order_of_events_keeps_the_rules() {
    let mut did = [0; 8];
    for seed in 0..60 {
        let mut dice = Dice(seed * 7919 + 1);
        let mut m = Model {
            pool: Pool::new(),
            held: Vec::new(),
            at: Looks::default(),
            size: SIZE,
            now: 0,
            open: None,
            old: Vec::new(),
            did: [0; 8],
        };
        for _ in 0..60 {
            m.event(&mut dice);
        }
        // the end: the picture is shown, all comes back, and a quiet time frees all but one
        m.answer(&mut dice, true);
        for (id, _) in std::mem::take(&mut m.held) {
            m.pool.released(id);
        }
        m.begin();
        assert!(m.open.is_some(), "no picture with every buffer free");
        m.answer(&mut dice, true);
        for (id, _) in std::mem::take(&mut m.held) {
            m.pool.released(id);
        }
        m.pool.trim(m.now + IDLE_NS + 1);
        assert_eq!(m.pool.live(), 1);
        for (all, one) in did.iter_mut().zip(m.did) {
            *all += one;
        }
    }
    assert!(
        did.iter().all(|n| *n > 20),
        "an event is too seldom: {did:?}"
    );
}
