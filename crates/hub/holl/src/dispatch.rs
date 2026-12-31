//! The dispatcher (design 4.3, the contract's order): every line is checked before anything runs.
//!
//! 1. an unknown method → `no-method`;
//! 2. a class the method does not take → `not-allowed`;
//! 3. a call on a user connection whose hello said a newer protocol → `proto`;
//! 4. the typed decode → `invalid-params` with its `path` (keys the method does not know are dropped and listed);
//! 5. a method that writes while work.db is newer than this hub → `schema`;
//! 6. the handler, whose failure is `internal`.
//!
//! [`prelude`] is steps 1–5 with no handler: the connection loop and the fuzz target call it.  A refusal is logged and
//! counted by [`Refusals::note`], with the method, the code, the class and the path, never the params or the message
//! (a decode error's message can quote a value: a key, a prompt).

use runstav::line;
use runstav::methods::Params;
use runstav::methods::hub::Refusals as RefusalsResult;
use runstav::registry::{self, Class, Method};
use runstav::service::Service;
use runstav::wire::{Error, ErrorCode, Id, Request};
use serde_json::{Value, json};
use std::collections::VecDeque;

/// How many refusals `status` lists.
pub const KEEP: usize = 20;

/// The longest method name a refusal keeps (a client may send anything there).
const METHOD_CHARS: usize = 64;

/// A request that passed steps 1–5.
pub struct Call {
    /// None for a notification: dispatched, never answered.
    pub id: Option<Id>,
    pub method: &'static Method,
    pub params: Params,
    /// The dotted paths of the keys dropped (the answer's `ignored`).
    pub ignored: Vec<String>,
}

/// A request refused before its handler.
#[derive(Debug)]
pub struct Refusal {
    /// The id to answer; none for a notification (counted and logged, not answered).
    pub id: Option<Id>,
    /// The method asked for, when the line had one.
    pub method: Option<String>,
    pub error: Error,
}

/// What [`prelude`] gives instead of a [`Call`].
#[derive(Debug)]
pub enum ErrorAnswerOrDrop {
    /// Refused: answered when it has an id; always counted.
    Refused(Refusal),
    /// A line that is no request and has no id: logged and dropped (nobody waits for it).
    Drop(String),
    /// A call of a method that a service serves: it passed steps 1 to 3 and goes there undecoded.
    Elsewhere(Box<Routed>),
}

/// A call to forward to a service.
pub struct Routed {
    pub id: Option<Id>,
    pub method: &'static str,
    pub service: Service,
    /// The client's params as they came: the service decodes them.
    pub params: Value,
    /// The dropped top-level keys of the line.
    pub ignored: Vec<String>,
}

/// The params are the client's and can hold a key: they are not shown.
impl std::fmt::Debug for Routed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routed")
            .field("id", &self.id)
            .field("method", &self.method)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

/// Steps 1–4 for LINE on a connection of CLASS whose hello said PROTO (0: no hello).
pub fn prelude(class: Class, proto: u32, line: &str) -> Result<Call, ErrorAnswerOrDrop> {
    prelude_over(registry::find, class, proto, line)
}

