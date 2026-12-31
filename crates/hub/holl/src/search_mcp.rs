//! The MCP search tools (runtime design §5.8): the tools, their guards and `Backend` are in `kvedja::mcp`; this module
//! re-exports them under the old path and holds `HubBackend`, the backend that asks the hub in this process.

use crate::front::Front;
use crate::front::index::{At, for_an_agent, read_at, serve};
use hefill::handle::Checkout;
use mimir::BoxFuture;
use mimir::Fail;
use runstav::methods::search as w;
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use std::path::Path;
use std::sync::Weak;

pub use kvedja::mcp::*;

/// The hub in this process.
pub struct HubBackend(pub Weak<Front>);

/// [`HubBackend`] for one `code` question, whose checkout the hub asked git about already.
pub(crate) struct Asking {
    pub hub: HubBackend,
    /// None when git cannot name it: a read then names no handle.
    pub at: Option<Checkout>,
}

impl HubBackend {
    async fn structural(&self, method: &str, params: Value, at: At) -> Result<Value, Fail> {
        let front = self.0.upgrade().ok_or_else(ending)?;
        // the wire's own dispatch: one place answers a method, whoever asks it
        let m = runstav::registry::find(method)
            .ok_or_else(|| Fail::failed(format!("no tool method {method}")))?;
        let asked = front.clone();
        let answer = for_an_agent(&front, m.writes, move || {
            let (front, params, at) = (asked.clone(), params.clone(), at.clone());
            Box::pin(async move {
                let (p, _) = (m.decode)(&params)?;
                let p = match p {
                    runstav::methods::Params::SearchRead(p) => {
                        return read_at(&front, p, at).await;
                    }
                    p => p,
                };
                let nobody = |_| {
                    let none = format!("no tool method {}", m.name);
                    Error::new(ErrorCode::NoMethod, none)
                };
                serve(&front, p).await.map_err(nobody)?
            })
        });
        answer.await.map_err(Fail::from)
    }
}

/// The error of a call that reaches the hub while it ends.
fn ending() -> Fail {
    Fail::retry("the hub is ending: call again when it runs again")
}

/// [`HubBackend`] for a question before a tool call, which the hook waits 100 ms for: a checkout is indexed when its
/// project is open, and no store is read.
pub(crate) struct OpenOnly(pub HubBackend);

impl Backend for OpenOnly {
    fn query<'a>(&'a self, p: w::QueryParams) -> BoxFuture<'a, Result<w::QueryAnswer, Fail>> {
        self.0.query(p)
    }

    fn call<'a>(
        &'a self,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, Fail>> {
        self.0.call(method, params)
    }

    fn indexed<'a>(&'a self, main: &'a Path) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async move { Some(self.0.indexed(main).await == Some(true)) })
    }
}

impl Backend for HubBackend {
    /// Yes for an open project at no cost; else the list says it, which knows a project that is not open yet.
    fn indexed<'a>(&'a self, main: &'a Path) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async move {
            let front = self.0.upgrade()?;
            let open = front.search.index().indexed(main).await;
            open.filter(|open| *open)
        })
    }

    fn call<'a>(
        &'a self,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, Fail>> {
        if !mcp_may_call(method) {
            return Box::pin(async move { Err(Fail::refused(not_for_mcp(method))) });
        }
        if method != "search/usages" {
            return Box::pin(self.structural(method, params, At::Ask));
        }
        Box::pin(async move {
            let asked = params.clone();
            let mut answer = self.structural(method, params, At::Ask).await?;
            if let Some(front) = self.0.upgrade() {
                crate::server_reads::mark_usages(&front, &asked, &mut answer).await;
            }
            Ok(answer)
        })
    }

    fn type_of<'a>(
        &'a self,
        root: &'a Path,
        session: Option<&'a str>,
        path: &'a str,
        line: u32,
        name: &'a str,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            let front = self.0.upgrade().ok_or_else(ending)?;
            crate::server_reads::type_of(&front, root, session, path, line, name).await
        })
    }

    fn query<'a>(&'a self, p: w::QueryParams) -> BoxFuture<'a, Result<w::QueryAnswer, Fail>> {
        Box::pin(async move {
            let front = self.0.upgrade().ok_or_else(ending)?;
            let asked = front.clone();
            let answer = for_an_agent(&front, false, move || {
                let (front, p) = (asked.clone(), p.clone());
                Box::pin(async move { front.search.index().query(p).await })
            });
            answer.await.map_err(Fail::from)
        })
    }

    /// The files are read as the asking session sees them: its overlay's text of a file it changed, else the disk's now.
    fn hashes<'a>(
        &'a self,
        root: &'a Path,
        session: Option<&'a str>,
        ranges: Vec<(String, u32, u32)>,
    ) -> BoxFuture<'a, Hashes> {
        Box::pin(async move {
            let overlay = match (session, self.0.upgrade()) {
                (Some(key), Some(front)) => crate::front::index::overlay_texts(&front, key, root)
                    .await
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            muninn::workbench::hashes_of(root, &overlay, ranges).await
        })
    }
}

