//! One connection's loop: newline-delimited JSON-RPC 2.0, both protocol eras (docs/develop/runtime.md, "mimir").
//!
//! A reader frames lines (at most [`Limits::max_in`] bytes each; a longer one ends the connection) and queues them;
//! one worker answers them in order, one at a time, and is the only writer. Tool calls run on their own task, so a
//! panic in a tool is a `-32603` answer and the connection goes on.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::sync::Arc;

use runstav::jsonrpc::{
    self, ErrorObject, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, Message,
    PARSE_ERROR, UNSUPPORTED_PROTOCOL_VERSION,
};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::fail::Fail;
use crate::jsonrpc_glue as glue;
use crate::tool::{Tool, ToolResult, valid_name};
use crate::version;

/// This crate's version, `serverInfo.version` by default.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What `initialize` tells an agent about the server: when to use its tools and how.
pub const INSTRUCTIONS: &str = "drgnx's `code` tool answers questions about this project's code, docs, notes and plans from an index: use it before grep or reading a whole file (`op=help` lists its ops). \
When you work in a git worktree, pass `worktree` (its folder name) in args on every call.";

/// The `_meta` key of an argument error in a tool result (design §4.6 item 7).
pub const ERROR_META: &str = "dev.drgnx/error";

/// How long a client may cache `server/discover` and `tools/list` (2026-07-28), in milliseconds.
pub const TTL_MS: u64 = 3_600_000;

/// Lines read but not yet answered; the reader waits when the worker is this far behind.
const QUEUE: usize = 64;

/// `serverInfo`. The name stays `drgnx`, so tool names (`mcp__drgnx__…`) and permission rules do not change
/// (design §5.8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
    /// What `initialize` says about the server's tools ([`INSTRUCTIONS`]); an agent CLI puts it in the model's context.
    /// Empty: none sent.
    pub instructions: String,
}

impl Default for ServerInfo {
    fn default() -> Self {
        ServerInfo {
            name: "drgnx".into(),
            version: CRATE_VERSION.into(),
            instructions: INSTRUCTIONS.into(),
        }
    }
}

/// The longest line read (a longer one ends the connection) and written (a longer answer becomes `-32603`), in
/// bytes without the newline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_in: usize,
    pub max_out: usize,
}

impl Default for Limits {
    /// 1 MiB in, 16 MiB out (the hub's line limits).
    fn default() -> Self {
        Limits {
            max_in: runstav::line::MAX_CLIENT_LINE,
            max_out: runstav::line::MAX_HUB_LINE,
        }
    }
}

/// Why a connection ended. Every line read before the end has been answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    ClientClosed,
    LineTooLong,
    Io(ErrorKind),
}

/// Serve one connection until the client closes it, sends a line over `limits.max_in`, or reading or writing fails.
pub async fn serve<Ctx, R, W>(
    ctx: Arc<Ctx>,
    tools: Arc<[Box<dyn Tool<Ctx>>]>,
    info: ServerInfo,
    r: R,
    w: W,
    limits: Limits,
) -> End
where
    Ctx: Send + Sync + 'static,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    serve_with(ctx, tools, None, info, r, w, limits).await
}

/// What a dynamic server asks, at each request, for the tools it serves: the tools are never stored by the server, so
/// they are as fresh as the provider's own state (the owner of what a caller is served computes them from it).
pub trait Provider<Ctx>: Send + Sync + 'static {
    /// The tools the connection is served now.
    fn tools(&self) -> Arc<[Box<dyn Tool<Ctx>>]>;

    /// A call the provider refuses whatever the tools are (an op the caller has no right to, a tool not listed yet):
    /// the tool error. `None`: the tools decide.
    fn refuse(&self, _name: &str, _args: &Value) -> Option<Fail> {
        None
    }

    /// Before the tool of a call runs: its arguments and the request's `params._meta`, which the client sets (the
    /// call's number, say). The default does nothing.
    fn before<'a>(
        &'a self,
        _name: &'a str,
        _args: &'a Value,
        _meta: Option<&'a Value>,
    ) -> crate::BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    /// Resolves when the state the tools come from changed (`true`), or when it never will again (`false`: its owner is
    /// gone). Cancel-safe: the server drops it when a line comes.
    fn changed(&self) -> crate::BoxFuture<'_, bool>;
}

/// [`serve`] and [`serve_dynamic`]: TOOLS, or the tools PROVIDER makes at each request.
async fn serve_with<Ctx, R, W>(
    ctx: Arc<Ctx>,
    tools: Arc<[Box<dyn Tool<Ctx>>]>,
    provider: Option<Arc<dyn Provider<Ctx>>>,
    info: ServerInfo,
    r: R,
    w: W,
    limits: Limits,
) -> End
where
    Ctx: Send + Sync + 'static,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut conn = Conn::new(ctx, tools, info);
    conn.live = provider.is_some();
    conn.provider = provider;
    let (tx, rx) = mpsc::channel(QUEUE);
    let reader = read_lines(BufReader::new(r), tx, limits.max_in);
    let worker = conn.work(rx, w, limits.max_out);
    tokio::pin!(reader);
    tokio::pin!(worker);
    let first = tokio::select! {
        end = &mut reader => First::Read(end),
        done = &mut worker => First::Work(done),
    };
    match first {
        // the reader dropped its sender: the worker answers what is queued, then ends
        First::Read(end) => match worker.await {
            Ok(()) => end,
            Err(kind) => End::Io(kind),
        },
        First::Work(Err(kind)) => End::Io(kind),
        // only after the reader dropped its sender, so it is done too
        First::Work(Ok(())) => reader.await,
    }
}

