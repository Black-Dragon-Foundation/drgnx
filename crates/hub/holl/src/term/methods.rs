//! The `term/*` methods (runstav's `methods::term`): the editor's requests, turned into the worker's messages, and the
//! `view/*` messages of a terminal's view (`term:<id>`), which go to its worker rather than the hub's own views.

use super::{Spawn, Terms};
use glugg::proto::{In, KeyAction, Out};
use glugg::scope::Limits;
use runstav::methods::Params;
use runstav::methods::term::{TermKeyAction, TermOpened, TermStatus};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::time::Duration;

/// How long a worker has to answer a request that reads its rows (a search reads every row it holds).
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
/// How long `term/list` waits for each worker: one that does not answer counts as running.
const LIST_WITHIN: Duration = Duration::from_millis(200);

fn error(code: ErrorCode, message: impl ToString, path: Option<&str>) -> Error {
    Error::new(code, message.to_string()).with_path_opt(path.map(str::to_owned))
}

fn no_such(id: &str) -> Error {
    error(
        ErrorCode::InvalidParams,
        format!("no terminal {id}"),
        Some("id"),
    )
}

/// The terminal id of a terminal's view, `term:<id>`.
pub fn view_id(view: &str) -> Option<&str> {
    view.strip_prefix("term:")
}

/// Send MSG to terminal ID: true, or no such terminal.
fn tell(t: &Terms, id: &str, msg: In) -> Result<Value, Error> {
    if t.send(id, &msg) {
        Ok(json!(true))
    } else {
        Err(no_such(id))
    }
}

/// The result of an `answer` from worker ID.
async fn answer(t: &Terms, id: &str, make: impl FnOnce(u64) -> In) -> Result<Value, Error> {
    match t.ask(id, make, ANSWER_WITHIN).await {
        Ok(Out::Answer { result, .. }) => Ok(result),
        Ok(_) => Err(error(
            ErrorCode::Internal,
            "the worker answered something else",
            None,
        )),
        Err(_) if t.record(id).is_none() => Err(no_such(id)),
        Err(e) => Err(error(ErrorCode::Internal, e, None)),
    }
}

/// The terminal that P writes into, when it is a method whose call can put bytes on the program's input (the
/// terminal's settings too: some name an answer that the terminal types itself).
fn writes_to(p: &Params) -> Option<&str> {
    let id: &str = match p {
        Params::TermKey(p) => &p.id,
        Params::TermText(p) => &p.id,
        Params::TermPaste(p) => &p.id,
        Params::TermMouse(p) => &p.id,
        Params::TermFocus(p) => &p.id,
        Params::TermClipboardReply(p) => &p.id,
        Params::TermConfig(p) => &p.id,
        _ => return None,
    };
    Some(id)
}

