//! What goes into the list: a call that starts and ends, a change from outside between two calls, and the entries of
//! a Keep, an undo and a take-back.

use super::editor::{self, HubWrite};
use super::{Changed, Ops, content_at, parts::Content};
use einherjar::history::Report;
use eykt::snapshot;
use runstav::methods::review::{ReviewProof, ReviewWriter};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The most of a file that is compared by lines; a larger one is one part.
pub(super) const TEXT_LIMIT: usize = 2 << 20;

pub use einherjar::history::{CallEnd as Step, CallStart as Call};

/// One path of an operation: its two sides in the operation's two trees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathChange {
    pub path: String,
    /// The path that it had before, when the operation renamed it.
    pub from_path: Option<String>,
    pub from_mode: u32,
    pub to_mode: u32,
    pub from_blob: String,
    pub to_blob: String,
    pub proof: ReviewProof,
}

/// What a Keep, an undo or a take-back says of its file, applied as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    /// For a call: it ran a command, which can change what no state shows.
    pub command: bool,
    /// For an undo: the running undo that it is a part of.
    pub run: i64,
    /// The kept lines.
    pub lines: Vec<(u32, u32)>,
    /// For an undo and a take-back: the lines before and after of each part.
    pub edits: Vec<(u32, u32, u32, u32)>,
    /// The text that each edit replaced.
    pub replaced: Vec<Vec<String>>,
    /// The name of the agent whose work an undo took.
    pub of_agent: Option<String>,
    /// The undo that a take-back takes back.
    pub of: i64,
    /// The sessions whose lines an undo took.
    pub sessions: Vec<String>,
    /// For a take-back: it wrote over lines that changed since the undo, so its copy is a kept text.
    pub asked: bool,
    /// For an undo: the lines that it replaced have a password or a key, so they are not here and it cannot be taken
    /// back.
    pub not_kept: bool,
    /// For an undo: it took the whole file, so its take-back writes the whole file from before.
    pub whole: bool,
    /// For an undo: no kept copy of it is shown, because its text has a password or a key.
    pub no_copy: bool,
    /// For an undo and a take-back of the permissions: the bits before and after.
    pub mode: Option<(u32, u32)>,
    /// For an undo: the turns of its session whose lines it took.
    pub turns: Vec<u64>,
    /// For a call: the paths that somebody else can have written during it, and who.
    pub saved: Vec<(String, ReviewWriter)>,
    /// For a save or another write that no call made: who wrote.
    pub writer: Option<ReviewWriter>,
    /// For an undo that gave a file its old name back: the path it had, and the path it got.
    pub moved: Option<(String, String)>,
}

/// Who else wrote a path, as far as it says something of one change.
struct Elsewhere {
    writer: ReviewWriter,
    /// The file has the bytes that this one wrote.
    matched: bool,
    /// It wrote in the time of the step.
    during: bool,
    /// It was an undo, which the list has as its own operation.
    undo: bool,
}

pub(super) fn word(p: ReviewProof) -> String {
    serde_json::to_string(&p).unwrap_or_default()
}

pub(super) fn proof_of(word: &str) -> ReviewProof {
    serde_json::from_str(word).unwrap_or(ReviewProof::NoState)
}

/// The paths that differ between two trees of CHECKOUT, with both sides' modes and ids.
fn differ(
    b: &saman::Blocking,
    trees: &Path,
    checkout: &Path,
    from: &str,
    to: &str,
) -> villa::Result<Vec<PathChange>> {
    let repo = snapshot::repo_of(trees, checkout);
    let out = snapshot::run_git(
        b,
        &repo,
        None,
        None,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            from,
            to,
        ],
    )?;
    let mut it = out.split('\0');
    let mut v = Vec::new();
    while let (Some(meta), Some(path)) = (it.next(), it.next()) {
        let f: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [from_mode, to_mode, from_blob, to_blob, _] = f[..] else {
            return Err(villa::Error::invalid(format!(
                "diff-tree: an unknown line {meta:?}"
            )));
        };
        v.push(PathChange {
            path: path.to_owned(),
            from_path: None,
            from_mode: u32::from_str_radix(from_mode, 8).unwrap_or(0),
            to_mode: u32::from_str_radix(to_mode, 8).unwrap_or(0),
            from_blob: from_blob.to_owned(),
            to_blob: to_blob.to_owned(),
            proof: ReviewProof::OnlyStep,
        });
    }
    Ok(v)
}

