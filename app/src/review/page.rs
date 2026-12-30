//! What the tab "Review" and the undo card draw: their models and their one layout. [`super`] is the one writer of the
//! models. [`super::rows`] and [`super::text`] make the rows.
//!
//! From [`BOTH`] on the files stand beside the text of the selected one. A narrower page shows one of the two, and its foot
//! is the foot of what it shows.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Icon, Ink, Obj, Pad, Role, Size, Style, Ui};
use tafl::{AnyObj, List, State};

use crate::models::Keep;
use crate::parts::{SIDE, foot_row, rule};

/// From this width the words that a narrow page leaves out are there.
const WORDS: f32 = 420.0;
/// From this width the text stands beside the files.
const BOTH: f32 = 720.0;
/// The files beside a text.
const LIST: f32 = 420.0;
const HEAD: f32 = 50.0;
const GROUP: f32 = 28.0;
const FILE_FOOT: f32 = 38.0;
/// The columns of a line of a text, as in the compare view of a tab (`pane/compare.rs`).
const NUMBER: f32 = 44.0;
const SIGN: f32 = 18.0;
const LINE: f32 = 21.0;
const PART: f32 = 30.0;
/// The room at the sides of a row's surface, and before what stands in it.
const EDGE: f32 = 6.0;
const INDENT: f32 = 28.0;
/// The sign of a file that has no box.
const DASH: (f32, f32) = (8.0, 1.5);

/// Words with the parts of them that are strong.
pub(super) type Runs = Vec<(Ink, String)>;

/// The colour of a picture before words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Tone {
    #[default]
    Plain,
    Ok,
    Warn,
    Info,
}

impl Tone {
    fn colour(self) -> T {
        match self {
            Tone::Plain => T::Muted,
            Tone::Ok => T::Ok,
            Tone::Warn => T::Warn,
            Tone::Info => T::Info,
        }
    }
}

/// The picture before some words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Sign {
    #[default]
    None,
    Dot,
    Icon(&'static str, Tone),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    #[default]
    Plain,
    Primary,
    Flat,
    Danger,
}

/// A button of a page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Btn {
    pub cmd: &'static str,
    pub words: String,
    /// The key that runs it too; a narrow page does not show it.
    pub key: String,
    pub kind: Kind,
    pub off: bool,
}

/// The box before a file, or before the heading of a group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Tick {
    /// The list has no column of boxes.
    #[default]
    No,
    /// The column is empty here.
    Room,
    /// It cannot be selected.
    Dash,
    Off,
    On,
    Part,
}

/// What stands at the end of a file's row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct End {
    pub sign: Sign,
    pub words: String,
    /// The lines that came and went.
    pub lines: Option<(u32, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct FileLook {
    pub icon: &'static str,
    pub name: String,
    pub folder: String,
    pub tick: Tick,
    pub end: End,
    /// Nothing can be done with it here.
    pub off: bool,
}

/// What a row of the list of files shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum RowLook {
    #[default]
    Blank,
    Group {
        words: &'static str,
        count: usize,
        open: bool,
        tick: Tick,
        /// There is a row over it.
        below: bool,
    },
    File(FileLook),
    Note(String),
}

/// Which side a line of a text is of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Side {
    #[default]
    Same,
    Gone,
    New,
}

/// What a row of the text shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum LineLook {
    #[default]
    Blank,
    /// The heading of a change of the review, with what can be done with it.
    Part {
        words: String,
        sign: Sign,
        note: String,
        buttons: Vec<Btn>,
        /// It is the one that the keys act on.
        on: bool,
        /// There is a row over it.
        below: bool,
    },
    /// What the lines under it are.
    Words(String),
    Line {
        number: Option<u32>,
        side: Side,
        text: String,
    },
}

tafl::model! {
    /// A row of the list of files.
    pub struct FileRow {
        pub look: Keep<RowLook>,
        /// What a screen reader says of it.
        pub says: String,
    }
}

tafl::model! {
    /// A row of the text of the selected file.
    pub struct TextRow {
        pub look: Keep<LineLook>,
    }
}

