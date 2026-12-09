//! A lane's resume brief (work tracking §5.5; `docs/develop/coordination.md`, "Lanes"): what an agent that picks the
//! lane up needs first, from its records: the plan and the wave, the branch and the worktree with its head and the
//! uncommitted count, the last run and its verdict, the task and the next step, the waits, the lane's last 10 notes and
//! the paths it owns.  `lane_read` (an outside agent) and `ratatoskr lane brief` show it.

use norn::store::{CoordDb, CoordError};
use norn::write::lanes::{self, Lane};
use urdr::graph::entity;

/// What the brief says, read from the graph.
struct Facts {
    lane: Lane,
    plan: String,
    wave: Option<String>,
    task: Option<String>,
    run: Option<(String, String)>,
    notes: Vec<String>,
}

/// The title of entity ID, or its id.
fn title_of(c: &urdr::Connection, id: &str) -> Result<String, CoordError> {
    Ok(entity::by_id(c, id)?
        .and_then(|e| e.title)
        .unwrap_or_else(|| id.to_owned()))
}

/// The wave of the plan file PATH that holds task NUMBER.
fn wave_of(b: &saman::Blocking, path: &str, number: &str) -> Option<String> {
    let text = eitri::fs::read_to_string(b, std::path::Path::new(path)).ok()?;
    let plan = saga::record::parse_plan(&text, path).ok()?;
    plan.waves
        .into_iter()
        .find(|w| w.tasks.iter().any(|t| t == number))
        .map(|w| w.name)
}

async fn facts(db: &CoordDb, id: &str) -> villa::Result<Facts> {
    let internal = |e: CoordError| villa::Error::internal(e.to_string());
    let i = id.to_owned();
    let (lane, plan, path, task, number, run, notes) = db
        .read(move |c| {
            let Some(lane) = lanes::get(c, &i)? else {
                return Err(CoordError::Refused(format!("no lane {i}")));
            };
            let p = entity::by_id(c, &lane.plan)?;
            let plan = p.as_ref().and_then(|p| p.title.clone()).unwrap_or_else(|| lane.plan.clone());
            let path = p.and_then(|p| {
                p.data["records"]["file"]
                    .as_str()
                    .or(p.data["path"].as_str())
                    .map(str::to_owned)
            });
            let (task, number) = match &lane.current {
                Some(t) => {
                    let e = entity::by_id(c, t)?;
                    let number = e.as_ref().and_then(|e| e.data["number"].as_str().map(str::to_owned));
                    (Some(title_of(c, t)?), number)
                }
                None => (None, None),
            };
            let run = match &lane.last_run {
                Some(r) => entity::by_id(c, r)?.map(|e| {
                    let v = e.data["verdict"].as_str().unwrap_or("unknown").to_owned();
                    (e.id, v)
                }),
                None => None,
            };
            let mut st = c.prepare(
                "select coalesce(n.body, '') from link l join entity n on n.n = l.src join entity t on t.n = l.dst \
                 where t.id = ?1 and l.kind = 'about' and l.tx_to = ?2 and n.kind = 'note' and n.retired_tx is null \
                 order by n.n desc limit 10",
            )?;
            let mut notes: Vec<String> = st
                .query_map((&i, urdr::graph::schema::SENTINEL), |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            notes.reverse();
            Ok((lane, plan, path, task, number, run, notes))
        })
        .await
        .map_err(internal)?;
    // the task as its plan names it: `NUMBER TITLE`
    let task = match (task, &number) {
        (Some(t), Some(n)) => Some(format!("{n} {t}")),
        (t, _) => t,
    };
    let wave = match (path, number) {
        (Some(p), Some(n)) => crate::clock::blocking(move |b| wave_of(b, &p, &n))
            .await
            .ok()
            .flatten(),
        _ => None,
    };
    Ok(Facts {
        lane,
        plan,
        wave,
        task,
        run,
        notes,
    })
}

/// The brief's text.
fn render(f: &Facts) -> String {
    let l = &f.lane;
    let mut out = format!("lane {} of {}", l.name, f.plan);
    if let Some(w) = &f.wave {
        out.push_str(&format!(", {w}"));
    }
    out.push_str(&format!(" ({}", l.state.word()));
    if let Some(a) = &l.agent {
        out.push_str(&format!(", {a}"));
    }
    out.push_str(")\n");
    out.push_str(&format!(
        "branch {} in {}, from {}, at {}",
        l.branch,
        l.worktree,
        l.base,
        l.head.as_deref().unwrap_or("an unknown head")
    ));
    match l.uncommitted {
        Some(n) => out.push_str(&format!(", {n} uncommitted\n")),
        None => out.push('\n'),
    }
    match &f.run {
        Some((id, verdict)) => out.push_str(&format!("last run {id}: {verdict}\n")),
        None => out.push_str("no run yet\n"),
    }
    if let Some(t) = &f.task {
        out.push_str(&format!("task {t}\n"));
    }
    if let Some(s) = &l.next_step {
        out.push_str(&format!("next: {s}\n"));
    }
    if !l.waits_for.is_empty() {
        out.push_str(&format!("waits for {}\n", l.waits_for.join(", ")));
    }
    if !l.owns.is_empty() {
        out.push_str(&format!("owns {}\n", l.owns.join(", ")));
    }
    if !f.notes.is_empty() {
        out.push_str("notes:\n");
        for n in &f.notes {
            out.push_str(&format!("- {n}\n"));
        }
    }
    out
}

/// Lane LANE's resume brief.
pub async fn lane_brief(db: &CoordDb, lane: &str) -> villa::Result<String> {
    Ok(render(&facts(db, lane).await?))
}

/// `lanes/brief`.
pub async fn wire(
    f: &dyn stjorn::host::Host,
    _: &crate::dispatch::Caller,
    p: runstav::methods::lanes::LaneId,
) -> Result<runstav::methods::lanes::LaneBrief, runstav::wire::Error> {
    let brief = lane_brief(&f.writer().db, &p.lane)
        .await
        .map_err(|e| runstav::wire::Error {
            code: runstav::wire::ErrorCode::InvalidParams,
            message: e.to_string(),
            path: None,
        })?;
    Ok(runstav::methods::lanes::LaneBrief { brief })
}

#[cfg(test)]
mod tests;
