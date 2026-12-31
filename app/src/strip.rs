//! The strip over a text (docs/develop/text-pane.md, "The strip"): what happened to the file of a text that is not saved,
//! and what the user can choose. The truth is the document's state ([`ask_of`]); the strip, the words of the status bar
//! and the notice of the files that no pane shows are made from it, and nothing here keeps a copy.
//!
//! | The state says | Asks | The first choice |
//! |---|---|---|
//! | git has another branch, with another text of the file | [`Ask::Branch`] | compare |
//! | git has another branch, without the file | [`Ask::Absent`] | keep the text |
//! | the same lines changed in the file | [`Ask::Disk`] | see both |
//! | the file is gone | [`Ask::Gone`] | put it back |
//! | the file is no text now, or too large | [`Ask::Text`] | see your text |
//! | the file cannot be read | [`Ask::Read`] | see your text |
//! | the save did not reach the file | [`Ask::Save`] | try again |
//!
//! A choice runs off the UI thread. A text that leaves its window is in a file of its own first (`skra::KeptText`). Of a
//! private file no such copy is made: the user is asked first, as the text is gone then (`Losing`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runstav::methods::files::Privacy;
use runstav::path_text;
use serde_json::json;
use skjal::head::place;
use skjal::{Conflict, DocState, Unreadable};
use skra::{DocId, EventId, Head, WhyKept, WriterId};
use smidja::{GroupId, How, Parts, Ref, TabId, WorkbenchRead as _};
use tidindi::{Action, DedupTag, Level, Notice, NoticeId};

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::models::chrome::Strip;
use crate::palette::Entry;

/// What the user is asked about a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Ask {
    Branch,
    Absent,
    Disk,
    Gone,
    Text,
    Read,
    Save,
}

impl Ask {
    /// The word that the strip's part reads.
    fn word(self) -> &'static str {
        match self {
            Ask::Branch => "branch",
            Ask::Absent => "absent",
            Ask::Disk => "disk",
            Ask::Gone => "gone",
            Ask::Text => "text",
            Ask::Read => "read",
            Ask::Save => "save",
        }
    }

    /// The commands that answer it: the strip has a button for each.
    pub(crate) fn answers(self) -> &'static [&'static str] {
        match self {
            Ask::Branch | Ask::Disk | Ask::Text => {
                &["file.compare", "file.keep-mine", "file.keep-disk"]
            }
            Ask::Absent | Ask::Gone => &["file.keep-mine", "file.close-changed"],
            Ask::Read => &["file.compare", "file.look-again"],
            Ask::Save => &["file.save"],
        }
    }
}

/// What a document in state STATE asks the user; none when it asks nothing. A save that was refused as the file has another
/// text asks nothing by itself: the file is read at once, and what it has decides.
pub(crate) fn ask_of(state: &DocState) -> Option<Ask> {
    let DocState::Conflicted {
        why,
        since: Some(_),
    } = state
    else {
        return None;
    };
    Some(match why {
        Conflict::BranchChanged { hash: Some(_), .. } => Ask::Branch,
        Conflict::BranchChanged { hash: None, .. } => Ask::Absent,
        Conflict::DiskChanged { .. } => Ask::Disk,
        Conflict::Gone => Ask::Gone,
        Conflict::Unreadable {
            why: Unreadable::NotText | Unreadable::TooLarge,
        } => Ask::Text,
        Conflict::Unreadable { .. } => Ask::Read,
        Conflict::SaveFailed {
            kind: villa::Kind::Conflict,
            ..
        } => return None,
        Conflict::SaveFailed { .. } => Ask::Save,
    })
}

/// HEAD as the user names it: the branch, or the start of the commit.
pub(crate) fn branch_words(head: &Head) -> Option<String> {
    let at = place(head)?;
    Some(match at.strip_prefix("refs/heads/") {
        Some(branch) => branch.to_owned(),
        None if head.branch.is_some() => at.trim_start_matches("refs/").to_owned(),
        None => at.chars().take(7).collect(),
    })
}

/// The branch that git has now, when STATE says that it is another one.
pub(crate) fn new_branch(state: &DocState) -> Option<String> {
    match state {
        DocState::Conflicted {
            why: Conflict::BranchChanged { head, .. },
            ..
        } => head.as_ref().and_then(branch_words),
        _ => None,
    }
}

/// The word of a strip about the same lines of a file that cannot be merged: "Keep mine" would keep the whole text.
const WHOLE: &str = "whole";

/// The strip of the file NAME, whose document is in state STATE and has the text of MINE; the empty one when it asks
/// nothing. WHOLE: no merge of the two texts is possible ([`skjal::Document::keeps_whole`]).
pub(crate) fn strip_of(state: &DocState, name: &str, mine: Option<&Head>, whole: bool) -> Strip {
    let Some(ask) = ask_of(state) else {
        return Strip::default();
    };
    let whole = whole && ask == Ask::Disk;
    let kept = "Your unsaved text is kept.".to_owned();
    let on = |says: &str| match new_branch(state) {
        Some(branch) => (says.to_owned(), format!("{branch}.")),
        None => (format!("{says} another branch."), String::new()),
    };
    let plain = |says: &str| (says.to_owned(), String::new());
    let ((says, branch), rest) = match ask {
        Ask::Branch => (
            on("is different on"),
            match mine.and_then(branch_words) {
                Some(mine) => format!("Your unsaved text is from {mine}."),
                None => kept,
            },
        ),
        Ask::Absent => (on("is not on"), kept),
        // the warning says it
        Ask::Disk if whole => (plain("changed on disk."), String::new()),
        Ask::Disk => (plain("changed on disk."), kept),
        Ask::Gone => (plain("is not on disk any more."), kept),
        Ask::Text | Ask::Read => (plain("changed on disk."), unread_words(state)),
        Ask::Save => (plain("is not saved:"), save_words(state)),
    };
    let warns = match ask {
        _ if whole => format!("The two texts cannot be joined. {REPLACES}"),
        Ask::Text => REPLACES.to_owned(),
        _ => String::new(),
    };
    Strip {
        ask: if whole { WHOLE } else { ask.word() }.to_owned(),
        name: name.to_owned(),
        says,
        branch,
        rest,
        warns,
    }
}

