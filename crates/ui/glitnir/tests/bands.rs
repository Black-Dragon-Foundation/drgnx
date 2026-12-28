//! A picture that several threads paint in bands ([`glitnir::paint`]): its bytes are those of one thread, whatever is in it
//! and wherever the cuts are; and the glyph masks that it holds meanwhile ([`glitnir::atlas`]).
//! test-pattern: each picture is painted twice from the same source, by one thread and by several, and every word is
//! compared, those beside the picture too. The painters' own hook ([`Painters::at_band`]) forces the order of the threads:
//! nothing depends on their speed. Each wait has a bound that fails the test.

use crate::buffers::Dice;
use glitnir::atlas::*;
use glitnir::backing::Backing;
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::Move;
use glitnir::masks::{Masks, Place};
use glitnir::paint::{By, Painters, Parts, paint};
use glitnir::path::Path;
use glitnir::pool::{Canvas, Source};
use glitnir::prim::{Axis, Prim, Target, Work, compose};
use glitnir::text::{Ellipsis, PlacedGlyph, TextRun};
use kvardi::Px;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::ThreadId;
use std::time::Duration;

const BG: u32 = 0xff18_1a20;
/// The text's own.
const INK: u32 = 0xffd0_e0c0;
/// What stands in the target before the paint.
const MARK: u32 = 0x0bad_f00d;
/// How long a thread waits for another one before the test fails.
const BOUND: Duration = Duration::from_secs(20);

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(Px(x), Px(y), Px(w), Px(h))
}

fn key(glyph: u32) -> GlyphId {
    GlyphId {
        font: 77,
        glyph,
        size_px: 13,
        scale120: 120,
    }
}

/// The glyphs of the tests: 1 to 4 are grey, 11 to 14 have subpixels, 21 to 24 a colour of their own; 5 has no mask, and
/// the mask of 6 is nowhere.
const GLYPHS: [(AtlasKind, u32); 14] = [
    (AtlasKind::A8, 1),
    (AtlasKind::A8, 2),
    (AtlasKind::A8, 3),
    (AtlasKind::A8, 4),
    (AtlasKind::Lcd, 11),
    (AtlasKind::Lcd, 12),
    (AtlasKind::Lcd, 13),
    (AtlasKind::Lcd, 14),
    (AtlasKind::Bgra, 21),
    (AtlasKind::Bgra, 22),
    (AtlasKind::Bgra, 23),
    (AtlasKind::Bgra, 24),
    (AtlasKind::A8, 5),
    (AtlasKind::A8, 6),
];

/// The masks of [`GLYPHS`], each with a pattern and a size of its own, into A.
fn fill(a: &mut Atlases) {
    for (kind, glyph) in GLYPHS {
        let (w, h) = (3 + glyph % 7, 5 + glyph % 9);
        let texel = |i: u32| (i + 1).wrapping_mul(glyph * 37 + 11) % 256;
        let texels = 0..w * h;
        let data = match kind {
            AtlasKind::A8 => MaskData::A8(texels.map(|i| texel(i) as u8).collect()),
            AtlasKind::Lcd => MaskData::Lcd(
                texels
                    .map(|i| Lcd(texel(i) << 16 | texel(i + 1) << 8 | texel(i + 2)))
                    .collect(),
            ),
            // premultiplied: no channel is over the alpha
            AtlasKind::Bgra => {
                MaskData::Bgra(texels.map(|i| (texel(i) << 24) | (texel(i) / 2)).collect())
            }
        };
        let mask = Mask {
            w,
            h,
            bearing_x: glyph as i32 % 3 - 1,
            bearing_y: h as i32 - 2,
            data,
        };
        match glyph {
            5 => assert!(a.get_or_insert(kind, key(glyph), || None).is_none()),
            6 => {}
            _ => assert!(a.get_or_insert(kind, key(glyph), || Some(mask)).is_some()),
        }
    }
}

