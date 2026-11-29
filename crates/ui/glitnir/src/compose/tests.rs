use super::*;
use crate::damage::Frames;
use crate::decor::Anchor;
use crate::ffi::{
    GLITNIR_OK, glitnir_commit, glitnir_compose, glitnir_damage_forget, glitnir_decor_drop_all,
    glitnir_decor_put, glitnir_decor_sprite_put, glitnir_layer_set_chrome, glitnir_layer_upsert,
    glitnir_root_drop, glitnir_root_new,
};
use crate::kernels::kernels;
use crate::rng::XorShift;
use crate::scene::{Chrome, LayerDesc, Scene};
use kvardi::Px;
use std::time::Duration;

const ROOT: u64 = 1;

/// An owned premultiplied ARGB32 buffer, `w` pixels a row.
#[derive(Clone, PartialEq)]
struct Buf {
    w: i32,
    h: i32,
    px: Vec<u32>,
}

/// A premultiplied pixel, opaque three times in four.
fn pixel(g: &mut XorShift) -> u32 {
    let a = if g.below(4) == 0 { g.below(256) } else { 255 };
    let mut c = || g.below(a + 1);
    (a << 24) | (c() << 16) | (c() << 8) | c()
}

impl Buf {
    fn new(w: i32, h: i32, fill: u32) -> Buf {
        Buf {
            w,
            h,
            px: vec![fill; (w * h) as usize],
        }
    }

    fn random(g: &mut XorShift, w: i32, h: i32) -> Buf {
        Buf {
            w,
            h,
            px: (0..w * h).map(|_| pixel(g)).collect(),
        }
    }

    fn at(&self, x: i32, y: i32) -> u32 {
        self.px[(y * self.w + x) as usize]
    }

    fn set(&mut self, x: i32, y: i32, v: u32) {
        self.px[(y * self.w + x) as usize] = v;
    }

    fn source(&self, layer: u64, scale: f64) -> SourceView<'_> {
        SourceView {
            layer,
            data: &self.px,
            stride: self.w as usize,
            width: self.w,
            height: self.h,
            scale,
        }
    }

    fn target(&mut self, scale: f64) -> TargetView<'_> {
        TargetView {
            data: &mut self.px,
            stride: self.w as usize,
            rect: Rect::new(Px(0), Px(0), Px(self.w), Px(self.h)),
            scale,
        }
    }

    /// New pixels in R (clipped to the buffer).
    fn paint(&mut self, g: &mut XorShift, r: Rect) {
        let r = r.intersect(&Rect::new(Px(0), Px(0), Px(self.w), Px(self.h)));
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let v = pixel(g);
                self.set(x, y, v);
            }
        }
    }

    /// Scroll AREA's rows by DY (content moves down when positive); the rows it leaves stale get new pixels.
    /// Returns those rows.
    fn scroll(&mut self, g: &mut XorShift, area: Rect, dy: i32) -> Rect {
        let old = self.clone();
        let rows = area.y..area.y + area.h;
        for y in rows.clone() {
            for x in area.x..area.x + area.w {
                let v = if rows.contains(&(y - dy)) {
                    old.at(x, y - dy)
                } else {
                    pixel(g)
                };
                self.set(x, y, v);
            }
        }
        if dy < 0 {
            Rect::new(Px(area.x), Px(area.y + area.h + dy), Px(area.w), Px(-dy))
        } else {
            Rect::new(Px(area.x), Px(area.y), Px(area.w), Px(dy))
        }
    }
}

fn first_difference(a: &Buf, b: &Buf) -> Option<(i32, i32, u32, u32)> {
    let i = a.px.iter().zip(&b.px).position(|(x, y)| x != y)?;
    let (x, y) = (i as i32 % a.w, i as i32 / a.w);
    Some((x, y, a.px[i], b.px[i]))
}

fn desc(id: u64, parent: u64, kind: u32, rect: Rect, scale: f64, visible: bool) -> LayerDesc {
    LayerDesc {
        id,
        parent,
        kind,
        rect,
        scale,
        visible: visible as u8,
    }
}

/// Compose S's committed scene into OUT within CLIPS, from SOURCES (by layer id): its snapshot through
/// [`compose_committed`], which must draw what composing the scene's committed layers draws.
fn run(
    s: &Scene,
    out: &mut Buf,
    scale: f64,
    clips: &[Rect],
    sources: &BTreeMap<u64, Buf>,
    shadows: &mut ShadowCache,
) -> u32 {
    let views: Vec<SourceView> = sources.iter().map(|(&id, b)| b.source(id, scale)).collect();
    let mut locked = out.clone();
    let n = compose(
        kernels(),
        s.committed(),
        &mut locked.target(scale),
        clips,
        &views,
        shadows,
    )
    .unwrap();
    let mut k = Composer::new();
    let got = compose_committed(&s.snapshot(), &mut k, &mut out.target(scale), clips, &views);
    assert_eq!(got, Ok(n));
    assert_eq!(first_difference(out, &locked), None);
    n
}

fn covers(damage: &[Rect], r: Rect) -> bool {
    (r.y..r.y + r.h)
        .all(|y| (r.x..r.x + r.w).all(|x| damage.iter().any(|d| d.contains(Px(x), Px(y)))))
}

fn rand_chrome(g: &mut XorShift) -> Chrome {
    let half = |g: &mut XorShift| if g.below(4) == 0 { 0.5 } else { 0.0 };
    Chrome {
        radius_px: g.below(12) as f32,
        blur_px: g.below(13) as f32,
        offset_x: g.below(9) as f32 - 4.0 + half(g),
        offset_y: g.below(9) as f32 - 4.0 + half(g),
        spread_px: g.below(5) as f32 - 2.0,
        shadow_opacity: if g.below(4) == 0 {
            0.0
        } else {
            (1 + g.below(100)) as f32 / 100.0
        },
        shadow_argb: pixel(g),
        border_px: if g.below(2) == 0 {
            0.0
        } else {
            (1 + g.below(3)) as f32
        },
        border_argb: pixel(g),
        ring_px: 0.0,
        ring_argb: 0,
    }
}

/// A child frame of the random scenes: a child node, with one window layer (id 100 + id) inset by 2 px.
#[derive(Clone, Copy)]
struct Kid {
    id: u64,
    parent: u64,
    rect: Rect,
    visible: bool,
}

impl Kid {
    fn window(&self) -> Rect {
        Rect::new(
            Px(self.rect.x + 2),
            Px(self.rect.y + 2),
            Px(self.rect.w - 4),
            Px(self.rect.h - 4),
        )
    }

    fn put(&self, s: &mut Scene, scale: f64) {
        s.upsert(&desc(
            self.id,
            self.parent,
            3,
            self.rect,
            scale,
            self.visible,
        ))
        .unwrap();
        s.upsert(&desc(100 + self.id, self.id, 2, self.window(), scale, true))
            .unwrap();
    }
}

#[test]
fn composing_the_damage_equals_composing_everything() {
    const W: i32 = 96;
    const H: i32 = 72;
    const ROOT_WINDOW: u64 = 99;
    let all = Rect::new(Px(0), Px(0), Px(W), Px(H));
    let root_window = Rect::new(Px(4), Px(4), Px(W - 8), Px(H - 16));
    let mut shadows = ShadowCache::new();
    let rand_rect = |g: &mut XorShift| {
        Rect::new(
            Px(g.below(W as u32 + 16) as i32 - 16),
            Px(g.below(H as u32 + 16) as i32 - 16),
            Px(1 + g.below(48) as i32),
            Px(1 + g.below(40) as i32),
        )
    };
    for seed in 1..=500u64 {
        let mut g = XorShift::new(seed);
        let scale = if g.below(2) == 0 { 1.0 } else { 2.0 };
        let (mut s, mut f) = (Scene::default(), Frames::new());
        let mut src: BTreeMap<u64, Buf> = BTreeMap::new();
        s.upsert(&desc(ROOT, 0, 1, all, scale, true)).unwrap();
        s.upsert(&desc(ROOT_WINDOW, ROOT, 2, root_window, scale, true))
            .unwrap();
        src.insert(ROOT, Buf::random(&mut g, W, H));
        let mut kids: Vec<Kid> = Vec::new();
        for i in 0..1 + g.below(4) as u64 {
            let parent = if i > 0 && g.below(3) == 0 {
                10 + g.below(i as u32) as u64
            } else {
                ROOT
            };
            let k = Kid {
                id: 10 + i,
                parent,
                rect: rand_rect(&mut g),
                visible: g.below(5) != 0,
            };
            k.put(&mut s, scale);
            src.insert(k.id, Buf::random(&mut g, k.rect.w, k.rect.h));
            if g.below(3) != 0 {
                s.set_chrome(k.id, Some(rand_chrome(&mut g))).unwrap();
            }
            kids.push(k);
        }
        s.commit(ROOT, &mut f);
        let mut out = Buf::random(&mut g, W, H);
        run(&s, &mut out, scale, &[all], &src, &mut shadows);
        for round in 0..4 {
            for _ in 0..1 + g.below(3) {
                let pick = g.below(8);
                if kids.is_empty() && pick != 3 && pick != 4 {
                    continue;
                }
                let i = g.below(kids.len().max(1) as u32) as usize;
                match pick {
                    // move or resize; a new size is a new surface
                    0 => {
                        let k = &mut kids[i];
                        let r = rand_rect(&mut g);
                        if (r.w, r.h) != (k.rect.w, k.rect.h) {
                            src.insert(k.id, Buf::random(&mut g, r.w, r.h));
                        }
                        k.rect = r;
                        k.put(&mut s, scale);
                    }
                    1 => {
                        kids[i].visible = !kids[i].visible;
                        kids[i].put(&mut s, scale);
                    }
                    2 => {
                        let c = (g.below(4) != 0).then(|| rand_chrome(&mut g));
                        s.set_chrome(kids[i].id, c).unwrap();
                    }
                    // a frame draws
                    3 => {
                        let id = if kids.is_empty() || g.below(3) == 0 {
                            ROOT
                        } else {
                            kids[i].id
                        };
                        let b = src.get_mut(&id).unwrap();
                        let r = Rect::new(
                            Px(g.below(b.w as u32 + 4) as i32 - 2),
                            Px(g.below(b.h as u32 + 4) as i32 - 2),
                            Px(1 + g.below(16) as i32),
                            Px(1 + g.below(16) as i32),
                        );
                        b.paint(&mut g, r);
                        f.entry(id).or_default().add(r);
                    }
                    // a frame scrolls one of its windows (frame coordinates)
                    4 => {
                        let (id, window, area) = if kids.is_empty() || g.below(3) == 0 {
                            (ROOT, ROOT_WINDOW, root_window)
                        } else {
                            let k = &kids[i];
                            let w = k.window();
                            (k.id, 100 + k.id, w.translate(Px(-k.rect.x), Px(-k.rect.y)))
                        };
                        if area.is_empty() {
                            continue;
                        }
                        let dy = (1 + g.below((area.h as u32 / 2).max(1)) as i32)
                            * if g.below(2) == 0 { 1 } else { -1 };
                        let exposed = src.get_mut(&id).unwrap().scroll(&mut g, area, dy);
                        let d = f.entry(id).or_default();
                        d.scroll(area, exposed);
                        d.scrolled(window);
                    }
                    5 => {
                        let id = kids[i].id;
                        if g.below(2) == 0 {
                            s.raise(id).unwrap();
                        } else {
                            s.lower(id).unwrap();
                        }
                    }
                    6 => {
                        let j = g.below(kids.len() as u32 + 1) as usize;
                        let parent = kids.get(j).map_or(ROOT, |k| k.id);
                        if s.reparent(kids[i].id, parent).is_ok() {
                            kids[i].parent = parent;
                        }
                    }
                    _ => {
                        s.remove(kids[i].id);
                        let live = s.list().to_vec();
                        kids.retain(|k| live.contains(&k.id));
                    }
                }
            }
            let damage = s.commit(ROOT, &mut f).to_vec();
            run(&s, &mut out, scale, &damage, &src, &mut shadows);
            let mut want = Buf::random(&mut g, W, H);
            run(&s, &mut want, scale, &[all], &src, &mut shadows);
            if let Some((x, y, got, all_px)) = first_difference(&out, &want) {
                panic!(
                    "seed {seed} round {round}: pixel {x},{y} is {got:08x}, composing everything gives \
                         {all_px:08x}; damage {damage:?}"
                );
            }
        }
    }
}

