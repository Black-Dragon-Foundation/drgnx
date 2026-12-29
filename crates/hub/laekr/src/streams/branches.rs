//! Fork from here, compare and take across, on streams (`history/fork`, `history/compare`, `history/take`).
//!
//! - A **fork** is a second checkout on a branch of its own. Its trunk starts with the texts the source's stream had at the cut
//!   (the source's newest take of the session at or before the step), written by the disk's outside writer: no take wrote
//!   them, so blame leaves them out, and the fork agent's writes change them as they change the disk's text.
//! - **Compare** is the text of each file in the trunk of one branch against the other's, line by line: offsets in
//!   characters in each text, and who wrote the other's text (its take, session and step).
//! - **Take** puts whole hunks of the other branch's text in this branch's text, as the user's take of the trunk, and says what
//!   the files are to hold; a hunk that is not whole is refused, and a file whose disk differs from its stream is never
//!   overwritten.
//! - All reads and writes run on the store's thread, through [`super::Service::call`].

use bru::Top;
use spor::RepoBranch;
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use runstav::methods::history as w;
use skra::{DocId, StreamId, Version};
use spor::{Cause, Store, TakeFrom};

use super::edit::{By, whole_text_events};
use super::revert::user_writer;
use super::sessions::DISK_BASE;
use super::views::{spans_of, view_stream};
use crate::git_actions::views::head_hunks;

/// The trunk of `branch`, when the store has one.
fn trunk_of(st: &mut Store, branch: &RepoBranch) -> villa::Result<Option<StreamId>> {
    Ok(st
        .streams()?
        .into_iter()
        .find(|s| {
            s.branch.as_deref() == Some(branch.name.as_str())
                && s.repo.as_ref() == Some(&branch.repo)
        })
        .map(|s| s.id))
}

/// The texts of the files of a stream, and the files whose text the store does not know.
type Texts = (BTreeMap<PathBuf, String>, BTreeSet<PathBuf>);

/// The text of every file of stream `s`.
fn texts_of(b2: &saman::Blocking, st: &mut Store, s: StreamId) -> villa::Result<Texts> {
    let mut out = BTreeMap::new();
    let walk = st.walk(b2, s)?;
    for path in walk.files.into_keys() {
        if let Some(b) = st.text(b2, s, &path)? {
            out.insert(path, String::from_utf8_lossy(&b).into_owned());
        }
    }
    Ok((out, walk.left_out.into_keys().collect()))
}

/// Where each line of `text` starts, in characters, and the end: `lines + 1` offsets.
fn starts_of(lines: &[&str]) -> Vec<usize> {
    let mut at = 0;
    let mut out = vec![0];
    for l in lines {
        at += l.chars().count();
        out.push(at);
    }
    out
}

/// One place `theirs` differs from `ours`: the offsets in characters in each, and the texts.
struct Place {
    ours: (usize, usize),
    theirs: (usize, usize),
    ours_text: String,
    theirs_text: String,
}

fn places(ours: &str, theirs: &str) -> Vec<Place> {
    let (ol, tl): (Vec<&str>, Vec<&str>) = (
        ours.split_inclusive('\n').collect(),
        theirs.split_inclusive('\n').collect(),
    );
    let (os, ts) = (starts_of(&ol), starts_of(&tl));
    let cut = |v: i64| usize::try_from(v).unwrap_or(0);
    head_hunks(ours, theirs)
        .into_iter()
        .map(|h| {
            // git numbers an empty side by the line before it
            let of = if h.old_count == 0 {
                cut(h.old_start)
            } else {
                cut(h.old_start).saturating_sub(1)
            };
            let tf = if h.new_count == 0 {
                cut(h.new_start)
            } else {
                cut(h.new_start).saturating_sub(1)
            };
            let (oe, te) = (
                (of + cut(h.old_count)).min(ol.len()),
                (tf + cut(h.new_count)).min(tl.len()),
            );
            let (of, tf) = (of.min(oe), tf.min(te));
            Place {
                ours: (os[of], os[oe]),
                theirs: (ts[tf], ts[te]),
                ours_text: ol[of..oe].concat(),
                theirs_text: tl[tf..te].concat(),
            }
        })
        .collect()
}