/// What a server answers `initialize` with PARAMS: the client's version when it is served, the server INFO, and whether
/// the tool list can change (`live`: [`serve_dynamic`]). Nothing else is in the answer, so a bridge that knows INFO and
/// `live` of the hub's server answers it itself ([`crate::bridge::Greeting`]).
pub fn initialize_result(
    params: Option<&Value>,
    info: &ServerInfo,
    live: bool,
) -> Result<Value, ErrorObject> {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ErrorObject::new(INVALID_PARAMS, "initialize needs params.protocolVersion")
        })?;
    let mut result = json!({
        "protocolVersion": version::negotiate(requested),
        "capabilities": {"tools": {"listChanged": live}},
        "serverInfo": {"name": info.name, "version": info.version},
    });
    if !info.instructions.is_empty() {
        result["instructions"] = json!(info.instructions);
    }
    Ok(result)
}

/// [`serve`], with the tools PROVIDER makes at each request: a request is served the tools as they are then, and the
/// client is told (`notifications/tools/list_changed`) once it has been answered anything and the list is another than
/// it was told of: after a change PROVIDER announces, and after a call that changed it (`tools op=load`). An answer is
/// never cut by a change: a call runs to its end on the tool it started with.
pub async fn serve_dynamic<Ctx, R, W>(
    ctx: Arc<Ctx>,
    provider: Arc<dyn Provider<Ctx>>,
    info: ServerInfo,
    r: R,
    w: W,
    limits: Limits,
) -> End
where
    Ctx: Send + Sync + 'static,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let now = provider.tools();
    serve_with(ctx, now, Some(provider), info, r, w, limits).await
}

enum First {
    Read(End),
    Work(Result<(), ErrorKind>),
}

/// Read lines into TX until the end; `None` is a line that is not UTF-8. A `\r` before the newline is dropped, and
/// blank lines are skipped.
async fn read_lines<R: AsyncBufRead + Unpin>(
    mut r: R,
    tx: mpsc::Sender<Option<String>>,
    max: usize,
) -> End {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match read_line(&mut r, &mut buf, max).await {
            Ok(true) => {}
            Ok(false) => return End::ClientClosed,
            Err(end) => return end,
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        if buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let line = String::from_utf8(std::mem::take(&mut buf)).ok();
        if tx.send(line).await.is_err() {
            // the worker ended (a write failed); `serve` reports its error
            return End::ClientClosed;
        }
    }
}

/// One line into BUF, without its newline: `Ok(false)` at the end of input with nothing read. Never holds more
/// than MAX bytes of a line.
async fn read_line<R: AsyncBufRead + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> Result<bool, End> {
    loop {
        let avail = r.fill_buf().await.map_err(|e| End::Io(e.kind()))?;
        if avail.is_empty() {
            return Ok(!buf.is_empty());
        }
        let (take, newline) = match avail.iter().position(|b| *b == b'\n') {
            Some(i) => (i, true),
            None => (avail.len(), false),
        };
        if buf.len() + take > max {
            return Err(End::LineTooLong);
        }
        buf.extend_from_slice(&avail[..take]);
        r.consume(take + usize::from(newline));
        if newline {
            return Ok(true);
        }
    }
}

/// One connection's state: the tools, and whether `initialize` chose the legacy era.
struct Conn<Ctx> {
    ctx: Arc<Ctx>,
    tools: Arc<[Box<dyn Tool<Ctx>>]>,
    by_name: HashMap<String, usize>,
    /// `tools/list`'s `tools`, in name order (deterministic, storage §6).
    listing: Value,
    info: ServerInfo,
    legacy: bool,
    /// The list can change ([`serve_dynamic`]): `initialize` says so.
    live: bool,
    /// A request was answered: a change of the list is told from then on.
    greeted: bool,
    /// Where the tools come from at each request ([`serve_dynamic`]); none: they are the ones given at the start.
    provider: Option<Arc<dyn Provider<Ctx>>>,
    /// The list the client last saw (`tools/list`'s answer or a notification's list).
    told: Value,
}

