//! The weekly check of memories and research (work tracking §5.12 "Health", §5.15): what has gone stale, as findings
//! with the record each is about. The hub runs it once a week from a stored last-run time ([`weekly`]); each finding
//! is a note on its record. It also proposes derived candidates: two memories that share a subject, joined in one
//! record that names its sources.
//!
//! Nothing here changes a memory's validity: a finding is a note for an agent or the user to act on.

use std::path::{Path, PathBuf};
use urdr::graph::entity::Home;

use norn::lifecycle::validity::{CandidateWhy, State};
use norn::recorded::{self, Record};
use norn::store::{CoordDb, CoordError};
use norn::write::memory::{self as mem, Anchor, Authority, Memory, MemoryFields, Scope, Source};
use norn::write::research::{self as res, Grade};
use serde_json::json;
use urdr::graph::entity::Origin;

use crate::records::git_out;

/// A fact unconfirmed this long, with anchors changed, is stale (seconds).
pub const STALE_SECS: f64 = 30.0 * 86_400.0;
/// A source read this long ago, behind an accepted spec, is read again (seconds).
pub const OLD_SOURCE_SECS: f64 = 182.5 * 86_400.0;
/// How often the hub runs the check (seconds).
pub const WEEK_SECS: f64 = 7.0 * 86_400.0;

/// What the check found.
#[derive(Clone, Debug, PartialEq)]
pub enum Finding {
    /// The anchor (a path, a crate, a commit) is not there any more.
    AnchorGone(String),
    /// An anchor file changed since the memory was confirmed.
    AnchorChanged {
        anchor: String,
        since: String,
        stat: String,
    },
    /// An active memory still links to a memory that was replaced.
    SupersededStillLinked(String),
    /// Two rules on one subject say opposite things.
    OppositeRules(String, String),
    /// A fact unconfirmed for DAYS whose anchors changed.
    StaleFact { days: u32 },
    /// A source read MONTHS ago, behind an accepted spec.
    OldSource { source: String, months: u32 },
    /// A finding this record rests on is contradicted.
    Contradicted(String),
    /// The record rests only on vendor, self-reported or our-inference findings.
    WeaklyGrounded(String),
    /// A fetched source's content hash changed on a new fetch.
    SourceChanged(String),
    /// A record derived from SOURCE, which was superseded.
    DerivedSourceSuperseded { derived: String, source: String },
}

impl Finding {
    /// The sentence a note and the manager's notice carry.
    pub fn text(&self) -> String {
        match self {
            Finding::AnchorGone(a) => format!("its anchor {a} is gone"),
            Finding::AnchorChanged {
                anchor,
                since,
                stat,
            } => format!("its anchor {anchor} changed since it was confirmed ({since}; {stat})"),
            Finding::SupersededStillLinked(m) => {
                format!("it still links to {m}, which was replaced")
            }
            Finding::OppositeRules(a, b) => {
                format!("it and {a} / {b} are rules on one subject that say opposite things")
            }
            Finding::StaleFact { days } => {
                format!("a fact unconfirmed for {days} days whose anchors changed")
            }
            Finding::OldSource { source, months } => {
                format!("it rests on source {source}, read {months} months ago: read it again")
            }
            Finding::Contradicted(f) => {
                format!("it rests on finding {f}, which a later finding contradicts")
            }
            Finding::WeaklyGrounded(r) => {
                format!("{r} rests only on vendor, self-reported or inferred findings")
            }
            Finding::SourceChanged(s) => {
                format!("the content of source {s} changed on its last fetch")
            }
            Finding::DerivedSourceSuperseded { derived, source } => {
                format!("{derived} rests on {source}, which was superseded")
            }
        }
    }
}

fn vil(e: CoordError) -> villa::Error {
    villa::Error::internal(e.to_string())
}

