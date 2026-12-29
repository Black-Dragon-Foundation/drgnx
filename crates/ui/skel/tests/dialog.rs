//! `skel::dialog` against a mock portal on a socket pair: the request it makes, the answer it reads, and each way a
//! request ends. Never the user's session bus.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use skel::dialog::{Answer, Ask, NO_PORTAL, portal};
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

const OBJECT: &str = "/org/freedesktop/portal/desktop";

/// What the mock does with a call.
#[derive(Clone, Copy)]
enum Reply {
    /// Emit `Response` with this code and the URIs of [`Mock::uri`] before the call returns.
    Now(u32),
    /// Never answer.
    Never,
    /// Never return from the call.
    Hang,
}

struct Mock {
    version: u32,
    reply: Reply,
    uri: &'static str,
    /// (method, parent window, the option names with `directory` and `current_name`'s values)
    calls: Calls,
}

impl Mock {
    async fn take(
        &self,
        method: &str,
        conn: &zbus::Connection,
        parent: &str,
        options: HashMap<String, OwnedVariant>,
    ) -> OwnedObjectPath {
        let token: String = options["handle_token"]
            .try_clone()
            .unwrap()
            .try_into()
            .unwrap();
        let mut named: Vec<String> = options
            .iter()
            .filter(|(k, _)| k.as_str() != "handle_token")
            .map(|(k, v)| format!("{k}={}", show(v)))
            .collect();
        named.sort();
        saman::lock(&self.calls).push((method.to_owned(), parent.to_owned(), named));
        if let Reply::Hang = self.reply {
            std::future::pending::<()>().await;
        }
        let path = format!("{OBJECT}/request/p2p/{token}");
        if let Reply::Now(code) = self.reply {
            let results: HashMap<&str, Variant<'_>> =
                HashMap::from([("uris", Variant::from(vec![self.uri]))]);
            conn.emit_signal(
                None::<()>,
                ObjectPath::try_from(path.as_str()).unwrap(),
                "org.freedesktop.portal.Request",
                "Response",
                &(code, results),
            )
            .await
            .unwrap();
        }
        OwnedObjectPath::try_from(path).unwrap()
    }
}

fn show(v: &OwnedVariant) -> String {
    match &**v {
        Variant::Bool(b) => b.to_string(),
        Variant::Str(s) => s.to_string(),
        other => format!("{other:?}"),
    }
}

#[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
impl Mock {
    #[zbus(property, name = "version")]
    fn version_property(&self) -> u32 {
        self.version
    }

    async fn open_file(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        parent: &str,
        _title: &str,
        options: HashMap<String, OwnedVariant>,
    ) -> OwnedObjectPath {
        self.take("OpenFile", conn, parent, options).await
    }

    async fn save_file(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        parent: &str,
        _title: &str,
        options: HashMap<String, OwnedVariant>,
    ) -> OwnedObjectPath {
        self.take("SaveFile", conn, parent, options).await
    }
}

type Calls = Arc<Mutex<Vec<(String, String, Vec<String>)>>>;

/// The client's and the portal's ends of a socket pair, the portal serving MOCK.
async fn pair(mock: Mock) -> (zbus::Connection, zbus::Connection) {
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    let server = zbus::connection::Builder::unix_stream(a)
        .server(zbus::Guid::generate())
        .p2p()
        .serve_at(OBJECT, mock)
        .build();
    let client = zbus::connection::Builder::unix_stream(b).p2p().build();
    let (server, client) = tokio::join!(server, client);
    (client.unwrap(), server.unwrap())
}

fn mock(version: u32, reply: Reply, uri: &'static str) -> (Mock, Calls) {
    let calls = Calls::default();
    let mock = Mock {
        version,
        reply,
        uri,
        calls: calls.clone(),
    };
    (mock, calls)
}

#[test]
fn a_folder_is_asked_with_directory_and_the_answer_is_its_path() {
    saman::block_on_current(async {
        let (m, calls) = mock(4, Reply::Now(0), "file:///tmp/a%20project");
        let (client, _server) = pair(m).await;
        let got = portal::choose(&client, "wayland:h1", Ask::Folder, std::future::pending()).await;
        assert_eq!(got, Answer::Chosen(PathBuf::from("/tmp/a project")));
        let calls = saman::lock(&calls).clone();
        assert_eq!(
            calls,
            vec![(
                "OpenFile".to_owned(),
                "wayland:h1".to_owned(),
                vec!["directory=true".to_owned(), "modal=true".to_owned()]
            )]
        );
    });
}

