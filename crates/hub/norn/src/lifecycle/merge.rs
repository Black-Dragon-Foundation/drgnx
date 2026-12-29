//! A merge's lifecycle. A merge is keyed by its [`Pair`] and a generation: queuing a pair that landed or was refused
//! starts a new generation, and the old one stays as it ended. Landing and refusing send the one notice to every
//! task waiting on it.

//!
//! Store: the `merge` entity, `status` the state's word, `data.state` its fields (`head`, `run`, `since`, `sha`,
//! `at`, `why`); `data` keeps the pair (`repo`, `branch`, `target`), `generation`, `tasks`, `waits_for`, `position`
//! and, for the queue's readers, `head` and `gate_run`.

use serde_json::{Value, json};
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, EntityNew, Home, Origin};

use super::{Corrupt, Exit, Reason, Refused};
use crate::scope::Caller;

/// How long a merge may stay gating or ready when no bound is given (`work.merge-timeout`'s default): a day.
pub const TIMEOUT_SECS: f64 = 24.0 * 3600.0;

/// The keys of a merge's `data.state`.
const KEYS: &[&str] = &["head", "run", "since", "sha", "at", "why"];

/// A refusal of the queue's rules, in the words the queue's tools answer.
fn rule(text: String) -> Refused {
    Refused::Store(urdr::graph::WriteError::Refused(text))
}

/// What a merge is of: a branch of one repository into a target.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pair {
    /// The repository's id (its common git dir's), so two repositories never share a merge.
    pub repo: String,
    pub branch: String,
    pub target: String,
}

/// Why a merge left the queue without landing.
#[derive(Clone, Debug, PartialEq)]
pub enum RefuseWhy {
    /// Someone refused it, with a reason.
    Manual(Reason),
    BranchGone,
    /// Its target is not a watched integration branch, so it could never land.
    TargetNotWatched,
    /// A newer generation of the same key replaced it.
    Superseded,
    /// Its gate run was red.
    GateRed {
        run: String,
    },
    /// It stayed gating or ready past `work.merge-timeout`.
    Timeout,
}

impl RefuseWhy {
    fn to_json(&self) -> Value {
        match self {
            RefuseWhy::Manual(r) => json!(["manual", r.as_str()]),
            RefuseWhy::BranchGone => json!(["branch-gone"]),
            RefuseWhy::TargetNotWatched => json!(["target-not-watched"]),
            RefuseWhy::Superseded => json!(["superseded"]),
            RefuseWhy::GateRed { run } => json!(["gate-red", run]),
            RefuseWhy::Timeout => json!(["timeout"]),
        }
    }

    fn of_json(v: &Value) -> Option<RefuseWhy> {
        let a = v.as_array()?;
        let s = |i: usize| a.get(i).and_then(Value::as_str);
        Some(match s(0)? {
            "manual" => RefuseWhy::Manual(Reason::new(s(1)?).ok()?),
            "branch-gone" => RefuseWhy::BranchGone,
            "target-not-watched" => RefuseWhy::TargetNotWatched,
            "superseded" => RefuseWhy::Superseded,
            "gate-red" => RefuseWhy::GateRed {
                run: s(1)?.to_owned(),
            },
            "timeout" => RefuseWhy::Timeout,
            _ => return None,
        })
    }

    /// The reason as the queue shows it.
    pub fn text(&self) -> String {
        match self {
            RefuseWhy::Manual(r) => r.as_str().to_owned(),
            RefuseWhy::BranchGone => "its branch is gone".into(),
            RefuseWhy::TargetNotWatched => {
                "its target is not an integration branch, so it could never land".into()
            }
            RefuseWhy::Superseded => "a newer merge of the branch replaced it".into(),
            RefuseWhy::GateRed { run } => format!("its gate run {run} was red"),
            RefuseWhy::Timeout => "it stayed gating or ready past its time".into(),
        }
    }
}

/// A merge's state.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Queued {
        head: String,
    },
    Gating {
        head: String,
        run: String,
        since: f64,
    },
    Ready {
        head: String,
        run: String,
        since: f64,
    },
    Landed {
        sha: String,
        at: f64,
    },
    Refused {
        why: RefuseWhy,
    },
}

