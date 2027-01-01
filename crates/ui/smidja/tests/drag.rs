//! Task 22: drags (§6.4): a tab dropped on a zone and a divider dragged. The caller says what is under the pointer
//! (`Over`) and where the cards are (`Cards`); `smidja` holds the drop rules only.
//! test-pattern: example rows over a hand-made card layout, at scale 1 and 2.
use crate::fixture::*;
use smidja::drag::DropCommand;
use smidja::val::Val;
use smidja::*;

fn mid(r: Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

/// LP logical pixels at SCALE, through the one conversion (the scale-zoom standard).
fn px(lp: f32, scale: f32) -> i32 {
    kvardi::Lp(lp)
        .to_px(&kvardi::Scale {
            output: scale,
            ..kvardi::Scale::default()
        })
        .0
}

/// Two groups side by side (a.rs, b.rs in the first; c.rs in the second) and the bottom shown, at SCALE.
fn scene(scale: f32) -> (Draft, WinId, GroupId, GroupId, TabId) {
    let (mut wb, w) = wb_1920();
    // wide enough for a split of the second tile: a drop mark shows only where the model takes the tab
    wb.set_window_size(w, WinSize::Px { w: 2560, h: 1080 }, scale)
        .unwrap();
    let a = open(&mut wb, w, file("a.rs"), How::Pin);
    open(&mut wb, w, file("b.rs"), How::Pin);
    let g1 = ag(&wb, w);
    let (_, g2) = wb.split(g1, Side::Right, U).expect("split");
    open_in(&mut wb, w, file("c.rs"), How::Pin, g2);
    wb.bottom(w, BottomRef::Kind("terminal".into()), Vis::Show, U)
        .unwrap();
    (wb, w, g1, g2, a)
}

fn rect(s: f32, x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect {
        x: px(x as f32, s),
        y: px(y as f32, s),
        w: px(w as f32, s),
        h: px(h as f32, s),
    }
}

/// The cards the window's documents placed: the left dock, the two groups, the bottom panel (device px at SCALE).
fn cards(scale: f32, g1: GroupId, g2: GroupId) -> Cards {
    let card = |key, r| Card { key, rect: r };
    Cards {
        scale,
        width: px(1920.0, scale),
        height: px(1080.0, scale),
        cards: vec![
            card(CardId::Region(Region::Left), rect(scale, 6, 60, 248, 960)),
            card(CardId::Group(g1), rect(scale, 260, 60, 700, 600)),
            card(CardId::Group(g2), rect(scale, 966, 60, 700, 600)),
            card(
                CardId::Region(Region::Bottom),
                rect(scale, 260, 666, 1406, 354),
            ),
        ],
    }
}

fn card(c: &Cards, key: CardId) -> Rect {
    c.cards
        .iter()
        .find(|k| k.key == key)
        .unwrap_or_else(|| panic!("no card {key:?}"))
        .rect
}

/// What the documents' hit says at (X, Y): the topmost card there (a stand-in for `Documents::hit`).
fn over(c: &Cards, x: i32, y: i32) -> Over {
    let at = c.cards.iter().rev().find(|k| {
        x >= k.rect.x && y >= k.rect.y && x < k.rect.x + k.rect.w && y < k.rect.y + k.rect.h
    });
    match at.map(|k| k.key) {
        Some(CardId::Group(g)) => Over {
            group: Some(g),
            tab: None,
            zone: Zone::Group,
        },
        Some(CardId::Region(r)) => Over {
            group: None,
            tab: None,
            zone: Zone::Region(r),
        },
        None => Over {
            group: None,
            tab: None,
            zone: Zone::Outside,
        },
    }
}

/// A press on tab T of group G's strip: the point and what is there.
fn on_tab(c: &Cards, g: GroupId, t: TabId) -> ((i32, i32), Over) {
    let r = card(c, CardId::Group(g));
    let at = (r.x + px(40.0, c.scale), r.y + px(14.0, c.scale));
    (
        at,
        Over {
            group: Some(g),
            tab: Some(t),
            zone: Zone::Group,
        },
    )
}

/// Drag tab T of group G from its strip to (X, Y): what the drop zone lights, and the drop's command.
fn drop_at(
    wb: &Draft,
    w: WinId,
    c: &Cards,
    (g, t): (GroupId, TabId),
    (x, y): (i32, i32),
) -> (Option<(MoveTarget, Option<Rect>)>, Option<DropCommand>) {
    let ((px, py), press) = on_tab(c, g, t);
    let mut d = wb
        .drag_begin(w, c, &press, px, py)
        .expect("a drag on a tab");
    d.motion(wb, c, x, y);
    let there = over(c, x, y);
    let zone = d.zone(wb, c, &there);
    (zone, d.end(wb, c, &there, x, y))
}

#[test]
fn a_press_moves_a_scaled_threshold_before_it_is_a_drag() {
    let (wb, w, g1, g2, a) = scene(2.0);
    let c = cards(2.0, g1, g2);
    let ((x, y), press) = on_tab(&c, g1, a);
    let mut d = wb.drag_begin(w, &c, &press, x, y).expect("a drag on a tab");
    // 5 device px is 2.5 logical: under the 4 lp threshold at scale 2 (8 px), over it at scale 1
    d.motion(&wb, &c, x + 5, y);
    assert!(!d.started());
    d.motion(&wb, &c, x + 8, y);
    assert!(d.started());
}

#[test]
fn drop_targets_group_new_split_bottom_outside_tear_out() {
    for scale in [1.0, 2.0] {
        let (wb, w, g1, g2, a) = scene(scale);
        let c = cards(scale, g1, g2);
        let c2 = card(&c, CardId::Group(g2));
        let c1 = card(&c, CardId::Group(g1));
        let bottom = card(&c, CardId::Region(Region::Bottom));
        let from = (g1, a);
        let mv = |target| Some(DropCommand::TabMove { tab: a, target });
        // the other group's middle: into it, the whole card lit
        let (zone, cmd) = drop_at(&wb, w, &c, from, mid(c2));
        assert_eq!(zone, Some((MoveTarget::Group(g2), Some(c2))), "s{scale}");
        assert_eq!(cmd, mv(MoveTarget::Group(g2)), "s{scale}");
        // its right quarter: a new group to its right, the right half lit
        let (zone, cmd) = drop_at(&wb, w, &c, from, (c2.x + c2.w - 4, c2.y + c2.h / 2));
        let half = Rect {
            x: c2.x + c2.w / 2,
            w: c2.w - c2.w / 2,
            ..c2
        };
        assert_eq!(
            zone,
            Some((MoveTarget::NewGroup(g2, Side::Right), Some(half)))
        );
        assert_eq!(cmd, mv(MoveTarget::NewGroup(g2, Side::Right)));
        // its bottom quarter: a new group below
        let (_, cmd) = drop_at(&wb, w, &c, from, (c2.x + c2.w / 2, c2.y + c2.h - 4));
        assert_eq!(cmd, mv(MoveTarget::NewGroup(g2, Side::Down)));
        // the bottom panel takes no file, so its card shows no mark
        let (zone, cmd) = drop_at(&wb, w, &c, from, mid(bottom));
        assert_eq!((zone, cmd), (None, None));
        // outside the OS window: torn out, nothing lit
        let (zone, cmd) = drop_at(&wb, w, &c, from, (-40, c1.y));
        assert_eq!(zone, Some((MoveTarget::NewOsWindow, None)));
        assert_eq!(cmd, mv(MoveTarget::NewOsWindow));
        // its own group's middle, or no move past the threshold: nothing
        assert_eq!(drop_at(&wb, w, &c, from, mid(c1)).1, None);
        let ((px, py), _) = on_tab(&c, g1, a);
        assert_eq!(drop_at(&wb, w, &c, from, (px + 1, py + 1)).1, None);
        // the left dock's card is no drop target
        let left = card(&c, CardId::Region(Region::Left));
        assert_eq!(drop_at(&wb, w, &c, from, mid(left)).1, None);
        // the command as Lisp gets it: the move_tab op's arguments
        assert_eq!(
            mv(MoveTarget::NewGroup(g2, Side::Right))
                .unwrap()
                .command(w),
            (
                "tab-move",
                vec![
                    Val::Int(a.0 as i64),
                    Val::List(vec![
                        Val::Sym("new-group".into()),
                        Val::Int(g2.0 as i64),
                        Val::Sym("right".into())
                    ])
                ]
            )
        );
    }
}

/// One group's card alone, for a window with one group.
fn one_card(g: GroupId) -> Cards {
    Cards {
        scale: 1.0,
        width: 1920,
        height: 1080,
        cards: vec![Card {
            key: CardId::Group(g),
            rect: rect(1.0, 260, 60, 1400, 600),
        }],
    }
}

#[test]
fn each_edge_makes_a_tile_at_its_side_and_the_strip_takes_the_tab_in() {
    for scale in [1.0, 2.0] {
        let (mut wb, w, g1, g2, a) = scene(scale);
        // the tile of the dragged tab keeps another one, so it stays
        open_in(&mut wb, w, file("d.rs"), How::Pin, g1);
        let c = cards(scale, g1, g2);
        let c2 = card(&c, CardId::Group(g2));
        let from = (g1, a);
        let (mx, my) = mid(c2);
        let strip = px(34.0, scale);
        for (at, side, half) in [
            ((c2.x + 4, my), Side::Left, Rect { w: c2.w / 2, ..c2 }),
            ((mx, c2.y + strip + 4), Side::Up, Rect { h: c2.h / 2, ..c2 }),
        ] {
            let (zone, cmd) = drop_at(&wb, w, &c, from, at);
            let target = MoveTarget::NewGroup(g2, side);
            assert_eq!(zone, Some((target, Some(half))), "s{scale}");
            assert_eq!(cmd, Some(DropCommand::TabMove { tab: a, target }));
            let mut moved = wb.clone();
            moved.move_tab(a, target, U).unwrap();
            let groups = moved.groups(w);
            assert_eq!(groups.len(), 3);
            assert_eq!(moved.tabs_of(groups[1]), [a], "before the tile: {side:?}");
            check_rules(&moved).unwrap();
        }
        let (zone, _) = drop_at(&wb, w, &c, from, (c2.x + 4, c2.y + 4));
        assert_eq!(zone, Some((MoveTarget::Group(g2), Some(c2))), "the strip");
    }
}

#[test]
fn the_only_tab_of_a_tile_can_go_to_its_own_edge() {
    let (mut wb, w) = wb_1920();
    let a = open(&mut wb, w, file("a.rs"), How::Pin);
    let g = ag(&wb, w);
    let c = one_card(g);
    let r = card(&c, CardId::Group(g));
    let right = (r.x + r.w - 4, r.y + r.h / 2);
    let target = MoveTarget::NewGroup(g, Side::Right);
    let (zone, cmd) = drop_at(&wb, w, &c, (g, a), right);
    assert_eq!(zone.map(|z| z.0), Some(target));
    assert_eq!(cmd, Some(DropCommand::TabMove { tab: a, target }));
    // a text shows in both
    wb.move_tab(a, target, U).unwrap();
    let groups = wb.groups(w);
    assert_eq!(titles(&wb, groups[0]), titles(&wb, groups[1]));
    // a page goes to the side and leaves its tile empty
    let (mut wb, w) = wb_1920();
    let p = open(&mut wb, w, page("notices"), How::Pin);
    let g = ag(&wb, w);
    wb.move_tab(p, MoveTarget::NewGroup(g, Side::Left), U)
        .unwrap();
    let groups = wb.groups(w);
    assert_eq!(wb.tabs_of(groups[0]), [p]);
    assert_eq!(groups[1], g);
    assert!(wb.tabs_of(g).is_empty());
    check_rules(&wb).unwrap();
}

#[test]
fn a_press_on_a_control_or_a_card_body_is_no_drag() {
    let (wb, w, g1, g2, a) = scene(1.0);
    let c = cards(1.0, g1, g2);
    let c2 = card(&c, CardId::Group(g2));
    let (x, y) = mid(c2);
    assert!(wb.drag_begin(w, &c, &over(&c, x, y), x, y).is_none());
    // a button (a tab's ×) is a control: no drag, even on the gap's slack
    let ((px, py), mut press) = on_tab(&c, g1, a);
    press.tab = None;
    press.zone = Zone::Control;
    assert!(wb.drag_begin(w, &c, &press, px, py).is_none());
    // a hit on a tab the model does not have (a stale hit) is no drag
    let (_, mut stale) = on_tab(&c, g1, a);
    stale.tab = Some(TabId(9999));
    assert!(wb.drag_begin(w, &c, &stale, px, py).is_none());
}

#[test]
fn live_resize_is_one_realisation_per_frame_at_most() {
    for scale in [1.0, 2.0] {
        let (wb, w, g1, g2, _) = scene(scale);
        let c = cards(scale, g1, g2);
        let (c1, c2) = (card(&c, CardId::Group(g1)), card(&c, CardId::Group(g2)));
        // the divider: the gap between the two groups' cards
        let gx = (c1.x + c1.w + c2.x) / 2;
        let gy = c1.y + c1.h / 2;
        let here = over(&c, gx, gy);
        assert_eq!(here.zone, Zone::Outside);
        let mut d = wb.drag_begin(w, &c, &here, gx, gy).expect("a divider");
        assert_eq!(d.divider(), Some(Axis::Row));
        assert!(wb.on_divider(w, &c, &here, gx, gy));
        assert_eq!(d.take_live(), None, "nothing before a move");
        // many motions in one frame: one resize handed on, the newest
        for dx in 1..=20 {
            d.motion(&wb, &c, gx - dx * 10, gy);
        }
        let Some(DropCommand::SplitResize { path, weights }) = d.take_live() else {
            panic!("a live split resize")
        };
        assert_eq!(path, Vec::<usize>::new());
        assert!(
            (weights.iter().sum::<f32>() - 1.0).abs() < 1e-3,
            "{weights:?}"
        );
        assert!(weights[0] < weights[1], "{weights:?}");
        assert_eq!(d.take_live(), None, "at most one per frame");
        d.motion(&wb, &c, gx - 150, gy);
        assert!(d.take_live().is_some(), "the next frame's");
        let end = d.end(&wb, &c, &over(&c, gx - 150, gy), gx - 150, gy);
        assert!(
            matches!(end, Some(DropCommand::SplitResize { .. })),
            "{end:?}"
        );
        // the bottom's top edge: the region's size, logical px
        let b = card(&c, CardId::Region(Region::Bottom));
        let by = b.y - px(3.0, scale);
        let at = (b.x + b.w / 2, by);
        let d = wb
            .drag_begin(w, &c, &over(&c, at.0, at.1), at.0, at.1)
            .expect("the bottom's divider");
        assert_eq!(d.divider(), Some(Axis::Column));
        let to = b.y - px(100.0, scale);
        assert_eq!(
            d.end(&wb, &c, &over(&c, at.0, to), b.x + b.w / 2, to),
            Some(DropCommand::RegionResize {
                region: Region::Bottom,
                size: ((b.y + b.h - to) as f32 / scale).round() as u32
            })
        );
    }
}