#[test]
fn scroll_op_compose_equals_scrolled_content() {
    let (w, h, scale) = (160, 120, 2.0);
    let all = Rect::new(Px(0), Px(0), Px(w), Px(h));
    let mut g = XorShift::new(7);
    let (mut s, mut f) = (Scene::default(), Frames::new());
    let mut shadows = ShadowCache::new();
    let mut src: BTreeMap<u64, Buf> = BTreeMap::new();
    s.upsert(&desc(ROOT, 0, 1, all, scale, true)).unwrap();
    let win = Rect::new(Px(8), Px(8), Px(144), Px(96));
    s.upsert(&desc(50, ROOT, 2, win, scale, true)).unwrap();
    // a chromed popup over the window, with a window of its own
    let pop = Rect::new(Px(90), Px(20), Px(60), Px(40));
    s.upsert(&desc(10, ROOT, 3, pop, scale, true)).unwrap();
    s.set_chrome(
        10,
        Some(Chrome {
            radius_px: 8.0,
            blur_px: 6.0,
            offset_y: 3.0,
            shadow_opacity: 0.4,
            shadow_argb: crate::testkit::argb(mot::Token::Gap),
            border_px: 2.0,
            border_argb: crate::testkit::argb(mot::Token::AccentFill),
            ring_px: 0.0,
            ring_argb: 0,
            ..Chrome::default()
        }),
    )
    .unwrap();
    let pwin = Rect::new(Px(92), Px(22), Px(56), Px(36));
    s.upsert(&desc(51, 10, 2, pwin, scale, true)).unwrap();
    src.insert(ROOT, Buf::random(&mut g, w, h));
    src.insert(10, Buf::random(&mut g, pop.w, pop.h));
    s.commit(ROOT, &mut f);
    let mut out = Buf::new(w, h, 0);
    run(&s, &mut out, scale, &[all], &src, &mut shadows);

    // the root's window scrolls up 12 rows; the popup's window down 5 (in the popup's coordinates)
    let before = src[&ROOT].clone();
    let dy = 12;
    let exposed = src.get_mut(&ROOT).unwrap().scroll(&mut g, win, -dy);
    let d = f.entry(ROOT).or_default();
    d.scroll(win, exposed);
    d.scrolled(50);
    let local = pwin.translate(Px(-pop.x), Px(-pop.y));
    let exposed = src.get_mut(&10).unwrap().scroll(&mut g, local, 5);
    let d = f.entry(10).or_default();
    d.scroll(local, exposed);
    d.scrolled(51);
    let damage = s.commit(ROOT, &mut f).to_vec();
    assert!(covers(&damage, win) && covers(&damage, pwin), "{damage:?}");
    run(&s, &mut out, scale, &damage, &src, &mut shadows);

    // beside the popup and its shadow the window shows its content 12 rows up
    let popup = s.committed().iter().find(|p| p.id == 10).unwrap().bounds;
    for y in win.y..win.y + win.h - dy {
        for x in win.x..win.x + win.w {
            if !popup.contains(Px(x), Px(y)) {
                assert_eq!(out.at(x, y), before.at(x, y + dy), "pixel {x},{y}");
            }
        }
    }
    // and the whole picture is the scrolled sources composed whole
    let mut want = Buf::new(w, h, 0);
    run(&s, &mut want, scale, &[all], &src, &mut shadows);
    assert_eq!(first_difference(&out, &want), None);
}

/// A layer's chrome ring (a child frame's `ring'): a line just outside its rounded rectangle, over what lies
/// beneath; the layer's own pixels are a plain copy and nothing lies past the ring.
#[test]
fn a_chrome_ring_lies_just_outside_the_layer() {
    let (w, h, scale) = (64, 48, 1.0);
    let all = Rect::new(Px(0), Px(0), Px(w), Px(h));
    let mut g = XorShift::new(31);
    let (mut s, mut f) = (Scene::default(), Frames::new());
    let b = Rect::new(Px(12), Px(10), Px(36), Px(26));
    s.upsert(&desc(ROOT, 0, 1, all, scale, true)).unwrap();
    s.upsert(&desc(20, ROOT, 3, b, scale, true)).unwrap();
    let ring = Chrome {
        radius_px: 6.0,
        ring_px: 1.0,
        ring_argb: crate::testkit::argb_alpha(mot::Token::Gap, 0x73),
        ..Chrome::default()
    };
    s.set_chrome(20, Some(ring)).unwrap();
    s.commit(ROOT, &mut f);
    assert_eq!(
        crate::scene::bounds(b, Some(&ring)),
        Rect::new(Px(11), Px(9), Px(38), Px(28))
    );
    let mut src: BTreeMap<u64, Buf> = BTreeMap::new();
    src.insert(ROOT, Buf::random(&mut g, w, h));
    src.insert(20, Buf::random(&mut g, b.w, b.h));
    let mut out = Buf::new(w, h, 0);
    run(&s, &mut out, scale, &[all], &src, &mut ShadowCache::new());
    // the straight sides, one pixel out: darker than what lies beneath
    for (x, y) in [(30, 9), (30, 36), (11, 22), (48, 22)] {
        assert_ne!(out.at(x, y), src[&ROOT].at(x, y), "ring pixel {x},{y}");
    }
    // two pixels out: what lies beneath
    for (x, y) in [(30, 8), (30, 37), (10, 22), (49, 22)] {
        assert_eq!(out.at(x, y), src[&ROOT].at(x, y), "beneath pixel {x},{y}");
    }
    // inside, away from the corners: the layer's own pixels
    for (x, y) in [(30, 10), (30, 35), (12, 22), (47, 22)] {
        assert_eq!(
            out.at(x, y),
            src[&20].at(x - b.x, y - b.y),
            "layer pixel {x},{y}"
        );
    }
    // no ring: nothing outside the layer
    s.set_chrome(
        20,
        Some(Chrome {
            ring_argb: 0,
            ..ring
        }),
    )
    .unwrap();
    s.commit(ROOT, &mut f);
    let mut out = Buf::new(w, h, 0);
    run(&s, &mut out, scale, &[all], &src, &mut ShadowCache::new());
    assert_eq!(out.at(30, 9), src[&ROOT].at(30, 9));
}

#[test]
fn no_chrome_is_a_plain_copy() {
    let (w, h, scale) = (64, 48, 1.0);
    let all = Rect::new(Px(0), Px(0), Px(w), Px(h));
    let mut g = XorShift::new(3);
    let (mut s, mut f) = (Scene::default(), Frames::new());
    let mut shadows = ShadowCache::new();
    let (a, b) = (
        Rect::new(Px(10), Px(8), Px(20), Px(16)),
        Rect::new(Px(30), Px(20), Px(25), Px(20)),
    );
    s.upsert(&desc(ROOT, 0, 1, all, scale, true)).unwrap();
    s.upsert(&desc(10, ROOT, 3, a, scale, true)).unwrap();
    s.upsert(&desc(
        11,
        10,
        2,
        Rect::new(Px(10), Px(8), Px(20), Px(12)),
        scale,
        true,
    ))
    .unwrap();
    s.upsert(&desc(20, ROOT, 3, b, scale, true)).unwrap();
    // all-zero chrome: no radius, no shadow, no border
    s.set_chrome(20, Some(Chrome::default())).unwrap();
    s.commit(ROOT, &mut f);
    let mut src: BTreeMap<u64, Buf> = BTreeMap::new();
    src.insert(ROOT, Buf::random(&mut g, w, h));
    src.insert(10, Buf::random(&mut g, a.w, a.h));
    src.insert(20, Buf::random(&mut g, b.w, b.h));
    // a source no layer names is ignored
    src.insert(77, Buf::random(&mut g, 8, 8));

    // the sources copied in stacking order, translucent pixels included
    let mut want = src[&ROOT].clone();
    for (id, r) in [(10, a), (20, b)] {
        for y in 0..r.h {
            for x in 0..r.w {
                want.set(r.x + x, r.y + y, src[&id].at(x, y));
            }
        }
    }
    let garbage = Buf::random(&mut g, w, h);
    let mut out = garbage.clone();
    assert_eq!(run(&s, &mut out, scale, &[all], &src, &mut shadows), 3);
    assert_eq!(first_difference(&out, &want), None);

    // within overlapping clips: those pixels, once; the rest stays as it was
    let clips = [
        Rect::new(Px(5), Px(5), Px(30), Px(20)),
        Rect::new(Px(20), Px(15), Px(20), Px(20)),
    ];
    let mut out = garbage.clone();
    run(&s, &mut out, scale, &clips, &src, &mut shadows);
    for y in 0..h {
        for x in 0..w {
            let inside = clips.iter().any(|c| c.contains(Px(x), Px(y)));
            let expect = if inside {
                want.at(x, y)
            } else {
                garbage.at(x, y)
            };
            assert_eq!(out.at(x, y), expect, "pixel {x},{y}");
        }
    }
}

#[test]
fn scale_mismatch_is_refused() {
    let r = 8301;
    let (w, h) = (32, 24);
    assert_eq!(glitnir_root_new(r), GLITNIR_OK);
    let layer = desc(r, 0, 1, Rect::new(Px(0), Px(0), Px(w), Px(h)), 2.0, true);
    assert_eq!(unsafe { glitnir_layer_upsert(r, &layer) }, GLITNIR_OK);
    let mut committed = crate::ffi::CommitOut {
        rects: std::ptr::null(),
        n: 0,
    };
    assert_eq!(unsafe { glitnir_commit(r, &mut committed) }, GLITNIR_OK);
    let root_px = vec![0xff10_2030u32; (w * h) as usize];
    let mut out = vec![0u32; (w * h) as usize];
    let target = Target {
        pixels: out.as_mut_ptr().cast(),
        stride: w * 4,
        width: w,
        height: h,
        origin_x: 0,
        origin_y: 0,
        scale: 2.0,
    };
    let source = |scale| Source {
        layer: r,
        pixels: root_px.as_ptr().cast(),
        stride: w * 4,
        width: w,
        height: h,
        scale,
    };
    let clip = [Rect::new(Px(0), Px(0), Px(w), Px(h))];
    let call = |t: &Target, s: &Source| unsafe { glitnir_compose(r, t, clip.as_ptr(), 1, s, 1) };

    // a source at scale 1 into a scale-2 target: refused, nothing drawn
    assert_eq!(call(&target, &source(1.0)), GLITNIR_E_STATE);
    assert!(out.iter().all(|&p| p == 0));
    // the same scale: composed
    assert_eq!(call(&target, &source(2.0)), GLITNIR_OK);
    assert_eq!(out, root_px);
    // the time it took and the layers it drew reach the next record, once
    let mut e = StatsEntry {
        t_draw_end_ns: 50_000_000_000,
        ..StatsEntry::default()
    };
    fill_stats(r, &mut e);
    assert_eq!((e.layers, e.t_compose_end_ns), (1, 50_000_000_000));
    assert!(e.t_compose_start_ns > 0 && e.t_compose_start_ns < e.t_compose_end_ns);
    let mut again = StatsEntry::default();
    fill_stats(r, &mut again);
    assert_eq!(again, StatsEntry::default());

    // no scene; no target; a stride shorter than a row or not whole pixels; clips missing
    let ok = source(2.0);
    let compose_into =
        |root, t: *const Target| unsafe { glitnir_compose(root, t, clip.as_ptr(), 1, &ok, 1) };
    assert_eq!(
        compose_into(r + 1, std::ptr::from_ref(&target)),
        GLITNIR_E_STATE
    );
    assert_eq!(compose_into(r, std::ptr::null()), GLITNIR_E_ARG);
    for stride in [w * 4 - 4, w * 4 + 2] {
        let bad = Target { stride, ..target };
        assert_eq!(compose_into(r, std::ptr::from_ref(&bad)), GLITNIR_E_ARG);
    }
    assert_eq!(
        unsafe { glitnir_compose(r, &target, std::ptr::null(), 1, &ok, 1) },
        GLITNIR_E_ARG
    );
    assert_eq!(glitnir_root_drop(r), GLITNIR_OK);
    assert_eq!(glitnir_damage_forget(r), GLITNIR_OK);
    forget(r);
}

fn put_sprite(key: u64, b: &Buf) {
    let rc = unsafe { glitnir_decor_sprite_put(key, b.px.as_ptr().cast(), b.w * 4, b.w, b.h) };
    assert_eq!(rc, GLITNIR_OK);
}

fn ffi_sources(sources: &BTreeMap<u64, Buf>) -> Vec<Source> {
    sources
        .iter()
        .map(|(&layer, b)| Source {
            layer,
            pixels: b.px.as_ptr().cast(),
            stride: b.w * 4,
            width: b.w,
            height: b.h,
            scale: 1.0,
        })
        .collect()
}

/// The native shell keeps its windows' anchors on the frame's one layer: the label is placed there, damages its
/// bounds and goes over the frame's pixels.
#[test]
fn a_label_on_the_frame_layer_goes_over_its_pixels() {
    const W: i32 = 64;
    const H: i32 = 48;
    let mut s = Scene::default();
    let mut frames = crate::damage::Frames::new();
    let up = desc(1, 0, 1, Rect::new(Px(0), Px(0), Px(W), Px(H)), 1.0, true);
    s.upsert(&up).unwrap();
    let mut sprites = Sprites::new();
    sprites.put(7, vec![0xffff_8000; 12 * 6], 12, 6);
    let sprites = std::sync::Arc::new(sprites);
    s.commit_with(1, &mut frames, &sprites);
    let a = Anchor {
        glyph: Rect::new(Px(16), Px(24), Px(8), Px(12)),
        clip: Rect::new(Px(0), Px(0), Px(W), Px(H)),
        sprite: 7,
        row_top: 0,
    };
    s.decor_put(1, &a).unwrap();
    let damage = s.commit_with(1, &mut frames, &sprites).to_vec();
    let pill = Rect::new(Px(16), Px(18), Px(12), Px(6));
    assert!(
        damage.iter().any(|r| !r.intersect(&pill).is_empty()),
        "{damage:?}"
    );
    let src = Buf::new(W, H, 0xff20_2020);
    let mut out = Buf::new(W, H, 0);
    let drawn = compose_committed(
        &s.snapshot(),
        &mut Composer::new(),
        &mut out.target(1.0),
        &[Rect::new(Px(0), Px(0), Px(W), Px(H))],
        &[src.source(1, 1.0)],
    );
    assert_eq!(drawn, Ok(1));
    assert_eq!(out.at(16, 18), 0xffff_8000, "the pill");
    assert_eq!(out.at(16, 24), 0xff20_2020, "the glyph below it");
}

