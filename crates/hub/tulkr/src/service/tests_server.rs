//! The whole [`Service`] over a server that is in this process: what it sends by itself and what it answers, the views
//! that it is told of, and the questions that are taken back. The clock is paused.

use super::*;
use crate::client::{MAX_FRAME, read_frame};
use crate::server::actor::{Control, ProcessEvent};
use hattr::reads::Reads;
use tokio::io::{AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::sync::mpsc;

const ROOT: &str = "/w";
const FILE: &str = "/w/a.rs";
const OTHER: &str = "/w/b.rs";

/// What the server process does and heard.
#[derive(Default)]
struct Script {
    pulls: bool,
    /// What it answers to a question about problems.
    pulled: Mutex<Vec<Value>>,
    /// It gives no answer to `references`.
    holds: bool,
    heard: Mutex<Vec<Value>>,
    out: Mutex<Option<mpsc::UnboundedSender<Value>>>,
}

impl Script {
    fn methods(&self, method: &str) -> Vec<Value> {
        saman::lock(&self.heard)
            .iter()
            .filter(|m| m["method"] == method)
            .cloned()
            .collect()
    }

    /// The server says by itself DIAGNOSTICS of PATH; VERSION is null for a server that names none.
    fn publishes(&self, path: &str, version: Value, diagnostics: &[Value]) {
        let mut params =
            json!({"uri": answers::uri_of(Path::new(path)), "diagnostics": diagnostics});
        if !version.is_null() {
            params["version"] = version;
        }
        let note = json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params});
        let out = saman::lock(&self.out).clone().expect("a server runs");
        out.send(note).expect("the server writes");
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
            _ => Value::Null,
        };
        drop(out.send(json!({"jsonrpc": "2.0", "id": id, "result": result})));
    }
    drop(events.send(ProcessEvent::Exited {
        log: String::new(),
        killed_for_memory: None,
    }));
}

fn process(script: &Arc<Script>) -> Running {
    let (writer, input) = duplex(64 * 1024);
    let (mut output, reader) = duplex(64 * 1024);
    let (events, watch) = mpsc::unbounded_channel();
    let (out, mut said) = mpsc::unbounded_channel::<Value>();
    *saman::lock(&script.out) = Some(out.clone());
    crate::clock::spawn("test:server-says", async move {
        while let Some(message) = said.recv().await {
            let body = serde_json::to_vec(&message).expect("a message");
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

struct Values(BTreeMap<&'static str, Value>);

impl Reads for Values {
    fn read(&self, name: &str) -> villa::Result<Value> {
        self.0
            .get(name)
            .cloned()
            .ok_or_else(|| villa::Error::invalid("no such setting"))
    }
    fn read_strict(&self, name: &str, _project: &str) -> villa::Result<(Value, bool)> {
        Ok((self.read(name)?, false))
    }
    fn read_sent(&self, _name: &str, _project: &str) -> villa::Result<Option<Value>> {
        Ok(None)
    }
    fn generation(&self) -> u64 {
        0
    }
}

struct Fake {
    settings: Arc<hattr::Settings>,
    reads: Arc<Values>,
    bus: straumr::Bus,
    /// The editor's text of each file.
    texts: Mutex<BTreeMap<PathBuf, String>>,
}

impl hattr::host::Reader for Fake {
    fn reads(&self) -> Arc<dyn Reads> {
        self.reads.clone()
    }
    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }
    fn broadcast(&self, _event: &str, _data: Value) {}
}

impl hattr::host::Base for Fake {
    fn settings(&self) -> &Arc<hattr::Settings> {
        &self.settings
    }
}

impl Host for Fake {
    fn languages(&self) -> Arc<skald::builtin::Languages> {
        skald::builtin::opened()
    }
    fn sandbox(&self) -> Boxed<'_, Result<Arc<crate::host::Sandboxing>, String>> {
        Box::pin(async { Err("a test starts no program".to_owned()) })
    }
    fn trusted<'a>(&'a self, _root: &'a Path) -> Boxed<'a, bool> {
        Box::pin(async { true })
    }
    fn refusals<'a>(
        &'a self,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<Option<String>>>> {
        let kept_out = |p: &PathBuf| {
            p.ends_with("private.rs")
                .then(|| "the file is kept out".to_owned())
        };
        Box::pin(async move { Ok(paths.iter().map(kept_out).collect()) })
    }
    fn unwritable<'a>(
        &'a self,
        _root: &'a Path,
        paths: Vec<PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<Option<String>>>> {
        Box::pin(async move { Ok(vec![None; paths.len()]) })
    }
    fn deny_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }
    fn memory(&self) -> Boxed<'_, crate::host::Memory> {
        let room = 1 << 20;
        Box::pin(async move {
            crate::host::Memory {
                total: room,
                free: room,
            }
        })
    }
    fn server_dir<'a>(&'a self, root: &'a Path, _id: &'a str) -> Boxed<'a, villa::Result<PathBuf>> {
        Box::pin(async move { Ok(root.to_path_buf()) })
    }
    fn home(&self) -> Option<PathBuf> {
        None
    }
    fn texts<'a>(
        &'a self,
        _root: &'a Path,
        _conn: u64,
        _kind: Kind,
    ) -> Boxed<'a, villa::Result<Texts>> {
        let texts = saman::lock(&self.texts).clone();
        Box::pin(async move {
            Ok(Texts {
                texts,
                unknown: Vec::new(),
            })
        })
    }
}