/// The trunk of branch `name` of the repository that `root` is in.
pub(super) fn named(
    b2: &saman::Blocking,
    st: &mut Store,
    root: &Path,
    name: &str,
) -> villa::Result<StreamId> {
    trunk_of(st, &super::sessions::repo_branch(b2, root, name))?
        .ok_or_else(|| villa::Error::invalid(format!("no such branch: {name}")))
}

/// The ways the trunks of branches `a` and `b` of the repository of `root` differ, file by file.
pub(crate) fn compare(
    b2: &saman::Blocking,
    st: &mut Store,
    root: &Path,
    a: &str,
    b: &str,
) -> villa::Result<w::Compared> {
    let (sa, sb) = (named(b2, st, root, a)?, named(b2, st, root, b)?);
    let ((ta, ua), (tb, ub)) = (texts_of(b2, st, sa)?, texts_of(b2, st, sb)?);
    let unknown: BTreeSet<&PathBuf> = ua.iter().chain(&ub).collect();
    // a file that one side cannot tell is compared with nothing: that would show it as deleted
    let paths: BTreeSet<&PathBuf> = ta
        .keys()
        .chain(tb.keys())
        .filter(|p| !unknown.contains(p))
        .collect();
    let n = |v: usize| i64::try_from(v).unwrap_or(i64::MAX);
    let mut files = Vec::new();
    for path in paths {
        let (ours, theirs) = (
            ta.get(path).map_or("", String::as_str),
            tb.get(path).map_or("", String::as_str),
        );
        if ours == theirs {
            continue;
        }
        let mut hunks = Vec::new();
        for p in places(ours, theirs) {
            let span = if p.theirs.1 > p.theirs.0 {
                spans_of(b2, st, sb, path, p.theirs.0..p.theirs.1)?
                    .into_iter()
                    .next()
            } else {
                None
            };
            hunks.push(w::ComparedHunk {
                ours_start: n(p.ours.0),
                ours_end: n(p.ours.1),
                theirs_start: n(p.theirs.0),
                theirs_end: n(p.theirs.1),
                ours_text: p.ours_text,
                theirs_text: p.theirs_text,
                author: span.as_ref().and_then(|s| s.author.clone()),
                record: span.as_ref().map(|s| s.record),
                session: span.as_ref().and_then(|s| s.session.clone()),
                step: span.and_then(|s| s.step),
            });
        }
        files.push(w::ComparedFile {
            path: path.to_string_lossy().into_owned(),
            hunks,
        });
    }
    Ok(w::Compared {
        unknown: unknown
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        files,
        next: None,
        remaining: None,
    })
}
/// What the user is told when a new branch does not take the text of the private file at PATH. HAS: the new checkout
/// has a file at that path, from git or from the step's snapshot.
fn left_out(path: &Path, has: bool) -> String {
    let lacks = match has {
        true => "may not have your latest text of it",
        false => "does not have the file",
    };
    format!(
        "drgnx keeps no copy of {}, because it is or may be a private file. So the new branch {lacks}. Copy the file \
         yourself if the branch needs it.",
        path.display()
    )
}

