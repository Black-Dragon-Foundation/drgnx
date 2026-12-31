//! The rows of the card: those of each page, and those that a typed text finds. The groups are made from the registry
//! ([`bod::Group`]), so a command has one place that says where it stands. A command that cannot run now has its row, with
//! the reason.

use std::path::{Path, PathBuf};

use bod::Menu;
use runstav::path_text;
use smidja::GroupId;

use super::find::{Fit, fit, has_letters};
use super::page::{Over, Row, caps};
use super::{Entry, Mode, entry_of};
use crate::frame::App;
use crate::menus::{NOTHING_SELECTED, READ_ONLY, Target, nothing_to_compare};
use crate::strip::Ask;

/// The fewest letters that find a command before the files ([`bod::Group::typed_first`]).
const FIRST_FROM: usize = 3;
/// How many recent files a narrow window shows over its groups, and how many of the last commands "Here" has.
const FEW: usize = 3;

const NO_FILE: &str = "No file is open";

/// What the card says when the hub finds no file.
pub(crate) const NO_FILES: &str = "No file matches.";

/// What the card shows while nothing is typed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Page {
    /// The recent files, then those of the project. In a narrow window: some of them, and the groups.
    Recent,
    /// The commands of the thing that had the keys, and the last ones.
    Here,
    Menu(Menu),
    /// The zoom commands, a page of the group View.
    Zoom,
    /// The Git commands, a page of the group File.
    Git,
    All,
}

impl Page {
    pub(super) fn title(self) -> &'static str {
        match self {
            Page::Recent => "Recent files",
            Page::Here => "Here",
            Page::Menu(menu) => menu.title(),
            Page::Zoom => "Zoom",
            Page::Git => "Git",
            Page::All => "All",
        }
    }

    /// The page of the group that it is in.
    pub(super) fn group(self) -> Page {
        match self {
            Page::Zoom => Page::Menu(Menu::View),
            Page::Git => Page::Menu(Menu::File),
            page => page,
        }
    }

    /// The page of the group MENU that holds the command ID: the group shows one row for it.
    fn holding(menu: Menu, id: &str) -> Option<Page> {
        match menu {
            Menu::View if id.starts_with("zoom.") => Some(Page::Zoom),
            Menu::File if id.starts_with("scm.") => Some(Page::Git),
            _ => None,
        }
    }
}

/// What a row does.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(super) enum Does {
    Command(String),
    /// This command on the thing of "Here", with the words of its row.
    On(&'static str, String),
    File(PathBuf),
    Line(u64),
    Kept(String),
    Page(Page),
    Nothing,
}

/// A command as the card has it.
#[derive(Clone)]
pub(super) struct Cmd {
    pub(super) id: String,
    pub(super) title: String,
    /// What a group calls it.
    short: String,
    menu: Option<Menu>,
    first: bool,
}

/// What the commands can work on now.
struct Now {
    file: bool,
    selected: bool,
    fixed: bool,
    /// There is a step to undo, and one to redo.
    steps: (bool, bool),
    ask: Option<Ask>,
    unsaved: bool,
    /// The index can be paused, and resumed; none: its state is not known.
    index: Option<(bool, bool)>,
}

impl Now {
    /// Why the command ID cannot run now.
    fn off(&self, id: &str) -> Option<&'static str> {
        let of_file = [
            "edit.", "cursor.", "select.", "view.", "fold.", "code.", "find.",
        ];
        match id {
            // a text field takes it too
            "edit.paste-older" => return None,
            "index.pause" => {
                let can = self.index.is_none_or(|(pause, _)| pause);
                return (!can).then_some("The index is not at work");
            }
            "index.resume" => {
                let can = self.index.is_none_or(|(_, resume)| resume);
                return (!can).then_some("The index is not paused");
            }
            "file.save" | "file.compare" | "file.look-again" | "history.open" | "tab.close" => {}
            _ if of_file.iter().any(|of| id.starts_with(of)) => {}
            _ => return None,
        }
        if !self.file {
            return Some(NO_FILE);
        }
        let why = match id {
            "edit.copy" if !self.selected => Some(NOTHING_SELECTED),
            "edit.copy" => None,
            _ if id.starts_with("edit.") && self.fixed => Some(READ_ONLY),
            "edit.cut" if !self.selected => Some(NOTHING_SELECTED),
            "edit.undo" if !self.steps.0 => Some("Nothing to undo"),
            "edit.redo" if !self.steps.1 => Some("Nothing to redo"),
            "file.compare" | "file.look-again" => {
                let asks = self.ask.is_some_and(|ask| ask.answers().contains(&id));
                (!asks).then(|| nothing_to_compare(self.unsaved))
            }
            _ => None,
        };
        why.map(|why| why.trim_end_matches('.'))
    }
}