/// RUN with the places that its masks have in A.
fn with_places(mut run: TextRun, a: &Atlases) -> TextRun {
    let mut masks = Masks::new(a);
    for (kind, key) in run.keys() {
        masks.push(a.place(kind, &key));
    }
    run.masks = masks;
    run
}

/// N glyphs of any kind in a line box CLIP. GAPS: one can be the glyph whose mask is nowhere.
fn text(dice: &mut Dice, clip: Rect, n: i32, gaps: bool) -> TextRun {
    let glyphs = if gaps { 14 } else { 13 };
    let mut any = || GLYPHS[dice.roll(glyphs) as usize];
    let placed = |i: i32, (kind, glyph): (AtlasKind, u32)| PlacedGlyph {
        key: key(glyph),
        x: i * 7,
        adv: 7,
        kind,
        cluster: 0,
    };
    let glyphs = (0..n).map(|i| placed(i, any())).collect();
    let (kind, glyph) = any();
    TextRun {
        x: clip.x,
        baseline: clip.y + clip.h * 3 / 4,
        glyphs,
        color: INK,
        clip,
        ellipsis: (n % 3 > 0).then_some(Ellipsis {
            key: key(glyph),
            adv: 7,
            kind,
        }),
        masks: Masks::default(),
    }
}

/// Primitives of every kind, some of them past the edges of a picture of W x H.
fn prims(dice: &mut Dice, (w, h): (i32, i32), gaps: bool) -> Vec<Prim> {
    let mut out = Vec::new();
    for id in 0..4 + u64::from(dice.roll(14)) {
        let r = rect(
            dice.upto(w + 20) - 20,
            dice.upto(h + 20) - 20,
            1 + dice.upto(w),
            1 + dice.upto(h),
        );
        let strength = [0xff, 0xff, 0x90, 0x30][dice.roll(4) as usize];
        let fill = (strength << 24) | ((dice.roll(0x100) * strength / 0xff) << 8) | (strength / 3);
        let radius = [0.0, 3.3, 9.0, 40.0][dice.roll(4) as usize];
        let (rect, argb) = (r, fill);
        out.push(match dice.roll(12) {
            0 | 1 => Prim::Quad {
                id,
                rect,
                radius,
                fill,
            },
            2 => Prim::GradQuad {
                id,
                rect,
                radius,
                axis: [Axis::H, Axis::V][dice.roll(2) as usize],
                stops: [(0.1, fill), (0.8, 0xff40_8010)],
            },
            3 => Prim::Ring {
                id,
                rect,
                radius,
                width: dice.roll(6),
                argb,
            },
            4 => Prim::Shadow {
                id,
                rect,
                radius,
                blur: dice.roll(20) as f32,
                offset: (1.0, dice.roll(6) as f32),
                spread: dice.roll(4) as f32 - 2.0,
                argb,
            },
            5 => Prim::Sprite {
                id,
                at: (r.x, r.y),
                key: glitnir::icon::key("minus", 5 + dice.roll(30), 1.0),
                tint: fill,
            },
            6 => {
                let c = (r.x as f32 + 0.3, r.y as f32 + 0.6);
                let path = Path::circle(c, 1.0 + dice.roll(50) as f32 * 0.7);
                Prim::Path {
                    id,
                    path: Arc::new(path),
                    fill,
                }
            }
            7 => Prim::Clip { id, rect },
            8 => Prim::Unclip { id },
            _ => {
                let clip = Rect {
                    h: 4 + dice.upto(20),
                    ..r
                };
                let n = dice.upto(40);
                let run = text(dice, clip, n, gaps);
                // some runs know where their masks are, and some do not
                let run = match dice.roll(3) {
                    0 => run,
                    _ => with_shared(|a| with_places(run, a)),
                };
                Prim::Text { id, run }
            }
        });
    }
    out
}

/// One picture of the random test: its source, and what is written of it.
struct Job {
    size: (i32, i32),
    /// The words from one row of the target to the next.
    stride: usize,
    source: Vec<u32>,
    owed: Vec<Rect>,
    moves: Vec<Move>,
    damage: Vec<Rect>,
    scenes: Vec<Arc<Committed>>,
}

