//! A flake's lifecycle. A flake is proved fixed only by green runs whose tree contains the fix commit; a git error is
//! no verdict ([`Touch::Unknown`]), never an empty change list.

//!
//! Store: the `flake` entity, `status` the state's word and `data.state` its fields (`runs`, `who`, `commit`, `since`,
//! `by`, `why`); `data` keeps the test's name and its failure count (`first_run`, `last_run`, `count`).

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, EntityNew, Home, Origin};

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

/// Whether a failing row's run touched the row's code: known from git, or unknown when git failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Touch {
    Touched,
    Untouched,
    /// Git failed (a removed worktree, a missing ref): no flake is opened from it.
    Unknown {
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Failing where nothing touched it, in RUNS.
    Open {
        runs: Vec<String>,
    },
    Owned {
        who: String,
    },
    /// Fixed at COMMIT by BY at SINCE; RUNS are the green runs since whose tree has the commit.
    Fixed {
        commit: String,
        since: f64,
        by: String,
        runs: Vec<String>,
    },
    Proved {
        commit: String,
        runs: Vec<String>,
    },
    WontFix {
        why: Reason,
    },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Open { .. } => "open",
            State::Owned { .. } => "owned",
            State::Fixed { .. } => "fixed",
            State::Proved { .. } => "proved",
            State::WontFix { .. } => "wontfix",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// RUN failed the row and TOUCH says whether it touched the row's code.
    Failed {
        run: String,
        touch: Touch,
    },
    Own {
        who: String,
    },
    Fixed {
        commit: String,
    },
    /// RUN passed the row; HAS_FIX: its tree contains the fix commit (`None`: git could not say). PROOF_RUNS such
    /// runs prove it (`work.flake-proof-runs`).
    Passed {
        run: String,
        has_fix: Option<bool>,
        proof_runs: u32,
    },
    WontFix {
        why: Reason,
    },
    /// The hub's timer: fixed with no proving run past `work.flake-proof-days`.
    Expire,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::Failed { .. } => "failed",
            Event::Own { .. } => "own",
            Event::Fixed { .. } => "fixed",
            Event::Passed { .. } => "passed",
            Event::WontFix { .. } => "wontfix",
            Event::Expire => "expire",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "open",
        event: "failed",
        to: &["open"],
    },
    Exit {
        from: "open",
        event: "own",
        to: &["owned"],
    },
    Exit {
        from: "open",
        event: "fixed",
        to: &["fixed"],
    },
    Exit {
        from: "open",
        event: "wontfix",
        to: &["wontfix"],
    },
    Exit {
        from: "owned",
        event: "failed",
        to: &["owned"],
    },
    Exit {
        from: "owned",
        event: "own",
        to: &["owned"],
    },
    Exit {
        from: "owned",
        event: "fixed",
        to: &["fixed"],
    },
    Exit {
        from: "owned",
        event: "wontfix",
        to: &["wontfix"],
    },
    // a failure after the fix goes back to its owner; the same run reported again (its `last_run`: a re-delivery of
    // evidence already counted, maybe from before the fix) changes nothing, here and from proved
    Exit {
        from: "fixed",
        event: "failed",
        to: &["owned", "fixed"],
    },
    Exit {
        from: "fixed",
        event: "passed",
        to: &["fixed", "proved"],
    },
    Exit {
        from: "fixed",
        event: "expire",
        to: &["owned"],
    },
    Exit {
        from: "fixed",
        event: "wontfix",
        to: &["wontfix"],
    },
    Exit {
        from: "proved",
        event: "failed",
        to: &["open", "proved"],
    },
    Exit {
        from: "wontfix",
        event: "failed",
        to: &["wontfix"],
    },
];

/// How long a fixed flake waits for its proving runs when no bound is given (`work.flake-proof-days`'s default).
pub const PROOF_SECS: f64 = 14.0 * 24.0 * 3600.0;

/// The keys of a flake's `data.state`.
const KEYS: &[&str] = &["runs", "who", "commit", "since", "by", "why"];

impl State {
    /// Who owns it: an owner, or who fixed it.
    pub fn owner(&self) -> Option<&str> {
        match self {
            State::Owned { who } => Some(who),
            State::Fixed { by, .. } => Some(by),
            _ => None,
        }
    }

