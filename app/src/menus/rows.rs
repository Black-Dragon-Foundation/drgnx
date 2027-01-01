//! What a menu is about ([`Target`]), its rows ([`App::rows_on`]), and what each row does ([`ACTS`]). A row gives its command
//! the thing that was clicked, never what is selected: a command that has no act for its place has no row.

use std::path::{Path, PathBuf};

use mynd::view::ViewModel;
use mynd::{BlockId, Obj};
use serde_json::Value;
use smidja::{Origin, TabId};
use vefr::{Anchor, Bias};

use crate::agents::{Chooses, WORKS};
use crate::chooser::Purpose;
use crate::clipboard::rows::RowId;
use crate::explorer::path_of;
use crate::folds;
use crate::frame::{App, Changed};
use crate::history::StepId;
use crate::models::notices::COPY_PATH;
use crate::palette::Mode;
use crate::review::Pointed;

/// The command of the last row of most menus.
pub(super) const ALL: &str = "palette.open";

pub(crate) const NOTHING_SELECTED: &str = "Nothing is selected";
pub(crate) const READ_ONLY: &str = "This file is read only.";
const EMPTY_FIELD: &str = "The field is empty";

/// Why a text has nothing to compare with its file. UNSAVED: it is not saved, so only the file did not change.
pub(crate) fn nothing_to_compare(unsaved: bool) -> &'static str {
    if unsaved {
        "The file did not change"
    } else {
        "No difference"
    }
}

/// The thing that was clicked, by what stays the same while its menu is open.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Target {
    /// The text of a view, by the view and its number.
    Text(Obj<ViewModel>, u64),
    /// A line of it, by its line number.
    Line(Obj<ViewModel>, u64, Anchor),
    Tab(TabId),
    File(PathBuf),
    Folder(PathBuf),
    /// The empty place of the Explorer.
    Explorer,
    /// A part of the path over a text.
    Path(PathBuf),
    /// The project's name.
    Project(PathBuf),
    /// The words of the index and of the cursor in the status bar.
    Index,
    Position,
    /// A piece of the Clipboard view in a tab.
    Piece(u64, RowId),
    /// A step of the History view in a tab, and the file that its head names.
    Step(u64, StepId),
    Past(u64, PathBuf),
    /// An agent of the list, and the one of the conversation in a tab.
    Agent(String),
    Talk(u64),
    /// A step of a conversation, by its session and its block.
    Did(String, u64),
    /// A change or a file of a review.
    Changed(Pointed),
    /// An earlier conversation, by its session, and all of them.
    Kept(String),
    Shelf,
    /// The Agents panel itself.
    Agents,
    /// The list of the views of the left panel, under its title.
    Views,
    /// A field of the form that starts an agent, and one of its choices by name.
    Start(Chooses),
    Choice(Chooses, String),
    /// A text field.
    Field(BlockId),
    Notice(u64),
    /// A row of Run and Debug.
    Debug(tafl::AnyObj),
}

/// The kinds of a [`Target`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    Text,
    Line,
    Tab,
    File,
    Folder,
    Explorer,
    Path,
    Project,
    Index,
    Position,
    Piece,
    Step,
    Past,
    Agent,
    Talk,
    Did,
    Changed,
    Kept,
    Shelf,
    Agents,
    Views,
    Start,
    Field,
    Notice,
    Debug,
}

impl Target {
    pub(crate) fn place(&self) -> Place {
        match self {
            Target::Text(..) => Place::Text,
            Target::Line(..) => Place::Line,
            Target::Tab(_) => Place::Tab,
            Target::File(_) => Place::File,
            Target::Folder(_) => Place::Folder,
            Target::Explorer => Place::Explorer,
            Target::Path(_) => Place::Path,
            Target::Project(_) => Place::Project,
            Target::Index => Place::Index,
            Target::Position => Place::Position,
            Target::Piece(..) => Place::Piece,
            Target::Step(..) => Place::Step,
            Target::Past(..) => Place::Past,
            Target::Agent(_) => Place::Agent,
            Target::Talk(_) => Place::Talk,
            Target::Did(..) => Place::Did,
            Target::Changed(_) => Place::Changed,
            Target::Kept(_) => Place::Kept,
            Target::Shelf => Place::Shelf,
            Target::Agents => Place::Agents,
            Target::Views => Place::Views,
            Target::Start(_) | Target::Choice(..) => Place::Start,
            Target::Field(_) => Place::Field,
            Target::Notice(_) => Place::Notice,
            Target::Debug(_) => Place::Debug,
        }
    }

    /// The path that it stands for.
    fn path(&self) -> villa::Result<&Path> {
        match self {
            Target::File(p) | Target::Folder(p) | Target::Path(p) | Target::Project(p) => Ok(p),
            _ => Err(gone()),
        }
    }
}

/// A row of a menu.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Row {
    pub id: &'static str,
    pub words: String,
    /// It begins a new part.
    pub part: bool,
    /// Why it cannot run now.
    pub off: Option<&'static str>,
    /// It deletes something for good.
    pub danger: bool,
    /// It is a switch that is on.
    pub on: bool,
    /// What stands at its end, when that is not the key of its command.
    pub key: Option<String>,
    /// What it runs on, when that is not the thing of the menu.
    pub to: Option<Target>,
    /// The letters and the number of the agent that it names.
    pub sign: Option<(String, u32)>,
    /// The icon before its words (empty: none).
    pub icon: String,
}