/// What a paint left: the words of the target, what it cost, and where a mask was missing.
type Left = (Vec<u32>, Work, Vec<Rect>);

impl Job {
    fn random(dice: &mut Dice) -> Job {
        let size @ (w, h) = (1 + dice.upto(220), 1 + dice.upto(180));
        let mut some = |most: u32| -> Vec<Rect> {
            (0..dice.roll(most + 1))
                .map(|_| {
                    rect(
                        dice.upto(w),
                        dice.upto(h),
                        1 + dice.upto(w),
                        1 + dice.upto(h),
                    )
                })
                .collect()
        };
        let (owed, damage, bands) = (some(3), some(4), some(2));
        let moves = bands.into_iter().map(|band| Move {
            band,
            dy: Px(dice.upto(60) - 30),
        });
        let moves = moves.collect();
        let scenes = (0..1 + dice.roll(3)).map(|n| {
            let part = match n {
                0 => rect(0, 0, w, h),
                _ => rect(dice.upto(w), dice.upto(h), w, h),
            };
            let gaps = dice.roll(4) == 0;
            Committed::one(part, prims(dice, size, gaps))
        });
        let scenes = scenes.collect();
        Job {
            size,
            stride: w as usize + dice.roll(9) as usize,
            source: (0..w as u32 * h as u32)
                .map(|i| i.wrapping_mul(0x9e37_79b9))
                .collect(),
            owed,
            moves,
            damage,
            scenes,
        }
    }

    /// The whole of a picture of W x H of SCENE.
    fn whole((w, h): (i32, i32), scene: Arc<Committed>) -> Job {
        Job {
            size: (w, h),
            stride: w as usize,
            source: vec![0; (w * h) as usize],
            owed: Vec::new(),
            moves: Vec::new(),
            damage: vec![rect(0, 0, w, h)],
            scenes: vec![scene],
        }
    }

    fn paint(&self, p: &Painters) -> Result<Left, String> {
        let (w, h) = self.size;
        // the last row ends with the picture, as in memory that somebody else made
        let mut px = vec![MARK; self.stride * (h as usize - 1) + w as usize];
        let mut canvas = Canvas {
            target: Target {
                px: &mut px,
                w,
                h,
                stride: self.stride,
                origin: (0, 0),
            },
            source: Some(Source {
                px: &self.source,
                stride: w as usize,
            }),
            owed: Some(&self.owed),
        };
        let parts = Parts::of(&canvas, &self.moves, &self.damage);
        let scenes: Vec<&Committed> = self.scenes.iter().map(|s| &**s).collect();
        let done = paint(&parts, &scenes, BG, &mut canvas, By::Painters(p));
        let (work, missing) = done.map_err(|p| p.to_string())?;
        Ok((px, work, missing))
    }
}

/// The threads that came to one picture. Each stands at its first band until there are two of them.
#[derive(Default)]
struct Meet {
    came: Mutex<HashSet<ThreadId>>,
    more: Condvar,
}

impl Meet {
    fn come(&self) {
        let mut came = saman::lock(&self.came);
        came.insert(std::thread::current().id());
        self.more.notify_all();
        let (came, waited) = self
            .more
            .wait_timeout_while(came, BOUND, |c| c.len() < 2)
            .unwrap_or_else(PoisonError::into_inner);
        drop(came);
        assert!(!waited.timed_out(), "no second thread came");
    }
}

/// N painters for every picture, two of whom paint for certain when it has more than one band. H is its height.
fn at_least_two(n: usize, h: i32) -> Painters {
    let meet = Meet::default();
    Painters::exactly(n).at_band(move |rows: Range<i32>| {
        if rows != (0..h) {
            meet.come();
        }
    })
}

