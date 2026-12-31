//! A language server in this process, in place of the program: only the start of the server is replaced, and all the
//! rest of the way (what refuses a server, the documents, the requests and the answers) is the real one. Built for the
//! tests alone: the unit tests of the service, and with `test-hooks` a hub whose environment names a file of answers.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::sync::mpsc;

use crate::client::{Limits, MAX_FRAME, Owner, read_frame};
use crate::ready::Rule;
use crate::server::actor::{Control, ProcessEvent, Running};

/// The variable of a test hub that names the file of answers: a JSON object whose keys are a method, or a method, a
/// space and the last part of the asked file's name.
#[cfg(feature = "test-hooks")]
pub(crate) const VAR: &str = "DRGNX_TEST_LSP_STAND_IN";

/// What the server process does and heard.
#[derive(Default)]
pub(crate) struct Script {
    pub(crate) pulls: bool,
    /// What it answers to a question about problems.
    pub(crate) pulled: Mutex<Vec<Value>>,
    /// It gives no answer to `references`.
    pub(crate) holds: bool,
    pub(crate) heard: Mutex<Vec<Value>>,
    pub(crate) out: Mutex<Option<mpsc::UnboundedSender<Value>>>,
    /// The answer to a method, by the keys of [`VAR`].
    pub(crate) canned: BTreeMap<String, Value>,
}

impl Script {
    /// The canned answer to the request MESSAGE of METHOD.
    fn answer(&self, method: &str, message: &Value) -> Option<&Value> {
        let uri = message["params"]["textDocument"]["uri"].as_str();
        let file = uri.and_then(|u| u.rsplit('/').next()).unwrap_or_default();
        self.canned
            .get(&format!("{method} {file}"))
            .or_else(|| self.canned.get(method))
    }
}

struct Kill(mpsc::UnboundedSender<ProcessEvent>);

impl Control for Kill {
    fn kill(&self) {
        // the watch of a process that is gone takes nothing
        drop(self.0.send(ProcessEvent::Exited {
            log: "killed".into(),
            killed_for_memory: None,
        }));
    }
}

async fn hear(
    script: Arc<Script>,
    input: DuplexStream,
    out: mpsc::UnboundedSender<Value>,
    events: mpsc::UnboundedSender<ProcessEvent>,
) {
    let mut input = BufReader::new(input);
    while let Ok(Some(message)) = read_frame(&mut input, MAX_FRAME).await {
        saman::lock(&script.heard).push(message.clone());
        let method = message["method"].as_str().unwrap_or_default();
        if method == "exit" {
            break;
        }
        let Some(id) = message.get("id") else {
            continue;
        };
        let result = match method {
            "initialize" => json!({"capabilities": {"diagnosticProvider": script.pulls}}),
            "textDocument/diagnostic" => {
                json!({"kind": "full", "items": *saman::lock(&script.pulled)})
            }
            "textDocument/references" if script.holds => continue,
            _ => script
                .answer(method, &message)
                .cloned()
                .unwrap_or(Value::Null),
        };
        drop(out.send(json!({"jsonrpc": "2.0", "id": id, "result": result})));
    }
    drop(events.send(ProcessEvent::Exited {
        log: String::new(),
        killed_for_memory: None,
    }));
}

/// A started server that SCRIPT plays.
pub(crate) fn process(script: &Arc<Script>) -> Running {
    let (writer, input) = duplex(64 * 1024);
    let (mut output, reader) = duplex(64 * 1024);
    let (events, watch) = mpsc::unbounded_channel();
    let (out, mut said) = mpsc::unbounded_channel::<Value>();
    *saman::lock(&script.out) = Some(out.clone());
    crate::clock::spawn("test:server-says", async move {
        while let Some(message) = said.recv().await {
            let Ok(body) = serde_json::to_vec(&message) else {
                break;
            };
            let mut frame = vor::frame::head(body.len(), &[]);
            frame.extend(body);
            if output.write_all(&frame).await.is_err() {
                break;
            }
        }
    });
    crate::clock::spawn(
        "test:server-hears",
        hear(script.clone(), input, out, events.clone()),
    );
    Running {
        reader: Box::new(reader),
        writer: Box::new(writer),
        owner: Owner {
            rule: Rule::Initialized,
            settings: Box::new(|_, _| Value::Null),
            limits: Limits::default(),
        },
        initialize: json!({}),
        control: Box::new(Kill(events)),
        events: watch,
    }
}

/// The server that answers from FILE ([`VAR`]).
#[cfg(feature = "test-hooks")]
pub(crate) async fn from_file(file: String) -> Result<Running, String> {
    let text = crate::clock::blocking(move |b| {
        eitri::read_string(b, std::path::Path::new(&file), 1 << 20)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let canned = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(process(&Arc::new(Script {
        canned,
        ..Script::default()
    })))
}