fn row(id: &'static str, words: &str) -> Row {
    Row {
        id,
        words: words.to_owned(),
        part: false,
        off: None,
        danger: false,
        on: false,
        key: None,
        to: None,
        sign: None,
        icon: String::new(),
    }
}

impl Row {
    fn part(mut self) -> Row {
        self.part = true;
        self
    }

    /// It cannot run because of WHY, when there is one.
    fn off(mut self, why: Option<&'static str>) -> Row {
        self.off = why;
        self
    }

    fn danger(mut self) -> Row {
        self.danger = true;
        self
    }

    fn on(mut self, on: bool) -> Row {
        self.on = on;
        self
    }

    fn key(mut self, key: &str) -> Row {
        self.key = Some(key.to_owned());
        self
    }
}

type Run = fn(&mut App, &saman::Blocking, u64, &'static str, &Target) -> villa::Result<Changed>;

/// What the commands IDS do on a thing of the kind PLACE.
struct Act {
    place: Place,
    ids: &'static [&'static str],
    run: Run,
}

const COPY: &str = "file.copy-path";

/// The one table of the menus' commands: a row whose command is not here for its place is not built.
const ACTS: &[Act] = &[
    Act {
        place: Place::Text,
        ids: &[
            "edit.cut",
            "edit.copy",
            "edit.paste",
            "edit.paste-older",
            "cursor.all-matches",
            "code.definition",
            "code.references",
            "code.rename",
            "code.fix",
        ],
        run: |app, b, os, id, on| app.menu_in_text(b, os, id, on),
    },
    Act {
        place: Place::Text,
        ids: &["history.open"],
        run: |app, _, os, _, on| {
            let Target::Text(view, _) = *on else {
                return Err(gone());
            };
            let tab = app.tab_of_view(view).ok_or_else(gone)?;
            app.show_history_of(os, tab, Some(view))
        },
    },
    Act {
        place: Place::Line,
        ids: &["fold.toggle", "fold.all", "fold.none"],
        run: |app, b, _, id, on| {
            let Target::Line(view, _, at) = on else {
                return Err(gone());
            };
            app.fold_at(b, id, *view, Some(at))
        },
    },
    Act {
        place: Place::Line,
        ids: &["debug.toggle-breakpoint"],
        run: |app, _, _, _, on| {
            let Target::Line(view, _, at) = on else {
                return Err(gone());
            };
            let (path, line, _) = app.line_breakpoint(*view, at).ok_or_else(gone)?;
            let os = app.window_of_view(*view);
            app.toggle_breakpoint(os, &path, line);
            Ok(app.all_dirty())
        },
    },
    Act {
        place: Place::Line,
        ids: &[
            "debug.breakpoint-condition",
            "debug.breakpoint-hit-count",
            "debug.breakpoint-log",
            "debug.breakpoint-enable",
            "debug.run-to-cursor",
        ],
        run: |app, _, os, id, on| {
            let Target::Line(view, _, at) = on else {
                return Err(gone());
            };
            let (path, line, _) = app.line_breakpoint(*view, at).ok_or_else(gone)?;
            app.breakpoint_at(os, &path, line, id)?;
            Ok(app.all_dirty())
        },
    },
    Act {
        place: Place::Tab,
        ids: &["tab.close", "view.keep", COPY, "history.open"],
        run: |app, _, os, id, on| {
            let Target::Tab(tab) = *on else {
                return Err(gone());
            };
            let refused = |r: smidja::Refusal| villa::Error::refused(r.to_string());
            match id {
                "tab.close" => app.close_tab(os, tab).map_err(refused)?,
                "view.keep" => {
                    let keep = app.intent(os, |d, _| d.pin(tab, Origin::User).map(|_| ()));
                    keep.map_err(refused)?;
                }
                COPY => {
                    let path = app.path_of_ref(tab).ok_or_else(gone)?;
                    return Ok(app.copied_path(os, path));
                }
                _ => return app.show_history_of(os, tab, None),
            }
            Ok(app.all_dirty())
        },
    },
    Act {
        place: Place::File,
        ids: &["file.open", "history.open", COPY, "file.new"],
        run: |app, _, os, id, on| {
            let path = on.path()?;
            app.keys_to_row(os, path);
            match id {
                COPY => Ok(app.copied_path(os, path.to_path_buf())),
                "file.new" => Ok(app.choose(os, Purpose::NewFile, path.parent())),
                "file.open" => app.open_for_user(os, path, smidja::How::Pin),
                _ => {
                    app.open_for_user(os, path, smidja::How::Pin)?;
                    let tab = app.current_tab(os).ok_or_else(gone)?;
                    app.show_history_of(os, tab, None)
                }
            }
        },
    },
    Act {
        place: Place::Folder,
        ids: &["file.new", COPY],
        run: |app, _, os, id, on| {
            let path = on.path()?;
            app.keys_to_row(os, path);
            Ok(match id {
                COPY => app.copied_path(os, path.to_path_buf()),
                _ => app.choose(os, Purpose::NewFile, Some(path)),
            })
        },
    },
    Act {
        place: Place::Explorer,
        ids: &[
            "file.new",
            "file.open-folder",
            "explorer.collapse-all",
            "explorer.toggle-changed",
            "explorer.filter",
        ],
        run: |app, _, os, id, _| Ok(app.press(os, id, None)),
    },
    Act {
        place: Place::Path,
        ids: &[COPY],
        run: |app, _, os, _, on| Ok(app.copied_path(os, on.path()?.to_path_buf())),
    },
    Act {
        place: Place::Project,
        ids: &[COPY, "file.open-folder"],
        run: |app, _, os, id, on| {
            Ok(match id {
                COPY => app.copied_path(os, on.path()?.to_path_buf()),
                _ => app.choose(os, Purpose::OpenFolder, None),
            })
        },
    },
    Act {
        place: Place::Index,
        ids: &["index.pause", "index.resume", "index.stop"],
        run: |app, _, os, id, _| app.index_command(os, id),
    },
    Act {
        place: Place::Position,
        ids: &["view.goto-line"],
        run: |app, _, os, id, _| app.view_command(os, id, &Value::Null),
    },
    Act {
        place: Place::Piece,
        ids: &[
            "clipboard.paste",
            "clipboard.paste-stay",
            "clipboard.replace",
            "clipboard.copy",
            "clipboard.edit",
            "clipboard.name",
            "clipboard.pin",
            "clipboard.show-place",
            "clipboard.bring-back",
            "clipboard.delete",
            "clipboard.delete-everywhere",
        ],
        run: |app, b, os, id, on| {
            let Target::Piece(tab, row) = *on else {
                return Err(gone());
            };
            app.act_on_piece(b, os, (tab, row), id)
        },
    },
    Act {
        place: Place::Step,
        ids: &[
            "history.mode-go-back",
            "history.mode-take-out",
            "history.mode-compare",
        ],
        run: |app, b, os, id, on| {
            let Target::Step(tab, step) = on else {
                return Err(gone());
            };
            app.act_on_step(b, os, (*tab, step), id)
        },
    },
    Act {
        place: Place::Past,
        ids: &["history.forget-file"],
        run: |app, _, os, _, on| {
            let Target::Past(tab, path) = on else {
                return Err(gone());
            };
            app.ask_forget_file(os, *tab, path)
        },
    },
    Act {
        place: Place::Agent,
        ids: &[
            "agent.open",
            "agent.stop",
            "agent.take-over",
            "agent.give-back",
            "agent.resume",
            "review.undo-all",
            "agent.end",
            "agent.forget",
        ],
        run: |app, _, os, id, on| {
            let Target::Agent(agent) = on else {
                return Err(gone());
            };
            app.act_on_agent(os, id, agent)
        },
    },
    Act {
        place: Place::Talk,
        ids: &[
            "agent.stop",
            "agent.take-over",
            "agent.give-back",
            "agent.resume",
            "review.undo-all",
            "agent.end",
            "agent.forget",
        ],
        run: |app, _, os, id, on| {
            let Target::Talk(tab) = *on else {
                return Err(gone());
            };
            app.act_on_talk(os, id, tab)
        },
    },
    Act {
        place: Place::Did,
        ids: &[
            "agent.undo",
            "agent.undo-turn",
            "review.undo-all",
            "edit.copy",
        ],
        run: |app, _, os, id, on| {
            let Target::Did(session, block) = on else {
                return Err(gone());
            };
            app.act_on_did(os, id, (session, *block))
        },
    },
    Act {
        place: Place::Changed,
        ids: &[
            "review.undo",
            "review.keep",
            "review.unkeep",
            "review.take-back",
            "review.undo-file",
            "review.keep-file",
            "review.select",
            COPY,
        ],
        run: |app, _, os, id, on| {
            let Target::Changed(on) = *on else {
                return Err(gone());
            };
            if id == COPY {
                let path = app.changed_facts(on).and_then(|f| f.path);
                return Ok(app.copied_path(os, path.ok_or_else(gone)?));
            }
            app.act_on_changed(os, id, on)
        },
    },
    Act {
        place: Place::Kept,
        ids: &[
            "agent.open-earlier",
            "agent.go-on",
            "agent.delete-conversation",
        ],
        run: |app, _, os, id, on| {
            let Target::Kept(session) = on else {
                return Err(gone());
            };
            app.act_on_kept(os, id, session)
        },
    },
    Act {
        place: Place::Shelf,
        ids: &["agent.delete-all-conversations"],
        run: |app, _, os, id, _| app.agents_command(os, id, None),
    },
    Act {
        place: Place::Agents,
        ids: &["agent.earlier"],
        run: |app, _, os, id, _| app.agents_command(os, id, None),
    },
    Act {
        place: Place::Start,
        ids: &[Chooses::Agent.command(), Chooses::Folder.command()],
        run: |app, _, os, _, on| {
            let Target::Choice(of, name) = on else {
                return Err(gone());
            };
            Ok(app.choose_start(os, *of, name))
        },
    },
    Act {
        place: Place::Field,
        ids: &[
            "edit.cut",
            "edit.copy",
            "edit.paste",
            "edit.paste-older",
            "select.all",
        ],
        run: |app, b, os, id, on| {
            let Target::Field(field) = *on else {
                return Err(gone());
            };
            app.docs.documents().set_focus(os, field);
            Ok(app.run_id(b, os, id, Value::Null))
        },
    },
    Act {
        place: Place::Debug,
        ids: &[
            "debug.copy-row",
            "debug.copy-expression-row",
            "debug.set-row",
            "debug.watch-row",
            "debug.watch-change-row",
            "debug.heap-row",
            "debug.memory-row",
            "debug.write-row",
            "debug.edit-watch-row",
            "debug.watch-up-row",
            "debug.watch-down-row",
            "debug.edit-row",
            "debug.enable-row",
            "debug.remove-row",
            "debug.code-row",
            "debug.pin-row",
            "debug.install-row",
        ],
        run: |app, _, os, id, on| {
            let Target::Debug(row) = *on else {
                return Err(gone());
            };
            Ok(app.debug_press(os, id, Some(row)))
        },
    },
    Act {
        place: Place::Notice,
        ids: &["notices.act", COPY_PATH, "notices.dismiss"],
        run: |app, _, os, id, on| {
            let Target::Notice(notice) = *on else {
                return Err(gone());
            };
            if id == COPY_PATH {
                return app.copy_notice_path(os, Some(notice));
            }
            let row = app.rows.toast(&mut app.engine, notice).ok_or_else(gone)?;
            Ok(app.press(os, id, Some(row.erase())))
        },
    },
];

