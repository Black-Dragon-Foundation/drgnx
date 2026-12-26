//! The deny list at the stream methods that an agent may call. A stream holds the text of the user's files, so an agent gets
//! of a document what it would get of the file: nothing, while the list keeps one of the paths out that the document had.
//! The user's own editor has its whole view, and is not asked about here.
//!
//! A stream knows its files by their paths below a project, and a trunk by the name of its branch only. Which folder a path
//! is in is known from the projects that an editor opened since the hub started, from the overlays, and from the checkout
//! that the agent itself works in. What none of them explains is kept out: it can be a file of another project.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runstav::registry::Class;
use runstav::wire::{Error, ErrorCode};
use skra::{DocId, Event, EventId, Op, StreamId, Version, doc_id_of};
use spor::{Store, WriterKind};
use stofn::caller::Caller;

use super::Service;
use crate::host::Host;

/// Whether what the call of C gets is asked of the deny list: all but the user's own editor.
pub(super) fn asks(c: &Caller) -> bool {
    c.sid.is_some() || c.class != Class::User
}

/// One document of a stream.
#[derive(Default)]
struct Doc {
    /// Every path that it had.
    paths: BTreeSet<PathBuf>,
    /// Where it was made, and whether the user's editor made it: the editor's id of a document says its folder too.
    made: Option<(PathBuf, bool)>,
}

/// The documents of a stream, and where its files can be, read in one go with what the caller is to get of them.
pub(super) struct Names {
    branch: Option<String>,
    worktrees: Vec<PathBuf>,
    docs: BTreeMap<DocId, Doc>,
    /// The documents that each event says something of.
    of: BTreeMap<EventId, BTreeSet<DocId>>,
}

impl Names {
    /// The names of the documents of S.
    pub(super) fn read(b: &saman::Blocking, st: &mut Store, s: StreamId) -> villa::Result<Names> {
        let mut trunk = st.stream(s)?;
        while let Some(parent) = trunk.parent {
            trunk = st.stream(parent)?;
        }
        let worktrees = st
            .overlays_live()?
            .into_iter()
            .filter(|(_, _, stream)| *stream == s)
            .map(|(_, worktree, _)| PathBuf::from(worktree))
            .collect();
        let events = st.events(b, s, None, &Version::default())?;
        let live = st.paths(b, s)?;
        let person = |w| {
            st.writer_of(w)
                .is_none_or(|spec| spec.kind == WriterKind::Person)
        };
        let (docs, of) = named(&events, live, person);
        Ok(Names {
            branch: trunk.branch,
            worktrees,
            docs,
            of,
        })
    }

    /// The documents that the event ID says something of.
    pub(super) fn of(&self, id: &EventId) -> BTreeSet<DocId> {
        self.of.get(id).cloned().unwrap_or_default()
    }
}

/// The documents that EVENTS (in the stream's order) and LIVE name, and those of each event.
fn named(
    events: &[Event],
    live: BTreeMap<PathBuf, DocId>,
    person: impl Fn(skra::WriterId) -> bool,
) -> (BTreeMap<DocId, Doc>, BTreeMap<EventId, BTreeSet<DocId>>) {
    let mut docs: BTreeMap<DocId, Doc> = BTreeMap::new();
    let mut of: BTreeMap<EventId, BTreeSet<DocId>> = BTreeMap::new();
    for ev in events {
        let mine = match &ev.op {
            Op::Create { doc, path, .. } => {
                let d = docs.entry(*doc).or_default();
                d.paths.insert(path.clone());
                d.made
                    .get_or_insert_with(|| (path.clone(), person(ev.id.writer)));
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
                    docs.entry(*id).or_default().paths.insert(to.clone());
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
        docs.entry(doc).or_default().paths.insert(path);
    }
    (docs, of)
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

    /// An error when the path that the call names, or the document DOC at it, is kept out.
    pub(super) fn refuse_path(&self, doc: Option<DocId>) -> Result<(), Error> {
        if let Some(why) = &self.path {
            return Err(refusal(why));
        }
        doc.map_or(Ok(()), |doc| self.refuse(doc))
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
    let mut ask = |doc, path: &Path| asked.extend(roots.iter().map(|r| (doc, r.join(path))));
    for (id, doc) in &names.docs {
        let explained = match &doc.made {
            Some((at, true)) => roots.iter().any(|r| doc_id_of(&r.join(at)) == *id),
            Some((_, false)) => !roots.is_empty(),
            None => false,
        };
        if explained {
            doc.paths.iter().for_each(|p| ask(Some(*id), p));
        } else {
            kept.docs.insert(*id, UNEXPLAINED.to_owned());
        }
    }
    if let Some(path) = path {
        if roots.is_empty() {
            kept.path = Some(UNEXPLAINED.to_owned());
        }
        ask(None, Path::new(path));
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
    Ok(kept)
}

const UNEXPLAINED: &str = "the hub does not know which project this file of the stream is in, so it cannot ask the deny-list \
                           about it: its text is not shown to an agent. It knows after the user opens the project in the \
                           editor";

/// The folders that the files of the stream NAMES can be in, as far as they are known.
async fn roots_of(f: &dyn Host, svc: &Service, c: &Caller, names: &Names) -> BTreeSet<PathBuf> {
    let mut roots: BTreeSet<PathBuf> = names.worktrees.iter().cloned().collect();
    let Some(branch) = &names.branch else {
        return roots;
    };
    roots.extend(svc.opened_on(branch));
    let own = c.sid.as_deref().and_then(|sid| {
        f.agents()
            .worktree(sid)
            .or_else(|| f.outside().get(sid).map(|a| a.root))
    });
    if let Some(own) = own {
        let top = f.tools().git().get(&own).await.top.map(PathBuf::from);
        let own = top.unwrap_or(own);
        if svc.branch_at(&own).await.as_ref() == Some(branch) {
            roots.insert(own);
        }
    }
    roots
}

#[cfg(test)]
mod tests;
