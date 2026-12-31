//! The page of a Markdown file (docs/guide/markdown.md): the tab of a file shows the rows of [`super::rows`] in place of
//! the text, and follows the text at each change. The text stays open under it, so the page shows what is not saved.
//! Nothing is loaded from the web for it: a link is words and an address, and so is a picture that is not a file of the
//! project ([`super::pictures`]).

use std::collections::{BTreeMap, BTreeSet};

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Ink, Obj, Pad, Role, Size, Style, Ui};
use smidja::{Origin as By, TabId};
use tafl::List;

use super::links::{Goes, goes, picture_words};
use super::pictures::Pic;
use super::{Block, Cell, Row};
use crate::frame::App;
use crate::models::Keep;

/// The kind of a tab that shows its file as a page.
pub(crate) const KIND: &str = "reading";

/// What the name of a page's tab has after its file's name.
pub(crate) const MARK: &str = " (page)";

/// The bytes of a text at most that is shown as a page.
const MOST: usize = 2 << 20;

tafl::model! {
    /// One row of a page.
    pub struct PageRow {
        pub row: Keep<Row>,
        pub pic: Keep<Pic>,
    }
}

impl mynd::Present for PageRow {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        draw(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

pub(super) struct Reading {
    /// The name of the page's document, of its list's group and of its tag.
    pub(super) name: String,
    list: List<PageRow>,
    pub(super) own: Vec<(u64, Obj<PageRow>)>,
    pub(super) rows: Vec<Row>,
    seen: u64,
    /// The first line of the text and the top row of the page as the two were last brought together.
    text_top: Option<usize>,
    page_top: Option<usize>,
    /// The looks that leave the page's own top row alone: it was just sent somewhere and no frame may show it yet.
    settles: u8,
}

/// The tabs that show a page.
#[derive(Default)]
pub(crate) struct Readings {
    pub(super) open: BTreeMap<u64, Reading>,
    /// The tabs that go to a page, with the line of the text that is to be at its top.
    go: BTreeMap<u64, usize>,
    /// The web address that a second click opens ([`App::page_released`]).
    pub(super) asked: Option<String>,
    /// A test's: the web addresses that are kept in place of a program.
    pub(super) outside: Option<Vec<String>>,
    /// The tabs that were opened already: `markdown.open-as` is for the first time only.
    placed: BTreeSet<u64>,
    spare: Vec<List<PageRow>>,
    spare_rows: Vec<Obj<PageRow>>,
}

fn blank() -> PageRow {
    PageRow {
        row: Keep(Row {
            block: Block::Rule,
            from: 0,
            to: 0,
            quote: 0,
            note: None,
        }),
        pic: Keep(Pic::default()),
    }
}

/// The document of the page of tab TAB. It is not the name of the tab's text: a window builds a document once for its
/// name, so a tab that changes its form has to change the name too (`app/chrome/window.luau`).
pub(crate) fn name_of(tab: u64) -> String {
    format!("page:{tab}")
}

fn install(docs: &mut mynd::Documents, name: &str, list: List<PageRow>) {
    let own = name.to_owned();
    docs.register(name, move |ui, _| {
        ui.list(list, draw)
            .reader()
            .group(&own)
            .tag(&own)
            .label("Page")
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0))
            .user_only();
        Ok(())
    });
}

fn draw(ui: &mut Ui, it: Obj<PageRow>) {
    ui.switch(
        move |r| it.row(r),
        move |ui, row| {
            let Keep(row) = row;
            let left = f32::from(row.quote) * size::S3;
            let inside = |ui: &mut Ui| {
                if let Some(note) = row.note {
                    ui.label(note).style(Style::LabelStrong).colour(T::Accent);
                }
                block(ui, it, &row.block);
            };
            // a quote has its bar at the left, from row to row with no gap
            let quoted = row.quote > 0;
            let edge = if quoted { 0.0 } else { size::S1 };
            ui.column(|ui| {
                if quoted {
                    ui.column(inside)
                        .pad(Pad {
                            left,
                            top: size::S1,
                            bottom: size::S1,
                            ..Pad::default()
                        })
                        .mark_left(T::BorderSubtle)
                        .width(Size::Fill(1.0));
                } else {
                    inside(ui);
                }
            })
            .pad(Pad {
                left: size::S3,
                right: size::S3,
                top: edge,
                bottom: edge,
            })
            .width(Size::Fill(1.0))
            .at_most(Lp(720.0));
        },
    );
}

