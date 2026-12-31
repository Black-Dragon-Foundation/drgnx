//! The read of code by handle (`search/read`, docs/guide/workbench.md): lines, a symbol or a handle, as the agent's
//! seen ledger says they are to be told. The ledger, the overlay and the deny-list are the hub's; only a symbol is a question
//! to the search.

use crate::front::Front;
use hefill::handle::Checkout;
use hefill::read::{Failure, Target};
use hrafn::aside::Body;
use muninn::workbench::file_text;
use runstav::methods::search::{
    NameMatch, ReadAnswer, ReadParams, SymbolHit, SymbolsParams, not_known,
};
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};

/// The most lines a read of a file with no lines named answers.
const DEFAULT_LINES: u32 = 100;

fn internal(message: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, message.to_string())
}

fn invalid(path: &str, message: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, message.to_string()).with_path(path)
}

/// The checkout that the handle of a read is for.
#[derive(Clone, Debug)]
pub(crate) enum At {
    /// Ask git about the read's root.
    Ask,
    /// The caller asked already; none when git cannot name it.
    Known(Option<Checkout>),
}

/// `search/read`: lines, a symbol or a handle, as the agent's seen ledger says they are to be told. A private file (the
/// deny-list, or the name of a secret) is refused, for every caller.
pub(crate) async fn read(f: &Front, p: ReadParams, at: At) -> Result<ReadAnswer, Error> {
    let root = PathBuf::from(p.root.as_str());
    let fresh = p.fresh.unwrap_or(false);
    let numbers = p.numbers.unwrap_or(false);
    let (target, limit) = target_of(f, &p).await?;
    let file = text_of(f, p.session.as_deref(), &root, &target.path).await?;
    // after the read, so the list that decides is the one in force when the text is there
    let path = root.join(&target.path);
    let notice = f.search.refuse_private(path, "path").await?;
    let file = file?;
    let max_calls = f.settings.workbench_seen_max_calls();
    // a checkout that git cannot name: the lines are read all the same, with no handle
    let at = match at {
        At::Ask => crate::workbench::tree::checkout_of(&root).await.ok(),
        At::Known(known) => known,
    };
    let defs = match p.fold {
        Some(true) => Some(defs_of(f, &target, &file).await),
        _ => None,
    };
    let text = match p.session {
        // an agent with a ledger: judged, answered and recorded in one transaction
        Some(key) => {
            let db = f
                .gate
                .runtime_db()
                .ok_or_else(|| internal("runtime.db is not open"))?;
            // "unchanged" and a diff only where one agent asks under a key, the same rule that says whether a change
            // takes a place with no hash: a session and its subagents send their calls under one key, and no MCP
            // request names the agent (a `tools/call` of Claude Code names only the tool use).
            let whole = hefill::ledger::may_serve_many(&key);
            let done = db
                .write(move |c| {
                    let read = hefill::read::through(
                        c,
                        &key,
                        &target,
                        &file,
                        hefill::read::Asked {
                            fresh,
                            whole,
                            at: at.as_ref(),
                            fold: defs.as_deref(),
                            numbers,
                        },
                        limit,
                        max_calls,
                    );
                    match read {
                        Ok(text) => Ok(Ok(text)),
                        Err(Failure::Refused(why)) => Ok(Err(why)),
                        Err(Failure::Store(e)) => Err(e),
                    }
                })
                .await
                .map_err(internal)?;
            done.map_err(|why| invalid("lines", why))?
        }
        // no agent, no ledger: every line
        None => hefill::read::read(
            &[],
            &target,
            &file,
            hefill::read::Asked {
                fresh: true,
                whole: true,
                at: at.as_ref(),
                fold: defs.as_deref(),
                numbers,
            },
            limit,
            1,
            max_calls,
        )
        .map(|o| o.text)
        .map_err(|e| match e {
            Failure::Refused(why) => invalid("lines", why),
            Failure::Store(e) => internal(e),
        })?,
    };
    Ok(ReadAnswer { text, notice })
}

/// The definitions of FILE for a fold of the range of T; none for a range that is sent as it is, so nothing is parsed for
/// it, and for a language with no grammar.
async fn defs_of(f: &Front, t: &Target, file: &str) -> Vec<hefill::fold::Def> {
    if hefill::ledger::lines(file, t.start, t.end).len() <= hefill::fold::FOLD_BYTES {
        return Vec::new();
    }
    let set = f.search.parsers().current();
    let (path, text) = (t.path.clone(), file.to_owned());
    let parsed = crate::clock::blocking(move |b| {
        hrafn::symbols::outline_text(b, &set, &path, &text)
            .map(|(_, entries)| entries)
            .unwrap_or_default()
    })
    .await;
    parsed
        .unwrap_or_else(|e| {
            tracing::warn!("read: {}: its definitions were not read: {e}", t.path);
            Vec::new()
        })
        .into_iter()
        .map(|e| hefill::fold::Def {
            kind: e.kind,
            start: e.line_start,
            end: e.line_end,
        })
        .collect()
}