/// The trunk of `new_branch` started from the texts of `source_branch`'s stream as they were at the cut of session `sid`'s
pub(crate) fn seed_fork(
    b: &saman::Blocking,
    st: &mut Store,
    source_branch: &RepoBranch,
    sid: &str,
    seq: i64,
    new_branch: &RepoBranch,
    tree: &Path,
) -> villa::Result<usize> {
    let s = view_stream(b, st, source_branch, Some(sid))?;
    // the cut: after the session's newest write at or before the step
    let mut cut: Option<usize> = None;
    for t in st.takes(b, s)? {
        let own = t.cause.session.as_deref() == Some(sid)
            && t.cause.step.as_deref() != Some("undo")
            && !t
                .cause
                .turn
                .as_deref()
                .is_some_and(|v| v.starts_with("revert:"));
        let step = t.cause.step.as_deref().and_then(|v| v.parse::<i64>().ok());
        if own && step.is_some_and(|n| n <= seq) {
            cut = Some(cut.map_or(t.index + t.count, |c| c.max(t.index + t.count)));
        }
    }
    let Some(cut) = cut else {
        return Ok(0);
    };
    let version = st.version_at(b, s, cut)?;
    let dst = st.trunk(new_branch)?;
    let disk = bru::outside_writer(st, DISK_BASE)?;
    let mut seeded = 0;
    for (path, doc) in st.paths(b, s)? {
        if st.not_known(doc)? {
            // a saved private file has all of its text on the disk: the branch starts, the file is left out, and the
            // user is told which one
            if !st.not_known_for_disk(doc)? {
                let told = left_out(&path, eitri::fs::present(b, tree.join(&path)));
                st.notice(dst, &format!("left-out:{}", path.display()), &told)?;
                continue;
            }
            // the user asked for this: a refusal that says what to do, not a fault
            return Err(villa::Error::refused(format!(
                "{}: the hub does not know the editor's text of this file, so no branch starts from it yet. Save the \
                 file in the editor, or choose in the strip above it, then start again.",
                path.display()
            )));
        }
        let text: String = st.doc_at(b, s, doc, &version)?.text.into_iter().collect();
        if text.is_empty() || st.paths(b, dst)?.contains_key(&path) {
            continue;
        }
        let evs = whole_text_events(b, st, dst, By(disk, None), &path, Some(&text), None)?;
        if !evs.is_empty() {
            st.take(b, dst, &evs, &Cause::default(), TakeFrom::Tool)?;
            seeded += 1;
        }
    }
    Ok(seeded)
}

/// What a take writes: the file and the text it is to hold.
pub(crate) struct Taken {
    /// The list index of the first take made in the trunk of the target branch.
    pub op: i64,
    /// The checkout that `files` are of.
    pub top: Top,
    pub files: Vec<(String, String)>,
    /// The stream of the target branch, and for each path of `files` the version that has its text there.
    pub to: StreamId,
    pub versions: BTreeMap<String, (DocId, Version)>,
}

/// The file `rel` under `root` as text; none where it is gone.
fn on_disk(b2: &saman::Blocking, top: &Top, rel: &Path) -> villa::Result<Option<String>> {
    let dir = eitri::fs::open(b2, top.dir())?;
    match eitri::read_regular(b2, dir.as_fd(), rel, 64 << 20) {
        Ok(b) => String::from_utf8(b)
            .map(Some)
            .map_err(|_| villa::Error::refused(format!("{} is no text file here", rel.display()))),
        Err(_) if !eitri::fs::present(b2, top.join(rel)) => Ok(None),
        Err(e) => Err(villa::Error::refused(format!("{}: {e}", rel.display()))),
    }
}