fn words(ui: &mut Ui, runs: &[(Ink, String)]) {
    ui.rich(runs)
        .line_high(Lp(size::READ_LINE))
        .width(Size::Fill(1.0))
        .wrap()
        .selectable(0);
}

fn lines(ui: &mut Ui, lines: &[String]) {
    ui.column(|ui| {
        for line in lines {
            ui.label(line).style(Style::ListCode).wrap();
        }
    })
    .pad(Pad::all(size::S2))
    .width(Size::Fill(1.0))
    .fill(T::Panel)
    .round(T::RBtn);
}

/// The words of a cell or a heading in STYLE, which makes the strong runs: the part PART of the row for a selection
/// and for a click on a link.
fn styled(ui: &mut Ui, runs: &[(Ink, String)], style: Style, part: usize) {
    let runs: Vec<(Ink, String)> = runs
        .iter()
        .map(|(ink, t)| {
            let ink = if *ink == Ink::Strong {
                Ink::Plain
            } else {
                *ink
            };
            (ink, t.clone())
        })
        .collect();
    ui.rich(&runs)
        .style(style)
        .width(Size::Fill(1.0))
        .wrap()
        .selectable(part);
}

/// A table: a row of cells for each row, the first one the header's. Each cell is a part of the page's row.
fn table(ui: &mut Ui, rows: &[Vec<Cell>]) {
    ui.column(|ui| {
        let mut part = 0;
        for (i, row) in rows.iter().enumerate() {
            let mut drawn = ui.row(|ui| {
                for cell in row {
                    let style = if i == 0 {
                        Style::LabelStrong
                    } else {
                        Style::Label
                    };
                    styled(ui, &cell.runs, style, part);
                    part += 1;
                }
            });
            drawn.gap(Lp(size::S3)).width(Size::Fill(1.0));
            if i == 0 {
                drawn.rule_below(T::BorderSubtle);
            }
        }
    })
    .gap(Lp(size::S1))
    .width(Size::Fill(1.0));
}

fn block(ui: &mut Ui, it: Obj<PageRow>, block: &Block) {
    match block {
        Block::Words {
            head: head @ 1..,
            runs,
            ..
        } => {
            let style = match head {
                1 => Style::Display,
                2 => Style::State,
                _ => Style::LabelStrong,
            };
            ui.column(|ui| styled(ui, runs, style, 0))
                .role(Role::Heading)
                .width(Size::Fill(1.0));
        }
        Block::Words {
            runs,
            mark,
            task,
            deep,
            ..
        } => {
            let Some(mark) = mark else {
                words(ui, runs);
                return;
            };
            let mark = match task {
                Some(true) => "\u{2611}",
                Some(false) => "\u{2610}",
                None => mark.as_str(),
            };
            ui.row(|ui| {
                ui.label(mark)
                    .colour(T::Muted)
                    .width(Lp(size::S6))
                    .height(Lp(size::READ_LINE));
                words(ui, runs);
            })
            .pad(Pad {
                left: *deep as f32 * size::S4,
                ..Pad::default()
            })
            .width(Size::Fill(1.0));
        }
        Block::Code {
            lines: code, first, ..
        } => {
            if *first {
                ui.row(|ui| {
                    ui.label("Copy").style(Style::LinkSmall);
                })
                .press("view.copy-code", Some(it.erase()))
                .role(Role::Button)
                .label("Copy the code");
            }
            lines(ui, code);
        }
        Block::Html(html) => lines(ui, html),
        Block::Table(rows) => table(ui, rows),
        // nothing of it is loaded: the address is a link that only a click opens
        Block::Picture { alt, target } if matches!(goes(target), Goes::Web(_)) => {
            let words = picture_words(alt, target);
            let name = words[..words.len() - target.len()].to_owned();
            let why = ". drgnx does not load pictures from the web.".to_owned();
            ui.rich(&[
                (Ink::Plain, name),
                (Ink::Link, target.clone()),
                (Ink::Plain, why),
            ])
            .style(Style::Small)
            .width(Size::Fill(1.0))
            .wrap()
            .selectable(0);
        }
        Block::Picture { alt, target } => {
            let name = if alt.is_empty() { "Picture" } else { alt }.to_owned();
            let words = picture_words(alt, target);
            ui.switch(
                move |r| it.pic(r),
                move |ui, Keep(pic)| {
                    if pic.shown.key != 0 && pic.why.is_empty() {
                        let shown = pic.shown.clone();
                        ui.picture(move |_| shown.clone()).label(&name);
                        return;
                    }
                    let said = match pic.why {
                        "" => words.clone(),
                        why => format!("{words}. {why}"),
                    };
                    ui.label(&said)
                        .style(Style::Small)
                        .role(Role::Status)
                        .wrap();
                },
            );
        }
        Block::Rule => {
            ui.row(|_| {})
                .height(Lp(1.0))
                .width(Size::Fill(1.0))
                .fill(T::BorderSubtle);
        }
    }
}

