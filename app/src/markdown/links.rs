//! What the user does on the page of a Markdown file (docs/guide/markdown.md): a link, a selection and its copy, and
//! "edit here". A link opens only by a click; nothing is loaded for it before.

use std::path::{Component, Path, PathBuf};

use lykill::{KeyCode, KeyEvent, Named};
use mynd::Spot;
use smidja::{Origin as By, TabId};
use tidindi::{DedupTag, Level, Notice};

use super::page::KIND;
use super::{Block, Cell, Row};
use crate::frame::{App, Changed};

/// The words of a row as they are copied.
fn words_of(block: &Block) -> String {
    match block {
        Block::Words { runs, .. } => runs.iter().map(|(_, t)| t.as_str()).collect(),
        Block::Code { lines, .. } | Block::Html(lines) => lines.join("\n"),
        Block::Table(rows) => {
            let lines: Vec<String> = rows
                .iter()
                .map(|r| r.iter().map(Cell::words).collect::<Vec<_>>().join("\t"))
                .collect();
            lines.join("\n")
        }
        Block::Picture { alt, target } => picture_words(alt, target),
        Block::Rule => "---".to_owned(),
    }
}

/// The words of the row of a picture that does not show: its name and its address.
pub(super) fn picture_words(alt: &str, target: &str) -> String {
    let name = if alt.is_empty() { "Picture" } else { alt };
    format!("{name}: {target}")
}

/// The lines of the code block that starts in row AT, over all of its rows.
fn code_from(rows: &[Row], at: usize) -> String {
    let mut out: Vec<&str> = Vec::new();
    for (i, row) in rows.iter().enumerate().skip(at) {
        match &row.block {
            Block::Code { lines, first, .. } if i == at || !first => {
                out.extend(lines.iter().map(String::as_str));
            }
            _ => break,
        }
    }
    out.join("\n")
}

/// What a copy of the rows from FROM to TO (each a row and a byte in its words) is: each row is a line, and a row of a
/// list that is taken from its start has its mark.
fn between(rows: &[Row], (first, start): (usize, usize), (last, end): (usize, usize)) -> String {
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate().take(last + 1).skip(first) {
        let words = words_of(&row.block);
        let start = if i == first { start } else { 0 };
        let end = if i == last { end } else { words.len() };
        let part = words.get(start..end.min(words.len())).unwrap_or_default();
        match &row.block {
            Block::Words {
                mark: Some(mark), ..
            } if start == 0 && end > 0 && !mark.is_empty() => {
                out.push(format!("{mark} {part}"));
            }
            _ => out.push(part.to_owned()),
        }
    }
    out.join("\n")
}

/// Where byte AT of the part PART of a row is in the row's words: a table's cells are its parts.
fn in_words(block: &Block, part: usize, at: usize) -> usize {
    let Block::Table(rows) = block else {
        return at;
    };
    let before = rows.iter().flatten().take(part);
    before.map(|c| c.words().len() + 1).sum::<usize>() + at
}

/// The part and the byte of the last place of a row.
fn last_place(block: &Block) -> (usize, usize) {
    match block {
        Block::Table(rows) => {
            let cells = rows.iter().flatten().count();
            let last = rows.iter().flatten().last();
            (cells.saturating_sub(1), last.map_or(0, |c| c.words().len()))
        }
        block => (0, words_of(block).len()),
    }
}

/// The words and the target of the link at byte AT of the row's words.
fn link_at(block: &Block, at: usize) -> Option<(&str, &str)> {
    match block {
        Block::Words { runs, links, .. } => run_link(runs, links, at),
        Block::Table(rows) => {
            let mut start = 0;
            for cell in rows.iter().flatten() {
                let len = cell.words().len();
                if at >= start && at < start + len {
                    return run_link(&cell.runs, &cell.links, at - start);
                }
                start += len + 1;
            }
            None
        }
        // the address of a picture of the web is a link
        Block::Picture { alt, target } if matches!(goes(target), Goes::Web(_)) => {
            let end = picture_words(alt, target).len();
            (end - target.len()..end)
                .contains(&at)
                .then_some((target.as_str(), target.as_str()))
        }
        _ => None,
    }
}

/// The words and the target of the link at byte AT of RUNS.
fn run_link<'a>(
    runs: &'a [(mynd::Ink, String)],
    links: &'a [(usize, String)],
    at: usize,
) -> Option<(&'a str, &'a str)> {
    let mut end = 0;
    let n = runs.iter().position(|(_, t)| {
        end += t.len();
        at < end
    })?;
    let (_, target) = links.iter().find(|(run, _)| *run == n)?;
    Some((runs[n].1.as_str(), target))
}