/// Whose work it is, and which part of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Heading {
    pub sign: String,
    pub number: u32,
    pub title: String,
    /// The name of the agent, which is cut before the rest.
    pub who: String,
    pub rest: String,
    /// What the second line says in a narrow page.
    pub narrow: String,
}

/// The line over the files: what is so with all of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Strip {
    pub sign: Sign,
    pub words: Runs,
    pub narrow: Runs,
    pub buttons: Vec<Btn>,
    pub progress: Option<(u32, u32)>,
}

/// There is no file to show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Empty {
    pub icon: &'static str,
    pub title: String,
    pub words: String,
    pub button: Option<Btn>,
}

/// Why a file is not as the others, over its text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Reason {
    pub sign: Sign,
    pub words: Runs,
    pub button: Option<Btn>,
}

/// The head of the text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct FileHead {
    pub icon: &'static str,
    pub name: String,
    pub folder: String,
    pub lines: Option<(u32, u32)>,
    pub reasons: Vec<Reason>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Foot {
    /// The box of the file that shows, its words, and those of a narrow page.
    pub tick: Option<(bool, &'static str, &'static str)>,
    pub words: Runs,
    pub narrow: Runs,
    pub buttons: Vec<Btn>,
    /// The buttons of a narrow page; empty: the same ones.
    pub narrow_buttons: Vec<Btn>,
}

/// A question over the page. The first of its buttons changes nothing and has the keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Question {
    pub title: String,
    pub words: Runs,
    /// The text that goes.
    pub text: Vec<String>,
    pub after: String,
    pub buttons: Vec<Btn>,
}

tafl::model! {
    /// What a page shows beside its rows.
    pub struct Page {
        pub heading: Keep<Heading>,
        /// The part of the choice "Not reviewed | All" that is on, from 1; 0: there is no choice.
        pub choice: u32,
        pub strip: Keep<Option<Strip>>,
        pub empty: Keep<Option<Empty>>,
        /// There are files to choose from: with one file its text is all.
        pub list: bool,
        /// A page that has no room for both shows the text.
        pub text_open: bool,
        pub head: Keep<Option<FileHead>>,
        pub file_foot: Keep<Option<Foot>>,
        pub foot: Keep<Foot>,
        /// The foot of a page that shows only the text (none: it has the same one).
        pub text_foot: Keep<Option<Foot>>,
        pub ask: Keep<Option<Question>>,
        /// What a screen reader says now.
        pub said: String,
    }
}

impl mynd::Present for FileRow {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        file_row(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // no agent and no extension reads what the user reviews
        c.user_only();
    }
}

impl mynd::Present for TextRow {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        text_row(ui, it, false);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

/// The models of one page. They stay when the page closes, for the next one.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub page: Obj<Page>,
    pub rows: List<FileRow>,
    pub lines: List<TextRow>,
}

pub(super) fn blank_row() -> FileRow {
    FileRow {
        look: Keep(RowLook::Blank),
        says: String::new(),
    }
}

pub(super) fn blank_line() -> TextRow {
    TextRow {
        look: Keep(LineLook::Blank),
    }
}

pub(super) fn blank_page() -> Page {
    Page {
        heading: Keep(Heading::default()),
        choice: 0,
        strip: Keep(None),
        empty: Keep(None),
        list: false,
        text_open: false,
        head: Keep(None),
        file_foot: Keep(None),
        foot: Keep(Foot::default()),
        text_foot: Keep(None),
        ask: Keep(None),
        said: String::new(),
    }
}

/// The tag and the group of the list of files of tab TAB.
pub(super) fn files(tab: u64) -> String {
    format!("review:{tab}:files")
}

/// The tag and the group of the text.
pub(super) fn text(tab: u64) -> String {
    format!("review:{tab}:text")
}

/// The tag of the whole page.
pub(super) fn whole(tab: u64) -> String {
    format!("review:{tab}")
}

/// The tag of the buttons.
pub(super) fn button(tab: u64) -> String {
    format!("review:{tab}:button")
}

/// The tag of the question and of its buttons.
pub(super) fn dialog(tab: u64) -> String {
    format!("review:{tab}:dialog")
}

