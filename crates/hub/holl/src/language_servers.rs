//! The methods of the language servers (`lsp/*`, `servers/*`; docs/develop/hub.md, "Language servers"). The service is
//! `tulkr`'s; it is made at the first call, and it starts no server by itself.

use crate::front::Front;
use runstav::methods::lsp::{FileParams, PlaceParams};
use runstav::methods::{Empty, Params};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::path::PathBuf;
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
