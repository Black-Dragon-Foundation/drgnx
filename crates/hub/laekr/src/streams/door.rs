//! The deny list at the stream methods that an agent may call. A stream holds the text of the user's files, so an agent gets
//! of a document what it would get of the file: nothing, while the list keeps one of the paths out that the document had.
//! Nothing too of a document whose text holds a secret ([`stig::secret::content`]), whatever its name.
//! The user's own editor has its whole view, and is not asked about here.
//!
//! A stream knows its files by their paths below a project, and a trunk by the name of its branch only, so two projects on
//! one branch name write in one trunk, also in one document when their files have the same path. So each writer of a
//! document's text must prove its folder ([`Source`]), and the document is judged by its paths in each of these folders.
//! With one writer that proves none, nobody knows whose file the text is: it is kept out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use runstav::registry::Class;
use runstav::wire::{Error, ErrorCode};
use skra::{DocId, Event, EventId, Op, StreamId, Version, WriterId};
use spor::{Store, WriterKind, WriterSpec};
use stofn::caller::Caller;

use super::Service;
use super::journals::files_in;
use crate::host::Host;

/// Whether what the call of C gets is asked of the deny list: all but the user's own editor.
pub(super) fn asks(c: &Caller) -> bool {
    c.sid.is_some() || c.class != Class::User
}

/// The `machine` of the user's editor in the registry of writers.
pub(super) const EDITOR: &str = "editor";

/// Which folder a writer of a document's text wrote it from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    /// This one: the worktree of an overlay's own event, or the one that the writer names ([`folder_of`]).
    Folder(PathBuf),
    /// An editor, in this file: its journal says so ([`skra::Journal::file_of`]).
    File(PathBuf),
    /// Nobody knows.
    Unknown,
}

/// The writer of the outside tool TOOL for the files of the checkout ROOT: its spec names the folder, so the text that it
/// writes is known as one of a file there.
pub(crate) fn tool_writer(st: &mut Store, tool: &str, root: &Path) -> villa::Result<WriterId> {
    st.writer(WriterSpec {
        kind: WriterKind::Outside,
        name: format!("outside:{tool}"),
        machine: root.to_string_lossy().into_owned(),
    })
}

/// Where a writer of SPEC writes from, as far as the spec says it. None: it writes no text that the document did not have
/// (the hub's own writer, whose replacements and conflicts are made of the document's texts).
fn from_spec(spec: Option<WriterSpec>) -> Option<Source> {
    if spec.as_ref().is_some_and(|w| w.kind == WriterKind::Hub) {
        return None;
    }
    let folder = spec.as_ref().and_then(folder_of);
    Some(folder.map_or(Source::Unknown, Source::Folder))
}

/// The folder that the writer of SPEC wrote from, when it named one at the write: a tool ([`tool_writer`]) or an agent session
/// ([`super::edit::Agent::root`]). Where a session works now says nothing of what it wrote before.
pub(super) fn folder_of(spec: &WriterSpec) -> Option<PathBuf> {
    let names = matches!(spec.kind, WriterKind::Agent | WriterKind::Outside);
    Some(PathBuf::from(&spec.machine)).filter(|at| names && at.is_absolute())
}

/// Whether SPEC is the user's editor. It is one writer for all projects, so its files are read from the journals.
fn is_editor(spec: Option<&WriterSpec>) -> bool {
    spec.is_some_and(|w| w.kind == WriterKind::Person && w.machine == EDITOR)
}

/// One document of a stream.
#[derive(Default)]
struct Doc {
    /// Every path that it had.
    paths: BTreeSet<PathBuf>,
    /// Where its text was written from.
    from: BTreeSet<Source>,
}

/// The documents of a stream, and where its files can be, read in one go with what the caller is to get of them.
pub(super) struct Names {
    branch: Option<String>,
    worktrees: Vec<PathBuf>,
    docs: BTreeMap<DocId, Doc>,
    /// The documents that each event says something of.
    of: BTreeMap<EventId, BTreeSet<DocId>>,
    /// The documents whose text holds a secret, now or in an event of theirs: of those that [`Judge`] names.
    secret: BTreeSet<DocId>,
}

/// How many events gave a document text, and the last of them.
type DocVersion = (usize, EventId);

/// What the content rule said of each document of each stream, for the version of it that was read. A document that has
/// other events is judged again, so an entry is never a wrong answer. (A text that is zeroed in place keeps its events
/// and stays kept out: the side that shows less.)
pub(super) type Secrets = Mutex<BTreeMap<(StreamId, DocId), (DocVersion, bool)>>;