#[test]
fn committed_compose_equals_locked_compose() {
    // Random scenes with chrome and labels, built through the C ABI.  What `glitnir_compose` draws right after a
    // commit (the host composing under its own thread, as pgtk does) equals what the commit's snapshot draws
    // after the host has moved on: layers moved and re-chromed, anchors dropped, sprites replaced.
    const W: i32 = 96;
    const H: i32 = 72;
    let all = Rect::new(Px(0), Px(0), Px(W), Px(H));
    for seed in 1..=60u64 {
        let mut g = XorShift::new(seed);
        let root = 870_000 + seed * 100;
        let win = root + 1;
        // two keys for every seed, so the shared sprite cache keeps the other tests' sprites
        let keys = [0x8700_0001, 0x8700_0002];
        assert_eq!(glitnir_root_new(root), GLITNIR_OK);
        let upsert = |id, parent, kind, rect| {
            let d = desc(id, parent, kind, rect, 1.0, true);
            assert_eq!(unsafe { glitnir_layer_upsert(root, &d) }, GLITNIR_OK);
        };
        upsert(root, 0, 1, all);
        upsert(win, root, 2, Rect::new(Px(4), Px(4), Px(W - 8), Px(H - 16)));
        let mut src: BTreeMap<u64, Buf> = BTreeMap::new();
        src.insert(root, Buf::random(&mut g, W, H));
        let mut kids: Vec<(u64, Rect)> = Vec::new();
        for i in 0..1 + g.below(3) as u64 {
            let id = root + 10 + i;
            let r = Rect::new(
                Px(g.below(W as u32) as i32 - 8),
                Px(g.below(H as u32) as i32 - 8),
                Px(8 + g.below(40) as i32),
                Px(8 + g.below(30) as i32),
            );
            upsert(id, root, 3, r);
            src.insert(id, Buf::random(&mut g, r.w, r.h));
            kids.push((id, r));
        }
        let change = |g: &mut XorShift, kids: &[(u64, Rect)]| {
            for _ in 0..1 + g.below(4) {
                let (id, r) = kids[g.below(kids.len() as u32) as usize];
                match g.below(5) {
                    // a move keeps the size, so the sources stay valid
                    0 => upsert(id, root, 3, r.translate(Px(g.below(9) as i32 - 4), Px(3))),
                    1 => {
                        let c = rand_chrome(g);
                        let rc = unsafe { glitnir_layer_set_chrome(root, id, &c) };
                        assert_eq!(rc, GLITNIR_OK);
                    }
                    2 => {
                        let key = keys[g.below(2) as usize];
                        let (sw, sh) = (4 + g.below(12) as i32, 3 + g.below(6) as i32);
                        put_sprite(key, &Buf::random(g, sw, sh));
                    }
                    3 => {
                        let cell = |c: u32, r: u32| {
                            Rect::new(Px(c as i32 * 8), Px(r as i32 * 12), Px(8), Px(12))
                        };
                        let a = Anchor {
                            glyph: cell(g.below(10), 1 + g.below(4)),
                            clip: Rect::new(Px(0), Px(0), Px(W - 8), Px(H - 16)),
                            sprite: keys[g.below(2) as usize],
                            row_top: 0,
                        };
                        assert_eq!(unsafe { glitnir_decor_put(root, win, &a) }, GLITNIR_OK);
                    }
                    _ => assert_eq!(glitnir_decor_drop_all(root, win), GLITNIR_OK),
                }
            }
        };
        for key in keys {
            put_sprite(key, &Buf::random(&mut g, 10, 5));
        }
        let sources = ffi_sources(&src);
        let views: Vec<SourceView> = src.iter().map(|(&id, b)| b.source(id, 1.0)).collect();
        let mut k = Composer::new();
        for round in 0..4 {
            change(&mut g, &kids);
            let mut out = crate::ffi::CommitOut {
                rects: std::ptr::null(),
                n: 0,
            };
            assert_eq!(unsafe { glitnir_commit(root, &mut out) }, GLITNIR_OK);
            let mut locked = Buf::new(W, H, 0);
            let t = Target {
                pixels: locked.px.as_mut_ptr().cast(),
                stride: W * 4,
                width: W,
                height: H,
                origin_x: 0,
                origin_y: 0,
                scale: 1.0,
            };
            let rc = unsafe { glitnir_compose(root, &t, &all, 1, sources.as_ptr(), sources.len()) };
            assert_eq!(rc, GLITNIR_OK);
            let snap = crate::scene::committed(root).unwrap();
            change(&mut g, &kids);
            let mut later = Buf::new(W, H, 0);
            compose_committed(&snap, &mut k, &mut later.target(1.0), &[all], &views).unwrap();
            if let Some((x, y, a, b)) = first_difference(&later, &locked) {
                panic!(
                    "seed {seed} round {round}: pixel {x},{y} is {a:08x}, composed at the commit {b:08x}"
                );
            }
        }
        assert_eq!(glitnir_root_drop(root), GLITNIR_OK);
        for id in std::iter::once(root).chain(kids.iter().map(|k| k.0)) {
            assert_eq!(glitnir_damage_forget(id), GLITNIR_OK);
        }
        forget(root);
    }
}

#[test]
fn no_global_lock_during_compose() {
    // a 4K root with a chromed popup, committed; thread A composes it and is held inside the compose until the
    // host has drawn: a lock held across the compose would block the host until the gate's 5 s timeout
    let (w, h) = (3840, 2160);
    let root = 8801;
    let pop = Rect::new(Px(800), Px(500), Px(1280), Px(800));
    assert_eq!(glitnir_root_new(root), GLITNIR_OK);
    for (id, kind, r) in [
        (root, 1, Rect::new(Px(0), Px(0), Px(w), Px(h))),
        (root + 1, 3, pop),
    ] {
        let d = desc(id, if id == root { 0 } else { root }, kind, r, 1.0, true);
        assert_eq!(unsafe { glitnir_layer_upsert(root, &d) }, GLITNIR_OK);
    }
    let mut g = XorShift::new(11);
    let c = rand_chrome(&mut g);
    assert_eq!(
        unsafe { glitnir_layer_set_chrome(root, root + 1, &c) },
        GLITNIR_OK
    );
    let (_, snap) = crate::damage::commit_snapshot(root).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let a = saman::spawn_thread("glitnir-test", move || {
        crate::mark_compose_thread();
        let root_px = Buf::new(w, h, 0xfff0_f0f0);
        let popup = Buf::new(pop.w, pop.h, 0xff20_2428);
        let sources = [root_px.source(root, 1.0), popup.source(root + 1, 1.0)];
        let mut out = Buf::new(w, h, 0);
        let mut k = Composer::new();
        k.gate = Some(gate);
        tx.send(()).unwrap();
        compose_committed(
            &snap,
            &mut k,
            &mut out.target(1.0),
            &[Rect::new(Px(0), Px(0), Px(w), Px(h))],
            &sources,
        )
    })
    .unwrap();
    rx.recv().unwrap();
    // A is inside its compose; the host goes on drawing into the same root
    stund::sleep_blocking(Duration::from_millis(5));
    let t0 = Instant::now();
    for i in 0..1000 {
        crate::damage::with(root, |d| {
            d.add(Rect::new(Px(i % 640), Px(i / 640), Px(1), Px(1)))
        });
    }
    let took = t0.elapsed();
    release.send(()).unwrap();
    assert_eq!(a.join().unwrap(), Ok(2));
    assert_eq!(glitnir_root_drop(root), GLITNIR_OK);
    for id in [root, root + 1] {
        assert_eq!(glitnir_damage_forget(id), GLITNIR_OK);
    }
    assert!(
        took < Duration::from_secs(1),
        "1000 damage calls took {took:?}"
    );
}

/// A child frame's scene: its one layer at `rect`, with `chrome`.
fn kid_scene(rect: Rect, chrome: Option<Chrome>) -> Scene {
    let (mut s, mut f) = (Scene::default(), Frames::new());
    s.upsert(&desc(ROOT, 0, 1, rect, 1.0, true)).unwrap();
    s.set_chrome(ROOT, chrome).unwrap();
    s.commit(ROOT, &mut f);
    s
}

fn with_extras(s: &Scene, x: &Extras, content: &Buf, out: &mut Buf, clips: &[Rect]) {
    compose_committed_with(
        &s.snapshot(),
        &mut Composer::new(),
        &mut out.target(1.0),
        clips,
        &[content.source(ROOT, 1.0)],
        x,
    )
    .unwrap();
}

/// The blurred `parent` for a layer lying at `region` in it.
fn blurred(parent: &Buf, region: Rect, sigma: f32) -> Backdrop {
    let mut b = Backdrop::new();
    let size = (parent.w, parent.h);
    assert_eq!(
        b.update(&parent.px, parent.w as usize, size, region, sigma, 1.0, &[]),
        Some(region)
    );
    b
}

#[test]
fn backdrop_under_content_inside_corners() {
    const BENEATH: u32 = 0xff40_80c0;
    let (surface, rect) = (
        Rect::new(Px(0), Px(0), Px(48), Px(48)),
        Rect::new(Px(8), Px(8), Px(32), Px(32)),
    );
    let chrome = Chrome {
        radius_px: 8.0,
        blur_px: 6.0,
        shadow_opacity: 0.5,
        shadow_argb: crate::testkit::argb(mot::Token::Gap),
        ..Chrome::default()
    };
    let s = kid_scene(rect, Some(chrome));
    let parent = Buf::new(96, 96, BENEATH);
    let b = blurred(&parent, Rect::new(Px(20), Px(30), Px(32), Px(32)), 8.0);
    let x = Extras {
        backdrop: Some((&b, ROOT)),
    };
    let content = Buf::new(32, 32, 0x8080_8080);
    let mut out = Buf::new(48, 48, 0);
    with_extras(&s, &x, &content, &mut out, &[surface]);
    // the middle: half white OVER the flat backdrop
    let over = |c: u32| 0x80 + (c * 0x7f + 127) / 255;
    let middle = out.at(24, 24);
    for (i, c) in [0xc0, 0x80, 0x40].into_iter().enumerate() {
        let got = (middle >> (8 * i)) & 0xff;
        assert!(got.abs_diff(over(c)) <= 1, "channel {i}: {middle:08x}");
    }
    assert_eq!(middle >> 24, 0xff);
    // past the rounded corner the backdrop is not drawn: a compose without one gives the same pixel
    let mut plain = Buf::new(48, 48, 0);
    with_extras(&s, &Extras::NONE, &content, &mut plain, &[surface]);
    assert_eq!(out.at(8, 8), plain.at(8, 8));
    assert_ne!(out.at(8, 8) >> 24, 0xff);
    assert_eq!(out.at(2, 24), plain.at(2, 24), "the shadow is the same");
    // the edge of the disc takes some of each
    let edge = (out.at(10, 10) >> 24, plain.at(10, 10) >> 24);
    assert!(edge.0 > edge.1, "{edge:?}");
}

#[test]
fn extras_none_equals_compose_committed() {
    const W: i32 = 64;
    const H: i32 = 48;
    let all = Rect::new(Px(0), Px(0), Px(W), Px(H));
    for seed in 1..=100 {
        let mut g = XorShift::new(seed);
        let rect = Rect::new(Px(6), Px(5), Px(40), Px(30));
        let s = kid_scene(rect, Some(rand_chrome(&mut g)));
        let content = Buf::random(&mut g, rect.w, rect.h);
        let parent = Buf::random(&mut g, 96, 96);
        let garbage = Buf::random(&mut g, W, H);
        let (mut a, mut b, mut c) = (garbage.clone(), garbage.clone(), garbage);
        let mut shadows = ShadowCache::new();
        let views = [content.source(ROOT, 1.0)];
        let scene = s.committed();
        compose(
            kernels(),
            scene,
            &mut a.target(1.0),
            &[all],
            &views,
            &mut shadows,
        )
        .unwrap();
        with_extras(&s, &Extras::NONE, &content, &mut b, &[all]);
        assert_eq!(first_difference(&a, &b), None, "seed {seed}");
        // a backdrop for a layer that is not here draws nothing
        let beneath = blurred(&parent, rect, 8.0);
        let x = Extras {
            backdrop: Some((&beneath, ROOT + 1)),
        };
        with_extras(&s, &x, &content, &mut c, &[all]);
        assert_eq!(first_difference(&a, &c), None, "seed {seed}");
    }
}

