//! The drop-down and the number field of the kit. The kit holds what they do between two frames (the open list and its
//! lit row, the text of a number, why a number is refused); what they end with it gives the host
//! ([`Documents::take_given`]): a choice, or a number inside its bounds.
//!
//! A drop-down is one stop of Tab. Its open list is a popup over the page, inside the window. A number field gives its
//! number at Enter and when the keys leave it, never at each key.

use std::rc::Rc;

use kvardi::Lp;
use lykill::{KeyCode, Named};
use mot::Token;
use tafl::{AnyObj, Engine, Formula, Origin, Rd, Stage, State};

use crate::block::{BlockId, InstanceId, Kind, Pad, Role, Size, Style};
use crate::host::Documents;
use crate::kit::size;
use crate::ui::{BlockRef, Ui};
use crate::value::Icon;

/// The room between a drop-down and its open list, logical px.
const GAP: f32 = 2.0;

/// The width of a drop-down and of its list, logical px.
const DROP_WIDE: f32 = 200.0;

/// The width of the field of a number, logical px.
const NUMBER_WIDE: f32 = 88.0;

/// What a number may be.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Bounds {
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// No part after the point.
    pub whole: bool,
}

impl Bounds {
    /// TEXT as a number inside these bounds; none else.
    pub fn read(&self, text: &str) -> Option<f64> {
        let n: f64 = text.trim().parse().ok()?;
        let outside = !n.is_finite()
            || (self.whole && n.fract() != 0.0)
            || self.min.is_some_and(|m| n < m)
            || self.max.is_some_and(|m| n > m);
        (!outside).then_some(n)
    }

    /// Why a text is refused, with the bounds in words.
    pub fn words(&self) -> String {
        let what = if self.whole {
            "a whole number"
        } else {
            "a number"
        };
        match (self.min, self.max) {
            (Some(a), Some(b)) => format!("Type {what} from {a} to {b}."),
            (Some(a), None) => format!("Type {what} of {a} or more."),
            (None, Some(b)) => format!("Type {what} of {b} or less."),
            (None, None) => format!("Type {what}."),
        }
    }
}

/// What a control ended with.
#[derive(Clone, PartialEq, Debug)]
pub enum Chosen {
    Choice(String),
    Number(f64),
}

/// A control's end: the command of the control, its object, and the value.
#[derive(Clone, PartialEq, Debug)]
pub struct Given {
    pub command: bod::CommandId,
    pub argument: Option<AnyObj>,
    pub value: Chosen,
}

/// One drop-down.
pub(crate) struct Chooser {
    /// Each value with its words.
    choices: Vec<(String, String)>,
    chosen: Formula<String>,
    /// 0: the list is closed. Else the lit row, from 1.
    pub(crate) open: State<u64>,
    command: bod::CommandId,
    argument: Option<AnyObj>,
}

/// One number field.
pub(crate) struct Number {
    bounds: Bounds,
    /// The text of the value as the host has it.
    value: Formula<String>,
    /// What stands in the field.
    typed: State<String>,
    /// The host's text that the field has taken last: a field with this text is not edited.
    taken: State<String>,
    /// The last text that was given to the host.
    given: State<String>,
    /// Words under the field, and the typed text that they are about.
    said: State<(String, String)>,
    command: bod::CommandId,
    argument: Option<AnyObj>,
}

/// What a block is to these two controls.
#[derive(Clone)]
pub(crate) enum Part {
    /// The button of a drop-down.
    Drop(Rc<Chooser>),
    /// A row of its open list.
    Row(Rc<Chooser>, usize),
    /// The field of a number.
    Number(Rc<Number>),
}