/// Which documents of a stream the content rule is asked about: the work and the memory of a text are spent only on
/// what the call can give.
pub(super) enum Judge<'a> {
    /// The document at the path that the call names: the others are not given.
    At(&'a Path),
    /// Each document, from what was said of the same version of it before.
    All(&'a Secrets),
}

/// The documents of S, of those that JUDGE names, whose text holds a secret. EVENTS are the stream's, LIVE its paths.
fn secret_docs(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    events: &[Event],
    live: &BTreeMap<PathBuf, DocId>,
    judge: Judge<'_>,
) -> BTreeSet<DocId> {
    let mut versions: BTreeMap<DocId, DocVersion> = BTreeMap::new();
    for ev in events {
        if let Op::Insert { doc, .. } | Op::Delete { doc, .. } = &ev.op {
            let v = versions.entry(*doc).or_insert((0, ev.id));
            *v = (v.0 + 1, ev.id);
        }
    }
    let (docs, cache): (BTreeSet<DocId>, _) = match judge {
        Judge::At(path) => (live.get(path).into_iter().copied().collect(), None),
        Judge::All(cache) => (
            versions.keys().chain(live.values()).copied().collect(),
            Some(cache),
        ),
    };
    let mut secret = BTreeSet::new();
    let mut unsaid = BTreeSet::new();
    for doc in docs {
        // a document with no event (its text is in a snapshot) has no version: it is judged each time
        let said = cache.zip(versions.get(&doc)).and_then(|(cache, version)| {
            let cache = saman::lock(cache);
            let (of, said) = cache.get(&(s, doc))?;
            (of == version).then_some(*said)
        });
        match said {
            Some(true) => {
                secret.insert(doc);
            }
            Some(false) => {}
            None => {
                unsaid.insert(doc);
            }
        }
    }
    for ev in events {
        if let Op::Insert { doc, text, .. } | Op::Delete { doc, text, .. } = &ev.op
            && unsaid.contains(doc)
            && stig::secret::content(text.as_bytes())
        {
            secret.insert(*doc);
        }
    }
    // a secret that was typed key by key is in the whole text only
    for (path, doc) in live {
        // a document with no text to give has nothing to leave out
        if unsaid.contains(doc)
            && !secret.contains(doc)
            && let Ok(Some(text)) = st.text(b, s, path)
            && stig::secret::content(&text)
        {
            secret.insert(*doc);
        }
    }
    if let Some(cache) = cache {
        let mut cache = saman::lock(cache);
        for doc in unsaid {
            if let Some(version) = versions.get(&doc) {
                cache.insert((s, doc), (*version, secret.contains(&doc)));
            }
        }
    }
    secret
}

impl Names {
    /// The names of the documents of S. JOURNALS is the folder of the editor's journals.
    pub(super) fn read(
        b: &saman::Blocking,
        st: &mut Store,
        s: StreamId,
        journals: &Path,
        judge: Judge<'_>,
    ) -> villa::Result<Names> {
        let parent = st.stream(s)?.parent;
        let mut trunk = st.stream(s)?;
        while let Some(parent) = trunk.parent {
            trunk = st.stream(parent)?;
        }
        let worktrees: Vec<PathBuf> = st
            .overlays_live()?
            .into_iter()
            .filter(|(_, _, stream)| *stream == s)
            .map(|(_, worktree, _)| PathBuf::from(worktree))
            .collect();
        let events = st.events(b, s, None, &Version::default())?;
        // what an overlay's fork has from its parent was not written in the overlay's worktree
        let inherited: BTreeSet<EventId> = match parent {
            Some(parent) if !worktrees.is_empty() => {
                let had = st.events(b, parent, None, &Version::default())?;
                had.iter().map(|e| e.id).collect()
            }
            _ => BTreeSet::new(),
        };
        let live = st.paths(b, s)?;
        let secret = secret_docs(b, st, s, &events, &live, judge);
        let mut specs: BTreeMap<WriterId, Option<WriterSpec>> = BTreeMap::new();
        for ev in &events {
            let of = ev.id.writer;
            specs.entry(of).or_insert_with(|| st.writer_of(of));
        }
        let typed = if specs.values().any(|spec| is_editor(spec.as_ref())) {
            typed_files(b, st, journals)?
        } else {
            BTreeMap::new()
        };
        let (docs, of) = named(&events, live, |ev, doc| {
            if !worktrees.is_empty() && !inherited.contains(&ev.id) {
                return worktrees.iter().cloned().map(Source::Folder).collect();
            }
            let spec = specs.get(&ev.id.writer).cloned().flatten();
            if !is_editor(spec.as_ref()) {
                return from_spec(spec).into_iter().collect();
            }
            match typed.get(&doc) {
                Some(files) => files.iter().cloned().map(Source::File).collect(),
                None => vec![Source::Unknown],
            }
        });
        Ok(Names {
            branch: trunk.branch,
            worktrees,
            docs,
            of,
            secret,
        })
    }

    /// The documents that the event ID says something of.
    pub(super) fn of(&self, id: &EventId) -> BTreeSet<DocId> {
        self.of.get(id).cloned().unwrap_or_default()
    }

    /// How many of the documents that were asked about hold a secret.
    #[cfg(test)]
    pub(super) fn secrets(&self) -> usize {
        self.secret.len()
    }
}

/// The files that an editor typed in, each at the document of the stream that its typing went to, by the journals in the
/// folder JOURNALS that the intake has read.
fn typed_files(
    b: &saman::Blocking,
    st: &Store,
    journals: &Path,
) -> villa::Result<BTreeMap<DocId, BTreeSet<PathBuf>>> {
    let mut out: BTreeMap<DocId, BTreeSet<PathBuf>> = BTreeMap::new();
    for (doc, file) in files_in(b, journals)? {
        if st.journal_pos(journals, doc)?.is_none() {
            continue;
        }
        let bases = st.journal_bases(journals, doc)?;
        for of in bases.iter().map(|row| row.stream_doc).chain([doc]) {
            out.entry(of).or_default().insert(file.clone());
        }
    }
    Ok(out)
}

/// The documents that EVENTS (in the stream's order) and LIVE name, and those of each event. FROM says where an event that
/// writes text of a document wrote it from.
fn named(
    events: &[Event],
    live: BTreeMap<PathBuf, DocId>,
    mut from: impl FnMut(&Event, DocId) -> Vec<Source>,
) -> (BTreeMap<DocId, Doc>, BTreeMap<EventId, BTreeSet<DocId>>) {
    let mut docs: BTreeMap<DocId, Doc> = BTreeMap::new();
    let mut of: BTreeMap<EventId, BTreeSet<DocId>> = BTreeMap::new();
    for ev in events {
        if let Op::Create { doc, .. } | Op::Insert { doc, .. } = &ev.op {
            let wrote = from(ev, *doc);
            // its first events are in a snapshot (a compaction), which does not say who wrote them
            let folded = matches!(ev.op, Op::Insert { .. }) && !docs.contains_key(doc);
            let from = &mut docs.entry(*doc).or_default().from;
            from.extend(wrote);
            from.extend(folded.then_some(Source::Unknown));
        }
        let mine = match &ev.op {
            Op::Create { doc, path, .. } => {
                docs.entry(*doc).or_default().named(path);
                BTreeSet::from([*doc])
            }
            // each document that ever had the path: too many is safe here, too few is not
            Op::Rename { from, to } => {
                let had: BTreeSet<DocId> = docs
                    .iter()
                    .filter(|(_, d)| d.paths.contains(from) || d.paths.contains(to))
                    .map(|(id, _)| *id)
                    .collect();
                for id in &had {
                    docs.entry(*id).or_default().named(to);
                }
                had
            }
            Op::Insert { doc, .. }
            | Op::Delete { doc, .. }
            | Op::Remove { doc }
            | Op::Conflict { doc, .. } => {
                docs.entry(*doc).or_default();
                BTreeSet::from([*doc])
            }
            Op::Resolve {
                conflict: of_id, ..
            }
            | Op::Redact { target: of_id } => of.get(of_id).cloned().unwrap_or_default(),
        };
        of.insert(ev.id, mine);
    }
    for (path, doc) in live {
        docs.entry(doc).or_default().named(&path);
    }
    (docs, of)
}

impl Doc {
    /// It has the name PATH. The base of a file in an overlay has the text of that file, so it has its name too.
    fn named(&mut self, path: &Path) {
        if let Ok(file) = path.strip_prefix(crate::overlay::BASE_DIR) {
            self.paths.insert(file.to_path_buf());
        }
        self.paths.insert(path.to_path_buf());
    }
}

/// What the deny list keeps from the agent in one stream.
#[derive(Default)]
pub(super) struct Kept {
    docs: BTreeMap<DocId, String>,
    /// Why the path that the call names is refused.
    path: Option<String>,
}

impl Kept {
    /// Whether one of DOCS is kept out.
    pub(super) fn any(&self, docs: &BTreeSet<DocId>) -> bool {
        docs.iter().any(|d| self.docs.contains_key(d))
    }

    /// An error when DOC, which the call names, is kept out.
    pub(super) fn refuse(&self, doc: DocId) -> Result<(), Error> {
        self.docs.get(&doc).map_or(Ok(()), |why| Err(refusal(why)))
    }

    /// An error when the document DOC at the path that the call names is kept out (the path is one of its names); with no
    /// document there, when the path is.
    pub(super) fn refuse_path(&self, doc: Option<DocId>) -> Result<(), Error> {
        match (doc, &self.path) {
            (Some(doc), _) => self.refuse(doc),
            (None, Some(why)) => Err(refusal(why)),
            (None, None) => Ok(()),
        }
    }

    /// For the scope of a page: a cursor counts the rows that were left, so it ends when others are left out.
    pub(super) fn scope(&self) -> String {
        if self.docs.is_empty() {
            return String::new();
        }
        let ids: Vec<String> = self.docs.keys().map(|d| d.0.to_string()).collect();
        format!("|{}", ids.join(","))
    }
}

fn refusal(why: &str) -> Error {
    Error::new(ErrorCode::NotAllowed, why)
}

pub(super) const SECRET: &str = "this file of the stream has a secret inside (a key or a token), so its text is not shown to an agent";
/// What of the documents NAMES, and of the path PATH that the call names, is kept from the agent C: by one look, after they
/// were read. An error while nobody knows what the user keeps out.
pub(super) async fn judge(
    f: &dyn Host,
    svc: &Service,
    c: &Caller,
    names: &Names,
    path: Option<&str>,
) -> Result<Kept, Error> {
    let roots = roots_of(f, svc, c, names).await;
    let mut kept = Kept::default();
    let mut asked: Vec<(Option<DocId>, PathBuf)> = Vec::new();
    for (id, doc) in &names.docs {
        // a document that nobody wrote text in has no folder either
        let known: Option<BTreeSet<PathBuf>> =
            doc.from.iter().map(|w| folder_from(svc, w, doc)).collect();
        match known.filter(|folders| !folders.is_empty()) {
            Some(folders) => {
                let at = |root: &PathBuf| {
                    doc.paths
                        .iter()
                        .map(|p| (Some(*id), root.join(p)))
                        .collect::<Vec<_>>()
                };
                asked.extend(folders.iter().flat_map(at));
            }
            None => {
                kept.docs.insert(*id, UNEXPLAINED.to_owned());
            }
        }
    }
    if let Some(path) = path {
        if roots.is_empty() {
            kept.path = Some(UNEXPLAINED.to_owned());
        }
        asked.extend(roots.iter().map(|root| (None, root.join(path))));
    }
    let (of, paths): (Vec<_>, Vec<_>) = asked.into_iter().unzip();
    let whys = f
        .refusals(paths)
        .await
        .map_err(|e| Error::new(ErrorCode::Unavailable, e.message().to_owned()))?;
    for (doc, why) in of.into_iter().zip(whys) {
        match (doc, why) {
            (Some(doc), Some(why)) => {
                kept.docs.insert(doc, why);
            }
            (None, Some(why)) => kept.path = Some(why),
            (_, None) => {}
        }
    }
    for id in &names.secret {
        kept.docs.entry(*id).or_insert_with(|| SECRET.to_owned());
    }
    Ok(kept)
}

const UNEXPLAINED: &str = "the hub does not know which project each part of this file of the stream came from, so it cannot \
                           ask the deny-list about it: its text is not shown to an agent. Read the file in the checkout";

/// The folder that the paths of DOC are from, for a writer FROM of its text, when it is known. The text that a stream's own
/// worktree got from the stream says nothing of the file that it is of.
fn folder_from(svc: &Service, from: &Source, doc: &Doc) -> Option<PathBuf> {
    let folder = match from {
        Source::Folder(folder) => Some(folder.clone()),
        Source::File(file) => doc.paths.iter().find_map(|path| above(file, path)),
        Source::Unknown => None,
    };
    folder.filter(|root| !svc.is_stream_worktree(root))
}

/// The folder in which PATH is FILE.
fn above(file: &Path, path: &Path) -> Option<PathBuf> {
    let folder = file.ancestors().nth(path.components().count())?;
    file.ends_with(path).then(|| folder.to_path_buf())
}

/// The top folder of the checkout that session SID works in.
pub(super) async fn checkout_of(f: &dyn Host, sid: &str) -> Option<PathBuf> {
    let own = f
        .agents()
        .worktree(sid)
        .or_else(|| f.outside().get(sid).map(|a| a.root))?;
    let top = f.tools().git().get(&own).await.top.map(PathBuf::from);
    Some(top.unwrap_or(own))
}

/// The folders where a path that the call names can be, as far as they are known.
async fn roots_of(f: &dyn Host, svc: &Service, c: &Caller, names: &Names) -> BTreeSet<PathBuf> {
    let mut roots: BTreeSet<PathBuf> = names.worktrees.iter().cloned().collect();
    let Some(branch) = &names.branch else {
        return roots;
    };
    roots.extend(svc.opened_on(branch));
    let own = match c.sid.as_deref() {
        Some(sid) => checkout_of(f, sid).await,
        None => None,
    };
    if let Some(own) = own
        && svc.branch_at(&own).await.as_ref() == Some(branch)
    {
        roots.insert(own);
    }
    roots
}

#[cfg(test)]
mod tests;
