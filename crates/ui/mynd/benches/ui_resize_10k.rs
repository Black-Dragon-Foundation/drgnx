//! G4 (spec §17): a window resize over code of long lines and a prose thread. A pane of two views (10,000 code lines
//! of 300 chars each, and 2,000 prose paragraphs of 600 chars) is resized every frame from 1920 to 960 logical px wide
//! and back, 4 px a frame, at scale 1. Bars: the UI work of a resize frame p99 ≤ 4 ms; the line at the top of each
//! view stays the top (the anchor line is put). The presented interval and the end of the re-wrap are the app's run
//! (`cargo xtask measure`), not this one.

mod common;

use std::process::ExitCode;

use kvardi::Lp;
use mynd::{Args, Documents, LpRect, Placement};
use skjal::Document;

const CODE: usize = 10_000;
const PROSE: usize = 2_000;
const H: f32 = 1080.0;

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let (sb, mut e) = common::engine();
    let mut w = common::win("dark");
    let mut docs = Documents::new();
    let mut open = |name: &str, text: String| {
        let p = sb.home().join(name);
        eitri::replace_file(tk, &p, text.as_bytes()).expect("write the file");
        docs.open_text(Document::open_file(tk, &p, false).expect("open the file"))
    };
    let code = open(
        "code.rs",
        (0..CODE)
            .map(|i| format!("let v{i:05} = {};\n", "f(a, b) + ".repeat(29)))
            .collect(),
    );
    let prose = open(
        "thread.md",
        (0..PROSE)
            .map(|i| {
                format!(
                    "{i}: {}\n\n",
                    "the agent read the file and wrote a plan. ".repeat(14)
                )
            })
            .collect(),
    );
    let vc = docs.open_view(&mut e, code).expect("the code view");
    let vp = docs.open_view(&mut e, prose).expect("the prose view");
    docs.register("pane", move |ui, _| {
        ui.row(|ui| {
            ui.view(vc);
            ui.view(vp);
        });
        Ok(())
    });
    let at = |width: f32| Placement {
        window: 1,
        rect: LpRect::new(Lp(0.0), Lp(0.0), Lp(width), Lp(H)),
    };
    let i = docs
        .open(&mut e, "pane", Args::new(), at(1920.0))
        .expect("open the pane");
    common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let root = docs.root(i).expect("the root");
    let views = docs.find(root, "view");
    let tops = |docs: &Documents| -> Vec<String> {
        views
            .iter()
            .map(|b| {
                docs.view_rows(*b)
                    .first()
                    .map(|r| r.1.chars().take(8).collect())
                    .unwrap_or_default()
            })
            .collect()
    };
    let first = tops(&docs);
    let mut ui = Vec::new();
    let mut moved = 0u32;
    let widths: Vec<f32> = (0..=240)
        .map(|k| 1920.0 - 4.0 * k as f32)
        .chain((0..=240).map(|k| 960.0 + 4.0 * k as f32))
        .collect();
    for width in widths {
        docs.place(i, at(width)).expect("the resize");
        let (_, took) = common::ms(|| common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i]));
        ui.push(took);
        if tops(&docs) != first {
            moved += 1;
        }
    }
    let mut b = common::Bench::new("ui_resize_10k");
    b.bar("ui_work_p99_ms", common::p99(&mut ui), 4.0);
    b.bar("frames_whose_top_line_moved", f64::from(moved), 0.0);
    b.metric("views", views.len() as f64);
    b.finish(tk)
}
