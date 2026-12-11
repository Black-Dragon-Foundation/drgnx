//! G7 (spec §17): a Luau module saved while its document is open. The module's file is written again with a new label,
//! 50 times; each time the bench waits for the watch to say it changed, loads it again and runs a frame. Bars: the save
//! to the frame that shows the new label p99 ≤ 50 ms; every state kept (the field's text typed before the first save).

mod common;

use std::process::ExitCode;

use mynd::lua::{Lua, Trust};
use mynd::{Args, Documents, TextEv};

const SAVES: usize = 50;

/// Wait until FD (the watch's wake socket, non-blocking) is readable: a blocking read of one byte on a clone, the
/// socket put back to non-blocking after (the bench is the UI loop here; the editor's loop polls the fd).
fn wait_readable(fd: std::os::fd::BorrowedFd<'_>) {
    use std::io::Read;
    let mut s = std::os::unix::net::UnixStream::from(fd.try_clone_to_owned().expect("the fd"));
    s.set_nonblocking(false).expect("blocking");
    let mut one = [0u8; 1];
    s.read_exact(&mut one).expect("the wake");
    s.set_nonblocking(true).expect("non-blocking again");
}

fn module(label: &str) -> String {
    format!(
        "local ui = require \"drgnx.ui\"\n\
         ui.doc(\"form\", function(ui)\n\
         \x20 local s = ui.state {{ q = \"\" }}\n\
         \x20 ui.column(function(ui)\n\
         \x20   ui.text(\"{label}\")\n\
         \x20   ui.input(s, \"q\", {{ hint = \"type\" }})\n\
         \x20 end)\n\
         end)\n"
    )
}

fn main() -> ExitCode {
    // the bench's own thread, which no runtime owns: it takes the blocking token
    saman::entry(run).expect("main takes the blocking token")
}

fn run(tk: &saman::Blocking) -> ExitCode {
    let (sb, mut e) = common::engine();
    let mut w = common::win("dark");
    let mut docs = Documents::new();
    let mut lua = Lua::new(&mut e, &mut docs, Trust::User).expect("the Luau state");
    let path = sb.home().join("form.luau");
    eitri::replace_file(tk, &path, module("label 0").as_bytes()).expect("write the module");
    lua.load(tk, &mut e, &mut docs, &path)
        .expect("load the module");
    let mut watch = lua.watch(tk).expect("the watch");
    let i = docs
        .open(&mut e, "form", Args::new(), common::at(800.0, 400.0))
        .expect("open the form");
    common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let root = docs.root(i).expect("the root");
    let input = *docs.find(root, "input").first().expect("the field");
    assert!(docs.set_focus(1, input), "the field takes no focus");
    docs.text_input(tk, &mut e, 1, TextEv::Commit("kept".into()));
    common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let mut took = Vec::with_capacity(SAVES);
    let (mut lost, mut stale) = (0u32, 0u32);
    for n in 1..=SAVES {
        let label = format!("label {n}");
        let ((), ms) = common::ms(|| {
            eitri::replace_file(tk, &path, module(&label).as_bytes()).expect("save the module");
            wait_readable(watch.fd());
            for p in watch.changed() {
                lua.load(tk, &mut e, &mut docs, &p)
                    .expect("reload the module");
            }
            common::frame(tk, &mut docs, &mut e, &mut w, 1.0, &[i]);
        });
        took.push(ms);
        let root = docs.root(i).expect("the root");
        let texts: Vec<String> = docs
            .find(root, "text")
            .into_iter()
            .map(|b| docs.text(&mut e, b))
            .collect();
        if !texts.iter().any(|t| t == &label) {
            stale += 1;
        }
        let field = *docs.find(root, "input").first().expect("the field");
        if docs.text(&mut e, field) != "kept" {
            lost += 1;
        }
    }
    let mut b = common::Bench::new("ui_hot_reload");
    b.bar("save_to_frame_p99_ms", common::p99(&mut took), 50.0);
    b.bar("reloads_not_shown", f64::from(stale), 0.0);
    b.bar("states_lost", f64::from(lost), 0.0);
    b.finish(tk)
}