    /// The fix commit, fixed or proved.
    pub fn commit(&self) -> Option<&str> {
        match self {
            State::Fixed { commit, .. } | State::Proved { commit, .. } => Some(commit),
            _ => None,
        }
    }

    fn fields(&self) -> Value {
        match self {
            State::Open { runs } => json!({ "runs": runs }),
            State::Owned { who } => json!({ "who": who }),
            State::Fixed {
                commit,
                since,
                by,
                runs,
            } => json!({ "commit": commit, "since": since, "by": by, "runs": runs }),
            State::Proved { commit, runs } => json!({ "commit": commit, "runs": runs }),
            State::WontFix { why } => json!({ "why": why.as_str() }),
        }
    }
}

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one.
pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let corrupt = |why: String| Corrupt {
        kind: "flake",
        id: id.to_owned(),
        word: status.to_owned(),
        why,
    };
    let st = &data["state"];
    let s = |k: &str| {
        st[k]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| corrupt(format!("no `{k}`")))
    };
    let runs = || -> Vec<String> {
        st["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    Ok(match status {
        "open" => State::Open { runs: runs() },
        "owned" => State::Owned { who: s("who")? },
        "fixed" => State::Fixed {
            commit: s("commit")?,
            since: st["since"]
                .as_f64()
                .ok_or_else(|| corrupt("no `since`".into()))?,
            by: s("by")?,
            runs: runs(),
        },
        "proved" => State::Proved {
            commit: s("commit")?,
            runs: runs(),
        },
        "wontfix" => State::WontFix {
            why: Reason::new(&s("why")?).map_err(|_| corrupt("an empty `why`".into()))?,
        },
        other => return Err(corrupt(format!("{other:?} is not a flake's state"))),
    })
}

/// A run or commit name: 1 to 500 bytes, no control character.
fn word(what: &str, v: &str) -> Result<(), Refused> {
    if v.is_empty() || v.len() > 500 || v.chars().any(char::is_control) {
        return Err(Refused::Store(urdr::graph::WriteError::Refused(format!(
            "a flake's {what} is a name of 1 to 500 bytes, not {v:?}"
        ))));
    }
    Ok(())
}

