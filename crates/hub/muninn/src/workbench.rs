//! The read of code by handle (`search/read`, docs/guide/workbench.md): lines, a symbol or a handle, as the agent's
//! seen ledger says they are to be told. The workbench's sessions and claims stay in the hub.

use crate::host::Host;
use crate::host::texts::{HeldBody, HeldText};
use crate::search::Hub;
use hrafn::aside::Body;
use runstav::methods::search::{NameMatch, ReadAnswer, ReadParams, SymbolHit, SymbolsParams};
use runstav::wire::{Error, ErrorCode};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn internal(message: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, message.to_string())
}

/// `search/read`: lines, a symbol or a handle, as the agent's seen ledger says they are to be told. A file on the
/// deny-list is refused, for every caller.
pub async fn read(host: &dyn Host, index: &Hub, p: ReadParams) -> Result<ReadAnswer, Error> {
    let root = PathBuf::from(p.root.as_str());
    let fresh = p.fresh.unwrap_or(false);
    let (target, limit) = target_of(host, index, &p).await?;
    // a session reads its overlay's text of a file it changed
    let overlay = match &p.session {
        Some(key) => {
            let told = host.overlay_texts(key, &root, Vec::new()).await;
            told.map_err(internal)?
        }
        None => Vec::new(),
    };
    let file = match overlay.into_iter().find(|t| t.path == target.path) {
        Some(HeldText {
            body: HeldBody::Text(_, t),
            ..
        }) => Ok(String::from_utf8_lossy(&t).into_owned()),
        Some(HeldText { path, .. }) => {
            Err(invalid("path", format!("{path}: deleted in your overlay")))
        }
        None => file_text(&root, &target.path)
            .await
            .map_err(|e| invalid("path", e)),
    };
    // after the read, so the list that decides is the one in force when the text is there
    let notice = index.refuse_denied(root.join(&target.path), "path").await?;
    let file = file?;
    let max_calls = host.settings().workbench_seen_max_calls();
    let text = match p.session {
        // an agent with a ledger: judged, answered and recorded in one transaction
        Some(key) => {
            let db = host
                .runtime_db()
                .ok_or_else(|| internal("runtime.db is not open"))?;
            let done = db
                .write(move |c| {
                    match hefill::read::through(c, &key, &target, &file, fresh, limit, max_calls) {
                        Ok(text) => Ok(Ok(text)),
                        Err(hefill::read::Failure::Refused(why)) => Ok(Err(why)),
                        Err(hefill::read::Failure::Store(e)) => Err(e),
                    }
                })
                .await
                .map_err(internal)?;
            done.map_err(|why| invalid("lines", why))?
        }
        // no agent, no ledger: every line
        None => hefill::read::read(&[], &target, &file, true, limit, 1, max_calls)
            .map(|o| o.text)
            .map_err(|e| match e {
                hefill::read::Failure::Refused(why) => invalid("lines", why),
                hefill::read::Failure::Store(e) => internal(e),
            })?,
    };
    Ok(ReadAnswer { text, notice })
}

/// The lines a read of P is about, and the most it answers when P names no lines and no symbol.
async fn target_of(
    host: &dyn Host,
    index: &Hub,
    p: &ReadParams,
) -> Result<(hefill::read::Target, Option<u32>), Error> {
    use hefill::read::Target;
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
        let found = index
            .definitions(
                host,
                SymbolsParams {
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
                },
            )
            .await?;
        return match found.symbols.as_slice() {
            [] => Err(invalid("symbol", format!("no definition named {name}"))),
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
    match &p.lines {
        Some(l) => {
            let range = l
                .split_once('-')
                .and_then(|(s, e)| Some((s.parse::<u32>().ok()?, e.parse::<u32>().ok()?)))
                .filter(|(s, e)| *s >= 1 && e >= s)
                .ok_or_else(|| invalid("lines", "A-B: line numbers from 1, A not after B"))?;
            Ok((
                Target {
                    path,
                    symbol: None,
                    start: range.0,
                    end: range.1,
                },
                None,
            ))
        }
        // the file's first lines
        None => Ok((
            Target {
                path,
                symbol: None,
                start: 1,
                end: u32::MAX,
            },
            Some(DEFAULT_LINES),
        )),
    }
}

/// The range a definition holds, as a target.
fn target_of_hit(s: &SymbolHit) -> hefill::read::Target {
    hefill::read::Target {
        path: s.path.clone(),
        symbol: Some(s.name.clone()),
        start: s.line_start,
        end: s.line_end,
    }
}

/// The most lines a read of a file with no lines named answers.
const DEFAULT_LINES: u32 = 100;

/// The largest file a read opens.
const READ_MAX: u64 = 2_000_000;

fn invalid(path: &str, message: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, message.to_string()).with_path(path)
}

/// The hash of the lines of each of RANGES under ROOT: a file that OVERLAY holds is read there (deleted: none), any other
/// from the disk, once for all its ranges. A file that cannot be read has no hash, so its range has no handle.
pub async fn hashes_of(
    root: &Path,
    overlay: &[(String, Body)],
    ranges: Vec<(String, u32, u32)>,
) -> BTreeMap<(String, u32, u32), String> {
    let mut out = BTreeMap::new();
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for (path, start, end) in ranges {
        if !files.contains_key(&path) {
            let text = match overlay.iter().find(|(p, _)| *p == path) {
                Some((_, Body::Text(t))) => Some(String::from_utf8_lossy(t).into_owned()),
                Some((_, Body::Gone)) => None,
                None => file_text(root, &path).await.ok(),
            };
            let Some(text) = text else { continue };
            files.insert(path.clone(), text);
        }
        let Some(text) = files.get(&path) else {
            continue;
        };
        let lines = hefill::ledger::lines(text, start, end);
        out.insert((path, start, end), hefill::handle::hash_of(&lines));
    }
    out
}

/// The text of the file REL under ROOT: no link in the path is followed, and a file that is large, not text or outside
/// ROOT is not read.
pub async fn file_text(root: &Path, rel: &str) -> villa::Result<String> {
    let r = Path::new(rel);
    if rel.is_empty()
        || r.is_absolute()
        || r.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(villa::Error::invalid(
            "a path relative to the root, inside it",
        ));
    }
    eitri::read_string_async(&root.join(r), READ_MAX)
        .await
        .map_err(|e| villa::Error::invalid(format!("{rel}: {e}")))
}
