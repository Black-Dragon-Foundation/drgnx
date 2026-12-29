//! The parts that the pages in the tabs share (the Clipboard, History, the page that deletes a text): the hairline, the
//! heading of a group, the foot with its buttons.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{BlockRef, Pad, Role, Size, Style, Ui};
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

/// What a foot says: WHAT there is, and what that means for the user in a line of its own (empty: nothing).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Says {
    pub what: String,
    pub more: String,
    /// Something failed: the sign of an error stands before the words.
    pub failed: bool,
    /// It waits for an answer: a screen reader says it at once.
    pub asks: bool,
}

impl Says {
    pub fn asks(what: impl Into<String>, more: impl Into<String>) -> Says {
        Says {
            what: what.into(),
            more: more.into(),
            failed: false,
            asks: true,
        }
    }

    pub fn is_nothing(&self) -> bool {
        self.what.is_empty()
    }
}

impl tafl::IntoDyn for Says {
    fn to_dyn(&self) -> tafl::Dyn {
        tafl::IntoDyn::to_dyn(&format!("{} {}", self.what, self.more))
    }
}

/// The foot that says SAYS beside its BUTTONS. No word is cut: a line that is too long goes on in the next one, and in a
/// NARROW page two lines stand over the buttons. With one line it is as high as [`foot_row`].
pub(crate) fn foot_says(
    ui: &mut Ui,
    narrow: bool,
    says: &Says,
    buttons: impl FnOnce(&mut Ui) + 'static,
) {
    let pad = Pad::xy(SIDE, (FOOT - size::BUTTON) / 2.0);
    let says = says.clone();
    if narrow && !says.more.is_empty() {
        ui.column(move |ui| {
            ui.row(move |ui| say(ui, &says))
                .gap(Lp(size::S2))
                .centre()
                .width(Size::Fill(1.0));
            ui.row(move |ui| {
                ui.spacer();
                buttons(ui);
            })
            .gap(Lp(size::S2))
            .centre()
            .width(Size::Fill(1.0));
        })
        .pad(pad)
        .gap(Lp(size::S2))
        .width(Size::Fill(1.0));
        return;
    }
    ui.row(move |ui| {
        say(ui, &says);
        buttons(ui);
    })
    .pad(pad)
    .gap(Lp(size::S2))
    .centre()
    .width(Size::Fill(1.0));
}

/// The words of SAYS with their sign.
fn say(ui: &mut Ui, says: &Says) {
    if says.failed {
        error_sign(ui);
    }
    let role = if says.asks || says.failed {
        Role::Alert
    } else {
        Role::Status
    };
    let (what, more) = (says.what.clone(), says.more.clone());
    ui.column(move |ui| {
        ui.label(&what)
            .style(Style::LabelStrong)
            .role(role)
            .width(Size::Fill(1.0))
            .wrap();
        if !more.is_empty() {
            ui.label(&more)
                .style(Style::Small)
                .role(role)
                .width(Size::Fill(1.0))
                .wrap();
        }
    })
    .width(Size::Fill(1.0));
}

/// The sign before the words of what failed.
pub(crate) fn error_sign(ui: &mut Ui) {
    ui.icon(|_| mynd::Icon("circle-x"))
        .width(Lp(size::CHEVRON))
        .colour(T::Error);
}
