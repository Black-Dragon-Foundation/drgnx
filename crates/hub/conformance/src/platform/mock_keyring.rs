//! `keyring --socket PATH [--log FILE] [--locked] [--no-entry] [--parent PID]`: a session bus of a test with a Secret
//! Service that holds one made-up entry, the one of Antigravity CLI. It prints `MOCK-KEYRING-READY 1` and serves until
//! its parent goes. The log is JSONL, `{"call": "INTERFACE.Member"}` for each call. No test reaches the user's bus.

use serde_json::json;
use std::fs::File;
use std::io::Write;
use std::sync::{Arc, Mutex};

use zbus::message::{Message, Type};
use zbus::{ObjectPath, Variant};

const LOGIN: &str = "/org/freedesktop/secrets/collection/made_up";
const ITEM: &str = "/org/freedesktop/secrets/collection/made_up/1";
const SESSION: &str = "/org/freedesktop/secrets/session/made_up";
/// The secret of the made-up entry.
pub const SECRET: &str = "made-up-sign-in";

#[derive(Default)]
struct Keyring {
    locked: bool,
    empty: bool,
    log: Option<Mutex<File>>,
}

pub fn run(b: &saman::Blocking, args: &[String]) {
    super::watch_parent(args);
    let has = |name: &str| args.iter().any(|a| a == name);
    let socket = super::flag(args, "--socket", 1)
        .and_then(|v| v.first())
        .unwrap_or_else(|| super::die("keyring needs --socket PATH"));
    let keyring = Arc::new(Keyring {
        locked: has("--locked"),
        empty: has("--no-entry"),
        log: super::open_log(b, args),
    });
    let listener = eitri::socket::listen_unix(b, std::path::Path::new(socket))
        .unwrap_or_else(|e| super::die(&format!("{socket}: {e}")));
    annall::out_line("MOCK-KEYRING-READY 1");
    for stream in listener.incoming() {
        let Ok(stream) = stream else { break };
        let keyring = keyring.clone();
        super::go(move |_b| saman::block_on_current(serve(stream, keyring)));
    }
}

async fn serve(stream: std::os::unix::net::UnixStream, keyring: Arc<Keyring>) {
    use zbus::export::ordered_stream::OrderedStreamExt as _;
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let built = zbus::connection::Builder::unix_stream(stream)
        .server(zbus::Guid::generate())
        .p2p()
        .build_message_stream()
        .await;
    let mut calls = match built {
        Ok(calls) => calls,
        Err(e) => {
            annall::err_line(&format!("mock keyring: a caller: {e}"));
            return;
        }
    };
    let conn = zbus::Connection::from(&calls);
    while let Some(Ok(call)) = calls.next().await {
        if call.message_type() == Type::MethodCall
            && let Err(e) = answer(&conn, &call, &keyring).await
        {
            annall::err_line(&format!("mock keyring: a call was not answered: {e}"));
        }
    }
}

/// The sign-in as `agy`'s keyring library reads it, from the bus that its environment names: the entry's secret, or why
/// not.
pub fn sign_in() -> villa::Result<Vec<u8>> {
    const BUS: &str = "org.freedesktop.secrets";
    const ROOT: &str = "/org/freedesktop/secrets";
    let why = |e: zbus::Error| villa::Error::io(e.to_string());
    saman::block_on_current(async {
        let bus = zbus::Connection::session().await.map_err(why)?;
        let attrs =
            std::collections::HashMap::from([("service", "gemini"), ("username", "antigravity")]);
        let found: Vec<zbus::OwnedObjectPath> = bus
            .call_method(
                Some(BUS),
                "/org/freedesktop/secrets/aliases/default",
                Some("org.freedesktop.Secret.Collection"),
                "SearchItems",
                &(attrs,),
            )
            .await
            .map_err(why)?
            .body()
            .deserialize()
            .map_err(why)?;
        let item = found
            .into_iter()
            .next()
            .ok_or_else(|| villa::Error::invalid("no entry"))?;
        let (_, session): (zbus::OwnedVariant, zbus::OwnedObjectPath) = bus
            .call_method(
                Some(BUS),
                ROOT,
                Some("org.freedesktop.Secret.Service"),
                "OpenSession",
                &("plain", Variant::from("")),
            )
            .await
            .map_err(why)?
            .body()
            .deserialize()
            .map_err(why)?;
        let (_, _, value, _): (zbus::OwnedObjectPath, Vec<u8>, Vec<u8>, String) = bus
            .call_method(
                Some(BUS),
                &item,
                Some("org.freedesktop.Secret.Item"),
                "GetSecret",
                &(&session,),
            )
            .await
            .map_err(why)?
            .body()
            .deserialize()
            .map_err(why)?;
        Ok(value)
    })
}

/// Whether a new caller still gets in at the bus that the environment names.
pub fn door_open() -> bool {
    saman::block_on_current(async { zbus::Connection::session().await.is_ok() })
}

fn path(p: &'static str) -> ObjectPath<'static> {
    ObjectPath::from_static_str_unchecked(p)
}

async fn answer(conn: &zbus::Connection, call: &Message, k: &Keyring) -> zbus::Result<()> {
    let h = call.header();
    let iface = h.interface().map(|i| i.as_str()).unwrap_or_default();
    let member = h.member().map(|m| m.as_str()).unwrap_or_default();
    if let Some(log) = &k.log {
        let line = json!({"call": format!("{iface}.{member}")});
        let mut f = saman::lock(log);
        annall::done(f.write_all(format!("{line}\n").as_bytes()), "a log line");
    }
    match member {
        "Hello" => conn.reply(&h, &(":1.1",)).await,
        "AddMatch" | "RemoveMatch" | "Close" => conn.reply(&h, &()).await,
        "GetNameOwner" => conn.reply(&h, &(":1.0",)).await,
        "ReadAlias" => conn.reply(&h, &(path(LOGIN),)).await,
        "Get" => {
            let on_collection = h.path().is_some_and(|p| p.as_str() == LOGIN);
            let locked = on_collection && k.locked;
            conn.reply(&h, &(Variant::from(locked),)).await
        }
        "SearchItems" => {
            let found: Vec<ObjectPath<'_>> = (!k.empty).then(|| path(ITEM)).into_iter().collect();
            conn.reply(&h, &(found,)).await
        }
        "OpenSession" => conn.reply(&h, &(Variant::from(""), path(SESSION))).await,
        "GetSecret" => {
            let secret = (
                path(SESSION),
                Vec::<u8>::new(),
                SECRET.as_bytes(),
                "text/plain",
            );
            conn.reply(&h, &(secret,)).await
        }
        _ => {
            conn.reply_error(&h, "org.freedesktop.DBus.Error.UnknownMethod", &("no",))
                .await
        }
    }
}