/// The host of the web address ADDRESS, in small letters; none when it is no web address.
fn host_of(address: &str) -> Option<String> {
    let lower = address.trim().to_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .or_else(|| lower.starts_with("www.").then_some(lower.as_str()))?;
    let end = rest.find(['/', '?', '#', ' ', '\\']).unwrap_or(rest.len());
    let host = rest.get(..end)?;
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    Some(host.trim_start_matches("www.").to_owned())
}

/// Where a link of a page goes.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Goes {
    /// An address for the browser or the mail program.
    Web(String),
    /// A heading of the same page.
    Heading(String),
    /// A file, with the line of its `#L12`.
    File(String, Option<u32>),
    /// drgnx opens no such address.
    No,
}

pub(super) fn goes(target: &str) -> Goes {
    let t = target.trim();
    if t.is_empty() || t.chars().any(char::is_control) {
        return Goes::No;
    }
    let scheme = t
        .find(':')
        .filter(|colon| !t[..*colon].contains(['/', '#']));
    if let Some(colon) = scheme {
        let known = ["http", "https", "mailto"];
        return match known.iter().any(|k| t[..colon].eq_ignore_ascii_case(k)) {
            true => Goes::Web(t.to_owned()),
            false => Goes::No,
        };
    }
    if let Some(heading) = t.strip_prefix('#') {
        return Goes::Heading(heading.to_owned());
    }
    let (path, anchor) = t.split_once('#').unwrap_or((t, ""));
    let line = anchor.strip_prefix('L').and_then(|n| n.parse().ok());
    Goes::File(unescaped(path), line)
}

/// Whether drgnx follows a link to TARGET at all.
pub(super) fn followable(target: &str) -> bool {
    goes(target) != Goes::No
}

/// PATH with its `%20` and its other escapes as the bytes that they are.
fn unescaped(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(b) = bytes.get(i) {
        let hex = path.get(i + 1..i + 3).filter(|_| *b == b'%');
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(value) => {
                out.push(value);
                i += 3;
            }
            None => {
                out.push(*b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| path.to_owned())
}

/// The name that a link gives a heading, as git hosts make it.
fn slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c => c.is_alphanumeric().then_some(c),
        })
        .collect()
}

/// PATH with its `.` and `..` done, without a look at the disk.
pub(super) fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

fn notice(title: &str, text: &str) -> Notice {
    Notice {
        source: "page".into(),
        level: Level::Info,
        title: title.to_owned(),
        text: text.to_owned(),
        key: Some(DedupTag("page:link".to_owned())),
        ..Notice::default()
    }
}

impl App {
    /// The tab of the page whose list has the name NAME.
    fn page_named(&self, name: &str) -> Option<u64> {
        let mut all = self.readings.open.iter();
        all.find(|(_, v)| v.name == name).map(|(tab, _)| *tab)
    }

    /// The place SPOT of the page of tab TAB: its row and its byte.
    fn page_spot(&self, tab: u64, spot: Spot) -> Option<(usize, usize)> {
        let v = self.readings.open.get(&tab)?;
        let row = v.own.iter().position(|(_, o)| o.key() == spot.row)?;
        Some((row, in_words(&v.rows.get(row)?.block, spot.part, spot.at)))
    }

    /// A press on the words of window OS was held by the list NAME: when it is a page, its tab works from now on.
    pub(crate) fn page_pressed(&mut self, os: u64, name: &str) {
        if let Some(tab) = self.page_named(name) {
            self.work_in_tab(os, TabId(tab));
        }
    }

    /// The button went up over the page NAME: a click (nothing is selected) on a link follows it.
    pub(crate) fn page_released(&mut self, os: u64, name: &str) -> Changed {
        let Some(tab) = self.page_named(name) else {
            return Changed::Nothing;
        };
        let held = self.docs.docs().held_words(os, name);
        let Some((from, _)) = held.filter(|(from, to)| from == to) else {
            return Changed::Nothing;
        };
        let Some((row, at)) = self.page_spot(tab, from) else {
            return Changed::Nothing;
        };
        let link = self.readings.open.get(&tab).and_then(|v| {
            let (words, target) = link_at(&v.rows.get(row)?.block, at)?;
            Some((words.to_owned(), target.to_owned()))
        });
        match link {
            Some((words, target)) => self.follow_link(os, tab, &words, &target),
            None => Changed::Nothing,
        }
    }