/// [`prelude`] with step 2b: JUDGE refuses a method that this caller may not call, after its class and before it is
/// forwarded or decoded ([`crate::gate`]).
pub fn prelude_judged(
    class: Class,
    proto: u32,
    line: &str,
    judge: &mut dyn FnMut(&'static Method) -> Option<Error>,
) -> Result<Call, ErrorAnswerOrDrop> {
    prelude_with(registry::find, class, proto, line, judge)
}

/// [`prelude`] with the registry FIND reads: a test gives it a row of a service.
fn prelude_over(
    find: impl Fn(&str) -> Option<&'static Method>,
    class: Class,
    proto: u32,
    line: &str,
) -> Result<Call, ErrorAnswerOrDrop> {
    prelude_with(find, class, proto, line, &mut |_| None)
}

fn prelude_with(
    find: impl Fn(&str) -> Option<&'static Method>,
    class: Class,
    proto: u32,
    line: &str,
    judge: &mut dyn FnMut(&'static Method) -> Option<Error>,
) -> Result<Call, ErrorAnswerOrDrop> {
    let v = line::parse_strict(line).map_err(|e| match e.id {
        Some(id) => refuse_with(Some(id), None, ErrorCode::InvalidParams, e.message, e.path),
        None => ErrorAnswerOrDrop::Drop(format!(
            "a line that is no request and has no id: {}",
            e.message
        )),
    })?;
    // a top-level key besides id, method and params (a test client's `__seq` sent to a hub without the sequencer) is
    // dropped and listed in `ignored` by its name
    let extra: Vec<String> = v.as_object().map_or_else(Vec::new, |o| {
        o.keys()
            .filter(|k| !matches!(k.as_str(), "id" | "method" | "params"))
            .cloned()
            .collect()
    });
    let req: Request = match serde_json::from_value(v) {
        Ok(r) => r,
        Err(e) => {
            // the line is an object (parse_strict): its id, when it reads, is answered
            let id = line::parse_strict(line)
                .ok()
                .and_then(|v| v.get("id").cloned())
                .and_then(|i| serde_json::from_value::<Id>(i).ok());
            return Err(match id {
                Some(id) => refuse_with(
                    Some(id),
                    None,
                    ErrorCode::InvalidParams,
                    format!("not a request: {e}"),
                    None,
                ),
                None => {
                    ErrorAnswerOrDrop::Drop(format!("a line that is no request and has no id: {e}"))
                }
            });
        }
    };
    let refuse = |code, message: String, path| {
        refuse_with(
            req.id.clone(),
            Some(req.method.clone()),
            code,
            message,
            path,
        )
    };
    // 1
    let Some(m) = find(&req.method) else {
        return Err(refuse(
            ErrorCode::NoMethod,
            format!("no method {}", cut(&req.method)),
            None,
        ));
    };
    // 2
    if !m.allows(class) {
        let message = if class == Class::Service && m.allows(Class::User) {
            format!(
                "{} needs the user's capability (an editor or CLI of an older drgnx: update it)",
                m.name
            )
        } else {
            format!(
                "{} is not allowed on this connection ({} class)",
                m.name,
                class.name()
            )
        };
        return Err(refuse(ErrorCode::NotAllowed, message, None));
    }
    // 2b
    if let Some(e) = judge(m) {
        return Err(refuse(e.code, e.message, e.path));
    }
    // 3
    if class == Class::User && m.name != "hello" && proto > registry::PROTO {
        return Err(refuse(
            ErrorCode::Proto,
            format!(
                "this hub speaks protocol {}, the connection's hello said {proto}: restart the hub (drgnx hub stop)",
                registry::PROTO
            ),
            None,
        ));
    }
    // a service's method: the service decodes the params and answers
    if let Some(service) = m.served_by {
        return Err(ErrorAnswerOrDrop::Elsewhere(Box::new(Routed {
            id: req.id.clone(),
            method: m.name,
            service,
            params: req.params,
            ignored: extra,
        })));
    }
    // 4
    let (params, mut ignored) =
        (m.decode)(&req.params).map_err(|e| refuse(ErrorCode::InvalidParams, e.message, e.path))?;
    ignored.extend(extra);
    Ok(Call {
        id: req.id,
        method: m,
        params,
        ignored,
    })
}

/// A method name as a refusal keeps it: at most [`METHOD_CHARS`] characters.
fn cut(method: &str) -> &str {
    match method.char_indices().nth(METHOD_CHARS) {
        Some((i, _)) => &method[..i],
        None => method,
    }
}

fn refuse_with(
    id: Option<Id>,
    method: Option<String>,
    code: ErrorCode,
    message: String,
    path: Option<String>,
) -> ErrorAnswerOrDrop {
    ErrorAnswerOrDrop::Refused(Refusal {
        id,
        method,
        error: Error::new(code, message).with_path_opt(path),
    })
}

/// The refusals the hub counted, and the last [`KEEP`] (newest first) for `status`.
#[derive(Default)]
pub struct Refusals {
    count: u64,
    last: VecDeque<Value>,
}

impl Refusals {
    /// Count and log a refusal of METHOD on connection CONN of CLASS, at AT (RFC 3339).  Only the method (cut to 64
    /// characters), the code, the class and the path are kept and logged.
    pub fn note(
        &mut self,
        at: String,
        conn: u64,
        class: Class,
        method: Option<&str>,
        error: &Error,
    ) {
        let method = method.map(cut);
        let code = serde_json::to_value(error.code).expect("a code serializes");
        let code = code.as_str().unwrap_or_default();
        tracing::info!(
            conn,
            method,
            code,
            class = class.name(),
            path = error.path.as_deref(),
            "refused a call"
        );
        self.count += 1;
        let mut entry = json!({"at": at, "code": code, "class": class.name()});
        if let Some(m) = method {
            entry["method"] = json!(m);
        }
        if let Some(p) = &error.path {
            entry["path"] = json!(p);
        }
        self.last.push_front(entry);
        self.last.truncate(KEEP);
    }

    pub fn status(&self) -> RefusalsResult {
        RefusalsResult {
            count: self.count,
            last: self.last.iter().cloned().collect(),
        }
    }
}

pub use stofn::caller::Caller;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::conn::Outbox;
    use crate::front::Front;
    use crate::hello::{Session, Socket};
    use runstav::proof::Cap;
    use std::sync::Arc;

    fn refused(r: Result<Call, ErrorAnswerOrDrop>) -> Refusal {
        match r {
            Err(ErrorAnswerOrDrop::Refused(r)) => r,
            Err(ErrorAnswerOrDrop::Drop(why)) => panic!("dropped: {why}"),
            Err(ErrorAnswerOrDrop::Elsewhere(r)) => panic!("{} forwarded", r.method),
            Ok(c) => panic!("{} passed", c.method.name),
        }
    }

    fn code(r: Result<Call, ErrorAnswerOrDrop>) -> ErrorCode {
        refused(r).error.code
    }

    #[test]
    fn the_steps_come_in_the_contracts_order() {
        use Class::*;
        // 1 before 2: an unknown method is no-method for every class
        assert_eq!(
            code(prelude(Service, 0, r#"{"id":1,"method":"no/such"}"#)),
            ErrorCode::NoMethod
        );
        // 2 before 3 and 4: a service connection's bad params on a writing method are not-allowed
        let r = refused(prelude(
            Service,
            9,
            r#"{"id":1,"method":"job/stop","params":{"id":5}}"#,
        ));
        assert_eq!(r.error.code, ErrorCode::NotAllowed);
        assert_eq!(
            r.error.message,
            "job/stop needs the user's capability (an editor or CLI of an older drgnx: update it)"
        );
        let r = refused(prelude(Agent, 0, r#"{"id":1,"method":"job/stop"}"#));
        assert_eq!(
            r.error.message,
            "job/stop is not allowed on this connection (agent class)"
        );
        // 3 before 4: a newer hello's user call is proto, bad params or not; hello itself never is
        assert_eq!(
            code(prelude(
                User,
                2,
                r#"{"id":1,"method":"job/stop","params":{"id":5}}"#
            )),
            ErrorCode::Proto
        );
        assert_eq!(
            code(prelude(User, 2, r#"{"id":1,"method":"hello","params":{}}"#)),
            ErrorCode::InvalidParams
        );
        // proto only judges user connections (a service one is no client of this protocol's)
        assert!(prelude(Service, 2, r#"{"id":1,"method":"ping"}"#).is_ok());
        // 4: bad params of a writing method are invalid-params, with the path
        let r = refused(prelude(
            User,
            1,
            r#"{"id":1,"method":"job/stop","params":{"id":5}}"#,
        ));
        assert_eq!(r.error.code, ErrorCode::InvalidParams);
        assert_eq!(r.error.path.as_deref(), Some("id"));
        // a method's dropped keys are listed
        let c = prelude(
            User,
            1,
            r#"{"id":"x","method":"job/status","params":{"q":1}}"#,
        )
        .unwrap_or_else(|_| panic!("refused"));
        assert_eq!(c.method.name, "job/status");
        assert_eq!(c.id, Some(Id::Str("x".into())));
        assert_eq!(c.ignored, ["q"]);
        // no hello (proto 0) on a user connection is not proto
        assert!(prelude(User, 0, r#"{"id":1,"method":"job/status"}"#).is_ok());
    }

    /// A row that the index service serves, made of `ping`'s.
    fn elsewhere() -> &'static Method {
        let ping = registry::find("ping").expect("ping");
        Box::leak(Box::new(Method {
            name: "t/elsewhere",
            served_by: Some(Service::Index),
            ..*ping
        }))
    }

    /// A call of a service's method is checked for its class, then goes on with its params as they came.
    #[test]
    fn a_call_of_a_service_is_forwarded_undecoded() {
        let row = elsewhere();
        let line = r#"{"id":1,"method":"t/elsewhere","params":{"anything":[1]},"x":2}"#;
        let over = |class| prelude_over(|_| Some(row), class, 0, line);
        let Err(ErrorAnswerOrDrop::Elsewhere(r)) = over(Class::User) else {
            panic!("not forwarded");
        };
        assert_eq!((r.method, r.service), ("t/elsewhere", Service::Index));
        assert_eq!(r.id, Some(Id::Num(1)));
        assert_eq!(r.params, json!({"anything": [1]}));
        assert_eq!(r.ignored, ["x"]);
        assert!(
            !format!("{r:?}").contains("anything"),
            "its params are in no text"
        );
        // the checks of the hub come first
        let denied = Method {
            classes: &[Class::User],
            served_by: Some(Service::Index),
            ..*row
        };
        let denied: &'static Method = Box::leak(Box::new(denied));
        assert_eq!(
            code(prelude_over(|_| Some(denied), Class::Agent, 0, line)),
            ErrorCode::NotAllowed
        );
    }

    /// The lines of SOURCE that bind what the params of VARIANT hold. A call that the hub makes itself (`ask(Params::…`)
    /// builds them and reads nothing.
    fn readers(variant: &str, source: &str) -> Vec<usize> {
        let binding = format!("Params::{variant}(");
        source
            .lines()
            .enumerate()
            .filter(|(_, line)| {
                line.match_indices(&binding).any(|(at, _)| {
                    !line[at + binding.len()..].starts_with("_)") && !line[..at].ends_with(".ask(")
                })
            })
            .map(|(n, _)| n + 1)
            .collect()
    }

    /// The `.rs` files under DIR.
    fn sources(b: &saman::Blocking, dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in eitri::fs::read_dir(b, dir).expect("readable").flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                sources(b, &path, out);
            } else if path.extension().is_some_and(|x| x == "rs") {
                out.push(path);
            }
        }
    }

    /// No gate of the hub reads the params of a row that a service serves: the hub forwards them undecoded, so a gate
    /// that read them would be skipped.
    #[test]
    fn no_hub_code_reads_the_params_of_a_routed_row() {
        let text = "Params::SearchRead(p) => gate(p),\n Params::SearchRead(_) => {}\nParams::SearchReadX(p)\n\
                    index.ask(Params::SearchRead(Empty {}))";
        assert_eq!(readers("SearchRead", text), [1]);
        saman::entry(|b| {
            let mut files = Vec::new();
            sources(
                b,
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
                &mut files,
            );
            let printed = registry::methods_json();
            let rows = printed["methods"].as_array().expect("methods");
            for m in rows
                .iter()
                .filter_map(|m| registry::find(m["name"].as_str()?))
                .filter(|m| m.served_by.is_some())
            {
                for file in &files {
                    let source = eitri::fs::read_to_string(b, file).expect("readable");
                    assert!(
                        readers(m.variant, &source).is_empty(),
                        "{} reads the params of {}, which a service serves",
                        file.display(),
                        m.name
                    );
                }
            }
        })
        .expect("a blocking thread");
    }

    #[test]
    fn lines_that_are_no_request() {
        use Class::*;
        // a duplicate key, with the id read: invalid-params at its path
        let r = refused(prelude(
            User,
            1,
            r#"{"id":4,"method":"ping","params":{"a":1,"a":2}}"#,
        ));
        assert_eq!(r.id, Some(Id::Num(4)));
        assert_eq!(r.error.code, ErrorCode::InvalidParams);
        assert_eq!(r.error.path.as_deref(), Some("params.a"));
        // not JSON, with an id: answered; without one: dropped
        assert_eq!(
            refused(prelude(User, 1, r#"{"id":7,"method":"#)).id,
            Some(Id::Num(7))
        );
        assert!(matches!(
            prelude(User, 1, r#"{"method":"#),
            Err(ErrorAnswerOrDrop::Drop(_))
        ));
        // JSON but no request (no method): answered when the id reads
        let r = refused(prelude(User, 1, r#"{"id":8}"#));
        assert_eq!(
            (r.id, r.error.code),
            (Some(Id::Num(8)), ErrorCode::InvalidParams)
        );
        assert!(matches!(
            prelude(User, 1, r#"{"x":1}"#),
            Err(ErrorAnswerOrDrop::Drop(_))
        ));
        // a refused notification has no id to answer
        let r = refused(prelude(Service, 0, r#"{"method":"job/stop"}"#));
        assert_eq!((r.id, r.method.as_deref()), (None, Some("job/stop")));
        // a notification that passes is a call without an id
        assert!(prelude(Service, 0, r#"{"method":"ping"}"#).is_ok_and(|c| c.id.is_none()));
    }

    #[test]
    fn refusals_keep_the_last_twenty_newest_first() {
        let mut r = Refusals::default();
        let e = |code| Error::new(code, "m");
        for i in 0..25 {
            r.note(
                format!("t{i}"),
                1,
                Class::Service,
                Some("job/stop"),
                &e(ErrorCode::NotAllowed),
            );
        }
        let long = "x".repeat(200);
        r.note(
            "t".into(),
            1,
            Class::User,
            Some(&long),
            &e(ErrorCode::NoMethod),
        );
        let s = r.status();
        assert_eq!(s.count, 26);
        assert_eq!(s.last.len(), KEEP);
        assert_eq!(s.last[0]["method"].as_str().unwrap().chars().count(), 64);
        assert_eq!(s.last[1]["at"], "t24");
        assert_eq!(
            s.last[1],
            json!({"at": "t24", "method": "job/stop", "code": "not-allowed", "class": "service"})
        );
    }

    /// A front on DIR's work.db (the store opened on a blocking thread).
    async fn front(dir: &std::path::Path) -> Arc<Front> {
        let work_db = crate::store::WorkDb::spawn(dir.join("work.db")).unwrap();
        let file = dir.join("work.db");
        let coord = crate::clock::blocking(move |b| norn::store::CoordDb::spawn(b, file))
            .await
            .unwrap();
        let f = Arc::new(Front::new(
            Cap::generate().unwrap(),
            dir.join("hub-x.sock"),
            work_db,
            coord,
        ));
        f.start_owners();
        f
    }

    /// A user connection: its hello said proto 1 with a valid proof.
    fn user(front: &Front) -> Session {
        let mut s = Session::new(front.next_conn(), Socket::Main);
        s.class = Class::User;
        s.proto = 1;
        s.hello_done = true;
        s
    }

    #[test]
    fn a_refusal_log_has_no_params() {
        saman::entry(|b| {
        saman::block_on_current(async move {
            const CANARY: &str = "sk-canary-1f2e3d";
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let log = annall::daily::capture();
            let out = Arc::new(Outbox::new(1));
            // a service connection: not-allowed
            let mut service = Session::new(f.next_conn(), Socket::Main);
            f.line(
            &mut service,
            &out,
            &format!(r#"{{"id":1,"method":"gateway/keys","params":{{"keys":{{"openrouter":"{CANARY}"}}}}}}"#),
        )
        .await;
            // a user connection: invalid-params whose decode error quotes the value
            let mut u = user(&f);
            f.line(
                &mut u,
                &out,
                &format!(r#"{{"id":2,"method":"gateway/keys","params":{{"keys":"{CANARY}"}}}}"#),
            )
            .await;
            let answers = out.take_lines();
            assert_eq!(answers.len(), 2, "{answers:?}");
            assert!(answers[0].contains("not-allowed"), "{answers:?}");
            // the client gets the message (it sent the value); the log and status never do
            assert!(
                answers[1].contains("invalid-params") && answers[1].contains(CANARY),
                "{answers:?}"
            );
            let logged = String::from_utf8(saman::lock(&log).clone()).unwrap();
            assert!(
                logged.contains("gateway/keys"),
                "the refusals are logged: {logged}"
            );
            assert!(logged.contains("invalid-params"), "{logged}");
            assert!(
                !logged.contains("canary"),
                "the log has the params: {logged}"
            );
            let status = serde_json::to_string(&f.status(b)).unwrap();
            assert!(status.contains("\"count\":2"), "{status}");
            assert!(
                !status.contains("canary"),
                "status has the params: {status}"
            );
            f.end_now().await;
        })
    }).unwrap();
    }

    /// Review m2 (design §6.2, fail closed): a hub that could not be hardened (on macOS, started under a debugger)
    /// takes no key over `gateway/keys`, says why, and its status says so too; once hardened it takes them.
    #[test]
    fn an_unhardened_hub_takes_no_key() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let out = Arc::new(Outbox::new(1));
            let mut u = user(&f);
            let keys = r#"{"id":1,"method":"gateway/keys","params":{"keys":{"openrouter":"sk-canary-m2"}}}"#;
            f.gate.set_hardened(Err(villa::Error::unavailable(
                "cannot deny debuggers the hub: busy",
            )));
            f.line(&mut u, &out, keys).await;
            let answer = out.take_lines().join("\n");
            assert!(
                answer.contains("not-allowed")
                    && answer
                        .contains("this hub cannot protect keys: cannot deny debuggers the hub"),
                "{answer}"
            );
            assert!(f.gate.keys_held().providers.is_empty());
            let status = f.gate.status();
            assert_eq!(
                status.keys_refused.as_deref(),
                Some("cannot deny debuggers the hub: busy")
            );
            f.gate.set_hardened(Ok(()));
            f.line(&mut u, &out, keys).await;
            let answer = out.take_lines().join("\n");
            assert!(answer.contains(r#""result":true"#), "{answer}");
            assert_eq!(f.gate.keys_held().providers.len(), 1);
            assert!(f.gate.status().keys_refused.is_none());
            f.end_now().await;
        })
    }
}
