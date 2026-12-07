//! The raster thread off the UI thread: a raster that never finishes never holds the UI thread up, and a frame
//! waiting behind a busy raster is replaced by its window's newer one. The test waits on descriptors
//! (`saman::ui::wait_readable`), as the UI thread does.

use drgnx::frame::App;
use drgnx::raster::{Compose, Composed, Raster};
use glitnir::backing::Backings;
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, LayerKind, LayerProps};
use kvardi::Px;
use skel::event::{ConfigureEv, FrameDoneEv, Record, ShellEvent};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const W: u64 = 7;

fn configure(serial: u32) -> Record {
    Record::new(
        ShellEvent::Configure(ConfigureEv {
            w: 64,
            h: 48,
            states: 0,
            serial,
        }),
        W,
        0,
    )
}

/// Each frame the raster took: its scale generation and damage.
type Took = Arc<Mutex<VecDeque<(u64, Vec<Rect>)>>>;

/// A raster that reports each frame it takes, then waits until the test opens its gate (or ends: a closed gate lets
/// the raster go).
struct Gated {
    took: Took,
    signal: UnixStream,
    gate: UnixStream,
}

impl Compose for Gated {
    fn compose(&mut self, _: &mut Backings, f: &Frame, size: (i32, i32)) -> Composed {
        let damage: Vec<Rect> = f.layers.iter().flat_map(|l| l.damage.clone()).collect();
        saman::lock(&self.took).push_back((f.scale_gen, damage.clone()));
        // after the test's end nobody listens
        self.signal.write_all(&[1]).unwrap_or_default();
        let mut b = [0u8; 1];
        self.gate.read(&mut b).unwrap_or_default();
        Composed {
            window: f.window,
            scale_gen: f.scale_gen,
            size,
            pixels: Arc::default(),
            damage,
        }
    }
}

/// The test's side of a gated raster.
struct Probe {
    took: Took,
    signal: UnixStream,
    gate: UnixStream,
}

impl Probe {
    /// The next frame the raster took, waiting for it.
    fn next(&mut self) -> (u64, Vec<Rect>) {
        saman::ui::wait_readable(&[self.signal.as_fd()]).unwrap();
        let mut b = [0u8; 1];
        assert_eq!(self.signal.read(&mut b).unwrap(), 1);
        saman::lock(&self.took).pop_front().unwrap()
    }

    /// Let the raster finish the frame it holds.
    fn open(&mut self) {
        self.gate.write_all(&[1]).unwrap();
    }
}

fn gated() -> (Raster, Probe) {
    let took = Took::default();
    let (signal, heard) = UnixStream::pair().unwrap();
    let (gate, opener) = UnixStream::pair().unwrap();
    let raster = Raster::start(Gated {
        took: Arc::clone(&took),
        signal,
        gate,
    })
    .unwrap();
    (
        raster,
        Probe {
            took,
            signal: heard,
            gate: opener,
        },
    )
}

#[test]
fn the_ui_thread_never_waits_on_the_raster() {
    let (raster, mut probe) = gated();
    let mut app = App::new().unwrap();
    app.add_window(W, (64, 48), 120);
    let mut took = Vec::with_capacity(600);
    for n in 0..600u32 {
        let t0 = stund::Instant::now();
        app.step(configure(n + 1)).unwrap();
        let f = app.commit().expect("a changed, shown window commits");
        raster.submit(f, (64, 48));
        app.step(Record::new(
            ShellEvent::FrameDone(FrameDoneEv::default()),
            W,
            0,
        ))
        .unwrap();
        took.push(t0.elapsed());
    }
    // the raster took the first frame and never finished it
    assert_eq!(probe.next().0, 0);
    took.sort();
    let p99 = took[took.len() * 99 / 100];
    assert!(p99 < Duration::from_millis(2), "p99 {p99:?}");
}

#[test]
fn a_newer_snapshot_replaces_a_queued_one() {
    let (raster, mut probe) = gated();
    let frame = |scale_gen: u64, y: i32| Frame {
        window: W,
        scale_gen,
        layers: vec![LayerCommit {
            id: LayerId(0),
            kind: LayerKind::Root,
            scene: None,
            damage: vec![Rect::new(Px(0), Px(y), Px(8), Px(1))],
            props: LayerProps::default(),
        }],
    };
    raster.submit(frame(0, 0), (8, 8));
    // the raster is busy with the first frame: the next two wait, and the third replaces the second
    assert_eq!(probe.next().0, 0);
    raster.submit(frame(1, 1), (8, 8));
    raster.submit(frame(2, 2), (8, 8));
    probe.open();
    let (scale_gen, damage) = probe.next();
    assert_eq!(scale_gen, 2, "the newest waiting frame is composed next");
    // what the replaced frame owed is composed with it
    assert_eq!(
        damage,
        vec![
            Rect::new(Px(0), Px(2), Px(8), Px(1)),
            Rect::new(Px(0), Px(1), Px(8), Px(1))
        ]
    );
}