/// The flake of TEST's state, read from its row (`None`: TEST has no flake).
pub fn read(conn: &urdr::Connection, test: &str) -> Result<Option<State>, Refused> {
    let id = crate::write::flakes::flake_id(test);
    match super::row(conn, "flake", &id) {
        Ok((status, data)) => of(&id, &status, &data).map(Some).map_err(Refused::Corrupt),
        Err(Refused::Missing { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The flake of TEST after EVENT by CALLER, in TX (a first untouched failure opens it): the one writer of its state.
/// `None` when the event makes no flake (a touched or unknown failure of a test with none).
pub fn transition(
    tx: &mut Tx<'_>,
    test: &str,
    event: Event,
    caller: &Caller,
) -> Result<Option<State>, Refused> {
    let now = tx.at();
    write(tx, test, event, caller, now, PROOF_SECS)
}

/// [`transition`] at NOW, an `Expire` firing when a fixed flake is older than BOUND seconds.
fn write(
    tx: &mut Tx<'_>,
    test: &str,
    event: Event,
    caller: &Caller,
    now: f64,
    bound: f64,
) -> Result<Option<State>, Refused> {
    word("test", test)?;
    let id = crate::write::flakes::flake_id(test);
    let Some(e) =
        entity::by_id(tx.sql(), &id)?.filter(|e| e.kind == "flake" && e.retired_tx.is_none())
    else {
        // no flake yet: only a failure nothing touched opens one
        let Event::Failed {
            run,
            touch: Touch::Untouched,
        } = event
        else {
            return Ok(None);
        };
        word("run", &run)?;
        let state = State::Open {
            runs: vec![run.clone()],
        };
        entity::create(
            tx,
            EntityNew {
                id,
                kind: "flake".into(),
                home: Home::HUB,
                title: Some(format!("flaky: {test}")),
                status: Some(state.word().into()),
                body: None,
                priority: None,
                assignee: None,
                data: json!({"test": test, "first_run": run, "last_run": run, "count": 1,
                             "state": super::state_patch(KEYS, state.fields())}),
                origin: Origin::Recorded,
                source: None,
            },
        )?;
        return Ok(Some(state));
    };
    let from = of(&id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)?;
    super::exit(EXITS, "flake", from.word(), event.word())?;
    let mut counts = None;
    let to = match (&from, event) {
        (_, Event::Failed { touch, .. }) if touch != Touch::Untouched => return Ok(Some(from)),
        (_, Event::Failed { run, .. }) => {
            word("run", &run)?;
            if e.data["last_run"].as_str() == Some(run.as_str()) {
                return Ok(Some(from));
            }
            let count = e.data["count"].as_u64().unwrap_or(0) + 1;
            counts = Some(json!({ "last_run": run, "count": count }));
            match &from {
                State::Open { runs } => {
                    let mut runs = runs.clone();
                    runs.push(run);
                    State::Open { runs }
                }
                State::Fixed { by, .. } => State::Owned { who: by.clone() },
                State::Proved { .. } => State::Open { runs: vec![run] },
                other => other.clone(),
            }
        }
        (_, Event::Own { who }) => {
            word("owner", &who)?;
            State::Owned { who }
        }
        (_, Event::Fixed { commit }) => {
            word("commit", &commit)?;
            State::Fixed {
                commit,
                since: now,
                by: from.owner().unwrap_or(&caller.actor).to_owned(),
                runs: Vec::new(),
            }
        }
        (
            State::Fixed {
                commit,
                since,
                by,
                runs,
            },
            Event::Passed {
                run,
                has_fix,
                proof_runs,
            },
        ) => {
            // a run whose tree may not have the fix proves nothing
            if has_fix != Some(true) || runs.contains(&run) {
                return Ok(Some(from));
            }
            let mut runs = runs.clone();
            runs.push(run);
            if runs.len() >= proof_runs.max(1) as usize {
                State::Proved {
                    commit: commit.clone(),
                    runs,
                }
            } else {
                State::Fixed {
                    commit: commit.clone(),
                    since: *since,
                    by: by.clone(),
                    runs,
                }
            }
        }
        (_, Event::WontFix { why }) => State::WontFix { why },
        (State::Fixed { since, by, .. }, Event::Expire) => {
            if now < since + bound {
                return Err(Refused::NotYet {
                    until: since + bound,
                });
            }
            State::Owned { who: by.clone() }
        }
        (_, other) => {
            return Err(Refused::NoExit {
                kind: "flake",
                from: from.word(),
                event: other.word(),
            });
        }
    };
    let mut patch = json!({ "state": super::state_patch(KEYS, to.fields()) });
    if let Some(Value::Object(c)) = counts
        && let Value::Object(p) = &mut patch
    {
        p.extend(c);
    }
    if to != from || patch.get("count").is_some() {
        entity::update(
            tx,
            e.n,
            None,
            Changes {
                status: Some(Some(to.word().into())),
                data_patch: Some(patch),
                ..Changes::default()
            },
        )?;
    }
    Ok(Some(to))
}

/// At the hub's start and on its timer (from the store only): a fixed flake with no proving run within BOUND seconds
/// (`work.flake-proof-days`) goes back to its owner, unproved. Running it twice changes nothing. How many moved.
pub fn on_start(tx: &mut Tx<'_>, now: f64, bound: f64) -> Result<usize, Refused> {
    let tests: Vec<(String, String)> = {
        let mut st = tx.sql().prepare(
            "select id, coalesce(json_extract(data, '$.test'), '') from entity \
             where kind = 'flake' and retired_tx is null and status = 'fixed' order by n",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    let caller = super::caller_of(tx);
    let mut moved = 0;
    for (id, test) in tests {
        let e = super::live(tx.sql(), "flake", &id)?;
        match of(&id, e.status.as_deref().unwrap_or(""), &e.data) {
            Ok(State::Fixed { since, .. }) if now >= since + bound => {
                write(tx, &test, Event::Expire, &caller, now, bound)?;
                moved += 1;
            }
            Ok(_) => {}
            Err(c) => tracing::warn!("{}", Refused::Corrupt(c)),
        }
    }
    Ok(moved)
}