/// The warning before a choice that writes the user's whole text over all that the file has.
const REPLACES: &str = "Your text would replace the whole file.";

/// Why the file of a document in state STATE cannot be compared.
fn unread_words(state: &DocState) -> String {
    match state {
        DocState::Conflicted {
            why: Conflict::Unreadable { why },
            ..
        } => match why {
            Unreadable::NotText => "It is not text now.".to_owned(),
            Unreadable::TooLarge => "It is too large to compare.".to_owned(),
            Unreadable::NoPermission => "It cannot be read (no permission).".to_owned(),
            Unreadable::Failed(why) => {
                format!("It cannot be read: {}.", why.trim_end_matches('.'))
            }
        },
        _ => String::new(),
    }
}

/// Why the save of a document in state STATE failed.
fn save_words(state: &DocState) -> String {
    match state {
        DocState::Conflicted {
            why: Conflict::SaveFailed { why, .. },
            ..
        } => format!("{}. Your text is still here.", why.trim_end_matches('.')),
        _ => String::new(),
    }
}

/// What the status bar says of the disk for the file that shows: its state is STATE, and CAME lines came in from the disk.
pub(crate) fn status_of(state: &DocState, came: usize) -> String {
    match ask_of(state) {
        Some(Ask::Branch | Ask::Absent) => "Branch changed".to_owned(),
        Some(Ask::Disk | Ask::Text | Ask::Read) => "Changed on disk".to_owned(),
        Some(Ask::Gone) => "Deleted on disk".to_owned(),
        Some(Ask::Save) | None => match came {
            0 => String::new(),
            1 => "1 line changed on disk".to_owned(),
            n => format!("{n} lines changed on disk"),
        },
    }
}

/// What the status bar says of a text that is not saved; REFUSED: what a save of it met, and did not write.
fn unsaved_words(refused: Option<Ask>) -> String {
    let why = match refused {
        None | Some(Ask::Save) => return "Not saved".to_owned(),
        Some(Ask::Branch | Ask::Absent) => "the branch changed",
        Some(Ask::Gone) => "the file is gone",
        Some(Ask::Disk | Ask::Text | Ask::Read) => "the file changed",
    };
    format!("Not saved: {why}. Choose in the strip above.")
}

/// What the user chose.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    /// The text of the window goes on over the file.
    Mine,
    /// The file's text, or none, comes in its place.
    File,
    /// The tab closes.
    Close,
}

impl Choice {
    fn command(self) -> &'static str {
        match self {
            Choice::Mine => "file.keep-mine",
            Choice::File => "file.keep-disk",
            Choice::Close => "file.close-changed",
        }
    }
}

/// What the job of a choice did.
enum Done {
    /// An earlier choice was the answer.
    Before,
    /// It is made. Of a text that is lost: each writer of it, with the number of its first event.
    Made(Vec<(WriterId, u64)>),
    /// A text that was to be kept holds a secret: nothing was done, and the user is asked.
    Secret,
}

/// What a choice does with the user's text.
enum Fate {
    /// It stays in the window.
    Stays,
    /// It is kept first: the hub let this choice through.
    Kept(Losing),
    /// The user chose once more, after the warning: it is gone.
    Lost(Unkept),
}

/// The first event of a text that the file does not have.
fn since(state: &DocState) -> Option<EventId> {
    match state {
        DocState::Dirty { since } => Some(*since),
        DocState::Saving { since, .. } | DocState::Conflicted { since, .. } => *since,
        _ => None,
    }
}

/// A choice that takes the user's text out of the window and is not made yet: the hub is asked whether the file is private,
/// and of a private one the user is asked, as no copy of its text is kept.
#[derive(Clone)]
struct Losing {
    path: PathBuf,
    ask: Ask,
    choice: Choice,
    window: u64,
    tab: TabId,
    /// What the strip warns of; none while the hub is asked.
    warns: Option<Unkept>,
}

/// Why no copy of a text is kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Unkept {
    Private,
    /// The text itself, or the file's that it was made on, holds a secret.
    Secret,
    /// Nobody can say now whether the file is private.
    NotKnown,
}

/// The warning of a choice whose text is gone with it.
const GONE: &str = "Your unsaved text will be lost. You cannot get it back.";
/// The warning for a text with a secret inside: what the histories took of the typing before anybody knew of it goes too.
const SECRET_GOES: &str = "So drgnx does not keep your unsaved text for you, and it will be lost. drgnx deletes \
                           what you typed from its history too.";

/// The strip that asks before the text of the file NAME goes for good.
fn lose_strip(name: String, choice: Choice, why: Unkept) -> Strip {
    let (says, rest, warns) = match why {
        Unkept::Private => (
            "is a private file.",
            "drgnx keeps no copy of its text.",
            GONE,
        ),
        Unkept::Secret => ("has a secret inside.", "", SECRET_GOES),
        Unkept::NotKnown => (
            "may be a private file.",
            "drgnx cannot tell now, so it keeps no copy.",
            GONE,
        ),
    };
    let ask = if choice == Choice::Close {
        "lose-tab"
    } else {
        "lose"
    };
    Strip {
        ask: ask.to_owned(),
        name,
        says: says.to_owned(),
        branch: String::new(),
        rest: rest.to_owned(),
        warns: warns.to_owned(),
    }
}

