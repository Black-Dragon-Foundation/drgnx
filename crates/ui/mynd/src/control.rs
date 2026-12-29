//! The controls that the kit draws whole: a choice of several (one part of it is on) and a switch; and the list that
//! gives what is typed in it to the field of its group.

use std::rc::Rc;

use kvardi::Lp;
use mot::Token;
use tafl::{AnyObj, Rd};

use crate::block::{BlockId, Kind, Pad, Style};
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

    /// A disc in COLOUR with a SIGN of one letter; two letters make it wider.
    pub fn disc(&mut self, sign: &str, colour: Token) -> BlockRef<'_> {
        let wide = if sign.chars().count() > 1 {
            size::DISC_WIDE
        } else {
            size::DISC
        };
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

    /// A choice of several, named NAME: PARTS are each a command and its word, and ON computes which one is on.
    pub fn choice(
        &mut self,
        name: &str,
        parts: &[(&str, &str)],
        on: impl Fn(&Rd) -> usize + 'static,
    ) -> BlockRef<'_> {
        let on = Rc::new(on);
        let mut b = self.row(|ui| {
            for (i, (cmd, word)) in parts.iter().enumerate() {
                let (on, cmd, word) = (Rc::clone(&on), (*cmd).to_owned(), (*word).to_owned());
                ui.switch(
                    move |r| on(r) == i,
                    move |ui, on| {
                        let colour = if *on { Token::Fg } else { Token::Muted };
                        ui.row(|ui| {
                            ui.label(&word).style(Style::Label).colour(colour);
                        })
                        .pad(Pad::xy(size::CHOICE_PAD, 0.0))
                        .height(Lp(size::CHOICE_PART))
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
        let (name, cmd) = (name.to_owned(), cmd.to_owned());
        self.switch(on, move |ui, on| {
            ui.row(|_| {})
                .width(Lp(size::SWITCH.0))
                .height(Lp(size::SWITCH.1))
                .label(&name)
                .press(&cmd, None)
                .control(Control::Switch(*on));
        });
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