impl Backend for Asking {
    fn type_of<'a>(
        &'a self,
        root: &'a Path,
        session: Option<&'a str>,
        path: &'a str,
        line: u32,
        name: &'a str,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        self.hub.type_of(root, session, path, line, name)
    }

    fn call<'a>(
        &'a self,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, Fail>> {
        if method != "search/read" {
            return self.hub.call(method, params);
        }
        let at = At::Known(self.at.clone());
        Box::pin(self.hub.structural(method, params, at))
    }

    fn query<'a>(&'a self, p: w::QueryParams) -> BoxFuture<'a, Result<w::QueryAnswer, Fail>> {
        self.hub.query(p)
    }

    fn indexed<'a>(&'a self, main: &'a Path) -> BoxFuture<'a, Option<bool>> {
        self.hub.indexed(main)
    }

    fn hashes<'a>(
        &'a self,
        root: &'a Path,
        session: Option<&'a str>,
        ranges: Vec<(String, u32, u32)>,
    ) -> BoxFuture<'a, Hashes> {
        self.hub.hashes(root, session, ranges)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Task 23b. The hub's backend, like the client's (`kvedja::search_cli`), calls no method that pauses, resumes,
    /// stops or deletes an index for an MCP tool.
    #[test]
    fn the_hub_backend_refuses_pause_stop_and_delete() {
        let rt = saman::Executor::new(1).unwrap();
        let hub = HubBackend(Weak::new());
        for method in [
            "search/pause",
            "search/resume",
            "search/stop",
            "search/delete",
            "search/bypass-deny",
        ] {
            let e = rt.block_on(hub.call(method, json!({}))).expect_err(method);
            assert!(e.message.contains("not for an MCP tool"), "{method}: {e}");
        }
    }

    /// The `code` tool (norn) and its answers (kvedja) name the same ops, and each op's search tool is served.
    #[test]
    fn the_code_ops_of_the_tool_are_the_ops_the_search_tools_answer() {
        let ops: Vec<&str> = CODE_OPS.iter().map(|(o, _)| *o).collect();
        assert_eq!(ops, verk::code::OPS);
        let list = code_tools();
        let served: Vec<&str> = list.iter().map(|t| t.name()).collect();
        for (op, tool) in CODE_OPS {
            assert!(served.contains(&tool), "{op}: {tool} is not served");
        }
    }

    /// A question that names no op, or one the `code` tool lacks, is an error text and no call to the index.
    #[test]
    fn a_code_op_that_is_none_is_refused_before_the_index_is_asked() {
        let rt = saman::Executor::new(1).unwrap();
        let ctx = SearchCtx {
            root: "/".into(),
            home: None,
            backend: std::sync::Arc::new(HubBackend(Weak::new())),
            handles: None,
            session: None,
        };
        let list = tools();
        match rt.block_on(code_op(&ctx, &list, "delete", json!({}))) {
            mimir::ToolResult::Err(e) => assert!(e.message.contains("no op delete"), "{e}"),
            _ => panic!("an op that is none was answered"),
        }
        // the hub is ending (the backend's front is gone): the answer says so, from the tool
        match rt.block_on(code_op(&ctx, &list, "symbols", json!({"query": "x"}))) {
            mimir::ToolResult::Err(e) => assert!(!e.message.is_empty()),
            _ => panic!("an answer with no hub"),
        }
    }

    /// The hub's backend hashes the lines of each asked range as the file is now; a file it cannot read, or that is outside
    /// the root, has no hash (and so its range no handle).
    #[test]
    fn the_hub_backend_hashes_the_asked_ranges_of_the_files_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            eitri::fs::write(b, dir.path().join("a.rs"), "one\ntwo\nthree\n").unwrap();
        })
        .unwrap();
        let rt = saman::Executor::new(1).unwrap();
        let hub = HubBackend(Weak::new());
        let ranges = vec![
            ("a.rs".to_owned(), 2, 3),
            ("a.rs".to_owned(), 1, 1),
            ("missing.rs".to_owned(), 1, 1),
            ("../a.rs".to_owned(), 1, 1),
        ];
        let got = rt.block_on(hub.hashes(dir.path(), None, ranges));
        assert_eq!(got.len(), 2, "{got:?}");
        let proof = |start, end| {
            hefill::handle::Handle::in_file("a.rs", None, "one\ntwo\nthree\n", start, end).hash
        };
        assert_eq!(got[&("a.rs".to_owned(), 2, 3)], proof(2, 3));
        assert_eq!(got[&("a.rs".to_owned(), 1, 1)], proof(1, 1));
    }
}