    /// The user clicked the link with WORDS and TARGET on the page of tab TAB of window OS.
    fn follow_link(&mut self, os: u64, tab: u64, words: &str, target: &str) -> Changed {
        match goes(target) {
            Goes::Web(address) => self.open_address(words, &address),
            Goes::Heading(heading) => {
                let wanted = heading.to_lowercase();
                let found = self.readings.open.get(&tab).and_then(|v| {
                    let row = v.rows.iter().position(|r| {
                        matches!(r.block, Block::Words { head: 1.., .. })
                            && slug(&words_of(&r.block)) == wanted
                    })?;
                    Some((row, v.name.clone()))
                });
                match found {
                    Some((row, name)) => {
                        self.docs.documents().start_list(os, &name, row as f32);
                    }
                    None => {
                        self.notices
                            .post(notice("This page has no such heading.", &heading));
                    }
                }
            }
            Goes::File(path, line) => return self.open_linked(os, tab, &path, line),
            Goes::No => {
                self.notices
                    .post(notice("drgnx does not open this kind of address.", target));
            }
        }
        self.dirty(os)
    }

    /// PATH of a link, seen from the folder of the file of tab TAB, opens in drgnx as text; only inside the window's
    /// project, or without one inside that folder. Nothing is started.
    fn open_linked(&mut self, os: u64, tab: u64, path: &str, line: Option<u32>) -> Changed {
        let folder = self
            .file_of_tab(TabId(tab))
            .and_then(|(_, file)| file.parent().map(Path::to_path_buf));
        let Some(folder) = folder else {
            return Changed::Nothing;
        };
        let root = self.project_at(os).map(|p| p.root().to_path_buf());
        // as git hosts read it, a path from "/" is from the project's folder
        let full = match (path.strip_prefix('/'), &root) {
            (Some(rest), Some(root)) => tidy(&root.join(rest)),
            _ => tidy(&folder.join(path)),
        };
        if !full.starts_with(root.as_ref().unwrap_or(&folder)) {
            self.notices.post(notice(
                "This link leaves the project; drgnx does not follow it.",
                &full.display().to_string(),
            ));
            return self.dirty(os);
        }
        let done = match line {
            Some(line) => self.open_at_line(os, &full, line.saturating_sub(1)),
            None => self.open_for_user(os, &full, smidja::How::Pin).map(drop),
        };
        match done {
            Ok(()) => self.all_dirty(),
            Err(e) => self.command_failed_in(os, "view.as-page", &e),
        }
    }

    /// The web address ADDRESS goes to the system's browser or mail program, as one argument. A link whose words name
    /// another host than it goes to, or a host with letters that are not ASCII, asks first: a second click opens it.
    fn open_address(&mut self, words: &str, address: &str) {
        let host = host_of(address);
        let said = host_of(words);
        let odd = host.as_ref().is_some_and(|h| !h.is_ascii());
        let other = said.is_some() && said != host;
        if (odd || other) && self.readings.asked.as_deref() != Some(address) {
            self.readings.asked = Some(address.to_owned());
            let why = match other {
                true => format!(
                    "The words name {} and the link goes to {}. Click again to open it.",
                    said.unwrap_or_default(),
                    host.unwrap_or_default()
                ),
                false => "The host name has letters that are not ASCII. Click again to open it."
                    .to_owned(),
            };
            self.notices.post(notice(&why, address));
            return;
        }
        self.readings.asked = None;
        self.notices
            .post(notice("Opened in your browser.", address));
        self.opened_outside(address.to_owned());
    }

