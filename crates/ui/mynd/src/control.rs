//! The controls that the kit draws whole: a choice of several (one part of it is on) and a switch; and the list that
//! gives what is typed in it to the field of its group.

use std::rc::Rc;

use kvardi::Lp;
use mot::Token;
use tafl::{AnyObj, Rd};

use crate::block::{BlockId, Kind, Pad, Size, Style};
use crate::host::Documents;
use crate::kit::size;
use crate::ui::{BlockRef, Ui};

/// What a block is that the kit draws whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Control {
    /// The parts are under it. It is one stop of Tab.
    Choice,
    /// A part of a choice, and whether it is the one that is on.
    Part(bool),
    /// A switch, and whether it is on.
    Switch(bool),
    /// The box of a row, and whether the row is marked.
    Mark(bool),
    /// The box of a row that is chosen or not, and whether it is.
    Check(bool),
    /// The ring of a row of which one is chosen, and whether it is this one.
    Radio(bool),
    /// The dot of a state.
    Dot(Dot),
    /// A disc in this colour under a letter or two.
    Disc(Token),
}

/// The dot of a state, one meaning for each: it never says what a word beside it does not say.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Dot {
    /// It runs now: a halo is around the dot.
    Runs,
    /// It is done.
    Done,
    /// It needs the user.
    NeedsYou,
    /// It starts, or it waits.
    Waits,
    Failed,
    /// It is stopped, it ended, or nobody knows: a ring.
    #[default]
    Off,
}

/// The measures of the parts of a choice: the room at the sides of the words (0: the parts share the width), the height,
/// and the letters.
type PartLook = (f32, f32, Style);