/// Whether the file at PATH can show as a page.
pub(crate) fn is_markdown(path: &str) -> bool {
    let end = std::path::Path::new(path).extension();
    end.is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

impl App {
    /// `view.as-page`: the file of window OS from its text to its page and back, in the same tab.
    pub(crate) fn as_page(&mut self, os: u64) -> villa::Result<()> {
        let Some((tab, _, reads)) = self.markdown_tab(os) else {
            return Err(villa::Error::invalid(
                "Only a Markdown file shows as a page.",
            ));
        };
        let kind = if reads { "text" } else { KIND };
        // the same place in the other form
        let view = self.view_of_tab(tab);
        if reads {
            let name = self.readings.open.get(&tab.0).map(|v| v.name.clone());
            let row = name.map(|name| self.page_top(os, &name));
            let line = row.and_then(|row| {
                let v = self.readings.open.get(&tab.0)?;
                Some(v.rows.get(row)?.from as usize)
            });
            if let Some((view, line)) = view.zip(line) {
                let docs = self.docs.documents();
                docs.scroll_to_line(view, line);
            }
        } else if let Some(line) = view.and_then(|v| self.docs.docs().top_line(v)) {
            self.readings.go.insert(tab.0, line);
        }
        self.intent(os, |d, _| d.set_kind(tab, kind, By::User).map(drop))
            .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.keys_to(os, Some(tab));
        // a new page has no list before the next frame: the keys wait for it, not for the text under it
        if kind == KIND {
            let list = name_of(tab.0);
            self.docs.documents().want_list(os, &list);
        }
        Ok(())
    }

    /// The user opened the current tab of window OS: a Markdown file that shows for the first time takes the form that
    /// `markdown.open-as` says.
    pub(crate) fn opened_as_page(&mut self, os: u64) {
        let Some(tab) = self.current_tab(os) else {
            return;
        };
        if !self.readings.placed.insert(tab.0) {
            return;
        }
        let how = self.settings().get::<String>("markdown.open-as");
        if how.is_ok_and(|h| h == "page")
            && let Some((_, _, false)) = self.markdown_tab(os)
            && let Err(e) = self.as_page(os)
        {
            tracing::warn!("the page of the file did not open: {e}");
        }
    }

    /// The current tab of window OS when it shows a Markdown file: its tab, its path, and whether it shows the page.
    pub(super) fn markdown_tab(&mut self, os: u64) -> Option<(TabId, String, bool)> {
        let tab = self.current_tab(os)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let t = snap.parts().tabs.get(&tab)?;
        match &t.r {
            smidja::Ref::File { path, .. } if is_markdown(path) => {
                Some((tab, path.clone(), t.kind == KIND))
            }
            _ => None,
        }
    }

    /// `view.page-beside`: the page of window OS's Markdown file in a tile at the right of its text. The keys stay in
    /// the text; a second use does nothing when a page of the file is there.
    pub(crate) fn page_beside(&mut self, os: u64) -> villa::Result<()> {
        let Some((tab, path, reads)) = self.markdown_tab(os) else {
            return Err(villa::Error::invalid(
                "Only a Markdown file shows as a page.",
            ));
        };
        let snap = self.workbench.snapshot(&mut self.engine);
        let parts = snap.parts();
        let there = parts.tabs.values().any(|t| {
            t.kind == KIND && matches!(&t.r, smidja::Ref::File { path: p, .. } if *p == path)
        });
        if reads || there {
            return Ok(());
        }
        let group = parts
            .groups
            .iter()
            .find(|(_, g)| g.active == Some(tab))
            .map(|(id, _)| *id)
            .ok_or_else(|| villa::Error::not_found("No group shows this tab."))?;
        self.intent(os, |d, _| {
            d.split_as(group, smidja::Side::Right, KIND, By::User)
                .map(drop)
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.keys_to(os, Some(tab));
        Ok(())
    }

    /// Tab TAB, whose document is NAME, shows a page now.
    pub(crate) fn bind_reading(&mut self, tab: u64, name: &str) {
        if self.readings.open.contains_key(&tab) {
            return;
        }
        let list = match self.readings.spare.pop() {
            Some(list) => list,
            None => self.engine.list::<PageRow>(),
        };
        install(self.docs.documents(), name, list);
        let reading = Reading {
            name: name.to_owned(),
            list,
            own: Vec::new(),
            rows: Vec::new(),
            seen: 0,
            text_top: None,
            page_top: None,
            settles: 0,
        };
        self.readings.open.insert(tab, reading);
    }

    /// Tab TAB shows no page any more; whether it showed one.
    pub(crate) fn unbind_reading(&mut self, tab: u64) -> bool {
        let Some(v) = self.readings.open.remove(&tab) else {
            return false;
        };
        self.engine.write(tafl::Origin::Model, |w| {
            crate::models::order(w, v.list, &v.own, &[]);
            for (_, o) in &v.own {
                o.update(w, |m| *m = blank());
            }
        });
        self.docs.documents().unregister(&v.name);
        self.readings
            .spare_rows
            .extend(v.own.into_iter().map(|o| o.1));
        self.readings.spare.push(v.list);
        true
    }

    pub(crate) fn reading_tabs(&self) -> Vec<u64> {
        self.readings.open.keys().copied().collect()
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn readings_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, v) in &mut self.readings.open {
            v.name = name(*tab);
            install(self.docs.documents(), &v.name, v.list);
        }
    }

    /// The name of the page of tab TAB, when it shows one.
    pub(crate) fn page_document(&self, tab: TabId) -> Option<&str> {
        self.readings.open.get(&tab.0).map(|v| v.name.as_str())
    }

    /// The text beside a page and the page move together: the side that moved leads. A page that was just made goes to
    /// the line that its text had at its top.
    fn follow_readings(&mut self) -> bool {
        let mut changed = false;
        for tab in self.reading_tabs() {
            let Some((os, _)) = self.file_of_tab(TabId(tab)) else {
                continue;
            };
            let Some(v) = self.readings.open.get(&tab) else {
                continue;
            };
            if v.rows.is_empty() {
                continue;
            }
            let name = v.name.clone();
            let row_of = |rows: &[Row], line: usize| {
                let past = rows.partition_point(|r| r.from as usize <= line);
                past.saturating_sub(1)
            };
            if let Some(line) = self.readings.go.remove(&tab) {
                let row = row_of(&v.rows, line);
                self.docs.documents().start_list(os, &name, row as f32);
                changed = true;
                continue;
            }
            let beside = self.text_beside(os, tab);
            let Some(view) = beside.and_then(|t| self.view_of_tab(TabId(t))) else {
                continue;
            };
            let Some(text) = self.docs.docs().top_line(view) else {
                continue;
            };
            let page = self.page_top(os, &name);
            let Some(v) = self.readings.open.get_mut(&tab) else {
                continue;
            };
            if v.text_top != Some(text) {
                let row = row_of(&v.rows, text);
                (v.text_top, v.page_top, v.settles) = (Some(text), Some(row), 2);
                if row != page {
                    self.docs.documents().start_list(os, &name, row as f32);
                    changed = true;
                }
            } else if v.settles > 0 {
                v.settles -= 1;
                v.page_top = Some(page);
            } else if v.page_top != Some(page) {
                v.page_top = Some(page);
                let line = v.rows.get(page).map_or(0, |r| r.from as usize);
                self.docs.documents().scroll_to_line(view, line);
                let now = self.docs.docs().top_line(view);
                if let Some(v) = self.readings.open.get_mut(&tab) {
                    v.text_top = now;
                }
                changed = true;
            }
        }
        changed
    }

    /// Each page has the rows of its text as it is now; whether one changed.
    pub(crate) fn sync_readings(&mut self) -> bool {
        let mut changed = false;
        for tab in self.reading_tabs() {
            let Some(view) = self.view_of_tab(TabId(tab)) else {
                continue;
            };
            let Some(v) = self.readings.open.get_mut(&tab) else {
                continue;
            };
            let Some(text) = self.docs.documents().changed_text(view, &mut v.seen) else {
                continue;
            };
            let rows = if text.len() > MOST {
                super::rows("This file is too large to show as a page.")
            } else {
                super::rows(&text)
            };
            if rows == v.rows {
                continue;
            }
            v.rows.clone_from(&rows);
            let (old, list, spare) = (&v.own, v.list, &mut self.readings.spare_rows);
            let own = self.engine.write(tafl::Origin::Model, |w| {
                let mut own = Vec::with_capacity(rows.len());
                for (i, row) in rows.into_iter().enumerate() {
                    let row = PageRow {
                        row: Keep(row),
                        pic: Keep(Pic::default()),
                    };
                    let held = old.get(i).map(|(_, o)| *o).or_else(|| spare.pop());
                    let o = match held {
                        Some(o) => {
                            o.update(w, |m| *m = row);
                            o
                        }
                        None => w.insert(row),
                    };
                    own.push((i as u64, o));
                }
                crate::models::order(w, list, old, &own);
                for (_, o) in old.iter().skip(own.len()) {
                    o.update(w, |m| *m = blank());
                    spare.push(*o);
                }
                own
            });
            v.own = own;
            changed = true;
        }
        changed | self.sync_pictures(changed) | self.follow_readings()
    }

    /// The source lines of the rows of the page in window OS, for a test.
    #[doc(hidden)]
    pub fn page_lines(&mut self, os: u64) -> Option<Vec<(u32, u32)>> {
        let tab = self.current_tab(os)?;
        let v = self.readings.open.get(&tab.0)?;
        Some(v.rows.iter().map(|r| (r.from, r.to)).collect())
    }
}

bod::command! {
    id: "view.page-beside",
    title: "Show the page beside the text",
    doc: "Show the page of the Markdown file in a tile at the right; it follows the text.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({ "view": "page-beside" })),
}

bod::command! {
    id: "view.copy-code",
    title: "Copy the code",
    doc: "Copy the code block of a Markdown page, from its button.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(serde_json::json!({ "view": "copy-code" })),
}

bod::command! {
    id: "view.edit-here",
    title: "Edit here",
    doc: "From the page of a Markdown file to its text at the same line.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({ "view": "edit-here" })),
}

bod::command! {
    id: "view.as-page",
    title: "Show as page",
    doc: "Show the Markdown file as a page, or as its text again, in the same tab.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({ "view": "as-page" })),
}
