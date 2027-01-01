//! The guard of one keyring entry, for an Antigravity CLI session: `agy` keeps its Google sign-in in the user's
//! keyring, and no session reaches the keyring. The guard is a process of its own for each session. To `agy` it is a
//! session bus with a Secret Service that holds one entry; to the keyring it makes its own call for each call that it
//! answers. It forwards no message, so a call that it does not know opens nothing.
//!
//! It never asks the keyring to unlock, never creates or deletes anything, and no secret and no real path or label
//! leaves it except the secret of its one entry, to its one caller.

pub mod process;

use std::collections::HashMap;
use std::sync::Arc;

use zbus::message::{Message, Type};
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};
use zeroize::Zeroizing;

/// The attributes of the entry of `agy` (go-keyring's two). Fixed here: a setting would let a changed file open
/// another entry.
pub const ATTRIBUTES: [(&str, &str); 2] = [("service", "gemini"), ("username", "antigravity")];

/// The largest secret that a renewal may write.
pub const MOST_SECRET: usize = 64 * 1024;

const BUS: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const SESSION: &str = "org.freedesktop.Secret.Session";
/// The made-up names that the caller sees.
const SHOWN_COLLECTION: &str = "/org/freedesktop/secrets/collection/login";
const SHOWN_ALIAS: &str = "/org/freedesktop/secrets/aliases/default";
const SHOWN_ITEM: &str = "/org/freedesktop/secrets/collection/login/agy";
const SHOWN_SESSION: &str = "/org/freedesktop/secrets/session/agy";
const DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";

/// Why the entry cannot be served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Absent {
    NoKeyring,
    Locked,
    NoEntry,
}

impl Absent {
    /// The word that the guard prints for it (`check`).
    pub fn word(self) -> &'static str {
        match self {
            Absent::NoKeyring => "no-keyring",
            Absent::Locked => "locked",
            Absent::NoEntry => "no-entry",
        }
    }

    pub fn of_word(word: &str) -> Option<Absent> {
        [Absent::NoKeyring, Absent::Locked, Absent::NoEntry]
            .into_iter()
            .find(|a| a.word() == word)
    }
}

/// The one entry, in the keyring behind a connection to the user's session bus.
pub struct Entry {
    bus: zbus::Connection,
}

fn gone(_: zbus::Error) -> Absent {
    Absent::NoKeyring
}

impl Entry {
    pub fn new(bus: zbus::Connection) -> Entry {
        Entry { bus }
    }

    async fn proxy<'a>(&self, path: &str, iface: &'a str) -> Result<zbus::Proxy<'a>, Absent> {
        let path: ObjectPath<'a> =
            ObjectPath::try_from(path.to_owned()).map_err(|_| Absent::NoKeyring)?;
        zbus::proxy::Builder::<zbus::Proxy<'a>>::new(&self.bus)
            .destination(BUS)
            .path(path)
            .interface(iface)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(gone)
    }

    /// The entry's own path in the keyring; no secret is read.
    async fn item(&self) -> Result<OwnedObjectPath, Absent> {
        let service = self.proxy(ROOT, SERVICE).await?;
        let alias: OwnedObjectPath = service
            .call("ReadAlias", &("default",))
            .await
            .map_err(gone)?;
        if alias.as_str() == "/" {
            return Err(Absent::NoKeyring);
        }
        let collection = self.proxy(alias.as_str(), COLLECTION).await?;
        if collection
            .get_property::<bool>("Locked")
            .await
            .map_err(gone)?
        {
            return Err(Absent::Locked);
        }
        let attrs = HashMap::from(ATTRIBUTES);
        let items: Vec<OwnedObjectPath> = collection
            .call("SearchItems", &(attrs,))
            .await
            .map_err(gone)?;
        let item = items.into_iter().next().ok_or(Absent::NoEntry)?;
        let locked: bool = self
            .proxy(item.as_str(), ITEM)
            .await?
            .get_property("Locked")
            .await
            .map_err(gone)?;
        if locked {
            return Err(Absent::Locked);
        }
        Ok(item)
    }

    /// Whether the entry can be served: a start asks this, and no secret is read for it.
    pub async fn check(&self) -> Result<(), Absent> {
        self.item().await.map(drop)
    }

    async fn session(&self) -> Result<OwnedObjectPath, Absent> {
        let service = self.proxy(ROOT, SERVICE).await?;
        let (_, session): (OwnedVariant, OwnedObjectPath) = service
            .call("OpenSession", &("plain", Variant::from("")))
            .await
            .map_err(gone)?;
        Ok(session)
    }

    async fn close(&self, session: &OwnedObjectPath) {
        if let Ok(s) = self.proxy(session.as_str(), SESSION).await {
            let closed: Result<(), _> = s.call("Close", &()).await;
            annall::done(closed, "keyring guard: the session of the keyring");
        }
    }

    /// The secret and its content type.
    async fn read(&self) -> Result<(Zeroizing<Vec<u8>>, String), Absent> {
        let item = self.item().await?;
        let session = self.session().await?;
        let got = async {
            let proxy = self.proxy(item.as_str(), ITEM).await?;
            let (_, _, value, kind): (OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
                proxy.call("GetSecret", &(&session,)).await.map_err(gone)?;
            Ok((Zeroizing::new(value), kind))
        }
        .await;
        self.close(&session).await;
        got
    }

    /// The renewal: the secret of the entry that exists changes; its label and attributes stay.
    async fn write(&self, value: &[u8], kind: &str) -> Result<(), Absent> {
        let item = self.item().await?;
        let session = self.session().await?;
        let put = async {
            let proxy = self.proxy(item.as_str(), ITEM).await?;
            let secret = (&session, Vec::<u8>::new(), value, kind);
            proxy
                .call::<_, _, ()>("SetSecret", &(secret,))
                .await
                .map_err(gone)
        }
        .await;
        self.close(&session).await;
        put
    }
}