/// The page of tab TAB, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, tab: u64, core: Core) {
    docs.register(name, move |ui, _| {
        let p = core.page;
        ui.stack(move |ui| {
            ui.room(&[WORDS, BOTH], &[], move |ui, now| {
                heading(ui, p, now);
                rule(ui);
                strip(ui, p, tab, now);
                body(ui, core, tab, now);
                ui.switch(
                    move |r| {
                        let both = now.get(r).0 > 1;
                        let alone =
                            !both && p.empty(r).0.is_none() && (p.text_open(r) || !p.list(r));
                        let foot = if alone { p.text_foot(r).0 } else { None };
                        (foot.unwrap_or_else(|| p.foot(r).0), now.get(r).0 > 0)
                    },
                    move |ui, (foot, wide)| {
                        if !foot.is_nothing() {
                            rule(ui);
                            foot_of(ui, foot, *wide, tab);
                        }
                    },
                );
                ui.text(move |r| p.said(r))
                    .role(Role::Status)
                    .width(Lp(0.0))
                    .height(Lp(0.0));
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
            ui.switch(
                move |r| p.ask(r).0,
                move |ui, ask| {
                    if let Some(ask) = ask {
                        question(ui, ask, tab);
                    }
                },
            );
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .fill(T::Editor)
        .tag(&whole(tab))
        .user_only();
        Ok(())
    });
}

impl Foot {
    fn is_nothing(&self) -> bool {
        self.words.is_empty() && self.buttons.is_empty() && self.tick.is_none()
    }
}

fn heading(ui: &mut Ui, p: Obj<Page>, now: State<(usize, usize)>) {
    ui.row(move |ui| {
        ui.switch(
            move |r| (p.heading(r).0, now.get(r).0 > 0),
            |ui, (h, wide)| {
                if h.title.is_empty() {
                    return;
                }
                let (h, wide) = (h.clone(), *wide);
                if !h.sign.is_empty() {
                    let mark = crate::agents::mark(&h.sign, h.number);
                    ui.big_disc(&mark, crate::agents::identity(&h.sign, h.number));
                }
                ui.column(move |ui| {
                    ui.row(|ui| {
                        ui.label(&h.title)
                            .style(Style::Strong)
                            .role(Role::Heading)
                            .cut();
                    })
                    .height(Lp(18.0))
                    .centre();
                    ui.row(|ui| {
                        if !wide && !h.narrow.is_empty() {
                            ui.label(&h.narrow).style(Style::Small).cut();
                            return;
                        }
                        ui.label(&h.who).style(Style::Small).cut();
                        ui.label(&h.rest).style(Style::Small);
                    })
                    .height(Lp(17.0))
                    .centre();
                })
                .width(Size::Fill(1.0));
            },
        );
        ui.switch(
            move |r| p.choice(r) > 0 && now.get(r).0 > 0,
            move |ui, shows| {
                if *shows {
                    let parts = [
                        ("review.not-reviewed", "Not reviewed"),
                        ("review.all", "All"),
                    ];
                    ui.choice("Which files show", &parts, move |r| {
                        (p.choice(r) as usize).saturating_sub(1)
                    });
                }
            },
        );
    })
    .pad(Pad::xy(SIDE, 0.0))
    .gap(Lp(size::MENU_GAP))
    .height(Lp(HEAD))
    .centre()
    .width(Size::Fill(1.0));
}

fn strip(ui: &mut Ui, p: Obj<Page>, tab: u64, now: State<(usize, usize)>) {
    ui.switch(
        move |r| (p.strip(r).0, now.get(r).0 > 0),
        move |ui, (strip, wide)| {
            let Some(strip) = strip.clone() else {
                return;
            };
            let words = if *wide || strip.narrow.is_empty() {
                strip.words
            } else {
                strip.narrow
            };
            let (sign, buttons) = (strip.sign, strip.buttons);
            ui.strip(move |ui| {
                self::sign(ui, sign);
                ui.rich(&words)
                    .style(Style::Label)
                    .colour(T::Muted)
                    .role(Role::Status)
                    .width(Size::Fill(1.0))
                    .wrap();
                for b in &buttons {
                    button_of(ui, b, true, tab).small();
                }
            })
            .width(Size::Fill(1.0));
            if let Some((done, of)) = strip.progress {
                ui.row(move |ui| {
                    ui.progress(done, of);
                })
                .pad(Pad {
                    left: SIDE,
                    top: size::S2,
                    right: SIDE,
                    bottom: size::S1,
                })
                .width(Size::Fill(1.0));
            }
        },
    );
}

/// The picture SIGN at the first line of the words beside it.
fn sign(ui: &mut Ui, sign: Sign) {
    match sign {
        Sign::None => {}
        Sign::Dot => {
            ui.row(|ui| {
                ui.spacer();
                ui.row(|_| {})
                    .width(Lp(size::DOT))
                    .height(Lp(size::DOT))
                    .fill(T::Muted)
                    .round(T::RChip);
                ui.spacer();
            })
            .width(Lp(size::CHEVRON))
            .height(Lp(size::KEY))
            .centre();
        }
        Sign::Icon(icon, tone) => {
            ui.icon(move |_| Icon(icon))
                .width(Lp(size::CHEVRON))
                .height(Lp(size::KEY))
                .colour(tone.colour());
        }
    }
}

fn button_of<'a>(ui: &'a mut Ui, b: &Btn, keys: bool, tab: u64) -> mynd::BlockRef<'a> {
    let mut out = ui.command_button(b.cmd);
    out.words(&b.words).cut().tag(&button(tab));
    if keys && !b.key.is_empty() && !b.off {
        out.key_hint(&b.key);
    }
    match b.kind {
        Kind::Plain => {}
        Kind::Primary => {
            out.primary();
        }
        Kind::Flat => {
            out.flat();
        }
        Kind::Danger => {
            out.danger();
        }
    }
    if b.off {
        out.disabled();
    }
    out
}

fn body(ui: &mut Ui, core: Core, tab: u64, now: State<(usize, usize)>) {
    let p = core.page;
    ui.switch(
        move |r| {
            let both = now.get(r).0 > 1;
            let (list, open) = (p.list(r), p.text_open(r));
            (
                p.empty(r).0,
                list && (both || !open),
                both || open || !list,
                list && !both,
            )
        },
        move |ui, (empty, list, text, back)| {
            if let Some(empty) = empty {
                nothing(ui, empty, tab);
                return;
            }
            let (list, text, back) = (*list, *text, *back);
            ui.row(move |ui| {
                if list {
                    files_of(ui, core, tab, text);
                }
                if list && text {
                    ui.row(|_| {})
                        .width(Lp(1.0))
                        .height(Size::Fill(1.0))
                        .fill(T::BorderSubtle);
                }
                if text {
                    text_of(ui, core, tab, back, now);
                }
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
        },
    );
}

fn nothing(ui: &mut Ui, empty: &Empty, tab: u64) {
    let button = empty.button.clone();
    ui.centred_end(empty.icon, &empty.title, &empty.words, move |ui| {
        if let Some(b) = &button {
            button_of(ui, b, true, tab).small();
        }
    });
}

/// The list of files; BESIDE a text it has a width of its own.
fn files_of(ui: &mut Ui, core: Core, tab: u64, beside: bool) {
    let width = if beside {
        Size::Fixed(Lp(LIST))
    } else {
        Size::Fill(1.0)
    };
    ui.column(move |ui| {
        ui.list(core.rows, file_row)
            .label("Changed files")
            .group(&files(tab))
            .tag(&files(tab))
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
    })
    .pad(Pad::xy(0.0, EDGE))
    .width(width)
    .height(Size::Fill(1.0));
}

fn file_row(ui: &mut Ui, it: Obj<FileRow>) {
    ui.switch(
        move |r| it.look(r).0,
        move |ui, look| match look {
            RowLook::Blank => {}
            RowLook::Group {
                words,
                count,
                open,
                tick,
                below,
            } => group_row(ui, it, (words, *count), (*open, *tick, *below)),
            RowLook::File(f) => one_file(ui, it, f.clone()),
            RowLook::Note(words) => note(ui, words),
        },
    );
}

fn group_row(
    ui: &mut Ui,
    it: Obj<FileRow>,
    (words, count): (&'static str, usize),
    (open, tick, below): (bool, Tick, bool),
) {
    ui.column(move |ui| {
        ui.item_row(
            move |r| it.says(r),
            move |ui| {
                let icon = if open {
                    "chevron-down"
                } else {
                    "chevron-right"
                };
                ui.icon(move |_| Icon(icon))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Subtle);
                tick_of(ui, tick, it.erase());
                ui.label(words).style(Style::Group).strong_selected().cut();
                ui.label(&count.to_string())
                    .style(Style::Small)
                    .strong_selected();
                ui.spacer();
            },
        )
        .pad(Pad {
            left: EDGE,
            top: 0.0,
            right: size::S2,
            bottom: 0.0,
        })
        .gap(Lp(size::S2))
        .width(Size::Fill(1.0))
        .height(Lp(GROUP))
        .press("review.fold", Some(it.erase()));
    })
    .pad(Pad {
        left: EDGE,
        top: if below { size::S2 } else { 0.0 },
        right: EDGE,
        bottom: 0.0,
    })
    .width(Size::Fill(1.0));
}

fn one_file(ui: &mut Ui, it: Obj<FileRow>, f: FileLook) {
    ui.row(move |ui| {
        ui.item_row(
            move |r| it.says(r),
            move |ui| {
                tick_of(ui, f.tick, it.erase());
                let icon = f.icon;
                ui.icon(move |_| Icon(icon))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Subtle)
                    .strong_selected();
                let colour = if f.off { T::Muted } else { T::Fg };
                ui.label(&f.name)
                    .style(Style::Label)
                    .colour(colour)
                    .strong_selected()
                    .cut();
                ui.label(&f.folder)
                    .style(Style::Small)
                    .colour(T::Subtle)
                    .strong_selected()
                    .width(Size::Fill(1.0))
                    .cut();
                end_of(ui, &f.end);
            },
        )
        .pad(Pad {
            left: INDENT,
            top: 0.0,
            right: size::S2,
            bottom: 0.0,
        })
        .gap(Lp(size::S2))
        .width(Size::Fill(1.0))
        .height(Lp(size::TREE_ROW))
        .press("review.select", Some(it.erase()));
    })
    .pad(Pad::xy(EDGE, 0.0))
    .width(Size::Fill(1.0));
}

/// The box of a row, or what stands in its column.
fn tick_of(ui: &mut Ui, tick: Tick, it: AnyObj) {
    let (cmd, arg) = ("review.tick", Some(it));
    match tick {
        Tick::No => {}
        Tick::Room => {
            ui.row(|_| {}).width(Lp(size::MARK)).height(Lp(size::MARK));
        }
        Tick::Dash => {
            ui.row(|ui| {
                ui.spacer();
                ui.row(|_| {})
                    .width(Lp(DASH.0))
                    .height(Lp(DASH.1))
                    .fill(T::Subtle);
                ui.spacer();
            })
            .width(Lp(size::MARK))
            .height(Lp(size::MARK))
            .centre();
        }
        Tick::Off => {
            ui.check_box(false, "Not selected", cmd, arg);
        }
        Tick::On => {
            ui.check_box(true, "Selected", cmd, arg);
        }
        Tick::Part => {
            ui.part_box("Selected in part", cmd, arg);
        }
    }
}

fn end_of(ui: &mut Ui, end: &End) {
    let end = end.clone();
    ui.row(move |ui| {
        match end.sign {
            Sign::None => {}
            Sign::Dot => {
                ui.row(|_| {})
                    .width(Lp(size::DOT))
                    .height(Lp(size::DOT))
                    .fill(T::Muted)
                    .round(T::RChip);
            }
            Sign::Icon(icon, tone) => {
                ui.icon(move |_| Icon(icon))
                    .width(Lp(size::GIT_MARK))
                    .colour(tone.colour())
                    .strong_selected();
            }
        }
        let mut words = end.words;
        if end.lines.is_some() && !words.is_empty() {
            words.push_str(" \u{b7}");
        }
        if !words.is_empty() {
            ui.label(&words).style(Style::Small).strong_selected();
        }
        if let Some(lines) = end.lines {
            plus_minus(ui, lines);
        }
    })
    .gap(Lp(size::CHIP_GAP))
    .centre();
}

/// The lines that came and went.
fn plus_minus(ui: &mut Ui, (plus, minus): (u32, u32)) {
    ui.label(&format!("+{plus}"))
        .style(Style::Digits)
        .colour(T::Ok)
        .strong_selected();
    ui.label(&format!("\u{2212}{minus}"))
        .style(Style::Digits)
        .colour(T::Error)
        .strong_selected();
}

/// What drgnx cannot see, under the files.
fn note(ui: &mut Ui, words: &str) {
    let words = words.to_owned();
    ui.row(move |ui| {
        ui.icon(|_| Icon("info"))
            .width(Lp(size::CHEVRON))
            .height(Lp(17.0))
            .colour(T::Info);
        ui.label(&words)
            .style(Style::Small)
            .width(Size::Fill(1.0))
            .wrap();
    })
    .pad(Pad {
        left: EDGE + INDENT,
        top: size::S2,
        right: SIDE,
        bottom: 0.0,
    })
    .gap(Lp(size::S2))
    .width(Size::Fill(1.0));
}

/// The text of the selected file. BACK: it stands in the place of the files, and an arrow goes back to them.
fn text_of(ui: &mut Ui, core: Core, tab: u64, back: bool, now: State<(usize, usize)>) {
    let p = core.page;
    ui.column(move |ui| {
        ui.switch(
            move |r| p.head(r).0,
            move |ui, head| {
                if let Some(head) = head {
                    file_head(ui, head, back, tab);
                    rule(ui);
                }
            },
        );
        ui.switch(
            move |r| now.get(r).0 < 2,
            move |ui, wraps| {
                let wraps = *wraps;
                ui.list(core.lines, move |ui, it| text_row(ui, it, wraps))
                    .label("What changes in the file")
                    .group(&text(tab))
                    .tag(&text(tab))
                    .reader()
                    .width(Size::Fill(1.0))
                    .height(Size::Fill(1.0));
            },
        );
        ui.switch(
            move |r| p.file_foot(r).0.filter(|_| now.get(r).0 > 1),
            move |ui, foot| {
                if let Some(foot) = foot {
                    rule(ui);
                    let foot = foot.clone();
                    ui.row(move |ui| foot_parts(ui, &foot, true, tab))
                        .pad(Pad::xy(SIDE, 0.0))
                        .gap(Lp(size::S2))
                        .height(Lp(FILE_FOOT))
                        .centre()
                        .width(Size::Fill(1.0));
                }
            },
        );
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

fn file_head(ui: &mut Ui, head: &FileHead, back: bool, tab: u64) {
    let head = head.clone();
    ui.column(move |ui| {
        let (icon, name, folder, lines) = (head.icon, head.name, head.folder, head.lines);
        ui.row(move |ui| {
            if back {
                ui.icon_button(Icon("arrow-left"), "Back to the files", "review.to-files")
                    .tag(&button(tab));
            }
            ui.icon(move |_| Icon(icon))
                .width(Lp(size::CHEVRON))
                .colour(T::Subtle);
            ui.label(&name).style(Style::LabelStrong).cut();
            ui.label(&folder)
                .style(Style::Small)
                .colour(T::Subtle)
                .width(Size::Fill(1.0))
                .cut();
            if let Some(lines) = lines {
                plus_minus(ui, lines);
            }
        })
        .gap(Lp(size::S2))
        .height(Lp(size::BUTTON_SMALL))
        .centre()
        .width(Size::Fill(1.0));
        for reason in head.reasons {
            why(ui, reason, tab);
        }
    })
    .pad(Pad {
        left: if back { SIDE - EDGE } else { SIDE },
        top: 9.0,
        right: SIDE,
        bottom: 10.0,
    })
    .width(Size::Fill(1.0));
}

fn why(ui: &mut Ui, reason: Reason, tab: u64) {
    ui.row(move |ui| {
        sign(ui, reason.sign);
        ui.column(move |ui| {
            ui.rich(&reason.words)
                .style(Style::Label)
                .colour(T::Muted)
                .role(Role::Status)
                .width(Size::Fill(1.0))
                .wrap();
            if let Some(b) = &reason.button {
                ui.row(|ui| {
                    button_of(ui, b, true, tab).small();
                })
                .pad(Pad {
                    top: size::S1,
                    ..Pad::default()
                });
            }
        })
        .width(Size::Fill(1.0));
    })
    .pad(Pad {
        top: size::S1,
        ..Pad::default()
    })
    .gap(Lp(size::S2))
    .width(Size::Fill(1.0));
}

/// A row of a text; WRAPS: a long line goes on in the next row.
fn text_row(ui: &mut Ui, it: Obj<TextRow>, wraps: bool) {
    ui.switch(
        move |r| it.look(r).0,
        move |ui, look| match look {
            LineLook::Blank => {}
            LineLook::Words(words) => {
                ui.row(move |ui| {
                    ui.label(words).style(Style::Small).cut();
                })
                .centre()
                .height(Lp(LINE))
                .pad(Pad {
                    left: NUMBER + SIGN,
                    top: 0.0,
                    right: size::S3,
                    bottom: 0.0,
                })
                .fill(T::SelQuiet)
                .width(Size::Fill(1.0));
            }
            LineLook::Line { number, side, text } => line(ui, *number, *side, text, wraps),
            part @ LineLook::Part { .. } => part_head(ui, it.erase(), part),
        },
    );
}

fn line(ui: &mut Ui, number: Option<u32>, side: Side, text: &str, wraps: bool) {
    let colours = match side {
        Side::Gone => Some(("\u{2212}", T::Error, T::ErrorTint, T::DelBg)),
        Side::New => Some(("+", T::Ok, T::OkTint, T::AddBg)),
        Side::Same => None,
    };
    let text = text.to_owned();
    let mut row = ui.row(move |ui| {
        ui.row(move |ui| {
            ui.spacer();
            if let Some(number) = number {
                // a number on a red or a green ground is a step brighter, so that it is as easy to read
                let ink = if colours.is_some() {
                    T::Muted
                } else {
                    T::Subtle
                };
                ui.label(&number.to_string())
                    .style(Style::Compare)
                    .colour(ink);
            }
        })
        .width(Lp(NUMBER))
        .height(Lp(LINE))
        .centre()
        .pad(Pad {
            right: size::S2,
            ..Pad::default()
        });
        ui.row(move |ui| {
            if let Some((sign, colour, ..)) = colours {
                ui.label(sign).colour(colour);
            }
        })
        .width(Lp(SIGN))
        .height(Lp(LINE))
        .centre();
        if wraps && !text.is_empty() {
            ui.rich(&[(Ink::Plain, text)])
                .style(Style::Compare)
                .line_high(Lp(LINE))
                .width(Size::Fill(1.0))
                .wrap();
        } else {
            ui.row(move |ui| {
                ui.label(&text).style(Style::Compare).cut();
            })
            .height(Lp(LINE))
            .centre()
            .width(Size::Fill(1.0));
        }
    });
    row.width(Size::Fill(1.0)).pad(Pad {
        right: size::S3,
        ..Pad::default()
    });
    if let Some((_, _, tint, solid)) = colours {
        row.fill(tint).fill_current(solid);
    }
}

fn part_head(ui: &mut Ui, it: AnyObj, look: &LineLook) {
    let LineLook::Part {
        words,
        sign,
        note,
        buttons,
        on,
        below,
    } = look.clone()
    else {
        return;
    };
    ui.column(move |ui| {
        let mut row = ui.row(move |ui| {
            let ink = if on { T::Fg } else { T::Muted };
            ui.label(&words).style(Style::Small).colour(ink);
            if !note.is_empty() {
                if let Sign::Icon(icon, tone) = sign {
                    ui.icon(move |_| Icon(icon))
                        .width(Lp(size::GIT_MARK))
                        .colour(tone.colour());
                }
                ui.label(&note).style(Style::Small).colour(ink).cut();
            }
            ui.spacer();
            for b in &buttons {
                let mut out = ui.button_any(b.cmd, Some(it));
                out.words(&b.words).small();
                if b.off {
                    out.disabled();
                }
            }
        });
        row.gap(Lp(size::S2))
            .height(Lp(PART))
            .centre()
            .width(Size::Fill(1.0))
            .press("review.part", Some(it));
        if on {
            row.pad(Pad {
                left: size::S2,
                top: 0.0,
                right: size::CHOICE_GAP,
                bottom: 0.0,
            })
            .fill(T::Sel)
            .ring(T::Focus)
            .round(T::RBtn);
        } else {
            row.pad(Pad {
                left: SIDE,
                top: 0.0,
                right: size::S2,
                bottom: 0.0,
            })
            .fill(T::SelQuiet);
        }
    })
    .pad(Pad {
        left: if on { EDGE } else { 0.0 },
        top: if below { size::CHOICE_GAP } else { 0.0 },
        right: if on { EDGE } else { 0.0 },
        bottom: 0.0,
    })
    .width(Size::Fill(1.0));
}

fn foot_of(ui: &mut Ui, foot: &Foot, wide: bool, tab: u64) {
    let foot = foot.clone();
    foot_row(ui, SIDE, move |ui| foot_parts(ui, &foot, wide, tab));
}

fn foot_parts(ui: &mut Ui, foot: &Foot, wide: bool, tab: u64) {
    if let Some((on, words, narrow)) = foot.tick {
        let words = if wide { words } else { narrow };
        ui.row(move |ui| {
            let name = if on { "Selected" } else { "Not selected" };
            ui.check_box(on, name, "review.tick-this", None)
                .tag(&button(tab));
            ui.label(words)
                .style(Style::Label)
                .press("review.tick-this", None);
        })
        .gap(Lp(size::S2))
        .centre();
    }
    let words = if wide { &foot.words } else { &foot.narrow };
    if words.is_empty() {
        ui.spacer();
    } else {
        ui.rich(words)
            .style(Style::Label)
            .colour(T::Muted)
            .role(Role::Status)
            .width(Size::Fill(1.0))
            .wrap();
    }
    let narrow = !wide && !foot.narrow_buttons.is_empty();
    let buttons = if narrow {
        &foot.narrow_buttons
    } else {
        &foot.buttons
    };
    for b in buttons {
        button_of(ui, b, wide, tab);
    }
}

fn question(ui: &mut Ui, ask: &Question, tab: u64) {
    let (body, buttons) = (ask.clone(), ask.buttons.clone());
    ui.dialog(
        &dialog(tab),
        &ask.title,
        size::DIALOG_TOP,
        move |ui| {
            let gap = |ui: &mut Ui| {
                ui.row(|_| {}).height(Lp(size::S2));
            };
            gap(ui);
            ui.rich(&body.words)
                .style(Style::Label)
                .colour(T::Muted)
                .width(Size::Fill(1.0))
                .wrap();
            if !body.text.is_empty() {
                gap(ui);
                let text = body.text.clone();
                ui.code_box(move |_| text.clone()).width(Size::Fill(1.0));
            }
            if !body.after.is_empty() {
                gap(ui);
                ui.label(&body.after)
                    .style(Style::Label)
                    .colour(T::Muted)
                    .width(Size::Fill(1.0))
                    .wrap();
            }
        },
        move |ui| {
            for (i, b) in buttons.iter().enumerate() {
                let mut out = ui.command_button(b.cmd);
                out.words(&b.words).tag(&dialog(tab));
                match b.kind {
                    Kind::Danger => {
                        out.danger();
                    }
                    Kind::Primary => {
                        out.primary();
                    }
                    Kind::Plain | Kind::Flat => {}
                }
                if i == 0 {
                    out.autofocus();
                }
            }
        },
    );
}