#[test]
fn bands_give_the_same_pixels_as_one_thread() {
    with_shared(fill);
    let mut dice = Dice(23);
    let (mut many, mut gaps, mut again) = (0, 0, 0);
    for round in 0..400 {
        let job = Job::random(&mut dice);
        let (want, one, lacks) = job.paint(&Painters::exactly(1)).unwrap();
        assert_eq!((one.bands, one.again), (1, 0));
        let n = 2 + dice.roll(7) as usize;
        let (got, work, missing) = job.paint(&at_least_two(n, job.size.1)).unwrap();
        if let Some(i) = (0..got.len()).find(|&i| got[i] != want[i]) {
            panic!(
                "round {round}, {n} threads: the word {i} is {:08x}, not {:08x}; size {:?}, stride {}, {work:?}",
                got[i], want[i], job.size, job.stride
            );
        }
        // what there is to do does not depend on the cuts
        let counts = |w: &Work| {
            [
                w.composed_px,
                w.items,
                w.glyphs,
                w.missing,
                w.copied_bytes,
                w.moved_px,
                w.laid_px,
                w.looked_up,
            ]
        };
        assert_eq!(counts(&work), counts(&one), "round {round}");
        assert_eq!(missing.is_empty(), lacks.is_empty(), "round {round}");
        assert!(work.threads <= n as u64 && work.bands <= 6 * n as u64);
        many += u32::from(work.bands > 1);
        gaps += u32::from(!missing.is_empty());
        again += u32::from(work.again > 0);
    }
    assert!(
        many > 200 && gaps > 20 && again > 100,
        "the test shows too little: {many}, {gaps}, {again}"
    );
}

/// The way with one band is the way of a picture in memory of its own, which the other tests hold to the shapes and masks.
#[test]
fn a_whole_picture_is_the_plain_one() {
    with_shared(fill);
    let mut dice = Dice(5);
    for round in 0..40 {
        let size = (100 + dice.upto(100), 60 + dice.upto(100));
        let scene = Committed::one(rect(0, 0, size.0, size.1), prims(&mut dice, size, false));
        let mut plain = Backing::new(size.0, size.1);
        plain.compose(Some(&scene), BG);
        let (got, _, _) = Job::whole(size, scene)
            .paint(&at_least_two(4, size.1))
            .unwrap();
        assert!(got == plain.pixels(), "round {round}");
    }
}

/// Lines of text over a card, N of them, 10 px each: glyph 1 in all of them.
fn lines(n: i32) -> ((i32, i32), Arc<Committed>) {
    let size = (200, 10 * n);
    let mut list = vec![Prim::Quad {
        id: 1,
        rect: rect(0, 0, size.0, size.1),
        radius: 0.0,
        fill: 0xff30_3038,
    }];
    list.extend((0..n).map(|i| {
        let glyph = |x| PlacedGlyph {
            key: key(1),
            x: 9 * x,
            adv: 9,
            kind: AtlasKind::A8,
            cluster: 0,
        };
        Prim::Text {
            id: 2 + i as u64,
            run: TextRun {
                x: 3,
                baseline: 10 * i + 8,
                glyphs: (0..20).map(glyph).collect(),
                color: INK,
                clip: rect(0, 10 * i, size.0, 10),
                ellipsis: None,
                masks: Masks::default(),
            },
        }
    }));
    (size, Committed::one(rect(0, 0, size.0, size.1), list))
}

/// A thread that is held up in a band holds up that band alone: the other thread paints all the rest meanwhile.
#[test]
fn a_slow_thread_holds_one_band_only() {
    with_shared(fill);
    let (size, scene) = lines(60);
    let job = Job::whole(size, scene);
    let (want, _, _) = job.paint(&Painters::exactly(1)).unwrap();
    let (_, work, _) = job.paint(&Painters::exactly(2)).unwrap();
    assert_eq!((work.threads, work.bands), (2, 12));
    let taken = Arc::new((Mutex::new(0), Condvar::new()));
    let slow = Arc::clone(&taken);
    let p = Painters::exactly(2).at_band(move |_| {
        let (count, more) = &*slow;
        let mut n = saman::lock(count);
        *n += 1;
        more.notify_all();
        if *n == 1 {
            let (n, waited) = more
                .wait_timeout_while(n, BOUND, |n| *n < 12)
                .unwrap_or_else(PoisonError::into_inner);
            drop(n);
            assert!(!waited.timed_out(), "the other bands waited too");
        }
    });
    let (got, _, _) = job.paint(&p).unwrap();
    assert!(got == want);
    assert_eq!(*saman::lock(&taken.0), 12);
}