impl Ui<'_> {
    /// A drop-down named NAME: CHOICES are each a value and its words, CHOSEN computes the value that is on. A choice is
    /// given to the host with COMMAND and ARGUMENT.
    pub fn drop_down(
        &mut self,
        name: &str,
        choices: &[(&str, &str)],
        chosen: impl Fn(&Rd) -> String + 'static,
        command: &str,
        argument: Option<AnyObj>,
    ) -> BlockRef<'_> {
        let chosen = Rc::new(chosen);
        let of = Rc::clone(&chosen);
        let rule = Rc::new(Chooser {
            choices: choices
                .iter()
                .map(|(v, w)| ((*v).to_owned(), (*w).to_owned()))
                .collect(),
            chosen: self.e.formula(self.slab, Stage::Formula, move |r| of(r)),
            open: self.e.state(self.slab, 0),
            command: bod::CommandId::from(command),
            argument,
        });
        let name = name.to_owned();
        let mut b = self.stack(|ui| {
            let (button, list) = (Rc::clone(&rule), Rc::clone(&rule));
            ui.switch(
                move |r| chosen(r),
                move |ui, value| {
                    let words = button
                        .choices
                        .iter()
                        .find(|(v, _)| v == value)
                        .map_or_else(|| value.clone(), |(_, w)| w.clone());
                    let part = Part::Drop(Rc::clone(&button));
                    ui.row(|ui| {
                        ui.label(&words).style(Style::Control).cut();
                        ui.spacer();
                        ui.icon(|_| Icon("chevron-down"))
                            .width(Lp(size::CHEVRON))
                            .colour(Token::Muted);
                    })
                    .pad(Pad::xy(size::S2, 0.0))
                    .width(Lp(DROP_WIDE))
                    .height(Lp(size::MENU_ROW))
                    .centre()
                    .fill(Token::Panel)
                    .ring(Token::BorderStrong)
                    .round(Token::RBtn)
                    .label(&format!("{name}: {words}"))
                    .part_of(part);
                },
            );
            let open = list.open;
            ui.switch(
                move |r| open.get(r) != 0,
                move |ui, shown| {
                    if *shown {
                        rows(ui, &list);
                    }
                },
            );
        });
        b.width(Lp(DROP_WIDE));
        b
    }

    /// A number named NAME with its UNIT: VALUE computes the number of the host. A typed number inside BOUNDS is given
    /// to the host with COMMAND and ARGUMENT.
    pub fn number_field(
        &mut self,
        name: &str,
        value: impl Fn(&Rd) -> f64 + 'static,
        bounds: Bounds,
        unit: &str,
        command: &str,
        argument: Option<AnyObj>,
    ) -> BlockRef<'_> {
        let value = self
            .e
            .formula(self.slab, Stage::Formula, move |r| value(r).to_string());
        let now = self.e.pull(value);
        let rule = Rc::new(Number {
            bounds,
            value,
            typed: self.e.state(self.slab, now.clone()),
            taken: self.e.state(self.slab, now),
            given: self.e.state(self.slab, String::new()),
            said: self.e.state(self.slab, (String::new(), String::new())),
            command: bod::CommandId::from(command),
            argument,
        });
        let (name, unit) = (name.to_owned(), unit.to_owned());
        let mut b = self.column(|ui| {
            ui.row(|ui| {
                ui.input(rule.typed)
                    .width(Lp(NUMBER_WIDE))
                    .label(&name)
                    .part_of(Part::Number(Rc::clone(&rule)));
                if !unit.is_empty() {
                    ui.label(&unit).style(Style::Small);
                }
            })
            .gap(Lp(size::S2))
            .centre();
            let (said, typed) = (rule.said, rule.typed);
            ui.switch(
                move |r| {
                    let (about, words) = said.get(r);
                    if about == typed.get(r) {
                        words
                    } else {
                        String::new()
                    }
                },
                |ui, words| {
                    if !words.is_empty() {
                        ui.label(words)
                            .style(Style::Small)
                            .colour(Token::Error)
                            .role(Role::Alert)
                            .wrap();
                    }
                },
            );
        });
        b.gap(Lp(size::S1));
        b
    }
}

/// The open list of a drop-down.
fn rows(ui: &mut Ui, rule: &Rc<Chooser>) {
    let rule = Rc::clone(rule);
    ui.card(crate::Level::Overlay, move |ui| {
        for (i, (_, words)) in rule.choices.iter().enumerate() {
            let (open, words) = (rule.open, words.clone());
            let part = Part::Row(Rc::clone(&rule), i);
            ui.switch(
                move |r| open.get(r) == i as u64 + 1,
                move |ui, lit| {
                    let mut row = ui.row(|ui| {
                        ui.label(&words).style(Style::Control).cut();
                    });
                    row.pad(Pad::xy(size::S2, 0.0))
                        .width(Size::Fill(1.0))
                        .height(Lp(size::MENU_ROW))
                        .centre()
                        .round(Token::RBtn)
                        .label(&words)
                        .part_of(part.clone());
                    if *lit {
                        row.fill(Token::AccentTint);
                    }
                },
            );
        }
    })
    .pad(Pad::all(size::S1))
    .width(Lp(DROP_WIDE))
    .popup(size::MENU_ROW + GAP);
}

