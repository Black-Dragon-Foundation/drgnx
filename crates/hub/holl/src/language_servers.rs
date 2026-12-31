//! The methods of the language servers (`lsp/*`, `servers/*`; docs/develop/hub.md, "Language servers"). The service is
//! `tulkr`'s; it is made at the first call, and it starts no server by itself.

use crate::front::Front;
use laekr::host::{ServerAsk, ServerPlace, ServerSaid, ServerWhat};
use runstav::methods::lsp::{FileParams, PlaceParams};
use runstav::methods::{Empty, Params};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tulkr::service::{Ask, At, Service, What};
use tulkr::turn::Caller;
use tulkr::view::Kind;

/// What the front holds of the language servers.
#[derive(Default)]
pub struct Held {
    service: OnceLock<Arc<Service<Front>>>,
    /// The question for text at a cursor of each connection ([`crate::complete_text`]).
    pub(crate) text: crate::complete_text::Talks,
    pub(crate) sandbox: OnceLock<Arc<tulkr::host::Sandboxing>>,
}

impl Held {
    /// The connection CONN ended.
    pub(crate) fn gone(&self, conn: u64) {
        saman::lock(&self.text).remove(&conn);
        if let Some(service) = self.service.get() {
            service.closed(conn);
        }
    }
}

/// An answer: the method's value, or the error; the params back when they are not of these methods.
pub type Asked = Result<Result<Value, Error>, Box<Params>>;

/// The one service of the hub, made at the first call; none while the hub starts.
fn service(f: &Front) -> villa::Result<Arc<Service<Front>>> {
    let me = f
        .tool_hub
        .front()
        .ok_or_else(|| villa::Error::unavailable("the hub is starting"))?;
    let made = f.language_servers.service.get_or_init(|| Service::new(me));
    Ok(made.clone())
}

/// The language server of PATH in ROOT for an agent's change: its id, or why none can run here.
pub(crate) async fn here(f: &Front, root: &Path, path: &Path) -> Result<String, String> {
    let me = f
        .tool_hub
        .front()
        .ok_or_else(|| "the hub is starting".to_owned())?;
    let languages = tulkr::host::Host::languages(&*me);
    let server = tulkr::service::language_of(&languages, path)
        .and_then(|l| tulkr::service::server_for(&languages, l))
        .ok_or_else(String::new)?;
    let not = |why: &str| format!("the language server {} does not run: {why}", server.id);
    let service = service(f).map_err(|e| not(e.message()))?;
    match service.cannot_run(root, path).await {
        Some(why) => Err(not(&why)),
        None => Ok(server.id.clone()),
    }
}

/// An agent's question, over the texts of its session. An answer that is not whole is an error: a cut list, or a file
/// that the server does not see as the session has it.
pub(crate) async fn for_agent(f: &Front, asked: ServerAsk) -> villa::Result<ServerSaid> {
    asked_as(f, asked, Kind::Changes).await
}

/// [`for_agent`] for a question that reads: it waits for no server that loads.
pub(crate) async fn reading(f: &Front, asked: ServerAsk) -> villa::Result<ServerSaid> {
    asked_as(f, asked, Kind::Reads).await
}

async fn asked_as(f: &Front, asked: ServerAsk, kind: Kind) -> villa::Result<ServerSaid> {
    let at = At {
        line: u64::from(asked.line),
        column: u64::from(asked.column),
    };
    let what = match asked.what {
        ServerWhat::Rename(name) => What::Rename {
            at,
            name: Some(name),
        },
        ServerWhat::Definition => What::Definition(at),
        ServerWhat::References => What::References {
            at,
            declaration: true,
        },
        ServerWhat::Hover => What::Hover(at),
        ServerWhat::Problems => What::Diagnostics,
        ServerWhat::Source(kind) => What::Source(kind),
    };
    let source = match &what {
        What::Source(kind) => Some(kind.clone()),
        _ => None,
    };
    let mut answer = service(f)?
        .ask(Ask {
            root: asked.root,
            path: asked.path,
            conn: 0,
            caller: Caller::Agent,
            kind,
            what,
            over: Some(asked.texts),
        })
        .await?;
    if let Some(kind) = source {
        source_edits(&mut answer, &kind)?;
    }
    said(&answer)
}