/// Small work stays on the thread that has it, and large work goes to as many as it is worth.
#[test]
fn a_small_picture_has_one_band() {
    with_shared(fill);
    let (size, scene) = lines(50);
    let mut job = Job::whole(size, scene);
    let (_, all, _) = job.paint(&Painters::up_to(4)).unwrap();
    // 1,000 glyphs: less than two threads are worth
    assert_eq!((all.threads, all.bands), (1, 1));
    job.damage = vec![rect(20, 25, 2, 10)];
    let (_, cursor, _) = job.paint(&Painters::up_to(4)).unwrap();
    assert_eq!((cursor.threads, cursor.bands), (1, 1));
    let (size, scene) = lines(800);
    let (_, large, _) = Job::whole(size, scene).paint(&Painters::up_to(4)).unwrap();
    assert_eq!(large.threads, 4);
    assert!((16..=32).contains(&large.bands), "{large:?}");
}

/// A picture waits for its last band, whichever thread has it: the system gives the helpers the same turns as the thread
/// that they help.
#[cfg(target_os = "linux")]
#[test]
fn the_helpers_have_the_priority_of_the_raster_thread() {
    /// The nice value and the policy of this thread, from the system.
    fn mine() -> (i32, u32) {
        let path = "/proc/thread-self/stat";
        let stat = saman::entry(|b| eitri::fs::read_sys_to_string(b, "/proc", path).unwrap());
        let stat = stat.unwrap();
        // the name (field 2) may hold blanks: the fields are counted from its end; these are the fields 19 and 41
        let (_, rest) = stat.rsplit_once(')').unwrap();
        let fields: Vec<&str> = rest.split_whitespace().collect();
        (fields[16].parse().unwrap(), fields[38].parse().unwrap())
    }
    with_shared(fill);
    let (size, scene) = lines(60);
    let seen = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let each = Arc::clone(&seen);
    let p = Painters::exactly(4).at_band(move |_| {
        let (all, more) = &*each;
        let me = (std::thread::current().id(), mine());
        let mut all = saman::lock(all);
        all.push(me);
        more.notify_all();
        // each of the four threads has a band
        let (all, waited) = more
            .wait_timeout_while(all, BOUND, |all| all.len() < 4)
            .unwrap_or_else(PoisonError::into_inner);
        drop(all);
        assert!(!waited.timed_out(), "a thread did not come");
    });
    Job::whole(size, scene).paint(&p).unwrap();
    let all = saman::lock(&seen.0);
    let threads: HashSet<ThreadId> = all.iter().map(|(id, _)| *id).collect();
    assert_eq!(threads.len(), 4);
    let caller = mine();
    assert!(all.iter().all(|(_, p)| *p == caller), "{caller:?}: {all:?}");
}

/// A band panics while others are painted: the picture ends with what the panic said, on whichever thread it was, no thread
/// is in it any more, and the next pictures are right, by one thread and by several.
#[test]
fn a_panic_in_a_band_ends_the_picture() {
    with_shared(fill);
    let (size, scene) = lines(40);
    let job = Job::whole(size, scene);
    let (want, _, _) = job.paint(&Painters::exactly(1)).unwrap();
    for at in [1, 2, 7] {
        let taken = AtomicUsize::new(0);
        let p = Painters::exactly(3).at_band(move |_| {
            assert!(
                taken.fetch_add(1, Ordering::SeqCst) + 1 != at,
                "band {at} is broken"
            );
        });
        assert_eq!(job.paint(&p).err(), Some(format!("band {at} is broken")));
        for p in [Painters::exactly(1), at_least_two(3, size.1)] {
            assert!(job.paint(&p).unwrap().0 == want, "after band {at}");
        }
    }
}