/// Answer the calls of CALLER, one by one, until it goes.
pub async fn serve(caller: zbus::Connection, mut calls: zbus::MessageStream, entry: Arc<Entry>) {
    use zbus::export::ordered_stream::OrderedStreamExt as _;
    while let Some(Ok(call)) = calls.next().await {
        if call.message_type() != Type::MethodCall {
            continue;
        }
        if let Err(e) = answer(&caller, &call, &entry).await {
            tracing::warn!("keyring guard: a call was not answered: {e}");
        }
    }
}

/// The name of a call for the log: its interface and member, and nothing it carries.
fn named(call: &Message) -> String {
    let h = call.header();
    let text = format!(
        "{}.{}",
        h.interface().map(|i| i.as_str()).unwrap_or("?"),
        h.member().map(|m| m.as_str()).unwrap_or("?")
    );
    text.chars()
        .filter(char::is_ascii_graphic)
        .take(120)
        .collect()
}

async fn refuse(caller: &zbus::Connection, call: &Message) -> zbus::Result<()> {
    annall::err_line(&format!("keyring guard: refused {}", named(call)));
    caller
        .reply_error(&call.header(), DENIED, &("not permitted",))
        .await
}

fn shown(path: &str) -> ObjectPath<'static> {
    ObjectPath::from_static_str_unchecked(match path {
        SHOWN_COLLECTION => SHOWN_COLLECTION,
        SHOWN_ITEM => SHOWN_ITEM,
        SHOWN_SESSION => SHOWN_SESSION,
        _ => "/",
    })
}

/// Whether ASKED are exactly the entry's attributes.
fn ours(asked: &HashMap<String, String>) -> bool {
    asked.len() == ATTRIBUTES.len()
        && ATTRIBUTES
            .iter()
            .all(|(k, v)| asked.get(*k).is_some_and(|a| a == v))
}

type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

/// The secret of a `CreateItem` that renews the entry: its attributes, `replace`, this session and a size that fits.
fn renewal(call: &Message) -> Option<(Zeroizing<Vec<u8>>, String)> {
    let (mut props, secret, replace): (HashMap<String, OwnedVariant>, Secret, bool) =
        call.body().deserialize().ok()?;
    let (session, _, value, kind) = secret;
    let value = Zeroizing::new(value);
    let attrs = props.remove("org.freedesktop.Secret.Item.Attributes")?;
    let attrs = HashMap::<String, String>::try_from(attrs).ok()?;
    (replace && ours(&attrs) && session.as_str() == SHOWN_SESSION && value.len() <= MOST_SECRET)
        .then_some((value, kind))
}