/// What a found row says of the command ID that is in no group: the name of the group of what it works on. Empty: it works
/// on the card, a menu or a question.
fn of_family(id: &str) -> &'static str {
    let menu = match id.split('.').next().unwrap_or_default() {
        "file" | "history" => Menu::File,
        "edit" | "completion" | "find" => Menu::Edit,
        "cursor" | "select" => Menu::Selection,
        "code" => Menu::Go,
        "term" => Menu::Run,
        "tile" => Menu::Window,
        "view" | "fold" | "explorer" | "clipboard" => Menu::View,
        "agent" => Menu::Agents,
        "index" | "pack" => Menu::Help,
        _ => return "",
    };
    menu.title()
}

fn note(words: &str) -> (Row, Does) {
    let row = Row {
        words: words.to_owned(),
        note: true,
        ..Row::default()
    };
    (row, Does::Nothing)
}

/// TITLE stands over the first of ROWS.
fn headed(title: &str, mut rows: Vec<(Row, Does)>) -> Vec<(Row, Does)> {
    if let Some((row, _)) = rows.first_mut() {
        row.over = Over::Title(title.to_owned(), String::new());
    }
    rows
}

fn file_row(e: &Entry, marks: Vec<(usize, usize)>, kept: bool) -> (Row, Does) {
    let icon = if e.icon.is_empty() {
        crate::explorer::file_icon(&e.name)
    } else {
        e.icon
    };
    let row = Row {
        icon,
        words: e.name.clone(),
        marks,
        detail: if kept { &e.detail } else { &e.dir }.clone(),
        end: if kept { e.dir.clone() } else { String::new() },
        ..Row::default()
    };
    let does = if kept {
        Does::Kept(e.path.clone())
    } else {
        Does::File(path_text::decode(&e.path).into())
    };
    (row, does)
}

/// Whether TEXT is a part of a path: it finds files first.
fn is_path(text: &str) -> bool {
    text.contains(['.', '/'])
}

/// The row that goes to the line NUMBER, or what to type.
fn line_rows(number: &str, now: &Now) -> Vec<(Row, Does)> {
    let line = number.parse::<u64>().ok().filter(|n| *n > 0);
    let Some(line) = line else {
        return vec![note("Type the number of a line.")];
    };
    let row = Row {
        icon: "list",
        words: format!("Go to line {line}"),
        detail: if now.file { "" } else { NO_FILE }.to_owned(),
        off: !now.file,
        ..Row::default()
    };
    vec![(row, Does::Line(line))]
}

impl App {
    /// The user's commands, by name.
    pub(super) fn card_commands(&self) -> Vec<Cmd> {
        if let Some(made) = &self.palette.made {
            let made = made.iter().map(|(id, title)| Cmd {
                id: id.clone(),
                title: title.clone(),
                short: title.clone(),
                menu: None,
                first: false,
            });
            return made.collect();
        }
        // one that only a key or a click runs is here when it has a place in a group
        let shows = |c: &&bod::Command| match c.exposure {
            bod::Exposure::Palette => true,
            bod::Exposure::KeyOnly => c.group.is_some(),
            _ => false,
        };
        let all = self.registry.list().filter(shows).map(|c| Cmd {
            id: c.id.0.clone(),
            title: c.title.clone(),
            short: c.short_title().to_owned(),
            menu: c.group.map(|g| g.menu),
            first: c.group.is_some_and(|g| g.typed_first),
        });
        let mut all: Vec<Cmd> = all.collect();
        all.sort_by_cached_key(|c| c.title.to_lowercase());
        all
    }

