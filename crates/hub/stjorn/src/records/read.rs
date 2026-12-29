//! `records/read`: a spec's or decision's head, sections with keys, links and version.

use super::write::{Actor, locate};
use super::{Piece, pieces};
use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use norn::deny::SharedDeny;
use norn::store::CoordDb;
use runstav::methods::records::{
    READ_DEFAULT_LIMIT, READ_MAX_LIMIT, RecordLink, RecordRead, RecordView, SectionView,
};
use runstav::page::{Multi, Page};
use runstav::wire::Error;
use saga::import;
use std::path::Path;
use urdr::graph::entity;
use urdr::graph::schema::SENTINEL;

/// The text of a section piece under its heading line, and the heading's text.
fn split_heading(body: &str) -> (String, String) {
    let (line, rest) = body.split_once('\n').unwrap_or((body, ""));
    (
        line.trim_start_matches('#').trim().to_owned(),
        rest.trim_start_matches('\n').to_owned(),
    )
}

fn view_of(p: &Piece) -> SectionView {
    let (heading, body) = split_heading(&p.body);
    SectionView {
        key: p.data["records"]["key"].as_str().unwrap_or("").to_owned(),
        id: p.id.clone(),
        heading,
        body,
        conflict: !p.data["records"]["conflict"].is_null(),
    }
}

/// Refused when the deny list keeps FILE from agents: an answer that quotes the file and its record is not given.
pub(super) async fn refuse_kept(deny: SharedDeny, file: &Path) -> Result<(), Error> {
    let (list, at) = (deny.look().await.door(), file.to_path_buf());
    let why = crate::clock::blocking(move |b| list.refusal(b, &at))
        .await
        .map_err(|e| super::err(e.to_string()))?;
    why.map_or(Ok(()), |why| {
        Err(Error::new(runstav::wire::ErrorCode::NotAllowed, why))
    })
}

/// The record READ names, as ACTOR may reach it.
pub async fn read_core(db: &CoordDb, actor: &Actor, p: RecordRead) -> Result<RecordView, Error> {
    // the cursor is read before the record is looked up: a cursor of another record is refused first
    let scope = format!("records/read|{}", p.record.as_str());
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        READ_DEFAULT_LIMIT,
        READ_MAX_LIMIT,
        &scope,
    )?;
    let mut pager = Multi::new(&page, 2)?;
    let (file, kind) = locate(db, p.record.as_str()).await?;
    // an agent does not read a file that the deny list keeps out; the user's own read is his
    if actor.agent {
        actor.reaches(&file).await?;
    } else {
        actor.scope.allows_path(&file).map_err(fail)?;
    }
    let ps = pieces(db, &file).await?;
    let head = ps
        .first()
        .ok_or_else(|| super::err("the record has no pieces"))?;
    let key = import::source_key(&file);
    let (n, id) = (head.n, head.id.clone());
    let (version, links) = db
        .read(move |c| {
            let version: i64 = c.query_row(
                "select coalesce(max(updated_tx), 0) from entity where source = ?1 and retired_tx is null",
                [&key],
                |r| r.get(0),
            )?;
            let mut st = c.prepare(&format!(
                "select src, kind, dst from link where (src = ?1 or dst = ?1) and tx_to = {SENTINEL} order by id"
            ))?;
            let rows: Vec<(i64, String, i64)> = st
                .query_map([n], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?;
            let mut links = Vec::new();
            for (src, kind, dst) in rows {
                let outgoing = src == n;
                let other = if outgoing { dst } else { src };
                if let Some(e) = entity::by_n(c, other)?.filter(|e| e.retired_tx.is_none()) {
                    links.push(RecordLink {
                        kind,
                        to: e.id,
                        outgoing,
                    });
                }
            }
            Ok((version as u64, links))
        })
        .await
        .map_err(fail)?;
    let title = db
        .read(move |c| Ok(entity::by_id(c, &id)?.and_then(|e| e.title)))
        .await
        .map_err(fail)?;
    // the sections and the links are pages of their own under the one cursor; each is named by its place in its list
    let sections = pager.take_indexed(
        "sections",
        ps.iter()
            .filter(|p| p.role == "section")
            .map(view_of)
            .collect(),
    )?;
    // a link names the record at its other end: none to a record that is kept out
    let (links, kept_out) = if actor.agent {
        let kept = norn::kept::kept_by(db, actor.deny.clone());
        kept.judge(links.iter().map(|l| l.to.clone()).collect())
            .await
            .map_err(fail)?;
        let shown: Vec<RecordLink> = links.into_iter().filter(|l| !kept.keeps(&l.to)).collect();
        (shown, kept.note())
    } else {
        (links, None)
    };
    let links = pager.take_indexed("links", links)?;
    let info = pager.finish(&scope);
    Ok(RecordView {
        record: head.id.clone(),
        kind,
        path: file.to_string_lossy().into_owned(),
        title,
        status: head.status.clone(),
        version,
        head: head.body.clone(),
        sections,
        links,
        kept_out,
        next: info.next,
        remaining: info.remaining,
    })
}

pub async fn records_read(f: &dyn Host, c: &Caller, p: RecordRead) -> Result<RecordView, Error> {
    let scope = crate::runner::effects::scope_of(f, c).await?;
    let agent = c.class == runstav::registry::Class::Agent;
    let deny = super::deny_of(f)?;
    let number = deny.number();
    let looked = deny.look().await;
    let actor = Actor {
        meta: crate::coord::tx_meta(c, "records/read"),
        agent,
        scope,
        root: None,
        may_approve: false,
        deny: if agent { looked.door() } else { looked.now() },
    };
    let view = read_core(&f.writer().db, &actor, p).await?;
    if agent && deny.moved_since(number).await {
        return Err(Error::new(
            runstav::wire::ErrorCode::NotAllowed,
            norn::deny::LIST_MOVED,
        ));
    }
    Ok(view)
}
