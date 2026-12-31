//! The running undo, and the running take-back of one: one record in the operation list each, with one writer.  It
//! goes on in its own task; a hub that ends leaves it stopped, and it goes on again only when the user says so.

use super::act::{Want, back_one, undo_one};
use super::show::{choose, look};
use super::{Shown, private};
use crate::ops::{Ops, Undone};
use runstav::methods::review::{
    FileRefusal, NoUndo, RunState, StartParams, StopWhy, TurnLine, TurnUndo, Turns, UndoAnswer,
    UndoChoice, UndoRun, UndoRunFile, UndoRuns,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// A file of a run, with what the card showed of it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct File {
    item: runstav::methods::review::ReviewItem,
    private: bool,
    /// The undo of the file that a take-back takes back.
    #[serde(default)]
    undo: u64,
}

/// What the list keeps of a run.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Job {
    checkout: PathBuf,
    choice: UndoChoice,
    files: Vec<File>,
    also: Vec<u64>,
    done: u32,
    state: Option<StopWhy>,
    finished: bool,
    stop: bool,
    refused: Vec<FileRefusal>,
    taken_back: bool,
    /// The run that this one takes back.
    #[serde(default)]
    takes_back: Option<u64>,
}

impl Job {
    fn run_state(&self) -> RunState {
        let (done, of) = (self.done, self.files.len() as u32);
        match (self.finished, self.state) {
            (true, _) => RunState::Done { done, of },
            (false, Some(why)) => RunState::Stopped { done, of, why },
            (false, None) => RunState::Running { done, of },
        }
    }

    /// The run as a caller sees it now: which file is private is asked at each read.
    async fn wire(
        &self,
        front: &dyn Shown,
        operation: u64,
        session: String,
        seen: bool,
    ) -> villa::Result<UndoRun> {
        let paths: Vec<String> = self.files.iter().map(|f| f.item.path.clone()).collect();
        let private = private(front, &self.checkout, &paths).await?;
        Ok(UndoRun {
            operation,
            session,
            choice: self.choice.clone(),
            files: paths
                .into_iter()
                .zip(private)
                .map(|(path, private)| UndoRunFile { path, private })
                .collect(),
            run: self.run_state(),
            refused: self.refused.clone(),
            seen,
            takes_back: self.takes_back,
        })
    }
}

/// Starts the take-back of the run OF, whose undos of single files are UNDOS; HIDDEN names those of a private file.
/// The caller is a job of the list's writer and has asked what there was to ask.
pub(super) async fn back_start(
    ops: Arc<Ops>,
    of: u64,
    undos: &[Undone],
    also: &[u64],
    hidden: &[u64],
) -> villa::Result<u64> {
    let mut going = ops.jobs().await?.into_iter();
    if let Some((id, ..)) =
        going.rfind(|(_, _, job, _)| job.takes_back == Some(of) && !job.finished)
    {
        return Ok(id);
    }
    let (sid, job, _) = ops.job(of).await?;
    let first = undos
        .first()
        .ok_or_else(|| villa::Error::not_found("there is no such undo"))?;
    let files = undos
        .iter()
        .map(|u| File {
            item: runstav::methods::review::ReviewItem {
                path: u.path.clone(),
                hash: None,
                parts: Vec::new(),
                name: None,
            },
            private: hidden.contains(&u.id),
            undo: u.id,
        })
        .collect();
    let back = Job {
        checkout: PathBuf::from(&first.checkout),
        choice: job.choice,
        files,
        also: also.to_vec(),
        done: 0,
        state: None,
        finished: false,
        stop: false,
        refused: Vec::new(),
        taken_back: false,
        takes_back: Some(of),
    };
    let id = ops.new_job(&sid, &back).await?;
    spawn(ops, sid, id);
    Ok(id)
}

