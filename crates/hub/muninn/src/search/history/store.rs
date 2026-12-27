//! The history's tables (§11B, "Where it lives"): one SQLite file per project, `<state>/history/<id>.db`, beside the
//! file index's store and never inside `code/` (the caches open every file there as a repo store).
//!
//! - `tip`: the refs as the last complete read left them (`rev-list NEW --not` these).
//! - `commits`: one row per commit; `gone_since` is when no indexed ref reached it any more (MP-29); `msg_key` is the
//!   key of its message's vector.
//! - `files`: its whole file list with each file's [`super::Treat`]; `hunks`: the hunk rows kept, `key` the vector key
//!   (none: keyword only); `syms`: the definitions a commit added, changed or removed.
//! - `fts`: the messages (`hunk` 0) and the hunk rows, for the keyword route.
//! - `key_state`: the messages a source refused, for each model, and when to try again (the code store's table).

use hrafn::KeyKind;
use std::collections::{BTreeMap, HashMap, HashSet};
use urdr::sql::{Connection, OptionalExtension, params};

const TABLES: &str = "create table tip(name text primary key, sha text not null) without rowid;
     create table commits(sha text primary key, parents text not null, time integer not null,
                          author text not null, subject text not null, body text not null,
                          merge integer not null, cut integer not null, msg_key blob not null,
                          gone_since integer) without rowid;
     create index commits_time on commits(time);
     create table files(sha text not null, ord integer not null, path text not null, old_path text,
                        status text not null, treat integer not null, primary key(sha, ord)) without rowid;
     create index files_path on files(path);
     create index files_old on files(old_path) where old_path is not null;
     create table hunks(id integer primary key, sha text not null, ord integer not null, path text not null,
                        line_start integer not null, line_end integer not null, text text not null, key blob);
     create index hunks_sha on hunks(sha);
     create index hunks_key on hunks(key) where key is not null;
     create table syms(sha text not null, path text not null, name text not null, change text not null,
                       primary key(sha, path, name)) without rowid;
     create index syms_name on syms(name);
     create virtual table fts using fts5(text, sha unindexed, hunk unindexed);
     create table key_state(fp text not null, kind integer not null, key blob not null, reason text not null,
                            attempts integer not null, next_try integer, primary key(fp, kind, key)) without rowid;";

/// The step to 5: the table of the refused keys.
const KEY_STATE: &str = "create table key_state(fp text not null, kind integer not null, key blob not null,
     reason text not null, attempts integer not null, next_try integer, primary key(fp, kind, key)) without rowid;";

fn create() -> String {
    TABLES.to_string()
}

/// The commit history's schema chain: derived (the history is read again from git, no backup), base 4. Base 4 (B1): a
/// file with a secret inside keeps its name and no hunk, so a history built at base 3, which may hold such hunks, is
/// below the base and is read again. 5: `key_state`.
pub(crate) static SCHEMA_CHAIN: urdr::Schema = urdr::Schema {
    file: "history/<id>.db",
    place: urdr::schema::Place::Pattern(urdr::schema::Root::State, "history/*.db"),
    class: urdr::schema::Class::Derived,
    base: 4,
    create,
    steps: &[urdr::schema::Step {
        to: 5,
        up: urdr::schema::Up::Sql(KEY_STATE),
        foreign_keys_off: false,
    }],
    refill: urdr::schema::Refill::OwnerPass,
    commit: None,
};

inventory::submit!(urdr::schema::Registered(&SCHEMA_CHAIN));

/// A file row: `(path, old_path, status, treat)`.
pub(super) type FileRow = (String, Option<String>, String, i64);
/// A hunk row to write: `(path, line_start, line_end, text, key)`.
pub(super) type HunkIn = (String, u32, u32, String, Option<[u8; 32]>);