    /// The system's own program opens ADDRESS, off this thread. A test keeps the address in place of that.
    fn opened_outside(&mut self, address: String) {
        if let Some(seen) = &mut self.readings.outside {
            seen.push(address);
            return;
        }
        self.io.run("app:open-address", move |b| {
            // by its name: the start finds it in the folders of `PATH`
            let program = if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            let env = draugr::env::build(
                &[
                    "PATH",
                    stig::HOME_VAR,
                    "DISPLAY",
                    "WAYLAND_DISPLAY",
                    "DBUS_SESSION_BUS_ADDRESS",
                    "LANG",
                    // what `xdg-open` reads to find the desktop and its programs
                    stig::DESKTOP_VAR,
                    stig::ACTIVATION_VAR,
                    stig::SYSTEM_RUNTIME_VAR,
                    stig::SYSTEM_DATA_DIRS_VAR,
                    stig::SYSTEM_CONFIG_DIRS_VAR,
                ],
                &[],
                &[],
            );
            let spec = draugr::Spec {
                program: program.into(),
                args: vec![address.into()],
                env,
                cwd: None,
                stdin_null: true,
                pass_fds: Vec::new(),
                // the browser stays when the editor ends
                new_session: true,
            };
            let opts = draugr::Opts {
                stdout: draugr::Redirect::Null,
                stderr: draugr::Redirect::Null,
                ..draugr::Opts::default()
            };
            let mut child = draugr::spawn_direct(b, &spec, &opts)?;
            child.wait()?;
            Ok(())
        });
    }

    /// Web addresses are kept for [`App::asked_outside`] and no program is started: a test calls it first.
    #[doc(hidden)]
    pub fn keep_outside(&mut self) {
        self.readings.outside = Some(Vec::new());
    }

    /// The addresses that the system was asked to open, for a test.
    #[doc(hidden)]
    pub fn asked_outside(&self) -> &[String] {
        self.readings.outside.as_deref().unwrap_or_default()
    }

    /// A click on a link to TARGET with WORDS on the current page of window OS, for a test.
    #[doc(hidden)]
    pub fn page_link(&mut self, os: u64, words: &str, target: &str) -> Changed {
        match self.current_tab(os) {
            Some(tab) => self.follow_link(os, tab.0, words, target),
            None => Changed::Nothing,
        }
    }

    /// The key EV of window OS while a page has the keys: a copy, all of it, "edit here", and the word that the page is
    /// for reading. None: it is no such key.
    pub(crate) fn page_key(&mut self, os: u64, ev: KeyEvent) -> Option<Changed> {
        let docs = self.docs.docs();
        let name = docs.focused(os).and_then(|b| docs.tag(b))?.to_owned();
        let tab = self.page_named(&name)?;
        if ev.alt || ev.sup {
            return None;
        }
        if self.copies(ev) {
            let docs = self.docs.docs();
            let (from, to) = docs.picked_words(&mut self.engine, os, &name)?;
            let ends = self.page_spot(tab, from).zip(self.page_spot(tab, to))?;
            let words = between(&self.readings.open.get(&tab)?.rows, ends.0, ends.1);
            return Some(self.copied_words(os, &words));
        }
        if ev.ctrl && !ev.shift && matches!(ev.key, KeyCode::Char('a')) {
            let v = self.readings.open.get(&tab)?;
            let (first, last) = (v.own.first()?.1.key(), v.own.last()?.1.key());
            let (part, end) = last_place(&v.rows.last()?.block);
            let spot = |row, part, at| Spot { row, part, at };
            let docs = self.docs.documents();
            docs.pick_words(os, &name, spot(first, 0, 0), spot(last, part, end));
            return Some(self.dirty(os));
        }
        if ev.ctrl {
            return None;
        }
        match ev.key {
            KeyCode::Named(Named::Enter) => {
                let done = self.edit_here(os);
                Some(match done {
                    Ok(()) => self.all_dirty(),
                    Err(e) => self.command_failed_in(os, "view.edit-here", &e),
                })
            }
            KeyCode::Named(Named::Escape) => {
                let had = self.docs.documents().drop_words(os, &name);
                had.then(|| self.dirty(os))
            }
            KeyCode::Char(_) => {
                self.notices.post(notice(
                    "This page is for reading.",
                    "Press Enter to edit here.",
                ));
                Some(self.dirty(os))
            }
            _ => None,
        }
    }

    /// `view.copy-code`: the code block whose first row is the object ARG, to the clipboard of window OS.
    pub(crate) fn copy_code(&mut self, os: u64, arg: Option<tafl::AnyObj>) -> Changed {
        let found = self.readings.open.values().find_map(|v| {
            let at = v.own.iter().position(|(_, o)| Some(o.erase()) == arg)?;
            Some(code_from(&v.rows, at))
        });
        match found {
            Some(code) => self.copied_words(os, &code),
            None => Changed::Nothing,
        }
    }

