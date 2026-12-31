//! The guard of the entry of `agy` between a caller and a made-up keyring, each on a socket pair. The keyring holds
//! the entry of `agy` and two others, and records every call: no test reaches the user's keyring or bus.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zbus::{OwnedObjectPath, OwnedVariant, Variant};

use super::agyguard::{Absent, Entry, MOST_SECRET, Processes, admitted, serve};

const LOGIN: &str = "/org/freedesktop/secrets/collection/real_login";
const SESSION: &str = "/org/freedesktop/secrets/session/real_1";
/// An entry of the made-up keyring: path, attributes, secret.
type Made = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
);

/// The entries of the made-up keyring.
const ITEMS: [Made; 3] = [
    (
        "/org/freedesktop/secrets/collection/real_login/71",
        // oo7 adds the content type beside go-keyring's two attributes
        &[
            ("service", "gemini"),
            ("username", "antigravity"),
            ("xdg:content-type", "text/plain"),
        ],
        "made-up-sign-in",
    ),
    (
        "/org/freedesktop/secrets/collection/real_login/72",
        &[("service", "gemini"), ("username", "other-account")],
        "made-up-second",
    ),
    (
        "/org/freedesktop/secrets/collection/real_login/73",
        &[("service", "mail")],
        "made-up-mail",
    ),
];

#[derive(Default)]
struct State {
    calls: Vec<String>,
    no_default: bool,
    locked: bool,
    empty: bool,
    secrets: HashMap<String, Vec<u8>>,
}

type Shared = Arc<Mutex<State>>;

fn path(p: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(p).unwrap()
}

fn note(s: &Shared, call: impl Into<String>) {
    saman::lock(s).calls.push(call.into());
}

struct Service(Shared);

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    fn read_alias(&self, _name: &str) -> OwnedObjectPath {
        note(&self.0, "ReadAlias");
        path(if saman::lock(&self.0).no_default {
            "/"
        } else {
            LOGIN
        })
    }
    fn open_session(&self, _kind: &str, _input: OwnedVariant) -> (OwnedVariant, OwnedObjectPath) {
        note(&self.0, "OpenSession");
        (OwnedVariant::from(0u32), path(SESSION))
    }
    fn unlock(&self, _objects: Vec<OwnedObjectPath>) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
        note(&self.0, "Unlock");
        (vec![], path("/"))
    }
    fn create_collection(
        &self,
        _props: HashMap<String, OwnedVariant>,
        _alias: &str,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        note(&self.0, "CreateCollection");
        (path("/"), path("/"))
    }
}

struct Collection(Shared);

#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    #[zbus(property)]
    fn locked(&self) -> bool {
        saman::lock(&self.0).locked
    }
    fn search_items(&self, attrs: HashMap<String, String>) -> Vec<OwnedObjectPath> {
        note(&self.0, "SearchItems");
        if saman::lock(&self.0).empty {
            return Vec::new();
        }
        ITEMS
            .iter()
            .filter(|(_, has, _)| {
                attrs
                    .iter()
                    .all(|(k, v)| has.contains(&(k.as_str(), v.as_str())))
            })
            .map(|(p, _, _)| path(p))
            .collect()
    }
    fn create_item(
        &self,
        _props: HashMap<String, OwnedVariant>,
        _secret: (OwnedObjectPath, Vec<u8>, Vec<u8>, String),
        _replace: bool,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        note(&self.0, "CreateItem");
        (path("/"), path("/"))
    }
}

struct Item(Shared, &'static str);

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    #[zbus(property)]
    fn locked(&self) -> bool {
        false
    }
    fn get_secret(&self, _session: OwnedObjectPath) -> (OwnedObjectPath, Vec<u8>, Vec<u8>, String) {
        note(&self.0, format!("GetSecret {}", self.1));
        let v = saman::lock(&self.0)
            .secrets
            .get(self.1)
            .cloned()
            .unwrap_or_default();
        (path(SESSION), vec![], v, "text/plain".into())
    }
    fn set_secret(&self, secret: (OwnedObjectPath, Vec<u8>, Vec<u8>, String)) {
        note(&self.0, format!("SetSecret {}", self.1));
        saman::lock(&self.0)
            .secrets
            .insert(self.1.to_owned(), secret.2);
    }
    fn delete(&self) -> OwnedObjectPath {
        note(&self.0, format!("Delete {}", self.1));
        path("/")
    }
}

