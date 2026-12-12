//! Spec §17, round 2's bar: a streamed agent token damages only the last line, and the stream costs at most 1 % of a core
//! at 120 Hz with 50 tokens a second. The bench streams ten seconds into a reply of 200 paragraphs: 1,200 frames, a token
//! in 500 of them (the same schedule every run), each token appended to the last paragraph. The UI work is the model write
//! and the frame. Bars: the share of one core the UI work takes ≤ 1 %; the content damage of a token is at most one line
//! (counted); a token's work p99 is a metric with no bar until the first baseline (`crates/std/vag/baselines/ui.json`).

mod common;

use std::process::ExitCode;
use std::sync::Arc;

use common::{Bench, at, content_damage, engine, frame, message, ms, p99, scale, win};
use mynd::Documents;
use tafl::Origin;

const PARAS: usize = 200;
const SECONDS: usize = 10;
const HZ: usize = 120;
const TOKENS_PER_SECOND: usize = 50;
const WARM: usize = 60;

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let (_sb, mut e) = engine();
    let mut w = win("dark");
    let mut docs = Documents::new();
    let m = message::open(&mut e, &mut docs, PARAS, at(900.0, 1000.0));
    let roots = [m.instance];
    frame(tk, &mut docs, &mut e, &mut w, 1.0, &roots);
    let root = docs.root(m.instance).expect("the root");
    let last_block = docs.find(root, "text")[PARAS - 1];
    let line = docs
        .placed(last_block)
        .expect("the last paragraph is placed")
        .rect
        .to_px(&scale(1.0));
    let last = m.paras[PARAS - 1];
    // a few tokens first: the line cache and the atlases are warm
    for k in 0..WARM {
        e.write(Origin::Model, |wr| {
            last.update(wr, |p| p.text = Arc::from(format!("{} w{k}", p.text)));
        });
        frame(tk, &mut docs, &mut e, &mut w, 1.0, &roots);
    }
    let mut busy = 0.0;
    let mut tokens = Vec::with_capacity(SECONDS * TOKENS_PER_SECOND);
    let mut tallest: f64 = 0.0;
    for f in 0..SECONDS * HZ {
        let due = (f + 1) * TOKENS_PER_SECOND / HZ > f * TOKENS_PER_SECOND / HZ;
        let (commits, took) = ms(|| {
            if due {
                e.write(Origin::Model, |wr| {
                    last.update(wr, |p| p.text = Arc::from(format!("{} t", p.text)));
                });
            }
            frame(tk, &mut docs, &mut e, &mut w, 1.0, &roots)
        });
        busy += took;
        if due {
            tokens.push(took);
            let d = content_damage(&commits);
            let (top, bottom) = d.iter().fold((i32::MAX, i32::MIN), |(t, b), r| {
                (t.min(r.y), b.max(r.y + r.h))
            });
            if top <= bottom {
                tallest = tallest.max(f64::from(bottom - top));
            }
        }
    }
    let mut b = Bench::new("ui_stream_tokens");
    b.bar("core_share", busy / (SECONDS as f64 * 1000.0), 0.01);
    b.bar("damage_lines", tallest / f64::from(line.h), 1.0);
    b.metric("token_work_p99_ms", p99(&mut tokens));
    b.finish(tk)
}