/// The key property with a backdrop: a change beneath, or in the layer, composed within what it damaged, equals
/// composing everything.  (A surface is cleared where it is composed: nothing lies under a child frame's layer.)
#[test]
fn damage_only_equals_full_with_backdrop() {
    const W: i32 = 64;
    const H: i32 = 48;
    let all = Rect::new(Px(0), Px(0), Px(W), Px(H));
    let clear = |b: &mut Buf, clips: &[Rect]| {
        for c in clips {
            let c = c.intersect(&all);
            for y in c.y..c.y + c.h {
                b.px[(y * W + c.x) as usize..][..c.w as usize].fill(0);
            }
        }
    };
    for seed in 1..=200 {
        let mut g = XorShift::new(seed);
        let rect = Rect::new(
            Px(4 + g.below(8) as i32),
            Px(3 + g.below(6) as i32),
            Px(40),
            Px(30),
        );
        let chrome = (g.below(4) != 0).then(|| rand_chrome(&mut g));
        let s = kid_scene(rect, chrome);
        let mut content = Buf::random(&mut g, rect.w, rect.h);
        let mut parent = Buf::random(&mut g, 96, 80);
        // the region may hang over the parent's edge
        let region = Rect::new(
            Px(g.below(96) as i32 - 20),
            Px(g.below(80) as i32 - 16),
            Px(rect.w),
            Px(rect.h),
        );
        let sigma = [4.0, 8.0, 10.5][g.below(3) as usize];
        let mut b = Backdrop::new();
        let size = (parent.w, parent.h);
        b.update(&parent.px, 96, size, region, sigma, 1.0, &[]);
        let mut out = Buf::new(W, H, 0);
        with_extras(
            &s,
            &Extras {
                backdrop: Some((&b, ROOT)),
            },
            &content,
            &mut out,
            &[all],
        );
        for round in 0..6 {
            let mut clips = Vec::new();
            if g.below(2) == 0 {
                let r = Rect::new(
                    Px(g.below(96) as i32),
                    Px(g.below(80) as i32),
                    Px(1 + g.below(30) as i32),
                    Px(1 + g.below(30) as i32),
                );
                parent.paint(&mut g, r);
                let changed = b.update(&parent.px, 96, size, region, sigma, 1.0, &[r]);
                let to_layer = (rect.x - region.x, rect.y - region.y);
                clips.extend(changed.map(|c| c.translate(Px(to_layer.0), Px(to_layer.1))));
            } else {
                let r = Rect::new(
                    Px(g.below(40) as i32),
                    Px(g.below(30) as i32),
                    Px(1 + g.below(12) as i32),
                    Px(1 + g.below(12) as i32),
                );
                content.paint(&mut g, r);
                clips.push(r.translate(Px(rect.x), Px(rect.y)));
            }
            let x = Extras {
                backdrop: Some((&b, ROOT)),
            };
            clear(&mut out, &clips);
            with_extras(&s, &x, &content, &mut out, &clips);
            let mut want = Buf::new(W, H, 0);
            with_extras(&s, &x, &content, &mut want, &[all]);
            if let Some(d) = first_difference(&out, &want) {
                panic!("seed {seed} round {round}: {d:?}; clips {clips:?}");
            }
        }
    }
}

#[test]
#[ignore = "a bench: it runs on the bench machine; never a CI gate"]
fn compose_bench_fits_budget() {
    // a 640×400 logical popup at scale 2 with the default look (radius 8, blur 16, offset (0, 6), opacity 0.35;
    // a 1 px border) shows on a 2880×1800 root: the damage is its bounds, composed with the baseline kernels
    let (w, h, scale) = (2880, 1800, 2.0);
    let pop = Rect::new(Px(800), Px(500), Px(1280), Px(800));
    let (mut s, mut f) = (Scene::default(), Frames::new());
    s.upsert(&desc(
        ROOT,
        0,
        1,
        Rect::new(Px(0), Px(0), Px(w), Px(h)),
        scale,
        true,
    ))
    .unwrap();
    s.commit(ROOT, &mut f);
    s.upsert(&desc(10, ROOT, 3, pop, scale, true)).unwrap();
    s.set_chrome(
        10,
        Some(Chrome {
            radius_px: 16.0,
            blur_px: 32.0,
            offset_x: 0.0,
            offset_y: 12.0,
            spread_px: 0.0,
            shadow_opacity: 0.35,
            shadow_argb: crate::testkit::argb(mot::Token::Gap),
            border_px: 2.0,
            border_argb: crate::testkit::argb(mot::Token::BorderStrong),
            ring_px: 0.0,
            ring_argb: 0,
        }),
    )
    .unwrap();
    let damage = s.commit(ROOT, &mut f).to_vec();
    let root = Buf::new(w, h, 0xfff0_f0f0);
    let popup = Buf::new(pop.w, pop.h, 0xff20_2428);
    let sources = [root.source(ROOT, scale), popup.source(10, scale)];
    let mut out = Buf::new(w, h, 0);
    let mut shadows = ShadowCache::new();
    let k = crate::kernels::baseline();
    let mut once = || {
        let t0 = Instant::now();
        let n = compose(
            k,
            s.committed(),
            &mut out.target(scale),
            &damage,
            &sources,
            &mut shadows,
        )
        .unwrap();
        assert_eq!(n, 2);
        t0.elapsed().as_secs_f64() * 1e3
    };
    once();
    let mut ms: Vec<f64> = (0..31).map(|_| once()).collect();
    ms.sort_by(f64::total_cmp);
    let (median, max) = (ms[ms.len() / 2], ms[ms.len() - 1]);
    annall::cli_err(&format!(
        "compose bench (baseline): median {median:.3} ms, max {max:.3} ms over {damage:?}"
    ))
    .unwrap_or_default();
    assert!(median <= 2.0, "median {median:.3} ms > 2 ms");
}

/// Window cards: the corners over what lies beneath the window, on the frame and on an own output that scrolls.
mod card {
    use super::*;
    use crate::committed::OutputFrame;
    use crate::kernels::corner_coverage;
    use crate::scene::{Card, card_corners};
    use kvardi::Px;

    const WIN: u64 = (1 << 63) | 7;
    const CARD: u64 = (1 << 62) | 7;
    /// A second window layer.
    const NEXT: u64 = (1 << 63) | 8;
    const BENEATH: u32 = 0xff11_2233;
    /// A ring at 60 %, premultiplied.
    const RING: u32 = 0x9926_3039;

    fn radius(r: f32) -> Chrome {
        Chrome {
            radius_px: r,
            ..Chrome::default()
        }
    }