/// The rows of ACTS on an agent: the undo of its work is a part of its own, and so is what ends it. WORKING: the agent works
/// now, and no undo starts.
fn agent_rows(acts: &[(&'static str, &'static str)], working: bool) -> Vec<Row> {
    let ends = |id: &str| matches!(id, "agent.end" | "agent.forget");
    let first = acts.iter().position(|(id, _)| ends(id));
    let rows = acts.iter().enumerate().map(|(i, (id, words))| {
        let undoes = *id == "review.undo-all";
        let r = row(id, words).off((undoes && working).then_some(WORKS));
        if (undoes || Some(i) == first) && i > 0 {
            r.part()
        } else {
            r
        }
    });
    rows.collect()
}

/// Whether the row of ROWS that runs what SAW runs says something else now: it would not do what the user read.
pub(super) fn says_another(rows: &[Row], saw: &Row) -> bool {
    let mut now = rows.iter().filter(|r| r.id == saw.id && r.to == saw.to);
    now.next()
        .is_some_and(|r| (&r.words, r.on) != (&saw.words, saw.on))
}

/// Why such a row does nothing.
pub(super) fn other_words() -> villa::Error {
    villa::Error::refused("It changed while the menu was open. Open the menu again.")
}

fn gone() -> villa::Error {
    villa::Error::not_found("It is not there any more.")
}