/// A mask of PAGE / 2 squared, all of it WITH.
fn large(with: u8) -> Mask {
    let side = PAGE / 2 - 1;
    Mask {
        w: side,
        h: side,
        bearing_x: 0,
        bearing_y: 0,
        data: MaskData::A8(vec![with; (side * side) as usize]),
    }
}

/// The memories in ALL that are there still, each once.
fn alive(all: &[Weak<Vec<A8>>]) -> usize {
    let there: HashSet<_> = all
        .iter()
        .filter(|w| w.strong_count() > 0)
        .map(Weak::as_ptr)
        .collect();
    there.len()
}

/// While a picture is painted, other text puts masks on the page that it reads, and then clears every page. The picture is
/// the same. The atlas's lock is free meanwhile, and the memory is bounded: the pages of the atlas and those that the
/// picture holds, which go with it.
#[test]
fn a_held_page_does_not_change() {
    with_shared(fill);
    let (size, scene) = lines(60);
    let job = Job::whole(size, scene);
    let (want, _, _) = job.paint(&Painters::exactly(1)).unwrap();
    let seen: Arc<Mutex<Vec<Weak<Vec<A8>>>>> = Arc::default();
    let first = with_shared(|a| a.a8.memory());
    assert_eq!(first.len(), 1);
    saman::lock(&seen).extend(first.clone());
    let (all, next) = (Arc::clone(&seen), AtomicU64::new(0));
    let p = Painters::exactly(2).at_band(move |_| {
        // before each band: at first the page of the text gets another mask, and later all of them go
        let n = next.fetch_add(1, Ordering::SeqCst) as u32;
        with_shared(|a| {
            for i in 0..3 {
                let mask = || Some(large(0xff));
                assert!(a.a8.get_or_insert(key(1000 + 3 * n + i), mask).is_some());
                let mut seen = saman::lock(&all);
                seen.extend(a.a8.memory());
                let there = alive(&seen);
                assert!(there <= PAGES + 1, "{there} pages are in memory");
            }
        });
    });
    let (got, work, _) = job.paint(&p).unwrap();
    assert!(got == want, "a mask changed under the picture");
    assert_eq!(work.missing, 0);
    with_shared(|a| {
        assert!(a.a8.evictions() > PAGES as u64, "too few masks were made");
        assert!(
            !a.a8.contains(&key(1)),
            "the page of the text is there still"
        );
        assert_eq!(a.a8.pages(), PAGES);
    });
    assert_eq!(first[0].strong_count(), 0, "the held page stayed");
    assert_eq!(alive(&saman::lock(&seen)), PAGES);
}

/// One line of glyph 1, with the places that it has in A.
fn line(a: &Atlases) -> Prim {
    let glyph = |x| PlacedGlyph {
        key: key(1),
        x: 9 * x,
        adv: 9,
        kind: AtlasKind::A8,
        cluster: 0,
    };
    let run = TextRun {
        x: 3,
        baseline: 12,
        glyphs: (0..5).map(glyph).collect(),
        color: INK,
        clip: rect(0, 0, 64, 16),
        ellipsis: None,
        masks: Masks::default(),
    };
    Prim::Text {
        id: 1,
        run: with_places(run, a),
    }
}

fn composed(p: &Prim, a: &mut Atlases) -> (Vec<u32>, Work) {
    let mut px = vec![BG; 64 * 16];
    let mut t = Target {
        px: &mut px,
        w: 64,
        h: 16,
        stride: 64,
        origin: (0, 0),
    };
    let work = compose(std::slice::from_ref(p), a, rect(0, 0, 64, 16), &mut t);
    (px, work)
}

/// Large masks into A until a page was cleared, the first of them with the number FROM.
fn until_a_page_goes(a: &mut Atlases, from: u32) {
    let before = a.a8.evictions();
    for n in from.. {
        assert!(a.a8.get_or_insert(key(n), || Some(large(9))).is_some());
        if a.a8.evictions() > before {
            return;
        }
    }
}