    /// A W x H root at SCALE over FRONT's pixels, with window layer id at RECT, a card of radius R, committed.
    fn carded(w: i32, h: i32, scale: f64, id: u64, rect: Rect, r: f32) -> (Scene, Frames) {
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(
            ROOT,
            0,
            1,
            Rect::new(Px(0), Px(0), Px(w), Px(h)),
            scale,
            true,
        ))
        .unwrap();
        s.upsert(&desc(id, ROOT, 2, rect, scale, true)).unwrap();
        s.set_chrome(id, Some(radius(r))).unwrap();
        s.set_card(
            id,
            Some(Card {
                beneath_argb: BENEATH,
                ..Card::default()
            }),
        )
        .unwrap();
        s.commit(ROOT, &mut f);
        (s, f)
    }

    fn compose_all(s: &Scene, front: &Buf, scale: f64) -> Buf {
        let mut out = Buf::new(front.w, front.h, 0x5a5a_5a5a);
        let all = Rect::new(Px(0), Px(0), Px(front.w), Px(front.h));
        let mut src = BTreeMap::new();
        src.insert(ROOT, front.clone());
        run(s, &mut out, scale, &[all], &src, &mut ShadowCache::new());
        out
    }

    /// Compose S's committed scene into OUT, a buffer whose first pixel is root px AT, within CLIPS (root px).
    fn compose_at(
        s: &Scene,
        front: &Buf,
        scale: f64,
        out: &mut Buf,
        at: (i32, i32),
        clips: &[Rect],
    ) {
        let mut t = TargetView {
            data: &mut out.px,
            stride: out.w as usize,
            rect: Rect::new(Px(at.0), Px(at.1), Px(out.w), Px(out.h)),
            scale,
        };
        let views = [front.source(ROOT, scale)];
        compose_committed(&s.snapshot(), &mut Composer::new(), &mut t, clips, &views).unwrap();
    }

    fn area(rs: &[Rect]) -> u64 {
        rs.iter().map(Rect::area).sum()
    }

    fn output(s: &Scene, id: u64) -> OutputFrame {
        s.snapshot()
            .outputs
            .iter()
            .find(|o| o.layer == id)
            .cloned()
            .expect("an own output")
    }

    #[test]
    fn corner_shows_beneath() {
        for scale in [1.0, 2.0, 1.25] {
            let rect = Rect::new(Px(10), Px(10), Px(40), Px(30));
            let (s, _) = carded(64, 48, scale, WIN, rect, 8.0);
            let front = Buf::new(64, 48, 0xffaa_bbcc);
            let out = compose_all(&s, &front, scale);
            // the very corner pixels lie outside the disc; the middle is the frame's
            for (x, y) in [(10, 10), (49, 10), (10, 39), (49, 39)] {
                assert_eq!(out.at(x, y), BENEATH, "scale {scale}: corner {x},{y}");
            }
            assert_eq!(out.at(30, 25), 0xffaa_bbcc, "scale {scale}");
            // an arc pixel mixes the two
            let m = corner_coverage(8);
            // the top-left quadrant: the first 8 columns of the first 8 rows
            let i = (0..128)
                .find(|&i| i % 16 < 8 && m[i] > 0 && m[i] < 255)
                .unwrap();
            let (x, y) = (10 + (i % 16) as i32, 10 + (i / 16) as i32);
            let v = out.at(x, y);
            assert!(
                v != BENEATH && v != 0xffaa_bbcc,
                "scale {scale}: arc {x},{y} {v:08x}"
            );
        }
    }

    #[test]
    fn interior_is_copy() {
        let mut g = XorShift::new(11);
        let rect = Rect::new(Px(6), Px(5), Px(50), Px(36));
        let (s, _) = carded(64, 48, 1.0, WIN, rect, 9.0);
        let front = Buf::random(&mut g, 64, 48);
        let out = compose_all(&s, &front, 1.0);
        let p = s.committed().iter().find(|p| p.id == WIN).cloned().unwrap();
        let (r, squares) = card_corners(&p).unwrap();
        assert_eq!(r, 9);
        let inside = corner_coverage(r);
        let n = 2 * r as i32;
        for y in 0..48 {
            for x in 0..64 {
                let full = squares.iter().enumerate().all(|(i, q)| {
                    if !q.contains(Px(x), Px(y)) {
                        return true;
                    }
                    let (mx, my) = ((i as i32 % 2) * r as i32, (i as i32 / 2) * r as i32);
                    inside[((my + y - q.y) * n + mx + x - q.x) as usize] == 255
                });
                if full {
                    assert_eq!(out.at(x, y), front.at(x, y), "pixel {x},{y}");
                }
            }
        }
    }

    #[test]
    fn removed_restores_backing_pixels() {
        let mut g = XorShift::new(12);
        let rect = Rect::new(Px(6), Px(5), Px(50), Px(36));
        let (mut s, mut f) = carded(64, 48, 2.0, WIN, rect, 10.0);
        let front = Buf::random(&mut g, 64, 48);
        let mut out = compose_all(&s, &front, 2.0);
        assert_ne!(first_difference(&out, &front), None);
        s.set_card(WIN, None).unwrap();
        let damage = s.commit(ROOT, &mut f).to_vec();
        compose_at(&s, &front, 2.0, &mut out, (0, 0), &damage);
        assert_eq!(first_difference(&out, &front), None, "{damage:?}");
    }

    #[test]
    fn chrome_without_card_draws_nothing() {
        let mut g = XorShift::new(13);
        let (mut s, mut f) = carded(
            64,
            48,
            1.0,
            WIN,
            Rect::new(Px(6), Px(5), Px(50), Px(36)),
            10.0,
        );
        s.set_card(WIN, None).unwrap();
        s.commit(ROOT, &mut f);
        let front = Buf::random(&mut g, 64, 48);
        assert_eq!(
            first_difference(&compose_all(&s, &front, 1.0), &front),
            None
        );
        // a card is for window layers only
        assert_eq!(s.set_card(ROOT, Some(Card::default())), Err(GLITNIR_E_ARG));
        assert_eq!(s.set_card(404, None), Err(GLITNIR_E_ARG));
    }

    /// WIN at R on an 800x600 root, its own output, with a card of radius 10 or none; committed.
    fn own(r: Rect, card: bool) -> (Scene, Frames) {
        let (mut s, mut f) = carded(800, 600, 1.0, WIN, r, 10.0);
        if !card {
            s.set_card(WIN, None).unwrap();
        }
        s.set_output(WIN, true).unwrap();
        s.commit(ROOT, &mut f);
        (s, f)
    }

    #[test]
    fn output_scroll_damages_corners() {
        let r = Rect::new(Px(10), Px(20), Px(400), Px(300));
        let (mut s, mut f) = own(r, true);
        let exposed = Rect::new(Px(10), Px(304), Px(400), Px(16));
        s.scroll(ROOT, f.entry(ROOT).or_default(), WIN, r, -16, exposed);
        s.commit(ROOT, &mut f);
        let o = output(&s, WIN);
        assert_eq!((o.scroll, o.full), (-16, false));
        let want = [
            Rect::new(Px(0), Px(284), Px(400), Px(16)),
            // the corners where they are now
            Rect::new(Px(0), Px(0), Px(10), Px(10)),
            Rect::new(Px(390), Px(0), Px(10), Px(10)),
            Rect::new(Px(0), Px(290), Px(10), Px(10)),
            Rect::new(Px(390), Px(290), Px(10), Px(10)),
            // and where the scroll took the old bottom ones (the top ones left the view)
            Rect::new(Px(0), Px(274), Px(10), Px(10)),
            Rect::new(Px(390), Px(274), Px(10), Px(10)),
        ];
        for w in want {
            assert!(covers(&o.damage, w), "{w:?} not in {:?}", o.damage);
        }
        assert!(area(&o.damage) <= 400 * 16 + 8 * 100, "{:?}", o.damage);
    }

    #[test]
    fn output_scroll_without_card_is_unchanged() {
        let r = Rect::new(Px(10), Px(20), Px(400), Px(300));
        let (mut s, mut f) = own(r, false);
        s.scroll(
            ROOT,
            f.entry(ROOT).or_default(),
            WIN,
            r,
            -16,
            Rect::new(Px(10), Px(304), Px(400), Px(16)),
        );
        s.commit(ROOT, &mut f);
        let o = output(&s, WIN);
        assert!(covers(
            &o.damage,
            Rect::new(Px(0), Px(284), Px(400), Px(16))
        ));
        assert_eq!(area(&o.damage), 400 * 16, "{:?}", o.damage);
    }

    /// The look's card chrome at radius R: a soft shadow one px down.
    fn shadowed(r: f32) -> Chrome {
        Chrome {
            blur_px: 6.0,
            offset_y: 2.0,
            shadow_opacity: 0.45,
            shadow_argb: crate::testkit::argb(mot::Token::Gap),
            ..radius(r)
        }
    }

    fn rich(ring_px: u32, keep_out: &[Rect]) -> Card {
        Card {
            beneath_argb: BENEATH,
            ring_argb: RING,
            ring_px,
            keep_out: keep_out.into(),
            ..Card::default()
        }
    }

    /// A W x H root at SCALE with window layer WIN at RECT, chrome C and card K, committed.
    fn with_card(w: i32, h: i32, scale: f64, rect: Rect, c: Chrome, k: Card) -> (Scene, Frames) {
        let (mut s, mut f) = carded(w, h, scale, WIN, rect, c.radius_px);
        s.set_chrome(WIN, Some(c)).unwrap();
        s.set_card(WIN, Some(k)).unwrap();
        s.commit(ROOT, &mut f);
        (s, f)
    }

    /// Whether every pixel of R in A equals B's.
    fn same_in(a: &Buf, b: &Buf, r: Rect) -> bool {
        (r.y..r.y + r.h).all(|y| (r.x..r.x + r.w).all(|x| a.at(x, y) == b.at(x, y)))
    }

    /// The pixels of RECT the corner masks leave whole: the window's own, where nothing of the card may go.
    fn interior(rect: Rect, r: u32) -> Vec<(i32, i32)> {
        let inside = corner_coverage(r);
        let n = 2 * r as i32;
        let ri = r as i32;
        let mut out = Vec::new();
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                // the pixel's place in the 2r×2r mask, when it lies in a corner square
                let mx = if x < rect.x + ri {
                    Some(x - rect.x)
                } else if x >= rect.x + rect.w - ri {
                    Some(x - (rect.x + rect.w - ri) + ri)
                } else {
                    None
                };
                let my = if y < rect.y + ri {
                    Some(y - rect.y)
                } else if y >= rect.y + rect.h - ri {
                    Some(y - (rect.y + rect.h - ri) + ri)
                } else {
                    None
                };
                let whole = match (mx, my) {
                    (Some(mx), Some(my)) => inside[(my * n + mx) as usize] == 255,
                    _ => true,
                };
                if whole {
                    out.push((x, y));
                }
            }
        }
        out
    }

    /// A card drawn alone over a transparent image ([`card_overlay`]), then put over the frame's pixels, is what the
    /// compositor draws over them: the shadow and ring in the gap, a group's fill and the corners, within a step of
    /// rounding; inside the window, away from the corners, the overlay is transparent.
    #[test]
    fn a_card_overlay_over_the_frame_is_the_composed_card() {
        const FILL: u32 = 0xff20_3040;
        for scale in [1.0, 2.0] {
            let mut g = XorShift::new(47);
            let rect = Rect::new(Px(16), Px(14), Px(40), Px(50));
            let mut front = Buf::random(&mut g, 80, 84);
            for v in front.px.iter_mut() {
                *v |= 0xff00_0000;
            }
            let chrome = Chrome {
                radius_px: 8.0,
                blur_px: 6.0,
                offset_y: 3.0,
                shadow_opacity: 0.4,
                shadow_argb: crate::testkit::argb(mot::Token::Gap),
                ..Chrome::default()
            };
            let card = Card {
                fill_argb: FILL,
                fill: vec![Rect::new(Px(16), Px(34), Px(40), Px(6))].into(),
                ..rich(1, &[Rect::new(Px(60), Px(0), Px(20), Px(84))])
            };
            let (s, _) = with_card(80, 84, scale, rect, chrome, card);
            let out = compose_all(&s, &front, scale);
            let (b, img) = card_overlay(s.committed(), WIN, scale).expect("a card");
            assert!(!b.is_empty());
            let over = |o: u32, d: u32| {
                let a = 255 - (o >> 24);
                let ch = |sh: u32| ((o >> sh) & 0xff) + (((d >> sh) & 0xff) * a + 127) / 255;
                (ch(24).min(255) << 24)
                    | (ch(16).min(255) << 16)
                    | (ch(8).min(255) << 8)
                    | ch(0).min(255)
            };
            for y in b.y.max(0)..(b.y + b.h).min(front.h) {
                for x in b.x.max(0)..(b.x + b.w).min(front.w) {
                    let o = img[((y - b.y) * b.w + (x - b.x)) as usize];
                    let (want, got) = (out.at(x, y), over(o, front.at(x, y)));
                    let near = (0..4).all(|i| {
                        let (a, c) = ((want >> (8 * i)) & 0xff, (got >> (8 * i)) & 0xff);
                        a.abs_diff(c) <= 2
                    });
                    assert!(
                        near,
                        "{x},{y} at {scale}: composed {want:08x}, overlay over frame {got:08x}"
                    );
                }
            }
            // the window's middle, away from the corners and the divider, is the frame's own
            assert_eq!(img[((20 - b.y) * b.w + (30 - b.x)) as usize], 0);
        }
    }

    /// A card group (two windows in a column, one card around both): the divider between them is the group's
    /// fill, the outer corners are rounded, the windows' inner corners are not, and the rest is the frame's.
    #[test]
    fn group_fills_its_dividers_and_rounds_only_the_outside() {
        const FILL: u32 = 0xff20_3040;
        for scale in [1.0, 2.0] {
            let mut g = XorShift::new(31);
            // the windows (10,10,40,20) and (10,36,40,24); the divider (10,30,40,6) between them
            let rect = Rect::new(Px(10), Px(10), Px(40), Px(50));
            let divider = Rect::new(Px(10), Px(30), Px(40), Px(6));
            let front = Buf::random(&mut g, 64, 72);
            let card = Card {
                fill_argb: FILL,
                fill: vec![divider].into(),
                ..rich(1, &[])
            };
            let (s, _) = with_card(64, 72, scale, rect, radius(8.0), card);
            let out = compose_all(&s, &front, scale);
            for y in divider.y..divider.y + divider.h {
                for x in divider.x..divider.x + divider.w {
                    assert_eq!(out.at(x, y), FILL, "divider pixel {x},{y} at {scale}");
                }
            }
            // the windows' inner corners, beside the divider, are their own pixels
            for (x, y) in [(10, 29), (49, 29), (10, 36), (49, 36)] {
                assert_eq!(
                    out.at(x, y),
                    front.at(x, y),
                    "inner corner {x},{y} at {scale}"
                );
            }
            // the group's outer corners show the colour beneath
            for (x, y) in [(10, 10), (49, 10), (10, 59), (49, 59)] {
                assert_ne!(
                    out.at(x, y),
                    front.at(x, y),
                    "outer corner {x},{y} at {scale}"
                );
            }
            // damage at the divider alone composes the fill
            let mut part = front.clone();
            compose_at(
                &s,
                &front,
                scale,
                &mut part,
                (0, 0),
                &[Rect::new(Px(20), Px(31), Px(4), Px(2))],
            );
            assert_eq!(part.at(21, 32), FILL);
        }
    }

    /// The shadow and the ring go in the gap but never inside a window the card keeps out, and the frame's own
    /// pixels elsewhere stay.
    #[test]
    fn shadow_never_inside_keep_out() {
        let mut g = XorShift::new(21);
        let rect = Rect::new(Px(10), Px(10), Px(40), Px(40));
        // the neighbour 6 px to the right, well inside the shadow's reach
        let next = Rect::new(Px(56), Px(4), Px(40), Px(60));
        let front = Buf::random(&mut g, 120, 80);
        let (s, _) = with_card(120, 80, 1.0, rect, shadowed(8.0), rich(1, &[next]));
        let out = compose_all(&s, &front, 1.0);
        assert!(same_in(&out, &front, next), "the neighbour is untouched");
        // the gap between them is not
        let gap = Rect::new(Px(50), Px(20), Px(6), Px(20));
        assert!(
            !same_in(&out, &front, gap),
            "the gap has the shadow and the ring"
        );
        // what keeps it out is the list: without it the shadow reaches the neighbour
        let (s, _) = with_card(120, 80, 1.0, rect, shadowed(8.0), rich(1, &[]));
        assert!(!same_in(&compose_all(&s, &front, 1.0), &front, next));
    }

    /// The ring lies just outside the rounded rectangle, the window's interior is the frame's, and a ring needs
    /// no shadow.
    #[test]
    fn ring_outside_never_touches_interior() {
        let mut g = XorShift::new(22);
        let rect = Rect::new(Px(10), Px(10), Px(40), Px(30));
        let front = Buf::random(&mut g, 64, 56);
        let (s, _) = with_card(64, 56, 1.0, rect, radius(8.0), rich(2, &[]));
        let out = compose_all(&s, &front, 1.0);
        for (x, y) in interior(rect, 8) {
            assert_eq!(out.at(x, y), front.at(x, y), "interior pixel {x},{y}");
        }
        // two rows above the top edge and two columns beside the left: the ring
        for (x, y) in [(30, 9), (30, 8), (9, 25), (8, 25), (30, 40), (50, 25)] {
            assert_ne!(out.at(x, y), front.at(x, y), "ring pixel {x},{y}");
        }
        // past it, the frame
        for (x, y) in [(30, 7), (7, 25), (30, 42), (52, 25)] {
            assert_eq!(out.at(x, y), front.at(x, y), "gap pixel {x},{y}");
        }
        // the very corner of the window shows the colour beneath, the ring passing over its arc's outside
        assert_ne!(out.at(10, 10), front.at(10, 10));
    }

    /// A ring's change damages the ring and the corners, not the window.
    #[test]
    fn ring_change_damages_the_ring() {
        let mut g = XorShift::new(23);
        let rect = Rect::new(Px(10), Px(10), Px(40), Px(30));
        let front = Buf::random(&mut g, 64, 56);
        let (mut s, mut f) = with_card(64, 56, 1.0, rect, radius(8.0), rich(2, &[]));
        let mut out = compose_all(&s, &front, 1.0);
        s.set_card(
            WIN,
            Some(Card {
                ring_argb: crate::testkit::argb(mot::Token::Warn),
                ..rich(2, &[])
            }),
        )
        .unwrap();
        let damage = s.commit(ROOT, &mut f).to_vec();
        for r in [
            Rect::new(Px(18), Px(8), Px(24), Px(2)),
            Rect::new(Px(18), Px(40), Px(24), Px(2)),
            Rect::new(Px(8), Px(18), Px(2), Px(14)),
            Rect::new(Px(50), Px(18), Px(2), Px(14)),
            Rect::new(Px(8), Px(8), Px(10), Px(10)),
        ] {
            assert!(covers(&damage, r), "{r:?} not in {damage:?}");
        }
        assert!(
            !damage.iter().any(|d| d.contains(Px(30), Px(25))),
            "{damage:?}"
        );
        compose_at(&s, &front, 1.0, &mut out, (0, 0), &damage);
        assert_eq!(first_difference(&out, &compose_all(&s, &front, 1.0)), None);
    }

    /// Damage inside a card window away from its corners composes no pixel of the card; damage at a corner or in
    /// the gap does.
    #[test]
    fn typing_damage_inside_skips_corners() {
        let mut g = XorShift::new(24);
        let rect = Rect::new(Px(10), Px(10), Px(60), Px(40));
        let front = Buf::random(&mut g, 96, 72);
        let (s, _) = with_card(96, 72, 1.0, rect, shadowed(8.0), rich(1, &[]));
        let mut out = compose_all(&s, &front, 1.0);
        let drawn = |out: &mut Buf, clip: Rect| {
            CARD_PX.with(|n| n.set(0));
            compose_at(&s, &front, 1.0, out, (0, 0), &[clip]);
            CARD_PX.with(|n| n.get())
        };
        // a line of text, and a cursor at the window's left edge, between the corners
        assert_eq!(
            drawn(&mut out, Rect::new(Px(20), Px(30), Px(40), Px(12))),
            0
        );
        assert_eq!(drawn(&mut out, Rect::new(Px(10), Px(20), Px(2), Px(20))), 0);
        assert!(
            drawn(&mut out, Rect::new(Px(10), Px(10), Px(4), Px(4))) > 0,
            "a corner"
        );
        assert!(
            drawn(&mut out, Rect::new(Px(30), Px(51), Px(4), Px(2))) > 0,
            "the gap"
        );
        assert_eq!(first_difference(&out, &compose_all(&s, &front, 1.0)), None);
    }

    /// The corners, the shadow and the ring at scales 1, 2 and 1.25: the corner shows the gap, the gap has the
    /// chrome, the interior and the window kept out are the frame's.
    #[test]
    fn scales_1_2_and_1_25() {
        for scale in [1.0, 2.0, 1.25] {
            let rect = Rect::new(Px(20), Px(20), Px(80), Px(60));
            let next = Rect::new(Px(20), Px(92), Px(80), Px(20));
            let front = Buf::new(128, 120, 0xffaa_bbcc);
            let (s, _) = with_card(128, 120, scale, rect, shadowed(10.0), rich(2, &[next]));
            let out = compose_all(&s, &front, scale);
            assert_ne!(out.at(20, 20), 0xffaa_bbcc, "scale {scale}: corner");
            assert_ne!(out.at(60, 81), 0xffaa_bbcc, "scale {scale}: ring below");
            assert_ne!(out.at(60, 86), 0xffaa_bbcc, "scale {scale}: shadow below");
            assert!(
                same_in(&out, &front, next),
                "scale {scale}: the window kept out"
            );
            for (x, y) in interior(rect, 10) {
                assert_eq!(out.at(x, y), 0xffaa_bbcc, "scale {scale}: interior {x},{y}");
            }
        }
    }

    /// A card's corner shows the gap as it is there, a neighbour's shadow in it: the neighbour keeps its shadow out
    /// of the card's window, but it lies under the corner's outside all the same.  Over a frame of the colour
    /// beneath, the corner's outermost pixel equals that pixel with no corner and the shadow let in.
    #[test]
    fn corner_shows_a_neighbours_shadow() {
        for scale in [1.0, 2.0, 1.25] {
            let left = Rect::new(Px(10), Px(10), Px(40), Px(40));
            // 4 px of gap, well inside the neighbour's shadow
            let right = Rect::new(Px(54), Px(10), Px(40), Px(40));
            let front = Buf::new(110, 64, BENEATH);
            let soft = Chrome {
                blur_px: 12.0,
                shadow_opacity: 0.6,
                shadow_argb: crate::testkit::argb(mot::Token::Gap),
                ..radius(8.0)
            };
            let build = |r: f32, keep: &[Rect]| {
                let (mut s, mut f) = carded(110, 64, scale, WIN, left, r);
                s.upsert(&desc(NEXT, ROOT, 2, right, scale, true)).unwrap();
                s.set_chrome(NEXT, Some(soft)).unwrap();
                s.set_card(NEXT, Some(rich(0, keep))).unwrap();
                s.commit(ROOT, &mut f);
                s
            };
            let with = compose_all(&build(8.0, &[left]), &front, scale);
            let open = compose_all(&build(0.0, &[]), &front, scale);
            assert_ne!(
                open.at(49, 30),
                BENEATH,
                "scale {scale}: the shadow reaches the window"
            );
            // the top-right and bottom-right corners' outermost pixels, beside the neighbour
            for (x, y) in [(49, 10), (49, 49)] {
                assert_eq!(
                    with.at(x, y),
                    open.at(x, y),
                    "scale {scale}: corner {x},{y}"
                );
            }
        }
    }

    /// A radius past half the window's shorter side draws as that half, the shadow too: a card 13 px high with a
    /// spread of 1 is the same with radius 16 as with 6.
    #[test]
    fn shadow_radius_clamps_as_the_corners() {
        let rect = Rect::new(Px(20), Px(30), Px(60), Px(13));
        let front = Buf::new(100, 72, 0xffaa_bbcc);
        let look = |r: f32| Chrome {
            spread_px: 1.0,
            ..shadowed(r)
        };
        let (big, _) = with_card(100, 72, 1.0, rect, look(16.0), rich(1, &[]));
        let (half, _) = with_card(100, 72, 1.0, rect, look(6.0), rich(1, &[]));
        assert_eq!(
            first_difference(
                &compose_all(&big, &front, 1.0),
                &compose_all(&half, &front, 1.0)
            ),
            None
        );
    }

    /// Raising a card window damages where its card draws (the corners, the shadow and the ring), not its inside,
    /// which shows the frame's pixels in any order.
    #[test]
    fn raise_damages_the_card_alone() {
        let rect = Rect::new(Px(10), Px(10), Px(60), Px(40));
        let (mut s, mut f) = with_card(96, 72, 1.0, rect, shadowed(8.0), rich(1, &[]));
        s.upsert(&desc(
            NEXT,
            ROOT,
            2,
            Rect::new(Px(0), Px(60), Px(96), Px(12)),
            1.0,
            true,
        ))
        .unwrap();
        s.commit(ROOT, &mut f);
        s.raise(WIN).unwrap();
        let damage = s.commit(ROOT, &mut f).to_vec();
        assert!(
            covers(&damage, Rect::new(Px(10), Px(10), Px(8), Px(8))),
            "{damage:?}"
        );
        assert!(
            !damage.iter().any(|d| d.contains(Px(40), Px(30))),
            "{damage:?}"
        );
    }

    /// The key property with cards: composing each commit's damage into a kept buffer equals composing the whole
    /// frame, for frames with several cards (corners, shadows, rings, each keeping the others out) as the frame
    /// draws, cards change, move, come and go, and the rectangles they keep out change.
    #[test]
    fn damage_only_equals_full_with_cards() {
        const W: i32 = 120;
        const H: i32 = 96;
        let all = Rect::new(Px(0), Px(0), Px(W), Px(H));
        let mut shadows = ShadowCache::new();
        let rand_rect = |g: &mut XorShift| {
            Rect::new(
                Px(g.below(W as u32) as i32 - 8),
                Px(g.below(H as u32) as i32 - 8),
                Px(8 + g.below(56) as i32),
                Px(8 + g.below(48) as i32),
            )
        };
        let rand_card = |g: &mut XorShift, keep_out: Vec<Rect>| Card {
            beneath_argb: 0xff00_0000 | g.below(1 << 24),
            ring_argb: if g.below(3) == 0 { 0 } else { pixel(g) },
            ring_px: 1 + g.below(3),
            keep_out: keep_out.into(),
            ..Card::default()
        };
        let rand_chrome = |g: &mut XorShift| Chrome {
            border_px: 0.0,
            ..rand_chrome(g)
        };
        for seed in 1..=300u64 {
            let mut g = XorShift::new(seed);
            let scale = [1.0, 2.0, 1.25][g.below(3) as usize];
            let (mut s, mut f) = (Scene::default(), Frames::new());
            let mut src: BTreeMap<u64, Buf> = BTreeMap::new();
            s.upsert(&desc(ROOT, 0, 1, all, scale, true)).unwrap();
            src.insert(ROOT, Buf::random(&mut g, W, H));
            let mut rects: Vec<Rect> = (0..2 + g.below(3)).map(|_| rand_rect(&mut g)).collect();
            let ids: Vec<u64> = (0..rects.len() as u64).map(|i| 200 + i).collect();
            let others = |rects: &[Rect], i: usize| -> Vec<Rect> {
                rects
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .map(|(_, r)| *r)
                    .collect()
            };
            for (i, id) in ids.iter().enumerate() {
                s.upsert(&desc(*id, ROOT, 2, rects[i], scale, true))
                    .unwrap();
                s.set_chrome(*id, Some(rand_chrome(&mut g))).unwrap();
                let k = rand_card(&mut g, others(&rects, i));
                s.set_card(*id, Some(k)).unwrap();
            }
            s.commit(ROOT, &mut f);
            let mut out = Buf::random(&mut g, W, H);
            run(&s, &mut out, scale, &[all], &src, &mut shadows);
            for round in 0..6 {
                for _ in 0..1 + g.below(3) {
                    let i = g.below(ids.len() as u32) as usize;
                    match g.below(6) {
                        // the frame draws
                        0 | 1 => {
                            let r = rand_rect(&mut g);
                            src.get_mut(&ROOT).unwrap().paint(&mut g, r);
                            f.entry(ROOT).or_default().add(r);
                        }
                        // a card changes, goes or comes back
                        2 => {
                            let k = (g.below(4) != 0).then(|| rand_card(&mut g, others(&rects, i)));
                            s.set_card(ids[i], k).unwrap();
                        }
                        3 => {
                            s.set_chrome(ids[i], Some(rand_chrome(&mut g))).unwrap();
                        }
                        // a window moves: it and every card keeping it out change
                        4 => {
                            rects[i] = rand_rect(&mut g);
                            s.upsert(&desc(ids[i], ROOT, 2, rects[i], scale, true))
                                .unwrap();
                            for (j, id) in ids.iter().enumerate() {
                                let keep: Arc<[Rect]> = others(&rects, j).into();
                                let k = s
                                    .committed()
                                    .iter()
                                    .find(|p| p.id == *id)
                                    .and_then(|p| p.card.clone())
                                    .map(|k| Card {
                                        keep_out: keep,
                                        ..k
                                    });
                                if k.is_some() {
                                    s.set_card(*id, k).unwrap();
                                }
                            }
                        }
                        _ => {
                            if g.below(2) == 0 {
                                s.raise(ids[i]).unwrap();
                            } else {
                                s.lower(ids[i]).unwrap();
                            }
                        }
                    }
                }
                let damage = s.commit(ROOT, &mut f).to_vec();
                run(&s, &mut out, scale, &damage, &src, &mut shadows);
                let mut want = Buf::random(&mut g, W, H);
                run(&s, &mut want, scale, &[all], &src, &mut shadows);
                if let Some((x, y, got, all_px)) = first_difference(&out, &want) {
                    panic!(
                        "seed {seed} round {round}: pixel {x},{y} is {got:08x}, composing everything gives \
                             {all_px:08x}; damage {damage:?}"
                    );
                }
            }
        }
    }

    /// The key property: an own output's buffer, kept across commits as the ring keeps it (its rows move with
    /// each scroll, and then only its damage is composed), equals the frame composed whole, with a card over the
    /// output or over a taller rectangle (a mode line below it in the frame), as the card changes.
    #[test]
    fn scrolled_output_equals_frame_compose() {
        const W: i32 = 160;
        const H: i32 = 140;
        let all = Rect::new(Px(0), Px(0), Px(W), Px(H));
        for seed in 1..=120u64 {
            let mut g = XorShift::new(seed);
            let scale = [1.0, 2.0, 1.25][g.below(3) as usize];
            // on the device grid of every scale, so the output is the window's rectangle
            let win = Rect::new(Px(10 * (1 + g.below(3) as i32)), Px(20), Px(100), Px(80));
            let outer = if g.below(2) == 0 {
                win
            } else {
                Rect::new(Px(win.x), Px(win.y), Px(win.w), Px(win.h + 20))
            };
            let (mut s, mut f) = (Scene::default(), Frames::new());
            s.upsert(&desc(ROOT, 0, 1, all, scale, true)).unwrap();
            s.upsert(&desc(WIN, ROOT, 2, win, scale, true)).unwrap();
            s.set_output(WIN, true).unwrap();
            s.upsert(&desc(CARD, ROOT, 2, outer, scale, true)).unwrap();
            // the card's corners, with a shadow and a ring over the colour beneath now and then
            let card = |g: &mut XorShift| Card {
                beneath_argb: 0xff00_0000 | g.below(1 << 24),
                ring_argb: if g.below(2) == 0 { 0 } else { RING },
                ring_px: 1 + g.below(3),
                keep_out: Arc::from([Rect::new(Px(0), Px(0), Px(W), Px(10))]),
                ..Card::default()
            };
            let chrome = |g: &mut XorShift, r: u32| Chrome {
                shadow_opacity: if g.below(2) == 0 { 0.0 } else { 0.45 },
                blur_px: g.below(8) as f32,
                offset_y: g.below(3) as f32,
                shadow_argb: crate::testkit::argb(mot::Token::Gap),
                ..radius(r as f32)
            };
            let r = 2 + g.below(14);
            let c = chrome(&mut g, r);
            s.set_chrome(CARD, Some(c)).unwrap();
            s.set_card(CARD, Some(card(&mut g))).unwrap();
            let mut front = Buf::random(&mut g, W, H);
            s.commit(ROOT, &mut f);
            let o = output(&s, WIN);
            assert_eq!(o.rect, win, "seed {seed}");
            let mut layer = Buf::random(&mut g, win.w, win.h);
            compose_at(&s, &front, scale, &mut layer, (win.x, win.y), &[win]);
            for round in 0..12 {
                for _ in 0..1 + g.below(3) {
                    match g.below(6) {
                        // a full-window scroll, either way
                        0..=2 => {
                            let dy =
                                (1 + g.below(30) as i32) * if g.below(2) == 0 { 1 } else { -1 };
                            let exposed = front.scroll(&mut g, win, dy);
                            s.scroll(ROOT, f.entry(ROOT).or_default(), WIN, win, dy, exposed);
                        }
                        // the frame draws somewhere
                        3 => {
                            let r = Rect::new(
                                Px(g.below(W as u32) as i32 - 8),
                                Px(g.below(H as u32) as i32 - 8),
                                Px(1 + g.below(30) as i32),
                                Px(1 + g.below(20) as i32),
                            );
                            front.paint(&mut g, r);
                            f.entry(ROOT).or_default().add(r);
                        }
                        // the card changes colour or radius, goes, or comes back
                        4 => {
                            let c = (g.below(4) != 0).then(|| card(&mut g));
                            s.set_card(CARD, c).unwrap();
                        }
                        _ => {
                            let r = g.below(16);
                            let c = chrome(&mut g, r);
                            s.set_chrome(CARD, Some(c)).unwrap();
                        }
                    }
                }
                s.commit(ROOT, &mut f);
                let o = output(&s, WIN);
                if o.full {
                    layer = Buf::random(&mut g, win.w, win.h);
                } else if o.scroll != 0 {
                    // the rows keep their place in the ring: in the view they move by the scroll
                    let old = layer.clone();
                    for y in 0..win.h {
                        for x in 0..win.w {
                            let from = y - o.scroll;
                            let v = if (0..win.h).contains(&from) {
                                old.at(x, from)
                            } else {
                                pixel(&mut g)
                            };
                            layer.set(x, y, v);
                        }
                    }
                }
                let clips: Vec<Rect> = o
                    .damage
                    .iter()
                    .map(|r| r.translate(Px(win.x), Px(win.y)))
                    .collect();
                compose_at(&s, &front, scale, &mut layer, (win.x, win.y), &clips);
                let want = compose_all(&s, &front, scale);
                for y in 0..win.h {
                    for x in 0..win.w {
                        let (got, w) = (layer.at(x, y), want.at(win.x + x, win.y + y));
                        assert_eq!(
                            got, w,
                            "seed {seed} round {round} scale {scale}: output pixel {x},{y}; damage {:?}, \
                                 scroll {}",
                            o.damage, o.scroll
                        );
                    }
                }
            }
        }
    }
}