#[test]
fn a_new_file_is_a_save_with_the_offered_name() {
    saman::block_on_current(async {
        let (m, calls) = mock(4, Reply::Now(0), "file:///tmp/p/notes.md");
        let (client, _server) = pair(m).await;
        let ask = Ask::NewFile {
            name: "untitled".to_owned(),
            folder: Some(PathBuf::from("/tmp/p")),
        };
        let got = portal::choose(&client, "", ask, std::future::pending()).await;
        assert_eq!(got, Answer::Chosen(PathBuf::from("/tmp/p/notes.md")));
        let calls = saman::lock(&calls).clone();
        assert_eq!(calls[0].0, "SaveFile");
        assert!(
            calls[0].2[0].starts_with("current_folder="),
            "{:?}",
            calls[0].2
        );
        assert_eq!(calls[0].2[1..], ["current_name=untitled", "modal=true"]);
    });
}

#[test]
fn a_cancel_and_an_old_portal_are_answers_by_type() {
    saman::block_on_current(async {
        let (m, _) = mock(4, Reply::Now(1), "file:///tmp/x");
        let (client, _server) = pair(m).await;
        let got = portal::choose(&client, "", Ask::File, std::future::pending()).await;
        assert_eq!(got, Answer::Cancelled);

        let (m, calls) = mock(2, Reply::Now(0), "file:///tmp/x");
        let (client, _server) = pair(m).await;
        let got = portal::choose(&client, "", Ask::Folder, std::future::pending()).await;
        assert!(
            matches!(&got, Answer::Unavailable(why) if why.contains("version 2")),
            "{got:?}"
        );
        assert!(
            saman::lock(&calls).is_empty(),
            "no call to a portal that cannot do it"
        );
    });
}

#[test]
fn a_stop_ends_a_request_that_is_not_answered() {
    saman::block_on_current(async {
        let (m, _) = mock(4, Reply::Never, "file:///tmp/x");
        let (client, _server) = pair(m).await;
        let got = portal::choose(&client, "", Ask::File, std::future::ready(())).await;
        assert_eq!(got, Answer::Cancelled);
    });
}

#[test]
fn a_portal_that_goes_away_ends_the_request() {
    saman::block_on_current(async {
        let (m, calls) = mock(4, Reply::Never, "file:///tmp/x");
        let (client, server) = pair(m).await;
        let asked = portal::choose(&client, "", Ask::File, std::future::pending());
        let gone = async {
            // the portal goes once it has the call
            while saman::lock(&calls).is_empty() {
                tokio::task::yield_now().await;
            }
            server.close().await.unwrap();
        };
        let (got, ()) = tokio::join!(asked, gone);
        assert_eq!(got, Answer::Unavailable(NO_PORTAL.to_owned()));
    });
}

/// The longest a request may take to end once something ends it.
const BOUND: std::time::Duration = std::time::Duration::from_secs(10);

#[test]
fn a_stop_ends_a_call_that_never_returns() {
    saman::block_on_current(async {
        let (m, calls) = mock(4, Reply::Hang, "file:///tmp/x");
        let (client, _server) = pair(m).await;
        let stop = async {
            // the portal has the call, and never returns from it
            while saman::lock(&calls).is_empty() {
                tokio::task::yield_now().await;
            }
        };
        let got = stund::timeout(BOUND, portal::choose(&client, "", Ask::File, stop)).await;
        assert_eq!(got.ok(), Some(Answer::Cancelled));
    });
}

#[test]
fn a_portal_that_goes_away_ends_a_call_that_never_returns() {
    saman::block_on_current(async {
        let (m, calls) = mock(4, Reply::Hang, "file:///tmp/x");
        let (client, server) = pair(m).await;
        let asked = stund::timeout(
            BOUND,
            portal::choose(&client, "", Ask::File, std::future::pending()),
        );
        let gone = async {
            while saman::lock(&calls).is_empty() {
                tokio::task::yield_now().await;
            }
            server.close().await.unwrap();
        };
        let (got, ()) = tokio::join!(asked, gone);
        assert_eq!(got.ok(), Some(Answer::Unavailable(NO_PORTAL.to_owned())));
    });
}

#[test]
fn only_a_file_uri_names_a_path() {
    assert_eq!(
        portal::path_of("file://localhost/a/%C3%A9"),
        Some(PathBuf::from("/a/\u{e9}"))
    );
    assert_eq!(portal::path_of("https://example.org/a"), None);
}