impl Ui<'_> {
    /// The dot of the state that STATE computes.
    pub fn dot(&mut self, state: impl Fn(&Rd) -> Dot + 'static) {
        self.switch(state, |ui, dot| {
            ui.row(|_| {})
                .width(Lp(size::STATE_DOT))
                .height(Lp(size::STATE_DOT))
                .control(Control::Dot(*dot));
        });
    }

    /// A disc in COLOUR with a SIGN of one letter; more letters make it wider.
    pub fn disc(&mut self, sign: &str, colour: Token) -> BlockRef<'_> {
        let wide = size::disc(sign);
        let sign = sign.to_owned();
        let mut b = self.row(move |ui| {
            ui.spacer();
            ui.label(&sign).style(Style::Sign).own_ink();
            ui.spacer();
        });
        b.width(Lp(wide))
            .height(Lp(size::DISC))
            .centre()
            .control(Control::Disc(colour));
        b
    }

    /// [`Ui::disc`] for the head of a page.
    pub fn big_disc(&mut self, sign: &str, colour: Token) -> BlockRef<'_> {
        let wide = size::big_disc(sign);
        let mut b = self.disc(sign, colour);
        b.width(Lp(wide)).height(Lp(size::BIG_DISC));
        b
    }

    /// A choice of several, named NAME: PARTS are each a command and its word, and ON computes which one is on.
    pub fn choice(
        &mut self,
        name: &str,
        parts: &[(&str, &str)],
        on: impl Fn(&Rd) -> usize + 'static,
    ) -> BlockRef<'_> {
        let look = (size::CHOICE_PAD, size::CHOICE_PART, Style::Label);
        self.choice_in(name, parts, look, on)
    }

    /// [`Ui::choice`] for the head of a small card.
    pub fn small_choice(
        &mut self,
        name: &str,
        parts: &[(&str, &str)],
        on: impl Fn(&Rd) -> usize + 'static,
    ) -> BlockRef<'_> {
        let look = (
            size::CHOICE_SMALL_PAD,
            size::CHOICE_SMALL_PART,
            Style::Small,
        );
        self.choice_in(name, parts, look, on)
    }

    /// [`Ui::choice`] over the whole width of its place: the parts share it.
    pub fn wide_choice(
        &mut self,
        name: &str,
        parts: &[(&str, &str)],
        on: impl Fn(&Rd) -> usize + 'static,
    ) -> BlockRef<'_> {
        // the words stand in the middle of their part, so no room at their sides is needed
        let look = (0.0, size::CHOICE_PART, Style::Label);
        let mut b = self.choice_in(name, parts, look, on);
        b.width(Size::Fill(1.0));
        b
    }

    fn choice_in(
        &mut self,
        name: &str,
        parts: &[(&str, &str)],
        (pad, high, style): PartLook,
        on: impl Fn(&Rd) -> usize + 'static,
    ) -> BlockRef<'_> {
        let on = Rc::new(on);
        let shares = pad == 0.0;
        let mut b = self.row(|ui| {
            for (i, (cmd, word)) in parts.iter().enumerate() {
                let (on, cmd, word) = (Rc::clone(&on), (*cmd).to_owned(), (*word).to_owned());
                ui.switch(
                    move |r| on(r) == i,
                    move |ui, on| {
                        let colour = if *on { Token::Fg } else { Token::Muted };
                        let mut part = ui.row(|ui| {
                            if shares {
                                ui.spacer();
                            }
                            ui.label(&word).style(style).colour(colour);
                            if shares {
                                ui.spacer();
                            }
                        });
                        if shares {
                            part.width(Size::Fill(1.0));
                        }
                        part.pad(Pad::xy(pad, 0.0))
                            .height(Lp(high))
                            .centre()
                            .label(&word)
                            .press(&cmd, None)
                            .control(Control::Part(*on));
                    },
                );
            }
        });
        b.pad(Pad::all(size::CHOICE_GAP))
            .gap(Lp(size::CHOICE_GAP))
            .centre()
            .label(name)
            .control(Control::Choice);
        b
    }

    /// A switch, named NAME, that runs CMD; ON computes whether it is on.
    pub fn toggle(&mut self, name: &str, cmd: &str, on: impl Fn(&Rd) -> bool + 'static) {
        self.toggle_of(name, cmd, None, on);
    }

    /// [`Ui::toggle`] of one object of many: CMD runs on ARG.
    pub fn toggle_of(
        &mut self,
        name: &str,
        cmd: &str,
        arg: Option<AnyObj>,
        on: impl Fn(&Rd) -> bool + 'static,
    ) {
        let (name, cmd) = (name.to_owned(), cmd.to_owned());
        self.switch(on, move |ui, on| {
            ui.row(|_| {})
                .width(Lp(size::SWITCH.0))
                .height(Lp(size::SWITCH.1))
                .label(&name)
                .press(&cmd, arg)
                .control(Control::Switch(*on));
        });
    }

    /// The box of a row that can be marked; a click on it runs CMD on ARG. A marked one has its NUMBER in the order of the
    /// marks, from 1.
    pub fn mark_box(
        &mut self,
        number: Option<usize>,
        cmd: &str,
        arg: Option<AnyObj>,
    ) -> BlockRef<'_> {
        let name = number.map_or_else(|| "Not marked".to_owned(), |n| format!("Mark {n}"));
        let mut b = self.row(|ui| {
            if let Some(n) = number {
                ui.spacer();
                ui.label(&n.to_string())
                    .style(Style::Tag)
                    .colour(Token::OnAccent);
                ui.spacer();
            }
        });
        b.width(Lp(size::MARK))
            .height(Lp(size::MARK))
            .centre()
            .label(&name)
            .press(cmd, arg)
            .control(Control::Mark(number.is_some()));
        b
    }

    /// The box of a row that is chosen or not, named NAME; a click on it runs CMD on ARG.
    pub fn check_box(
        &mut self,
        on: bool,
        name: &str,
        cmd: &str,
        arg: Option<AnyObj>,
    ) -> BlockRef<'_> {
        let mut b = self.row(|ui| {
            if on {
                ui.spacer();
                ui.icon(|_| crate::Icon("check"))
                    .width(Lp(size::MARK_CHECK))
                    .colour(Token::OnAccent);
                ui.spacer();
            }
        });
        b.width(Lp(size::MARK))
            .height(Lp(size::MARK))
            .centre()
            .label(name)
            .press(cmd, arg)
            .control(Control::Check(on));
        b
    }

    /// A row of a few of which one is on: a ring, filled when ON, TITLE beside it, and what F draws under the title. A
    /// click on it runs CMD. OFF: it cannot be chosen.
    pub fn radio_row(
        &mut self,
        on: bool,
        off: bool,
        title: &str,
        cmd: &str,
        f: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let ink = if off { Token::Muted } else { Token::Fg };
        let mut b = self.row(|ui| {
            ui.row(|_| {})
                .width(Lp(size::MARK))
                .height(Lp(size::MARK))
                .label(title)
                .control(Control::Radio(on));
            ui.column(|ui| {
                ui.label(title).style(Style::Label).colour(ink).wrap();
                f(ui);
            })
            .gap(Lp(size::S1))
            .width(Size::Fill(1.0));
        });
        b.gap(Lp(size::S2))
            .pad(Pad::all(size::S2))
            .width(Size::Fill(1.0))
            .round(Token::RBtn)
            .label(title);
        // the chosen row has the calm ground of the panel, also on a tinted card
        if on {
            b.fill(Token::Panel).ring(Token::Accent);
        }
        if !off {
            b.press(cmd, None);
        }
        b
    }

    /// The box of a heading whose rows are chosen in part, as [`Ui::check_box`]: a bar stands in it.
    pub fn part_box(&mut self, name: &str, cmd: &str, arg: Option<AnyObj>) -> BlockRef<'_> {
        let mut b = self.row(|ui| {
            ui.spacer();
            ui.row(|_| {})
                .width(Lp(size::MARK_BAR.0))
                .height(Lp(size::MARK_BAR.1))
                .fill(Token::OnAccent);
            ui.spacer();
        });
        b.width(Lp(size::MARK))
            .height(Lp(size::MARK))
            .centre()
            .label(name)
            .press(cmd, arg)
            .control(Control::Check(true));
        b
    }

    /// The sign of one of several writers: the first letter of its NAME in a round spot of COLOUR.
    pub fn initial(&mut self, name: &str, colour: Token) -> BlockRef<'_> {
        let letter: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
        let mut b = self.row(|ui| {
            ui.spacer();
            ui.label(&letter).style(Style::Tag).colour(Token::Editor);
            ui.spacer();
        });
        b.width(Lp(size::INITIAL))
            .height(Lp(size::INITIAL))
            .centre()
            .fill(colour)
            .round(Token::RPop);
        b
    }
}