/// Blocks: a ring inside a block of a window's rows (the corners outside its rounded path in the colour beneath),
/// a rule along a block's bottom, over the frame's pixels; nothing else of the window changes.
mod block {
    use super::*;
    use crate::scene::{Block, BlockKind};
    use kvardi::Px;

    const WIN: u64 = (1 << 61) | 7;
    const FRONT: u32 = 0xffaa_bbcc;
    const BENEATH: u32 = 0xff11_2233;
    const RING: u32 = 0xff33_4455;
    const TINT: u32 = 0xff22_8844;

    fn ring(rect: Rect, r: u32, w: u32) -> Block {
        Block {
            rect,
            radius_px: r,
            ring_px: w,
            ring_argb: RING,
            beneath_argb: BENEATH,
            ..Block::default()
        }
    }

    /// A 120 x 80 root at SCALE with window layer WIN at WINDOW holding BLOCKS, committed.
    fn blocked(window: Rect, blocks: &[Block], scale: f64) -> Scene {
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(
            ROOT,
            0,
            1,
            Rect::new(Px(0), Px(0), Px(120), Px(80)),
            scale,
            true,
        ))
        .unwrap();
        s.upsert(&desc(WIN, ROOT, 2, window, scale, true)).unwrap();
        s.set_blocks(WIN, blocks.into()).unwrap();
        s.commit(ROOT, &mut f);
        s
    }

    fn compose_all(s: &Scene, front: &Buf, scale: f64) -> Buf {
        let mut out = Buf::new(front.w, front.h, 0x5a5a_5a5a);
        let mut src = BTreeMap::new();
        src.insert(ROOT, front.clone());
        run(
            s,
            &mut out,
            scale,
            &[Rect::new(Px(0), Px(0), Px(front.w), Px(front.h))],
            &src,
            &mut ShadowCache::new(),
        );
        out
    }

    const ALL: Rect = Rect {
        x: 0,
        y: 0,
        w: 120,
        h: 80,
    };

    /// Red row 1: a radius-6 block inside a window: the ring on the rectangle's inner edge, the corners carved in
    /// the colour beneath, the frame's pixels everywhere else.
    #[test]
    fn ring_inside_with_carved_corners() {
        for scale in [1.0, 2.0] {
            let b = Rect::new(Px(20), Px(10), Px(60), Px(40));
            let s = blocked(ALL, &[ring(b, 6, 1)], scale);
            let out = compose_all(&s, &Buf::new(120, 80, FRONT), scale);
            for (x, y) in [(50, 10), (50, 49), (20, 30), (79, 30)] {
                assert_eq!(out.at(x, y), RING, "scale {scale}: the ring at {x},{y}");
            }
            for (x, y) in [(20, 10), (79, 10), (20, 49), (79, 49)] {
                assert_eq!(
                    out.at(x, y),
                    BENEATH,
                    "scale {scale}: the corner at {x},{y}"
                );
            }
            for (x, y) in [
                (50, 30),
                (21, 30),
                (50, 11),
                (19, 30),
                (50, 9),
                (80, 30),
                (50, 50),
                (0, 0),
            ] {
                assert_eq!(
                    out.at(x, y),
                    FRONT,
                    "scale {scale}: the frame's own pixel at {x},{y}"
                );
            }
        }
    }

    /// Edges go over the frame's pixels inside their window, after its blocks: a line with an arrow, nothing
    /// outside the window.
    #[test]
    fn edges_draw_over_the_frame_in_the_window() {
        use crate::edge::Edge;
        let window = Rect::new(Px(0), Px(0), Px(100), Px(80));
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(
            ROOT,
            0,
            1,
            Rect::new(Px(0), Px(0), Px(120), Px(80)),
            1.0,
            true,
        ))
        .unwrap();
        s.upsert(&desc(WIN, ROOT, 2, window, 1.0, true)).unwrap();
        s.set_edges(
            WIN,
            vec![Edge {
                points: vec![(10, 20), (110, 20)].into(),
                width_px: 1,
                radius_px: 6,
                argb: RING,
                arrow_px: 6,
                dash_px: 0,
            }]
            .into(),
        )
        .unwrap();
        s.commit(ROOT, &mut f);
        let out = compose_all(&s, &Buf::new(120, 80, FRONT), 1.0);
        assert_eq!(out.at(40, 20), RING, "the line");
        assert_eq!(out.at(40, 21), FRONT, "one pixel wide");
        assert_eq!(out.at(105, 20), FRONT, "nothing past the window");
        assert_eq!(out.at(5, 20), FRONT, "nothing before the start");
    }

    /// A block whose top was scrolled out: no top line and no top corners; the sides run to its top.
    #[test]
    fn open_top_has_no_top_side() {
        let b = Rect::new(Px(20), Px(10), Px(60), Px(40));
        let s = blocked(
            ALL,
            &[Block {
                open_top: true,
                ..ring(b, 6, 1)
            }],
            1.0,
        );
        let out = compose_all(&s, &Buf::new(120, 80, FRONT), 1.0);
        assert_eq!(out.at(50, 10), FRONT, "no top side");
        assert_eq!(out.at(20, 10), RING, "the left side runs to the top");
        assert_eq!(out.at(79, 10), RING, "the right side runs to the top");
        assert_eq!(out.at(20, 49), BENEATH, "the bottom corners stay");
        assert_eq!(out.at(50, 49), RING, "the bottom side stays");
    }

    /// Rules: a hairline on each block's last pixel row, its full width, nothing else; two on adjacent rows and a
    /// ring below them.
    #[test]
    fn rules_are_bottom_lines() {
        let r1 = Block {
            kind: BlockKind::Rule,
            ..ring(Rect::new(Px(20), Px(10), Px(60), Px(10)), 6, 1)
        };
        let r2 = Block {
            kind: BlockKind::Rule,
            ..ring(Rect::new(Px(20), Px(20), Px(60), Px(10)), 6, 1)
        };
        let c = ring(Rect::new(Px(20), Px(40), Px(60), Px(30)), 6, 1);
        let s = blocked(ALL, &[r1, r2, c], 1.0);
        let out = compose_all(&s, &Buf::new(120, 80, FRONT), 1.0);
        for x in 20..80 {
            assert_eq!(out.at(x, 19), RING, "the first rule at {x}");
            assert_eq!(out.at(x, 29), RING, "the second rule at {x}");
            for y in [10, 18, 20, 28, 30] {
                assert_eq!(out.at(x, y), FRONT, "no other line of a rule at {x},{y}");
            }
        }
        for (x, y) in [(19, 19), (80, 19), (20, 15), (79, 25)] {
            assert_eq!(
                out.at(x, y),
                FRONT,
                "no side or corner of a rule at {x},{y}"
            );
        }
        assert_eq!(out.at(50, 40), RING, "the ring below is whole");
        assert_eq!(out.at(20, 40), BENEATH, "with its corners");
    }

    /// Bars: the block's whole rectangle filled in the line's colour (a selected row's accent bar), square, no
    /// corners carved; nothing beside it.
    #[test]
    fn bars_fill_their_rectangle() {
        for scale in [1.0, 2.0] {
            let bar = Block {
                kind: BlockKind::Bar,
                ..ring(Rect::new(Px(20), Px(10), Px(3), Px(30)), 6, 1)
            };
            let s = blocked(ALL, &[bar], scale);
            let out = compose_all(&s, &Buf::new(120, 80, FRONT), scale);
            for x in 20..23 {
                for y in 10..40 {
                    assert_eq!(out.at(x, y), RING, "scale {scale}: the bar at {x},{y}");
                }
            }
            for (x, y) in [(19, 20), (23, 20), (21, 9), (21, 40)] {
                assert_eq!(
                    out.at(x, y),
                    FRONT,
                    "scale {scale}: beside the bar at {x},{y}"
                );
            }
        }
    }

    /// Inner blocks: the rectangle filled with its corners rounded off, a hairline along the top between the corners,
    /// nothing beside it; a border ring inside the rectangle's edge; an open top has neither corners nor hairline.
    #[test]
    fn inner_blocks_fill_round_and_have_a_top_hairline() {
        const FILL: u32 = 0xff00_8800;
        const HAIR: u32 = 0xff00_0088;
        for scale in [1.0, 2.0] {
            let r = Rect::new(Px(20), Px(10), Px(40), Px(30));
            let inner = Block {
                kind: BlockKind::Inner,
                fill_argb: FILL,
                top_argb: HAIR,
                ring_argb: 0,
                ..ring(r, 6, 1)
            };
            let s = blocked(ALL, &[inner], scale);
            let out = compose_all(&s, &Buf::new(120, 80, FRONT), scale);
            assert_eq!(
                out.at(40, 10),
                HAIR,
                "scale {scale}: the hairline, between the corners"
            );
            assert_eq!(out.at(40, 11), FILL, "scale {scale}: the fill under it");
            assert_eq!(out.at(21, 25), FILL, "scale {scale}: the fill at the side");
            assert_eq!(out.at(40, 39), FILL, "scale {scale}: the last row");
            assert_eq!(
                out.at(20, 10),
                FRONT,
                "scale {scale}: the top-left corner is rounded off"
            );
            assert_eq!(
                out.at(59, 39),
                FRONT,
                "scale {scale}: the bottom-right corner too"
            );
            assert_eq!(
                out.at(21, 10),
                FRONT,
                "scale {scale}: no hairline in the corner"
            );
            for (x, y) in [(19, 25), (60, 25), (40, 9), (40, 40)] {
                assert_eq!(
                    out.at(x, y),
                    FRONT,
                    "scale {scale}: beside the panel at {x},{y}"
                );
            }
            // a border instead of a fill, and an open top: no corners and no hairline there
            let framed = Block {
                kind: BlockKind::Inner,
                fill_argb: 0,
                top_argb: HAIR,
                open_top: true,
                ..ring(r, 6, 1)
            };
            let s = blocked(ALL, &[framed], scale);
            let out = compose_all(&s, &Buf::new(120, 80, FRONT), scale);
            assert_eq!(
                out.at(40, 10),
                FRONT,
                "scale {scale}: an open top has no hairline"
            );
            assert_eq!(
                out.at(20, 20),
                RING,
                "scale {scale}: the border on the left side"
            );
            assert_eq!(out.at(40, 39), RING, "scale {scale}: the border below");
        }
    }

    /// Nothing outside the window's rectangle: a block reaching above it is cut there.
    #[test]
    fn clipped_to_the_window() {
        let s = blocked(
            Rect::new(Px(0), Px(20), Px(120), Px(60)),
            &[ring(Rect::new(Px(20), Px(10), Px(60), Px(40)), 6, 1)],
            1.0,
        );
        let out = compose_all(&s, &Buf::new(120, 80, FRONT), 1.0);
        for x in 0..120 {
            for y in 0..20 {
                assert_eq!(out.at(x, y), FRONT, "above the window at {x},{y}");
            }
        }
        assert_eq!(out.at(20, 30), RING);
    }

    /// Red row 3: tints with their own rounded corners touching the ring's inner edge keep every pixel; only the
    /// ring and what lies outside the rounded path change.
    #[test]
    fn carve_only_outside_the_path() {
        for dpr in [1.0, 2.0] {
            let (r, w) = (6 * dpr as i32, dpr as i32);
            let b = Rect::new(Px(20), Px(10), Px(60), Px(40));
            let mut front = Buf::new(120, 80, FRONT);
            // a tint row across the inside, from the ring's inner edge, and a chip at the inner top-left
            for y in 10 + w..10 + w + 8 {
                for x in 20 + w..80 - w {
                    front.px[(y * 120 + x) as usize] = TINT;
                }
            }
            let s = blocked(ALL, &[ring(b, r as u32, w as u32)], dpr);
            let out = compose_all(&s, &front, dpr);
            let rf = r as f64;
            for y in b.y..b.y + b.h {
                for x in b.x..b.x + b.w {
                    // distance past the inner rounded edge's corner centre, for pixels in a corner square
                    let cx = if x < b.x + r {
                        (b.x + r) as f64
                    } else if x >= b.x + b.w - r {
                        (b.x + b.w - r) as f64
                    } else {
                        x as f64 + 0.5
                    };
                    let cy = if y < b.y + r {
                        (b.y + r) as f64
                    } else if y >= b.y + b.h - r {
                        (b.y + b.h - r) as f64
                    } else {
                        y as f64 + 0.5
                    };
                    let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
                    let inside =
                        x >= b.x + w && x < b.x + b.w - w && y >= b.y + w && y < b.y + b.h - w;
                    if inside && d <= rf - f64::from(w) - 1.0 {
                        assert_eq!(
                            out.at(x, y),
                            front.at(x, y),
                            "dpr {dpr}: inside the path at {x},{y}"
                        );
                    }
                }
            }
        }
    }

    /// A change of the blocks only damages where they draw, old and new, not the window.
    #[test]
    fn a_block_change_damages_the_blocks() {
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(ROOT, 0, 1, ALL, 1.0, true)).unwrap();
        s.upsert(&desc(WIN, ROOT, 2, ALL, 1.0, true)).unwrap();
        s.set_blocks(
            WIN,
            [ring(Rect::new(Px(20), Px(10), Px(60), Px(20)), 6, 1)].into(),
        )
        .unwrap();
        s.commit(ROOT, &mut f);
        s.set_blocks(
            WIN,
            [ring(Rect::new(Px(20), Px(30), Px(60), Px(20)), 6, 1)].into(),
        )
        .unwrap();
        let d = s.commit(ROOT, &mut f).to_vec();
        let area: u64 = d.iter().map(Rect::area).sum();
        assert!(area <= 2 * 60 * 20, "damage {d:?}");
        for p in [(20, 10), (79, 29), (20, 30), (79, 49)] {
            assert!(
                d.iter().any(|r| r.contains(Px(p.0), Px(p.1))),
                "{p:?} damaged: {d:?}"
            );
        }
    }

    /// A minimap over window WIN (ALL), 40 px wide at the right edge, revealed REVEAL px: a grey surface, one tile
    /// of 4 rows of 2 px (bars of 10, 0, 30 and 50 columns), an outlined band over rows 1 and 2, and a shade.
    fn minimap(reveal: u32) -> crate::minimap::Minimap {
        use crate::minimap::{Band, Minimap, Row, TileAt, TileSpec, raster};
        let band = Band {
            rect: Rect::new(Px(80), Px(2), Px(40), Px(4)),
            fill_argb: 0,
            line_argb: crate::testkit::argb(mot::Token::Accent),
        };
        let spec = TileSpec {
            width: 40,
            row_px: 2,
            col_px: 1,
            argb: [0xff_ff_ff_ff; crate::minimap::CLASSES],
        };
        let rows = [10, 0, 30, 50].map(|end| Row {
            indent: 0,
            end,
            class: 0,
            ..Default::default()
        });
        Minimap {
            rect: Rect::new(Px(80), Px(0), Px(40), Px(80)),
            reveal_px: reveal,
            left: false,
            fill_argb: crate::testkit::argb(mot::Token::Panel),
            tiles: [TileAt {
                y: 0,
                h: 8,
                px: raster(&spec, &rows).into(),
            }]
            .into(),
            bands: [band].into(),
            // a nesting shade below the tile, inset 4 px
            shades: [Band {
                rect: Rect::new(Px(84), Px(60), Px(36), Px(10)),
                fill_argb: crate::testkit::argb(mot::Token::Hover),
                line_argb: 0,
            }]
            .into(),
            // a label at y 40: a 10 × 4 sprite, its left half red, over a backing
            labels: [crate::minimap::LabelAt {
                x: 90,
                y: 40,
                w: 10,
                h: 4,
                px: (0..40)
                    .map(|i| if i % 10 < 5 { 0xff_ff_00_00 } else { 0 })
                    .collect::<Vec<u32>>()
                    .into(),
                back_argb: crate::testkit::argb(mot::Token::Editor),
            }]
            .into(),
        }
    }

    /// A window's minimap is drawn over its frame's pixels, only in the part revealed from its outer edge: the
    /// surface, the tiles' bars, the band's outline; the text beside it keeps its pixels.
    #[test]
    fn a_minimap_draws_its_tiles_and_bands_in_the_part_revealed() {
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(ROOT, 0, 1, ALL, 1.0, true)).unwrap();
        s.upsert(&desc(WIN, ROOT, 2, ALL, 1.0, true)).unwrap();
        s.set_minimap(WIN, Some(minimap(40).into())).unwrap();
        s.commit(ROOT, &mut f);
        let out = compose_all(&s, &Buf::new(120, 80, FRONT), 1.0);
        assert_eq!(out.at(79, 0), FRONT, "the text beside it");
        assert_eq!(out.at(85, 0), 0xff_ff_ff_ff, "row 0's bar (10 columns)");
        assert_eq!(
            out.at(95, 0),
            crate::testkit::argb(mot::Token::Panel),
            "past it, the surface"
        );
        assert_eq!(out.at(81, 7), 0xff_ff_ff_ff, "row 3's bar");
        assert_eq!(
            out.at(100, 2),
            crate::testkit::argb(mot::Token::Accent),
            "the band's top line"
        );
        assert_eq!(
            out.at(119, 4),
            crate::testkit::argb(mot::Token::Accent),
            "the band's right line"
        );
        assert_eq!(
            out.at(100, 40),
            crate::testkit::argb(mot::Token::Panel),
            "below the tile, the surface"
        );
        assert_eq!(
            out.at(100, 65),
            crate::testkit::argb(mot::Token::Hover),
            "a shade"
        );
        assert_eq!(
            out.at(82, 65),
            crate::testkit::argb(mot::Token::Panel),
            "left of its inset"
        );
        assert_eq!(out.at(92, 41), 0xff_ff_00_00, "a label's sprite");
        assert_eq!(
            out.at(97, 41),
            crate::testkit::argb(mot::Token::Editor),
            "its backing, where the sprite is clear"
        );
        assert_eq!(
            out.at(97, 45),
            crate::testkit::argb(mot::Token::Panel),
            "below it, the surface"
        );
        // half revealed: only the outer 20 px show
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(ROOT, 0, 1, ALL, 1.0, true)).unwrap();
        s.upsert(&desc(WIN, ROOT, 2, ALL, 1.0, true)).unwrap();
        s.set_minimap(WIN, Some(minimap(20).into())).unwrap();
        s.commit(ROOT, &mut f);
        let out = compose_all(&s, &Buf::new(120, 80, FRONT), 1.0);
        assert_eq!(out.at(85, 0), FRONT, "not yet revealed");
        assert_eq!(out.at(99, 0), FRONT);
        assert_eq!(
            out.at(100, 0),
            crate::testkit::argb(mot::Token::Panel),
            "the revealed part"
        );
        assert_eq!(out.at(105, 6), 0xff_ff_ff_ff, "row 3's bar reaches it");
    }

    /// A change of the minimap only damages its rectangle, not the window.
    #[test]
    fn a_minimap_change_damages_only_the_minimap() {
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(ROOT, 0, 1, ALL, 1.0, true)).unwrap();
        s.upsert(&desc(WIN, ROOT, 2, ALL, 1.0, true)).unwrap();
        s.commit(ROOT, &mut f);
        s.set_minimap(WIN, Some(minimap(10).into())).unwrap();
        let d = s.commit(ROOT, &mut f).to_vec();
        let area: u64 = d.iter().map(Rect::area).sum();
        assert!(area <= 40 * 80, "damage {d:?}");
        assert!(d.iter().any(|r| r.contains(Px(119), Px(79))), "{d:?}");
        assert!(!d.iter().any(|r| r.contains(Px(10), Px(10))), "{d:?}");
        s.set_minimap(WIN, None).unwrap();
        let d = s.commit(ROOT, &mut f).to_vec();
        assert!(
            d.iter().any(|r| r.contains(Px(80), Px(0))),
            "closing damages it: {d:?}"
        );
    }

    /// A change of the edges only damages their bounds, old and new, not the window.
    #[test]
    fn an_edge_change_damages_the_edges() {
        use crate::edge::Edge;
        let edge = |y: i32| Edge {
            points: vec![(20, y), (80, y)].into(),
            width_px: 1,
            radius_px: 6,
            argb: RING,
            arrow_px: 6,
            dash_px: 0,
        };
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(ROOT, 0, 1, ALL, 1.0, true)).unwrap();
        s.upsert(&desc(WIN, ROOT, 2, ALL, 1.0, true)).unwrap();
        s.set_edges(WIN, vec![edge(10)].into()).unwrap();
        s.commit(ROOT, &mut f);
        s.set_edges(WIN, vec![edge(50)].into()).unwrap();
        let d = s.commit(ROOT, &mut f).to_vec();
        let area: u64 = d.iter().map(Rect::area).sum();
        assert!(area <= 2 * 70 * 15, "damage {d:?}");
        for p in [(20, 10), (80, 10), (20, 50), (80, 50)] {
            assert!(
                d.iter().any(|r| r.contains(Px(p.0), Px(p.1))),
                "{p:?} damaged: {d:?}"
            );
        }
    }

    /// A window layer's chrome primitives (the workbench's bands, Task 19) go over the frame's pixels inside the
    /// window, an icon sprite from Glitnir's own raster; nothing outside the window.
    #[test]
    fn chrome_prims_draw_over_the_frame_in_the_window() {
        use crate::prim::Prim;
        let window = Rect::new(Px(0), Px(0), Px(100), Px(80));
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(
            ROOT,
            0,
            1,
            Rect::new(Px(0), Px(0), Px(120), Px(80)),
            1.0,
            true,
        ))
        .unwrap();
        s.upsert(&desc(WIN, ROOT, 2, window, 1.0, true)).unwrap();
        s.set_prims(
            WIN,
            vec![
                Prim::Quad {
                    id: 1,
                    rect: Rect::new(Px(10), Px(10), Px(110), Px(20)),
                    radius: 0.0,
                    fill: RING,
                },
                Prim::Sprite {
                    id: 2,
                    at: (20, 40),
                    key: crate::icon::key("minus", 16, 1.0),
                    tint: RING,
                },
            ]
            .into(),
        )
        .unwrap();
        s.commit(ROOT, &mut f);
        let out = compose_all(&s, &Buf::new(120, 80, FRONT), 1.0);
        assert_eq!(out.at(40, 20), RING, "the band");
        assert_eq!(out.at(105, 20), FRONT, "nothing past the window");
        assert_eq!(out.at(40, 31), FRONT, "nothing below the band");
        assert_ne!(out.at(28, 47), FRONT, "the icon's stroke");
        assert_ne!(out.at(28, 48), FRONT, "the icon's stroke");
        assert_eq!(out.at(28, 42), FRONT, "away from the stroke");
    }

    /// A change of the chrome primitives only damages their bounds, old and new, not the window.
    #[test]
    fn a_prims_change_damages_the_prims() {
        use crate::prim::Prim;
        let quad = |y: i32| Prim::Quad {
            id: 1,
            rect: Rect::new(Px(20), Px(y), Px(60), Px(10)),
            radius: 0.0,
            fill: RING,
        };
        let (mut s, mut f) = (Scene::default(), Frames::new());
        s.upsert(&desc(ROOT, 0, 1, ALL, 1.0, true)).unwrap();
        s.upsert(&desc(WIN, ROOT, 2, ALL, 1.0, true)).unwrap();
        s.set_prims(WIN, vec![quad(10)].into()).unwrap();
        s.commit(ROOT, &mut f);
        s.set_prims(WIN, vec![quad(50)].into()).unwrap();
        let d = s.commit(ROOT, &mut f).to_vec();
        let area: u64 = d.iter().map(Rect::area).sum();
        assert!(area <= 2 * 60 * 10, "damage {d:?}");
        for p in [(20, 10), (79, 19), (20, 50), (79, 59)] {
            assert!(
                d.iter().any(|r| r.contains(Px(p.0), Px(p.1))),
                "{p:?} damaged: {d:?}"
            );
        }
    }
}
