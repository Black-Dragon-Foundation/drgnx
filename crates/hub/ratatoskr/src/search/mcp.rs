//! The MCP search tools (runtime design §5.8): the tools, their guards and `Backend` are in `kvedja::mcp`; this module
//! re-exports them under the old path and holds `HubBackend`, the backend that asks the hub in this process.

use crate::front::Front;
use mimir::BoxFuture;
use runstav::methods::search as w;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Weak;

pub use kvedja::mcp::*;

/// The hub in this process.
pub struct HubBackend(pub Weak<Front>);

impl HubBackend {
    async fn structural(&self, method: &str, params: Value) -> Result<Value, String> {
        let front = self.0.upgrade().ok_or("the hub is ending")?;
        let s = &front.search;
        let answer = match method {
            "search/symbols" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.symbols(&front, p).await.map(|a| json!(a))
            }
            "search/outline" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.outline(&front, p).await.map(|a| json!(a))
            }
            "search/map" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.map(&front, p).await.map(|a| json!(a))
            }
            "search/usages" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.usages(&front, p).await.map(|a| json!(a))
            }
            "search/commits" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.commits(&front, p).await.map(|a| json!(a))
            }
            "search/commit" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.commit(&front, p).await.map(|a| json!(a))
            }
            "search/why" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.why(&front, p).await.map(|a| json!(a))
            }
            "search/read" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                crate::workbench::read(&front, p).await.map(|a| json!(a))
            }
            "search/symbol-at" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.symbol_at(p).await.map(|a| json!(a))
            }
            "search/files" => {
                let p = serde_json::from_value(params).map_err(|e| e.to_string())?;
                super::methods::files(p).await.map(|a| json!(a))
            }
            "search/scope-bases" => {
                let p: w::RootParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.scope_bases(&p).await.map(|a| json!(a))
            }
            "search/recent" => {
                let p: w::RootParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.recent(&p).await.map(|a| json!(a))
            }
            "search/saved/list" => {
                let p: w::RootParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.saved_list(&p).await.map(|a| json!(a))
            }
            "search/list" => s.list().await.map(|a| json!(a)),
            "search/status" => {
                let p: w::RootParams = serde_json::from_value(params).map_err(|e| e.to_string())?;
                s.status(&front, Path::new(p.root.as_str()))
                    .await
                    .map(|a| json!(a))
            }
            other => return Err(format!("no tool method {other}")),
        };
        answer.map_err(|e| match e.path {
            Some(p) => format!("{p}: {}", e.message),
            None => e.message,
        })
    }
}

impl Backend for HubBackend {
    fn call<'a>(
        &'a self,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, String>> {
        if !mcp_may_call(method) {
            return Box::pin(async move { Err(not_for_mcp(method)) });
        }
        Box::pin(self.structural(method, params))
    }

    fn query<'a>(&'a self, p: w::QueryParams) -> BoxFuture<'a, Result<w::QueryAnswer, String>> {
        Box::pin(async move {
            let front = self.0.upgrade().ok_or("the hub is ending")?;
            front.search.query(&front, &p).await.map_err(|e| e.message)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ] {
            let e = rt.block_on(hub.call(method, json!({}))).expect_err(method);
            assert!(e.contains("not for an MCP tool"), "{method}: {e}");
        }
    }

    /// The `code` tool (norn) and its answers (kvedja) name the same ops, and each op's search tool is served.
    #[test]
    fn the_code_ops_of_the_tool_are_the_ops_the_search_tools_answer() {
        let ops: Vec<&str> = CODE_OPS.iter().map(|(o, _)| *o).collect();
        assert_eq!(ops, norn::tools::code::OPS);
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
            handles: false,
            session: None,
        };
        let list = tools();
        match rt.block_on(code_op(&ctx, &list, "delete", json!({}))) {
            mimir::ToolResult::Err(e) => assert!(e.contains("no op delete"), "{e}"),
            _ => panic!("an op that is none was answered"),
        }
        // the hub is ending (the backend's front is gone): the answer says so, from the tool
        match rt.block_on(code_op(&ctx, &list, "symbols", json!({"query": "x"}))) {
            mimir::ToolResult::Err(e) => assert!(!e.is_empty()),
            _ => panic!("an answer with no hub"),
        }
    }
}