impl State {
    pub fn word(&self) -> &'static str {
        match self {
            State::Queued { .. } => "queued",
            State::Gating { .. } => "gating",
            State::Ready { .. } => "ready",
            State::Landed { .. } => "landed",
            State::Refused { .. } => "refused",
        }
    }

    /// Whether it is still in the queue.
    pub fn open(&self) -> bool {
        !matches!(self, State::Landed { .. } | State::Refused { .. })
    }

    /// The head it is at, while open.
    pub fn head(&self) -> Option<&str> {
        match self {
            State::Queued { head } | State::Gating { head, .. } | State::Ready { head, .. } => {
                Some(head)
            }
            _ => None,
        }
    }

    fn fields(&self) -> Value {
        match self {
            State::Queued { head } => json!({ "head": head }),
            State::Gating { head, run, since } | State::Ready { head, run, since } => {
                json!({ "head": head, "run": run, "since": since })
            }
            State::Landed { sha, at } => json!({ "sha": sha, "at": at }),
            State::Refused { why } => json!({ "why": why.to_json() }),
        }
    }
}

/// Something that happens to a merge.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The branch moved to HEAD: a gating or ready merge goes back to queued.
    HeadMoved {
        head: String,
    },
    /// Its gate RUN started on the current head.
    Gate {
        run: String,
    },
    /// RUN was green on the current head.
    Green {
        run: String,
    },
    /// It landed in its target at SHA (the ref watcher's).
    Land {
        sha: String,
        at: f64,
    },
    Refuse {
        why: RefuseWhy,
    },
    /// The hub's timer: gating or ready past its bound.
    Expire,
}

impl Event {
    pub fn word(&self) -> &'static str {
        match self {
            Event::HeadMoved { .. } => "head-moved",
            Event::Gate { .. } => "gate",
            Event::Green { .. } => "green",
            Event::Land { .. } => "land",
            Event::Refuse { .. } => "refuse",
            Event::Expire => "expire",
        }
    }
}

pub const EXITS: &[Exit] = &[
    Exit {
        from: "queued",
        event: "head-moved",
        to: &["queued"],
    },
    Exit {
        from: "queued",
        event: "gate",
        to: &["gating"],
    },
    Exit {
        from: "queued",
        event: "land",
        to: &["landed"],
    },
    Exit {
        from: "queued",
        event: "refuse",
        to: &["refused"],
    },
    Exit {
        from: "gating",
        event: "head-moved",
        to: &["queued"],
    },
    Exit {
        from: "gating",
        event: "green",
        to: &["ready"],
    },
    Exit {
        from: "gating",
        event: "land",
        to: &["landed"],
    },
    Exit {
        from: "gating",
        event: "refuse",
        to: &["refused"],
    },
    Exit {
        from: "gating",
        event: "expire",
        to: &["refused"],
    },
    Exit {
        from: "ready",
        event: "head-moved",
        to: &["queued"],
    },
    Exit {
        from: "ready",
        event: "land",
        to: &["landed"],
    },
    Exit {
        from: "ready",
        event: "refuse",
        to: &["refused"],
    },
    Exit {
        from: "ready",
        event: "expire",
        to: &["refused"],
    },
];

/// The merge's id: PAIR's generation GENERATION (`merge:<12 hex of the pair>-<generation>`).
pub fn merge_id(pair: &Pair, generation: u32) -> String {
    use sha1::{Digest, Sha1};
    let hex: String = Sha1::digest(format!("{}\0{}\0{}", pair.repo, pair.branch, pair.target))
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("merge:{hex}-{generation}")
}