async fn answer(caller: &zbus::Connection, call: &Message, entry: &Entry) -> zbus::Result<()> {
    let h = call.header();
    let iface = h.interface().map(|i| i.as_str()).unwrap_or_default();
    let member = h.member().map(|m| m.as_str()).unwrap_or_default();
    let path = h.path().map(|p| p.as_str()).unwrap_or_default();
    let collection = matches!(path, SHOWN_COLLECTION | SHOWN_ALIAS);
    let body = call.body();
    match (iface, member) {
        ("org.freedesktop.DBus", "Hello") => caller.reply(&h, &(":1.1",)).await,
        ("org.freedesktop.DBus", "AddMatch" | "RemoveMatch") => caller.reply(&h, &()).await,
        ("org.freedesktop.DBus", "GetNameOwner")
            if body.deserialize::<(String,)>().is_ok_and(|(n,)| n == BUS) =>
        {
            caller.reply(&h, &(":1.0",)).await
        }
        ("org.freedesktop.DBus.Properties", "Get")
            if path == ROOT
                && body
                    .deserialize::<(String, String)>()
                    .is_ok_and(|(i, p)| i == SERVICE && p == "Collections") =>
        {
            let all = vec![shown(SHOWN_COLLECTION)];
            caller.reply(&h, &(Variant::from(all),)).await
        }
        (SERVICE, "OpenSession") if path == ROOT => {
            match body.deserialize::<(String, OwnedVariant)>() {
                Ok((kind, _)) if kind == "plain" => {
                    caller
                        .reply(&h, &(Variant::from(""), shown(SHOWN_SESSION)))
                        .await
                }
                _ => refuse(caller, call).await,
            }
        }
        // nothing is unlocked: the guard only says that what it shows is open
        (SERVICE, "Unlock") if path == ROOT => {
            let ours = body
                .deserialize::<(Vec<OwnedObjectPath>,)>()
                .ok()
                .filter(|(o,)| {
                    o.iter()
                        .all(|p| matches!(p.as_str(), SHOWN_COLLECTION | SHOWN_ALIAS | SHOWN_ITEM))
                });
            match ours {
                Some((objects,)) => caller.reply(&h, &(objects, shown("/"))).await,
                None => refuse(caller, call).await,
            }
        }
        (SERVICE, "SearchItems") | (COLLECTION, "SearchItems")
            if (iface == SERVICE && path == ROOT) || (iface == COLLECTION && collection) =>
        {
            let there = body
                .deserialize::<(HashMap<String, String>,)>()
                .is_ok_and(|(a,)| ours(&a))
                && entry.check().await.is_ok();
            let found: Vec<ObjectPath<'_>> = there.then(|| shown(SHOWN_ITEM)).into_iter().collect();
            if iface == SERVICE {
                let locked: Vec<ObjectPath<'_>> = Vec::new();
                caller.reply(&h, &(found, locked)).await
            } else {
                caller.reply(&h, &(found,)).await
            }
        }
        (ITEM, "GetSecret") if path == SHOWN_ITEM => {
            let asked = body
                .deserialize::<(OwnedObjectPath,)>()
                .is_ok_and(|(s,)| s.as_str() == SHOWN_SESSION);
            match if asked { entry.read().await.ok() } else { None } {
                Some((value, kind)) => {
                    let secret = (
                        shown(SHOWN_SESSION),
                        Vec::<u8>::new(),
                        value.as_slice(),
                        kind.as_str(),
                    );
                    caller.reply(&h, &(secret,)).await
                }
                None => refuse(caller, call).await,
            }
        }
        (COLLECTION, "CreateItem") if collection => {
            let written = match renewal(call) {
                Some((value, kind)) => entry.write(&value, &kind).await.is_ok(),
                None => false,
            };
            if written {
                caller.reply(&h, &(shown(SHOWN_ITEM), shown("/"))).await
            } else {
                refuse(caller, call).await
            }
        }
        (SESSION, "Close") if path == SHOWN_SESSION => caller.reply(&h, &()).await,
        _ => refuse(caller, call).await,
    }
}

/// The processes of this computer, as the check of a caller reads them.
pub trait Processes {
    /// The device and inode of PID's program file.
    fn program(&self, pid: u32) -> Option<(u64, u64)>;
    fn parent(&self, pid: u32) -> Option<u32>;
}

/// Whether the caller PID is `agy` as the hub started it: its program is PROGRAM; above it stand only that program,
/// then only the sandbox's own WRAPPERS, up to STARTER, the process that the hub started. A shell between them (a hook
/// of a project that starts `agy` itself) refuses it.
pub fn admitted(
    of: &impl Processes,
    pid: u32,
    starter: u32,
    program: (u64, u64),
    wrappers: &[(u64, u64)],
) -> bool {
    if of.program(pid) != Some(program) {
        return false;
    }
    let mut at = pid;
    while at != starter && of.program(at) == Some(program) {
        match of.parent(at) {
            Some(up) if up > 1 => at = up,
            _ => return false,
        }
    }
    while at != starter {
        let own = of.program(at).is_some_and(|p| wrappers.contains(&p));
        match of.parent(at) {
            Some(up) if own && up > 1 => at = up,
            _ => return false,
        }
    }
    true
}
