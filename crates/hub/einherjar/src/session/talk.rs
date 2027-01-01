//! A session's conversation as the Agents panel reads it (docs/develop/agents-panel.md): its entries folded into blocks
//! ([`Folder`]), a page at a time, from the running process or from the saved file. While a view holds a running
//! session, its process keeps the fold and tells each change in the event `agent-talk`; while a view holds a saved one,
//! the hub keeps the fold of the file ([`SavedTalks`]). Nothing is kept for a session that no view holds.
//!
//! test-pattern: table (entries, and the blocks, pages and limits of their fold)

use super::Session;
use super::blocks::{Block, Folder, Meta, StepRef};
use crate::agents_list::{redact, row_option, transcripts};
use crate::dispatch::Caller;
use crate::host::Host;
use crate::transcript::{Stamp, Store};
use runstav::methods::agent_rows::{RowQueued, RowRequest};
use runstav::methods::agent_talk::{
    AgentTalk, BlockBody, BlockParams, HolderParams, Inside, InsideDiff, InsideStep, OpenParams,
    PageParams, Talk, TalkBlock, TalkSource, TalkTail,
};
use runstav::methods::agents::{Entry, EntryType};
use runstav::wire::Error;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use stofn::errors::{internal, invalid_at as invalid};

/// The blocks of an `open` that names no number, and of a view whose epoch is old.
const OPEN_BLOCKS: usize = 100;
/// The most blocks of one page or event.
const PAGE_BLOCKS: usize = 200;
/// The most bytes of the blocks of one page or event.
const PAGE_BYTES: usize = 1 << 20;
/// The most of one text in a block.
const TEXT_MOST: usize = 64 * 1024;
/// The most of one side of a comparison.
const DIFF_MOST: usize = 256 * 1024;
/// The most steps and comparisons of one block's inside.
const INSIDE_MOST: usize = 1000;
/// The most file names of a run of reads, and the most bytes of one.
const NAMES_MOST: usize = 3;
const NAME_MOST: usize = 256;

/// The fold of a running session that a view holds.
pub(super) struct Live {
    folder: Folder,
    epoch: u64,
    seq: u64,
    tail: TalkTail,
}

/// Which blocks are asked for.
#[derive(Clone, Copy)]
enum Want {
    Last(usize),
    Before(u64, usize),
    After(u64, usize),
}

/// What a page holds of a fold.
struct Page {
    blocks: Vec<TalkBlock>,
    earlier: bool,
    later: bool,
}

fn cut_text(text: &str, most: usize) -> (String, bool) {
    if text.len() <= most {
        return (text.to_owned(), false);
    }
    let mut at = most;
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    (text[..at].to_owned(), true)
}