/// What the command ID does on a thing of the kind PLACE, when it takes one.
fn act(id: &str, place: Place) -> Option<Run> {
    if id == ALL {
        return Some(|app, _, os, _, on| {
            Ok(app.palette_open_on(os, Mode::Commands, Some(on.clone())))
        });
    }
    // the views' commands are those that the places declare
    if place == Place::Views {
        return Some(
            |app, _, os, id, _| match crate::workbench::place_of_command(id) {
                Some(place) => app.go_to_view(os, &place, false),
                None => app.toggle_panel(os),
            },
        );
    }
    let mut acts = ACTS.iter();
    acts.find(|a| a.place == place && a.ids.contains(&id))
        .map(|a| a.run)
}

/// Whether the command ID can be told which tab it is for.
pub(crate) fn takes_tab(id: &str) -> bool {
    let shows = matches!(id, "file.save" | "file.compare" | "file.look-again");
    shows || (id != ALL && act(id, Place::Tab).is_some())
}

/// ROWS without the ones whose command takes no thing of the kind PLACE.
pub(super) fn with_acts(place: Place, rows: Vec<Row>) -> Vec<Row> {
    let takes = |r: &Row| {
        let takes = act(r.id, place).is_some();
        if !takes {
            tracing::error!("`{}` takes no {place:?}: its row is left out", r.id);
        }
        takes
    };
    rows.into_iter().filter(takes).collect()
}

