//! The model types the §5.3 samples show, and their presentations (Rust; the Luau samples present them the same way).

use std::sync::Arc;

use kvardi::Lp;
use mynd::spatial::Pair;
use mynd::view::{Ranged, TextPos};
use mynd::{Commands, Level, Obj, Present, Rd, Style, Ui};

mynd::model! {
    /// A file of the project.
    pub struct File { pub name: Arc<str>, pub dir: Arc<str> }
}

mynd::model! {
    /// An agent's message.
    pub struct Message { pub author: Arc<str>, pub time: Arc<str>, pub body: Arc<str> }
}

mynd::model! {
    /// A command of the palette.
    pub struct Command { pub label: Arc<str> }
}

mynd::model! {
    /// A segment of the status bar.
    pub struct Segment { pub text: Arc<str> }
}

mynd::model! {
    /// A hunk of a diff: where it starts on the old side and on the new side (logical px).
    pub struct Hunk { pub old: f64, pub new: f64 }
}

mynd::model! {
    /// A range of a document: a diff's removed or added lines, a comment.
    pub struct Mark { pub from: TextPos, pub to: TextPos }
}

impl Pair for Hunk {
    fn pair(it: Obj<Self>, r: &Rd) -> (Lp, Lp) {
        (Lp(it.old(r) as f32), Lp(it.new(r) as f32))
    }
}

impl Ranged for Mark {
    fn range(it: Obj<Self>, r: &Rd) -> (TextPos, TextPos) {
        (it.from(r), it.to(r))
    }
}

impl Present for File {
    fn present(ui: &mut Ui, f: Obj<Self>) {
        ui.text(move |r| f.name(r).to_string());
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open").add("file.rename");
    }
}

impl Present for Message {
    fn present(ui: &mut Ui, m: Obj<Self>) {
        ui.card(Level::InBuffer, |ui| {
            ui.row(|ui| {
                ui.text(move |r| m.author(r).to_string());
                ui.text(move |r| m.time(r).to_string()).style(Style::Muted);
            });
            ui.text(move |r| m.body(r).to_string());
        });
    }
}

impl Present for Command {
    fn present(ui: &mut Ui, c: Obj<Self>) {
        ui.text(move |r| c.label(r).to_string());
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("command.run");
    }
}

impl Present for Segment {
    fn present(ui: &mut Ui, s: Obj<Self>) {
        ui.text(move |r| s.text(r).to_string());
    }
}