/// What the user was told of the files that ask something and that no pane shows.
#[derive(Default)]
pub(crate) struct Told {
    /// Every file that asks, and what: a file is told of once for each question.
    asked: BTreeMap<PathBuf, Ask>,
    /// The last save that wrote nothing as its file asks something, until that question ends.
    refused: Option<(DocId, Ask)>,
    /// The files that the notice is about, and the notice.
    hidden: Vec<PathBuf>,
    notice: Option<NoticeId>,
    /// The choices that are not made yet, until the question of their file ends.
    losing: BTreeMap<DocId, Losing>,
    /// The typing of lost texts that the hub may have still: a writer from an event on, in a document.
    typed: Vec<(DocId, WriterId, u64)>,
}

pub(crate) fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// The title of the notice about the files HIDDEN, whose strips STRIPS are.
fn told_title(strips: &[Strip]) -> String {
    match strips {
        [one] => {
            let words = format!("{} {} {}", one.name, one.says, one.branch);
            words.trim_end().trim_end_matches(['.', ':']).to_owned()
        }
        many => format!("{} files changed on disk", many.len()),
    }
}

impl App {
    /// What the document DOC asks.
    pub(crate) fn file_ask(&self, doc: DocId) -> Option<Ask> {
        let docs = self.docs.docs();
        docs.text_doc(doc, |d| ask_of(d.state())).ok().flatten()
    }

    /// The strip of the file PATH, whose document is DOC: what happened to the file, else the question about the pack
    /// of its language.
    fn strip_for(&self, path: &Path, doc: DocId) -> Strip {
        let name = name_of(path);
        if let Some((choice, why)) = self.warned(doc) {
            return lose_strip(name, choice, why);
        }
        let docs = self.docs.docs();
        let of_file = docs
            .text_doc(doc, |d| {
                strip_of(d.state(), &name, d.head(), d.keeps_whole())
            })
            .unwrap_or_default();
        if of_file.ask.is_empty() {
            self.languages_strip(path)
                .or_else(|| self.pack_strip(path, doc))
                .unwrap_or_default()
        } else {
            of_file
        }
    }

    /// The choice that the strip of DOC asks about once more, and why no copy would be kept.
    fn warned(&self, doc: DocId) -> Option<(Choice, Unkept)> {
        let losing = self.changed.losing.get(&doc)?;
        let stands = self.file_ask(doc) == Some(losing.ask);
        losing
            .warns
            .filter(|_| stands)
            .map(|why| (losing.choice, why))
    }

    /// The strip over the text of group GROUP.
    pub(crate) fn strip_in(&self, parts: &Parts, group: GroupId) -> Strip {
        let tab = parts.groups.get(&group).and_then(|g| g.active);
        let of = tab.and_then(|t| self.path_of_tab(t).zip(self.doc_of_tab(t)));
        of.map_or_else(Strip::default, |(path, doc)| self.strip_for(&path, doc))
    }

    /// What the status bar of a window that shows tab TAB says of the disk, and whether the words are of files that it does
    /// not show: a click on them opens those.
    pub(crate) fn disk_words(&self, tab: Option<TabId>) -> (String, bool) {
        let own = tab.and_then(|t| self.doc_of_tab(t)).and_then(|doc| {
            let docs = self.docs.docs();
            let words = |d: &skjal::Document| status_of(d.state(), d.came_count());
            docs.text_doc(doc, words).ok()
        });
        match own.filter(|own| !own.is_empty()) {
            Some(own) => (own, false),
            None => match self.changed.hidden.len() {
                0 => (String::new(), false),
                1 => ("Changed on disk".to_owned(), true),
                n => (format!("{n} changed on disk"), true),
            },
        }
    }

    /// The tab under the strip STRIP.
    pub(crate) fn tab_of_strip(&mut self, strip: tafl::AnyObj) -> Option<TabId> {
        let group = self.chrome.group_of(strip.downcast::<Strip>()?)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        snap.parts().groups.get(&GroupId(group))?.active
    }

    /// The strip over tab TAB in window OS has the keys, on its first button. Whether it shows there.
    fn keys_to_strip(&mut self, os: u64, tab: TabId) -> bool {
        let snap = self.workbench.snapshot(&mut self.engine);
        let mut groups = snap.parts().groups.iter();
        let group = groups
            .find(|(_, g)| g.active == Some(tab))
            .map(|(id, _)| id);
        let strip = group.and_then(|g| self.chrome.strip(g.0));
        strip.is_some_and(|s| self.docs.documents().focus_shown(os, s.erase()))
    }

    /// A save of tab TAB in window OS must ask first: its file is not as the text knows it. Nothing is written, the strip
    /// has the keys, and the status bar says why. Whether it was so.
    pub(crate) fn save_asks(&mut self, os: u64, tab: TabId) -> bool {
        let doc = self.doc_of_tab(tab);
        let asks = doc.and_then(|doc| self.file_ask(doc).map(|ask| (doc, ask)));
        let asks = asks.filter(|(_, ask)| *ask != Ask::Save);
        if asks.is_some() {
            self.changed.refused = asks;
            self.keys_to_strip(os, tab);
            self.sync_chrome();
        }
        asks.is_some()
    }

