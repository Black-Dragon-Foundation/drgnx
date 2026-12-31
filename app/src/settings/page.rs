//! What the settings page draws: its models and its layout. [`super::view`] is the one writer of the models. The page
//! names no setting: each row says which control it has.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Bounds, Obj, Pad, Role, Size, Style, Ui};
use tafl::{List, State};

/// The width of the page's content, and of the column of the groups.
const WIDE: f32 = 900.0;
const GROUPS: f32 = 160.0;
/// The tile's width below which the groups and the places stand above the rows.
pub(super) const NARROW_BELOW: f32 = 720.0;

/// Which control a row has, and all that the control is made of.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Shape {
    pub control: Control,
    pub title: String,
    pub unit: String,
    pub choices: Vec<(String, String)>,
    /// The bounds of a number, as their words (empty: none).
    pub min: String,
    pub max: String,
}

/// A reader by name (an extension) does not see it: the page is the user's.
impl tafl::IntoDyn for Shape {
    fn to_dyn(&self) -> tafl::Dyn {
        tafl::Dyn::Nil
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Control {
    /// No control: the place cannot take the setting, or the row is the head of a kind of text.
    #[default]
    None,
    Switch,
    Choice,
    Whole,
    Number,
    Text,
    /// A list or a table: a button opens the file.
    File,
    /// The head of a kind of text: a click shows or hides its rows.
    Kind,
}

tafl::model! {
    /// One row, as it is drawn.
    pub struct Row {
        /// The key; `kind:NAME` for the head of a kind of text.
        pub id: String,
        /// The words over the row, when it is the first of its group.
        pub heading: String,
        pub doc: String,
        pub shape: Shape,
        pub value: String,
        pub number: f64,
        pub on: bool,
        /// "Modified in X, Y" (empty: no level changed it).
        pub changed: String,
        /// "Effective: V from X" (empty: the value in effect is the one of the chosen place, or the shipped one).
        pub effective: String,
        /// The chosen place sets it: it has Reset.
        pub reset: bool,
        /// Why the chosen place cannot take it (empty: it can).
        pub cannot: String,
        /// The hub's words about the last change (empty: it was written).
        pub refused: String,
        /// The head of a kind of text: its rows show.
        pub open: bool,
        /// Only of `completion.ai`, and empty when there is nothing to say: the model and its download, how far the
        /// download is (in words, and in thousandths while it runs), and the button that starts one.
        pub ai_info: String,
        pub ai_error: String,
        pub ai_words: String,
        pub ai_comes: bool,
        pub ai_still: bool,
        pub ai_done: u64,
        pub ai_button: String,
        pub ai_stops: bool,
        pub ai_on_words: String,
    }
}

tafl::model! {
    /// A group at the left, with how many rows of the search it has.
    pub struct Group {
        pub name: String,
        pub count: u64,
        pub on: bool,
    }
}

tafl::model! {
    /// What the page shows beside the rows.
    pub struct Head {
        pub place: u64,
        /// The window has a project: four places; else two.
        pub project: bool,
        /// A line over the rows: the hub is away, or a file cannot be read.
        pub strip: String,
        /// Why there is no row (empty: there are rows).
        pub none: String,
        /// The title that the search may mean, when it finds nothing.
        pub near: String,
    }
}

impl mynd::Present for Row {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        row(ui, it, "");
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // only the user changes a setting here
        c.user_only();
    }
}

impl mynd::Present for Group {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        group_row(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

/// The models of one page. They stay when the page closes, for the next one.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub head: Obj<Head>,
    pub rows: List<Row>,
    pub groups: List<Group>,
    /// The text of the search field.
    pub words: State<String>,
}

pub(super) fn blank_row() -> Row {
    Row {
        id: String::new(),
        heading: String::new(),
        doc: String::new(),
        shape: Shape::default(),
        value: String::new(),
        number: 0.0,
        on: false,
        changed: String::new(),
        effective: String::new(),
        reset: false,
        cannot: String::new(),
        refused: String::new(),
        open: false,
        ai_info: String::new(),
        ai_error: String::new(),
        ai_words: String::new(),
        ai_comes: false,
        ai_still: false,
        ai_done: 0,
        ai_button: String::new(),
        ai_stops: false,
        ai_on_words: String::new(),
    }
}

pub(super) fn blank_group() -> Group {
    Group {
        name: String::new(),
        count: 0,
        on: false,
    }
}

pub(super) fn blank_head() -> Head {
    Head {
        place: 0,
        project: false,
        strip: String::new(),
        none: String::new(),
        near: String::new(),
    }
}

/// The group of the rows and of the search field of tab TAB, and the tag of the field.
pub(super) fn group(tab: u64) -> String {
    format!("settings:{tab}")
}

/// The tag of the list of rows.
pub(super) fn list(tab: u64) -> String {
    format!("settings:{tab}:list")
}

/// The tag of the buttons and controls of the page.
pub(super) fn button(tab: u64) -> String {
    format!("settings:{tab}:button")
}

/// The start of the tag of a field of free text; the key follows.
pub(super) fn text(tab: u64) -> String {
    format!("settings:{tab}:text:")
}

/// The page of tab TAB, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, tab: u64, core: Core) {
    docs.register(name, move |ui, _| {
        ui.room(&[NARROW_BELOW], &[], move |ui, now| {
            ui.switch(
                move |r| now.get(r).0 > 0,
                move |ui, wide| body(ui, core, tab, *wide),
            );
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .user_only();
        Ok(())
    });
}

/// The title with the search and the places, the strip, and the groups beside the rows.
fn body(ui: &mut Ui, core: Core, tab: u64, wide: bool) {
    let p = core.head;
    ui.column(move |ui| {
        head(ui, core, tab);
        ui.switch(
            move |r| p.strip(r),
            |ui, strip| {
                if !strip.is_empty() {
                    ui.row(|ui| {
                        ui.icon(|_| mynd::Icon("triangle-alert"))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Warn);
                        ui.label(strip)
                            .style(Style::Label)
                            .role(Role::Status)
                            .width(Size::Fill(1.0))
                            .wrap();
                    })
                    .pad(Pad::xy(size::S3, size::S2))
                    .gap(Lp(size::S2))
                    .width(Size::Fill(1.0));
                }
            },
        );
        if wide {
            ui.row(move |ui| {
                ui.list(core.groups, group_row)
                    .label("Groups of settings")
                    .width(Lp(GROUPS))
                    .height(Size::Fill(1.0));
                rows(ui, core, tab);
            })
            .gap(Lp(size::S3))
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
        } else {
            ui.list(core.groups, group_row)
                .label("Groups of settings")
                .width(Size::Fill(1.0))
                .max_height(3.0 * size::MENU_ROW)
                .shrink();
            rows(ui, core, tab);
        }
    })
    .width(Size::Fill(1.0))
    .at_most(Lp(WIDE))
    .height(Size::Fill(1.0));
}

fn head(ui: &mut Ui, core: Core, tab: u64) {
    let p = core.head;
    ui.row(move |ui| {
        ui.label("Settings").style(Style::Display);
        ui.input(core.words)
            .hint("Search settings")
            .label("Search settings")
            .group(&group(tab))
            .tag(&group(tab))
            .width(Size::Fill(1.0));
    })
    .pad(Pad::xy(size::S3, size::S2))
    .gap(Lp(size::S3))
    .centre()
    .width(Size::Fill(1.0));
    ui.row(move |ui| {
        ui.switch(
            move |r| p.project(r),
            move |ui, project| {
                let parts = [
                    ("settings.place-user", "User"),
                    ("settings.place-machine", "Machine"),
                    ("settings.place-project", "Project"),
                    ("settings.place-shared", "Shared"),
                ];
                let n = if *project { 4 } else { 2 };
                ui.choice("Where a change goes", &parts[..n], move |r| {
                    usize::try_from(p.place(r)).unwrap_or(0)
                })
                .tag(&button(tab));
            },
        );
        ui.spacer();
        ui.command_button("settings.file")
            .words("Open settings.toml")
            .tag(&button(tab));
    })
    .pad(Pad::xy(size::S3, size::S1))
    .gap(Lp(size::S2))
    .centre()
    .width(Size::Fill(1.0));
}

fn rows(ui: &mut Ui, core: Core, tab: u64) {
    let p = core.head;
    ui.switch(
        move |r| (p.none(r), p.near(r)),
        move |ui, (none, near)| {
            if none.is_empty() {
                let tag = button(tab);
                // room beside the list: the ring of the selected row stays inside the card
                ui.column(move |ui| {
                    ui.list(core.rows, move |ui, it| row(ui, it, &tag))
                        .label("Settings")
                        .group(&group(tab))
                        .tag(&list(tab))
                        .width(Size::Fill(1.0))
                        .height(Size::Fill(1.0));
                })
                .pad(Pad::xy(size::S1, 0.0))
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
                return;
            }
            ui.column(|ui| {
                ui.label(none).style(Style::State).role(Role::Status).wrap();
                if !near.is_empty() {
                    ui.label(&format!("Did you mean \u{201c}{near}\u{201d}?"))
                        .style(Style::Label)
                        .colour(T::Muted)
                        .wrap();
                }
                ui.command_button("settings.clear")
                    .words("Clear")
                    .tag(&button(tab));
            })
            .pad(Pad::all(size::S6))
            .gap(Lp(size::S2))
            .width(Size::Fill(1.0));
            ui.spacer();
        },
    );
}

fn group_row(ui: &mut Ui, it: Obj<Group>) {
    ui.switch(
        move |r| (it.name(r), it.count(r), it.on(r)),
        move |ui, (name, count, on)| {
            let mut b = ui.row(|ui| {
                ui.label(name).style(Style::Label).cut();
                ui.spacer();
                ui.label(&count.to_string()).style(Style::Digits);
            });
            b.pad(Pad::xy(size::S2, 0.0))
                .gap(Lp(size::S2))
                .height(Lp(size::MENU_ROW))
                .width(Size::Fill(1.0))
                .centre()
                .round(T::RBtn)
                .press("settings.group", Some(it.erase()))
                .role(Role::Button)
                .label(&format!("{name}, {count}"));
            if *on {
                b.fill(T::Panel).ring(T::Accent);
            }
        },
    );
}

/// The row IT: its words at the left, its control at the right; its buttons have the tag TAG.
fn row(ui: &mut Ui, it: Obj<Row>, tag: &str) {
    let tag = tag.to_owned();
    ui.column(move |ui| {
        ui.switch(
            move |r| it.heading(r),
            |ui, heading| {
                if !heading.is_empty() {
                    ui.label(heading).style(Style::Section).role(Role::Heading);
                }
            },
        );
        ui.switch(
            move |r| (it.shape(r), it.id(r)),
            move |ui, (shape, id)| {
                if shape.control == Control::Kind {
                    kind_head(ui, it, &shape.title, &tag);
                    return;
                }
                ui.row(|ui| {
                    ui.column(|ui| {
                        ui.label(&shape.title).style(Style::Medium).wrap();
                        ui.label(id).style(Style::SmallCode).colour(T::Subtle).cut();
                    })
                    .width(Size::Fill(1.0));
                    control(ui, it, shape, id, &tag);
                })
                .gap(Lp(size::S3))
                .width(Size::Fill(1.0));
                notes(ui, it, &tag);
            },
        );
    })
    .pad(Pad::xy(size::S3, size::S2))
    .gap(Lp(size::S1))
    .width(Size::Fill(1.0));
}

fn kind_head(ui: &mut Ui, it: Obj<Row>, title: &str, tag: &str) {
    let (title, tag) = (title.to_owned(), tag.to_owned());
    ui.switch(
        move |r| it.open(r),
        move |ui, open| {
            let sign = if *open {
                "chevron-down"
            } else {
                "chevron-right"
            };
            ui.row(|ui| {
                ui.icon(move |_| mynd::Icon(sign))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Muted);
                ui.label(&title).style(Style::Medium);
                ui.spacer();
            })
            .gap(Lp(size::S2))
            .height(Lp(size::MENU_ROW))
            .centre()
            .width(Size::Fill(1.0))
            .press("settings.kind", Some(it.erase()))
            .role(Role::Button)
            .label(&title)
            .tag(&tag);
        },
    );
}

fn control(ui: &mut Ui, it: Obj<Row>, shape: &Shape, id: &str, tag: &str) {
    let arg = Some(it.erase());
    match shape.control {
        Control::None | Control::Kind => {
            ui.text(move |r| it.value(r))
                .style(Style::Label)
                .colour(T::Muted)
                .cut();
        }
        Control::Switch => {
            // only the AI text's row has words beside its switch
            ui.switch(
                move |r| it.ai_on_words(r),
                |ui, words| {
                    if !words.is_empty() {
                        ui.label(words).style(Style::Small).colour(T::Muted);
                    }
                },
            );
            ui.toggle_of(&shape.title, "settings.flip", arg, move |r| it.on(r));
        }
        Control::Choice => {
            let choices: Vec<(&str, &str)> = shape
                .choices
                .iter()
                .map(|(v, w)| (v.as_str(), w.as_str()))
                .collect();
            ui.drop_down(
                &shape.title,
                &choices,
                move |r| it.value(r),
                "settings.value",
                arg,
            )
            .tag(tag);
        }
        Control::Whole | Control::Number => {
            let bounds = Bounds {
                min: shape.min.parse().ok(),
                max: shape.max.parse().ok(),
                whole: shape.control == Control::Whole,
            };
            ui.number_field(
                &shape.title,
                move |r| it.number(r),
                bounds,
                &shape.unit,
                "settings.value",
                arg,
            )
            .tag(tag);
        }
        Control::Text => {
            let (title, tag) = (shape.title.clone(), format!("{}{id}", tag_of_text(tag)));
            // the field starts again when the value changes: a state for each value
            ui.switch(
                move |r| it.value(r),
                move |ui, value| {
                    let typed = ui.state(&format!("{tag}={value}"), value.clone());
                    ui.input(typed).label(&title).tag(&tag).width(Lp(200.0));
                },
            );
        }
        Control::File => {
            ui.row(|ui| {
                ui.label("Edit in settings.toml").style(Style::Link);
            })
            .press("settings.edit", arg)
            .role(Role::Button)
            .label(&format!("Edit {} in settings.toml", shape.title))
            .tag(tag);
        }
    }
}

/// The tag of a field of free text, from the tag of the page's buttons.
fn tag_of_text(tag: &str) -> String {
    tag.strip_suffix(":button")
        .map_or_else(|| tag.to_owned(), |t| format!("{t}:text:"))
}

/// The model of the AI text under the row of its setting.
fn ai_model(ui: &mut Ui, it: Obj<Row>, tag: &str) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| {
            let texts = (it.ai_info(r), it.ai_error(r), it.ai_words(r));
            (texts, it.ai_button(r), it.ai_stops(r))
        },
        move |ui, ((info, error, words), button, stops)| {
            for line in info.lines() {
                ui.label(line).style(Style::Small).wrap();
            }
            ui.switch(
                move |r| (it.ai_comes(r), it.ai_done(r), it.ai_still(r)),
                |ui, (comes, done, still)| {
                    if *comes {
                        let done = u32::try_from(*done).unwrap_or(1000);
                        if *still {
                            ui.progress_still(done, 1000);
                        } else {
                            ui.progress(done, 1000);
                        }
                    }
                },
            );
            if !error.is_empty() {
                ui.label(error)
                    .style(Style::Small)
                    .colour(T::Error)
                    .role(Role::Alert)
                    .wrap();
            }
            if !words.is_empty() {
                ui.label(words).style(Style::Small).colour(T::Muted).wrap();
            }
            if !button.is_empty() {
                ui.row(|ui| {
                    if *stops {
                        ui.button("settings.ai-stop", it).words(button).tag(&tag);
                    } else {
                        ui.button("settings.ai-download", it)
                            .words(button)
                            .primary()
                            .tag(&tag);
                    }
                })
                .width(Size::Fill(1.0));
            }
        },
    );
}

