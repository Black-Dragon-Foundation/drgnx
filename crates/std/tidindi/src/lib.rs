//! tidindi (*tíðindi*, tidings, news): the one list of what wants the user's attention
//! (docs/develop/standards/attention.md).
//!
//! A [`Notice`] has a level, a title, a body, actions and an optional [`DedupTag`]: posting a notice whose key is
//! already on the list updates that notice in place (and keeps its id) instead of adding another. The list keeps 200
//! notices (100 of each source) and a version that every change raises: a reader keeps a window of the list
//! ([`Notices::window`]) with its version, so an old window is a miss, never a stale list. The UI shows the window as
//! the chrome's notice list and toasts (`app/chrome/notices.luau`).

use std::sync::Mutex;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Info,
    Warning,
    Error,
}

/// How long a notice lasts (what the hub's emitters say): until it is read, while a condition holds, or for the session.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Life {
    /// Said once.
    #[default]
    Event,
    /// Kept while its condition holds; a notice with `clear` takes it away.
    Condition,
    /// Kept to the end of the session it is about.
    Session,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warning => "warning",
            Level::Error => "error",
        }
    }

    pub fn from_name(name: &str) -> Option<Level> {
        [Level::Info, Level::Warning, Level::Error]
            .into_iter()
            .find(|l| l.name() == name)
    }
}

/// What makes two postings one notice.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct DedupTag(pub String);

/// Something the user can do about a notice: a command (`id`), with a label where the editor shows a button.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: String,
    #[serde(default)]
    pub label: String,
}

/// A message for the user: the one model, in the editor's list and on the wire (the hub's `notice` event).
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    /// Who says it (`hub`, `agents`, an extension's name).
    #[serde(default)]
    pub source: String,
    pub level: Level,
    #[serde(default)]
    pub life: Life,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub text: String,
    /// The command that acts on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// More commands that act on it, each a button after the command's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// What makes it the same notice again: posting one with this key updates the one on the list in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<DedupTag>,
    /// The notice `key` is over: the editor takes it away (the other fields are not shown).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct NoticeId(pub u64);

/// How many notices the list keeps in all: past it, the oldest goes.
pub const RING: usize = 200;

/// How many notices one source keeps: past it, that source's oldest goes.
pub const PER_SOURCE: usize = 100;

/// One notice on the list: its id, the notice, and how many times it was posted (a deduplicated notice counts up).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub id: NoticeId,
    pub notice: Notice,
    pub count: u32,
}

/// A part of the list, newest first, and the version it is of.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Window {
    /// The list's [`Notices::version`] when the window was read.
    pub version: u64,
    /// How many notices the list holds in all.
    pub len: usize,
    pub entries: Vec<Entry>,
}

#[derive(Default)]
struct List {
    next: u64,
    version: u64,
    items: Vec<Entry>,
}

impl List {
    /// Keep the ring and the per-source cap, after NEW was added: the oldest of the source, then the oldest of all.
    fn trim(&mut self, source: &str) {
        while self
            .items
            .iter()
            .filter(|h| h.notice.source == source)
            .count()
            > PER_SOURCE
        {
            if let Some(i) = self.items.iter().position(|h| h.notice.source == source) {
                self.items.remove(i);
            }
        }
        while self.items.len() > RING {
            self.items.remove(0);
        }
    }
}

/// The list. Share it by reference.
#[derive(Default)]
pub struct Notices {
    list: Mutex<List>,
    /// Runs after each change of the list ([`Notices::waking`]).
    wake: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Notices {
    pub fn new() -> Notices {
        Notices::default()
    }

    /// A list that runs WAKE after each change, on the thread that made it and with no lock held: who shows the list has no
    /// other event for a notice of another thread. WAKE only wakes; the reader looks at [`Notices::version`].
    pub fn waking(wake: impl Fn() + Send + Sync + 'static) -> Notices {
        Notices {
            wake: Some(Box::new(wake)),
            ..Notices::default()
        }
    }

    fn changed(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Post N. A notice whose key is on the list already replaces that one in place: the same id, the new text, the
    /// count up by one. The list keeps [`RING`] notices, and [`PER_SOURCE`] of each source.
    ///
    /// A [`Notice::clear`] adds nothing: it takes the notice of its key off the list, and the id is that notice's. With
    /// no such notice the list does not change, and the id is one that no notice has.
    pub fn post(&self, n: Notice) -> NoticeId {
        let (id, changed) = self.put(n);
        if changed {
            self.changed();
        }
        id
    }

    /// [`Notices::post`] on the list: the id, and whether the list changed.
    fn put(&self, n: Notice) -> (NoticeId, bool) {
        let mut l = saman::lock(&self.list);
        if n.clear {
            let held = n.key.as_ref().and_then(|key| {
                l.items
                    .iter()
                    .position(|h| h.notice.key.as_ref() == Some(key))
            });
            if let Some(i) = held {
                l.version += 1;
                return (l.items.remove(i).id, true);
            }
            l.next += 1;
            return (NoticeId(l.next), false);
        }
        l.version += 1;
        if let Some(key) = &n.key
            && let Some(h) = l
                .items
                .iter_mut()
                .find(|h| h.notice.key.as_ref() == Some(key))
        {
            h.notice = n;
            h.count += 1;
            return (h.id, true);
        }
        l.next += 1;
        let id = NoticeId(l.next);
        let source = n.source.clone();
        l.items.push(Entry {
            id,
            notice: n,
            count: 1,
        });
        l.trim(&source);
        (id, true)
    }

    pub fn dismiss(&self, id: NoticeId) -> villa::Result<()> {
        let mut l = saman::lock(&self.list);
        let before = l.items.len();
        l.items.retain(|h| h.id != id);
        if l.items.len() == before {
            return Err(villa::Error::not_found("That notice is gone already."));
        }
        l.version += 1;
        drop(l);
        self.changed();
        Ok(())
    }

    /// The list's version: it goes up with every [`Notices::post`] and [`Notices::dismiss`] that changed the list.
    /// A reader that keeps a view of the list keeps the version too: an older version is a miss, never a stale list.
    pub fn version(&self) -> u64 {
        saman::lock(&self.list).version
    }

    /// The N newest notices from the one that is FROM places from the newest (0: the newest), with the version they
    /// are of.
    pub fn window(&self, from: usize, n: usize) -> Window {
        let l = saman::lock(&self.list);
        Window {
            version: l.version,
            len: l.items.len(),
            entries: l.items.iter().rev().skip(from).take(n).cloned().collect(),
        }
    }

    pub fn get(&self, id: NoticeId) -> Option<Notice> {
        saman::lock(&self.list)
            .items
            .iter()
            .find(|h| h.id == id)
            .map(|h| h.notice.clone())
    }

    pub fn len(&self) -> usize {
        saman::lock(&self.list).items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Entry {
    /// The notice as a line: `level: title (×N): text`. It is what search, copy and a screen reader read.
    pub fn line(&self) -> String {
        let mut s = format!("{}: ", self.notice.level.name());
        s.push_str(&self.notice.title);
        if self.count > 1 {
            s.push_str(&format!(" (\u{d7}{})", self.count));
        }
        if !self.notice.text.is_empty() {
            s.push_str(": ");
            s.push_str(&self.notice.text);
        }
        s
    }
}