impl Documents {
    fn control_of(&self, b: BlockId) -> Option<Control> {
        self.tree.get(b)?.mods.control
    }

    /// The part that is on in the choice B.
    pub(crate) fn part_on(&self, b: BlockId) -> Option<BlockId> {
        self.control_of(b).filter(|c| *c == Control::Choice)?;
        let under = self.tree.subtree(b);
        under
            .into_iter()
            .find(|x| self.control_of(*x) == Some(Control::Part(true)))
    }

    /// The command of the part beside the one that is on (BACK: the one before it), in the choice that has the focus of
    /// window WINDOW. None: the focus is on no choice, or there is no such part.
    pub fn choice_step(&self, window: u64, back: bool) -> Option<(bod::CommandId, Option<AnyObj>)> {
        let choice = self.focused(window)?;
        let on = self.part_on(choice)?;
        let parts: Vec<BlockId> = self
            .tree
            .subtree(choice)
            .into_iter()
            .filter(|x| matches!(self.control_of(*x), Some(Control::Part(_))))
            .collect();
        let at = parts.iter().position(|x| *x == on)?;
        let to = if back { at.checked_sub(1)? } else { at + 1 };
        self.tree.get(*parts.get(to)?)?.mods.press.clone()
    }

    /// The block that a typed text goes to in window WINDOW: the field or the view that has the focus, or the field of
    /// the list that has it, when that list gives its letters ([`BlockRef::letters_to_field`]).
    pub fn text_target(&self, window: u64) -> Option<BlockId> {
        let b = self.focused(window)?;
        let n = self.tree.get(b)?;
        if matches!(n.kind, Kind::Input { .. } | Kind::View(_)) {
            return Some(b);
        }
        self.field_of_list(b)
    }

    /// The field that gets what is typed in the list B.
    pub(crate) fn field_of_list(&self, b: BlockId) -> Option<BlockId> {
        let n = self.tree.get(b).filter(|n| n.mods.letters_to_field)?;
        let group = n.mods.group.as_ref()?;
        let root = self.instance(n.key.instance)?.root;
        self.tree.subtree(root).into_iter().find(|x| {
            self.tree.get(*x).is_some_and(|m| {
                matches!(m.kind, Kind::Input { .. }) && m.mods.group.as_ref() == Some(group)
            })
        })
    }
}