    fn card_now(&mut self, os: u64) -> Now {
        let shown = self.shown_view(os);
        let doc = shown.and_then(|(tab, _)| self.doc_of_tab(tab));
        let path = shown.and_then(|(tab, _)| self.path_of_tab(tab));
        let unsaved = path.is_some_and(|path| self.unsaved_paths().contains(&path));
        let held = self.index_at(os);
        let known = held.get(&self.engine).is_some();
        let index = held.shown(&mut self.engine);
        let ask = doc.and_then(|doc| self.file_ask(doc));
        let docs = self.docs.docs();
        let me = docs.user_writer();
        let sels = shown.and_then(|(_, view)| docs.cursors_of(view, me).ok());
        let steps = |d: &skjal::Document| (d.has_step(me, true, false), d.has_step(me, true, true));
        let steps = doc.and_then(|doc| docs.text_doc(doc, steps).ok());
        Now {
            file: shown.is_some(),
            selected: sels.is_some_and(|s| s.iter().any(|s| s.anchor != s.head)),
            fixed: shown.is_some_and(|(_, view)| docs.editable(view).is_err()),
            steps: steps.unwrap_or_default(),
            ask,
            unsaved,
            index: known.then_some((index.can_pause, index.can_resume)),
        }
    }

    /// The groups of the card over window OS, each with whether a line stands above it.
    pub(super) fn card_groups(&mut self, os: u64) -> Vec<(Page, bool)> {
        let mut groups = vec![(Page::Recent, false)];
        if !self.card_here(os).is_empty() {
            groups.push((Page::Here, false));
        }
        let menus = Menu::ALL.into_iter().enumerate();
        groups.extend(menus.map(|(i, menu)| (Page::Menu(menu), i == 0)));
        groups.push((Page::All, true));
        groups
    }

    /// The rows of the card over window OS, whose field says QUERY.
    pub(super) fn card_rows(&mut self, os: u64, query: &str) -> Vec<(Row, Does)> {
        let text = query.trim().to_lowercase();
        let now = self.card_now(os);
        match self.palette.mode() {
            Mode::Changed | Mode::Kept => self.card_listed(&text),
            Mode::Files if query.starts_with(':') => line_rows(&query[1..], &now),
            _ if text.is_empty() => self.card_of_page(os, &now),
            Mode::Commands => {
                let found = self.card_found_commands(&now, &text);
                let most = self.fixed.found;
                let rows: Vec<_> = found.into_iter().map(|(.., row)| row).take(most).collect();
                if rows.is_empty() {
                    vec![note("No match")]
                } else {
                    headed("Commands", rows)
                }
            }
            Mode::Files => self.card_found(os, &now, &text),
        }
    }

    /// The kept texts, or the files that changed on disk, that TEXT finds.
    fn card_listed(&self, text: &str) -> Vec<(Row, Does)> {
        let p = &self.palette;
        let kept = p.mode() == Mode::Kept;
        let found = p.entries.iter().filter(|e| has_letters(&e.name, text));
        let mut rows: Vec<_> = found
            .map(|e| {
                let marks = if text.is_empty() {
                    None
                } else {
                    fit(&e.name, text)
                };
                file_row(e, marks.map(|m| m.1).unwrap_or_default(), kept)
            })
            .collect();
        if !p.note.is_empty() {
            rows.push(note(&p.note));
        } else if rows.is_empty() {
            rows.push(note("No match"));
        }
        rows
    }

    /// The files that a window showed since the start, without the one that window OS shows now.
    pub(super) fn recent_files(&self, os: u64) -> Vec<PathBuf> {
        let p = &self.palette;
        let root = self.project_at(os).map(|p| p.root());
        let here = |f: &&PathBuf| root.is_none_or(|root| f.starts_with(root));
        let files = p.recent.iter().filter(here);
        files
            .filter(|f| p.shows.get(&os) != Some(f))
            .cloned()
            .collect()
    }