fn word<'e>(e: Option<&'e Entry>, key: &str) -> &'e str {
    e.and_then(|e| e.rest.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn is_private(e: Option<&Entry>) -> bool {
    e.and_then(|e| e.rest.get("private"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The rules of the project that allowed the step of E, in words.
fn ruled_of(e: Option<&Entry>) -> Vec<String> {
    e.and_then(|e| e.rest.get("ruled"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(16)
        .map(|name| cut_text(name, TEXT_MOST).0)
        .collect()
}

/// How long the step of E took.
fn secs_of(e: Option<&Entry>) -> u32 {
    e.and_then(|e| e.rest.get("secs"))
        .and_then(Value::as_f64)
        .map_or(0, |s| s.round() as u32)
}

/// The names of the last files that STEPS read, the newest last.
fn names_of(steps: &[StepRef], entries: &[Entry]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for e in steps.iter().rev().filter_map(|s| entries.get(s.entry)) {
        if names.len() == NAMES_MOST {
            break;
        }
        if word(Some(e), "kind") != "read" {
            continue;
        }
        let path = e.rest.get("locations").and_then(|l| l.pointer("/0/path"));
        let name = path
            .and_then(Value::as_str)
            .and_then(|p| p.rsplit('/').find(|n| !n.is_empty()))
            .map(|n| cut_text(n, NAME_MOST).0);
        if let Some(name) = name.filter(|n| !names.contains(n)) {
            names.push(name);
        }
    }
    names.reverse();
    names
}

/// Block K of FOLDER as the wire says it.
fn wire_block(folder: &Folder, entries: &[Entry], k: usize) -> TalkBlock {
    let body = match &folder.blocks[k] {
        Block::You { text } => {
            let (text, more) = cut_text(text, TEXT_MOST);
            BlockBody::You { text, more }
        }
        Block::Explored {
            reads,
            searches,
            secs,
            steps,
        } => BlockBody::Explored {
            reads: *reads,
            searches: *searches,
            secs: secs.round() as u32,
            names: names_of(steps, entries),
            status: word(steps.last().and_then(|s| entries.get(s.entry)), "status").to_owned(),
        },
        Block::Markdown { entry } => {
            let (text, more) = cut_text(word(entries.get(*entry), "text"), TEXT_MOST);
            BlockBody::Text { text, more }
        }
        Block::Finding {
            conclusion, text, ..
        } => BlockBody::Finding {
            conclusion: conclusion.clone(),
            text: cut_text(text, TEXT_MOST).0,
        },
        Block::Edit {
            path, plus, minus, ..
        } => {
            let e = folder.starts().get(k).and_then(|&i| entries.get(i));
            BlockBody::Edit {
                path: path.clone(),
                plus: *plus,
                minus: *minus,
                secs: secs_of(e),
                status: word(e, "status").to_owned(),
                ruled: ruled_of(e),
            }
        }
        Block::Step { step, kind, title } => {
            let e = entries.get(step.entry);
            BlockBody::Step {
                title: cut_text(title, TEXT_MOST).0,
                tool: kind.clone(),
                status: word(e, "status").to_owned(),
                private: is_private(e),
                secs: secs_of(e),
                ruled: ruled_of(e),
            }
        }
        Block::Answered {
            title,
            answer,
            by,
            named,
        } => BlockBody::Answered {
            title: cut_text(title, TEXT_MOST).0,
            answer: answer.clone(),
            by: by.clone(),
            named: named
                .iter()
                .take(16)
                .map(|name| cut_text(name, TEXT_MOST).0)
                .collect(),
        },
        Block::Subagent { title, blocks, .. } => BlockBody::Subagent {
            title: cut_text(title, TEXT_MOST).0,
            steps: u32::try_from(blocks.len()).unwrap_or(u32::MAX),
        },
        Block::Notice { text, error } => BlockBody::Notice {
            text: cut_text(text, TEXT_MOST).0,
            error: *error,
        },
        Block::Cut { at } => BlockBody::Cut { at: *at },
        // a fold holds none of the lines that follow a conversation: they are the tail's
        Block::Lost | Block::Ask { .. } | Block::Live { .. } | Block::Queued { .. } => {
            BlockBody::Lost
        }
    };
    TalkBlock {
        id: folder.starts().get(k).copied().unwrap_or(0) as u64,
        body,
    }
}

/// The blocks FROM..TO of FOLDER, at most LIMIT of them and [`PAGE_BYTES`], cut at a whole block: the last of them
/// when BACK, else the first. With them, the range that they are.
fn cut(
    folder: &Folder,
    entries: &[Entry],
    from: usize,
    to: usize,
    limit: usize,
    back: bool,
) -> (Vec<TalkBlock>, usize, usize) {
    let limit = limit.clamp(1, PAGE_BLOCKS);
    let mut blocks = Vec::new();
    let mut bytes = 0;
    while blocks.len() < limit && from + blocks.len() < to {
        let k = if back {
            to - 1 - blocks.len()
        } else {
            from + blocks.len()
        };
        let block = wire_block(folder, entries, k);
        bytes += serde_json::to_string(&block).map_or(0, |s| s.len());
        if bytes > PAGE_BYTES && !blocks.is_empty() {
            break;
        }
        blocks.push(block);
    }
    let n = blocks.len();
    if back {
        blocks.reverse();
        (blocks, to - n, to)
    } else {
        (blocks, from, from + n)
    }
}

fn page_of(folder: &Folder, entries: &[Entry], want: Want) -> Page {
    let len = folder.blocks.len();
    let starts = folder.starts();
    let (from, to, limit, back) = match want {
        Want::Last(n) => (0, len, n, true),
        Want::Before(id, n) => (0, starts.partition_point(|&s| (s as u64) < id), n, true),
        Want::After(id, n) => (starts.partition_point(|&s| s as u64 <= id), len, n, false),
    };
    let (blocks, first, end) = cut(folder, entries, from, to, limit, back);
    Page {
        blocks,
        earlier: first > 0,
        later: end < len,
    }
}

fn inside_step(entries: &[Entry], at: &StepRef) -> InsideStep {
    let e = entries.get(at.entry);
    InsideStep {
        entry: at.entry as u64,
        title: cut_text(word(e, "title"), TEXT_MOST).0,
        tool: word(e, "kind").to_owned(),
        status: word(e, "status").to_owned(),
        private: is_private(e),
    }
}

fn steps_of(blocks: &[Block], entries: &[Entry], out: &mut Vec<InsideStep>) {
    for b in blocks {
        match b {
            Block::Explored { steps, .. } => {
                out.extend(steps.iter().map(|s| inside_step(entries, s)));
            }
            Block::Step { step, .. } => out.push(inside_step(entries, step)),
            Block::Subagent { blocks, .. } => steps_of(blocks, entries, out),
            _ => {}
        }
    }
}

/// What is inside block ID of FOLDER; none when no block has that id.
fn inside(folder: &Folder, entries: &[Entry], id: u64) -> Option<Inside> {
    let k = folder
        .starts()
        .binary_search(&usize::try_from(id).ok()?)
        .ok()?;
    let entry = entries.get(usize::try_from(id).ok()?);
    let mut out = Inside::default();
    match &folder.blocks[k] {
        b @ (Block::Explored { .. } | Block::Subagent { .. }) => {
            steps_of(std::slice::from_ref(b), entries, &mut out.steps);
        }
        Block::Step { step, .. } => {
            out.steps.push(inside_step(entries, step));
            let call = word(entries.get(step.entry), "id");
            out.output = (!call.is_empty()).then(|| call.to_owned());
        }
        Block::Edit { .. } => {
            let items = entry
                .and_then(|e| e.rest.get("content"))
                .and_then(Value::as_array);
            for d in items.into_iter().flatten() {
                if d.get("type").and_then(Value::as_str) != Some("diff") {
                    continue;
                }
                let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("");
                let (old, more_old) = cut_text(s("oldText"), DIFF_MOST);
                let (new, more_new) = cut_text(s("newText"), DIFF_MOST);
                out.diffs.push(InsideDiff {
                    path: s("path").to_owned(),
                    old,
                    new,
                    more: more_old || more_new,
                });
            }
        }
        Block::You { text } => out.text = Some(text.clone()),
        Block::Markdown { entry: i } => {
            out.text = Some(word(entries.get(*i), "text").to_owned());
        }
        _ => {}
    }
    out.steps.truncate(INSIDE_MOST);
    out.diffs.truncate(INSIDE_MOST);
    Some(out)
}

impl Session {
    /// What stands below the last block: what waits on the user, what the turn does now and the queue.
    /// What the conversation had in its terminal before it went on here, written once, before its first message: each
    /// entry marked `before`, then the line that says so, with when it went on. A program that replayed the
    /// conversation when it loaded it has those entries already: only the line is added.
    pub(crate) fn earlier(self: &std::sync::Arc<Self>, earlier: Vec<Entry>, left_out: bool) {
        {
            let mut st = super::plock(&self.state);
            let replayed = st
                .entries
                .iter()
                .any(|e| matches!(e.kind, EntryType::User | EntryType::Agent));
            let line = Entry {
                kind: EntryType::Notice,
                rest: [
                    ("text".to_owned(), "From a terminal. It goes on here".into()),
                    ("at".to_owned(), (super::now_ms() as f64 / 1000.0).into()),
                ]
                .into_iter()
                .collect(),
            };
            let earlier = earlier.into_iter().filter(|_| !replayed).map(|mut e| {
                e.rest.insert("before".into(), true.into());
                e
            });
            let lost = left_out.then(|| Entry {
                kind: EntryType::Notice,
                rest: [(
                    "text".to_owned(),
                    "Old subagents cannot be woken here: their files are too large to copy.".into(),
                )]
                .into_iter()
                .collect(),
            });
            for e in earlier.chain([line]).chain(lost) {
                st.entries.push(e);
                let i = st.entries.len() - 1;
                st.touch(i);
            }
        }
        self.flush_transcript();
        self.changed();
    }

    fn talk_tail(&self) -> TalkTail {
        let facts = self.row_facts();
        let queue = self
            .cell
            .now()
            .0
            .queue
            .items()
            .map(|q| RowQueued {
                item: q.id,
                text: redact(&q.text),
            })
            .collect();
        TalkTail {
            requests: facts
                .requests
                .iter()
                .map(|r| RowRequest {
                    id: r.id.clone(),
                    title: redact(&r.title),
                    kind: r.kind.clone(),
                    detail: (!r.paths.is_empty()).then(|| redact(&r.paths.join(", "))),
                    // the card reads the row of the list, which keeps a private file's text back
                    change: Vec::new(),
                    note: None,
                    unshown: Vec::new(),
                    outside_sandbox: None,
                    options: r.options.iter().filter_map(row_option).collect(),
                })
                .collect(),
            live: facts.doing.as_ref().map(|(title, _)| redact(title)),
            queue,
        }
    }

    /// The fold of this process, made when no view held it before or when its entries were cut back.
    fn talk_live<'a>(
        &self,
        talk: &'a mut Option<Box<Live>>,
        entries: &[Entry],
        tail: &TalkTail,
    ) -> (&'a mut Live, bool) {
        let made = talk
            .as_ref()
            .is_none_or(|t| entries.len() < t.folder.folded());
        if made {
            *talk = None;
        }
        let live = talk.get_or_insert_with(|| {
            Box::new(Live {
                folder: Folder::of(entries, &Meta::default()),
                epoch: self.editors.next_epoch(),
                seq: 0,
                tail: tail.clone(),
            })
        });
        (live, made)
    }

    /// The fold, its entries all folded, handed to F.
    fn talk_with<R>(&self, f: impl FnOnce(&Live, &[Entry], TalkTail) -> R) -> R {
        let tail = self.talk_tail();
        let mut st = super::plock(&self.state);
        let super::State { talk, entries, .. } = &mut *st;
        let (live, _) = self.talk_live(talk, entries, &tail);
        // the entries that no event has told yet: the next event tells them again, with what changed before them
        if live.folder.folded() < entries.len() {
            live.folder
                .update(entries, live.folder.folded(), &Meta::default());
        }
        f(live, entries, tail)
    }

    fn talk_page(&self, epoch: Option<u64>, want: Want) -> Talk {
        self.talk_with(|live, entries, tail| {
            let want = if epoch.is_some_and(|e| e != live.epoch) {
                Want::Last(OPEN_BLOCKS)
            } else {
                want
            };
            let page = page_of(&live.folder, entries, want);
            Talk {
                source: TalkSource::Live,
                epoch: live.epoch,
                seq: live.seq,
                blocks: page.blocks,
                earlier: page.earlier,
                later: page.later,
                tail,
            }
        })
    }

    /// The event `agent-talk` for what changed: CHANGED is the first entry that did (none: only the tail can have).
    /// With no view, the fold goes.
    pub(super) fn talk_emit(&self, changed: Option<usize>) {
        let conns = self.editors.holding(&self.id);
        if conns.is_empty() {
            super::plock(&self.state).talk = None;
            return;
        }
        let tail = self.talk_tail();
        let event = {
            let mut st = super::plock(&self.state);
            let super::State { talk, entries, .. } = &mut *st;
            let (live, made) = self.talk_live(talk, entries, &tail);
            let mut event = AgentTalk {
                session: self.id.clone(),
                epoch: live.epoch,
                seq: 0,
                from: None,
                blocks: Vec::new(),
                tail: None,
                reset: made,
            };
            if !made {
                if let Some(first) = changed {
                    let patch = live.folder.update(entries, first, &Meta::default());
                    let len = live.folder.blocks.len();
                    if patch.from < len {
                        let (blocks, _, end) =
                            cut(&live.folder, entries, patch.from, len, PAGE_BLOCKS, false);
                        if end < len {
                            event.reset = true;
                        } else {
                            event.from = blocks.first().map(|b| b.id);
                            event.blocks = blocks;
                        }
                    }
                }
                if live.tail != tail {
                    live.tail = tail.clone();
                    event.tail = Some(tail);
                }
            }
            if !event.reset && event.blocks.is_empty() && event.tail.is_none() {
                return;
            }
            live.seq += 1;
            event.seq = live.seq;
            event
        };
        let data = json!(event);
        for conn in conns {
            self.editors.send_to(conn, "agent-talk", data.clone());
        }
    }
}

/// The process of session SID left it: each view reads the conversation from where it is now.
pub(super) fn ended(editors: &kall::editors::Editors, sid: &str) {
    let conns = editors.holding(sid);
    let data = json!(AgentTalk {
        session: sid.to_owned(),
        epoch: 0,
        seq: 0,
        from: None,
        blocks: Vec::new(),
        tail: None,
        reset: true,
    });
    for conn in conns {
        editors.send_to(conn, "agent-talk", data.clone());
    }
}

/// A saved conversation, folded, with the file that it was read from. Its entries have only what a block or its inside
/// still reads of them.
pub(crate) struct Saved {
    stamp: Stamp,
    folder: Folder,
    entries: Vec<Entry>,
}

impl Saved {
    /// ENTRIES of a file that was STAMP when the read began, each as [`read_of`] leaves it.
    fn of(stamp: Stamp, mut entries: Vec<Entry>) -> Saved {
        let folder = Folder::of(&entries, &Meta::default());
        for e in &mut entries {
            // the fold has them
            if e.kind == EntryType::User {
                e.rest.remove("text");
            }
            e.rest.remove("rawInput");
        }
        entries.shrink_to_fit();
        Saved {
            stamp,
            folder,
            entries,
        }
    }
}

/// E without what no block shows: the output of a step (`agents/tool-output` reads that) and the text of a thought.
fn read_of(mut e: Entry) -> Entry {
    match e.kind {
        EntryType::Tool => {
            for key in ["rawOutput", "meta", "_meta"] {
                e.rest.remove(key);
            }
            match e.rest.get_mut("content") {
                Some(Value::Array(items)) => items.retain(|i| i["type"] == "diff"),
                _ => {
                    e.rest.remove("content");
                }
            }
        }
        EntryType::Thought => {
            e.rest.remove("text");
        }
        _ => {}
    }
    e
}

/// The saved conversations that a view holds: a page, a block and a second view read the fold, not the whole file
/// again. Each use looks whether the file is still the one that was read.
#[derive(Default)]
pub(crate) struct SavedTalks(Mutex<BTreeMap<String, Arc<Saved>>>);

impl SavedTalks {
    fn get(&self, sid: &str) -> Option<Arc<Saved>> {
        saman::lock(&self.0).get(sid).cloned()
    }

    fn drop_one(&self, sid: &str) {
        saman::lock(&self.0).remove(sid);
    }

    /// What no view of EDITORS holds goes.
    pub(crate) fn keep_held(&self, editors: &kall::editors::Editors) {
        saman::lock(&self.0).retain(|sid, _| !editors.holding(sid).is_empty());
    }
}

/// The saved conversation of a session with no process.
enum Stored {
    Gone,
    Unreadable(String),
    Read(Arc<Saved>),
}

/// SID's conversation in STORE: KEPT while it is what the file holds, else read now.
fn read_saved(
    b: &saman::Blocking,
    store: &Store,
    sid: &str,
    kept: Option<Arc<Saved>>,
) -> std::io::Result<Stored> {
    // before the text: what is written while it is read makes the next look read it again
    let Some(stamp) = store.stamp(b, sid)? else {
        return Ok(Stored::Gone);
    };
    if let Some(kept) = kept.filter(|k| k.stamp == stamp) {
        return Ok(Stored::Read(kept));
    }
    Ok(match store.try_read_as(b, sid, read_of)? {
        None => Stored::Gone,
        Some(entries) => Stored::Read(Arc::new(Saved::of(stamp, entries))),
    })
}

/// The past session ID of the CLI P: KEPT while it is what the file holds, else read now.
async fn read_past(
    f: &dyn Host,
    (p, id): (crate::past::Provider, String),
    kept: Option<Arc<Saved>>,
) -> Result<Stored, Error> {
    let (file, cwd) = crate::past::talk_file(f, p, id).await?;
    let at = file.clone();
    let stamp = crate::clock::blocking(move |b| Stamp::of(b, &at))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let Some(stamp) = stamp else {
        return Ok(Stored::Gone);
    };
    if let Some(kept) = kept.filter(|k| k.stamp == stamp) {
        return Ok(Stored::Read(kept));
    }
    let entries = crate::past::talk_entries(f, p, file, cwd).await?;
    let made = crate::clock::blocking(move |_| {
        let entries = entries.into_iter().map(read_of).collect();
        Saved::of(stamp, entries)
    });
    Ok(Stored::Read(Arc::new(made.await.map_err(internal)?)))
}

async fn stored(f: &dyn Host, sid: &str) -> Result<Stored, Error> {
    let saved = &f.agent_hub().list.saved;
    let kept = saved.get(sid);
    let read = match crate::past::named(sid) {
        Some(past) => read_past(f, past, kept)
            .await
            .unwrap_or_else(|e| Stored::Unreadable(e.message)),
        None => {
            let (store, id) = (transcripts(f)?, sid.to_owned());
            crate::clock::blocking(move |b| {
                read_saved(b, &store, &id, kept)
                    .unwrap_or_else(|e| Stored::Unreadable(e.to_string()))
            })
            .await
            .map_err(internal)?
        }
    };
    match &read {
        Stored::Read(s) => {
            saman::lock(&saved.0).insert(sid.to_owned(), s.clone());
        }
        _ => saved.drop_one(sid),
    }
    // also for a view that closed while the file was read
    saved.keep_held(f.editors());
    Ok(read)
}

/// The queue that a session with no process keeps.
fn stored_tail(f: &dyn Host, sid: &str) -> TalkTail {
    let queue = f
        .agent_hub()
        .find_cell(sid)
        .ok()
        .map(|c| {
            c.now()
                .0
                .queue
                .items()
                .map(|q| RowQueued {
                    item: q.id,
                    text: redact(&q.text),
                })
                .collect()
        })
        .unwrap_or_default();
    TalkTail {
        queue,
        ..TalkTail::default()
    }
}

fn process(f: &dyn Host, sid: &str) -> Option<std::sync::Arc<Session>> {
    f.agent_hub().find_cell(sid).ok().and_then(|c| c.process())
}

async fn talk(f: &dyn Host, sid: &str, epoch: Option<u64>, want: Want) -> Result<Talk, Error> {
    if let Some(s) = process(f, sid) {
        f.agent_hub().list.saved.drop_one(sid);
        return Ok(s.talk_page(epoch, want));
    }
    let want = if epoch.is_some_and(|e| e != 0) {
        Want::Last(OPEN_BLOCKS)
    } else {
        want
    };
    let (source, page) = match stored(f, sid).await? {
        Stored::Read(s) => (
            TalkSource::Stored,
            Some(page_of(&s.folder, &s.entries, want)),
        ),
        Stored::Gone => (TalkSource::Gone, None),
        Stored::Unreadable(why) => (TalkSource::Unreadable { why }, None),
    };
    let page = page.unwrap_or(Page {
        blocks: Vec::new(),
        earlier: false,
        later: false,
    });
    Ok(Talk {
        source,
        epoch: 0,
        seq: 0,
        blocks: page.blocks,
        earlier: page.earlier,
        later: page.later,
        tail: stored_tail(f, sid),
    })
}

/// `agents/talk/open`.
pub async fn talk_open(f: &dyn Host, c: &Caller, p: OpenParams) -> Result<Talk, Error> {
    let sid = p.session.as_str();
    crate::past::may_read(c, sid)?;
    // held before it is read: what changes while it is read comes as an event
    f.editors().hold(c.conn_id, p.holder.as_str(), sid);
    let last = p.last.map_or(OPEN_BLOCKS, |n| n as usize);
    talk(f, sid, None, Want::Last(last)).await
}

/// `agents/talk/page`.
pub async fn talk_page(f: &dyn Host, c: &Caller, p: PageParams) -> Result<Talk, Error> {
    crate::past::may_read(c, p.session.as_str())?;
    let limit = p.limit.map_or(PAGE_BLOCKS, |n| n as usize);
    let want = match (p.before, p.after) {
        (Some(id), None) => Want::Before(id, limit),
        (None, Some(id)) => Want::After(id, limit),
        _ => return Err(invalid("before", "one of before and after")),
    };
    talk(f, p.session.as_str(), Some(p.epoch), want).await
}

/// `agents/talk/block`.
pub async fn talk_block(f: &dyn Host, c: &Caller, p: BlockParams) -> Result<Inside, Error> {
    let sid = p.session.as_str();
    crate::past::may_read(c, sid)?;
    let gone = || invalid("block", "a block of this conversation, in its epoch");
    if let Some(s) = process(f, sid) {
        return s
            .talk_with(|live, entries, _| {
                (live.epoch == p.epoch)
                    .then(|| inside(&live.folder, entries, p.block))
                    .flatten()
            })
            .ok_or_else(gone);
    }
    match stored(f, sid).await? {
        Stored::Read(s) if p.epoch == 0 => inside(&s.folder, &s.entries, p.block).ok_or_else(gone),
        _ => Err(gone()),
    }
}

/// `agents/talk/close`.
pub fn talk_close(f: &dyn Host, c: &Caller, p: HolderParams) -> Result<bool, Error> {
    let held = f.editors().close_view(c.conn_id, p.holder.as_str());
    f.agent_hub().list.views_ended(f.editors());
    Ok(held)
}

/// `agents/talk/focus`.
pub fn talk_focus(f: &dyn Host, c: &Caller, p: HolderParams) -> Result<bool, Error> {
    Ok(f.editors().focus_view(c.conn_id, p.holder.as_str()))
}

#[cfg(test)]
mod tests;