impl<Ctx: Send + Sync + 'static> Conn<Ctx> {
    fn new(ctx: Arc<Ctx>, tools: Arc<[Box<dyn Tool<Ctx>>]>, info: ServerInfo) -> Self {
        let mut c = Conn {
            ctx,
            tools: Arc::from(Vec::new()),
            by_name: HashMap::new(),
            listing: Value::Null,
            info,
            legacy: false,
            live: false,
            greeted: false,
            provider: None,
            told: Value::Null,
        };
        c.set_tools(tools);
        c.tell();
        c
    }

    /// The tools as the provider makes them now; whether the list is another than the client was told of. No provider:
    /// never.
    fn refresh(&mut self) -> bool {
        let Some(tools) = self.provider.as_ref().map(|p| p.tools()) else {
            return false;
        };
        self.set_tools(tools);
        self.listing != self.told
    }

    /// The client is told of the list as it is now (an answer to `tools/list`, or the notification).
    fn tell(&mut self) {
        self.told = self.listing.clone();
    }

    /// Serve TOOLS from now on.
    fn set_tools(&mut self, tools: Arc<[Box<dyn Tool<Ctx>>]>) {
        let mut order: Vec<usize> = (0..tools.len()).collect();
        order.sort_by_key(|&i| tools[i].name());
        let mut by_name = HashMap::new();
        let mut listing = Vec::new();
        for i in order {
            let t = &tools[i];
            debug_assert!(valid_name(t.name()), "bad tool name {:?}", t.name());
            let twice = by_name.insert(t.name().to_owned(), i);
            debug_assert!(twice.is_none(), "two tools named {}", t.name());
            let mut entry = json!({
                "name": t.name(),
                "description": t.description(),
                "inputSchema": t.input_schema(),
            });
            if let Some(out) = t.output_schema() {
                entry["outputSchema"] = out;
            }
            if t.read_only() {
                entry["annotations"] = json!({"readOnlyHint": true});
            }
            if t.always_load() {
                entry["_meta"] = json!({"anthropic/alwaysLoad": true});
            }
            listing.push(entry);
        }
        self.tools = tools;
        self.by_name = by_name;
        self.listing = Value::Array(listing);
    }

    /// Answer every queued line in order, writing each answer before reading the next line.
    /// A change of the list is taken between answers, never during one: the provider says the state changed, or an answer
    /// left the list another than the client was told of.
    async fn work<W: AsyncWrite + Unpin>(
        mut self,
        mut rx: mpsc::Receiver<Option<String>>,
        mut w: W,
        max_out: usize,
    ) -> Result<(), ErrorKind> {
        let mut owned = self.provider.is_some();
        loop {
            let provider = self.provider.clone();
            let line = tokio::select! {
                biased;
                changed = async { provider.as_ref().expect("guarded").changed().await }, if owned => {
                    // the owner went (false): the list stays as it is
                    owned = changed;
                    if changed && self.refresh() && self.greeted {
                        self.tell();
                        Self::list_changed(&mut w).await?;
                    }
                    continue;
                }
                l = rx.recv() => match l {
                    Some(l) => l,
                    None => break,
                },
            };
            let Some(answer) = self.answer(line).await else {
                continue;
            };
            self.greeted = true;
            let mut text = answer.to_string();
            if text.len() > max_out {
                text = json!({
                    "jsonrpc": "2.0",
                    "id": answer["id"],
                    "error": ErrorObject::new(
                        INTERNAL_ERROR,
                        format!(
                            "too-large: the answer is {} bytes and the limit is {max_out} bytes; ask for less (a smaller limit, a page or a range)",
                            text.len()
                        ),
                    ),
                })
                .to_string();
            }
            text.push('\n');
            w.write_all(text.as_bytes()).await.map_err(|e| e.kind())?;
            w.flush().await.map_err(|e| e.kind())?;
            // a call may have changed what the caller is served (`tools op=load`): the client is told after the answer
            if self.refresh() {
                self.tell();
                Self::list_changed(&mut w).await?;
            }
        }
        Ok(())
    }

    async fn list_changed<W: AsyncWrite + Unpin>(w: &mut W) -> Result<(), ErrorKind> {
        let note = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        w.write_all(format!("{note}\n").as_bytes())
            .await
            .map_err(|e| e.kind())?;
        w.flush().await.map_err(|e| e.kind())
    }

    /// The answer to one line; `None` for a notification, or a result or error (this server sends no requests).
    async fn answer(&mut self, line: Option<String>) -> Option<Value> {
        let Some(line) = line else {
            let e = ErrorObject::new(PARSE_ERROR, "invalid JSON (not UTF-8)");
            return Some(glue::error(None, &e));
        };
        match jsonrpc::parse(&line) {
            Err(e) => {
                let id = if e.code == PARSE_ERROR {
                    None
                } else {
                    glue::lenient_id(&line)
                };
                Some(glue::error(id.as_ref(), &e))
            }
            Ok(Message::Request { id, method, params }) => {
                // the tools as they are now (the provider's state may have changed since the last line)
                self.refresh();
                Some(match self.request(&method, params).await {
                    Ok(result) => glue::result(&id, result),
                    Err(e) => glue::error(Some(&id), &e),
                })
            }
            Ok(Message::Notification { .. } | Message::Result { .. } | Message::Error { .. }) => {
                None
            }
        }
    }

    /// One request. A request that carries `params._meta["io.modelcontextprotocol/protocolVersion"]` is decided by
    /// the stateless rules, unless `initialize` chose the legacy era for this connection (review m7); `initialize`
    /// itself always chooses it.
    async fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value, ErrorObject> {
        let version = params
            .as_ref()
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get(version::META_PROTOCOL_VERSION))
            .cloned();
        if method != "initialize"
            && !self.legacy
            && let Some(version) = version
        {
            return self.modern(method, params, version).await;
        }
        match method {
            "initialize" => self.initialize(params.as_ref()),
            "ping" => Ok(json!({})),
            "server/discover" => Ok(self.discover()),
            // an error, never silence: a client's discovery probe falls back only after an error or a timeout
            _ if !self.legacy => Err(ErrorObject::new(INVALID_REQUEST, "initialize first")),
            "tools/list" => {
                self.tell();
                Ok(json!({"tools": self.listing}))
            }
            "tools/call" => self.call(params.as_ref()).await,
            _ => Err(method_not_found(method)),
        }
    }

    fn initialize(&mut self, params: Option<&Value>) -> Result<Value, ErrorObject> {
        let result = initialize_result(params, &self.info, self.live)?;
        self.legacy = true;
        Ok(result)
    }

    /// A stateless (2026-07-28) request: its version must be served and its client capabilities present, and its
    /// result carries `resultType`.
    async fn modern(
        &mut self,
        method: &str,
        params: Option<Value>,
        version: Value,
    ) -> Result<Value, ErrorObject> {
        if !version.as_str().is_some_and(version::is_modern) {
            return Err(ErrorObject {
                code: UNSUPPORTED_PROTOCOL_VERSION,
                message: "unsupported protocol version".into(),
                data: Some(json!({"supported": version::supported(), "requested": version})),
            });
        }
        let capabilities = params
            .as_ref()
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get(version::META_CLIENT_CAPABILITIES));
        if !capabilities.is_some_and(Value::is_object) {
            return Err(ErrorObject::new(
                INVALID_PARAMS,
                format!("params._meta needs {}", version::META_CLIENT_CAPABILITIES),
            ));
        }
        let mut result = match method {
            "server/discover" => self.discover(),
            "ping" => json!({}),
            "tools/list" => {
                self.tell();
                json!({"tools": self.listing, "ttlMs": TTL_MS, "cacheScope": "public"})
            }
            "tools/call" => self.call(params.as_ref()).await?,
            _ => return Err(method_not_found(method)),
        };
        if let Value::Object(m) = &mut result {
            m.insert("resultType".into(), "complete".into());
        }
        Ok(result)
    }

    /// `server/discover` (2026-07-28).
    fn discover(&self) -> Value {
        json!({
            "resultType": "complete",
            "supportedVersions": version::MODERN,
            "capabilities": {"tools": {}},
            "_meta": {(version::META_SERVER_INFO): {"name": self.info.name, "version": self.info.version}},
            "ttlMs": TTL_MS,
            "cacheScope": "public",
        })
    }

    /// `tools/call` (design §4.6 item 7): params that are not a CallToolRequest and an unknown tool are `-32602`;
    /// arguments that fail the tool's check are a tool error with their path, and the tool never runs.
    async fn call(&self, params: Option<&Value>) -> Result<Value, ErrorObject> {
        crate::die_at("mcp-call");
        let bad = || {
            ErrorObject::new(
                INVALID_PARAMS,
                "tools/call needs params {name: string, arguments?: object}",
            )
        };
        let p = params.and_then(Value::as_object).ok_or_else(bad)?;
        let name = p.get("name").and_then(Value::as_str).ok_or_else(bad)?;
        let args = match p.get("arguments") {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(a @ Value::Object(_)) => a.clone(),
            Some(_) => return Err(bad()),
        };
        // a call the provider refuses, whatever the tool is: one text, one shape
        if let Some(fail) = self.provider.as_ref().and_then(|p| p.refuse(name, &args)) {
            return Ok(failed(&fail));
        }
        let Some(&i) = self.by_name.get(name) else {
            return Err(ErrorObject::new(
                INVALID_PARAMS,
                format!("Unknown tool: {name}"),
            ));
        };
        let tool = &self.tools[i];
        if let Err(e) = tool.check(&args) {
            return Ok(failed(&Fail::from(e)));
        }
        let structured_allowed = tool.output_schema().is_some();
        let (ctx, tools) = (self.ctx.clone(), self.tools.clone());
        let (provider, meta) = (self.provider.clone(), p.get("_meta").cloned());
        let called = name.to_owned();
        let run = saman::spawn("mimir-tool-call", async move {
            if let Some(provider) = &provider {
                provider.before(&called, &args, meta.as_ref()).await;
            }
            tools[i].call(&*ctx, args).await
        });
        match run.await {
            Ok(ToolResult::Ok { text, structured }) => {
                let mut result = json!({"content": [{"type": "text", "text": text}]});
                if structured_allowed && let Some(s) = structured {
                    result["structuredContent"] = s;
                }
                Ok(result)
            }
            Ok(ToolResult::Rich {
                text,
                structured,
                content,
                meta,
            }) => {
                let mut items = vec![json!({"type": "text", "text": text})];
                items.extend(content);
                let mut result = json!({ "content": items });
                if structured_allowed && let Some(s) = structured {
                    result["structuredContent"] = s;
                }
                if let Some(m) = meta {
                    result["_meta"] = m;
                }
                Ok(result)
            }
            Ok(ToolResult::Err(fail)) => Ok(failed(&fail)),
            Err(e) => {
                tracing::error!(tool = name, error = %e, "an MCP tool failed");
                Err(ErrorObject::new(
                    INTERNAL_ERROR,
                    format!("the tool {name} failed"),
                ))
            }
        }
    }
}