impl App {
    /// The rows of the menu of ON in window OS, as they are now; none when it is gone. This is the one place that says what
    /// can run.
    pub(crate) fn rows_on(&mut self, os: u64, on: &Target) -> Vec<Row> {
        let mut rows = match on {
            Target::Text(view, n) => self.text_rows(*view, *n),
            Target::Line(view, n, at) if self.docs.docs().view_number(*view) == *n => {
                let mut rows = vec![
                    row("fold.toggle", "Fold here"),
                    row("fold.all", "Fold all"),
                    row("fold.none", "Unfold all"),
                ];
                // the row is there also while the column is hidden: the first breakpoint needs no key
                if let Some((path, line, held)) = self.line_breakpoint(*view, at) {
                    let of_line: &[(&str, &str)] = match self.breakpoint_is_on(&path, line) {
                        Some(on) => &[
                            ("debug.breakpoint-condition", "Edit condition\u{2026}"),
                            ("debug.breakpoint-hit-count", "Edit hit count\u{2026}"),
                            ("debug.breakpoint-log", "Edit log message\u{2026}"),
                            (
                                "debug.breakpoint-enable",
                                if on {
                                    "Disable the breakpoint"
                                } else {
                                    "Enable the breakpoint"
                                },
                            ),
                        ],
                        None => &[
                            (
                                "debug.breakpoint-condition",
                                "Add a conditional breakpoint\u{2026}",
                            ),
                            ("debug.breakpoint-log", "Add a logpoint\u{2026}"),
                        ],
                    };
                    let words = if held {
                        "Remove the breakpoint here"
                    } else {
                        "Set a breakpoint here"
                    };
                    rows[0] = rows.remove(0).part();
                    for (at, (id, words)) in of_line.iter().enumerate() {
                        rows.insert(at, row(id, words).key(""));
                    }
                    rows.insert(0, row("debug.toggle-breakpoint", words).key(""));
                    if self.debugging(os) {
                        rows.insert(
                            of_line.len() + 1,
                            row("debug.run-to-cursor", "Run to this line"),
                        );
                    }
                }
                rows
            }
            Target::Line(..) => Vec::new(),
            Target::Tab(tab) => self.tab_rows(*tab),
            Target::File(path) if self.has_row(path) => vec![
                row("file.open", "Open").key("Enter"),
                // the key of the command is about the file that shows, not about this row
                row("history.open", "Show history")
                    .off(self.no_history())
                    .key(""),
                row(COPY, "Copy path").part(),
                row("file.new", "New file here\u{2026}"),
            ],
            Target::Folder(path) if self.has_row(path) => vec![
                row("file.new", "New file here\u{2026}"),
                row(COPY, "Copy path").part(),
            ],
            Target::File(_) | Target::Folder(_) => Vec::new(),
            Target::Explorer => {
                let on = self.explorers.get(&os).map(|x| x.changed_only());
                on.map_or_else(Vec::new, |on| {
                    vec![
                        row("file.new", "New file\u{2026}"),
                        row("file.open-folder", "Open folder\u{2026}"),
                        // the head's Filter button goes into this list in a narrow panel
                        row("explorer.filter", "Filter"),
                        row("explorer.collapse-all", "Collapse all folders").part(),
                        row("explorer.toggle-changed", "Changed files only").on(on),
                    ]
                })
            }
            Target::Path(_) => vec![row(COPY, "Copy path")],
            Target::Project(root) => {
                let open = self.project_at(os).is_some_and(|p| p.root() == root);
                let rows = [
                    row(COPY, "Copy path"),
                    row("file.open-folder", "Open folder\u{2026}"),
                ];
                rows.into_iter().filter(|_| open).collect()
            }
            Target::Index => {
                let now = self.index_at(os).shown(&mut self.engine);
                let rows = [
                    (now.can_pause, row("index.pause", "Pause")),
                    (now.can_resume, row("index.resume", "Resume")),
                    (now.can_stop, row("index.stop", "Stop")),
                ];
                let can = rows.into_iter().filter(|(can, _)| *can);
                can.map(|(_, row)| row).collect()
            }
            Target::Position if self.shown_view(os).is_some() => {
                vec![row("view.goto-line", "Go to line\u{2026}")]
            }
            Target::Position => Vec::new(),
            Target::Piece(tab, piece) => self.piece_rows(os, *tab, *piece),
            Target::Step(tab, step) => self.step_rows(*tab, step),
            Target::Past(tab, path) => {
                let shows = self.file_of_history(*tab).as_ref() == Some(path);
                let forget = row(
                    "history.forget-file",
                    "Forget this file\u{2019}s history\u{2026}",
                );
                shows.then(|| forget.danger()).into_iter().collect()
            }
            Target::Agent(agent) => agent_rows(&self.agent_acts(agent), self.agent_works(on)),
            Target::Talk(tab) => agent_rows(&self.talk_acts(*tab), self.agent_works(on)),
            Target::Did(session, block) => self.did_rows(os, session, *block),
            Target::Debug(o) => {
                let acts = self.debug_row_acts(os, *o).into_iter();
                acts.map(|(id, words)| row(id, words)).collect()
            }
            Target::Changed(on) => self.review_rows(*on),
            Target::Kept(session) => {
                let acts = self.kept_acts(os, session).into_iter();
                acts.map(|(id, words)| match id {
                    "agent.delete-conversation" => row(id, words).part().danger(),
                    _ => row(id, words),
                })
                .collect()
            }
            Target::Shelf => {
                let all = row("agent.delete-all-conversations", "Delete all\u{2026}").danger();
                let some = self.shelf_has_some(os);
                some.then_some(all).into_iter().collect()
            }
            Target::Views => self.view_rows(os),
            Target::Agents => {
                let earlier = row("agent.earlier", "Earlier conversations");
                let list = self.agents_listed(os);
                list.then_some(earlier).into_iter().collect()
            }
            // a choice is no command of the editor
            Target::Start(of) => return self.choice_rows(os, *of),
            Target::Choice(of, _) => {
                let mut rows = self.choice_rows(os, *of);
                rows.retain(|r| r.to.as_ref() == Some(on));
                return rows;
            }
            Target::Field(field) => {
                let docs = self.docs.docs();
                if docs.placed(*field).is_none() {
                    return Vec::new();
                }
                let selected = docs.field_selected(&self.engine, *field);
                let nothing = (!selected).then_some(NOTHING_SELECTED);
                let value = docs.field_value(&self.engine, *field);
                let empty = value.is_none_or(|v| v.is_empty()).then_some(EMPTY_FIELD);
                return vec![
                    row("edit.cut", "Cut").off(nothing),
                    row("edit.copy", "Copy").off(nothing),
                    row("edit.paste", "Paste"),
                    row("edit.paste-older", "Paste an older piece\u{2026}"),
                    row("select.all", "Select all").part().off(empty),
                ];
            }
            Target::Notice(notice) => self.notice_rows(*notice),
        };
        if !rows.is_empty() {
            rows.push(row(ALL, "All commands\u{2026}").part());
        }
        rows
    }

