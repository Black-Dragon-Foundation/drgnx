//! The overlap forecast (work tracking §5.4; `docs/develop/coordination.md`, "Overlap"): `graph_read op=overlap`.
//! Two sides (a plan, a lane or a branch) are compared by the paths each touches:
//! - **now**: what its branch changed against its base (`git diff --name-only BASE...BRANCH`; a branch side's base is
//!   its repository's `HEAD`), and a lane's uncommitted files;
//! - **future**: the `**Files:**` of a plan's tasks still to do (a lane's: those under what it owns).
//!
//! Every path goes through the `move` records first (`stjorn::records::moves`): a file a ledger moved is compared at its
//! new path.  A path both sides touch is shared: `trivial` when it is generated or append-only (`methods.json`,
//! `class-matrix.json`, `hub.md`, `Cargo.lock`, a `lib.rs` whose changes on both branches are `mod` lines only), else a
//! `conflict`.

use norn::store::{CoordDb, CoordError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use stjorn::records::moves::{self, MoveRec};

/// One side of the forecast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Side {
    /// A plan's head entity.
    Plan(String),
    /// A lane entity.
    Lane(String),
    Branch {
        repo: PathBuf,
        name: String,
    },
}

/// How a side touches a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Use {
    Now {
        branch: String,
    },
    Uncommitted {
        worktree: String,
    },
    Future {
        task: String,
    },
    /// A path the side names by its old name: a ledger moved it.
    Moved {
        from: String,
        to: String,
        wave: String,
    },
}

impl Use {
    /// As `graph_read` answers it: `{use, …}`.
    pub fn to_json(&self) -> Value {
        match self {
            Use::Now { branch } => json!({"use": "now", "branch": branch}),
            Use::Uncommitted { worktree } => json!({"use": "uncommitted", "worktree": worktree}),
            Use::Future { task } => json!({"use": "future", "task": task}),
            Use::Moved { from, to, wave } => {
                json!({"use": "moved", "from": from, "to": to, "wave": wave})
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Trivial,
    Conflict,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Trivial => "trivial",
            Verdict::Conflict => "conflict",
        }
    }
}

/// A path both sides touch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    pub path: String,
    pub a: Use,
    pub b: Use,
    pub verdict: Verdict,
}

impl Shared {
    /// As `graph_read` answers it: `{path, a, b, verdict}`.
    pub fn to_json(&self) -> Value {
        json!({"path": self.path, "a": self.a.to_json(), "b": self.b.to_json(), "verdict": self.verdict.word()})
    }
}

/// The file names that are generated or append-only: two branches touching one merge without a conflict of meaning.
const TRIVIAL: [&str; 4] = ["methods.json", "class-matrix.json", "hub.md", "Cargo.lock"];

/// S as a side: `plan:…` and `lane:…` are entities, `branch:NAME` a branch of REPO.
pub fn side_of(s: &str, repo: Option<&Path>) -> villa::Result<Side> {
    if let Some(name) = s.strip_prefix("branch:") {
        let repo = repo.ok_or_else(|| {
            villa::Error::invalid(format!("{s}: a branch side needs its repository (path)"))
        })?;
        return Ok(Side::Branch {
            repo: repo.to_path_buf(),
            name: name.to_owned(),
        });
    }
    if s.starts_with("lane:") {
        return Ok(Side::Lane(s.to_owned()));
    }
    if s.starts_with("plan:") {
        return Ok(Side::Plan(s.to_owned()));
    }
    Err(villa::Error::invalid(format!(
        "an overlap side is plan:…, lane:… or branch:NAME, not {s:?}"
    )))
}

/// One path a side touches, and how; NOW names the repository, base and branch of a `Now` use (the `lib.rs` check).
#[derive(Clone, Debug)]
struct Touch {
    path: String,
    how: Use,
    now: Option<(PathBuf, String, String)>,
}

fn internal(e: CoordError) -> villa::Error {
    villa::Error::internal(e.to_string())
}

