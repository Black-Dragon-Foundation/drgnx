//! A rename of the thing under the cursor in every file (docs/guide/code.md): the name is typed, the server's edits are
//! counted, and only after a yes each file gets its part as one undo step of its own. No file takes an edit when one of
//! them is not the text that the server read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use lykill::{KeyCode, KeyEvent, Named};
use mynd::Obj;
use mynd::view::{Mark, ViewModel};
use runstav::methods::lsp::{FileVersion, TextEdit};
use serde_json::json;
use smidja::{How, TabId};

use super::{Act, Got, Line, Pick, Question, Want, mark_of, short, under};
use crate::frame::{App, Changed};
use crate::keys::typed;

/// The box of the new name.
pub(super) struct Naming {
    pub line: usize,
    pub column: usize,
    pub old: String,
    pub name: String,
    /// The name is the old one, not edited: a typed character takes its place.
    pub fresh: bool,
}

/// The part of a rename that is one file's.
struct Part {
    path: PathBuf,
    /// The mark of the text that the server read.
    mark: String,
    edits: Vec<(Mark, String)>,
    tab: Option<TabId>,
    /// Its view and the version that has this text, once it was seen to have it.
    seen: Option<(Obj<ViewModel>, u64)>,
}

/// A rename that the user said yes to, while its files open.
pub(super) struct Applying {
    os: u64,
    /// The file that was shown when it started.
    back: Option<PathBuf>,
    parts: Vec<Part>,
}

/// The row of the box.
fn box_line(name: &str) -> Line {
    Line {
        words: short(&format!("New name: {name}\u{258f}")),
        key: "Enter".to_owned(),
        act: Act::None,
    }
}

fn said(words: String) -> Line {
    Line {
        words: short(&words),
        key: String::new(),
        act: Act::None,
    }
}

impl App {
    /// The box of the new name of OLD, for the question Q.
    pub(super) fn rename_box(&mut self, b: &saman::Blocking, q: &Question, old: String) {
        self.code.pick = Some(Pick {
            os: q.os,
            view: q.view,
            version: q.version,
            lines: vec![box_line(&old)],
            mark: Some(0),
            top: 0,
            at: None,
            naming: Some(Naming {
                line: q.at.0,
                column: q.at.1,
                name: old.clone(),
                old,
                fresh: true,
            }),
        });
        self.pick_show(b);
    }

    /// The typed TEXT goes into the box of window OS; false when no box is open there.
    pub(crate) fn name_typed(&mut self, b: &saman::Blocking, os: u64, text: &str) -> bool {
        let Some(p) = self.code.pick.as_mut().filter(|p| p.os == os) else {
            return false;
        };
        let Some(n) = &mut p.naming else {
            return false;
        };
        if std::mem::take(&mut n.fresh) {
            n.name.clear();
        }
        n.name.extend(text.chars().filter(|c| !c.is_control()));
        p.lines = vec![box_line(&n.name)];
        self.pick_show(b);
        true
    }