    /// What the status bar says of the unsaved text in tab TAB.
    pub(crate) fn unsaved_said(&self, tab: TabId) -> String {
        let doc = self.doc_of_tab(tab);
        let refused = self.changed.refused.filter(|(of, ask)| {
            // the question that the save met still stands
            doc == Some(*of) && self.file_ask(*of) == Some(*ask)
        });
        unsaved_words(refused.map(|(_, ask)| ask))
    }

    /// Whether a strip of window OS has the keys.
    pub(crate) fn in_strip(&mut self, os: u64) -> bool {
        let docs = self.docs.docs();
        if docs.focused_view(os).is_some() || docs.text_focused(os) {
            return false;
        }
        let arg = docs.focus_press(os).and_then(|(_, arg)| arg);
        arg.is_some_and(|a| self.tab_of_strip(a).is_some())
    }

    /// Esc in the strip, or in the compare view, of window OS: the text shows and has the keys. Whether it was there.
    pub(crate) fn leave_strip(&mut self, os: u64) -> bool {
        let docs = self.docs.docs();
        if docs.focused_view(os).is_some() || docs.text_focused(os) {
            return false;
        }
        let arg = docs.focus_press(os).and_then(|(_, arg)| arg);
        let of_strip = arg.and_then(|a| self.tab_of_strip(a));
        let of_compare = self.current_tab(os).filter(|t| self.is_compared(*t));
        let Some(tab) = of_strip.or(of_compare) else {
            return false;
        };
        // the choice that waited for a yes is not made
        if let Some(doc) = self.doc_of_tab(tab)
            && self.changed.losing.remove(&doc).is_some()
        {
            self.sync_chrome();
        }
        self.end_compare(tab);
        self.keys_to(os, Some(tab));
        true
    }

    /// The tab of window OS whose strip shows and asks something, when there is just one. Under a Clipboard that covers it,
    /// the text that the user worked in last counts as shown.
    fn asking_tab(&mut self, os: u64) -> Option<TabId> {
        let w = self.wins.get(&os).copied()?;
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        let groups = draft.groups(w);
        let last = self.clip.targets.get(&os);
        let front: Vec<TabId> = groups
            .into_iter()
            .filter_map(|g| {
                let active = snap.parts().groups.get(&g)?.active?;
                if !self.is_clipboard(active) {
                    return Some(active);
                }
                let tabs = draft.tabs_of(g);
                last?.iter().rev().copied().find(|t| tabs.contains(t))
            })
            .collect();
        let asks = |t: &TabId| self.doc_of_tab(*t).and_then(|d| self.file_ask(d)).is_some();
        let mut asking = front.into_iter().filter(asks);
        let one = asking.next()?;
        asking.next().is_none().then_some(one)
    }

    /// The command ID of the strip over tab TAB, or over the text of window OS that the user is in.
    pub(crate) fn strip_command(
        &mut self,
        os: u64,
        id: &str,
        tab: Option<TabId>,
    ) -> villa::Result<Changed> {
        let tab = tab
            .or_else(|| self.focused_tab(os).map(|(t, _)| t))
            .or_else(|| self.current_tab(os));
        // the keys can be in a page beside the file, as the Clipboard: the strip that shows says which file is meant
        let tab = match tab {
            Some(tab) if self.path_of_tab(tab).is_some() => Some(tab),
            _ => self.asking_tab(os).or(tab),
        };
        let of = tab.and_then(|t| Some((t, self.path_of_tab(t)?, self.doc_of_tab(t)?)));
        let (tab, path, doc) = of.ok_or_else(|| villa::Error::invalid("No file is open."))?;
        let ask = self.file_ask(doc);
        if id == "file.compare" && self.is_compared(tab) {
            self.end_compare(tab);
            return Ok(self.all_dirty());
        }
        let back = id == "file.go-back" && self.warned(doc).is_some();
        // the question about a pack is a strip too: the keys go to it the same way
        if id == "strip.focus" && ask.is_none() && self.pack_strip(&path, doc).is_some() {
            self.keys_to_strip(os, tab);
            return Ok(self.all_dirty());
        }
        let ask = ask
            .filter(|ask| back || id == "strip.focus" || ask.answers().contains(&id))
            .ok_or_else(|| villa::Error::invalid("The editor does not ask this of the file."))?;
        match id {
            "strip.focus" => {
                self.keys_to_strip(os, tab);
            }
            "file.go-back" => {
                self.changed.losing.remove(&doc);
                self.sync_chrome();
                // as Esc: the question before is built anew, and no button of it was chosen
                self.keys_to(os, Some(tab));
            }
            "file.compare" => {
                self.start_compare(tab, None);
                self.keys_to_strip(os, tab);
            }
            "file.look-again" => self.look_again(path),
            "file.save" => {
                let view = self
                    .view_of_tab(tab)
                    .ok_or_else(|| villa::Error::invalid("No file is open."))?;
                self.keys_to(os, Some(tab));
                return match self.hold_command(os, view, id)? {
                    Some(done) => Ok(done),
                    None => self.save_in(os, view),
                };
            }
            "file.keep-mine" => {
                self.changed.losing.remove(&doc);
                self.choose_text(&path, doc, ask, Choice::Mine, Fate::Stays)?;
                self.keys_to(os, Some(tab));
            }
            _ => {
                let choice = match id {
                    "file.close-changed" => Choice::Close,
                    _ => Choice::File,
                };
                let before = self.changed.losing.get(&doc);
                let before = before.filter(|l| l.ask == ask && l.choice == choice);
                match before.map(|l| l.warns) {
                    // chosen once more, with the warning before the user: the text goes
                    Some(Some(why)) => {
                        self.changed.losing.remove(&doc);
                        self.choose_text(&path, doc, ask, choice, Fate::Lost(why))?;
                        self.keys_to(os, Some(tab));
                    }
                    // the hub is being asked
                    Some(None) => {}
                    None => {
                        let losing = Losing {
                            path,
                            ask,
                            choice,
                            window: os,
                            tab,
                            warns: None,
                        };
                        self.ask_to_lose(doc, losing);
                    }
                }
            }
        }
        Ok(self.all_dirty())
    }