/// The statuses whose task's files are still to come.
fn to_do(status: &str) -> bool {
    !matches!(
        status,
        "done" | "dropped" | "accepted" | "superseded" | "in-review"
    )
}

/// The `Files:` of PLAN's tasks still to do: (task id, path).
fn future_of(c: &urdr::Connection, plan: &str) -> Result<Vec<(String, String)>, CoordError> {
    let mut st = c.prepare(
        "select t.id, coalesce(t.status, 'open'), t.data from entity p join entity t \
         on json_extract(t.data, '$.records.file') = json_extract(p.data, '$.records.file') \
         where p.id = ?1 and t.kind = 'task' and t.retired_tx is null order by t.n",
    )?;
    let rows: Vec<(String, String, String)> = st
        .query_map([plan], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, status, data) in rows {
        if !to_do(&status) {
            continue;
        }
        let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        for p in d["files"].as_array().into_iter().flatten() {
            if let Some(p) = p.as_str() {
                out.push((id.clone(), p.to_owned()));
            }
        }
    }
    Ok(out)
}

/// The paths SIDE touches, before the moves.
async fn touches(db: &CoordDb, side: &Side) -> villa::Result<Vec<Touch>> {
    match side {
        Side::Branch { repo, name } => {
            let (r, n) = (repo.clone(), name.clone());
            crate::clock::blocking(move |b| now_of(b, &r, "HEAD", &n, None))
                .await
                .map_err(|e| villa::Error::internal(format!("git: {e}")))
        }
        Side::Lane(id) => {
            let i = id.clone();
            let lane = db
                .read(move |c| Ok(norn::write::lanes::get(c, &i)?))
                .await
                .map_err(internal)?
                .ok_or_else(|| villa::Error::invalid(format!("no lane {id}")))?;
            let plan = lane.plan.clone();
            let future = db
                .read(move |c| future_of(c, &plan))
                .await
                .map_err(internal)?;
            let owned = |p: &str| {
                lane.owns.is_empty()
                    || lane
                        .owns
                        .iter()
                        .any(|o| p == o || p.starts_with(o.as_str()))
            };
            let mut out: Vec<Touch> = future
                .into_iter()
                .filter(|(_, p)| owned(p))
                .map(|(task, path)| Touch {
                    path,
                    how: Use::Future { task },
                    now: None,
                })
                .collect();
            let l = lane.clone();
            let now = crate::clock::blocking(move |b| {
                let wt = PathBuf::from(&l.worktree);
                now_of(b, &wt, &l.base, &l.branch, Some(&l.worktree))
            })
            .await
            .map_err(|e| villa::Error::internal(format!("git: {e}")))?;
            out.extend(now);
            Ok(out)
        }
        Side::Plan(id) => {
            let i = id.clone();
            let (future, lanes) = db
                .read(move |c| Ok((future_of(c, &i)?, norn::write::lanes::list(c, Some(&i))?)))
                .await
                .map_err(internal)?;
            let mut out: Vec<Touch> = future
                .into_iter()
                .map(|(task, path)| Touch {
                    path,
                    how: Use::Future { task },
                    now: None,
                })
                .collect();
            for l in lanes {
                let now = crate::clock::blocking(move |b| {
                    let wt = PathBuf::from(&l.worktree);
                    now_of(b, &wt, &l.base, &l.branch, Some(&l.worktree))
                })
                .await
                .map_err(|e| villa::Error::internal(format!("git: {e}")))?;
                out.extend(now);
            }
            Ok(out)
        }
    }
}

/// What BRANCH changed against BASE in REPO, and (WORKTREE) what is uncommitted there.
fn now_of(
    b: &saman::Blocking,
    repo: &Path,
    base: &str,
    branch: &str,
    worktree: Option<&str>,
) -> Vec<Touch> {
    let mut out: Vec<Touch> = stjorn::lanes::changed(b, repo, base, branch)
        .unwrap_or_default()
        .into_iter()
        .map(|path| Touch {
            path,
            how: Use::Now {
                branch: branch.to_owned(),
            },
            now: Some((repo.to_path_buf(), base.to_owned(), branch.to_owned())),
        })
        .collect();
    if let Some(wt) = worktree {
        out.extend(
            stjorn::lanes::uncommitted(b, repo)
                .into_iter()
                .map(|path| Touch {
                    path,
                    how: Use::Uncommitted {
                        worktree: wt.to_owned(),
                    },
                    now: None,
                }),
        );
    }
    out
}