/// The id of the server that answers for rust.
fn rust_server() -> String {
    let languages = skald::builtin::opened();
    server_for(&languages, "rust")
        .expect("a pack's server")
        .id
        .clone()
}

fn service(script: Script) -> (Arc<Service<Fake>>, Arc<Script>) {
    let id = rust_server();
    let mut each = serde_json::Map::new();
    each.insert(id, json!({"command": ["/bin/server"]}));
    let reads = Values(BTreeMap::from([
        ("servers.here", json!(true)),
        ("servers.idle-stop", json!(10)),
        ("servers.restarts", json!(0)),
        ("servers.wait", json!(5)),
        ("servers.each", Value::Object(each)),
        ("servers.project-code", json!([ROOT])),
    ]));
    let host = Fake {
        settings: Arc::new(hattr::Settings::new()),
        reads: Arc::new(reads),
        bus: straumr::Bus::new(straumr::Limits::default()),
        texts: Mutex::new(BTreeMap::from([(PathBuf::from(FILE), "one\n".to_owned())])),
    };
    let service = Service::new(Arc::new(host));
    let script = Arc::new(script);
    let of = script.clone();
    *saman::lock(&service.live.stand_in) = Some(Box::new(move || process(&of)));
    (service, script)
}

fn question(path: &str, what: What) -> Ask {
    Ask {
        root: ROOT.into(),
        path: path.into(),
        conn: 1,
        caller: Caller::Person,
        kind: Kind::Reads,
        what,
        over: None,
    }
}

/// Whether the answer about PATH says that the server has not yet said anything of the text of now.
async fn pending(service: &Service<Fake>, path: &str) -> bool {
    let answer = service.ask(question(path, What::Diagnostics)).await;
    answer.expect("an answer")["pending"] == json!(true)
}

/// What an agent gets when it asks about the problems of PATH.
async fn to_agent(service: &Service<Fake>, path: &str) -> villa::Result<Value> {
    let mut asked = question(path, What::Diagnostics);
    asked.caller = Caller::Agent;
    service.ask(asked).await
}

/// The messages of the problems that a person is shown of PATH.
async fn shown(service: &Service<Fake>, path: &str) -> Vec<String> {
    let answer = service
        .ask(question(path, What::Diagnostics))
        .await
        .expect("an answer");
    answer["problems"]
        .as_array()
        .expect("a list")
        .iter()
        .filter_map(|p| p["message"].as_str().map(str::to_owned))
        .collect()
}

fn problem(message: &str, source: &str) -> Value {
    let range = json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}});
    json!({"range": range, "severity": 1, "message": message, "source": source})
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        crate::clock::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