    fn card_of_page(&mut self, os: u64, now: &Now) -> Vec<(Row, Does)> {
        match self.palette.page {
            Page::Recent => self.card_recent(os),
            Page::Here => self.card_here(os),
            Page::All => {
                let all = self.card_commands();
                let rows = all.iter().map(|c| self.card_command(now, c)).collect();
                headed(Page::All.title(), rows)
            }
            page @ (Page::Menu(_) | Page::Zoom | Page::Git) => self.card_group(now, page),
        }
    }

    fn card_recent(&mut self, os: u64) -> Vec<(Row, Does)> {
        let recent = self.recent_files(os);
        let root = self.project_at(os).map(|p| p.root().to_path_buf());
        let row = |f: &PathBuf| file_row(&entry_of(root.as_deref(), f), Vec::new(), false);
        let one = self.palette.one;
        let few = if one { FEW } else { usize::MAX };
        let files = recent.iter().take(few).map(row).collect();
        let mut rows = headed(Page::Recent.title(), files);
        if one {
            let groups = self.card_groups(os);
            for (i, (page, _)) in groups.into_iter().skip(1).enumerate() {
                let row = Row {
                    over: if i == 0 && !rows.is_empty() {
                        Over::Line
                    } else {
                        Over::Nothing
                    },
                    words: page.title().to_owned(),
                    more: true,
                    ..Row::default()
                };
                rows.push((row, Does::Page(page)));
            }
            return rows;
        }
        let p = &self.palette;
        let others = p.entries.iter().map(|e| file_row(e, Vec::new(), false));
        let new = |(_, does): &(Row, Does)| match does {
            Does::File(path) => !recent.contains(path),
            _ => true,
        };
        rows.extend(headed("Files", others.filter(new).collect()));
        if !p.note.is_empty() {
            rows.push(note(&p.note));
        }
        rows
    }

    /// The commands of the thing of "Here", under its name, then the last ones that ran from the card.
    pub(super) fn card_here(&mut self, os: u64) -> Vec<(Row, Does)> {
        let on = self.palette.here.clone();
        let found = on.map(|on| (self.here_rows(os, &on), self.here_name(os, &on)));
        let (of, (name, tile)) = found.unwrap_or_default();
        let ids: Vec<&str> = of.iter().map(|r| r.id).collect();
        let mut rows: Vec<(Row, Does)> = Vec::new();
        for r in of {
            let key = r.key.unwrap_or_else(|| self.chord_of(r.id));
            let saw = r.words.clone();
            let row = Row {
                over: if rows.is_empty() {
                    Over::Title(name.clone(), tile.clone())
                } else {
                    Over::Nothing
                },
                words: r.words,
                detail: r.off.unwrap_or_default().trim_end_matches('.').to_owned(),
                keys: caps(&key),
                off: r.off.is_some(),
                ..Row::default()
            };
            rows.push((row, Does::On(r.id, saw)));
        }
        let now = self.card_now(os);
        let all = self.card_commands();
        let last = self.palette.ran.iter();
        let last = last.filter(|id| !ids.contains(&id.as_str()));
        let last = last.filter_map(|id| all.iter().find(|c| c.id == *id));
        let last = last.take(FEW).map(|c| self.card_command(&now, c)).collect();
        rows.extend(headed("Used last", last));
        rows
    }

    /// What the page "Here" calls ON, and which tile of window OS it is in, when there are more.
    fn here_name(&mut self, os: u64, on: &Target) -> (String, String) {
        let name = |p: &Path| {
            let name = p.file_name().unwrap_or(p.as_os_str());
            name.to_string_lossy().into_owned()
        };
        let words = match on {
            Target::Tab(tab) => {
                let snap = self.workbench.snapshot(&mut self.engine);
                let title = snap.parts().tabs.get(tab).map(|t| t.title.clone());
                let groups = &snap.parts().groups;
                let group = groups.iter().find(|(_, g)| g.tabs.contains(tab));
                let group = group.map(|(id, _)| *id);
                let tile = group.and_then(|g| self.tile_name(os, g));
                let tile = tile.map_or_else(String::new, |t| format!("\u{b7} {t}"));
                return (title.unwrap_or_default(), tile);
            }
            Target::File(p) | Target::Folder(p) | Target::Path(p) | Target::Project(p) => name(p),
            _ => String::new(),
        };
        (words, String::new())
    }

