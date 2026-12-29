//! The parts that the pages in the tabs share (the Clipboard, History, the page that deletes a text): the hairline, the
//! heading of a group, the foot with its buttons.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{BlockRef, Pad, Size, Style, Ui};
use tafl::Rd;

/// The room at the sides of a page.
pub(crate) const SIDE: f32 = 14.0;
/// The height of a heading and of a foot.
const HEADING: f32 = 28.0;
const FOOT: f32 = 46.0;

/// The key that a button shows for Enter.
pub(crate) const ENTER: &str = "\u{21b5}";

/// N things that are called WHAT, in words.
pub(crate) fn plural(n: usize, what: &str) -> String {
    match n {
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    }
}

/// A hairline over the whole width.
pub(crate) fn rule(ui: &mut Ui) {
    ui.row(|_| {})
        .width(Size::Fill(1.0))
        .height(Lp(1.0))
        .fill(T::BorderSubtle);
}

/// The heading of a group of rows.
pub(crate) fn heading(ui: &mut Ui, words: impl Fn(&Rd) -> String + 'static) {
    ui.row(move |ui| {
        ui.text(words).style(Style::Group);
    })
    .pad(Pad::xy(SIDE, 0.0))
    .height(Lp(HEADING))
    .centre();
}

/// The button CMD with the WORDS and the key BACK, which changes nothing.
pub(crate) fn out<'a>(
    ui: &'a mut Ui,
    cmd: &str,
    words: &str,
    back: &str,
    tag: &str,
) -> BlockRef<'a> {
    let mut b = ui.command_button(cmd);
    b.words(words).tag(tag);
    if !back.is_empty() {
        b.key_hint(back);
    }
    b
}

/// The row of the foot. LEFT is its room at the left: a flat button there has room of its own.
pub(crate) fn foot_row(ui: &mut Ui, left: f32, f: impl FnOnce(&mut Ui)) {
    ui.row(f)
        .pad(Pad {
            left,
            top: 0.0,
            right: SIDE,
            bottom: 0.0,
        })
        .gap(Lp(size::S2))
        .height(Lp(FOOT))
        .centre()
        .width(Size::Fill(1.0));
}