    /// The rows of the card's page "Here" about ON: the ones of its menu, and for a file what its tab is asked most.
    pub(crate) fn here_rows(&mut self, os: u64, on: &Target) -> Vec<Row> {
        let file = match on {
            // the card has no choices of a field
            Target::Start(_) | Target::Choice(..) => return Vec::new(),
            Target::Tab(tab) if self.path_of_ref(*tab).is_some() => Some(*tab),
            _ => None,
        };
        let mut rows = self.rows_on(os, on);
        rows.retain(|r| r.id != ALL);
        let Some(tab) = file.filter(|_| !rows.is_empty()) else {
            return rows;
        };
        let keeps = rows.iter().any(|r| r.id == "view.keep");
        let doc = self.doc_of_tab(tab);
        let ask = doc.and_then(|doc| self.file_ask(doc));
        let asks = ask.is_some_and(|ask| ask.answers().contains(&"file.compare"));
        let docs = self.docs.documents();
        let unsaved = doc
            .and_then(|doc| {
                docs.text_doc(doc, |d| crate::unsaved::is_unsaved(d.state()))
                    .ok()
            })
            .unwrap_or(false);
        let mut rows = vec![
            row("file.save", "Save"),
            row("history.open", "Show history").off(self.no_history()),
        ];
        if keeps {
            rows.push(row("view.keep", "Keep open"));
        }
        rows.push(row(COPY, "Copy path"));
        let same = (!asks).then(|| nothing_to_compare(unsaved));
        rows.push(row("file.compare", "Compare with the disk").off(same));
        rows
    }

    /// [`App::run_here`] for a row of the card that the user read as SAW: one that says another thing now does nothing.
    pub(crate) fn run_here_as_read(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        (id, saw): (&'static str, &str),
        on: &Target,
    ) -> Changed {
        let rows = self.here_rows(os, on);
        let now = rows.iter().find(|r| r.id == id);
        if now.is_some_and(|r| r.words != saw) {
            return self.command_failed_in(os, id, &other_words());
        }
        self.run_here(b, os, id, on)
    }

    /// The command ID of the card runs on ON in window OS.
    pub(crate) fn run_here(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        on: &Target,
    ) -> Changed {
        let Target::Tab(tab) = *on else {
            return self.run_on(b, os, id, on);
        };
        if act(id, Place::Tab).is_some() {
            return self.run_on(b, os, id, on);
        }
        // these work on the file that shows: the tab comes to the front first
        if self.current_tab(os) != Some(tab) {
            let focus = smidja::FocusTarget::Tab(tab);
            let shown = self.intent(os, |d, w| d.focus(w, focus, Origin::User).map(|_| ()));
            if let Err(r) = shown {
                return self.command_failed_in(os, id, &villa::Error::refused(r.to_string()));
            }
            self.keys_to(os, Some(tab));
            self.docs.documents().sync(&mut self.engine);
        }
        self.run_id(b, os, id, Value::Null)
    }

    fn no_history(&self) -> Option<&'static str> {
        (!self.has_history()).then_some("This editor keeps no history.")
    }

    fn text_rows(&self, view: Obj<ViewModel>, n: u64) -> Vec<Row> {
        let docs = self.docs.docs();
        if docs.view_number(view) != n {
            return Vec::new();
        }
        let sels = docs.cursors_of(view, docs.user_writer());
        let selected = sels.is_ok_and(|s| s.iter().any(|s| s.anchor != s.head));
        let nothing = (!selected).then_some(NOTHING_SELECTED);
        let copy = row("edit.copy", "Copy").off(nothing);
        let matches = row("cursor.all-matches", "Select all matches").part();
        // the text of a piece, or an older text in the History, is no file: it is only read
        let tab = self.tab_of_view(view);
        let message = self.is_field(view);
        if !message && tab.and_then(|t| self.view_of_tab(t)) != Some(view) {
            return vec![copy, matches];
        }
        let fixed = docs.editable(view).is_err().then_some(READ_ONLY);
        // a message to an agent and a page of the guide are no files
        let of_file = !message && tab.is_some_and(|t| self.path_of_tab(t).is_some());
        let cut = row("edit.cut", "Cut").off(fixed.or(nothing));
        let mut rows = vec![
            if of_file { cut.part() } else { cut },
            copy,
            row("edit.paste", "Paste").off(fixed),
            row("edit.paste-older", "Paste an older piece\u{2026}").off(fixed),
            matches,
        ];
        if of_file {
            rows.push(row("history.open", "Show history").off(self.no_history()));
            // what the language says about the name under the cursor stands first
            let names = [
                row("code.definition", "Go to definition"),
                row("code.references", "Find references"),
                row("code.rename", "Rename symbol\u{2026}").off(fixed),
                row("code.fix", "Fix\u{2026}").off(fixed),
            ];
            rows.splice(0..0, names);
        }
        rows
    }