/// How many changes of the problems the windows heard of.
fn heard_of(service: &Service<Fake>) -> u64 {
    let store = straumr::StoreId(DIAGNOSTICS.to_owned());
    service.host().bus.head(&store).map_or(0, |c| c.version)
}

#[test]
fn a_server_that_only_sends_its_problems_shows_them() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script::default());
        assert_eq!(shown(&service, FILE).await, Vec::<String>::new());
        assert!(script.methods("textDocument/diagnostic").is_empty());
        let agent = |text: &str| Ask {
            caller: Caller::Agent,
            kind: Kind::Changes,
            over: Some(Arc::new(BTreeMap::from([(
                PathBuf::from(FILE),
                text.to_owned(),
            )]))),
            ..question(FILE, What::Diagnostics)
        };
        let silent = service.ask(agent("one\n")).await;
        assert!(silent.is_err(), "silence is no pass: {silent:?}");
        // a server that names no version speaks of the newest text that it got
        script.publishes(FILE, Value::Null, &[problem("bad", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        until("the windows hear of it", || heard_of(&service) > 0).await;
        assert_eq!(shown(&service, FILE).await, ["bad"]);
        let said = service.ask(agent("one\n")).await.expect("an answer");
        assert_eq!(said["problems"][0]["message"], "bad");
    })
}

#[test]
fn what_a_server_answers_and_what_it_sends_show_together_and_once() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script {
            pulls: true,
            pulled: Mutex::new(vec![problem("bad", "analyzer")]),
            ..Script::default()
        });
        assert_eq!(shown(&service, FILE).await, ["bad"]);
        script.publishes(
            FILE,
            json!(1),
            &[problem("bad", "compiler"), problem("worse", "compiler")],
        );
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        assert_eq!(shown(&service, FILE).await, ["bad", "worse"]);
        // an empty report takes its marks away, and no more than its own
        script.publishes(FILE, json!(1), &[]);
        until("the report is gone", || {
            service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        assert_eq!(shown(&service, FILE).await, ["bad"]);
    })
}

#[test]
fn a_new_text_is_not_known_until_the_server_reports_on_it() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script::default());
        assert!(pending(&service, FILE).await, "nothing was said yet");
        script.publishes(FILE, json!(1), &[problem("old", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        assert!(!pending(&service, FILE).await);
        saman::lock(&service.host().texts).insert(FILE.into(), "two\n".to_owned());
        assert!(
            pending(&service, FILE).await,
            "the report was of the text before"
        );
        // the first report of the new text has nothing in it: the windows hear of it, so they drop their marks
        let before = heard_of(&service);
        script.publishes(FILE, json!(2), &[]);
        until("the windows hear of the report", || {
            heard_of(&service) > before
        })
        .await;
        assert!(!pending(&service, FILE).await);
    })
}

#[test]
fn a_report_with_no_version_of_a_changed_text_is_not_given_to_an_agent() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script::default());
        shown(&service, FILE).await;
        saman::lock(&service.host().texts).insert(FILE.into(), "two\n".to_owned());
        shown(&service, FILE).await;
        // it can be of either text
        script.publishes(FILE, Value::Null, &[problem("which", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        assert_eq!(shown(&service, FILE).await, ["which"]);
        assert!(to_agent(&service, FILE).await.is_err());
        script.publishes(FILE, json!(2), &[problem("sure", "lint")]);
        until("the report is kept", || {
            service.problems(Path::new(ROOT))[0]["problems"][0]["message"] == "sure"
        })
        .await;
        let answer = to_agent(&service, FILE).await.expect("an answer");
        assert_eq!(answer["problems"][0]["message"], "sure");
    })
}