struct Session(Shared);

#[zbus::interface(name = "org.freedesktop.Secret.Session")]
impl Session {
    fn close(&self) {
        note(&self.0, "Close");
    }
}

/// A made-up keyring in STATE and a connection to it.
async fn keyring(state: &Shared) -> zbus::Connection {
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut server = zbus::connection::Builder::unix_stream(a)
        .server(zbus::Guid::generate())
        .p2p()
        .serve_at("/org/freedesktop/secrets", Service(state.clone()))
        .serve_at(LOGIN, Collection(state.clone()))
        .serve_at(SESSION, Session(state.clone()));
    for (item, _, secret) in ITEMS {
        saman::lock(state)
            .secrets
            .insert(item.to_owned(), secret.as_bytes().to_vec());
        server = server.serve_at(item, Item(state.clone(), item));
    }
    let client = zbus::connection::Builder::unix_stream(b).p2p();
    let (server, client) = tokio::join!(server.build(), client.build());
    std::mem::forget(server.unwrap());
    client.unwrap()
}

/// A caller of the guard in front of a made-up keyring in STATE.
async fn caller(state: &Shared) -> zbus::Connection {
    let entry = Arc::new(Entry::new(keyring(state).await));
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let server = zbus::connection::Builder::unix_stream(a)
        .server(zbus::Guid::generate())
        .p2p();
    let client = zbus::connection::Builder::unix_stream(b).p2p();
    let (server, client) = tokio::join!(server.build_message_stream(), client.build());
    let calls = server.unwrap();
    let conn = zbus::Connection::from(&calls);
    drop(crate::clock::spawn("test:guard", serve(conn, calls, entry)));
    client.unwrap()
}

const ROOT: &str = "/org/freedesktop/secrets";
const SHOWN: &str = "/org/freedesktop/secrets/collection/login";
const SHOWN_ITEM: &str = "/org/freedesktop/secrets/collection/login/agy";
const SHOWN_SESSION: &str = "/org/freedesktop/secrets/session/agy";

async fn call<B>(
    c: &zbus::Connection,
    path: &str,
    iface: &str,
    member: &str,
    body: &B,
) -> zbus::Result<zbus::message::Message>
where
    B: serde::Serialize + zbus::DynamicType,
{
    c.call_method(
        Some("org.freedesktop.secrets"),
        path,
        Some(iface),
        member,
        body,
    )
    .await
}

fn ours() -> HashMap<&'static str, &'static str> {
    HashMap::from([("service", "gemini"), ("username", "antigravity")])
}

fn shared(f: impl FnOnce(&mut State)) -> Shared {
    let mut s = State::default();
    f(&mut s);
    Arc::new(Mutex::new(s))
}

fn called(s: &Shared) -> Vec<String> {
    saman::lock(s).calls.clone()
}

async fn search(c: &zbus::Connection, attrs: HashMap<&str, &str>) -> Vec<OwnedObjectPath> {
    let got = call(
        c,
        SHOWN,
        "org.freedesktop.Secret.Collection",
        "SearchItems",
        &(attrs,),
    )
    .await
    .unwrap();
    got.body()
        .deserialize::<(Vec<OwnedObjectPath>,)>()
        .unwrap()
        .0
}

async fn secret(c: &zbus::Connection) -> zbus::Result<Vec<u8>> {
    let got = call(
        c,
        SHOWN_ITEM,
        "org.freedesktop.Secret.Item",
        "GetSecret",
        &(path(SHOWN_SESSION),),
    )
    .await?;
    let (s,): ((OwnedObjectPath, Vec<u8>, Vec<u8>, String),) = got.body().deserialize()?;
    Ok(s.2)
}