/// The whole hunks `hunks` of branch `from` put in branch `to`, whose checkout is `root`: one take of the user in the trunk
/// of `to`, with the cause step `key`. A refused hunk (not whole, no such file) is invalid; a file of `root` that differs
/// from the text of the trunk is refused as stale.
pub(crate) fn take(
    b2: &saman::Blocking,
    st: &mut Store,
    root: &Path,
    from: &str,
    to: &str,
    hunks: &[w::TakeHunk],
    key: &str,
) -> villa::Result<Taken> {
    let branch_of = |name: &str| super::sessions::repo_branch(b2, root, name);
    let (Some(sf), Some(st_to)) = (
        trunk_of(st, &branch_of(from))?,
        trunk_of(st, &branch_of(to))?,
    ) else {
        return Err(villa::Error::invalid(format!(
            "no history holds both {from} and {to}"
        )));
    };
    let ((ours, ua), (theirs, ub)) = (texts_of(b2, st, st_to)?, texts_of(b2, st, sf)?);
    for h in hunks {
        let path = Path::new(&h.path);
        let sides = [(&ua, st_to), (&ub, sf)];
        let not_known = sides.into_iter().filter(|(of, _)| of.contains(path));
        let sides: Vec<StreamId> = not_known.map(|(_, s)| s).collect();
        for s in &sides {
            // a save brings no text of such a file into the history
            if st.kept_out_of_history(b2, *s, path)? {
                return Err(villa::Error::refused(format!(
                    "{}: drgnx keeps no history of this file, because it is private or ignored, so there is no change \
                     of it to take. Copy the lines in the editor instead.",
                    h.path
                )));
            }
        }
        if !sides.is_empty() {
            return Err(villa::Error::refused(format!(
                "{}: the hub does not know the editor's text of this file. Save it in the editor, or choose in the \
                 strip above it, then take again.",
                h.path
            )));
        }
    }
    // the replacements of each file, by the offsets in the target's text
    let mut by: BTreeMap<PathBuf, Vec<(usize, usize, String)>> = BTreeMap::new();
    for h in hunks {
        let path = PathBuf::from(&h.path);
        let (Ok(ts), Ok(te)) = (
            usize::try_from(h.theirs_start),
            usize::try_from(h.theirs_end),
        ) else {
            return Err(villa::Error::invalid("a negative offset"));
        };
        let here = ours.get(&path).map_or("", String::as_str);
        let there = theirs.get(&path).map_or("", String::as_str);
        let Some(p) = places(here, there)
            .into_iter()
            .find(|p| p.theirs == (ts, te))
        else {
            return Err(villa::Error::invalid(format!(
                "{} {ts}..{te} is not a whole hunk of {from}: take the whole hunk",
                h.path
            )));
        };
        by.entry(path)
            .or_default()
            .push((p.ours.0, p.ours.1, p.theirs_text));
    }
    // the user's work is never overwritten: each file on disk is what its stream holds
    let top = Top::of(b2, root);
    for path in by.keys() {
        let held = ours.get(path).cloned();
        let disk = on_disk(b2, &top, path)?;
        if disk.unwrap_or_default() != held.unwrap_or_default() {
            return Err(villa::Error::refused(format!(
                "stale: {} on disk differs from its history: save it, then compare again",
                path.display()
            )));
        }
    }
    let user = user_writer(st)?;
    let cause = Cause {
        step: Some(key.to_owned()),
        ..Cause::default()
    };
    let first = st.list_len(b2, st_to)?;
    let mut files = Vec::new();
    let mut versions = BTreeMap::new();
    for (path, mut reps) in by {
        let mut chars: Vec<char> = ours
            .get(&path)
            .cloned()
            .unwrap_or_default()
            .chars()
            .collect();
        // last first, so the earlier offsets stay right
        reps.sort_by_key(|r| std::cmp::Reverse(r.0));
        for (a, b, text) in reps {
            chars.splice(a..b, text.chars());
        }
        let text: String = chars.into_iter().collect();
        let evs = whole_text_events(b2, st, st_to, By(user, None), &path, Some(&text), None)?;
        if !evs.is_empty() {
            st.take(b2, st_to, &evs, &cause, TakeFrom::Tool)?;
        }
        let rel = path.to_string_lossy().into_owned();
        if let Some(doc) = st.paths(b2, st_to)?.get(&path).copied() {
            let v = st.stream_version(b2, st_to)?;
            let version = Version::of(st.doc_at_any(b2, st_to, doc, &v)?.parents);
            versions.insert(rel.clone(), (doc, version));
        }
        files.push((rel, text));
    }
    Ok(Taken {
        op: i64::try_from(first)
            .map_err(|_| villa::Error::internal("a stream list is longer than i64"))?,
        top,
        files,
        to: st_to,
        versions,
    })
}

/// The files of `taken` whose paths are in `written` are on disk now, as the take left them.
pub(crate) fn taken_written(
    st: &mut Store,
    taken: &Taken,
    written: &[String],
) -> villa::Result<()> {
    for (rel, text) in &taken.files {
        if written.contains(rel)
            && let Some((doc, version)) = taken.versions.get(rel)
        {
            let row = spor::OnDisk {
                hash: skra::content_hash(text.as_bytes()),
                version: version.clone(),
            };
            st.put_on_disk(taken.to, *doc, &row)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
