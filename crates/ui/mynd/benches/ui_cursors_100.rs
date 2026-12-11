//! G5 full (spec §17): 100 cursors typing in a `view`. The user has one cursor on each of the first 100 lines of a
//! 10,000-line document, all visible; each keystroke is one IME commit, which writes at every cursor through the one
//! writer. Bars: one marking pass a keystroke (one transaction); the UI work (the commit and the frame) p99 ≤ 2 ms; the
//! content damage no more than the 100 rows holding cursors.

mod common;

use std::process::ExitCode;

use glitnir::layer::LayerKind;
use kvardi::Lp;
use mynd::{Args, Documents, TextEv};
use skjal::{Document, Sel};
use skra::WriterId;

const LINES: usize = 10_000;
const CURSORS: usize = 100;
const WARM: usize = 100;
const KEYS: usize = 1_000;
const ME: WriterId = WriterId([1; 16]);

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let (sb, mut e) = common::engine();
    let mut w = common::win("dark");
    let mut docs = Documents::new();
    docs.set_user_writer(ME);
    let p = sb.home().join("lines.txt");
    let text: String = (0..LINES).map(|i| format!("line {i}\n")).collect();
    eitri::replace_file(tk, &p, text.as_bytes()).expect("write the file");
    let doc = docs.open_text(Document::open_file(tk, &p, false).expect("open the file"));
    let v = docs.open_view(&mut e, doc).expect("the view");
    let lh = w
        .fonts
        .metrics(tk, stafr::Role::Code, &common::scale(1.0))
        .line_height
        .0 as f32;
    let h = lh * (CURSORS as f32 + 2.0);
    docs.register("editor", move |ui, _| {
        ui.view(v).width(Lp(1920.0)).height(Lp(h));
        Ok(())
    });
    let i = docs
        .open(&mut e, "editor", Args::new(), common::at(1920.0, h))
        .expect("open the editor");
    let sels: Vec<Sel> = (0..CURSORS)
        .map(|n| {
            let at = docs
                .text_doc(doc, |d| d.buffer().line_chars(n))
                .expect("the document")
                .expect("the line")
                .start;
            Sel {
                anchor: at,
                head: at,
            }
        })
        .collect();
    docs.set_cursors(&mut e, v, ME, &sels).expect("the cursors");
    common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let root = docs.root(i).expect("the root");
    let b = *docs.find(root, "view").first().expect("the view block");
    assert!(docs.set_focus(1, b), "the view takes no focus");
    common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let mut ui = Vec::with_capacity(KEYS);
    let (mut passes_max, mut passes_min) = (0u64, u64::MAX);
    let mut rows_max: f64 = 0.0;
    for k in 0..WARM + KEYS {
        let before = e.stats().mark_passes;
        let (commits, took) = common::ms(|| {
            docs.text_input(tk, &mut e, 1, TextEv::Commit("x".into()));
            common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i])
        });
        let passes = e.stats().mark_passes - before;
        let rows: f64 = commits
            .iter()
            .filter(|c| c.kind == LayerKind::Content)
            .flat_map(|c| c.damage.iter())
            .map(|r| f64::from(r.h) / f64::from(lh))
            .sum();
        if k >= WARM {
            ui.push(took);
            passes_max = passes_max.max(passes);
            passes_min = passes_min.min(passes);
            rows_max = rows_max.max(rows);
        }
    }
    let mut b = common::Bench::new("ui_cursors_100");
    b.bar("mark_passes_per_keystroke", passes_max as f64, 1.0);
    // and at least one: a keystroke that wrote nothing would pass the bar above for the wrong reason
    b.bar("no_marking_pass", f64::from(u8::from(passes_min == 0)), 0.0);
    b.bar("ui_work_p99_ms", common::p99(&mut ui), 2.0);
    b.bar("damaged_rows", rows_max, CURSORS as f64);
    b.finish(tk)
}
