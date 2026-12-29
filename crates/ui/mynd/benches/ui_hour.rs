//! G6 (spec §17): memory is flat after one hour of scripted use. The bench plays sixty virtual minutes on the virtual
//! clock (a minute is one scripted round: a reply opens, streams a hundred tokens with a frame each, takes a new
//! paragraph, and is closed; the Luau status bar stays open), then reads what was kept. Bars: the live heap after the
//! sixtieth minute is within 2 MB of its figure after the fifth; the engine's cells after the sixtieth minute equal
//! those after the fifth (the same screen); the blocks are the same. The hour's time is a metric. The PSS of the whole
//! process is the app bench's (`drgnx bench ui_hour`, which the window runner drives on the desktop).

mod common;

use std::process::ExitCode;
use std::sync::Arc;

use common::{Bench, at, engine, frame, live, message, ms, status_bar, win};
use mynd::Documents;
use mynd::lua::{Lua, Trust};
use tafl::Origin;

const MINUTES: usize = 60;
const SETTLED: usize = 5;
const TOKENS: usize = 100;
const PARAS: usize = 12;
const DRIFT_BYTES: i64 = 2 * 1024 * 1024;

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let mut docs = Documents::new();
    let mut lua = Lua::new(&mut e, &mut docs, Trust::User).expect("the Luau state");
    let bar = status_bar(tk, &mut lua, &mut docs, &mut e, 900.0, 1000.0);
    let (mut heap_settled, mut cells_settled, mut blocks_settled) = (0i64, 0u64, 0usize);
    let (mut heap_end, mut cells_end, mut blocks_end) = (0i64, 0u64, 0usize);
    let ((), hour_ms) = ms(|| {
        for minute in 1..=MINUTES {
            let m = message::open(&mut e, &mut docs, PARAS, at(900.0, 976.0));
            let roots = [m.instance, bar];
            let last = m.paras[PARAS - 1];
            for k in 0..TOKENS {
                e.write(Origin::Model, |wr| {
                    last.update(wr, |p| p.text = Arc::from(format!("{} w{k}", p.text)));
                });
                frame(tk, &mut docs, &mut e, &mut w, 1.0, &roots);
            }
            e.write(Origin::Model, |wr| {
                m.reply
                    .update(wr, |r| r.announce = Arc::from(format!("minute {minute}")));
            });
            frame(tk, &mut docs, &mut e, &mut w, 1.0, &[bar, m.instance]);
            docs.close(&mut e, m.instance);
            frame(tk, &mut docs, &mut e, &mut w, 1.0, &[bar]);
            if minute == SETTLED {
                (heap_settled, cells_settled, blocks_settled) =
                    (live(), e.stats().cells, docs.blocks());
            }
            if minute == MINUTES {
                (heap_end, cells_end, blocks_end) = (live(), e.stats().cells, docs.blocks());
            }
        }
    });
    let mut b = Bench::new("ui_hour");
    b.bar(
        "heap_drift_bytes",
        (heap_end - heap_settled) as f64,
        DRIFT_BYTES as f64,
    );
    b.bar("cell_drift", cells_end.abs_diff(cells_settled) as f64, 0.0);
    b.bar(
        "block_drift",
        blocks_end.abs_diff(blocks_settled) as f64,
        0.0,
    );
    b.metric("hour_ms", hour_ms);
    b.finish(tk)
}