/// The row's `status` and `data` as a state; [`Corrupt`] when they are not one.
pub fn of(id: &str, status: &str, data: &Value) -> Result<State, Corrupt> {
    let corrupt = |why: String| Corrupt {
        kind: "merge",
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
    let f = |k: &str| st[k].as_f64().ok_or_else(|| corrupt(format!("no `{k}`")));
    Ok(match status {
        "queued" => State::Queued { head: s("head")? },
        "gating" => State::Gating {
            head: s("head")?,
            run: s("run")?,
            since: f("since")?,
        },
        "ready" => State::Ready {
            head: s("head")?,
            run: s("run")?,
            since: f("since")?,
        },
        "landed" => State::Landed {
            sha: s("sha")?,
            at: f("at")?,
        },
        "refused" => State::Refused {
            why: RefuseWhy::of_json(&st["why"]).ok_or_else(|| corrupt("no `why`".into()))?,
        },
        other => return Err(corrupt(format!("{other:?} is not a merge's state"))),
    })
}

/// Merge ID's state, read from its row.
pub fn read(conn: &urdr::Connection, id: &str) -> Result<State, Refused> {
    let (status, data) = super::row(conn, "merge", id)?;
    of(id, &status, &data).map_err(Refused::Corrupt)
}

/// A word of at most 200 bytes with no control character (a branch, a sha, an id).
fn word(what: &str, v: &str) -> Result<(), Refused> {
    if v.is_empty() || v.len() > 200 || v.chars().any(char::is_control) {
        return Err(rule(format!(
            "a merge's {what} is a name of 1 to 200 bytes, not {v:?}"
        )));
    }
    Ok(())
}

/// The live merges of PAIR, as (id, generation, open), newest generation first.
fn generations(conn: &urdr::Connection, pair: &Pair) -> Result<Vec<(String, u32, bool)>, Refused> {
    let mut st = conn.prepare(
        "select id, coalesce(json_extract(data, '$.generation'), 0), status from entity \
         where kind = 'merge' and retired_tx is null and json_extract(data, '$.repo') = ?1 \
         and json_extract(data, '$.branch') = ?2 and json_extract(data, '$.target') = ?3 \
         order by 2 desc",
    )?;
    let rows = st
        .query_map((&pair.repo, &pair.branch, &pair.target), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, g, s)| {
            let open = !matches!(s.as_deref(), Some("landed" | "refused"));
            (id, u32::try_from(g).unwrap_or(0), open)
        })
        .collect())
}

/// The open merges' ids in position order.
pub(crate) fn open_ids(conn: &urdr::Connection) -> Result<Vec<String>, urdr::SqliteError> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'merge' and retired_tx is null \
         and status in ('queued', 'gating', 'ready') \
         order by coalesce(json_extract(data, '$.position'), 0), n",
    )?;
    st.query_map([], |r| r.get(0))?.collect()
}

/// The open merges numbered 1.. in the order IDS gives (a merge's place, not its state).
pub(crate) fn renumber(tx: &mut Tx<'_>, ids: &[String]) -> Result<(), Refused> {
    for (i, id) in ids.iter().enumerate() {
        let e = super::live(tx.sql(), "merge", id)?;
        let p = i as u64 + 1;
        if e.data["position"].as_u64() != Some(p) {
            entity::update(
                tx,
                e.n,
                None,
                Changes {
                    data_patch: Some(json!({ "position": p })),
                    ..Changes::default()
                },
            )?;
        }
    }
    Ok(())
}

/// Queue PAIR at HEAD carrying TASKS, after the merges WAITS_FOR: a new merge, a new generation when PAIR's latest
/// landed or was refused (the old one stays as it ended); refused while one is open. A target that is not one of
/// WATCHED (the integration branches) could never land: the merge is made `Refused{TargetNotWatched}` at once. Its
/// id.
pub fn queue(
    tx: &mut Tx<'_>,
    pair: &Pair,
    head: &str,
    tasks: &[String],
    watched: &[String],
    caller: &Caller,
) -> Result<String, Refused> {
    queue_after(tx, pair, head, tasks, &[], watched, caller)
}