    /// For a made scene, which has no hub: the strip of DOC warns as after the word that the file is private, or with
    /// SECRET as for a text with a secret inside.
    pub(crate) fn made_private(&mut self, doc: DocId, secret: bool) {
        if let Some(losing) = self.changed.losing.get_mut(&doc) {
            losing.warns = Some(if secret {
                Unkept::Secret
            } else {
                Unkept::Private
            });
        }
    }

    /// The hub is asked whether the file of LOSING is private. With no hub nobody can say.
    fn ask_to_lose(&mut self, doc: DocId, losing: Losing) {
        let path = losing.path.clone();
        self.changed.losing.insert(doc, losing);
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            self.loses_told(doc, None);
            return;
        };
        link.pool()
            .clone()
            .spawn("app:lose", async move {
                let word = crate::private::word_of(&link, path).await;
                link.tell(Msg::Loses(doc, word));
            })
            .detach("a question ends with the hub's answer");
    }

    /// The hub's WORD on the file of DOC, whose text a choice is about to take: a normal file's text is kept and the choice
    /// is made; else the strip asks the user first. Whether the window shows something else now: a choice that goes on
    /// shows nothing before its job ends, which says it itself, so no frame shows its text half taken.
    pub(crate) fn loses_told(&mut self, doc: DocId, word: Option<Privacy>) -> bool {
        let asked = self.changed.losing.get(&doc).filter(|l| l.warns.is_none());
        let Some(mut losing) = asked.cloned() else {
            return false;
        };
        // the question of the file is another one now, or is gone
        if self.file_ask(doc) != Some(losing.ask) || self.text_at(&losing.path) != Some(doc) {
            self.changed.losing.remove(&doc);
            return false;
        }
        match word {
            Some(Privacy::Normal) => {
                self.changed.losing.remove(&doc);
                let (os, tab, choice) = (losing.window, losing.tab, losing.choice);
                let ask = losing.ask;
                let path = losing.path.clone();
                let fate = Fate::Kept(losing);
                if let Err(e) = self.choose_text(&path, doc, ask, choice, fate) {
                    self.command_failed(choice.command(), &e);
                    return true;
                }
                self.keys_to(os, Some(tab));
                false
            }
            word => {
                losing.warns = Some(match word {
                    Some(Privacy::Denied | Privacy::Ignored) => Unkept::Private,
                    _ => Unkept::NotKnown,
                });
                matches!(self.ask_once_more(doc, losing), Changed::Redraw(_))
            }
        }
    }

    /// The strip of DOC asks whether the text of LOSING, which no copy would be kept of, is to go.
    fn ask_once_more(&mut self, doc: DocId, losing: Losing) -> Changed {
        let (os, tab) = (losing.window, losing.tab);
        self.changed.losing.insert(doc, losing);
        self.sync_chrome();
        self.keys_to_strip(os, tab);
        self.all_dirty()
    }

    /// The user chose CHOICE for the file PATH, whose document DOC asks ASK. A second choice waits for nothing: the first
    /// one is the answer. A text that leaves its window goes as FATE says: it is kept first, and one with a secret inside is
    /// not, and the user is asked; or it is lost, and then what the journal, the histories and the hub have of it goes too.
    fn choose_text(
        &mut self,
        path: &Path,
        doc: DocId,
        ask: Ask,
        choice: Choice,
        fate: Fate,
    ) -> villa::Result<()> {
        let keep = matches!(fate, Fate::Kept(_));
        let root = self.unsaved.journals.clone();
        if keep && root.is_none() {
            return Err(villa::Error::unavailable(
                "The editor has no folder to keep your text in, so your text stays.",
            ));
        }
        let lost = match fate {
            Fate::Lost(why) => Some(why),
            _ => None,
        };
        let why = match ask {
            Ask::Branch | Ask::Absent => WhyKept::ShowedFile,
            Ask::Gone => WhyKept::Deleted,
            Ask::Disk | Ask::Text | Ask::Read | Ask::Save => WhyKept::KeptFile,
        };
        let store = self.docs.docs().store();
        let at = path.to_path_buf();
        let of = at.clone();
        let work = move |b: &saman::Blocking| {
            let state = store.doc_state(doc)?;
            // the jobs run one after the other: an earlier choice was the answer
            if ask_of(&state) != Some(ask) {
                return Ok(Done::Before);
            }
            if choice == Choice::Mine {
                store.keep_mine(b, doc)?;
                return Ok(Done::Made(Vec::new()));
            }
            let mut typed = Vec::new();
            if let (Some(root), Some(why)) = (root.as_deref(), lost) {
                store.sync_journals(b)?;
                typed = skjal::unsaved_typing(b, root, &of, since(&state))?;
                // the history of a normal file has its saved changes before the journal forgets all of the text
                if why == Unkept::Secret {
                    store.hand_over(b, doc, skra::Aside::Goes)?;
                }
            }
            let root = root.as_deref().filter(|_| keep);
            if !store.take_file(b, doc, root.map(|root| (root, why)))? {
                return Ok(Done::Secret);
            }
            Ok(Done::Made(typed))
        };
        self.work_then("app:choice", work, move |app, got| {
            let got = match got {
                Ok(Done::Secret) => {
                    let asks = app.file_ask(doc) == Some(ask) && app.text_at(&at) == Some(doc);
                    if let Fate::Kept(mut losing) = fate
                        && asks
                    {
                        losing.warns = Some(Unkept::Secret);
                        app.ask_once_more(doc, losing);
                    }
                    return;
                }
                Ok(Done::Before) => Ok(false),
                Ok(Done::Made(typed)) => {
                    app.typing_lost(&at, lost, typed);
                    Ok(true)
                }
                Err(e) => Err(e),
            };
            app.text_chosen(&at, doc, (ask, choice, keep), got);
        });
        Ok(())
    }

    /// The user lost the text of the file PATH, of which no copy is kept (LOST says why): its journal lets go of it too, and
    /// the hub of what it read of it, which is TYPED: each writer from an event on.
    fn typing_lost(&mut self, path: &Path, lost: Option<Unkept>, typed: Vec<(WriterId, u64)>) {
        let Some(why) = lost else {
            return;
        };
        match self.after_save(path) {
            Some(after) if why == Unkept::Secret => {
                self.settle_journal(after, skra::Keep::Nothing, skra::JournalPos::default());
            }
            // the journal of a private file keeps nothing, when the hub says that it is one
            _ => self.journals_left([path.to_path_buf()]),
        }
        let doc = skra::doc_id_of(path);
        self.changed
            .typed
            .extend(typed.into_iter().map(|(w, n)| (doc, w, n)));
        self.forget_typing();
    }

    /// The hub deletes the typing that the user lost. What it did not delete is asked again at the next connection.
    pub(crate) fn forget_typing(&mut self) {
        if self.changed.typed.is_empty() {
            return;
        }
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        let typed = std::mem::take(&mut self.changed.typed);
        let back = self.back_here();
        let pool = link.pool().clone();
        pool.spawn("app:forget-typing", async move {
            let mut left = Vec::new();
            for (doc, writer, from) in typed {
                if !crate::forget::typing_gone(&link, doc, writer, from).await {
                    left.push((doc, writer, from));
                }
            }
            if !left.is_empty() {
                back.run(move |app| app.changed.typed.extend(left));
            }
        })
        .detach("a delete ends with the hub's answer");
    }

    /// The choice for the file PATH is done, or was made before (false), or failed: GOT.
    fn text_chosen(
        &mut self,
        path: &Path,
        doc: DocId,
        (ask, choice, keep): (Ask, Choice, bool),
        got: villa::Result<bool>,
    ) {
        if self.text_at(path) != Some(doc) {
            return;
        }
        match got {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                self.command_failed(choice.command(), &e);
                return;
            }
        }
        if choice != Choice::Mine {
            self.pastes_lost(path, doc);
        }
        match choice {
            Choice::Close => self.close_tabs_of(path),
            // it has no text that can be edited: it opens as any file of its kind
            Choice::File if ask == Ask::Text => self.read_new(path),
            Choice::File | Choice::Mine => self.looked(path, doc),
        }
        if choice == Choice::File && keep && ask != Ask::Branch {
            self.say_text_kept(path);
        }
        self.sync_chrome();
        self.all_dirty();
    }

    /// The user kept the file's text: where the other one is.
    pub(crate) fn say_text_kept(&mut self, path: &Path) {
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Info,
            title: "The file stays as it is".to_owned(),
            text: "Your text is in Kept texts.".to_owned(),
            actions: vec![Action {
                id: "file.show-kept".to_owned(),
                label: "Show it".to_owned(),
            }],
            key: Some(DedupTag(format!("kept:{}", path_text::encode(path)))),
            ..Notice::default()
        });
    }

    /// Every tab of the open windows that shows the file PATH closes.
    fn close_tabs_of(&mut self, path: &Path) {
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        let is = |t: &TabId| match snap.parts().tabs.get(t).map(|t| &t.r) {
            Some(Ref::File { path: p, .. }) => Path::new(&path_text::decode(p)) == path,
            _ => false,
        };
        let mut tabs = Vec::new();
        for (os, w) in &self.wins {
            let of = draft.groups(*w).into_iter().flat_map(|g| draft.tabs_of(g));
            tabs.extend(of.filter(is).map(|t| (*os, t)));
        }
        for (os, tab) in tabs {
            if let Err(why) = self.close_now(os, tab) {
                tracing::debug!("the tab of a changed file was not closed: {why}");
            }
        }
    }

    /// The files that ask something, each with its document, in the order of their paths.
    fn asking_files(&self) -> Vec<(PathBuf, DocId, Ask)> {
        self.open_texts()
            .into_iter()
            .filter_map(|(path, doc)| self.file_ask(doc).map(|ask| (path, doc, ask)))
            .collect()
    }

    /// The user knows of each file that asks something: a pane that shows it has the strip, and of the others one notice
    /// says so, once for each question.
    pub(crate) fn say_changed(&mut self) {
        let asks = self.asking_files();
        let snap = self.workbench.snapshot(&mut self.engine);
        let draft = snap.read();
        let groups = self.wins.values().flat_map(|w| draft.groups(*w));
        let front: Vec<PathBuf> = groups
            .filter_map(|g| self.path_of_tab(snap.parts().groups.get(&g)?.active?))
            .collect();
        let hidden: Vec<(PathBuf, DocId)> = asks
            .iter()
            .filter(|(path, ..)| !front.contains(path))
            .map(|(path, doc, _)| (path.clone(), *doc))
            .collect();
        let fresh = asks.iter().any(|(path, _, ask)| {
            !front.contains(path) && self.changed.asked.get(path) != Some(ask)
        });
        let paths: Vec<PathBuf> = hidden.iter().map(|(path, _)| path.clone()).collect();
        // the user may have closed it
        let shows = self
            .changed
            .notice
            .is_some_and(|id| self.notices.get(id).is_some());
        let other = shows && paths != self.changed.hidden;
        let stands = |(doc, ask): &(DocId, Ask)| asks.iter().any(|(_, d, a)| (d, a) == (doc, ask));
        self.changed.refused = self.changed.refused.filter(stands);
        let losing = &mut self.changed.losing;
        losing.retain(|doc, l| stands(&(*doc, l.ask)));
        self.changed.asked = asks.into_iter().map(|(path, _, ask)| (path, ask)).collect();
        self.changed.hidden = paths;
        if !fresh && !other {
            return;
        }
        let key = DedupTag("changed".to_owned());
        self.end_changed_notice();
        let strips: Vec<Strip> = hidden
            .iter()
            .map(|(path, doc)| self.strip_for(path, *doc))
            .collect();
        let (text, open) = match strips.len() {
            0 => return,
            1 => ("Your unsaved text is kept.", "Open the file"),
            _ => ("Your unsaved text in each is kept.", "Show them"),
        };
        let action = |id: &str, label: &str| Action {
            id: id.to_owned(),
            label: label.to_owned(),
        };
        self.changed.notice = Some(self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Warning,
            title: told_title(&strips),
            text: text.to_owned(),
            actions: vec![
                action("file.open-changed", open),
                action("notices.dismiss", "Later"),
            ],
            key: Some(key),
            ..Notice::default()
        }));
    }

    /// The notice of the files that no pane shows goes.
    fn end_changed_notice(&mut self) {
        self.changed.notice = None;
        self.notices.post(Notice {
            clear: true,
            key: Some(DedupTag("changed".to_owned())),
            ..Notice::default()
        });
    }

    /// `file.open-changed` in window OS: the file that asks something and that no pane shows, or the list of them.
    pub(crate) fn open_changed(&mut self, os: u64) -> villa::Result<Changed> {
        match self.changed.hidden.as_slice() {
            [] => Err(villa::Error::invalid(
                "A pane shows each file that changed on disk and is not saved.",
            )),
            [one] => {
                let one = one.clone();
                self.open_for_user(os, &one, How::Pin)?;
                Ok(self.all_dirty())
            }
            _ => {
                // the list says all that the notice did
                self.end_changed_notice();
                Ok(self.palette_open(os, crate::palette::Mode::Changed))
            }
        }
    }

    /// The rows of the list that [`App::open_changed`] opens.
    pub(crate) fn changed_rows(&self) -> Vec<Entry> {
        let root = self
            .open_projects
            .shown()
            .map(crate::project::Project::root);
        let row = |path: &PathBuf| {
            let name = name_of(path);
            let from = root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path);
            Entry {
                path: path_text::encode(path),
                icon: crate::explorer::file_icon(&name),
                name,
                dir: from
                    .parent()
                    .map_or_else(String::new, |d| d.to_string_lossy().into_owned()),
                ..Entry::default()
            }
        };
        self.changed.hidden.iter().map(row).collect()
    }
}

