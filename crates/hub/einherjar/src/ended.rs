//! `agents/ended`: the ended conversations, drgnx's own and the other programs' merged into one order. Nothing is kept
//! here: each question reads the saved rows and the past sessions' index.

use crate::agents_list::{project_of, saved};
use crate::dispatch::Caller;
use crate::host::Host;
use runstav::methods::agent_rows::{EndedList, EndedOne, EndedParams, Unread};
use runstav::methods::past::{PastDrift, PastHit};
use runstav::wire::Error;
use std::collections::{HashMap, HashSet};
use stofn::errors::internal;

/// How many a page has when `limit` does not say, and the most it may ask for.
const PAGE: u32 = 50;
const PAGE_MOST: u32 = 200;

pub async fn ended(front: &dyn Host, c: &Caller, p: EndedParams) -> Result<EndedList, Error> {
    // the titles of saved conversations are the user's
    crate::past::users_only(c)?;
    let query = p.query.as_ref().map_or("", |q| q.0.as_str()).to_owned();
    let folder = p.project.as_ref().map(|f| f.as_str().to_owned());
    let scope = format!(
        "agents/ended|{}|{query}",
        folder.as_deref().unwrap_or_default()
    );
    let page = runstav::page::Page::resolve(p.limit, p.cursor.as_ref(), PAGE, PAGE_MOST, &scope)?;
    let project = match &folder {
        Some(folder) => Some(project_of(front, folder).await),
        None => None,
    };
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut all: Vec<EndedOne> = saved(front)
        .await?
        .into_iter()
        .filter(|c| !c.lives && (project.is_none() || c.project == project))
        .map(ours)
        .filter(|c| {
            let texts = [c.name.to_lowercase(), c.title.to_lowercase()];
            words.iter().all(|w| texts.iter().any(|t| t.contains(w)))
        })
        .collect();
    let (mut off, mut unread) = (false, Vec::new());
    if crate::past::ready(front).await? {
        // one that runs in a terminal now has not ended
        let open: HashSet<String> = crate::running::terminals(front)
            .await
            .into_iter()
            .map(|t| format!("{}:{}", t.provider.name(), t.run.session))
            .collect();
        let mut projects: HashMap<String, String> = HashMap::new();
        for hit in crate::past::hits(front, query).await? {
            let Some(mut one) = theirs(hit) else { continue };
            if open.contains(&one.id) {
                continue;
            }
            if let Some(folder) = &one.folder {
                if !projects.contains_key(folder) {
                    let of = project_of(front, folder).await;
                    projects.insert(folder.clone(), of);
                }
                one.project = projects.get(folder).cloned();
            }
            if project.is_none() || one.project == project {
                all.push(one);
            }
        }
        let me = front.past().clone();
        let drift = crate::clock::blocking(move |b| me.drift(b))
            .await
            .map_err(|e| internal(format!("the status: {e}")))?
            .map_err(internal)?;
        unread = drift.into_iter().map(not_read).collect();
    } else {
        off = true;
    }
    all.sort_by(|a, b| {
        let loose = |c: &EndedOne| c.program.is_none() && c.name.is_empty();
        loose(a)
            .cmp(&loose(b))
            .then_with(|| b.at.total_cmp(&a.at))
            .then_with(|| a.id.cmp(&b.id))
    });
    let by_program = u32::try_from(all.iter().filter(|c| c.by_program).count()).unwrap_or(u32::MAX);
    let count = u32::try_from(all.len())
        .unwrap_or(u32::MAX)
        .saturating_sub(by_program);
    let (conversations, info) = runstav::page::page_offset(all, &page, &scope)?;
    Ok(EndedList {
        conversations,
        count,
        by_program,
        next: info.next,
        off,
        unread,
    })
}

fn ours(c: runstav::methods::agent_rows::Conversation) -> EndedOne {
    let task = c.task.filter(|t| !t.trim().is_empty());
    EndedOne {
        id: c.session,
        program: None,
        sign: c.sign.unwrap_or_default(),
        number: c.number,
        name: c.name.unwrap_or_default(),
        title: task.unwrap_or(c.title),
        at: c.at,
        project: c.project,
        folder: c.folder,
        by_program: false,
    }
}

/// None: a session of drgnx goes on from it now.
fn theirs(h: PastHit) -> Option<EndedOne> {
    let s = h.session;
    if s.live.is_some() {
        return None;
    }
    let at = s.updated.as_deref().or(s.started.as_deref());
    Some(EndedOne {
        id: format!("{}:{}", s.program.word, s.id),
        sign: s.program.sign.clone(),
        number: None,
        name: s.program.name.clone(),
        program: Some(s.program),
        title: s.title,
        at: at.and_then(stund::parse_rfc3339).unwrap_or_default() as f64,
        project: None,
        folder: s.cwd,
        by_program: s.by_program,
    })
}

fn not_read(d: PastDrift) -> Unread {
    let command = fylgja::past::Provider::from_name(&d.program.word)
        .map(|p| p.program().command("").join(" ").trim_end().to_owned())
        .unwrap_or_default();
    Unread {
        why: format!(
            "{} % of the lines of {} of its files have a form that drgnx does not know.",
            d.unknown_pct, d.files
        ),
        program: d.program,
        command,
    }
}