/// Serve P, a `term/*` request on connection CONN.
pub async fn serve(
    t: &Terms,
    conn: u64,
    by_agent: Option<String>,
    p: Params,
) -> Result<Value, Error> {
    // a program of an agent that writes into a terminal makes what runs there the agent's, before the input is there
    if let Some(agent) = &by_agent
        && let Some(id) = writes_to(&p)
    {
        t.typed_into(id, agent)
            .await
            .map_err(|e| error(ErrorCode::Internal, e.to_string(), None))?;
    }
    match p {
        Params::TermOpen(p) => {
            let spawn = Spawn {
                cwd: p.dir,
                command: p.command.unwrap_or_default(),
                env: p.env,
                cols: p.cols,
                rows: p.rows,
                cell_px: p.cell_px,
                window: p.window.map_or(10_000, |w| w as usize),
                class: p.class,
                limits: Limits {
                    memory_max: p.memory_max,
                    tasks_max: p.tasks_max,
                },
                config: p.config.into_iter().map(|(k, v)| (k, v.into())).collect(),
                place: p.place,
                remote: p.remote,
                rows_in_sja: p.rows_in_sja,
                asked_by_agent: by_agent,
            };
            let rec = t
                .spawn(conn, t.session_of(conn), spawn)
                .await
                .map_err(|e| error(ErrorCode::Internal, e, None))?;
            Ok(json!(TermOpened {
                id: rec.id,
                view: rec.view,
            }))
        }
        Params::TermConfig(p) => tell(
            t,
            &p.id,
            In::Config {
                config: p.config.into_iter().map(|(k, v)| (k, v.into())).collect(),
            },
        ),
        Params::TermKey(p) => tell(
            t,
            &p.id,
            In::Key {
                key: p.key,
                mods: p.mods,
                text: p.text.unwrap_or_default(),
                unshifted: p.unshifted.unwrap_or(0),
                action: match p.action {
                    TermKeyAction::Press => KeyAction::Press,
                    TermKeyAction::Repeat => KeyAction::Repeat,
                    TermKeyAction::Release => KeyAction::Release,
                },
            },
        ),
        Params::TermText(p) => tell(t, &p.id, In::Text { text: p.text }),
        Params::TermPaste(p) => tell(
            t,
            &p.id,
            In::Paste {
                text: p.text,
                more: p.more,
            },
        ),
        Params::TermFocus(p) => tell(t, &p.id, In::Focus { gained: p.focus_in }),
        Params::TermClipboardReply(p) => tell(
            t,
            &p.id,
            In::ClipboardReply {
                req: p.req,
                text: p.text,
            },
        ),
        Params::TermVisible(p) => tell(t, &p.id, In::Visible { visible: p.visible }),
        Params::TermMouse(p) => tell(
            t,
            &p.id,
            In::Mouse {
                kind: p.kind,
                button: p.button,
                col: p.col,
                row: p.row,
                mods: p.mods,
            },
        ),
        Params::TermResize(p) => tell(
            t,
            &p.id,
            In::Resize {
                cols: p.cols,
                rows: p.rows,
                cell_px: p.cell_px,
                redraw: false,
            },
        ),
        Params::TermScroll(p) => {
            answer(t, &p.id, |req| In::Scroll {
                req,
                from: p.from,
                delta: p.delta,
                prompt_delta: p.prompt_delta,
                to: p.to,
            })
            .await
        }
        Params::TermFetch(p) => {
            answer(t, &p.id, |req| In::Fetch {
                req,
                before_key: p.before_key,
                max_bytes: p.max_bytes.map(|b| b as usize),
            })
            .await
        }
        Params::TermSearch(p) => {
            answer(t, &p.id, |req| In::Search {
                req,
                query: p.query,
                dir: p.dir,
            })
            .await
        }
        Params::TermTextRange(p) => {
            answer(t, &p.id, |req| In::TextRange {
                req,
                from_key: p.from_key,
                to_key: p.to_key,
            })
            .await
        }
        Params::TermClose(p) => Ok(json!(t.send(&p.id, &In::Close { signal: p.signal }))),
        Params::TermList(_) => {
            let list: Vec<TermStatus> = t
                .list(LIST_WITHIN, t.session_of(conn).as_deref())
                .await
                .into_iter()
                .map(|s| TermStatus {
                    id: s.id,
                    pid: s.pid,
                    running: s.running,
                    cwd: s.cwd,
                    title: s.title,
                    old: s.old,
                    mine: s.mine,
                    orphaned: s.orphaned,
                    detached_at: s.detached_at,
                    command: s.command,
                    place: s.place,
                    remote: s.remote,
                })
                .collect();
            Ok(json!(list))
        }
        Params::TermSessionEnd(p) => {
            let n = match t.session_of(conn) {
                Some(s) => {
                    let (terms, keep) = (t.clone(), p.keep.clone());
                    saman::blocking::FS
                        .run("term-session-end", move |b| terms.end_session(b, &s, &keep))
                        .await
                        .map_err(|e| error(ErrorCode::Internal, e.to_string(), None))?
                }
                None => 0,
            };
            Ok(json!(n))
        }
        Params::TermAttach(p) => {
            let (terms, ask) = (t.clone(), p.clone());
            let rec = saman::blocking::FS
                .run("term-attach", move |b| terms.attach_to(b, conn, &ask))
                .await
                .map_err(|e| error(ErrorCode::Internal, e.to_string(), None))?
                .map_err(|e| {
                    if t.record(&p.id).is_none() {
                        no_such(&p.id)
                    } else {
                        error(ErrorCode::InvalidParams, e, Some("id"))
                    }
                })?;
            Ok(json!(TermOpened {
                id: rec.id,
                view: rec.view,
            }))
        }
        _ => Err(error(ErrorCode::Internal, "not a term/ method", None)),
    }
}