async fn renew(
    c: &zbus::Connection,
    attrs: HashMap<&str, &str>,
    value: &[u8],
    replace: bool,
) -> bool {
    let props: HashMap<&str, Variant<'_>> = HashMap::from([
        (
            "org.freedesktop.Secret.Item.Label",
            Variant::from("a label"),
        ),
        (
            "org.freedesktop.Secret.Item.Attributes",
            Variant::from(attrs),
        ),
    ]);
    let body = (
        props,
        (path(SHOWN_SESSION), Vec::<u8>::new(), value, "text/plain"),
        replace,
    );
    call(
        c,
        SHOWN,
        "org.freedesktop.Secret.Collection",
        "CreateItem",
        &body,
    )
    .await
    .is_ok()
}

#[test]
fn the_calls_of_go_keyring_give_the_secret_of_the_one_entry() {
    saman::block_on_current(async move {
        let s = shared(|_| {});
        let c = caller(&s).await;
        let got = call(
            &c,
            ROOT,
            "org.freedesktop.DBus.Properties",
            "Get",
            &("org.freedesktop.Secret.Service", "Collections"),
        )
        .await
        .unwrap();
        let (all,): (OwnedVariant,) = got.body().deserialize().unwrap();
        assert_eq!(
            Vec::<OwnedObjectPath>::try_from(all).unwrap(),
            [path(SHOWN)]
        );
        call(
            &c,
            ROOT,
            "org.freedesktop.Secret.Service",
            "Unlock",
            &(vec![path(SHOWN)],),
        )
        .await
        .unwrap();
        assert_eq!(search(&c, ours()).await, [path(SHOWN_ITEM)]);
        call(
            &c,
            ROOT,
            "org.freedesktop.Secret.Service",
            "OpenSession",
            &("plain", Variant::from("")),
        )
        .await
        .unwrap();
        assert_eq!(secret(&c).await.unwrap(), b"made-up-sign-in");
        call(
            &c,
            SHOWN_SESSION,
            "org.freedesktop.Secret.Session",
            "Close",
            &(),
        )
        .await
        .unwrap();
        let asked = called(&s);
        assert!(!asked.iter().any(|c| c == "Unlock"), "{asked:?}");
        assert_eq!(
            asked.iter().filter(|c| c.starts_with("GetSecret")).count(),
            1,
            "{asked:?}"
        );
    });
}

#[test]
fn another_search_finds_nothing() {
    saman::block_on_current(async move {
        let s = shared(|_| {});
        let c = caller(&s).await;
        for attrs in [
            HashMap::new(),
            HashMap::from([("service", "gemini")]),
            HashMap::from([("username", "antigravity")]),
            HashMap::from([("service", "gemini"), ("username", "other-account")]),
            HashMap::from([("service", "mail")]),
            HashMap::from([
                ("service", "gemini"),
                ("username", "antigravity"),
                ("x", "y"),
            ]),
        ] {
            assert!(search(&c, attrs.clone()).await.is_empty(), "{attrs:?}");
        }
        assert!(
            called(&s).is_empty(),
            "the keyring was asked: {:?}",
            called(&s)
        );
    });
}

#[test]
fn each_other_call_is_refused_and_the_keyring_sees_none() {
    saman::block_on_current(async move {
        let s = shared(|_| {});
        let c = caller(&s).await;
        let real = ITEMS[2].0;
        let item = "org.freedesktop.Secret.Item";
        let service = "org.freedesktop.Secret.Service";
        assert!(call(&c, SHOWN_ITEM, item, "Delete", &()).await.is_err());
        assert!(call(&c, real, item, "Delete", &()).await.is_err());
        assert!(
            call(&c, real, item, "GetSecret", &(path(SHOWN_SESSION),))
                .await
                .is_err()
        );
        assert!(
            call(
                &c,
                ROOT,
                service,
                "CreateCollection",
                &(HashMap::<&str, Variant>::new(), "x")
            )
            .await
            .is_err()
        );
        assert!(
            call(&c, ROOT, service, "ReadAlias", &("default",))
                .await
                .is_err()
        );
        assert!(
            call(
                &c,
                ROOT,
                service,
                "GetSecrets",
                &(vec![path(real)], path(SHOWN_SESSION))
            )
            .await
            .is_err()
        );
        assert!(
            call(
                &c,
                ROOT,
                service,
                "OpenSession",
                &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Variant::from(""))
            )
            .await
            .is_err()
        );
        assert!(
            call(&c, ROOT, service, "Unlock", &(vec![path(real)],))
                .await
                .is_err()
        );
        assert!(
            call(
                &c,
                ROOT,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                &(service,)
            )
            .await
            .is_err()
        );
        assert!(
            call(&c, ROOT, "org.freedesktop.DBus", "ListNames", &())
                .await
                .is_err()
        );
        assert!(called(&s).is_empty(), "{:?}", called(&s));
    });
}