    /// Where the tile GROUP is among the tiles of window OS; none when it is the only one.
    fn tile_name(&mut self, os: u64, group: GroupId) -> Option<String> {
        let tiles = self.tile_rects(os);
        let own = tiles.iter().find(|(g, _)| *g == group)?.1;
        if tiles.len() < 2 {
            return None;
        }
        // a tile that reaches from the first edge to the last is at no side
        let side = |from: fn(&smidja::Rect) -> i32, to: fn(&smidja::Rect) -> i32| {
            let first = tiles.iter().map(|(_, r)| from(r)).min();
            let last = tiles.iter().map(|(_, r)| to(r)).max();
            (first == Some(from(&own)), last == Some(to(&own)))
        };
        let across = side(|r| r.x, |r| r.x + r.w);
        let down = side(|r| r.y, |r| r.y + r.h);
        let word = |at: (bool, bool), words: [&'static str; 2]| match at {
            (true, false) => Some(words[0]),
            (false, true) => Some(words[1]),
            _ => None,
        };
        let words = [
            word(down, ["upper", "lower"]),
            word(across, ["left", "right"]),
        ];
        let words: Vec<&str> = words.into_iter().flatten().collect();
        Some(if words.is_empty() {
            "middle tile".to_owned()
        } else {
            format!("{} tile", words.join(" "))
        })
    }

    /// The commands of a group, in its order.
    fn card_group(&self, now: &Now, page: Page) -> Vec<(Row, Does)> {
        let Page::Menu(menu) = page.group() else {
            return Vec::new();
        };
        let mut rows: Vec<(Row, Does)> = Vec::new();
        let mut before = None;
        for c in self.registry.menu(menu) {
            let Some(group) = c.group else { continue };
            let id = c.id.0.as_str();
            let own = Page::holding(menu, id);
            let of_page = page != Page::Menu(menu);
            if c.exposure == bod::Exposure::Agent || (of_page && own != Some(page)) {
                continue;
            }
            let (mut row, does) = if let Some(own) = own.filter(|_| !of_page) {
                let open = Does::Page(own);
                if rows.iter().any(|(_, does)| *does == open) {
                    continue;
                }
                let row = Row {
                    words: own.title().to_owned(),
                    more: true,
                    ..Row::default()
                };
                (row, open)
            } else {
                let cmd = Cmd {
                    id: id.to_owned(),
                    title: c.title.clone(),
                    short: c.short_title().to_owned(),
                    menu: Some(menu),
                    first: false,
                };
                self.card_command(now, &cmd)
            };
            if before.is_some_and(|b| b != group.part) {
                row.over = Over::Line;
            }
            before = Some(group.part);
            rows.push((row, does));
        }
        headed(page.title(), rows)
    }

    /// The row of the command C, with why it cannot run.
    fn card_command(&self, now: &Now, c: &Cmd) -> (Row, Does) {
        let off = now.off(&c.id);
        let on = match c.id.as_str() {
            "keys.use-emacs" => self.key_profile == "emacs",
            "keys.use-vscode" => self.key_profile == "vscode",
            _ => false,
        };
        let row = Row {
            words: c.short.clone(),
            detail: off.unwrap_or_default().to_owned(),
            end: if on { "On".to_owned() } else { String::new() },
            keys: caps(&self.chord_of(&c.id)),
            off: off.is_some(),
            ..Row::default()
        };
        (row, Does::Command(c.id.clone()))
    }