/// The project of a merge: its first task's, else the one bound at its repository (the folder that holds the common
/// git dir), else the hub's (the queue of a repository that no project is bound for).
fn home_of(tx: &Tx<'_>, pair: &Pair, tasks: &[String]) -> Result<Home, Refused> {
    for t in tasks {
        if let Some(e) = entity::by_id(tx.sql(), t)? {
            return Ok(Home::like(&e));
        }
    }
    let checkout = std::path::Path::new(&pair.repo).parent();
    let bound = match checkout {
        Some(dir) => crate::project::at(tx.sql(), dir)?,
        None => None,
    };
    Ok(bound.map_or(Home::HUB, Home::project))
}

/// [`queue`] with the merges WAITS_FOR that land first (each a live merge).
pub fn queue_after(
    tx: &mut Tx<'_>,
    pair: &Pair,
    head: &str,
    tasks: &[String],
    waits_for: &[String],
    watched: &[String],
    // who queued it is the tx's author (`entity_hist`); the queue's door checks the role
    _caller: &Caller,
) -> Result<String, Refused> {
    word("repository", &pair.repo)?;
    word("branch", &pair.branch)?;
    word("target", &pair.target)?;
    word("head", head)?;
    for t in tasks {
        if !entity::by_id(tx.sql(), t)?.is_some_and(|e| e.kind == "task" && e.retired_tx.is_none())
        {
            return Err(Refused::BadTarget {
                what: "task",
                id: t.clone(),
            });
        }
    }
    for w in waits_for {
        super::live(tx.sql(), "merge", w).map_err(|_| Refused::BadTarget {
            what: "merge",
            id: w.clone(),
        })?;
    }
    let gens = generations(tx.sql(), pair)?;
    if let Some((id, _, true)) = gens.first() {
        return Err(rule(format!(
            "{} into {} is in the queue already ({id})",
            pair.branch, pair.target
        )));
    }
    let generation = gens.first().map_or(1, |(_, g, _)| g + 1);
    let id = merge_id(pair, generation);
    let state = if watched.contains(&pair.target) {
        State::Queued {
            head: head.to_owned(),
        }
    } else {
        State::Refused {
            why: RefuseWhy::TargetNotWatched,
        }
    };
    let position = if state.open() {
        open_ids(tx.sql())?.len() + 1
    } else {
        0
    };
    entity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: "merge".into(),
            home: home_of(tx, pair, tasks)?,
            title: Some(format!("{} into {}", pair.branch, pair.target)),
            status: Some(state.word().into()),
            body: None,
            priority: None,
            assignee: None,
            data: json!({
                "repo": pair.repo, "branch": pair.branch, "target": pair.target, "generation": generation,
                "tasks": tasks, "waits_for": waits_for, "position": position,
                "state": super::state_patch(KEYS, state.fields()),
            }),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    Ok(id)
}

/// Merge ID after EVENT by CALLER, in TX: the one writer of a merge's state.
pub fn transition(
    tx: &mut Tx<'_>,
    id: &str,
    event: Event,
    caller: &Caller,
) -> Result<State, Refused> {
    let now = tx.at();
    write(tx, id, event, caller, now, TIMEOUT_SECS)
}