#[test]
fn a_renewal_changes_the_secret_of_the_one_entry_only() {
    saman::block_on_current(async move {
        let s = shared(|_| {});
        let c = caller(&s).await;
        assert!(renew(&c, ours(), b"renewed", true).await);
        let after = saman::lock(&s).secrets.clone();
        assert_eq!(after[ITEMS[0].0], b"renewed");
        assert_eq!(after[ITEMS[1].0], ITEMS[1].2.as_bytes());
        assert_eq!(after[ITEMS[2].0], ITEMS[2].2.as_bytes());
        assert!(!called(&s).iter().any(|c| c == "CreateItem"));
        let long = vec![b'x'; MOST_SECRET + 1];
        assert!(!renew(&c, ours(), &long, true).await);
        assert!(!renew(&c, ours(), b"v", false).await);
        assert!(!renew(&c, HashMap::from([("service", "mail")]), b"v", true).await);
        saman::lock(&s).empty = true;
        assert!(!renew(&c, ours(), b"v", true).await);
        assert_eq!(saman::lock(&s).secrets[ITEMS[0].0], b"renewed");
    });
}

#[test]
fn the_check_names_why_the_entry_cannot_be_served_and_reads_no_secret() {
    saman::block_on_current(async move {
        for (state, why) in [
            (shared(|s| s.no_default = true), Err(Absent::NoKeyring)),
            (shared(|s| s.locked = true), Err(Absent::Locked)),
            (shared(|s| s.empty = true), Err(Absent::NoEntry)),
            (shared(|_| {}), Ok(())),
        ] {
            let entry = Entry::new(keyring(&state).await);
            assert_eq!(entry.check().await, why);
            let asked = called(&state);
            assert!(
                !asked
                    .iter()
                    .any(|c| c.starts_with("GetSecret") || c == "Unlock"),
                "{asked:?}"
            );
        }
    });
}

/// Processes as a table: pid, program, parent.
struct Table(&'static [(u32, u64, u32)]);

impl Processes for Table {
    fn program(&self, pid: u32) -> Option<(u64, u64)> {
        self.0.iter().find(|p| p.0 == pid).map(|p| (1, p.1))
    }
    fn parent(&self, pid: u32) -> Option<u32> {
        self.0.iter().find(|p| p.0 == pid).map(|p| p.2)
    }
}

const AGY: u64 = 7;
const WRAP: u64 = 8;
const SH: u64 = 9;

#[test]
fn only_the_agy_that_the_hub_started_comes_in() {
    // 10 the sandbox the hub started, 11 its inner helper, 12 agy, 13 a helper of agy of the same program,
    // 14 a shell of a hook, 15 agy started by it, 16 another program below agy, 20 an agy of nobody
    let of = Table(&[
        (10, WRAP, 2),
        (11, WRAP, 10),
        (12, AGY, 11),
        (13, AGY, 12),
        (14, SH, 12),
        (15, AGY, 14),
        (16, SH, 12),
        (20, AGY, 1),
    ]);
    let may = |pid| admitted(&of, pid, 10, (1, AGY), &[(1, WRAP)]);
    assert!(may(12) && may(13));
    for pid in [14, 15, 16, 11, 20, 99] {
        assert!(!may(pid), "{pid}");
    }
    // with no sandbox the hub started agy itself
    assert!(admitted(&of, 12, 12, (1, AGY), &[]));
}
