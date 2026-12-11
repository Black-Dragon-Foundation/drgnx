//! A stream's files as a git commit.
//!
//! The tree is built here, entry by entry (git's own order), and written as objects: no index and no work tree is
//! touched, and no ref. A file's mode is a plain blob's: the stream holds no executable bit.

use std::collections::BTreeMap;
use std::path::Path;

use gix::objs::tree::{Entry, EntryKind};
use skra::StreamId;
use spor::Store;

use crate::{io_err, plain};

enum Node {
    Blob(gix::ObjectId),
    Dir(BTreeMap<String, Node>),
}

fn put(dir: &mut BTreeMap<String, Node>, parts: &[&str], blob: gix::ObjectId) -> villa::Result<()> {
    let [name, rest @ ..] = parts else {
        return Err(villa::Error::invalid("an empty path"));
    };
    if rest.is_empty() {
        if dir.insert((*name).into(), Node::Blob(blob)).is_some() {
            return Err(villa::Error::conflict(format!("{name} is two entries")));
        }
        return Ok(());
    }
    match dir
        .entry((*name).into())
        .or_insert_with(|| Node::Dir(BTreeMap::new()))
    {
        Node::Dir(sub) => put(sub, rest, blob),
        Node::Blob(_) => Err(villa::Error::conflict(format!(
            "{name} is a file and a folder"
        ))),
    }
}

/// Git's order: by name, a folder as if its name ended with `/`.
fn order(e: &Entry) -> Vec<u8> {
    let mut k = e.filename.to_vec();
    if e.mode.is_tree() {
        k.push(b'/');
    }
    k
}

fn write_tree(
    repo: &gix::Repository,
    dir: &BTreeMap<String, Node>,
) -> villa::Result<gix::ObjectId> {
    let mut entries = Vec::with_capacity(dir.len());
    for (name, node) in dir {
        let (kind, oid) = match node {
            Node::Blob(id) => (EntryKind::Blob, *id),
            Node::Dir(sub) => (EntryKind::Tree, write_tree(repo, sub)?),
        };
        entries.push(Entry {
            mode: kind.into(),
            filename: name.as_str().into(),
            oid,
        });
    }
    entries.sort_by_key(order);
    let tree = gix::objs::Tree { entries };
    Ok(repo
        .write_object(&tree)
        .map_err(io_err("writing a git tree failed"))?
        .detach())
}

/// The tree of the files of stream `s`.
pub(crate) fn tree_of(
    b: &saman::Blocking,
    repo: &gix::Repository,
    st: &mut Store,
    s: StreamId,
) -> villa::Result<gix::ObjectId> {
    let mut root = BTreeMap::new();
    for path in st.paths(b, s)?.into_keys() {
        plain(&path)?;
        let bytes = st
            .text(b, s, &path)?
            .ok_or_else(|| villa::Error::internal("a listed path has no document"))?;
        let blob = repo
            .write_blob(&bytes)
            .map_err(io_err("writing a git blob failed"))?
            .detach();
        let parts = parts_of(&path)?;
        put(&mut root, &parts, blob)?;
    }
    write_tree(repo, &root)
}

fn parts_of(path: &Path) -> villa::Result<Vec<&str>> {
    path.iter()
        .map(|c| {
            c.to_str()
                .ok_or_else(|| villa::Error::invalid("a path that is not UTF-8"))
        })
        .collect()
}

/// A commit of `tree` with `parent`.
pub(crate) fn commit_of(
    repo: &gix::Repository,
    tree: gix::ObjectId,
    parent: Option<gix::ObjectId>,
    msg: &str,
) -> villa::Result<gix::ObjectId> {
    let secs = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let sig = gix::actor::Signature {
        name: "drgnx stream".into(),
        email: "stream@drgnx.invalid".into(),
        time: gix::date::Time::new(secs, 0),
    };
    let (mut t1, mut t2) = (Default::default(), Default::default());
    Ok(repo
        .new_commit_as(sig.to_ref(&mut t1), sig.to_ref(&mut t2), msg, tree, parent)
        .map_err(io_err("writing a git commit failed"))?
        .id)
}

/// A commit whose tree is the files of stream `s`, byte for byte, with `parent` as its parent. No ref is touched.
pub fn snapshot(
    b: &saman::Blocking,
    repo: &gix::Repository,
    st: &mut Store,
    s: StreamId,
    parent: Option<gix::ObjectId>,
    msg: &str,
) -> villa::Result<gix::ObjectId> {
    let tree = tree_of(b, repo, st, s)?;
    commit_of(repo, tree, parent, msg)
}