    /// `view.edit-here`: the text of the page of window OS at the line of the selected row, else of the row at the
    /// top: in the tile beside when it shows the text, else in this tab.
    pub(crate) fn edit_here(&mut self, os: u64) -> villa::Result<()> {
        let no_page = || villa::Error::invalid("No page is here.");
        let tab = self.current_tab(os).ok_or_else(no_page)?;
        let v = self.readings.open.get(&tab.0).ok_or_else(no_page)?;
        let name = v.name.clone();
        let held = self.docs.docs().held_words(os, &name).map(|(_, to)| to);
        let row = match held.and_then(|spot| self.page_spot(tab.0, spot)) {
            Some((row, _)) => row,
            None => self.page_top(os, &name),
        };
        let line = self
            .readings
            .open
            .get(&tab.0)
            .and_then(|v| v.rows.get(row))
            .map_or(0, |r| r.from as usize);
        let to = match self.text_beside(os, tab.0) {
            Some(text) => {
                self.work_in_tab(os, TabId(text));
                TabId(text)
            }
            None => {
                self.intent(os, |d, _| d.set_kind(tab, "text", By::User).map(drop))
                    .map_err(|r| villa::Error::refused(r.to_string()))?;
                tab
            }
        };
        if let Some(view) = self.view_of_tab(to) {
            let docs = self.docs.documents();
            docs.goto_line(&mut self.engine, view, line, 0);
        }
        self.keys_to(os, Some(to));
        Ok(())
    }

    /// The row at the top of the page NAME in window OS.
    pub(super) fn page_top(&mut self, os: u64, name: &str) -> usize {
        let docs = self.docs.docs();
        let top = docs.list_top(&mut self.engine, os, name);
        top.map_or(0, |row| row.max(0.0) as usize)
    }

    /// The tab of window OS that shows the text of the file of the page in tab TAB, when one is on view beside it.
    pub(super) fn text_beside(&mut self, os: u64, tab: u64) -> Option<u64> {
        let file = self.file_of_tab(TabId(tab))?.1.to_path_buf();
        let snap = self.workbench.snapshot(&mut self.engine);
        let parts = snap.parts();
        let shown: Vec<TabId> = parts
            .groups
            .values()
            .filter_map(|g| g.active)
            .filter(|t| t.0 != tab && parts.tabs.get(t).is_some_and(|x| x.kind != KIND))
            .collect();
        let of_file = |t: &TabId| {
            self.file_of_tab(*t)
                .is_some_and(|(of, path)| of == os && path == file)
        };
        shown.into_iter().find(of_file).map(|t| t.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_goes_to_the_web_a_heading_a_file_or_nowhere() {
        let web = "https://a.example/x";
        assert_eq!(goes(web), Goes::Web(web.into()));
        let mail = "MAILTO:a@b.example";
        assert_eq!(goes(mail), Goes::Web(mail.into()));
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,x",
            "",
            "a\nb",
        ] {
            assert_eq!(goes(bad), Goes::No, "{bad:?}");
        }
        assert_eq!(goes("#Set-up"), Goes::Heading("Set-up".into()));
        let file = Goes::File("../a b.md".into(), Some(7));
        assert_eq!(goes("../a%20b.md#L7"), file);
        assert_eq!(goes("docs/a:b.md"), Goes::File("docs/a:b.md".into(), None));
        assert_eq!(slug("Set up: the runner"), "set-up-the-runner");
        let out = tidy(Path::new("/p/docs/../../other/x"));
        assert_eq!(out, PathBuf::from("/other/x"));
        let host = host_of("https://user@WWW.a.example:8/x");
        assert_eq!(host.as_deref(), Some("a.example"));
        assert_eq!(host_of("read this"), None);
    }

    #[test]
    fn a_copy_of_rows_has_their_words_and_marks_and_a_link_is_found_at_its_bytes() {
        let rows = super::super::rows("one [two](t.md) three\n\n- four\n- five\n");
        assert_eq!(
            between(&rows, (0, 4), (2, 4)),
            "two three\n\u{2022} four\n\u{2022} five"
        );
        assert_eq!(link_at(&rows[0].block, 4), Some(("two", "t.md")));
        assert_eq!(link_at(&rows[0].block, 3), None);
        assert_eq!(link_at(&rows[0].block, 7), None);
        // the address in the row of a picture of the web, and not its name
        let web = "https://a.example/b.png";
        let rows = super::super::rows(&format!("![a badge]({web})\n"));
        assert_eq!(link_at(&rows[0].block, 9), Some((web, web)));
        assert_eq!(link_at(&rows[0].block, 8), None);
        assert_eq!(link_at(&rows[0].block, 9 + web.len()), None);
    }
}