/// The edits of the first action of KIND in ANSWER become its edits. An action that has none (it only runs a command of
/// the server, or it was refused) is an error: nothing says what it would change.
fn source_edits(answer: &mut Value, kind: &str) -> villa::Result<()> {
    let mut actions = answer["actions"].as_array().into_iter().flatten();
    let of = |a: &&Value| a["kind"].as_str().is_some_and(|k| k.starts_with(kind));
    let Some(action) = actions.find(of) else {
        return Ok(());
    };
    if action["edits"].as_array().is_none_or(Vec::is_empty) {
        let title = action["title"].as_str().unwrap_or(kind);
        let why = action["refused"]
            .as_str()
            .unwrap_or("it gives no text edit");
        return Err(villa::Error::unavailable(format!(
            "the language server's action \"{title}\" cannot be taken: {why}"
        )));
    }
    let edits = action["edits"].clone();
    answer["edits"] = edits;
    Ok(())
}

/// The answer of the service as the change tools take it.
fn said(answer: &Value) -> villa::Result<ServerSaid> {
    let list = |key: &str| answer[key].as_array().cloned().unwrap_or_default();
    if answer["cut"].as_bool() == Some(true) {
        return Err(villa::Error::unavailable(
            "the language server's list is too long to be whole",
        ));
    }
    if let Some(unseen) = list("not_seen").first().and_then(Value::as_str) {
        return Err(villa::Error::unavailable(format!(
            "the language server does not see {unseen} as your session has it"
        )));
    }
    let number = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    let place = |v: &Value| {
        Some(ServerPlace {
            path: PathBuf::from(v["path"].as_str()?),
            line: number(&v["line"])?,
            column: number(&v["column"])?,
            end_line: number(&v["end_line"])?,
            end_column: number(&v["end_column"])?,
            text: match v["message"].as_str() {
                Some(message) => {
                    format!("{}: {message}", v["severity"].as_str().unwrap_or("error"))
                }
                None => v["text"].as_str().unwrap_or_default().to_owned(),
            },
        })
    };
    let items = ["edits", "places", "problems"].iter().flat_map(|k| list(k));
    let places = items
        .map(|v| place(&v))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| villa::Error::unavailable("the language server's answer has no place"))?;
    let marks = list("versions")
        .iter()
        .filter_map(|v| {
            let path = PathBuf::from(v["path"].as_str()?);
            Some((path, v["mark"].as_str()?.to_owned()))
        })
        .collect();
    Ok(ServerSaid {
        places,
        marks,
        text: answer["text"].as_str().map(str::to_owned),
    })
}

fn path(p: &runstav::types::AbsPath) -> PathBuf {
    PathBuf::from(p.as_str())
}

fn refused(e: villa::Error) -> Error {
    let code = match e.kind() {
        villa::Kind::Cancelled if e.message() == tulkr::service::REPLACED => ErrorCode::Replaced,
        villa::Kind::Invalid => ErrorCode::InvalidParams,
        _ => ErrorCode::Unavailable,
    };
    Error::new(code, e.message().to_owned())
}

fn at(line: u32, column: u32) -> At {
    At {
        line: u64::from(line),
        column: u64::from(column),
    }
}