    /// The key EV of the box of window OS; none ends the box and does what it does.
    pub(super) fn name_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if let Some(t) = typed(&ev) {
            self.name_typed(b, os, &t);
            return Some(self.all_dirty());
        }
        let p = self.code.pick.as_mut().filter(|p| p.os == os)?;
        let n = p.naming.as_mut()?;
        match ev.key {
            KeyCode::Named(Named::Escape) => Some(self.pick_close(os)),
            KeyCode::Named(Named::Left | Named::Right | Named::Home | Named::End) => {
                n.fresh = false;
                Some(Changed::Nothing)
            }
            KeyCode::Named(Named::Backspace) => {
                if std::mem::take(&mut n.fresh) {
                    n.name.clear();
                }
                n.name.pop();
                p.lines = vec![box_line(&n.name)];
                self.pick_show(b);
                Some(self.all_dirty())
            }
            KeyCode::Named(Named::Enter) => {
                if n.name.is_empty() || n.name == n.old {
                    return Some(self.pick_close(os));
                }
                let p = self.code.pick.take()?;
                let n = p.naming?;
                self.hide_list(os);
                self.ask_rename(os, p.view, p.version, n);
                Some(self.all_dirty())
            }
            _ => {
                self.pick_close(os);
                None
            }
        }
    }

    /// The server is asked for the edits that give the thing at N its new name.
    fn ask_rename(&mut self, os: u64, view: Obj<ViewModel>, version: u64, n: Naming) {
        let Some(path) = self.file_of_view(view) else {
            return;
        };
        let more = json!({"line": n.line, "column": n.column, "name": n.name});
        let Some(asked) = self.ask_server(Want::Rename, &path, more) else {
            return self.code_say(os, "The hub does not answer.");
        };
        self.code.asking = Some(Question {
            os,
            view,
            path,
            version,
            at: (n.line, n.column),
            word: Some(n.old),
            want: Want::Rename,
            got: Got::Server(asked),
        });
    }

    /// What the rename of Q would change, and the question whether to do it.
    pub(super) fn rename_ask(
        &mut self,
        b: &saman::Blocking,
        q: &Question,
        edits: Vec<TextEdit>,
        versions: Vec<FileVersion>,
    ) {
        if edits.is_empty() {
            return self.code_say(q.os, "There is nothing to rename.");
        }
        let root = self.project_of(&q.path);
        let files: BTreeSet<&str> = edits.iter().map(|e| e.place.path.as_str()).collect();
        let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        let places = count(edits.len(), "place");
        let mut lines = vec![said(format!("{places} in {}", count(files.len(), "file")))];
        lines.extend(
            files
                .iter()
                .map(|f| said(under(PathBuf::from(f).as_path(), &root))),
        );
        lines.push(Line {
            words: "Rename them".to_owned(),
            key: "Enter".to_owned(),
            act: Act::Rename(edits, versions),
        });
        self.pick_open(b, q, lines);
    }

    /// The user said yes: the files of EDITS open one after the other.
    pub(super) fn rename_start(&mut self, os: u64, edits: &[TextEdit], versions: &[FileVersion]) {
        let mut of: BTreeMap<&str, Vec<(Mark, String)>> = BTreeMap::new();
        for e in edits {
            let file = of.entry(e.place.path.as_str()).or_default();
            file.push((mark_of(&e.place), e.text.clone()));
        }
        let parts = of.into_iter().map(|(path, edits)| {
            let version = versions.iter().find(|v| v.path == path)?;
            Some(Part {
                path: PathBuf::from(path),
                mark: version.mark.clone(),
                edits,
                tab: None,
                seen: None,
            })
        });
        let Some(parts) = parts.collect() else {
            return self.code_say(os, "The answer is not whole: nothing was renamed.");
        };
        let back = self.shown_view(os).and_then(|(_, v)| self.file_of_view(v));
        self.code.applying = Some(Applying { os, back, parts });
    }

    /// Goes on with a rename: opens the next file, or when each has the text that the server read, changes them all.
    /// Whether something changed on the screen.
    pub(super) fn rename_step(&mut self, b: &saman::Blocking) -> bool {
        let Some(mut a) = self.code.applying.take() else {
            return false;
        };
        let os = a.os;
        if !self.wins.contains_key(&os) {
            return false;
        }
        let root = a.back.as_deref().map(|p| self.project_of(p));
        let shown = |p: &PathBuf| match &root {
            Some(root) => under(p, root),
            None => p.display().to_string(),
        };
        while let Some(part) = a.parts.iter_mut().find(|p| p.seen.is_none()) {
            let Some(tab) = part.tab else {
                if let Err(e) = self.open_for_user(os, &part.path, How::Pin) {
                    self.code_say(
                        os,
                        format!("Nothing was renamed. {}: {e}", shown(&part.path)),
                    );
                    return true;
                }
                part.tab = self.current_tab(os);
                match part.tab {
                    // a file that is read already is taken now: no event may come to take it later
                    Some(tab) if self.view_of_tab(tab).is_some() => continue,
                    Some(_) => self.code.applying = Some(a),
                    None => {}
                }
                return true;
            };
            // the user went to another place: the rename does not pull them back
            if self.current_tab(os) != Some(tab) {
                self.code_say(
                    os,
                    "Nothing was renamed: another tab was chosen while the files opened.",
                );
                return true;
            }
            let Some(view) = self.view_of_tab(tab) else {
                self.code.applying = Some(a);
                return false;
            };
            let docs = self.docs.documents();
            let version = docs.spot(view).map(|s| s.version);
            let same = docs.text_mark(view).as_deref() == Some(part.mark.as_str());
            let Some(version) = version.filter(|_| same) else {
                let what = shown(&part.path);
                self.code_say(
                    os,
                    format!("Nothing was renamed: {what} changed since the server read it."),
                );
                return true;
            };
            part.seen = Some((view, version));
        }
        let docs = self.docs.docs();
        let now = |(view, version): (Obj<ViewModel>, u64)| {
            docs.spot(view).is_some_and(|s| s.version == version) && docs.editable(view).is_ok()
        };
        if !a.parts.iter().all(|p| p.seen.is_some_and(now)) {
            self.code_say(os, "Nothing was renamed: a file changed or takes no edit.");
            return true;
        }
        let (files, mut places) = (a.parts.len(), 0);
        for part in &a.parts {
            let Some((view, version)) = part.seen else {
                continue;
            };
            let (docs, e) = (self.docs.documents(), &mut self.engine);
            match docs.apply_edits(b, e, view, version, &part.edits) {
                Ok(true) => {
                    places += part.edits.len();
                    self.edited(os, view);
                }
                Ok(false) => tracing::warn!("a rename did not fit {}", part.path.display()),
                Err(e) => tracing::warn!("a rename of {}: {e}", part.path.display()),
            }
        }
        if let Some(back) = &a.back
            && let Err(e) = self.open_for_user(os, back, How::Pin)
        {
            tracing::warn!("the tab of before the rename: {e}");
        }
        let all: usize = a.parts.iter().map(|p| p.edits.len()).sum();
        self.code_say(
            os,
            if places == all {
                format!("Renamed {places} places in {files} files; they are not saved.")
            } else {
                format!("Only {places} of {all} places were renamed: undo, and try again.")
            },
        );
        true
    }
}