macro_rules! strip_command {
    ($id:literal, $title:literal, $doc:literal $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "file": $id })),
        }
    };
}

strip_command!(
    "strip.focus",
    "Go to the strip",
    "Move the keys to the first button of the strip over the text: the strip says what happened to the file. Tab goes to the next button, Esc back to the text."
);
strip_command!(
    "file.compare",
    "Compare your text with the file",
    "Show the lines that are different between your unsaved text and the file, in place of the text. The same command goes back to the text.",
    bod::Group::at(bod::Menu::File, 2, 3).short("Compare with the disk")
);
strip_command!(
    "file.keep-mine",
    "Keep your text",
    "Your unsaved text stays, and the file changes when you save. When the same lines changed in the file, your lines stay and the other lines of the file come in. Undo takes the choice back until you save."
);
strip_command!(
    "file.keep-disk",
    "Keep the text of the file",
    "The text of the file comes in place of your unsaved text, which goes to Kept texts. Of a private file no copy is kept, and you are asked first."
);
strip_command!(
    "file.close-changed",
    "Close the file that is gone",
    "Close the tabs of a file that is not there any more. Your unsaved text goes to Kept texts. Of a private file no copy is kept, and you are asked first."
);
strip_command!(
    "file.go-back",
    "Go back to the question",
    "Keep your unsaved text when the editor asks before it goes for good: the strip asks about the file again."
);
strip_command!(
    "file.look-again",
    "Look at the file again",
    "Read a file that could not be read one more time, to compare it with your unsaved text.",
    bod::Group::at(bod::Menu::File, 2, 2).short("Read again from the disk")
);
strip_command!(
    "file.open-changed",
    "Open the files that changed on disk",
    "Open the file that changed on disk while you had unsaved text in it and that no pane shows, or the list of them."
);
strip_command!(
    "file.show-kept",
    "Show kept texts",
    "List the texts that you did not save and that left their window. Enter compares one with its file, the copy key copies it.",
    bod::Group::at(bod::Menu::File, 3, 2)
);