/// The ids ID links to by KIND (current links).
fn out(c: &urdr::Connection, id: &str, kind: &str) -> Result<Vec<String>, CoordError> {
    let mut st = c.prepare(
        "select d.id from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
         where s.id = ?1 and l.kind = ?2 and l.tx_to = ?3 and d.retired_tx is null order by d.id",
    )?;
    Ok(st
        .query_map((id, kind, urdr::graph::schema::SENTINEL), |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The ids that link to ID by KIND (current links).
fn inn(c: &urdr::Connection, id: &str, kind: &str) -> Result<Vec<String>, CoordError> {
    let mut st = c.prepare(
        "select s.id from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
         where d.id = ?1 and l.kind = ?2 and l.tx_to = ?3 and s.retired_tx is null order by s.id",
    )?;
    Ok(st
        .query_map((id, kind, urdr::graph::schema::SENTINEL), |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The repositories under ROOT (folders with a `.git`), and ROOT itself when it is one.
fn repos(b: &saman::Blocking, root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if eitri::fs::present(b, root.join(".git")) {
        out.push(root.to_path_buf());
    }
    if let Ok(rd) = eitri::fs::read_dir(b, root) {
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| eitri::fs::present(b, p.join(".git")))
            .collect();
        subs.sort();
        out.extend(subs);
    }
    out
}

/// The repository and path an anchor file is at: ROOT's own file, else the first repository under ROOT that has it.
fn locate(
    b: &saman::Blocking,
    root: &Path,
    repos: &[PathBuf],
    rel: &str,
) -> Option<(PathBuf, String)> {
    if eitri::fs::present(b, root.join(rel)) {
        let repo = repos
            .iter()
            .find(|r| **r == root)
            .cloned()
            .unwrap_or_else(|| root.to_path_buf());
        return Some((repo, rel.to_owned()));
    }
    repos
        .iter()
        .find(|r| eitri::fs::present(b, r.join(rel)))
        .map(|r| (r.clone(), rel.to_owned()))
}

/// Whether the crate NAME has a folder with a manifest under `crates/` of a repository.
fn crate_exists(b: &saman::Blocking, repos: &[PathBuf], name: &str) -> bool {
    repos.iter().any(|r| {
        eitri::fs::read_dir(b, r.join("crates")).is_ok_and(|areas| {
            areas
                .flatten()
                .any(|a| eitri::fs::is_file(b, a.path().join(name).join("Cargo.toml")))
        })
    })
}

/// How the file REL of REPO changed since SINCE (seconds): the newest commit after it and a diff stat; none when it
/// did not change (or git cannot say).
fn changed_since(
    b2: &saman::Blocking,
    repo: &Path,
    rel: &str,
    since: f64,
) -> Option<(String, String)> {
    let log = git_out(b2, repo, &["log", "-n", "50", "--format=%ct %h", "--", rel])?;
    let mut newest = None;
    let mut base: Option<String> = None;
    for line in log.lines() {
        let (t, sha) = line.split_once(' ')?;
        if t.parse::<f64>().ok()? > since {
            newest.get_or_insert_with(|| sha.to_owned());
        } else {
            base = Some(sha.to_owned());
            break;
        }
    }
    let newest = newest?;
    let stat = base
        .and_then(|from| git_out(b2, repo, &["diff", "--shortstat", &from, "HEAD", "--", rel]))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "the file is new since then".to_owned());
    Some((newest, stat))
}

/// Whether TEXT gives a directive of the kind: `Some(true)` an order to do, `Some(false)` an order not to.
fn polarity(text: &str) -> Option<bool> {
    let t = text.to_lowercase();
    let neg = ["never ", "do not ", "don't ", "must not ", "no longer "]
        .iter()
        .any(|w| t.contains(w));
    let pos = ["always ", "must ", "should "]
        .iter()
        .any(|w| t.contains(w));
    match (neg, pos) {
        (true, false) => Some(false),
        (false, true) => Some(true),
        _ => None,
    }
}

fn content_words(text: &str) -> Vec<String> {
    let mut v: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
        .map(str::to_owned)
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The subjects a memory shares with others: the entities it mentions and the files it is anchored to.
fn subjects(c: &urdr::Connection, m: &Memory) -> Result<Vec<String>, CoordError> {
    let mut s = out(c, &m.id, "mentions")?;
    s.extend(out(c, &m.id, "anchors")?);
    Ok(s)
}

/// What the files and git say about the anchors of one active memory: read from the store first, checked outside it.
struct AnchorWork {
    id: String,
    /// When it was confirmed (unix seconds).
    confirmed: f64,
    /// Whether its authority is `Fact` (a changed anchor makes a stale fact after [`STALE_SECS`]).
    fact: bool,
    anchors: Vec<Anchor>,
}

/// The findings about the anchors in WORK, at NOW: directory reads, file lookups and `git` runs, so never inside a read
/// of the store (its one read thread would stand still for all of them).
fn anchor_findings(
    b: &saman::Blocking,
    root: &Path,
    work: &[AnchorWork],
    now: f64,
) -> Vec<(String, Finding)> {
    let repos = repos(b, root);
    let mut found: Vec<(String, Finding)> = Vec::new();
    for w in work {
        let mut changed = false;
        for a in &w.anchors {
            match a {
                Anchor::File { path, .. } => match locate(b, root, &repos, path) {
                    None => found.push((w.id.clone(), Finding::AnchorGone(a.as_text()))),
                    Some((repo, rel)) => {
                        if let Some((since, stat)) = changed_since(b, &repo, &rel, w.confirmed) {
                            changed = true;
                            found.push((
                                w.id.clone(),
                                Finding::AnchorChanged {
                                    anchor: a.as_text(),
                                    since,
                                    stat,
                                },
                            ));
                        }
                    }
                },
                Anchor::Crate(name) if !crate_exists(b, &repos, name) => {
                    found.push((w.id.clone(), Finding::AnchorGone(a.as_text())));
                }
                Anchor::Commit(sha)
                    if !repos.is_empty()
                        && !repos.iter().any(|r| {
                            git_out(b, r, &["cat-file", "-e", &format!("{sha}^{{commit}}")])
                                .is_some()
                        }) =>
                {
                    found.push((w.id.clone(), Finding::AnchorGone(a.as_text())));
                }
                _ => {}
            }
        }
        if changed && w.fact && now - w.confirmed >= STALE_SECS {
            found.push((
                w.id.clone(),
                Finding::StaleFact {
                    days: ((now - w.confirmed) / 86_400.0) as u32,
                },
            ));
        }
    }
    found
}

/// Findings, each with the id of the record it is about.
type Found = Vec<(String, Finding)>;

/// The findings the store alone gives, and the anchors that still need the files and git ([`anchor_findings`]).
fn check_in(c: &urdr::Connection, now: f64) -> Result<(Found, Vec<AnchorWork>), CoordError> {
    let mut found: Vec<(String, Finding)> = Vec::new();
    let mut work: Vec<AnchorWork> = Vec::new();
    let active = mem::list(c, None, Some("active"))?;
    for m in &active {
        let confirmed = match &m.state {
            State::Active {
                valid_from,
                confirmed_at,
            }
            | State::Stale {
                valid_from,
                confirmed_at,
                ..
            } => confirmed_at.unwrap_or(*valid_from),
            _ => continue,
        };
        if !m.fields.anchors.is_empty() {
            work.push(AnchorWork {
                id: m.id.clone(),
                confirmed,
                fact: m.fields.authority == Authority::Fact,
                anchors: m.fields.anchors.clone(),
            });
        }
        for other in out(c, &m.id, "relates")? {
            if let Some(o) = mem::read(c, &other)?
                && matches!(o.state, State::Superseded { .. })
            {
                found.push((m.id.clone(), Finding::SupersededStillLinked(other)));
            }
        }
        for src in &m.fields.derived_from {
            if let Some(o) = mem::read(c, src)?
                && matches!(o.state, State::Superseded { .. })
            {
                found.push((
                    m.id.clone(),
                    Finding::DerivedSourceSuperseded {
                        derived: m.id.clone(),
                        source: src.clone(),
                    },
                ));
            }
        }
    }
    // two rules on one subject with opposite directives
    let rules: Vec<&Memory> = active
        .iter()
        .filter(|m| m.fields.authority == Authority::Rule)
        .collect();
    for (i, a) in rules.iter().enumerate() {
        for b in &rules[i + 1..] {
            let (sa, sb) = (subjects(c, a)?, subjects(c, b)?);
            if !sa.iter().any(|s| sb.contains(s)) {
                continue;
            }
            let (pa, pb) = (polarity(&a.fields.body), polarity(&b.fields.body));
            let shared = content_words(&a.fields.description)
                .iter()
                .filter(|w| content_words(&b.fields.description).contains(w))
                .count();
            if matches!((pa, pb), (Some(x), Some(y)) if x != y) && shared >= 2 {
                found.push((
                    a.id.clone(),
                    Finding::OppositeRules(a.id.clone(), b.id.clone()),
                ));
            }
        }
    }
    // research: sources, findings and what rests on them
    for f in res::finding_list(c)? {
        for contradictor in inn(c, &f.id, "contradicts")? {
            if res::finding_read(c, &contradictor)?.is_some_and(|g| g.state.is_active()) {
                for r in inn(c, &f.id, "rests_on")? {
                    found.push((r, Finding::Contradicted(f.id.clone())));
                }
            }
        }
    }
    let mut st = c.prepare(
        "select id from entity where kind = 'source' and retired_tx is null order by id",
    )?;
    let source_ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for sid in source_ids {
        let Some(s) = res::source_read(c, &sid)? else {
            continue;
        };
        let resting: Vec<String> = {
            let mut v = Vec::new();
            for f in inn(c, &sid, "cites")? {
                v.extend(inn(c, &f, "rests_on")?);
            }
            v
        };
        if s.hash_changed {
            found.push((sid.clone(), Finding::SourceChanged(sid.clone())));
        }
        if matches!(s.state, State::Superseded { .. }) {
            for r in &resting {
                found.push((
                    r.clone(),
                    Finding::DerivedSourceSuperseded {
                        derived: r.clone(),
                        source: sid.clone(),
                    },
                ));
            }
        }
        if now - s.read_at >= OLD_SOURCE_SECS {
            for r in &resting {
                let accepted: Option<String> = c
                    .query_row(
                        "select status from entity where id = ?1 and kind = 'spec' and retired_tx is null",
                        [r],
                        |row| row.get(0),
                    )
                    .ok();
                if accepted.as_deref() == Some("accepted") {
                    found.push((
                        r.clone(),
                        Finding::OldSource {
                            source: sid.clone(),
                            months: ((now - s.read_at) / (30.4 * 86_400.0)) as u32,
                        },
                    ));
                }
            }
        }
    }
    // a record resting only on weak findings
    let mut st = c.prepare(
        "select distinct s.id from link l join entity s on s.n = l.src where l.kind = 'rests_on' and l.tx_to = ?1 \
         and s.retired_tx is null order by s.id",
    )?;
    let resting: Vec<String> = st
        .query_map([urdr::graph::schema::SENTINEL], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for r in resting {
        let mut grades = Vec::new();
        for f in out(c, &r, "rests_on")? {
            if let Some(f) = res::finding_read(c, &f)?
                && f.state.is_active()
            {
                grades.push(f.grade);
            }
        }
        if !grades.is_empty() && grades.iter().all(|g| Grade::is_weak(*g)) {
            found.push((r.clone(), Finding::WeaklyGrounded(r)));
        }
    }
    Ok((found, work))
}

/// The findings, in order and each once.
fn settled(mut found: Vec<(String, Finding)>) -> Vec<(String, Finding)> {
    found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.text().cmp(&b.1.text())));
    found.dedup();
    found
}

/// The weekly check's findings, each with the id of the record it is about, read from the store and the files at ROOT
/// (the org folder; anchor files are looked up under it and its repositories) as they are at NOW. ROOT none (no org
/// folder is known, [`crate::records::memories::memory_root`]): the anchor files are not looked up, and the findings of
/// the store alone stand.
pub async fn memory_check(
    db: &CoordDb,
    root: Option<&Path>,
    now: f64,
) -> villa::Result<Vec<(String, Finding)>> {
    let root = root.map(Path::to_path_buf);
    memory_check_with(db, now, move |b, work| match &root {
        Some(root) => anchor_findings(b, root, &work, now),
        None => Vec::new(),
    })
    .await
}

/// [`memory_check`] with FILES as the work on the anchors (a test holds it): the store is read in one short read, and
/// FILES runs on the `git` blocking class, with that thread's token, so the store's one read thread answers the hub
/// meanwhile.
async fn memory_check_with(
    db: &CoordDb,
    now: f64,
    files: impl FnOnce(&saman::Blocking, Vec<AnchorWork>) -> Vec<(String, Finding)> + Send + 'static,
) -> villa::Result<Vec<(String, Finding)>> {
    let (mut found, work) = db.read(move |c| check_in(c, now)).await.map_err(vil)?;
    found.extend(
        saman::blocking::GIT
            .run("health-anchors", move |b| files(b, work))
            .await?,
    );
    Ok(settled(found))
}

/// The research part of the check; it is the same pass (sources, findings and what rests on them).
pub async fn research_check(
    db: &CoordDb,
    root: &Path,
    now: f64,
) -> villa::Result<Vec<(String, Finding)>> {
    Ok(memory_check(db, Some(root), now)
        .await?
        .into_iter()
        .filter(|(id, _)| !id.starts_with("memory:"))
        .collect())
}

/// Each finding written as a note about its record (`data.kind = "health"`), once: a finding the notes already hold is
/// not written again. How many notes were new.
pub async fn record_notes(db: &CoordDb, findings: Vec<(String, Finding)>) -> villa::Result<usize> {
    db.write(
        urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "memory/check"),
        move |tx| {
            let mut new = 0;
            for (record, f) in findings {
                let text = f.text();
                let id = format!("note:health:{}", sha_hex(&format!("{record}\n{text}")));
                if urdr::graph::entity::by_id(tx.sql(), &id)?.is_some() {
                    continue;
                }
                let Some(target) = urdr::graph::entity::by_id(tx.sql(), &record)? else {
                    continue;
                };
                let note = recorded::create(
                    tx,
                    Record {
                        id,
                        kind: "note".into(),
                        home: Home::like(&target),
                        title: Some(text.chars().take(120).collect()),
                        status: None,
                        body: Some(text),
                        data: json!({"kind": "health"}),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )?;
                recorded::link(tx, note.n, "about", target.n, Origin::Recorded, None)?;
                new += 1;
            }
            Ok(new)
        },
    )
    .await
    .map_err(vil)
}

fn sha_hex(text: &str) -> String {
    mem::hex12(text)
}

/// Candidates that join active memories on one subject (a shared entity and a shared anchor file), each linked
/// `derived_from` its sources. A pair that already has its candidate (by name) gets none. The candidates' ids.
pub async fn propose_derived(db: &CoordDb) -> villa::Result<Vec<String>> {
    db.write(
        urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "memory/derive"),
        move |tx| {
            let active = mem::list(tx.sql(), None, Some("active"))?;
            let mut made = Vec::new();
            for (i, a) in active.iter().enumerate() {
                for b in &active[i + 1..] {
                    if a.fields.scope != b.fields.scope {
                        continue;
                    }
                    let shared = |kind: &str| -> Result<bool, CoordError> {
                        let (x, y) = (out(tx.sql(), &a.id, kind)?, out(tx.sql(), &b.id, kind)?);
                        Ok(x.iter().any(|s| y.contains(s)))
                    };
                    if !(shared("mentions")? && shared("anchors")?) {
                        continue;
                    }
                    let name = format!("derived-{}", sha_hex(&format!("{}\n{}", a.id, b.id)));
                    if mem::find(tx.sql(), &Scope::Org, &name)?.is_some() {
                        continue;
                    }
                    let body = format!(
                        "Two records concern one subject: {}; and {}. Check whether they agree before relying on either.",
                        a.fields.description.trim_end_matches('.'),
                        b.fields.description.trim_end_matches('.')
                    );
                    let caller = norn::lifecycle::caller_of(tx);
                    let w = mem::write(
                        tx,
                        MemoryFields {
                            name,
                            mem_type: mem::MemType::Project,
                            description: format!("{} joined with {}", a.fields.name, b.fields.name),
                            body,
                            why: None,
                            how: None,
                            source: Source {
                                session: None,
                                actor: "hub".into(),
                                words: None,
                            },
                            scope: Scope::Org,
                            authority: Authority::Observation,
                            anchors: Vec::new(),
                            do_not_recall: false,
                            derived_from: vec![a.id.clone(), b.id.clone()],
                            mirror: None,
                        },
                        Some(CandidateWhy::Derived {
                            sources: vec![a.id.clone(), b.id.clone()],
                        }),
                        &caller,
                    )?;
                    made.push(w.id);
                }
            }
            Ok(made)
        },
    )
    .await
    .map_err(vil)
}

const LAST: &str = "note:health-last";

/// The hub's weekly run: when a week has passed since the stored last-run time (or there is none), the check, its notes
/// and the derived candidates, then the time stored. The findings it made; empty when it was not due. The stored time is
/// the hub's alone.
pub async fn weekly(
    db: &CoordDb,
    root: Option<&Path>,
    now: f64,
) -> villa::Result<Vec<(String, Finding)>> {
    let last: Option<f64> = db
        .read(|c| Ok(urdr::graph::entity::by_id(c, LAST)?.and_then(|e| e.data["at"].as_f64())))
        .await
        .map_err(vil)?;
    if last.is_some_and(|t| now - t < WEEK_SECS) {
        return Ok(Vec::new());
    }
    // no memory, nothing to check: an idle hub with no memory writes nothing (not even the time of this look)
    let any = db
        .read(|c| Ok(!mem::list(c, None, Some("active"))?.is_empty()))
        .await
        .map_err(vil)?;
    if !any {
        return Ok(Vec::new());
    }
    let findings = memory_check(db, root, now).await?;
    record_notes(db, findings.clone()).await?;
    propose_derived(db).await?;
    db.write(
        urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "memory/check"),
        move |tx| {
            let n = recorded::ensure(
                tx,
                Record {
                    id: LAST.into(),
                    kind: "note".into(),
                    home: Home::HUB,
                    title: Some("the last memory check".into()),
                    status: None,
                    body: None,
                    data: json!({"kind": "health-last"}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            recorded::mark(tx, n, json!({"at": now}))?;
            Ok(())
        },
    )
    .await
    .map_err(vil)?;
    Ok(findings)
}

/// `memory_check --recall FILE`: each line of FILE is `{"question": …, "expected": [ids]}`; recall@5 is the share of
/// the expected ids found in the top five of the answer, over all questions (0 when the file has none).
pub async fn recall_at_5(
    db: &CoordDb,
    search: &dyn crate::recall::Search,
    root: Option<&Path>,
    jsonl: &str,
) -> villa::Result<f64> {
    let (mut hit, mut total) = (0_usize, 0_usize);
    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line)
            .map_err(|e| villa::Error::invalid(format!("a recall line is not JSON: {e}")))?;
        let question = v["question"].as_str().unwrap_or_default().to_owned();
        let expected: Vec<String> = v["expected"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect();
        let answer = crate::recall::recall(
            db,
            search,
            crate::recall::RecallQuery {
                query: Some(question),
                task: None,
                k: 5,
                tier: crate::recall::Tier::Records,
                root: root.map(Path::to_path_buf),
                scope: None,
            },
        )
        .await?;
        let top: Vec<&str> = answer.iter().take(5).map(|h| h.id.as_str()).collect();
        total += expected.len();
        hit += expected
            .iter()
            .filter(|e| top.contains(&e.as_str()))
            .count();
    }
    Ok(if total == 0 {
        0.0
    } else {
        hit as f64 / total as f64
    })
}

#[cfg(test)]
mod tests;