/// One commit's rows, ready to write.
#[derive(Clone, Debug, Default)]
pub(super) struct CommitRows {
    pub sha: String,
    pub parents: Vec<String>,
    pub time: i64,
    pub author: String,
    pub subject: String,
    pub body: String,
    pub merge: bool,
    pub cut: bool,
    pub msg_key: [u8; 32],
    pub files: Vec<FileRow>,
    pub hunks: Vec<HunkIn>,
    /// `(path, name, change)`.
    pub syms: Vec<(String, String, &'static str)>,
}

/// A commit's row as queries read it.
#[derive(Clone, Debug)]
pub(super) struct CommitRow {
    pub sha: String,
    pub time: i64,
    pub author: String,
    pub subject: String,
    pub body: String,
    pub merge: bool,
    pub cut: bool,
}

/// A hunk row.
#[derive(Clone, Debug)]
pub(super) struct HunkRow {
    pub id: i64,
    pub sha: String,
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub text: String,
    pub key: Option<[u8; 32]>,
}

pub(super) fn key_of(v: Option<Vec<u8>>) -> Option<[u8; 32]> {
    v.and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
}

pub(super) fn tips(c: &Connection) -> urdr::sql::Result<BTreeMap<String, String>> {
    let mut st = c.prepare("select name, sha from tip")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

pub(super) fn set_tips(c: &Connection, tips: &BTreeMap<String, String>) -> urdr::sql::Result<()> {
    c.execute("delete from tip", [])?;
    let mut put = c.prepare("insert into tip(name, sha) values (?1, ?2)")?;
    for (n, s) in tips {
        put.execute(params![n, s])?;
    }
    Ok(())
}

/// Which of SHAS the history has.
pub(super) fn known(c: &Connection, shas: &[String]) -> urdr::sql::Result<HashSet<String>> {
    let mut st = c.prepare("select 1 from commits where sha = ?1")?;
    let mut out = HashSet::new();
    for s in shas {
        if st.exists([s])? {
            out.insert(s.clone());
        }
    }
    Ok(out)
}

pub(super) fn insert(c: &Connection, rows: &[CommitRows]) -> urdr::sql::Result<()> {
    let mut commit = c.prepare(
        "insert or ignore into commits(sha, parents, time, author, subject, body, merge, cut, msg_key)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    let mut file = c.prepare(
        "insert into files(sha, ord, path, old_path, status, treat) values (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut hunk = c.prepare(
        "insert into hunks(sha, ord, path, line_start, line_end, text, key) values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut sym =
        c.prepare("insert or ignore into syms(sha, path, name, change) values (?1, ?2, ?3, ?4)")?;
    let mut fts = c.prepare("insert into fts(text, sha, hunk) values (?1, ?2, ?3)")?;
    for r in rows {
        if commit.execute(params![
            r.sha,
            r.parents.join(" "),
            r.time,
            r.author,
            r.subject,
            r.body,
            r.merge,
            r.cut,
            r.msg_key.as_slice()
        ])? == 0
        {
            continue;
        }
        for (i, (path, old, status, treat)) in r.files.iter().enumerate() {
            file.execute(params![r.sha, i as i64, path, old, status, treat])?;
        }
        fts.execute(params![format!("{}\n{}", r.subject, r.body), r.sha, 0i64])?;
        for (i, (path, a, b, text, key)) in r.hunks.iter().enumerate() {
            hunk.execute(params![
                r.sha,
                i as i64,
                path,
                a,
                b,
                text,
                key.as_ref().map(|k| k.as_slice())
            ])?;
            fts.execute(params![text, r.sha, c.last_insert_rowid()])?;
        }
        for (path, name, change) in &r.syms {
            sym.execute(params![r.sha, path, name, change])?;
        }
    }
    Ok(())
}

/// Marks the commits REACH lacks as gone from NOW (when not yet), and those it has as back.
pub(super) fn mark_gone(
    c: &Connection,
    reach: &HashSet<String>,
    now: i64,
) -> urdr::sql::Result<()> {
    let all: Vec<(String, Option<i64>)> = c
        .prepare("select sha, gone_since from commits")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut set = c.prepare("update commits set gone_since = ?2 where sha = ?1")?;
    for (sha, gone) in all {
        match (reach.contains(&sha), gone) {
            (false, None) => {
                set.execute(params![sha, now])?;
            }
            (true, Some(_)) => {
                set.execute(params![sha, Option::<i64>::None])?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Every key the history holds (messages and hunk rows that embed).
pub(super) fn all_keys(c: &Connection) -> urdr::sql::Result<HashSet<[u8; 32]>> {
    let mut out = HashSet::new();
    for sql in [
        "select msg_key from commits",
        "select key from hunks where key is not null",
    ] {
        let mut st = c.prepare(sql)?;
        let rows = st.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        for k in rows {
            if let Some(k) = key_of(Some(k?)) {
                out.insert(k);
            }
        }
    }
    Ok(out)
}

/// SHA's keys: its message's and its hunk rows'.
pub(super) fn commit_keys(c: &Connection, sha: &str) -> urdr::sql::Result<Vec<[u8; 32]>> {
    let mut out: Vec<[u8; 32]> = Vec::new();
    let msg: Option<Vec<u8>> = c
        .query_row("select msg_key from commits where sha = ?1", [sha], |r| {
            r.get(0)
        })
        .optional()?;
    out.extend(key_of(msg));
    let mut st =
        c.prepare("select key from hunks where sha = ?1 and key is not null order by ord")?;
    for k in st.query_map([sha], |r| r.get::<_, Vec<u8>>(0))? {
        if let Some(k) = key_of(Some(k?))
            && !out.contains(&k)
        {
            out.push(k);
        }
    }
    Ok(out)
}

/// The commits gone since before CUTOFF dropped, rows and all: how many, and the keys no commit left uses. The refusals
/// of those keys go too.
pub(super) fn drop_gone(c: &Connection, cutoff: i64) -> urdr::sql::Result<(usize, Vec<[u8; 32]>)> {
    let due: Vec<String> = c
        .prepare("select sha from commits where gone_since is not null and gone_since <= ?1")?
        .query_map([cutoff], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut keys: HashSet<[u8; 32]> = HashSet::new();
    for sha in &due {
        keys.extend(commit_keys(c, sha)?);
        for sql in [
            "delete from fts where sha = ?1",
            "delete from hunks where sha = ?1",
            "delete from files where sha = ?1",
            "delete from syms where sha = ?1",
            "delete from commits where sha = ?1",
        ] {
            c.execute(sql, [sha])?;
        }
    }
    let mut used_msg = c.prepare("select 1 from commits where msg_key = ?1")?;
    let mut used_hunk = c.prepare("select 1 from hunks where key = ?1")?;
    let mut removed = Vec::new();
    for k in keys {
        if !used_msg.exists([k.as_slice()])? && !used_hunk.exists([k.as_slice()])? {
            removed.push(k);
        }
    }
    removed.sort();
    let mut forget = c.prepare("delete from key_state where kind = ?1 and key = ?2")?;
    for k in &removed {
        forget.execute(params![KIND.as_i64(), k.as_slice()])?;
    }
    Ok((due.len(), removed))
}

/// The paths the history keeps something of besides their names: hunks or definitions.
pub(super) fn kept_paths(c: &Connection) -> urdr::sql::Result<Vec<String>> {
    c.prepare("select path from hunks union select path from syms")?
        .query_map([], |r| r.get(0))?
        .collect()
}

/// Of PATHS only the names stay, as for a file whose treatment is [`super::Treat::Names`] from the start.
pub(super) fn names_only(c: &Connection, paths: &[String]) -> urdr::sql::Result<()> {
    // one list for one scan of each table: `fts` has no index of its hunks
    let paths = serde_json::json!(paths).to_string();
    for sql in [
        "delete from fts where hunk in
           (select id from hunks where path in (select value from json_each(?1)))",
        "delete from hunks where path in (select value from json_each(?1))",
        "delete from syms where path in (select value from json_each(?1))",
    ] {
        c.execute(sql, [&paths])?;
    }
    c.execute(
        "update files set treat = ?2 where path in (select value from json_each(?1))",
        params![paths, super::Treat::Names.code()],
    )?;
    Ok(())
}

/// Of PATHS the hunks lose their vectors' keys and stay for the search by word, as for a file whose treatment is
/// [`super::Treat::Keyword`] from the start.
pub(super) fn words_only(c: &Connection, paths: &[String]) -> urdr::sql::Result<()> {
    let paths = serde_json::json!(paths).to_string();
    c.execute(
        "update hunks set key = null
         where key is not null and path in (select value from json_each(?1))",
        [&paths],
    )?;
    c.execute(
        "update files set treat = ?2 where treat = ?3 and path in (select value from json_each(?1))",
        params![
            paths,
            super::Treat::Keyword.code(),
            super::Treat::Embed.code()
        ],
    )?;
    Ok(())
}

/// Nothing stays, and the next read of the refs reads each commit again.
pub(super) fn clear(c: &Connection) -> urdr::sql::Result<()> {
    for table in [
        "fts",
        "hunks",
        "files",
        "syms",
        "commits",
        "tip",
        "key_state",
    ] {
        c.execute(&format!("delete from {table}"), [])?;
    }
    Ok(())
}

/// A commit whose message has a text: one with none, or with blank characters only, gets no vector (the engine gets
/// nothing from it).
macro_rules! has_text {
    () => {
        "trim(subject || body, ' ' || char(9, 10, 13)) <> ''"
    };
}
pub(super) use has_text;

/// What [`window`] found: each key with its text, and the place (time, sha) after the last one.
pub(super) type Messages = (Vec<([u8; 32], String)>, Option<(i64, String)>);

/// The messages the history wants a vector for: up to LIMIT of the newest commits after (TIME, SHA) whose message has
/// no vector in the cache attached as `vc` and no refusal in force, one for each key, and the place after the last.
pub(super) fn window(
    c: &Connection,
    time: i64,
    sha: &str,
    limit: usize,
) -> urdr::sql::Result<Messages> {
    let mut q = c.prepare(
        "select c.time, c.sha, c.msg_key, c.subject, c.body from commits c
         where c.time <= ?1 and (c.time < ?1 or c.sha > ?2)
           and not exists (select 1 from vc.chunk_vec v where v.key = c.msg_key)
           and trim(c.subject || c.body, ' ' || char(9, 10, 13)) <> ''
           and not exists (select 1 from key_state s
                 where s.fp = (select value from vc.meta where key = 'fingerprint') and s.kind = ?3
                   and s.key = c.msg_key and coalesce(s.next_try, 1) > 0)
         order by c.time desc, c.sha",
    )?;
    let mut rows = q.query(params![time, sha, KIND.as_i64()])?;
    let (mut out, mut last) = (Vec::new(), None);
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    while out.len() < limit
        && let Some(r) = rows.next()?
    {
        let Some(key) = key_of(Some(r.get(2)?)) else {
            continue;
        };
        if !seen.insert(key) {
            continue;
        }
        let (subject, body): (String, String) = (r.get(3)?, r.get(4)?);
        out.push((key, super::message_text(&subject, &body)));
        last = Some((r.get(0)?, r.get(1)?));
    }
    Ok((out, last))
}

pub(super) fn counts(c: &Connection) -> urdr::sql::Result<(u64, u64, u64)> {
    let n = |sql: &str| {
        c.query_row(sql, [], |r| r.get::<_, i64>(0))
            .map(|v| v.max(0) as u64)
    };
    Ok((
        n("select count(*) from commits")?,
        n("select count(*) from hunks")?,
        n(
            "select count(*) from (select msg_key k from commits union select key from hunks where key is not null)",
        )?,
    ))
}

fn commit_row(r: &urdr::sql::Row<'_>) -> urdr::sql::Result<CommitRow> {
    Ok(CommitRow {
        sha: r.get(0)?,
        time: r.get(1)?,
        author: r.get(2)?,
        subject: r.get(3)?,
        body: r.get(4)?,
        merge: r.get(5)?,
        cut: r.get(6)?,
    })
}

const COMMIT_COLS: &str = "sha, time, author, subject, body, merge, cut";

/// The commit SHA names: the full sha, or a prefix of four or more characters that names one commit only.
pub(super) fn resolve(c: &Connection, sha: &str) -> urdr::sql::Result<Option<CommitRow>> {
    if sha.len() < 4 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let rows: Vec<CommitRow> = c
        .prepare(&format!(
            "select {COMMIT_COLS} from commits where sha >= ?1 and sha < ?1 || 'g' limit 2"
        ))?
        .query_map([sha.to_ascii_lowercase()], commit_row)?
        .collect::<Result<_, _>>()?;
    Ok(if rows.len() == 1 {
        rows.into_iter().next()
    } else {
        None
    })
}

pub(super) fn commit_rows(c: &Connection, shas: &[String]) -> urdr::sql::Result<Vec<CommitRow>> {
    let mut st = c.prepare(&format!("select {COMMIT_COLS} from commits where sha = ?1"))?;
    let mut out = Vec::new();
    for s in shas {
        if let Some(r) = st.query_row([s], commit_row).optional()? {
            out.push(r);
        }
    }
    Ok(out)
}

/// Every commit, newest first: `(sha, time, author)`.
pub(super) fn all_commits(c: &Connection) -> urdr::sql::Result<Vec<(String, i64, String)>> {
    c.prepare("select sha, time, author from commits order by time desc, sha")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
}

pub(super) fn files_of(c: &Connection, sha: &str) -> urdr::sql::Result<Vec<FileRow>> {
    c.prepare("select path, old_path, status, treat from files where sha = ?1 order by ord")?
        .query_map([sha], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect()
}

fn hunk_row(r: &urdr::sql::Row<'_>) -> urdr::sql::Result<HunkRow> {
    Ok(HunkRow {
        id: r.get(0)?,
        sha: r.get(1)?,
        path: r.get(2)?,
        line_start: r.get(3)?,
        line_end: r.get(4)?,
        text: r.get(5)?,
        key: key_of(r.get(6)?),
    })
}

const HUNK_COLS: &str = "id, sha, path, line_start, line_end, text, key";

pub(super) fn hunks_of(c: &Connection, sha: &str) -> urdr::sql::Result<Vec<HunkRow>> {
    c.prepare(&format!(
        "select {HUNK_COLS} from hunks where sha = ?1 order by ord"
    ))?
    .query_map([sha], hunk_row)?
    .collect()
}

pub(super) fn hunk(c: &Connection, id: i64) -> urdr::sql::Result<Option<HunkRow>> {
    c.query_row(
        &format!("select {HUNK_COLS} from hunks where id = ?1"),
        [id],
        hunk_row,
    )
    .optional()
}

/// The depth of each of COMMITS (`(sha, time)`) among the commits of its own second: 0 for a commit with no parent of
/// that second, else one more than its deepest parent of that second. A commit is deeper than its parents, so within
/// one second the depth orders commits as they were made (a time alone ties: git dates to the second). Only the commits
/// that share their time with another of COMMITS are walked.
pub(super) fn depths(
    c: &Connection,
    commits: &[(String, i64)],
) -> urdr::sql::Result<HashMap<String, u32>> {
    let mut count: HashMap<i64, usize> = HashMap::new();
    for (_, t) in commits {
        *count.entry(*t).or_default() += 1;
    }
    let mut st = c.prepare("select parents, time from commits where sha = ?1")?;
    // sha → (parents, time), read once each
    let mut rows: HashMap<String, Option<(Vec<String>, i64)>> = HashMap::new();
    let mut row = |s: &str| -> urdr::sql::Result<Option<(Vec<String>, i64)>> {
        if let Some(r) = rows.get(s) {
            return Ok(r.clone());
        }
        let r = st
            .query_row([s], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .optional()?
            .map(|(p, t)| (p.split_whitespace().map(str::to_string).collect(), t));
        rows.insert(s.to_string(), r.clone());
        Ok(r)
    };
    let mut depth: HashMap<String, u32> = HashMap::new();
    for (sha, t) in commits {
        if count[t] < 2 || depth.contains_key(sha) {
            continue;
        }
        // an explicit stack: one second can hold a long run of commits (a rebase, a script)
        let mut stack = vec![sha.clone()];
        while let Some(s) = stack.last().cloned() {
            if depth.contains_key(&s) {
                stack.pop();
                continue;
            }
            let mut same = Vec::new();
            for p in row(&s)?.map(|(p, _)| p).unwrap_or_default() {
                if row(&p)?.is_some_and(|(_, pt)| pt == *t) {
                    same.push(p);
                }
            }
            let pending: Vec<String> = same
                .iter()
                .filter(|p| !depth.contains_key(*p))
                .cloned()
                .collect();
            if pending.is_empty() {
                let d = same.iter().map(|p| depth[p] + 1).max().unwrap_or(0);
                depth.insert(s, d);
                stack.pop();
            } else {
                stack.extend(pending);
            }
        }
    }
    Ok(depth)
}

/// Every commit's parents: `sha → parents`.
fn parent_map(c: &Connection) -> urdr::sql::Result<HashMap<String, Vec<String>>> {
    let mut st = c.prepare("select sha, parents from commits")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    rows.map(|r| r.map(|(s, p)| (s, p.split_whitespace().map(str::to_string).collect())))
        .collect()
}

/// The commits that descend from BASE (BASE not among them), by the parents the history holds: what came after it,
/// whatever the dates say (a rebase keeps a commit's author date).
pub(super) fn descendants(c: &Connection, base: &str) -> urdr::sql::Result<HashSet<String>> {
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for (sha, parents) in parent_map(c)? {
        for p in parents {
            children.entry(p).or_default().push(sha.clone());
        }
    }
    let mut out = HashSet::new();
    let mut todo = vec![base.to_string()];
    while let Some(s) = todo.pop() {
        for k in children.get(&s).into_iter().flatten() {
            if out.insert(k.clone()) {
                todo.push(k.clone());
            }
        }
    }
    Ok(out)
}

/// The ancestors of SHA (SHA not among them), by the parents the history holds.
pub(super) fn ancestors(c: &Connection, sha: &str) -> urdr::sql::Result<HashSet<String>> {
    let parents = parent_map(c)?;
    let mut out = HashSet::new();
    let mut todo = vec![sha.to_string()];
    while let Some(s) = todo.pop() {
        for p in parents.get(&s).into_iter().flatten() {
            if out.insert(p.clone()) {
                todo.push(p.clone());
            }
        }
    }
    Ok(out)
}

/// The commits that touched PATH (at it, or renamed from it), newest first: `(sha, time, old_path of a rename to it)`.
pub(super) fn touching(
    c: &Connection,
    path: &str,
) -> urdr::sql::Result<Vec<(String, i64, Option<String>)>> {
    c.prepare(
        "select f.sha, c.time, case when f.path = ?1 then f.old_path end from files f join commits c on c.sha = f.sha
          where f.path = ?1 or f.old_path = ?1 order by c.time desc, f.sha",
    )?
    .query_map([path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
    .collect()
}

/// The commits that added, changed or removed a definition NAME, oldest first: `(sha, time, path, change)`.
pub(super) fn symbol_life(
    c: &Connection,
    name: &str,
) -> urdr::sql::Result<Vec<(String, i64, String, String)>> {
    c.prepare(
        "select s.sha, c.time, s.path, s.change from syms s join commits c on c.sha = s.sha
          where s.name = ?1 order by c.time, s.sha, s.path",
    )?
    .query_map([name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
    .collect()
}

/// The keyword route: `(sha, hunk id or 0)` of the rows matching the FTS query MATCH, best first.
pub(super) fn keyword(
    c: &Connection,
    query: &str,
    limit: usize,
) -> urdr::sql::Result<Vec<(String, i64)>> {
    c.prepare("select sha, hunk from fts where fts match ?1 order by rank limit ?2")?
        .query_map(params![query, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// The commits whose file paths hold TERM (any case), newest first.
pub(super) fn path_route(
    c: &Connection,
    term: &str,
    limit: usize,
) -> urdr::sql::Result<Vec<String>> {
    c.prepare(
        "select f.sha from files f join commits c on c.sha = f.sha where instr(lower(f.path), ?1) > 0
          group by f.sha order by max(c.time) desc limit ?2",
    )?
    .query_map(params![term, limit as i64], |r| r.get(0))?
    .collect()
}

/// `(sha, msg_key)` of every commit, newest first.
pub(super) fn message_keys(c: &Connection) -> urdr::sql::Result<Vec<(String, [u8; 32])>> {
    let rows: Vec<(String, Vec<u8>)> = c
        .prepare("select sha, msg_key from commits order by time desc, sha")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(s, k)| Some((s, key_of(Some(k))?)))
        .collect())
}

/// The kind every history key is of.
pub(super) const KIND: KeyKind = KeyKind::Chunk;

#[cfg(test)]
mod schema_chain {
    urdr::schema_tests!(super::SCHEMA_CHAIN);
}