/// The renames among CHANGES: a path that went and a path that came with the same bytes, or with half of its lines.
fn renames(
    b: &saman::Blocking,
    trees: &Path,
    checkout: &Path,
    (before, after): (&str, &str),
    changes: &mut [PathChange],
) {
    let gone: Vec<PathChange> = changes.iter().filter(|c| c.to_mode == 0).cloned().collect();
    let mut taken = BTreeSet::new();
    for new in changes.iter_mut().filter(|c| c.from_mode == 0) {
        let same = gone
            .iter()
            .find(|g| g.from_blob == new.to_blob && !taken.contains(&g.path));
        let like = || {
            let Content::Text(now) =
                content_at(b, trees, checkout, Some(after), new.to_mode, &new.path)
            else {
                return None;
            };
            gone.iter().filter(|g| !taken.contains(&g.path)).find(|g| {
                let old = content_at(b, trees, checkout, Some(before), g.from_mode, &g.path);
                matches!(old, Content::Text(old)
                    if similar::TextDiff::from_lines(&*old, &*now).ratio() >= 0.5)
            })
        };
        if let Some(from) = same.or_else(like) {
            taken.insert(from.path.clone());
            new.from_path = Some(from.path.clone());
        }
    }
}

/// Whether REPORTS say the whole change of the path.
fn reported(
    b: &saman::Blocking,
    trees: &Path,
    checkout: &Path,
    (before, after): (&str, &str),
    c: &PathChange,
    reports: &[Report],
) -> bool {
    let text =
        |tree: &str, mode: u32| match content_at(b, trees, checkout, Some(tree), mode, &c.path) {
            Content::Text(t) => Some(Some(t.to_string())),
            Content::Absent => Some(None),
            _ => None,
        };
    let (Some(old), Some(new)) = (text(before, c.from_mode), text(after, c.to_mode)) else {
        return false;
    };
    reports
        .iter()
        .any(|r| r.path == c.path && r.explains(old.as_deref(), new.as_deref()))
}

fn pin(b: &saman::Blocking, trees: &Path, checkout: &Path, sid: &str, name: &str, tree: &str) {
    let name = format!("refs/drgnx/s/{}/{name}", snapshot::safe(sid));
    if let Err(e) = snapshot::keep(b, trees, checkout, &name, tree) {
        tracing::warn!("a state of the folder is not pinned: {e}");
    }
}

fn insert_paths(c: &urdr::Connection, op: i64, paths: &[PathChange]) -> urdr::Result<()> {
    for p in paths {
        c.execute(
            "insert or replace into path(op, path, from_path, from_mode, to_mode, from_blob, to_blob, proof)
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (
                op,
                &p.path,
                &p.from_path,
                p.from_mode,
                p.to_mode,
                &p.from_blob,
                &p.to_blob,
                word(p.proof),
            ),
        )?;
    }
    Ok(())
}