    fn tab_rows(&mut self, tab: TabId) -> Vec<Row> {
        let snap = self.workbench.snapshot(&mut self.engine);
        let Some(preview) = snap.parts().tabs.get(&tab).map(|_| {
            let mut groups = snap.parts().groups.values();
            groups.any(|g| g.preview == Some(tab))
        }) else {
            return Vec::new();
        };
        let mut rows = vec![row("tab.close", "Close")];
        let file = self.path_of_ref(tab).is_some();
        if preview {
            rows.push(row("view.keep", "Keep open").part());
        }
        if file {
            let copy = row(COPY, "Copy path");
            rows.push(if preview { copy } else { copy.part() });
            rows.push(row("history.open", "Show history").off(self.no_history()));
        }
        rows
    }

    fn piece_rows(&mut self, os: u64, tab: u64, piece: RowId) -> Vec<Row> {
        let Some(f) = self.piece_facts(os, tab, piece) else {
            return Vec::new();
        };
        if f.gone {
            return vec![row("clipboard.bring-back", "Bring back")];
        }
        let mut rows = Vec::new();
        if f.text {
            rows.push(row("clipboard.paste", "Paste"));
            rows.push(row("clipboard.paste-stay", "Paste and stay"));
            let none = (!f.replaces).then_some("There is no paste to replace.");
            rows.push(row("clipboard.replace", "Replace").off(none));
            rows.push(row("clipboard.copy", "Copy").part());
        }
        if f.piece {
            if f.text {
                rows.push(row("clipboard.edit", "Edit"));
            }
            rows.push(row("clipboard.name", "Name\u{2026}"));
            let pin = if f.pinned { "Unpin" } else { "Pin" };
            rows.push(row("clipboard.pin", pin));
        }
        if f.place {
            rows.push(row("clipboard.show-place", "Show where it is from"));
        }
        if f.piece {
            rows.push(row("clipboard.delete", "Delete").part());
            let all = row(
                "clipboard.delete-everywhere",
                "Delete it everywhere\u{2026}",
            );
            rows.push(all.danger());
        }
        rows
    }

    fn step_rows(&self, tab: u64, step: &StepId) -> Vec<Row> {
        let Some(f) = self.step_facts(tab, step).filter(|f| !f.project) else {
            return Vec::new();
        };
        let why = match (f.change, f.undone) {
            (false, _) => Some("Only a change can be taken out."),
            (true, true) => Some("This change is undone already."),
            (true, false) => None,
        };
        // the keys of these commands only choose how the text is shown
        vec![
            row("history.mode-go-back", "Go back to here").key(""),
            row("history.mode-take-out", "Take this out")
                .off(why)
                .key(""),
            row("history.mode-compare", "Compare").part().key(""),
        ]
    }

    fn did_rows(&self, os: u64, session: &str, block: u64) -> Vec<Row> {
        let Some(f) = self.did_facts(os, session, block) else {
            return Vec::new();
        };
        let all = format!("Undo all of {}\u{2019}s work\u{2026}", f.name);
        // the keys of these commands are about the last turn, or the selected text
        vec![
            row("agent.undo", "Undo this step\u{2026}")
                .off(f.step)
                .key(""),
            row("agent.undo-turn", "Undo this turn\u{2026}")
                .off(f.turn)
                .key(""),
            row("review.undo-all", &all).off(f.all).key(""),
            row("edit.copy", "Copy").part().key(""),
        ]
    }

    fn review_rows(&self, on: Pointed) -> Vec<Row> {
        let Some(f) = self.changed_facts(on) else {
            return Vec::new();
        };
        // the keys are about the change that the review points at
        let acts = f.acts.into_iter();
        let mut rows: Vec<Row> = acts
            .map(|(id, words, off)| row(id, &words).off(off).key(""))
            .collect();
        rows.extend(f.path.map(|_| row(COPY, "Copy path").part()));
        rows
    }

    /// The choices of the field OF in the form of window OS, each with what the card of the agent says after its name.
    fn choice_rows(&self, os: u64, of: Chooses) -> Vec<Row> {
        let options = self.start_options(os, of).into_iter();
        let rows = options.map(|(name, c)| Row {
            to: Some(Target::Choice(of, name)),
            sign: (!c.sign.is_empty()).then_some((c.sign, c.number)),
            ..row(of.command(), &c.words).key(&c.more)
        });
        rows.collect()
    }

    /// The list of the views: one row for each declared place, the shown one checked, then the word that hides the
    /// panel.
    fn view_rows(&self, os: u64) -> Vec<Row> {
        let shown = self.views.left_view(os);
        let places = crate::workbench::declarations().into_iter();
        let mut rows: Vec<Row> = places
            .filter_map(|d| match d {
                smidja::Decl::Place {
                    icon,
                    title,
                    command,
                    view,
                    ..
                } => {
                    let own = view.map(|v| self.side_doc(os, &v));
                    let mut r = row(command, title).on(own.is_some() && own == shown);
                    r.icon = icon;
                    Some(r)
                }
                _ => None,
            })
            .collect();
        let mut hide = row("panel.toggle", "Hide this panel").part();
        hide.icon = "panel-left".to_owned();
        rows.push(hide);
        rows
    }