/// FAIL as a tool's result.
fn failed(fail: &Fail) -> Value {
    json!({
        "content": [{"type": "text", "text": fail.to_string()}],
        "isError": true,
        "_meta": {(ERROR_META): fail.meta()},
    })
}

fn method_not_found(method: &str) -> ErrorObject {
    ErrorObject::new(METHOD_NOT_FOUND, format!("no method {method}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{ArgsError, BoxFuture, typed};
    use schemars::JsonSchema;
    use serde::Deserialize;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;

    #[derive(Default)]
    struct Calls(AtomicUsize);

    #[derive(Deserialize, JsonSchema)]
    struct EchoArgs {
        text: String,
    }

    #[derive(Deserialize, JsonSchema)]
    struct NoArgs {}

    struct Echo;
    struct Fail;
    struct Noargs;
    struct Boom;

    impl Tool<Calls> for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }
        fn description(&self) -> &'static str {
            "Say TEXT back."
        }
        fn input_schema(&self) -> Value {
            typed::<EchoArgs>().schema()
        }
        fn output_schema(&self) -> Option<Value> {
            Some(json!({"type": "object", "properties": {"text": {"type": "string"}}}))
        }
        fn check(&self, args: &Value) -> Result<(), ArgsError> {
            typed::<EchoArgs>().check(args)
        }
        fn call<'a>(&'a self, ctx: &'a Calls, args: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async move {
                ctx.0.fetch_add(1, Ordering::SeqCst);
                match typed::<EchoArgs>().decode(&args) {
                    Ok(a) => ToolResult::Ok {
                        structured: Some(json!({"text": a.text.clone()})),
                        text: a.text,
                    },
                    Err(e) => ToolResult::Err(e.into()),
                }
            })
        }
    }

    impl Tool<Calls> for Fail {
        fn name(&self) -> &'static str {
            "fail"
        }
        fn description(&self) -> &'static str {
            "Always fails."
        }
        fn input_schema(&self) -> Value {
            typed::<NoArgs>().schema()
        }
        fn check(&self, args: &Value) -> Result<(), ArgsError> {
            typed::<NoArgs>().check(args)
        }
        fn call<'a>(&'a self, _: &'a Calls, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async { ToolResult::Err(crate::fail::Fail::failed("it failed")) })
        }
    }

    impl Tool<Calls> for Noargs {
        fn name(&self) -> &'static str {
            "noargs"
        }
        fn description(&self) -> &'static str {
            "Takes nothing."
        }
        fn input_schema(&self) -> Value {
            typed::<NoArgs>().schema()
        }
        fn check(&self, args: &Value) -> Result<(), ArgsError> {
            typed::<NoArgs>().check(args)
        }
        fn call<'a>(&'a self, _: &'a Calls, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async {
                ToolResult::Ok {
                    text: "ok".into(),
                    structured: Some(json!({"dropped": true})),
                }
            })
        }
    }

    impl Tool<Calls> for Boom {
        fn name(&self) -> &'static str {
            "boom"
        }
        fn description(&self) -> &'static str {
            "Panics."
        }
        fn input_schema(&self) -> Value {
            typed::<NoArgs>().schema()
        }
        fn call<'a>(&'a self, _: &'a Calls, args: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async move {
                if args.is_object() {
                    panic!("boom");
                }
                ToolResult::Err(crate::fail::Fail::refused(""))
            })
        }
    }

    fn tools() -> Arc<[Box<dyn Tool<Calls>>]> {
        // not in name order: tools/list sorts
        let all: Vec<Box<dyn Tool<Calls>>> = vec![
            Box::new(Noargs),
            Box::new(Echo),
            Box::new(Fail),
            Box::new(Boom),
        ];
        Arc::from(all)
    }

    fn req(id: i64, method: &str, params: Value) -> String {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
    }

    fn init(version: &str) -> String {
        req(
            0,
            "initialize",
            json!({"protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
        )
    }

    fn meta() -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        })
    }

    fn call(id: i64, name: &str, args: Value) -> String {
        req(id, "tools/call", json!({"name": name, "arguments": args}))
    }

    /// Send LINES, close the client's side, and read every answer until the server ends.
    async fn session_with(lines: &[String], limits: Limits) -> (Vec<Value>, End, Arc<Calls>) {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (sr, sw) = tokio::io::split(server);
        let (mut cr, mut cw) = tokio::io::split(client);
        let ctx = Arc::new(Calls::default());
        let mut input = lines.join("\n");
        input.push('\n');
        let serving = serve(ctx.clone(), tools(), ServerInfo::default(), sr, sw, limits);
        let feeding = async move {
            // the server may end first (a line too long): the write then fails
            cw.write_all(input.as_bytes()).await.unwrap_or_default();
            cw.shutdown().await.unwrap_or_default();
        };
        let reading = async move {
            let mut out = String::new();
            cr.read_to_string(&mut out)
                .await
                .expect("answers are UTF-8");
            out
        };
        let (end, (), out) = tokio::join!(serving, feeding, reading);
        let answers = out
            .lines()
            .map(|l| serde_json::from_str(l).expect("each answer is JSON"))
            .collect();
        (answers, end, ctx)
    }

    async fn session(lines: &[String]) -> Vec<Value> {
        let (answers, end, _) = session_with(lines, Limits::default()).await;
        assert_eq!(end, End::ClientClosed);
        answers
    }

    fn calls(ctx: &Calls) -> usize {
        ctx.0.load(Ordering::SeqCst)
    }

    /// A provider whose state is a switch: one tool when on, the four when off; `nope` is refused whatever the list.
    #[derive(Default)]
    struct Switch {
        one: std::sync::atomic::AtomicBool,
        said: tokio::sync::Notify,
    }

    impl Provider<Calls> for Switch {
        fn tools(&self) -> Arc<[Box<dyn Tool<Calls>>]> {
            if self.one.load(Ordering::SeqCst) {
                let one: Vec<Box<dyn Tool<Calls>>> = vec![Box::new(Echo)];
                Arc::from(one)
            } else {
                tools()
            }
        }

        fn refuse(&self, name: &str, _: &Value) -> Option<crate::fail::Fail> {
            (name == "nope").then(|| crate::fail::Fail::refused("nope is not served now"))
        }

        fn changed(&self) -> BoxFuture<'_, bool> {
            Box::pin(async move {
                self.said.notified().await;
                true
            })
        }
    }

    /// A live list: the server says it can change, tells the client when it does, and serves the new list (a tool
    /// that left is unknown from then on); a call the provider refuses is a tool error with its code, a tool the list
    /// has not is an unknown tool.
    #[test]
    fn a_live_list_tells_the_client_when_it_changes() {
        saman::block_on_current(async {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let (client, server) = tokio::io::duplex(1 << 16);
            let (sr, sw) = tokio::io::split(server);
            let (cr, mut cw) = tokio::io::split(client);
            let switch = Arc::new(Switch::default());
            let serving = saman::spawn(
                "mimir-serve-live",
                serve_dynamic(
                    Arc::new(Calls::default()),
                    switch.clone(),
                    ServerInfo::default(),
                    sr,
                    sw,
                    Limits::default(),
                ),
            );
            let mut lines = tokio::io::BufReader::new(cr).lines();
            let send = async |cw: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
                              line: String| {
                cw.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            };
            let mut next = async || -> Value {
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
            };
            send(&mut cw, init("2025-11-25")).await;
            assert_eq!(
                next().await["result"]["capabilities"]["tools"]["listChanged"],
                true
            );
            send(&mut cw, req(1, "tools/list", json!({}))).await;
            assert_eq!(next().await["result"]["tools"].as_array().unwrap().len(), 4);
            switch.one.store(true, Ordering::SeqCst);
            switch.said.notify_one();
            assert_eq!(
                next().await,
                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})
            );
            send(&mut cw, req(2, "tools/list", json!({}))).await;
            assert_eq!(next().await["result"]["tools"].as_array().unwrap().len(), 1);
            send(&mut cw, call(3, "fail", json!({}))).await;
            let a = next().await;
            assert!(
                a["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("Unknown tool"),
                "{a}"
            );
            send(&mut cw, call(4, "nope", json!({}))).await;
            let a = next().await;
            assert_eq!(a["result"]["isError"], true, "{a}");
            assert_eq!(a["result"]["_meta"][ERROR_META]["code"], "refused");
            // a write half dropped leaves the duplex open (the read half holds it): end it as a client does
            cw.shutdown().await.unwrap();
            assert_eq!(serving.await.unwrap(), End::ClientClosed);
        });
    }

    #[test]
    fn legacy_handshake_echoes_a_known_version_else_the_latest() {
        saman::block_on_current(async {
            let a = session(&[init("2025-06-18")]).await;
            assert_eq!(
                a[0],
                json!({"jsonrpc": "2.0", "id": 0, "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "drgnx", "version": CRATE_VERSION},
                    "instructions": INSTRUCTIONS,
                }})
            );
            // B1: the instructions tell an agent when to use `code`; a deferred-tool client puts them in its prompt
            for word in ["code", "worktree", "grep", "op=help"] {
                assert!(INSTRUCTIONS.contains(word), "{word}: {INSTRUCTIONS}");
            }
            // every session of every agent starts with it
            assert!(INSTRUCTIONS.len() <= 320 && INSTRUCTIONS.contains("`worktree`"));
            // what a bridge answers for the server it knows is what the server answers
            let params = json!({"protocolVersion": "2025-06-18"});
            assert_eq!(
                initialize_result(Some(&params), &ServerInfo::default(), false).unwrap(),
                a[0]["result"]
            );
            let a = session(&[init("2099-01-01")]).await;
            assert_eq!(a[0]["result"]["protocolVersion"], "2025-11-25");
            let a = session(&[req(1, "initialize", json!({}))]).await;
            assert_eq!(a[0]["error"]["code"], INVALID_PARAMS);
        });
    }

    #[test]
    fn a_request_before_initialize_is_an_error_not_silence() {
        saman::block_on_current(async {
            let a = session(&[
                req(1, "tools/list", json!({})),
                req(2, "ping", json!({})),
                call(3, "echo", json!({"text": "x"})),
            ])
            .await;
            assert_eq!(a.len(), 3);
            assert_eq!(
                a[0],
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32600, "message": "initialize first"}})
            );
            assert_eq!(a[1], json!({"jsonrpc": "2.0", "id": 2, "result": {}}));
            assert_eq!(a[2]["error"]["code"], INVALID_REQUEST);
        });
    }

    #[test]
    fn a_modern_request_needs_no_initialize() {
        saman::block_on_current(async {
            let a = session(&[req(1, "tools/list", json!({"_meta": meta()}))]).await;
            let r = &a[0]["result"];
            assert_eq!(r["tools"].as_array().map(Vec::len), Some(4));
            assert_eq!(r["resultType"], "complete");
            assert_eq!(r["ttlMs"], TTL_MS);
            assert_eq!(r["cacheScope"], "public");
        });
    }

    #[test]
    fn modern_requests_are_stateless_and_carry_result_type() {
        saman::block_on_current(async {
            let a = session(&[
                req(1, "server/discover", json!({"_meta": meta()})),
                req(
                    2,
                    "tools/call",
                    json!({"name": "echo", "arguments": {"text": "hi"}, "_meta": meta()}),
                ),
                req(3, "ping", json!({"_meta": meta()})),
                // no handshake happened: a request without the version is still refused
                req(4, "tools/list", json!({})),
                req(5, "resources/list", json!({"_meta": meta()})),
            ])
            .await;
            assert_eq!(
                a[0]["result"],
                json!({
                    "resultType": "complete",
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}},
                    "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "drgnx", "version": CRATE_VERSION}},
                    "ttlMs": 3_600_000,
                    "cacheScope": "public",
                })
            );
            assert_eq!(a[1]["result"]["resultType"], "complete", "{}", a[1]);
            assert_eq!(a[1]["result"]["content"][0]["text"], "hi");
            assert_eq!(a[2]["result"], json!({"resultType": "complete"}));
            assert_eq!(a[3]["error"]["message"], "initialize first");
            assert_eq!(a[4]["error"]["code"], METHOD_NOT_FOUND);
            // after initialize the connection is legacy: no resultType, even with the modern _meta
            let a = session(&[
                init("2025-11-25"),
                req(1, "tools/list", json!({"_meta": meta()})),
            ])
            .await;
            assert!(a[1]["result"].get("resultType").is_none(), "{}", a[1]);
            assert!(a[1]["result"].get("ttlMs").is_none());
        });
    }

    #[test]
    fn unknown_version_is_32022_with_supported() {
        saman::block_on_current(async {
            let mut m = meta();
            m["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
            let a = session(&[req(7, "server/discover", json!({"_meta": m}))]).await;
            assert_eq!(
                a[0],
                json!({"jsonrpc": "2.0", "id": 7, "error": {
                    "code": -32022,
                    "message": "unsupported protocol version",
                    "data": {"supported": ["2026-07-28", "2025-11-25"], "requested": "2099-01-01"},
                }})
            );
        });
    }

    #[test]
    fn missing_client_capabilities_is_32602() {
        saman::block_on_current(async {
            let m = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
            let a = session(&[req(1, "tools/list", json!({"_meta": m}))]).await;
            assert_eq!(a[0]["error"]["code"], INVALID_PARAMS);
            assert_eq!(
                a[0]["error"]["message"],
                "params._meta needs io.modelcontextprotocol/clientCapabilities"
            );
        });
    }

    #[test]
    fn a_bad_argument_is_a_tool_error_with_its_path() {
        saman::block_on_current(async {
            let (a, end, ctx) = session_with(
                &[
                    init("2025-11-25"),
                    call(1, "echo", json!({"text": 3})),
                    call(2, "echo", json!({"text": "a", "extra": 1})),
                    call(3, "echo", json!({})),
                    call(4, "noargs", json!({"agent": "me"})),
                ],
                Limits::default(),
            )
            .await;
            assert_eq!(end, End::ClientClosed);
            let expect = [
                ("text", "text: invalid type: integer `3`, expected a string"),
                ("extra", "extra: unknown key: the keys are text"),
                ("text", "text: required, missing"),
                ("agent", "agent: unknown key: it takes no args"),
            ];
            for (answer, (path, text)) in a[1..].iter().zip(expect) {
                assert_eq!(
                    answer["result"],
                    json!({
                        "content": [{"type": "text", "text": text}],
                        "isError": true,
                        "_meta": {"dev.drgnx/error": {
                            "code": "invalid-arguments",
                            "path": path,
                            "message": text.split_once(": ").map(|(_, why)| why),
                        }},
                    }),
                    "{answer}"
                );
            }
            assert_eq!(calls(&ctx), 0, "the tool never ran");
            // the same in the stateless era
            let (a, _, ctx) = session_with(
                &[req(
                    1,
                    "tools/call",
                    json!({"name": "echo", "arguments": {"text": 3}, "_meta": meta()}),
                )],
                Limits::default(),
            )
            .await;
            assert_eq!(a[0]["result"]["isError"], true);
            assert_eq!(a[0]["result"]["_meta"]["dev.drgnx/error"]["path"], "text");
            assert_eq!(calls(&ctx), 0);
        });
    }

    #[test]
    fn tool_results_and_tool_errors() {
        saman::block_on_current(async {
            let (a, _, ctx) = session_with(
                &[
                    init("2025-11-25"),
                    call(1, "echo", json!({"text": "hi"})),
                    call(2, "fail", json!({})),
                    req(3, "tools/call", json!({"name": "noargs"})),
                ],
                Limits::default(),
            )
            .await;
            assert_eq!(
                a[1]["result"],
                json!({"content": [{"type": "text", "text": "hi"}], "structuredContent": {"text": "hi"}})
            );
            assert_eq!(
                a[2]["result"],
                json!({
                    "content": [{"type": "text", "text": "it failed"}],
                    "isError": true,
                    "_meta": {(ERROR_META): {"code": "failed", "message": "it failed"}},
                })
            );
            // no outputSchema, so no structuredContent
            assert_eq!(
                a[3]["result"],
                json!({"content": [{"type": "text", "text": "ok"}]})
            );
            assert_eq!(calls(&ctx), 1);
        });
    }

    #[test]
    fn an_unknown_tool_is_32602() {
        saman::block_on_current(async {
            let a = session(&[
                init("2025-11-25"),
                call(1, "nope", json!({})),
                req(2, "tools/call", json!({"arguments": {}})),
                req(3, "tools/call", json!({"name": "echo", "arguments": [1]})),
            ])
            .await;
            assert_eq!(
                a[1],
                json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "Unknown tool: nope"}})
            );
            assert_eq!(a[2]["error"]["code"], INVALID_PARAMS);
            assert_eq!(a[3]["error"]["code"], INVALID_PARAMS);
        });
    }

    #[test]
    fn an_unknown_method_is_32601() {
        saman::block_on_current(async {
            let a = session(&[init("2025-11-25"), req(1, "resources/list", json!({}))]).await;
            assert_eq!(a[1]["error"]["code"], METHOD_NOT_FOUND);
            assert_eq!(a[1]["id"], 1);
        });
    }

    #[test]
    fn a_parse_error_is_32700_with_null_id() {
        saman::block_on_current(async {
            let a = session(&["{\"id\": 4, nope".to_string()]).await;
            assert_eq!(
                a[0],
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "invalid JSON"}})
            );
        });
    }

    #[test]
    fn a_batch_is_32600() {
        saman::block_on_current(async {
            let a = session(&[r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#.to_string()]).await;
            assert_eq!(
                a[0],
                json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "batches are not supported"}})
            );
            // an invalid request whose id can be read is answered on it
            let a = session(&[r#"{"jsonrpc":"1.0","id":9,"method":"ping"}"#.to_string()]).await;
            assert_eq!(
                (a[0]["id"].clone(), a[0]["error"]["code"].clone()),
                (json!(9), json!(-32600))
            );
        });
    }

    #[test]
    fn input_schema_is_the_types() {
        saman::block_on_current(async {
            let a = session(&[init("2025-11-25"), req(1, "tools/list", json!({}))]).await;
            let echo = &a[1]["result"]["tools"][1];
            assert_eq!(echo["name"], "echo");
            assert_eq!(echo["description"], "Say TEXT back.");
            assert_eq!(echo["inputSchema"], typed::<EchoArgs>().schema());
            assert_eq!(
                echo["inputSchema"],
                json!({
                    "type": "object",
                    "properties": {"text": {"type": "string"}},
                    "required": ["text"],
                    "additionalProperties": false,
                })
            );
            assert_eq!(echo["outputSchema"]["type"], "object");
            assert!(a[1]["result"]["tools"][2].get("outputSchema").is_none());
        });
    }

    #[test]
    fn tools_list_is_sorted_and_stable() {
        saman::block_on_current(async {
            let lines = [
                init("2025-11-25"),
                req(1, "tools/list", json!({})),
                req(2, "tools/list", json!({})),
            ];
            let a = session(&lines).await;
            let names: Vec<&str> = a[1]["result"]["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert_eq!(names, ["boom", "echo", "fail", "noargs"]);
            assert_eq!(a[1]["result"], a[2]["result"]);
            assert_eq!(session(&lines).await[1], a[1]);
        });
    }

    #[test]
    fn noargs_schema_is_closed() {
        saman::block_on_current(async {
            let a = session(&[init("2025-11-25"), req(1, "tools/list", json!({}))]).await;
            assert_eq!(
                a[1]["result"]["tools"][3]["inputSchema"],
                json!({"type": "object", "additionalProperties": false})
            );
        });
    }

    #[test]
    fn a_line_over_1_mib_ends_the_connection() {
        saman::block_on_current(async {
            let mib = 1 << 20;
            // exactly 1 MiB is still a line
            let mut fits = req(1, "ping", json!({}));
            fits.push_str(&" ".repeat(mib - fits.len()));
            let (a, end, _) = session_with(
                &[
                    init("2025-11-25"),
                    fits,
                    "x".repeat(mib + 1),
                    req(2, "ping", json!({})),
                ],
                Limits::default(),
            )
            .await;
            assert_eq!(end, End::LineTooLong);
            assert_eq!(a.len(), 2, "answered up to the long line, nothing after");
            assert_eq!(a[1], json!({"jsonrpc": "2.0", "id": 1, "result": {}}));
        });
    }

    #[test]
    fn a_panicking_tool_is_32603_and_the_connection_goes_on() {
        saman::block_on_current(async {
            let a = session(&[
                init("2025-11-25"),
                call(1, "boom", json!({})),
                req(2, "ping", json!({})),
            ])
            .await;
            assert_eq!(a[1]["error"]["code"], INTERNAL_ERROR);
            assert_eq!(a[1]["id"], 1);
            assert_eq!(a[2]["result"], json!({}));
        });
    }

    #[test]
    fn notifications_get_no_answer_and_answers_keep_request_order() {
        saman::block_on_current(async {
            let a = session(&[
                init("2025-11-25"),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
                json!({"jsonrpc": "2.0", "method": "notifications/whatever", "params": {}})
                    .to_string(),
                json!({"jsonrpc": "2.0", "id": 99, "result": {}}).to_string(),
                String::new(),
                call(5, "echo", json!({"text": "a"})),
                req(3, "ping", json!({})),
                call(4, "echo", json!({"text": "b"})),
            ])
            .await;
            let ids: Vec<i64> = a.iter().filter_map(|x| x["id"].as_i64()).collect();
            assert_eq!(ids, [0i64, 5, 3, 4]);
        });
    }

    #[test]
    fn an_answer_over_the_limit_is_32603() {
        saman::block_on_current(async {
            let big = "y".repeat(200);
            let (a, end, _) = session_with(
                &[init("2025-11-25"), call(1, "echo", json!({"text": big}))],
                Limits {
                    max_in: 1 << 20,
                    max_out: 300,
                },
            )
            .await;
            assert_eq!(end, End::ClientClosed);
            assert_eq!(a[1]["id"], 1);
            assert_eq!(a[1]["error"]["code"], INTERNAL_ERROR);
        });
    }

    /// A tool whose name and description are made at run time, as a plugin's ability is.
    struct Dynamic {
        name: String,
        description: String,
    }

    impl Tool<Calls> for Dynamic {
        fn name(&self) -> &str {
            &self.name
        }
        fn description(&self) -> &str {
            &self.description
        }
        fn input_schema(&self) -> Value {
            typed::<NoArgs>().schema()
        }
        fn check(&self, args: &Value) -> Result<(), ArgsError> {
            typed::<NoArgs>().check(args)
        }
        fn call<'a>(&'a self, _: &'a Calls, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async move {
                ToolResult::Ok {
                    text: format!("ran {}", self.name),
                    structured: None,
                }
            })
        }
    }

    // [D] pure: the names of a served list need not be 'static
    #[test]
    fn dynamic_names_listed() {
        saman::block_on_current(async {
            let made = |n: &str| -> Box<dyn Tool<Calls>> {
                Box::new(Dynamic {
                    name: format!("plug-{n}_run"),
                    description: format!("what {n} does"),
                })
            };
            let all: Vec<Box<dyn Tool<Calls>>> = vec![made("b"), made("a")];
            let (client, server) = tokio::io::duplex(1 << 16);
            let (sr, sw) = tokio::io::split(server);
            let (mut cr, mut cw) = tokio::io::split(client);
            let input = [
                init("2025-11-25"),
                req(1, "tools/list", json!({})),
                call(2, "plug-b_run", json!({})),
                call(3, "plug-c_run", json!({})),
            ]
            .join("\n")
                + "\n";
            let serving = serve(
                Arc::new(Calls::default()),
                all.into(),
                ServerInfo::default(),
                sr,
                sw,
                Limits::default(),
            );
            let feeding = async move {
                cw.write_all(input.as_bytes()).await.unwrap_or_default();
                cw.shutdown().await.unwrap_or_default();
            };
            let reading = async move {
                let mut out = String::new();
                cr.read_to_string(&mut out).await.expect("UTF-8");
                out
            };
            let (_, (), out) = tokio::join!(serving, feeding, reading);
            let a: Vec<Value> = out
                .lines()
                .map(|l| serde_json::from_str(l).expect("JSON"))
                .collect();
            let listed: Vec<&str> = a[1]["result"]["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert_eq!(listed, ["plug-a_run", "plug-b_run"]);
            assert_eq!(a[1]["result"]["tools"][0]["description"], "what a does");
            assert_eq!(a[2]["result"]["content"][0]["text"], "ran plug-b_run");
            assert_eq!(a[3]["error"]["code"], INVALID_PARAMS);
        });
    }

    /// A tool that an agent CLI loads at the start.
    struct Marked;

    impl Tool<Calls> for Marked {
        fn name(&self) -> &'static str {
            "marked"
        }
        fn description(&self) -> &'static str {
            "loaded at the start"
        }
        fn input_schema(&self) -> Value {
            typed::<NoArgs>().schema()
        }
        fn always_load(&self) -> bool {
            true
        }
        fn call<'a>(&'a self, _: &'a Calls, _: Value) -> BoxFuture<'a, ToolResult> {
            Box::pin(async { ToolResult::Err(crate::Fail::refused("not run")) })
        }
    }

    #[test]
    fn a_tool_to_load_at_the_start_is_marked_in_the_list_and_no_other() {
        saman::block_on_current(async {
            let all: Vec<Box<dyn Tool<Calls>>> = vec![Box::new(Marked), Box::new(Noargs)];
            let (client, server) = tokio::io::duplex(1 << 16);
            let (sr, sw) = tokio::io::split(server);
            let (mut cr, mut cw) = tokio::io::split(client);
            let input = [init("2025-11-25"), req(1, "tools/list", json!({}))].join("\n") + "\n";
            let serving = serve(
                Arc::new(Calls::default()),
                all.into(),
                ServerInfo::default(),
                sr,
                sw,
                Limits::default(),
            );
            let feeding = async move {
                cw.write_all(input.as_bytes()).await.unwrap_or_default();
                cw.shutdown().await.unwrap_or_default();
            };
            let reading = async move {
                let mut out = String::new();
                cr.read_to_string(&mut out).await.expect("UTF-8");
                out
            };
            let (_, (), out) = tokio::join!(serving, feeding, reading);
            let list: Value =
                serde_json::from_str(out.lines().nth(1).expect("the list")).expect("JSON");
            let tools = &list["result"]["tools"];
            assert_eq!(tools[0]["name"], "marked");
            assert_eq!(tools[0]["_meta"], json!({"anthropic/alwaysLoad": true}));
            assert_eq!(tools[1]["_meta"], Value::Null);
        });
    }
}
