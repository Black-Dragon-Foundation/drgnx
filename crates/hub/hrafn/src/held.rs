//! What the rows of a view hold of some paths: read from the store alone, with no file opened and no pass started.
//!
//! It answers "can the index speak about these files" before a question is asked. A path is a file or a folder of the view,
//! relative to its root; no path at all is the whole view.

use crate::files::{Caller, PathGlobs, visible_name};
use crate::store::{CodeStore, StoreError};
use crate::tree::View;
use rusqlite::{Connection, params};
use std::collections::BTreeSet;

/// What a view holds of the paths that were asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    /// The languages of the parsed files, each once.
    pub langs: BTreeSet<String>,
    /// The asked paths with no file in the view.
    pub missing: Vec<String>,
    /// The files whose rows are behind: changed on disk and not written, or saved and not parsed.
    pub behind: BTreeSet<String>,
}

/// After every character that a path has.
const LAST: char = char::MAX;

/// What VIEW holds of PATHS.
pub async fn held(store: &CodeStore, view: View, paths: Vec<String>) -> Result<Held, StoreError> {
    Ok(store
        .handle()
        .read(move |c| {
            let mut out = Held::default();
            if paths.is_empty() {
                read(c, view, "", &LAST.to_string(), &mut out)?;
            }
            for path in &paths {
                let path = path.trim_end_matches('/');
                if !read(c, view, path, path, &mut out)?
                    && !read(
                        c,
                        view,
                        &format!("{path}/"),
                        &format!("{path}/{LAST}"),
                        &mut out,
                    )?
                {
                    out.missing.push(path.to_owned());
                }
            }
            Ok(out)
        })
        .await?)
}

/// For each of EACH, whether it keeps a file of VIEW, or one that waits for a pass, that a search with no
/// `include_ignored` reads: the rows of dot paths and of secret-looking names count for nothing, so the answer about
/// such a file is the one about a file that is not there. All true for a view that has no file yet: of an index that is being built nothing is known. It reads the file rows until each one has a file.
pub async fn kept(
    store: &CodeStore,
    view: View,
    each: Vec<PathGlobs>,
) -> Result<Vec<bool>, StoreError> {
    Ok(store
        .handle()
        .read(move |c| {
            let mut st = c.prepare(
                "select f.path from file f where f.tree in (0, ?1) and f.blob is not null
                   and f.tree = (select max(o.tree) from file o where o.tree in (0, ?1) and o.path = f.path)",
            )?;
            let mut rows = st.query(params![view.tree()])?;
            let (mut any, mut found) = (false, vec![false; each.len()]);
            while let Some(r) = rows.next()? {
                any = true;
                if mark(&mut found, &each, &r.get::<_, String>(0)?) {
                    return Ok(found);
                }
            }
            let mut st = c.prepare("select path from dirty")?;
            let waiting = st.query_map([], |r| r.get::<_, String>(0))?;
            for path in waiting {
                any = true;
                if mark(&mut found, &each, &path?) {
                    return Ok(found);
                }
            }
            if !any {
                found.fill(true);
            }
            Ok(found)
        })
        .await?)
}

/// Marks in FOUND each of EACH that keeps PATH. Whether all are marked.
fn mark(found: &mut [bool], each: &[PathGlobs], path: &str) -> bool {
    if !visible_name(path, false, Caller::Agent) {
        return false;
    }
    for (found, globs) in found.iter_mut().zip(each) {
        *found = *found || globs.allows(path);
    }
    found.iter().all(|f| *f)
}

/// Adds to OUT what VIEW holds of the paths FROM to TO, a range of the tables' keys: a question about one file reads one
/// row. Whether a file is there. The view's row of a path is the tree's own, else the base's, and a path that the tree does
/// not have has no blob there.
fn read(c: &Connection, view: View, from: &str, to: &str, out: &mut Held) -> urdr::Result<bool> {
    let mut any = false;
    let mut st = c.prepare(
        "select f.path, f.lang, f.parsed, f.owed from file f
         where f.tree in (0, ?1) and f.path between ?2 and ?3 and f.blob is not null
           and f.tree = (select max(o.tree) from file o where o.tree in (0, ?1) and o.path = f.path)",
    )?;
    let mut rows = st.query(params![view.tree(), from, to])?;
    while let Some(r) = rows.next()? {
        any = true;
        if r.get(3)? {
            out.behind.insert(r.get(0)?);
        }
        // a file with no parse has a row for the exact modes alone: no language is read from it
        if r.get(2)? {
            out.langs.insert(r.get(1)?);
        }
    }
    // the base's changes that wait for a pass; a worktree's are in the record of its checks, not in the store
    let mut st = c.prepare("select path from dirty where path between ?1 and ?2")?;
    let waiting = st.query_map(params![from, to], |r| r.get(0))?;
    for path in waiting {
        out.behind.insert(path?);
    }
    Ok(any)
}