/// The text of the file at PATH of ROOT as SESSION reads it: its overlay's text of a file it changed. The outer error
/// is of the hub, the inner one of the file.
async fn text_of(
    f: &Front,
    session: Option<&str>,
    root: &Path,
    path: &str,
) -> Result<Result<String, Error>, Error> {
    let overlay = match session {
        Some(key) => super::overlay_texts(f, key, root).await.map_err(internal)?,
        None => Vec::new(),
    };
    Ok(match overlay.into_iter().find(|(p, _)| p == path) {
        Some((_, Body::Text(t))) => Ok(String::from_utf8_lossy(&t).into_owned()),
        Some((path, Body::Gone)) => {
            Err(invalid("path", format!("{path}: deleted in your overlay")))
        }
        None => file_text(root, path).await.map_err(|e| invalid("path", e)),
    })
}

/// Whether the proof of the handle TEXT names the lines of its numbers in the file of ROOT that SESSION reads.
pub(crate) async fn fits(f: &Front, session: Option<&str>, root: &Path, text: &str) -> bool {
    let Some(h) = hefill::handle::Handle::parse(text) else {
        return false;
    };
    let Ok(Ok(file)) = text_of(f, session, root, &h.path).await else {
        return false;
    };
    let lines: Vec<&str> = file.split_inclusive('\n').collect();
    hefill::handle::find(&lines, h.start, h.end, &h.hash) == hefill::handle::Found::At(h.start)
}

/// The lines a read of P is about, and the most it answers when P names no lines and no symbol.
async fn target_of(f: &Front, p: &ReadParams) -> Result<(Target, Option<u32>), Error> {
    if let Some(text) = &p.handle {
        let h = hefill::handle::Handle::parse(text)
            .ok_or_else(|| invalid("handle", "not a handle (H:path:A-B@hash)"))?;
        return Ok((
            Target {
                path: h.path,
                symbol: h.symbol,
                start: h.start,
                end: h.end,
            },
            None,
        ));
    }
    if let Some(name) = &p.symbol {
        let asked = SymbolsParams {
            root: p.root.clone(),
            name: Some(name.clone()),
            names: None,
            mode: Some(NameMatch::Exact),
            kind: None,
            path: p.path.clone(),
            scope: None,
            k: Some(5),
            base: None,
            session: p.session.clone(),
        };
        let found = f.search.index().definitions(asked).await?;
        return match found.symbols.as_slice() {
            [] => Err(invalid(
                "symbol",
                match not_known(&found.fresh.view.lags) {
                    None => format!("no definition named {name}"),
                    Some(why) => format!("not known whether {name} is defined: {why}"),
                },
            )),
            [one] => Ok((target_of_hit(one), None)),
            many => {
                let files: Vec<&str> = many.iter().map(|s| s.path.as_str()).collect();
                Err(invalid(
                    "symbol",
                    format!(
                        "{name} is defined in {}: name the file with `path`",
                        files.join(", ")
                    ),
                ))
            }
        };
    }
    let path = p
        .path
        .clone()
        .ok_or_else(|| invalid("path", "give a path, a symbol or a handle"))?;
    let (start, end, limit) = match &p.lines {
        Some(l) => {
            let (start, end) = l
                .split_once('-')
                .and_then(|(s, e)| Some((s.parse::<u32>().ok()?, e.parse::<u32>().ok()?)))
                .filter(|(s, e)| *s >= 1 && e >= s)
                .ok_or_else(|| invalid("lines", "A-B: line numbers from 1, A not after B"))?;
            (start, end, None)
        }
        // the file's first lines
        None => (1, u32::MAX, Some(DEFAULT_LINES)),
    };
    let target = Target {
        path,
        symbol: None,
        start,
        end,
    };
    Ok((target, limit))
}

/// The range a definition holds, as a target.
fn target_of_hit(s: &SymbolHit) -> Target {
    Target {
        path: s.path.clone(),
        symbol: Some(s.name.clone()),
        start: s.line_start,
        end: s.line_end,
    }
}