#[cfg(test)]
mod tests {
    use super::*;
    use skra::{EventId, WriterId};

    fn conflicted(why: Conflict) -> DocState {
        DocState::Conflicted {
            why,
            since: Some(EventId {
                writer: WriterId([1; 16]),
                seq: 1,
            }),
        }
    }

    fn on(branch: &str) -> Head {
        Head {
            branch: Some(format!("refs/heads/{branch}")),
            commit: None,
        }
    }

    /// The words of the strip in the order that it shows them.
    fn words(state: &DocState, mine: Option<&Head>) -> String {
        let s = strip_of(state, "gateway.rs", mine, false);
        let all = [s.name, s.says, s.branch, s.rest, s.warns];
        let all: Vec<String> = all.into_iter().filter(|w| !w.is_empty()).collect();
        all.join(" ")
    }

    #[test]
    fn each_state_of_a_file_has_its_sentence_and_its_status() {
        let head = Some(on("fix/replies"));
        let mine = on("main");
        let hash = [0; 32];
        let unread = |why| Conflict::Unreadable { why };
        let all = [
            (
                Conflict::BranchChanged {
                    hash: Some(hash),
                    head: head.clone(),
                },
                "gateway.rs is different on fix/replies. Your unsaved text is from main.",
                "Branch changed",
            ),
            (
                Conflict::BranchChanged { hash: None, head },
                "gateway.rs is not on fix/replies. Your unsaved text is kept.",
                "Branch changed",
            ),
            (
                Conflict::DiskChanged { hash },
                "gateway.rs changed on disk. Your unsaved text is kept.",
                "Changed on disk",
            ),
            (
                Conflict::Gone,
                "gateway.rs is not on disk any more. Your unsaved text is kept.",
                "Deleted on disk",
            ),
            (
                unread(Unreadable::NotText),
                "gateway.rs changed on disk. It is not text now. Your text would replace the whole file.",
                "Changed on disk",
            ),
            (
                unread(Unreadable::TooLarge),
                "gateway.rs changed on disk. It is too large to compare. Your text would replace the whole file.",
                "Changed on disk",
            ),
            (
                unread(Unreadable::NoPermission),
                "gateway.rs changed on disk. It cannot be read (no permission).",
                "Changed on disk",
            ),
            (
                Conflict::SaveFailed {
                    kind: villa::Kind::Io,
                    why: "the disk is full".to_owned(),
                },
                "gateway.rs is not saved: the disk is full. Your text is still here.",
                "",
            ),
        ];
        for (why, says, status) in all {
            let state = conflicted(why);
            assert_eq!(words(&state, Some(&mine)), says);
            assert_eq!(status_of(&state, 0), status, "{says}");
        }
    }