    /// The commands that TEXT finds, the best first; each with whether it stands before the files. A row has the name that
    /// the groups and the menus have for its command, also when only its title in the registry has the text.
    fn card_found_commands(&mut self, now: &Now, text: &str) -> Vec<(Fit, bool, (Row, Does))> {
        let all = self.card_commands();
        self.palette.work += all.len() as u64;
        let mut found = Vec::new();
        for c in &all {
            let (short, title) = (fit(&c.short, text), fit(&c.title, text));
            let fits = [&short, &title].into_iter().flatten().map(|(fit, _)| *fit);
            let Some(best) = fits.min() else {
                continue;
            };
            found.push((best, c, short.map(|(_, marks)| marks).unwrap_or_default()));
        }
        // they are by name already
        found.sort_by_key(|(fit, ..)| *fit);
        let long = text.chars().count() >= FIRST_FROM;
        let rows = found.into_iter().map(|(fit, c, marks)| {
            let (mut row, does) = self.card_command(now, c);
            row.marks = marks;
            if !row.off {
                let of = c.menu.map_or_else(|| of_family(&c.id), Menu::title);
                of.clone_into(&mut row.detail);
            }
            (fit, c.first && long && fit <= Fit::Word, (row, does))
        });
        rows.collect()
    }

    /// Whether QUERY finds a command that stands before the files, and that can run now in window OS.
    pub(super) fn card_types_first(&mut self, os: u64, query: &str) -> bool {
        let text = query.trim().to_lowercase();
        let now = self.card_now(os);
        let hit = |c: &Cmd| {
            let fits = |words: &str| fit(words, &text).is_some_and(|(fit, _)| fit <= Fit::Word);
            c.first && (fits(&c.short) || fits(&c.title)) && now.off(&c.id).is_none()
        };
        text.chars().count() >= FIRST_FROM
            && !is_path(&text)
            && self.card_commands().iter().any(hit)
    }

    /// What TEXT finds, of files and commands. The files of an older text stay until the answer for this one comes.
    fn card_found(&mut self, os: u64, now: &Now, text: &str) -> Vec<(Row, Does)> {
        let query = self.palette_query();
        let root = self.project_at(os).map(|p| p.root());
        let fresh = self.quick.fresh(root, &query);
        let held = self.quick.is_held();
        let recent = self.recent_files(os);
        let (mut starts, mut others) = (Vec::new(), Vec::new());
        for e in &self.palette.entries {
            let marks = fit(&e.name, text);
            let path = || text.contains('/') && has_letters(&format!("{}/{}", e.dir, e.name), text);
            // the hub's files are the ones of the text already
            if held && !has_letters(&e.name, text) && !path() {
                continue;
            }
            let start = marks.as_ref().is_some_and(|(fit, _)| *fit <= Fit::Start);
            let row = file_row(e, marks.map(|m| m.1).unwrap_or_default(), false);
            if start || is_path(text) || !fresh {
                starts.push(row);
            } else {
                others.push(row);
            }
        }
        self.palette.work += self.palette.entries.len() as u64;
        if fresh && !is_path(text) {
            starts.sort_by_key(|(_, does)| {
                let at = match does {
                    Does::File(path) => recent.iter().position(|r| r == path),
                    _ => None,
                };
                at.unwrap_or(usize::MAX)
            });
        }
        // the most commands, and the most files, that a text finds
        let most = self.fixed.found;
        starts.truncate(most);
        others.truncate(most.saturating_sub(starts.len()));
        let (mut first, mut by_word, mut inside) = (Vec::new(), Vec::new(), Vec::new());
        for (fit, before, row) in self.card_found_commands(now, text).into_iter().take(most) {
            match fit {
                _ if before && !is_path(text) => first.push(row),
                Fit::Whole | Fit::Start | Fit::Word => by_word.push(row),
                Fit::Inside => inside.push(row),
            }
        }
        let (mut rows, mut commands, mut files) = (Vec::new(), false, false);
        for (of_files, part) in [
            (false, first),
            (true, starts),
            (false, by_word),
            (true, others),
            (false, inside),
        ] {
            if part.is_empty() {
                continue;
            }
            let had = if of_files { &mut files } else { &mut commands };
            let title = match (of_files, std::mem::replace(had, true)) {
                (true, false) => "Files",
                (true, true) => "More files",
                (false, false) => "Commands",
                (false, true) => "More commands",
            };
            rows.extend(headed(title, part));
        }
        let nothing = rows.is_empty();
        match self.palette.note.as_str() {
            "" if nothing => rows.push(note("No match")),
            "" => {}
            // the commands say it already
            NO_FILES if !nothing => {}
            words => rows.push(note(words)),
        }
        rows
    }
}