impl Ops {
    /// The states' repository of CHECKOUT, made, with every conversion of git off: a state holds the files' bytes.
    async fn prepare(&self, checkout: &Path) -> villa::Result<()> {
        let (trees, at) = (self.trees.clone(), checkout.to_path_buf());
        crate::clock::blocking(move |b| {
            let repo = snapshot::ensure_repo(b, &trees, &at)?;
            let file = repo.join("info").join("attributes");
            if !eitri::fs::present(b, &file) {
                eitri::fs::create_dir_all(b, repo.join("info"))
                    .and_then(|()| {
                        eitri::fs::write(
                            b,
                            &file,
                            b"* -text -ident -filter -working-tree-encoding -eol\n",
                        )
                    })
                    .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))?;
            }
            Ok(())
        })
        .await?
    }

    /// A tree of CHECKOUT as it is now, through the checkout's one index, kept under SID as NAME.
    pub(crate) async fn take_tree(
        &self,
        checkout: &Path,
        sid: &str,
        name: &str,
    ) -> villa::Result<String> {
        self.prepare(checkout).await?;
        let (trees, at) = (self.trees.clone(), checkout.to_path_buf());
        let name = format!("refs/drgnx/s/{}/{name}", snapshot::safe(sid));
        crate::clock::blocking(move |b| snapshot::take_kept(b, &trees, &at, "ops", &name)).await?
    }

    /// The call starts: an open operation.  What changed since the last state of the checkout, with no call open, is an
    /// operation from outside.
    pub async fn begin(self: &Arc<Self>, call: Call) -> villa::Result<()> {
        self.turn(move |ops| async move { ops.begin_held(call).await })
            .await
    }

    async fn begin_held(&self, call: Call) -> villa::Result<()> {
        self.prepare(&call.checkout).await?;
        if let Some(tree) = &call.tree {
            self.observed(&call.checkout, &call.session, tree).await?;
        }
        let at = crate::clock::wall_secs();
        let checkout = call.checkout.to_string_lossy().into_owned();
        let row = call.clone();
        let id = self
            .put(move |c| {
                // a call whose tree was taken again (after a question): the first record goes
                c.execute(
                    "delete from op where session = ?1 and call = ?2 and state = 'open'",
                    (&row.session, &row.call),
                )?;
                c.execute(
                    "insert into op(checkout, kind, state, session, name, call, turn, entry, at, before, data)
                     values (?1, 'call', 'open', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    (
                        checkout,
                        &row.session,
                        &row.name,
                        &row.call,
                        row.turn as i64,
                        row.entry as i64,
                        at,
                        &row.tree,
                        format!("{{\"command\":{}}}", row.command),
                    ),
                )?;
                Ok(c.last_insert_rowid())
            })
            .await?;
        if let Some(tree) = call.tree {
            let trees = self.trees.clone();
            crate::clock::blocking(move |b| {
                pin(
                    b,
                    &trees,
                    &call.checkout,
                    &call.session,
                    &format!("op{id}b"),
                    &tree,
                );
            })
            .await?;
        }
        Ok(())
    }

    /// Whether a call of CHECKOUT is open: no change of it is written into the list until it ends.
    pub(crate) async fn step_runs(&self, checkout: &Path) -> villa::Result<bool> {
        let at = checkout.to_string_lossy().into_owned();
        self.read(move |c| {
            Ok(c.query_row(
                "select exists(select 1 from op where checkout = ?1 and state = 'open')",
                [at],
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// The differences between the last state of CHECKOUT and TREE as an operation from outside, when no call is open.
    pub(super) async fn observed(
        &self,
        checkout: &Path,
        sid: &str,
        tree: &str,
    ) -> villa::Result<()> {
        let at = checkout.to_string_lossy().into_owned();
        let last: Option<String> = self
            .read(move |c| {
                let open: i64 = c.query_row(
                    "select count(*) from op where checkout = ?1 and state = 'open'",
                    [&at],
                    |r| r.get(0),
                )?;
                if open > 0 {
                    return Ok(None);
                }
                let mut st = c.prepare(
                    "select after from op where checkout = ?1 and after is not null order by ended desc, id desc limit 1",
                )?;
                let mut rows = st.query_map([&at], |r| r.get(0))?;
                Ok(rows.next().transpose()?)
            })
            .await?;
        // a write of an undo that has no entry yet gets it now, and is no change from outside
        let ended = self.finish_left(checkout).await?;
        let Some(last) = last.filter(|l| l != tree) else {
            return Ok(());
        };
        let (trees, wt, from, to) = (
            self.trees.clone(),
            checkout.to_path_buf(),
            last.clone(),
            tree.to_owned(),
        );
        let mut paths = crate::clock::blocking(move |b| -> villa::Result<Vec<PathChange>> {
            let mut paths = differ(b, &trees, &wt, &from, &to)?;
            renames(b, &trees, &wt, (&from, &to), &mut paths);
            Ok(paths)
        })
        .await??;
        paths.retain(|p| !ended.contains(&p.path));
        if paths.is_empty() {
            return Ok(());
        }
        for p in &mut paths {
            p.proof = ReviewProof::Recorded;
        }
        let changed: Vec<String> = paths.iter().map(|p| p.path.clone()).collect();
        // what the editor saved, or the hub wrote, is its writer's; the rest came from outside
        let elsewhere = self.elsewhere(checkout, "", f64::MAX, tree, &paths).await?;
        let mut by: Vec<(ReviewWriter, Vec<PathChange>)> = Vec::new();
        for p in paths {
            let writer = match elsewhere.get(&p.path) {
                Some(e) if e.matched => e.writer.clone(),
                _ => ReviewWriter::Outside,
            };
            match by.iter_mut().find(|(w, _)| *w == writer) {
                Some((_, list)) => list.push(p),
                None => by.push((writer, vec![p])),
            }
        }
        for (writer, paths) in by {
            let id = self.written(checkout, writer, &last, tree, paths).await?;
            let (trees, wt, sid, tree) = (
                self.trees.clone(),
                checkout.to_path_buf(),
                sid.to_owned(),
                tree.to_owned(),
            );
            crate::clock::blocking(move |b| pin(b, &trees, &wt, &sid, &format!("op{id}a"), &tree))
                .await?;
        }
        self.changed(checkout, &changed, Vec::new()).await
    }

    /// An operation that no call made: WRITER changed PATHS between the trees BEFORE and AFTER.
    async fn written(
        &self,
        checkout: &Path,
        writer: ReviewWriter,
        before: &str,
        after: &str,
        paths: Vec<PathChange>,
    ) -> villa::Result<i64> {
        let kind = match writer {
            ReviewWriter::Outside => "outside",
            _ => "save",
        };
        let data = serde_json::to_string(&Data {
            writer: Some(writer),
            ..Data::default()
        })
        .map_err(|e| villa::Error::internal(format!("an operation's data: {e}")))?;
        let (at, now) = (
            checkout.to_string_lossy().into_owned(),
            crate::clock::wall_secs(),
        );
        let (before, after) = (before.to_owned(), after.to_owned());
        self.put(move |c| {
            c.execute(
                "insert into op(checkout, kind, state, session, name, call, turn, entry, at, ended, before, after, data)
                 values (?1, ?2, 'closed', '', '', '', 0, 0, ?3, ?3, ?4, ?5, ?6)",
                (at, kind, now, before, after, data),
            )?;
            let id = c.last_insert_rowid();
            insert_paths(c, id, &paths)?;
            Ok(id)
        })
        .await
    }

    /// For each of PATHS, who besides a step of SID wrote it: the editor's saves and the writes of the hub since SINCE,
    /// or that wrote the bytes that it has in TREE.
    async fn elsewhere(
        &self,
        checkout: &Path,
        sid: &str,
        since: f64,
        tree: &str,
        paths: &[PathChange],
    ) -> villa::Result<BTreeMap<String, Elsewhere>> {
        let at = checkout.to_string_lossy().into_owned();
        let undone: Vec<(String, String)> = self
            .read(move |c| {
                let mut st = c.prepare(
                    "select path.path, path.to_blob from path join op on op.id = path.op
                     where op.checkout = ?1 and op.kind in ('undo', 'takeback') and op.ended >= ?2",
                )?;
                let rows = st
                    .query_map((at, since), |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?;
        let hub = self.writes.since(checkout, since, sid);
        let wanted: BTreeSet<String> = paths.iter().map(|p| p.path.clone()).collect();
        let (trees, wt, journals, tree) = (
            self.trees.clone(),
            checkout.to_path_buf(),
            self.journals.clone(),
            tree.to_owned(),
        );
        let paths = paths.to_vec();
        crate::clock::blocking(move |b| -> villa::Result<BTreeMap<String, Elsewhere>> {
            let saves = editor::saves(b, &journals, &wt, &wanted)?;
            let since_ms = (since * 1000.0) as u64;
            let mut out = BTreeMap::new();
            for p in &paths {
                if undone
                    .iter()
                    .any(|(path, blob)| *path == p.path && *blob == p.to_blob)
                {
                    let e = Elsewhere {
                        writer: ReviewWriter::You,
                        matched: true,
                        during: true,
                        undo: true,
                    };
                    out.insert(p.path.clone(), e);
                    continue;
                }
                let saved = saves.get(&p.path);
                let written: Vec<_> = hub.iter().filter(|w| w.path == p.path).collect();
                if saved.is_none() && written.is_empty() {
                    continue;
                }
                let hash = (p.to_mode != 0)
                    .then(|| eykt::snapshot::blob(b, &trees, &wt, &tree, &p.path).ok())
                    .flatten()
                    .map(|bytes| skra::content_hash(&bytes));
                let newest = saved.and_then(|s| s.iter().max_by_key(|(time, _)| *time));
                let found = if let Some(saved) = saved {
                    let during = saved.iter().any(|(time, _)| *time >= since_ms);
                    let matched = saved.iter().any(|(time, h)| {
                        Some(*h) == hash && (*time >= since_ms || newest.is_some_and(|n| n.1 == *h))
                    });
                    (during || matched).then_some(Elsewhere {
                        writer: ReviewWriter::You,
                        matched,
                        during,
                        undo: false,
                    })
                } else {
                    None
                };
                let found = found.or_else(|| {
                    let w = written.iter().find(|w| w.hash == hash).or(written.last())?;
                    Some(Elsewhere {
                        writer: w.writer.clone(),
                        matched: w.hash == hash,
                        during: true,
                        undo: false,
                    })
                });
                if let Some(found) = found {
                    out.insert(p.path.clone(), found);
                }
            }
            Ok(out)
        })
        .await?
    }

    /// The hub wrote FILES of CHECKOUT for WRITER: a change of them in a step is not the step's alone.
    pub async fn hub_wrote(
        &self,
        checkout: &Path,
        files: Vec<String>,
        key: &str,
    ) -> villa::Result<()> {
        let writer = match key.strip_prefix("session:") {
            Some(sid) => {
                let session = sid.to_owned();
                let name: Option<String> = self
                    .read(move |c| {
                        let mut st = c.prepare(
                            "select name from op where session = ?1 and kind = 'call' order by id desc limit 1",
                        )?;
                        let mut rows = st.query_map([session], |r| r.get(0))?;
                        Ok(rows.next().transpose()?)
                    })
                    .await?;
                ReviewWriter::Agent {
                    session: sid.to_owned(),
                    name: name.unwrap_or_else(|| "another agent".to_owned()),
                }
            }
            None => ReviewWriter::You,
        };
        let wt = checkout.to_path_buf();
        let at = crate::clock::wall_secs();
        let hashed = crate::clock::blocking(move |b| {
            files
                .into_iter()
                .map(|path| {
                    let hash = eitri::fs::read(b, wt.join(&path))
                        .ok()
                        .map(|bytes| skra::content_hash(&bytes));
                    (path, hash)
                })
                .collect::<Vec<_>>()
        })
        .await?;
        for (path, hash) in hashed {
            self.writes.push(HubWrite {
                checkout: checkout.to_path_buf(),
                path,
                at,
                writer: writer.clone(),
                hash,
            });
        }
        Ok(())
    }

    /// The call ended: its paths, each with its proof.
    pub async fn end(self: &Arc<Self>, step: Step) -> villa::Result<()> {
        self.turn(move |ops| async move { ops.end_held(step).await })
            .await
    }

    async fn end_held(&self, step: Step) -> villa::Result<()> {
        let (sid, call) = (step.session.clone(), step.call.clone());
        let open: Option<(i64, String, f64, Option<String>)> = self
            .read(move |c| {
                let mut st = c.prepare(
                    "select id, checkout, at, before from op
                     where session = ?1 and call = ?2 and state = 'open' order by id desc limit 1",
                )?;
                let mut rows = st.query_map((sid, call), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?;
                Ok(rows.next().transpose()?)
            })
            .await?;
        let Some((id, checkout, at, before)) = open else {
            return Ok(());
        };
        let wt = PathBuf::from(&checkout);
        let after = self
            .take_tree(&wt, &step.session, &format!("op{id}a"))
            .await;
        let after = match after {
            Ok(after) => after,
            Err(e) => {
                self.put(move |c| {
                    c.execute(
                        "update op set state = 'failed', ended = ?2 where id = ?1",
                        (id, crate::clock::wall_secs()),
                    )?;
                    Ok(())
                })
                .await?;
                return Err(e);
            }
        };
        let (check, sid) = (checkout.clone(), step.session.clone());
        let overlapped: Vec<i64> = self
            .read(move |c| {
                let mut st = c.prepare(
                    "select id from op where checkout = ?1 and kind = 'call' and session <> ?2
                     and (state = 'open' or ended > ?3)",
                )?;
                let ids = st
                    .query_map((check, sid, at), |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(ids)
            })
            .await?;
        let named_by_call: BTreeSet<String> = step.named.iter().cloned().collect();
        let before_tree = before.clone();
        let (trees, to, reports, named, alone) = (
            self.trees.clone(),
            after.clone(),
            step.reports,
            step.named,
            overlapped.is_empty(),
        );
        let wt2 = wt.clone();
        let paths = crate::clock::blocking(move |b| -> villa::Result<Vec<PathChange>> {
            let Some(from) = before else {
                // no state from before: the files that the call named, and nothing of them can be restored
                return Ok(named
                    .into_iter()
                    .map(|path| PathChange {
                        path,
                        from_path: None,
                        from_mode: 0o100644,
                        to_mode: 0o100644,
                        from_blob: String::new(),
                        to_blob: String::new(),
                        proof: ReviewProof::NoState,
                    })
                    .collect());
            };
            let mut paths = differ(b, &trees, &wt2, &from, &to)?;
            renames(b, &trees, &wt2, (&from, &to), &mut paths);
            for c in &mut paths {
                c.proof = if reported(b, &trees, &wt2, (&from, &to), c, &reports) {
                    ReviewProof::Reported
                } else if alone {
                    ReviewProof::OnlyStep
                } else {
                    ReviewProof::During
                };
            }
            Ok(paths)
        })
        .await??;
        let changed: Vec<String> = paths.iter().map(|p| p.path.clone()).collect();
        // what the user saved or the hub wrote in the step is not the step's alone
        let elsewhere = self
            .elsewhere(&wt, &step.session, at, &after, &paths)
            .await?;
        let mut own = Vec::new();
        let mut theirs: Vec<(ReviewWriter, PathChange)> = Vec::new();
        let mut saved = Vec::new();
        for mut p in paths {
            match elsewhere.get(&p.path) {
                Some(e) if p.proof != ReviewProof::Reported && p.proof != ReviewProof::NoState => {
                    if e.matched && e.during && !named_by_call.contains(&p.path) {
                        // it is the other's change, and no part of the step (an undo has its operation already)
                        if !e.undo {
                            p.proof = ReviewProof::Recorded;
                            theirs.push((e.writer.clone(), p));
                        }
                        continue;
                    }
                    p.proof = ReviewProof::During;
                    saved.push((p.path.clone(), e.writer.clone()));
                    own.push(p);
                }
                _ => {
                    // a write that the log cannot name can have made it
                    if p.proof == ReviewProof::OnlyStep
                        && !named_by_call.contains(&p.path)
                        && self.writes.unsure(&wt.join(&p.path), at)
                    {
                        p.proof = ReviewProof::During;
                    }
                    own.push(p);
                }
            }
        }
        let paths = own;
        let saved = serde_json::to_string(&saved)
            .map_err(|e| villa::Error::internal(format!("a call's data: {e}")))?;
        let now = crate::clock::wall_secs();
        let tree_after = after.clone();
        self.put(move |c| {
            c.execute(
                "update op set state = 'closed', ended = ?2, after = ?3, data = json_set(data, '$.saved', json(?4))
                 where id = ?1",
                (id, now, tree_after, saved),
            )?;
            insert_paths(c, id, &paths)?;
            for other in overlapped {
                c.execute(
                    "update path set proof = ?2 where op = ?1 and proof = ?3",
                    (
                        other,
                        word(ReviewProof::During),
                        word(ReviewProof::OnlyStep),
                    ),
                )?;
            }
            count(c, "calls")?;
            for p in &paths {
                count(c, &format!("files.{}", word(p.proof).trim_matches('"')))?;
            }
            Ok(())
        })
        .await?;
        if let Some(before) = before_tree {
            for (writer, p) in theirs {
                self.written(&wt, writer, &before, &after, vec![p]).await?;
            }
        }
        self.changed(&wt, &changed, vec![id.to_string()]).await
    }

    /// Calls that were open when the hub ended are closed with no state after them, and a running undo is stopped.
    pub(super) async fn after_a_stop(&self) -> villa::Result<()> {
        let now = crate::clock::wall_secs();
        self.put(move |c| {
            c.execute(
                "update op set state = 'failed', ended = ?1 where state = 'open'",
                [now],
            )?;
            Ok(())
        })
        .await?;
        // before anything reads the checkout: a file that an undo wrote gets its entry
        let left: Vec<String> = self
            .read(|c| {
                let mut st = c.prepare("select distinct checkout from intent")?;
                let rows = st
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?;
        for checkout in left {
            if let Err(e) = self.finish_left(Path::new(&checkout)).await {
                tracing::warn!("an undo has no entry yet: {}", e.message());
            }
        }
        self.stop_the_runs().await?;
        self.tell_counts().await
    }

    /// The numbers of the files to review, told anew: a hub that starts has none of them in its rows.
    async fn tell_counts(&self) -> villa::Result<()> {
        let sessions: Vec<(String, u32)> = self
            .read(|c| {
                let mut st = c.prepare(
                    "select session, count(*) from review where open > 0 group by session",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?;
        if !sessions.is_empty() {
            (self.told)(Changed {
                sessions,
                operations: Vec::new(),
            });
        }
        Ok(())
    }

    /// Writes the operation of a Keep, an undo or a take-back of one file, and answers its id. INTENT goes with it.
    pub(crate) async fn entry(
        &self,
        kind: &'static str,
        checkout: &Path,
        sid: &str,
        (before, after): (Option<String>, Option<String>),
        changes: Vec<PathChange>,
        (data, intent): (Data, Option<i64>),
    ) -> villa::Result<i64> {
        let at = checkout.to_string_lossy().into_owned();
        let (sid, now) = (sid.to_owned(), crate::clock::wall_secs());
        let data = serde_json::to_string(&data)
            .map_err(|e| villa::Error::internal(format!("an operation's data: {e}")))?;
        let paths: Vec<String> = changes.iter().map(|c| c.path.clone()).collect();
        let trees_of = (before.clone(), after.clone());
        let session = sid.clone();
        let id = self
            .put(move |c| {
                c.execute(
                    "insert into op(checkout, kind, state, session, name, call, turn, entry, at, ended, before, after, data)
                     values (?1, ?2, 'closed', ?3, '', '', 0, 0, ?4, ?4, ?5, ?6, ?7)",
                    (at, kind, sid, now, before, after, data),
                )?;
                let id = c.last_insert_rowid();
                insert_paths(c, id, &changes)?;
                // the entry and the end of its intent, in one
                if let Some(intent) = intent {
                    c.execute("delete from intent where id = ?1", [intent])?;
                }
                Ok(id)
            })
            .await?;
        let (trees, wt) = (self.trees.clone(), checkout.to_path_buf());
        crate::clock::blocking(move |b| {
            for (name, tree) in [("b", trees_of.0), ("a", trees_of.1)] {
                if let Some(tree) = tree {
                    pin(b, &trees, &wt, &session, &format!("op{id}{name}"), &tree);
                }
            }
        })
        .await?;
        self.changed(checkout, &paths, vec![id.to_string()]).await?;
        Ok(id)
    }

    /// The numbers of the files to review again after PATHS changed, and the news of it.
    pub(super) async fn changed(
        &self,
        checkout: &Path,
        paths: &[String],
        operations: Vec<String>,
    ) -> villa::Result<()> {
        let at = checkout.to_string_lossy().into_owned();
        let mut sessions: BTreeMap<String, ()> = BTreeMap::new();
        for path in paths {
            let (at_, path_) = (at.clone(), path.clone());
            let of: Vec<String> = self
                .read(move |c| {
                    let mut st = c.prepare(
                        "select distinct op.session from path join op on op.id = path.op
                         where op.checkout = ?1 and path.path = ?2 and op.kind = 'call'",
                    )?;
                    let of = st
                        .query_map((at_, path_), |r| r.get(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(of)
                })
                .await?;
            for sid in of {
                let open = self.open_parts(checkout, &sid, path).await?;
                sessions.insert(sid.clone(), ());
                let path = path.clone();
                self.put(move |c| {
                    c.execute(
                        "insert or replace into review(session, path, open) values (?1, ?2, ?3)",
                        (sid, path, open),
                    )?;
                    Ok(())
                })
                .await?;
            }
        }
        let mut told = Vec::with_capacity(sessions.len());
        for sid in sessions.into_keys() {
            let n = self.unreviewed(&sid).await?;
            told.push((sid, n));
        }
        (self.told)(Changed {
            sessions: told,
            operations,
        });
        Ok(())
    }

    /// The files of SID with a part not reviewed.
    pub async fn unreviewed(&self, sid: &str) -> villa::Result<u32> {
        let sid = sid.to_owned();
        self.read(move |c| {
            Ok(c.query_row(
                "select count(*) from review where session = ?1 and open > 0",
                [sid],
                |r| r.get(0),
            )?)
        })
        .await
    }
}

fn count(c: &urdr::Connection, key: &str) -> urdr::Result<()> {
    c.execute(
        "insert into counter(key, n) values (?1, 1) on conflict(key) do update set n = n + 1",
        [key],
    )?;
    Ok(())
}