/// [`transition`] at NOW, an `Expire` firing when the state is older than BOUND seconds.
fn write(
    tx: &mut Tx<'_>,
    id: &str,
    ev: Event,
    caller: &Caller,
    now: f64,
    bound: f64,
) -> Result<State, Refused> {
    let e = super::live(tx.sql(), "merge", id)?;
    let from = of(id, e.status.as_deref().unwrap_or(""), &e.data).map_err(Refused::Corrupt)?;
    let word = ev.word();
    let to_words = super::exit(EXITS, "merge", from.word(), word)?;
    let to = match (&from, ev) {
        (_, Event::HeadMoved { head }) => {
            self::word("head", &head)?;
            State::Queued { head }
        }
        (State::Queued { head }, Event::Gate { run }) => {
            self::word("run", &run)?;
            State::Gating {
                head: head.clone(),
                run,
                since: now,
            }
        }
        (State::Gating { head, .. }, Event::Green { run }) => {
            let green = entity::by_id(tx.sql(), &run)?
                .filter(|r| r.kind == "run" && r.retired_tx.is_none())
                .is_some_and(|r| {
                    r.data["verdict"].as_str() == Some("pass")
                        && r.data["commit"].as_str() == Some(head.as_str())
                });
            if !green {
                return Err(rule(format!(
                    "{id} is ready only with a green run on its head {head}; {run} is not one"
                )));
            }
            State::Ready {
                head: head.clone(),
                run,
                since: now,
            }
        }
        (_, Event::Land { sha, at }) => {
            self::word("sha", &sha)?;
            State::Landed { sha, at }
        }
        (_, Event::Refuse { why }) => State::Refused { why },
        (State::Gating { since, .. } | State::Ready { since, .. }, Event::Expire) => {
            if now < since + bound {
                return Err(Refused::NotYet {
                    until: since + bound,
                });
            }
            State::Refused {
                why: RefuseWhy::Timeout,
            }
        }
        (_, other) => {
            return Err(Refused::NoExit {
                kind: "merge",
                from: from.word(),
                event: other.word(),
            });
        }
    };
    debug_assert!(to_words.contains(&to.word()));
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            status: Some(Some(to.word().into())),
            data_patch: Some(json!({ "state": super::state_patch(KEYS, to.fields()) })),
            ..Changes::default()
        },
    )?;
    if !to.open() {
        renumber(tx, &open_ids(tx.sql())?)?;
        ended(tx, caller, &e, &to)?;
    }
    Ok(to)
}

/// Merge E ended as TO: the one notice to every task waiting on it. A task whose state waits on its landing opens
/// again (its wait is over, landed or not); each task a `blocks … wait landed` link holds on a task it carries is
/// told it is ready, when it landed and the task is ready now.
fn ended(
    tx: &mut Tx<'_>,
    caller: &Caller,
    e: &urdr::graph::entity::Ent,
    to: &State,
) -> Result<(), Refused> {
    for w in super::task::waiting_on(tx.sql(), "landed", &e.id)? {
        super::task::transition(tx, &w, super::task::Event::WaitCleared, caller)?;
    }
    let State::Landed { sha, .. } = to else {
        return Ok(());
    };
    let cleared = crate::tracker::notices::Cleared::Landed {
        target: e.data["target"].as_str().unwrap_or("").to_owned(),
        sha: sha.clone(),
    };
    let tasks: Vec<String> = e.data["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    for task in tasks {
        let Some(b) = entity::by_id(tx.sql(), &task)? else {
            continue;
        };
        let deps: Vec<i64> = {
            let mut st = tx.sql().prepare(
                "select dst from link where src = ?1 and kind = 'blocks' and tx_to = ?2 \
                 and json_extract(data, '$.wait') = 'landed' order by dst",
            )?;
            st.query_map((b.n, urdr::graph::schema::SENTINEL), |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        for d in deps {
            if super::task::ready(tx.sql(), d, tx.at())? {
                crate::tracker::notices::wait_cleared(tx, caller, b.n, d, &cleared)?;
            }
        }
    }
    Ok(())
}

/// At the hub's start and on its timer (from the store only): a gating or ready merge older than BOUND seconds
/// (`TIMEOUT_SECS`) is refused (`Timeout`). A queued merge waits on its manager and has no bound. A row that cannot
/// be read is reported and left. Running it twice changes nothing. The number of merges it moved.
pub fn on_start(tx: &mut Tx<'_>, now: f64, bound: f64) -> Result<usize, Refused> {
    let ids: Vec<String> = {
        let mut st = tx.sql().prepare(
            "select id from entity where kind = 'merge' and retired_tx is null \
             and status in ('gating', 'ready') order by n",
        )?;
        st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    let caller = super::caller_of(tx);
    let mut moved = 0;
    for id in ids {
        match read(tx.sql(), &id) {
            Ok(State::Gating { since, .. } | State::Ready { since, .. })
                if now >= since + bound =>
            {
                write(tx, &id, Event::Expire, &caller, now, bound)?;
                moved += 1;
            }
            Ok(_) => {}
            Err(Refused::Corrupt(c)) => tracing::warn!("{}", Refused::Corrupt(c)),
            Err(e) => return Err(e),
        }
    }
    Ok(moved)
}