impl Ops {
    async fn jobs(&self) -> villa::Result<Vec<(u64, String, Job, bool)>> {
        let rows: Vec<(i64, String, String, i64)> = self
            .read(|c| {
                let mut st =
                    c.prepare("select operation, session, data, seen from run order by operation")?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, sid, data, seen)| {
                let job = serde_json::from_str(&data).ok()?;
                Some((id as u64, sid, job, seen != 0))
            })
            .collect())
    }

    async fn job(&self, operation: u64) -> villa::Result<(String, Job, bool)> {
        self.jobs()
            .await?
            .into_iter()
            .find(|(id, ..)| *id == operation)
            .map(|(_, sid, job, seen)| (sid, job, seen))
            .ok_or_else(|| villa::Error::not_found("there is no such undo"))
    }

    async fn save(&self, operation: u64, job: &Job) -> villa::Result<()> {
        let data = serde_json::to_string(job)
            .map_err(|e| villa::Error::internal(format!("a run's record: {e}")))?;
        let id = operation as i64;
        self.put(move |c| {
            c.execute("update run set data = ?2 where operation = ?1", (id, data))?;
            Ok(())
        })
        .await?;
        self.told_of(operation);
        Ok(())
    }

    /// The record of a new run, and its id.
    async fn new_job(&self, sid: &str, job: &Job) -> villa::Result<u64> {
        let data = serde_json::to_string(job)
            .map_err(|e| villa::Error::internal(format!("a run's record: {e}")))?;
        let (sid, at) = (sid.to_owned(), crate::clock::wall_secs());
        let checkout = job.checkout.to_string_lossy().into_owned();
        let id = self
            .put(move |c| {
                c.execute(
                    "insert into op(checkout, kind, state, session, name, call, turn, entry, at, ended, data)
                     values (?1, 'run', 'closed', ?2, '', '', 0, 0, ?3, ?3, '{}')",
                    (checkout, &sid, at),
                )?;
                let id = c.last_insert_rowid();
                c.execute(
                    "insert into run(operation, session, data, seen) values (?1, ?2, ?3, 0)",
                    (id, &sid, data),
                )?;
                Ok(id)
            })
            .await?;
        Ok(id as u64)
    }

    /// A hub that ended stopped the runs that were going.
    pub(crate) async fn stop_the_runs(&self) -> villa::Result<()> {
        for (id, _, mut job, _) in self.jobs().await? {
            if !job.finished && job.state.is_none() {
                job.state = Some(StopWhy::Crash);
                self.save(id, &job).await?;
            }
        }
        Ok(())
    }

    /// The run OPERATION was taken back: its turn can be undone again.
    pub(crate) async fn taken_back(&self, operation: u64) -> villa::Result<()> {
        if let Ok((_, mut job, _)) = self.job(operation).await {
            job.taken_back = true;
            self.save(operation, &job).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
impl Ops {
    /// A run that goes, as a hub that then ends leaves it.
    pub(crate) async fn put_run_for_test(
        &self,
        sid: &str,
        checkout: &std::path::Path,
        items: Vec<runstav::methods::review::ReviewItem>,
    ) -> u64 {
        let job = Job {
            checkout: checkout.to_path_buf(),
            choice: UndoChoice::Session,
            files: items
                .into_iter()
                .map(|item| File {
                    item,
                    private: false,
                    undo: 0,
                })
                .collect(),
            also: Vec::new(),
            done: 0,
            state: None,
            finished: false,
            stop: false,
            refused: Vec::new(),
            taken_back: false,
            takes_back: None,
        };
        self.new_job(sid, &job).await.expect("a run's record")
    }
}

/// The files of a run, one after the other; each is one job of the writer, so a stop ends after the current file.
async fn go(ops: Arc<Ops>, sid: String, operation: u64) -> villa::Result<()> {
    loop {
        let sid = sid.clone();
        let more = ops
            .turn(move |ops| async move { one_file(&ops, &sid, operation).await })
            .await?;
        if !more {
            return Ok(());
        }
    }
}

/// The next file of a run; false when the run goes no further.
async fn one_file(ops: &Ops, sid: &str, operation: u64) -> villa::Result<bool> {
    let (_, mut job, _) = ops.job(operation).await?;
    if job.stop || job.state.is_some() {
        return Ok(false);
    }
    let Some(file) = job.files.get(job.done as usize).cloned() else {
        // a take-back that wrote a file: the undo counts no more.  Said before the run says that it is done, so who sees
        // the end sees the undo's turn free too.
        if let Some(of) = job.takes_back
            && job.refused.len() < job.files.len()
        {
            ops.taken_back(of).await?;
        }
        job.finished = true;
        ops.save(operation, &job).await?;
        return Ok(false);
    };
    let want = Want {
        sid,
        item: &file.item,
        also: &job.also,
        run: operation,
        choice: &job.choice,
        private: file.private,
    };
    // a hub that ended after the write of this file left its entry, which the next one finished: it is done
    let written = has_entry(ops, operation, job.takes_back, &file.item.path).await?;
    let done = match job.takes_back {
        _ if written => Ok(Ok(())),
        None => undo_one(ops, &job.checkout, &want)
            .await
            .map(|r| r.map(drop)),
        Some(_) if file.private => Ok(Err(NoUndo::Private)),
        Some(_) => match ops.undos().await?.into_iter().find(|u| u.id == file.undo) {
            Some(undo) => back_one(ops, &job.checkout, &undo, &job.also).await,
            None => Ok(Err(NoUndo::NoState)),
        },
    };
    match done {
        Ok(Ok(())) => {}
        Ok(Err(why)) => job.refused.push(FileRefusal {
            path: file.item.path.clone(),
            refused: why,
        }),
        Err(e) => {
            // the disk is full, read only or gone
            tracing::warn!(sid, "an undo stopped: {}", e.message());
            job.state = Some(StopWhy::Disk);
            ops.save(operation, &job).await?;
            return Ok(false);
        }
    }
    job.done += 1;
    ops.save(operation, &job).await?;
    Ok(true)
}

/// Whether the run OPERATION has written PATH already: the undo of it, or the take-back of TAKES_BACK.
async fn has_entry(
    ops: &Ops,
    operation: u64,
    takes_back: Option<u64>,
    path: &str,
) -> villa::Result<bool> {
    Ok(match takes_back {
        None => {
            let undos = ops.undos().await?;
            undos
                .iter()
                .any(|u| u.run == Some(operation) && u.path == path)
        }
        Some(of) => {
            let back = ops.written_back("takeback").await?;
            back.iter()
                .any(|u| u.id > operation && u.data.of == of as i64 && u.path == path)
        }
    })
}

fn spawn(ops: Arc<Ops>, sid: String, operation: u64) {
    crate::clock::spawn("review:undo", async move {
        if let Err(e) = go(ops, sid, operation).await {
            tracing::warn!("an undo did not end: {}", e.message());
        }
    });
}

pub(super) async fn start(
    ops: &Arc<Ops>,
    front: &dyn Shown,
    p: StartParams,
) -> villa::Result<UndoAnswer> {
    let sid = p.session.as_str().to_owned();
    let Some(checkout) = look(ops, &sid).await? else {
        return Err(villa::Error::not_found("this session changed no file"));
    };
    let paths: Vec<String> = p.files.iter().map(|i| i.path.clone()).collect();
    let private = private(front, &checkout, &paths).await?;
    let job = Job {
        checkout,
        choice: p.choice,
        files: p
            .files
            .into_iter()
            .zip(private)
            .map(|(item, private)| File {
                item,
                private,
                undo: 0,
            })
            .collect(),
        also: p.also,
        done: 0,
        state: None,
        finished: false,
        stop: false,
        refused: Vec::new(),
        taken_back: false,
        takes_back: None,
    };
    let id = ops.new_job(&sid, &job).await?;
    spawn(ops.clone(), sid, id);
    Ok(UndoAnswer {
        operation: Some(id),
        refused: Vec::new(),
        ask: Vec::new(),
    })
}

pub(super) async fn stop(
    ops: &Arc<Ops>,
    front: &dyn Shown,
    operation: u64,
) -> villa::Result<UndoRun> {
    // a job of the writer, which takes its turn after the file that is written now
    let (sid, job, seen) = ops
        .turn(move |ops| async move {
            let (sid, mut job, seen) = ops.job(operation).await?;
            if !job.finished && job.state.is_none() {
                job.stop = true;
                job.state = Some(StopWhy::You);
                ops.save(operation, &job).await?;
            }
            Ok((sid, job, seen))
        })
        .await?;
    job.wire(front, operation, sid, seen).await
}

pub(super) async fn resume(
    ops: &Arc<Ops>,
    front: &dyn Shown,
    operation: u64,
) -> villa::Result<UndoRun> {
    let (sid, job, seen) = ops.job(operation).await?;
    if job.finished || job.state.is_none() {
        return job.wire(front, operation, sid, seen).await;
    }
    // private is asked again: it can have changed since.  A run keeps its files, so the answers keep their places.
    let paths: Vec<String> = job.files.iter().map(|f| f.item.path.clone()).collect();
    let now = private(front, &job.checkout, &paths).await?;
    let (sid, job, seen, goes) = ops
        .turn(move |ops| async move {
            let (sid, mut job, seen) = ops.job(operation).await?;
            if job.finished || job.state.is_none() {
                return Ok((sid, job, seen, false));
            }
            for (file, private) in job.files.iter_mut().zip(now) {
                file.private = private;
            }
            job.state = None;
            job.stop = false;
            ops.save(operation, &job).await?;
            Ok((sid, job, seen, true))
        })
        .await?;
    if goes {
        spawn(ops.clone(), sid.clone(), operation);
    }
    job.wire(front, operation, sid, seen).await
}

pub(super) async fn state(ops: &Ops, front: &dyn Shown, operation: u64) -> villa::Result<UndoRun> {
    let (sid, job, seen) = ops.job(operation).await?;
    job.wire(front, operation, sid, seen).await
}

pub(super) async fn runs(ops: &Ops, front: &dyn Shown) -> villa::Result<UndoRuns> {
    let mut runs = Vec::new();
    for (id, sid, job, seen) in ops.jobs().await? {
        let going = !job.finished && job.state.is_none();
        let untold = !seen && (!job.refused.is_empty() || job.state.is_some());
        if (going || untold) && runs.len() < 256 {
            runs.push(job.wire(front, id, sid, seen).await?);
        }
    }
    Ok(UndoRuns { runs })
}

pub(super) async fn seen(ops: &Ops, operation: u64) -> villa::Result<bool> {
    let id = operation as i64;
    let n = ops
        .put(move |c| {
            Ok(c.execute(
                "update run set seen = 1 where operation = ?1 and seen = 0",
                [id],
            )?)
        })
        .await?;
    if n > 0 {
        ops.told_of(operation);
    }
    Ok(n > 0)
}

/// The line of a turn: what the newest run that covers it says.
fn line(turn: u64, jobs: &[(u64, String, Job, bool)], sid: &str) -> Option<TurnUndo> {
    let (operation, _, job, _) = jobs.iter().rev().find(|(_, s, job, _)| {
        s == sid
            && !job.taken_back
            // a take-back that ended says nothing of its own
            && !(job.takes_back.is_some() && job.finished)
            && match job.choice {
                UndoChoice::Turn { turn: t } => t == turn,
                UndoChoice::Session => true,
                UndoChoice::Step { .. } => false,
            }
    })?;
    let operation = *operation;
    Some(match job.run_state() {
        RunState::Running { .. } => TurnUndo::Running { operation },
        RunState::Stopped { .. } => TurnUndo::Stopped { operation },
        RunState::Done { done, .. } => {
            let refused = job.refused.len() as u32;
            if refused == 0 {
                TurnUndo::Undone {
                    operation,
                    one: true,
                }
            } else if refused >= done {
                TurnUndo::Refused { operation }
            } else {
                TurnUndo::InPart { operation }
            }
        }
    })
}

/// The undos of SID that are not taken back and that took lines of TURN: of one made in the review, with no run.
async fn review_undos(ops: &Ops, sid: &str) -> villa::Result<Vec<(u64, Vec<u64>)>> {
    let of = sid.to_owned();
    let back: Vec<u64> = ops
        .read(move |c| {
            let mut st =
                c.prepare("select data from op where kind = 'takeback' and session = ?1")?;
            let rows = st
                .query_map([of], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .iter()
                .filter_map(|d| serde_json::from_str::<crate::ops::Data>(d).ok())
                .map(|d| d.of.max(0) as u64)
                .collect())
        })
        .await?;
    Ok(ops
        .undos()
        .await?
        .into_iter()
        .rev()
        .filter(|u| u.session == sid && !back.contains(&u.run.unwrap_or(u.id)))
        .map(|u| (u.run.unwrap_or(u.id), u.data.turns))
        .collect())
}

/// What the line of TURN says of the undos made in the review: calculated from the list, as the run's line is.
async fn reviewed(
    ops: &Ops,
    sid: &str,
    turn: u64,
    undos: &[(u64, Vec<u64>)],
) -> villa::Result<Option<TurnUndo>> {
    let mut mine: Vec<u64> = undos
        .iter()
        .filter(|(_, turns)| turns.contains(&turn))
        .map(|(operation, _)| *operation)
        .collect();
    mine.dedup();
    let (Some(&operation), Some(checkout)) = (mine.last(), ops.checkout_of(sid).await?) else {
        return Ok(None);
    };
    let chosen = choose(sid, UndoChoice::Turn { turn });
    for path in ops.paths_of(sid, &checkout, Some(turn), None).await? {
        let history = ops.history(&checkout, &path).await?;
        if history.parts(&chosen).parts.iter().any(|p| p.open()) {
            return Ok(Some(TurnUndo::InPart { operation }));
        }
    }
    Ok(Some(TurnUndo::Undone {
        operation,
        one: mine.len() == 1,
    }))
}

pub(super) async fn turns(ops: &Ops, sid: &str) -> villa::Result<Turns> {
    let of = sid.to_owned();
    let rows: Vec<(i64, i64, f64, i64, i64)> = ops
        .read(move |c| {
            let mut st = c.prepare(
                "select turn, min(entry), min(at), sum(state = 'open'),
                   sum((select count(*) from path where path.op = op.id))
                 from op where session = ?1 and kind = 'call' group by turn order by turn desc limit 1000",
            )?;
            let rows = st
                .query_map([of], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    let jobs = ops.jobs().await?;
    let undos = review_undos(ops, sid).await?;
    let mut turns = Vec::with_capacity(rows.len());
    for (turn, entry, at, open, paths) in rows.into_iter().rev() {
        let turn = turn as u64;
        let works = open > 0;
        let undo = match line(turn, &jobs, sid) {
            Some(line) => line,
            None => match reviewed(ops, sid, turn, &undos).await? {
                Some(line) => line,
                None if paths > 0 && !works => TurnUndo::Can,
                None => TurnUndo::None,
            },
        };
        turns.push(TurnLine {
            turn,
            entry: entry as u64,
            at,
            works,
            undo,
        });
    }
    Ok(Turns { turns })
}
