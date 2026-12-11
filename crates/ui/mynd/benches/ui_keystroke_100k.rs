//! G1 (spec §17): typing in a document of 100,000 lines, with the Luau status bar live in the same window. Each
//! keystroke is one edit through the one writer and one frame at 4K (1920×1080 at scale 2). Bars: the UI work (the edit
//! and the frame) p99 ≤ 0.2 ms; the content damage one row; the CPU raster of that damage p99 ≤ 0.3 ms; the engine's
//! bookkeeping ≤ 30 % of its time. mynd wakes no GPU device (it has none); the app's own run counts that apart.

mod common;

use std::process::ExitCode;

use glitnir::backing::Backing;
use glitnir::layer::LayerKind;
use kvardi::Lp;
use mynd::lua::{Lua, Trust};
use mynd::{Args, Documents};
use skjal::{Document, Sel};
use skra::WriterId;
use vefr::Edit;

const LINES: usize = 100_000;
const WARM: usize = 200;
const KEYS: usize = 2_000;
const ME: WriterId = WriterId([1; 16]);
const BG: u32 = 0xff20_2020;

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let (sb, mut e) = common::engine();
    let mut w = common::win("dark");
    let mut docs = Documents::new();
    let mut lua = Lua::new(&mut e, &mut docs, Trust::User).expect("the Luau state");
    let p = sb.home().join("big.txt");
    let text: String = (0..LINES).map(|i| format!("line {i}\n")).collect();
    eitri::replace_file(tk, &p, text.as_bytes()).expect("write the file");
    let doc = docs.open_text(Document::open_file(tk, &p, false).expect("open the file"));
    let v = docs.open_view(&mut e, doc).expect("the view");
    docs.register("editor", move |ui, _| {
        ui.view(v).width(Lp(1920.0)).height(Lp(1056.0));
        Ok(())
    });
    let editor = docs
        .open(&mut e, "editor", Args::new(), common::at(1920.0, 1056.0))
        .expect("open the editor");
    let bar = common::status_bar(tk, &mut lua, &mut docs, &mut e, 1920.0, 1080.0);
    let roots = [editor, bar];
    let start = docs
        .text_doc(doc, |d| d.buffer().line_chars(20))
        .expect("the document")
        .expect("line 20")
        .start;
    docs.set_cursors(
        &mut e,
        v,
        ME,
        &[Sel {
            anchor: start,
            head: start,
        }],
    )
    .expect("the cursor");
    let lh = f64::from(
        w.fonts
            .metrics(tk, stafr::Role::Code, &common::scale(2.0))
            .line_height
            .0,
    );
    let mut backing = Backing::new(3840, 2160);
    for c in common::frame(tk, &mut docs, &mut e, &mut w, 2.0, &roots) {
        if c.kind == LayerKind::Content {
            backing.compose(c.scene.as_deref(), BG);
        }
    }
    e.set_timing(true);
    let s0 = e.stats();
    let (mut ui, mut raster) = (Vec::with_capacity(KEYS), Vec::with_capacity(KEYS));
    let mut tallest: f64 = 0.0;
    for k in 0..WARM + KEYS {
        let (commits, took) = common::ms(|| {
            docs.edit(
                tk,
                &mut e,
                v,
                ME,
                Edit {
                    at: start + k,
                    del: 0,
                    ins: "x".into(),
                },
            )
            .expect("the keystroke");
            common::frame(tk, &mut docs, &mut e, &mut w, 2.0, &roots)
        });
        let mut drew = 0.0;
        for c in commits.iter().filter(|c| c.kind == LayerKind::Content) {
            let (top, bottom) = c.damage.iter().fold((i32::MAX, i32::MIN), |(t, b), r| {
                (t.min(r.y), b.max(r.y + r.h))
            });
            if top <= bottom {
                tallest = tallest.max(f64::from(bottom - top));
            }
            for r in &c.damage {
                backing.damage(*r);
            }
            drew += common::ms(|| backing.compose(c.scene.as_deref(), BG)).1;
        }
        if k >= WARM {
            ui.push(took);
            raster.push(drew);
        }
    }
    let s1 = e.stats();
    let (work, books) = (
        (s1.work_ns - s0.work_ns) as f64,
        (s1.bookkeeping_ns - s0.bookkeeping_ns) as f64,
    );
    let mut b = common::Bench::new("ui_keystroke_100k");
    b.bar("ui_work_p99_ms", common::p99(&mut ui), 0.2);
    b.bar("damage_rows", tallest / lh, 1.0);
    b.bar("raster_p99_ms", common::p99(&mut raster), 0.3);
    b.bar("bookkeeping_share", books / (work + books).max(1.0), 0.3);
    b.finish(tk)
}
