//! The parts of a talk with somebody: what each side said, the lines between, and the field that the user writes in.

use kvardi::Lp;
use mot::Token;
use tafl::{AnyObj, Obj, Rd};

use super::size;
use crate::block::{Ink, Pad, Size, Style};
use crate::ui::{BlockRef, Ui};
use crate::value::Icon;
use crate::view::ViewModel;

impl Ui<'_> {
    /// What the user said: RUNS on a surface at the end edge, with the room before it that says whose words they are.
    pub fn said_by_user(&mut self, runs: &[(Ink, String)]) -> BlockRef<'_> {
        let runs = runs.to_vec();
        let mut b = self.row(move |ui| {
            ui.spacer();
            ui.column(move |ui| {
                ui.rich(&runs).line_high(Lp(size::SAID_LINE)).selectable(0);
            })
            .pad(Pad::xy(size::CHOICE_PAD, size::TREE_PAD))
            .at_most(Lp(size::SAID))
            .fill(Token::Control)
            .colour(Token::Border)
            .ring_current()
            .round(Token::RPop);
        });
        b.width(Size::Fill(1.0));
        b
    }

    /// A notice in a talk: its words can be selected, as what each side said ([`crate::BlockRef::selectable`]). LINK follows
    /// them, on their line or under it when there is no room.
    pub fn said_notice(
        &mut self,
        icon: &'static str,
        tone: super::Tone,
        words: &str,
        link: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let runs = [(Ink::Plain, words.to_owned())];
        self.notice_box(icon, tone, move |ui| {
            ui.row(move |ui| {
                ui.rich(&runs).style(Style::Label).selectable(0);
                link(ui);
            })
            .gap(Lp(size::S1))
            .width(Size::Fill(1.0))
            .flow();
        })
    }

    /// A line of what was done: an icon, words, how long it took. F puts them.
    pub fn step_line(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.gap(Lp(size::S2))
            .height(Lp(size::STEP))
            .width(Size::Fill(1.0))
            .centre()
            .round(Token::RBtn);
        b
    }

    /// WORDS between two hairlines: something that parts what is above it from what is below it.
    pub fn parting_line(&mut self, words: &str) -> BlockRef<'_> {
        let words = words.to_owned();
        let mut b = self.row(move |ui| {
            let rule = |ui: &mut Ui| {
                ui.row(|_| {})
                    .width(Size::Fill(1.0))
                    .height(Lp(1.0))
                    .fill(Token::BorderSubtle);
            };
            rule(ui);
            ui.label(&words).style(Style::Small);
            rule(ui);
        });
        b.gap(Lp(size::S2))
            .height(Lp(size::STEP))
            .width(Size::Fill(1.0))
            .centre();
        b
    }

    /// The room of a [`Ui::newer_pill`] under the lines of a talk, while SHOWS computes that the pill is there: it stands
    /// under the list, in one column with it.
    pub fn pill_room(&mut self, shows: impl Fn(&Rd) -> bool + 'static) {
        self.when(shows, |ui| {
            ui.row(|_| {})
                .width(Size::Fill(1.0))
                .height(Lp(size::BUTTON + size::S2));
        });
    }

    /// The pill over the foot of a talk that the user scrolled away from its end: what WORDS computes (nothing: it is not
    /// there), and a click runs CMD on ARG. It is in a [`Ui::stack`] over the talk.
    pub fn newer_pill(
        &mut self,
        words: impl Fn(&Rd) -> String + Clone + 'static,
        cmd: &str,
        arg: Option<AnyObj>,
    ) {
        let (said, cmd) = (words.clone(), cmd.to_owned());
        self.when_block(
            move |r| !words(r).is_empty(),
            move |ui| {
                let said = said.clone();
                ui.card(crate::Level::Overlay, move |ui| {
                    ui.row(move |ui| {
                        ui.icon(|_| Icon("chevron-down"))
                            .width(Lp(size::GIT_MARK))
                            .colour(Token::Muted);
                        ui.text(said).style(Style::LabelMedium);
                    })
                    .gap(Lp(size::TREE_GAP))
                    .height(Lp(size::BUTTON))
                    .centre();
                })
                .pad(Pad::xy(size::S3, 0.0))
                .round(Token::RModal)
                .press(&cmd, arg);
            },
        )
        .foot();
    }

    /// The field of a talk: the text of the view V of words, which says HINT while it is empty, over the row that BAR puts.
    /// TAG names the text for its host, and NAME for an assistive technology. The box shows that the text has the keys.
    pub fn composer(
        &mut self,
        v: Obj<ViewModel>,
        (name, hint, tag): (&str, &str, &str),
        bar: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let (name, hint, tag) = (name.to_owned(), hint.to_owned(), tag.to_owned());
        let mut b = self.column(move |ui| {
            ui.view(v)
                .words(size::COMPOSER_ROWS)
                .hint(&hint)
                .label(&name)
                .tag(&tag)
                .width(Size::Fill(1.0));
            ui.row(bar)
                .gap(Lp(size::TREE_GAP))
                .centre()
                .width(Size::Fill(1.0));
        });
        b.pad(Pad::all(size::S2))
            .gap(Lp(size::S2))
            .width(Size::Fill(1.0))
            .fill(Token::Editor)
            .ring(Token::BorderStrong)
            .focus_within()
            .round(Token::RBtn);
        b
    }

    /// What waits for its turn, over the field of a talk: F puts its words and its buttons.
    pub fn queue_line(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad {
            left: size::CHOICE_PAD,
            top: size::S1,
            right: size::S1,
            bottom: size::S1,
        })
        .gap(Lp(size::S2))
        .width(Size::Fill(1.0))
        .centre()
        .fill(Token::Control)
        .colour(Token::Border)
        .ring_current()
        .round(Token::RBtn);
        b
    }
}