/// Under a row: its text, why the place cannot take it, the hub's refusal, and from where the value comes.
fn notes(ui: &mut Ui, it: Obj<Row>, tag: &str) {
    ui.switch(
        move |r| (it.doc(r), it.cannot(r), it.refused(r)),
        |ui, (doc, cannot, refused)| {
            ui.label(doc).style(Style::Small).wrap();
            if !cannot.is_empty() {
                ui.label(cannot).style(Style::Small).colour(T::Warn).wrap();
            }
            if !refused.is_empty() {
                ui.label(refused)
                    .style(Style::Small)
                    .colour(T::Error)
                    .role(Role::Alert)
                    .wrap();
            }
        },
    );
    ai_model(ui, it, tag);
    let tag = tag.to_owned();
    ui.switch(
        move |r| (it.changed(r), it.effective(r), it.reset(r)),
        move |ui, (changed, effective, reset)| {
            if changed.is_empty() && effective.is_empty() && !*reset {
                return;
            }
            ui.row(|ui| {
                if !changed.is_empty() {
                    ui.chip(None, None, changed);
                }
                if !effective.is_empty() {
                    ui.row(|ui| {
                        ui.label(effective).style(Style::LinkSmall).cut();
                    })
                    .press("settings.from", Some(it.erase()))
                    .role(Role::Button)
                    .label(effective)
                    .tag(&tag);
                }
                if *reset {
                    ui.row(|ui| {
                        ui.label("Reset").style(Style::LinkSmall);
                    })
                    .press("settings.reset", Some(it.erase()))
                    .role(Role::Button)
                    .label("Reset")
                    .tag(&tag);
                }
            })
            .gap(Lp(size::S2))
            .centre()
            .width(Size::Fill(1.0));
        },
    );
}