    fn notice_rows(&mut self, notice: u64) -> Vec<Row> {
        let rows = self.rows.toast_rows(&mut self.engine);
        let Some(n) = rows.into_iter().find(|r| r.id == notice) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        if !n.action.is_empty() && n.action != COPY_PATH {
            rows.push(row("notices.act", &n.action_label));
        }
        if !n.path.is_empty() {
            rows.push(row(COPY_PATH, "Copy path"));
        }
        rows.push(row("notices.dismiss", "Close"));
        rows
    }

    /// The command ID runs on ON in window OS, when it still can: the row it stood in may be older than what is so now.
    pub(crate) fn run_on(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        on: &Target,
    ) -> Changed {
        self.hush(os);
        let rows = self.rows_on(os, on);
        let row = rows.iter().find(|r| r.id == id);
        let run = row.and_then(|r| Some((r, act(r.id, on.place())?)));
        let done = match run {
            None => Err(gone()),
            Some((Row { off: Some(why), .. }, _)) => Err(villa::Error::refused(*why)),
            Some((row, run)) => run(self, b, os, row.id, on),
        };
        let did = done.unwrap_or_else(|e| self.command_failed_in(os, id, &e));
        match self.do_intents(os) {
            Changed::Nothing => did,
            done => done,
        }
    }

    /// The command ID in the text of ON, whose view has the keys.
    fn menu_in_text(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        on: &Target,
    ) -> villa::Result<Changed> {
        let Target::Text(view, _) = *on else {
            return Err(gone());
        };
        if self.docs.docs().keys_view(os) != Some(view) {
            let tab = self.tab_of_view(view);
            self.keys_to(os, tab);
            self.docs.documents().sync(&mut self.engine);
        }
        if self.docs.docs().keys_view(os) != Some(view) {
            return Err(gone());
        }
        Ok(self.run_id(b, os, id, Value::Null))
    }

    /// The fold command ID in view VIEW, on the line at AT, or on the one of the cursor.
    pub(crate) fn fold_at(
        &mut self,
        b: &saman::Blocking,
        id: &str,
        view: Obj<ViewModel>,
        at: Option<&Anchor>,
    ) -> villa::Result<Changed> {
        let what = folds::run(&self.registry, id)?;
        let docs = self.docs.documents();
        let cursor = docs.view_cursor(view).map_or(0, |(line, _)| line);
        let tab = self.fixed.tab_size;
        let done = docs.change_folds(&mut self.engine, view, |buf, v| {
            let line = match at {
                Some(at) => buf.line_of_char(buf.resolve(at)?),
                None => cursor,
            };
            // at the end of the line, a block that begins in it holds the place
            let end = buf.line_chars(line).map_or(0, |l| l.end);
            let mut model = folds::model(buf, tab)?;
            folds::apply(b, what, buf, v, &mut model, end)
        });
        done.ok_or_else(gone)??;
        self.sync_chrome();
        Ok(self.all_dirty())
    }

    /// The place of line LINE of view VIEW, which stays at its text.
    pub(super) fn line_target(&self, view: Obj<ViewModel>, line: usize) -> Option<Target> {
        let docs = self.docs.docs();
        let doc = docs.view_doc(view).ok()?;
        let at = docs.text_doc(doc, |d| {
            let start = d.buffer().line_chars(line)?.start;
            Some(d.buffer().anchor(start, Bias::Left))
        });
        Some(Target::Line(view, docs.view_number(view), at.ok()??))
    }

    /// The file that tab TAB is of, also when no pane showed it yet.
    fn path_of_ref(&mut self, tab: TabId) -> Option<PathBuf> {
        let snap = self.workbench.snapshot(&mut self.engine);
        match &snap.parts().tabs.get(&tab)?.r {
            smidja::Ref::File { path, .. } => Some(path_of(path)),
            _ => None,
        }
    }

    /// Whether the Explorer shows a row of PATH.
    fn has_row(&mut self, path: &Path) -> bool {
        let mut all = self.explorers.values();
        all.any(|x| x.key_of(&mut self.engine, path).is_some())
    }

    /// The row of PATH is the selected one of the Explorer, whose list has the keys of window OS.
    fn keys_to_row(&mut self, os: u64, path: &Path) {
        let x = self.explorers.get(&os);
        let Some(key) = x.and_then(|x| x.key_of(&mut self.engine, path)) else {
            return;
        };
        let docs = self.docs.documents();
        docs.select_in_group(os, "explorer", key);
        docs.focus_list(os, "explorer");
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: table

    use super::*;

    /// Proves: a row whose command takes no thing of its place is not built, and "All commands…" goes with each place.
    #[test]
    fn a_row_whose_command_takes_no_target_is_refused() {
        let rows = vec![
            row("tab.close", "Close"),
            row("window.maximise", "Maximise"),
            row("file.new", "New file here"),
            row(ALL, "All commands"),
        ];
        let kept: Vec<&str> = with_acts(Place::Tab, rows).iter().map(|r| r.id).collect();
        assert_eq!(kept, ["tab.close", ALL]);
    }

    /// Proves: each command of the table is one of the registry, so that a row has its name and its key.
    #[test]
    fn every_act_is_a_command_of_the_registry() {
        let registry = bod::Registry::linked().expect("the registry");
        for id in ACTS.iter().flat_map(|a| a.ids) {
            assert!(registry.get(id).is_some(), "{id}");
        }
    }
}