    #[test]
    fn a_file_with_nothing_unsaved_and_a_save_that_met_another_text_ask_nothing() {
        let gone = DocState::Conflicted {
            why: Conflict::Gone,
            since: None,
        };
        assert_eq!(ask_of(&gone), None);
        let met = conflicted(Conflict::SaveFailed {
            kind: villa::Kind::Conflict,
            why: "the file changed".to_owned(),
        });
        assert_eq!(strip_of(&met, "a", None, false), Strip::default());
    }

    #[test]
    fn a_commit_is_named_by_its_start_and_an_unknown_head_not_at_all() {
        let commit = Head {
            branch: None,
            commit: Some("3f2a91c0d4".to_owned()),
        };
        assert_eq!(branch_words(&commit).as_deref(), Some("3f2a91c"));
        let state = conflicted(Conflict::BranchChanged {
            hash: Some([0; 32]),
            head: None,
        });
        assert_eq!(
            words(&state, None),
            "gateway.rs is different on another branch. Your unsaved text is kept."
        );
    }

    #[test]
    fn the_lines_from_the_disk_are_counted_in_the_status_bar() {
        let clean = DocState::Clean { v: None };
        assert_eq!(status_of(&clean, 0), "");
        assert_eq!(status_of(&clean, 1), "1 line changed on disk");
        assert_eq!(status_of(&clean, 4), "4 lines changed on disk");
    }

    /// With no merge of the two, "Keep mine" would lose lines of the file: the strip says so before the choice.
    #[test]
    fn a_file_that_cannot_be_merged_has_other_words() {
        let state = conflicted(Conflict::DiskChanged { hash: [0; 32] });
        let strip = strip_of(&state, "a.rs", None, true);
        assert_eq!(strip.ask, "whole");
        assert_eq!(
            strip.warns,
            "The two texts cannot be joined. Your text would replace the whole file."
        );
        assert_eq!(strip.rest, "", "one sentence says it");
        // a question that has no merge anyway stays as it is
        let gone = strip_of(&conflicted(Conflict::Gone), "a.rs", None, true);
        assert_eq!(gone.ask, "gone");
    }

    #[test]
    fn a_save_that_must_wait_for_a_choice_says_why() {
        for (ask, says) in [
            (
                Ask::Disk,
                "Not saved: the file changed. Choose in the strip above.",
            ),
            (
                Ask::Branch,
                "Not saved: the branch changed. Choose in the strip above.",
            ),
            (
                Ask::Gone,
                "Not saved: the file is gone. Choose in the strip above.",
            ),
        ] {
            assert_eq!(unsaved_words(Some(ask)), says);
        }
        assert_eq!(unsaved_words(None), "Not saved");
    }

    #[test]
    fn the_notice_names_one_file_and_counts_more() {
        let one = strip_of(
            &conflicted(Conflict::DiskChanged { hash: [0; 32] }),
            "a.rs",
            None,
            false,
        );
        assert_eq!(
            told_title(std::slice::from_ref(&one)),
            "a.rs changed on disk"
        );
        assert_eq!(told_title(&[one.clone(), one]), "2 files changed on disk");
    }
}