fn question(params: Params, conn: u64) -> Result<Ask, Box<Params>> {
    let ask = |root: &runstav::types::AbsPath, file: &runstav::types::AbsPath, what| Ask {
        root: path(root),
        path: path(file),
        conn,
        caller: Caller::Person,
        kind: Kind::Reads,
        what,
        over: None,
    };
    let place =
        |p: PlaceParams, what: fn(At) -> What| ask(&p.root, &p.path, what(at(p.line, p.column)));
    Ok(match params {
        Params::LspDefinition(p) => place(p, What::Definition),
        Params::LspHover(p) => place(p, What::Hover),
        Params::LspCompletion(p) => place(p, What::Completion),
        Params::LspSignature(p) => place(p, What::Signature),
        Params::LspReferences(p) => ask(
            &p.root,
            &p.path,
            What::References {
                at: at(p.line, p.column),
                declaration: p.declaration,
            },
        ),
        Params::LspRename(p) => ask(
            &p.root,
            &p.path,
            What::Rename {
                at: at(p.line, p.column),
                name: p.name,
            },
        ),
        Params::LspResolve(p) => ask(&p.root, &p.path, What::Resolve(p.item.into())),
        Params::LspDiagnostics(FileParams { root, path }) => ask(&root, &path, What::Diagnostics),
        // what would write is asked over the text of the disk, never the unsaved text
        Params::LspFormat(p) => Ask {
            kind: Kind::Changes,
            ..ask(
                &p.root,
                &p.path,
                What::Format {
                    tab_size: u64::from(p.tab_size),
                    spaces: p.spaces,
                },
            )
        },
        Params::LspActions(p) => Ask {
            kind: Kind::Changes,
            ..ask(
                &p.root,
                &p.path,
                What::Actions {
                    from: at(p.line, p.column),
                    to: at(p.end_line, p.end_column),
                },
            )
        },
        p => return Err(Box::new(p)),
    })
}

/// The `lsp/*` and `servers/*` methods.
pub async fn serve(
    f: &Front,
    conn: u64,
    replaced: Option<std::sync::Arc<tokio::sync::Notify>>,
    params: Params,
) -> Asked {
    // text at a cursor comes from a model's server, not from a language server
    let params = match params {
        p @ (Params::CompleteText(_) | Params::CompleteCancel(_)) => {
            return crate::complete_text::serve(f, conn, p).await;
        }
        p => p,
    };
    let Some(me) = f.tool_hub.front() else {
        let starting = "the hub is starting".to_owned();
        return Ok(Err(Error::new(ErrorCode::Unavailable, starting)));
    };
    let service = f
        .language_servers
        .service
        .get_or_init(|| Service::new(me))
        .clone();
    let taken = |r: villa::Result<()>| r.map(|()| json!({"taken": true})).map_err(refused);
    Ok(match params {
        Params::ServersList(Empty {}) => Ok(service.status().await),
        Params::ServersStart(p) => taken(service.start(&path(&p.root), &p.server).await),
        Params::ServersStop(p) => taken(service.stop(&path(&p.root), &p.server)),
        Params::LspHold(p) => taken(service.hold(&path(&p.root), &path(&p.path), conn, p.on)),
        p => {
            let ask = question(p, conn)?;
            let replaced = replaced.unwrap_or_default();
            service.ask_until(ask, &replaced).await.map_err(refused)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Proves: the edits of a server's import action are taken only from an action of that kind that gives text.
    #[test]
    fn only_the_text_of_the_asked_action_is_taken() {
        let edit = json!([{"path": "/p/a.ts"}]);
        let mut answer = json!({"actions": [
            {"title": "Fix", "kind": "quickfix", "edits": [1]},
            {"title": "Imports", "kind": "source.organizeImports", "edits": edit},
        ]});
        source_edits(&mut answer, "source.organizeImports").unwrap();
        assert_eq!(answer["edits"], edit);
        let mut none = json!({"actions": []});
        source_edits(&mut none, "source.organizeImports").unwrap();
        assert_eq!(none.get("edits"), None);
        let mut command = json!({"actions": [
            {"title": "Imports", "kind": "source.organizeImports", "edits": []},
        ]});
        assert!(source_edits(&mut command, "source.organizeImports").is_err());
    }

    // Proves: an answer of a server that is not whole is no answer for an agent's change.
    #[test]
    fn a_cut_list_and_a_file_that_the_server_does_not_see_are_no_answer() {
        let edit = json!({"path": "/p/a.py", "line": 0, "column": 0, "end_line": 0, "end_column": 1, "text": "b"});
        let whole = json!({"edits": [edit], "cut": false, "not_seen": []});
        assert_eq!(said(&whole).unwrap().places.len(), 1);
        for (key, value, why) in [
            ("cut", json!(true), "too long"),
            ("not_seen", json!(["/p/c.py"]), "does not see /p/c.py"),
        ] {
            let mut part = whole.clone();
            part[key] = value;
            let err = said(&part).unwrap_err();
            assert!(err.message().contains(why), "{err}");
        }
    }
}