#[test]
fn no_report_of_an_old_text_marks_a_new_one() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script::default());
        shown(&service, FILE).await;
        script.publishes(FILE, json!(1), &[problem("old", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        saman::lock(&service.host().texts).insert(FILE.into(), "two\n".to_owned());
        assert_eq!(shown(&service, FILE).await, Vec::<String>::new());
        script.publishes(FILE, json!(1), &[problem("old", "lint")]);
        script.publishes(FILE, json!(2), &[problem("new", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        assert_eq!(shown(&service, FILE).await, ["new"]);
        script.publishes(FILE, json!(1), &[problem("old", "lint")]);
        script.publishes(OTHER, Value::Null, &[problem("not open", "lint")]);
        crate::clock::sleep(Duration::from_secs(1)).await;
        assert_eq!(shown(&service, FILE).await, ["new"]);
    })
}

#[test]
fn the_marks_go_with_the_file_and_with_the_server() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script::default());
        shown(&service, FILE).await;
        script.publishes(FILE, Value::Null, &[problem("bad", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        // the file is gone: the editor has no text of it and the disk none
        *saman::lock(&service.host().texts) =
            BTreeMap::from([(PathBuf::from(OTHER), "one\n".to_owned())]);
        shown(&service, OTHER).await;
        assert!(service.problems(Path::new(ROOT)).is_empty());

        script.publishes(OTHER, Value::Null, &[problem("bad", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        crate::clock::sleep(Duration::from_secs(1)).await;
        let before = heard_of(&service);
        let id = rust_server();
        service.stop(Path::new(ROOT), &id).expect("a server");
        until("the report is gone", || {
            service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        until("the windows hear of it", || heard_of(&service) > before).await;
        let gone = service.ask(question(OTHER, What::Diagnostics)).await;
        assert!(gone.is_err(), "the user stopped it: {gone:?}");
    })
}

#[test]
fn a_server_without_end_of_reports_wakes_the_windows_once_and_names_no_private_file() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script::default());
        let private = "/w/private.rs";
        saman::lock(&service.host().texts).insert(private.into(), "one\n".to_owned());
        shown(&service, FILE).await;
        shown(&service, private).await;
        script.publishes(private, Value::Null, &[problem("a secret name", "lint")]);
        until("the report is kept", || {
            !service.problems(Path::new(ROOT)).is_empty()
        })
        .await;
        assert_eq!(shown(&service, private).await, Vec::<String>::new());
        crate::clock::sleep(Duration::from_secs(1)).await;
        let before = heard_of(&service);
        for n in 0..300 {
            script.publishes(FILE, Value::Null, &[problem(&format!("{n}"), "lint")]);
        }
        until("the last report", || {
            service
                .problems(Path::new(ROOT))
                .iter()
                .any(|p| p["problems"][0]["message"] == "299")
        })
        .await;
        crate::clock::sleep(Duration::from_secs(1)).await;
        let said = heard_of(&service) - before;
        assert!((1..=3).contains(&said), "{said} announcements");
    })
}

#[test]
fn a_replaced_question_is_taken_back_and_a_dropped_one_leaves_the_server_in_step() {
    saman::block_on_paused(async move {
        let (service, script) = service(Script {
            holds: true,
            ..Script::default()
        });
        let references = || {
            question(
                FILE,
                What::References {
                    at: At { line: 0, column: 0 },
                    declaration: false,
                },
            )
        };
        shown(&service, FILE).await;
        let stop = tokio::sync::Notify::new();
        let (replaced_one, ()) = tokio::join!(service.ask_until(references(), &stop), async {
            until("the question is asked", || {
                !script.methods("textDocument/references").is_empty()
            })
            .await;
            stop.notify_one();
        });
        assert_eq!(replaced_one.expect_err("replaced").message(), REPLACED);
        until("it is taken back", || {
            !script.methods("$/cancelRequest").is_empty()
        })
        .await;

        // a call that is dropped while it waits: the server has the text that it was told of, and no other
        saman::lock(&service.host().texts).insert(FILE.into(), "two\n".to_owned());
        let dropped =
            crate::clock::timeout(Duration::from_secs(1), service.ask(references())).await;
        assert!(dropped.is_err());
        assert_eq!(script.methods("textDocument/didChange").len(), 1);
        shown(&service, FILE).await;
        assert_eq!(script.methods("textDocument/didChange").len(), 1);
        saman::lock(&service.host().texts).insert(FILE.into(), "three\n".to_owned());
        shown(&service, FILE).await;
        let changes = script.methods("textDocument/didChange");
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[1]["params"]["textDocument"]["version"], 3);
        assert_eq!(script.methods("textDocument/didOpen").len(), 1);
    })
}