/// T at its path after the moves MOVES: a path a move starts from (or a file under a moved folder) is at its new
/// path, its use the move.
fn moved(t: Touch, moves: &[MoveRec]) -> Touch {
    let to = moves.iter().find_map(|m| {
        if t.path == m.from {
            Some((m, m.to.clone()))
        } else if m.from.ends_with('/') {
            let rest = t.path.strip_prefix(m.from.as_str())?;
            let base = if m.to.ends_with('/') {
                m.to.clone()
            } else {
                format!("{}/", m.to)
            };
            Some((m, format!("{base}{rest}")))
        } else {
            None
        }
    });
    match to {
        // the old path's diff no longer says what the new one holds: no `lib.rs` exception for a moved file
        Some((m, path)) => Touch {
            path,
            how: Use::Moved {
                from: m.from.clone(),
                to: m.to.clone(),
                wave: m.wave.clone(),
            },
            now: None,
        },
        None => t,
    }
}

/// Whether the change to PATH on the branch of NOW is `mod` lines only.
fn mod_lines_only(b: &saman::Blocking, path: &str, now: &(PathBuf, String, String)) -> bool {
    let (repo, base, branch) = now;
    let Some(diff) = stjorn::lanes::diff_of(b, repo, base, branch, path) else {
        return false;
    };
    diff.lines()
        .filter(|l| {
            (l.starts_with('+') || l.starts_with('-'))
                && !l.starts_with("+++")
                && !l.starts_with("---")
        })
        .all(|l| {
            let t = l[1..].trim();
            t.is_empty()
                || t.starts_with("mod ")
                || t.starts_with("pub mod ")
                || t.starts_with("pub(crate) mod ")
        })
}

fn verdict(b2: &saman::Blocking, path: &str, a: &Touch, b: &Touch) -> Verdict {
    let name = path.rsplit('/').next().unwrap_or(path);
    if TRIVIAL.contains(&name) {
        return Verdict::Trivial;
    }
    if name == "lib.rs"
        && let (Some(na), Some(nb)) = (&a.now, &b.now)
        && mod_lines_only(b2, path, na)
        && mod_lines_only(b2, path, nb)
    {
        return Verdict::Trivial;
    }
    Verdict::Conflict
}

/// The paths A and B both touch, now or later, after the moves: in path order, each once (the first use of each side).
pub async fn overlap(db: &CoordDb, a: Side, b: Side) -> villa::Result<Vec<Shared>> {
    let moves = db.read(moves::list).await.map_err(internal)?;
    let ta: Vec<Touch> = touches(db, &a)
        .await?
        .into_iter()
        .map(|t| moved(t, &moves))
        .collect();
    let tb: Vec<Touch> = touches(db, &b)
        .await?
        .into_iter()
        .map(|t| moved(t, &moves))
        .collect();
    // the verdicts read the files (a `lib.rs` of mod lines only): on the clock's blocking pool
    crate::clock::blocking(move |bk| {
        let mut out: Vec<Shared> = Vec::new();
        for x in &ta {
            if out.iter().any(|s| s.path == x.path) {
                continue;
            }
            if let Some(y) = tb.iter().find(|y| y.path == x.path) {
                out.push(Shared {
                    path: x.path.clone(),
                    a: x.how.clone(),
                    b: y.how.clone(),
                    verdict: verdict(bk, &x.path, x, y),
                });
            }
        }
        out.sort_by(|p, q| p.path.cmp(&q.path));
        out
    })
    .await
    .map_err(internal)
}

#[cfg(test)]
mod tests;
