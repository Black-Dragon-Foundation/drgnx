//! A frame that could not be made (docs/develop/render-plan.md, "In the editor").
//! test-pattern: the real app, and the run loop's own `submit` over buffers in plain memory. The fault is `App::fail_next`: the
//! next frame fails after it did all of its work, as one whose layers could not be drawn.

use super::*;
use crate::raster::{Raster, Scenes};
use crate::run::{Targets, submit};
use glitnir::geom::disjoint;
use glitnir::pool::{Leases, Memory, Pool};
use skel::event::{ConfigureEv, ShellEvent};

pub(super) mod hub;
const W: u64 = 7;
const SIZE: (i32, i32) = (900, 600);

/// The buffers of window W, and how many pictures came back unpainted.
#[derive(Default)]
struct Buffers {
    pool: Pool,
    back: usize,
}

impl Targets for Buffers {
    fn target(&mut self, _: u64, (w, h): (i32, i32)) -> villa::Result<Option<Leases>> {
        self.pool
            .begin((w, h), 0, |_| Ok::<_, ()>(Memory::plain(w, h)))
            .map(Some)
            .map_err(|e| villa::Error::internal(format!("{e:?}")))
    }

    fn give_back(&mut self, _: u64, leases: Leases) {
        assert!(self.pool.give_back(leases), "the target is open");
        self.back += 1;
    }
}

/// An app with window W, which the compositor gave SIZE and which has no frame yet; its raster.
fn start(b: &saman::Blocking) -> (App, Raster) {
    let mut app = App::new(b).unwrap();
    app.add_window(W, SIZE, 120);
    let ev = ConfigureEv {
        w: SIZE.0,
        h: SIZE.1,
        states: 0,
        serial: 1,
    };
    app.step(Record::new(ShellEvent::Configure(ev), W, 0))
        .unwrap();
    (app, Raster::start(Scenes::new(0)).unwrap())
}

/// The first frame of the editor cannot be made: the editor ends with the reason, and not with an empty window.
#[test]
fn an_editor_whose_first_frame_fails_ends_with_the_reason() {
    saman::entry(|b| {
        let (mut app, raster) = start(b);
        let mut buffers = Buffers::default();
        app.fail_next = true;
        let e = submit(b, &mut app, &raster, &mut buffers).expect_err("it goes on");
        assert!(e.to_string().contains("The test's frame failed."), "{e}");
        assert_eq!(buffers.back, 1, "the buffer is free again");
        raster.end();
    })
    .unwrap();
}

/// A later frame cannot be made. The editor goes on and does not try again by itself, and what changed is not forgotten: the
/// next change draws all of the window.
#[test]
fn a_change_whose_frame_failed_is_drawn_with_the_next_one() {
    saman::entry(|b| {
        let (mut app, raster) = start(b);
        let mut buffers = Buffers::default();
        while app.commit(b).is_some() {
            app.committed(W, false);
        }
        assert!(app.has_shown());
        app.notices().post(tidindi::Notice {
            source: "test".into(),
            title: "It stands in a corner".into(),
            text: "Its damage is a small part of the window.".into(),
            ..tidindi::Notice::default()
        });
        app.fail_next = true;
        submit(b, &mut app, &raster, &mut buffers).expect("the editor goes on");
        assert!(!app.fail_next, "no frame was due");
        assert_eq!(buffers.back, 1, "the buffer is free again");
        assert!(app.due().is_empty(), "it would fail again and again");
        app.dirty(W);
        let frame = app.draw(b, W).unwrap().expect("the change is forgotten");
        let all = Rect::new(Px(0), Px(0), Px(SIZE.0), Px(SIZE.1));
        let damage = frame.layers.iter().flat_map(|l| &l.damage);
        let drawn: u64 = disjoint(damage.map(|d| d.intersect(&all)))
            .iter()
            .map(Rect::area)
            .sum();
        assert_eq!(drawn, all.area(), "a part of the window is left out");
        raster.end();
    })
    .unwrap();
}
