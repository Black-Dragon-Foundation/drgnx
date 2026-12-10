//! G3 Luau (spec §17): the file list sample over 10,000 files, 40 rows visible, built once by the Rust sample and once
//! by its Luau twin (`tests/samples/files.luau`). The live heap each one added (the engine's cells, the blocks, and for
//! Luau the Luau state's heap, which allocates through the same counting allocator) per visible row. Bar: Luau's
//! figure ≤ 2× Rust's.

mod common;

use std::process::ExitCode;
use std::sync::Arc;

use common::models::File;
use mynd::lua::{Lua, Trust};
use mynd::{Args, Documents};
use tafl::{Engine, List, Origin, Splice};

const FILES: usize = 10_000;
const VISIBLE: f32 = 40.0;
const RUNS: usize = 5;

fn files(e: &mut Engine) -> List<File> {
    let l = e.list::<File>();
    e.write(Origin::Model, |w| {
        let items = (0..FILES)
            .map(|i| {
                w.insert(File {
                    name: Arc::from(format!("file-{i}.rs")),
                    dir: Arc::from("src"),
                })
                .model_ref()
            })
            .collect();
        l.splice(w, Splice::Insert { after: None, items });
    });
    l
}

/// One run: the bytes the sample added per visible row, in Rust (false) or Luau (true).
fn one(b: &saman::Blocking, luau: bool) -> f64 {
    let (_sb, mut e) = common::engine();
    let mut w = common::win("dark");
    let row = w
        .fonts
        .metrics(b, stafr::Role::Ui, &common::scale(1.0))
        .line_height
        .0 as f32;
    let mut docs = Documents::new();
    docs.present::<File>();
    docs.expose::<File>();
    let list = files(&mut e);
    let before = common::live();
    let lua = if luau {
        let mut l = Lua::new(&mut e, &mut docs, Trust::User).expect("the Luau state");
        l.load(b, &mut e, &mut docs, &common::sample("files"))
            .expect("load the sample");
        Some(l)
    } else {
        docs.register("files", common::samples::files);
        None
    };
    let i = docs
        .open(
            &mut e,
            "files",
            Args::new().with_list(list),
            common::at(800.0, row * VISIBLE),
        )
        .expect("open the sample");
    common::frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let added = common::live() - before;
    drop(lua);
    added as f64 / f64::from(VISIBLE)
}

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let avg = |luau: bool| (0..RUNS).map(|_| one(tk, luau)).sum::<f64>() / RUNS as f64;
    let (rust, luau) = (avg(false), avg(true));
    let mut b = common::Bench::new("mynd_lua_cells");
    b.metric("rust_bytes_per_visible_row", rust);
    b.metric("luau_bytes_per_visible_row", luau);
    b.bar("luau_over_rust", luau / rust.max(1.0), 2.0);
    b.finish(tk)
}