/// A picture that reads a page is a use of it, though the picture looks up none of its glyphs: the page that no picture
/// read for the longest time goes first.
#[test]
fn the_oldest_page_goes() {
    for shown in [true, false] {
        let mut a = Atlases::default();
        fill(&mut a);
        let line = line(&a);
        // the pages are full after 14 of them: two beside the small masks, and four on each other page
        for n in 100..114 {
            assert!(a.a8.get_or_insert(key(n), || Some(large(9))).is_some());
        }
        assert_eq!((a.a8.pages(), a.a8.evictions()), (PAGES, 0));
        if shown {
            composed(&line, &mut a);
        }
        until_a_page_goes(&mut a, 200);
        assert_eq!(a.a8.contains(&key(1)), shown);
    }
}

/// A picture has two icons, and there is no room for the second one: it does not take the page of the first one, which no
/// picture read for a long time.
#[test]
fn an_icon_that_is_made_leaves_the_others_of_its_picture() {
    let mut a = Atlases::default();
    let old = glitnir::icon::key("minus", 24, 1.0);
    let new = glitnir::icon::key("minus", PAGE / 2 - 1, 1.0);
    assert!(glitnir::icon::ensure(&mut a, &old));
    // two large masks beside the icon, and four on each other page: no page has room for one more
    for n in 100..114 {
        assert!(a.a8.get_or_insert(key(n), || Some(large(9))).is_some());
    }
    assert_eq!((a.a8.pages(), a.a8.evictions()), (PAGES, 0));
    let icon = |id, x, key| Prim::Sprite {
        id,
        at: (x, 0),
        key,
        tint: INK,
    };
    let mut px = vec![BG; 64 * 16];
    let mut t = Target {
        px: &mut px,
        w: 64,
        h: 16,
        stride: 64,
        origin: (0, 0),
    };
    let list = [icon(1, 0, old), icon(2, 30, new)];
    let work = compose(&list, &mut a, rect(0, 0, 64, 16), &mut t);
    assert_eq!((a.a8.evictions(), work.missing), (1, 0));
    assert!(a.a8.contains(&old) && a.a8.contains(&new));
}

/// The places that the layout found are not used after their page went, nor in another atlas: the masks are looked up
/// again, and one that is gone is missing.
#[test]
fn an_old_place_is_looked_up_again() {
    let mut a = Atlases::default();
    fill(&mut a);
    let line = line(&a);
    let (want, work) = composed(&line, &mut a);
    assert!(want.iter().any(|p| *p != BG) && work.missing == 0);
    // another mask stands where glyph 1 was
    let was = a.a8.place(&key(1));
    let mut from = 100;
    while a.a8.contains(&key(1)) {
        until_a_page_goes(&mut a, from);
        from += 100;
    }
    let (px, work) = composed(&line, &mut a);
    assert!(px.iter().all(|p| *p == BG), "another mask was drawn");
    assert_eq!(work.missing, 5);
    // and glyph 1 comes back at another place
    fill(&mut a);
    assert!(matches!(was, Place::At(_)) && a.a8.place(&key(1)) != was);
    assert!(composed(&line, &mut a).0 == want);
    // an atlas that never cleared a page, where the place belongs to another glyph
    let mut other = Atlases::default();
    assert!(
        other
            .a8
            .get_or_insert(key(99), || Some(large(255)))
            .is_some()
    );
    fill(&mut other);
    assert!(composed(&line, &mut other).0 == want);
}

/// Text whose masks went to other places is the same text: it damages nothing.
#[test]
fn a_mask_that_moved_changes_no_picture() {
    let mut a = Atlases::default();
    fill(&mut a);
    let mut other = Atlases::default();
    assert!(other.a8.get_or_insert(key(99), || Some(large(1))).is_some());
    fill(&mut other);
    assert_ne!(a.a8.place(&key(1)), other.a8.place(&key(1)));
    assert!(line(&a) == line(&other));
}