impl Documents {
    /// What the controls ended with in window WINDOW since the last call.
    pub fn take_given(&mut self, window: u64) -> Vec<Given> {
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.inp.given)
            .into_iter()
            .partition(|(w, _)| *w == window);
        self.inp.given = rest;
        mine.into_iter().map(|(_, g)| g).collect()
    }

    /// [`Documents::take_given`] for the controls of COMMAND alone; the rest stays.
    pub fn take_given_for(&mut self, window: u64, command: &str) -> Vec<Given> {
        let command = bod::CommandId::from(command);
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.inp.given)
            .into_iter()
            .partition(|(w, g)| *w == window && g.command == command);
        self.inp.given = rest;
        mine.into_iter().map(|(_, g)| g).collect()
    }

    fn part(&self, b: BlockId) -> Option<Part> {
        self.tree.get(b)?.mods.part_of.clone()
    }

    /// The open list of window WINDOW: its popup, over everything else of the page.
    pub(crate) fn popup_of(&self, window: u64) -> Option<BlockId> {
        let button = *self.inp.open.get(&window)?;
        let around = self.tree.get(button)?.parent?;
        // the button stands in the arm of a switch: the list is a sibling of that arm
        let stack = self.tree.get(around)?.parent.unwrap_or(around);
        self.tree
            .subtree(stack)
            .into_iter()
            .find(|x| self.tree.get(*x).is_some_and(|n| n.mods.popup.is_some()))
    }

    fn set_open(&self, e: &mut Engine, rule: &Chooser, to: u64) {
        let open = rule.open;
        e.write(Origin::Model, |w| open.set(w, to));
    }

    /// Close the open list of window WINDOW.
    fn close_list(&mut self, e: &mut Engine, window: u64) {
        if let Some(button) = self.inp.open.remove(&window)
            && let Some(Part::Drop(rule)) = self.part(button)
        {
            self.set_open(e, &rule, 0);
        }
    }

    fn give_choice(&mut self, window: u64, rule: &Chooser, at: usize) {
        if let Some((value, _)) = rule.choices.get(at) {
            let given = Given {
                command: rule.command.clone(),
                argument: rule.argument,
                value: Chosen::Choice(value.clone()),
            };
            self.inp.given.push((window, given));
        }
    }

    /// A primary click on BLOCKS (innermost first) of window WINDOW: it opens a list, chooses a row of it, or closes the
    /// open one. Whether the click was for these controls.
    pub(crate) fn choose_click(&mut self, e: &mut Engine, window: u64, blocks: &[BlockId]) -> bool {
        let hit = blocks.iter().find_map(|b| Some((*b, self.part(*b)?)));
        match hit {
            Some((button, Part::Drop(rule))) => {
                let was = self.inp.open.get(&window) == Some(&button);
                self.close_list(e, window);
                self.choose_block(window, button);
                if !was {
                    self.open_list(e, window, button, &rule);
                }
                true
            }
            Some((_, Part::Row(rule, at))) => {
                self.give_choice(window, &rule, at);
                self.close_list(e, window);
                true
            }
            Some((_, Part::Number(_))) | None => {
                self.close_list(e, window);
                false
            }
        }
    }

    fn open_list(&mut self, e: &mut Engine, window: u64, button: BlockId, rule: &Chooser) {
        let chosen = e.pull(rule.chosen);
        let at = rule.choices.iter().position(|(v, _)| *v == chosen);
        self.set_open(e, rule, at.unwrap_or(0) as u64 + 1);
        self.inp.open.insert(window, button);
    }

    /// KEY on the focused block B, when it is a drop-down or a number field. Whether the key was theirs.
    pub(crate) fn control_key(
        &mut self,
        e: &mut Engine,
        window: u64,
        b: BlockId,
        key: KeyCode,
    ) -> bool {
        match self.part(b) {
            Some(Part::Drop(rule)) => self.drop_key(e, window, b, &rule, key),
            Some(Part::Number(rule)) => match key {
                KeyCode::Named(Named::Enter) => {
                    self.give_number(e, window, &rule, true);
                    true
                }
                KeyCode::Named(Named::Escape) => {
                    let (typed, taken) = (rule.typed, e.peek(rule.taken));
                    if e.peek(typed) == taken {
                        return false;
                    }
                    let said = rule.said;
                    e.write(Origin::Model, |w| {
                        typed.set(w, taken);
                        said.set(w, (String::new(), String::new()));
                    });
                    true
                }
                _ => false,
            },
            Some(Part::Row(..)) | None => false,
        }
    }

    fn drop_key(
        &mut self,
        e: &mut Engine,
        window: u64,
        button: BlockId,
        rule: &Chooser,
        key: KeyCode,
    ) -> bool {
        let n = rule.choices.len();
        if n == 0 {
            return false;
        }
        let lit = usize::try_from(e.peek(rule.open)).unwrap_or(0);
        // the next choice after AT whose words begin with C
        let next = |at: usize, c: char| {
            let c = c.to_lowercase().to_string();
            (1..=n).map(|i| (at + i) % n).find(|i| {
                rule.choices
                    .get(*i)
                    .is_some_and(|(_, w)| w.to_lowercase().starts_with(&c))
            })
        };
        if lit == 0 {
            return match key {
                KeyCode::Named(Named::Enter | Named::Down | Named::Up) | KeyCode::Char(' ') => {
                    self.open_list(e, window, button, rule);
                    true
                }
                KeyCode::Char(c) => {
                    let chosen = e.pull(rule.chosen);
                    let at = rule.choices.iter().position(|(v, _)| *v == chosen);
                    let to = next(at.unwrap_or(n - 1), c);
                    if let Some(to) = to {
                        self.give_choice(window, rule, to);
                    }
                    to.is_some()
                }
                _ => false,
            };
        }
        let at = lit - 1;
        let to = match key {
            KeyCode::Named(Named::Down) => (at + 1).min(n - 1),
            KeyCode::Named(Named::Up) => at.saturating_sub(1),
            KeyCode::Named(Named::Home) => 0,
            KeyCode::Named(Named::End) => n - 1,
            KeyCode::Named(Named::Enter) | KeyCode::Char(' ') => {
                self.give_choice(window, rule, at);
                self.close_list(e, window);
                return true;
            }
            KeyCode::Named(Named::Escape) => {
                self.close_list(e, window);
                return true;
            }
            KeyCode::Char(c) => next(at, c).unwrap_or(at),
            KeyCode::Named(_) => return false,
        };
        self.set_open(e, rule, to as u64 + 1);
        true
    }

    /// Give the typed number to the host, or say why it is not one. ASKED: the user pressed Enter, so the same number
    /// goes again (the host may have refused it).
    fn give_number(&mut self, e: &mut Engine, window: u64, rule: &Number, asked: bool) {
        let typed = e.peek(rule.typed);
        if typed == e.peek(rule.taken) || (!asked && typed == e.peek(rule.given)) {
            return;
        }
        match rule.bounds.read(&typed) {
            Some(n) => {
                let given = rule.given;
                e.write(Origin::Model, |w| given.set(w, typed));
                self.inp.given.push((
                    window,
                    Given {
                        command: rule.command.clone(),
                        argument: rule.argument,
                        value: Chosen::Number(n),
                    },
                ));
            }
            None => {
                let (said, words) = (rule.said, rule.bounds.words());
                e.write(Origin::Model, |w| said.set(w, (typed, words)));
            }
        }
    }

    /// Before a frame of window WINDOW: a field that the keys left gives its number, a list whose button the keys left
    /// closes, and each number field of MINE takes the host's new value, unless the user edits it.
    pub(crate) fn settle_controls(&mut self, e: &mut Engine, window: u64, mine: &[InstanceId]) {
        let focus = self.focused(window);
        if let Some(button) = self.inp.open.get(&window).copied()
            && focus != Some(button)
        {
            self.close_list(e, window);
        }
        if let Some(field) = self.inp.number_held.get(&window).copied()
            && focus != Some(field)
        {
            self.inp.number_held.remove(&window);
            if let Some(Part::Number(rule)) = self.part(field) {
                self.give_number(e, window, &rule, false);
            }
        }
        if let Some(f) = focus
            && matches!(self.part(f), Some(Part::Number(_)))
        {
            self.inp.number_held.insert(window, f);
        }
        let numbers: Vec<Rc<Number>> = mine
            .iter()
            .filter_map(|i| self.instance(*i))
            .flat_map(|x| self.tree.subtree(x.root))
            .filter(|b| {
                self.tree
                    .get(*b)
                    .is_some_and(|n| matches!(n.kind, Kind::Input { .. }))
            })
            .filter_map(|b| match self.part(b)? {
                Part::Number(rule) => Some(rule),
                Part::Drop(_) | Part::Row(..) => None,
            })
            .collect();
        for rule in numbers {
            let value = e.pull(rule.value);
            let taken = e.peek(rule.taken);
            if value == taken {
                continue;
            }
            let typed = e.peek(rule.typed);
            let (now, said, given) = (rule.taken, rule.said, rule.given);
            let field = rule.typed;
            e.write(Origin::Model, |w| {
                if typed == taken || typed == value {
                    field.set(w, value.clone());
                    said.set(w, (String::new(), String::new()));
                } else {
                    said.set(w, (typed, "Changed in the file.".to_owned()));
                }
                now.set(w, value);
                given.set(w, String::new());
            });
        }
    }
}
