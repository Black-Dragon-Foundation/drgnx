// SPDX-License-Identifier: GPL-3.0-or-later
//! The desktop's own file chooser: one typed request ([`Ask`]) with one typed answer ([`Answer`]).
//!
//! On Linux it is the portal's `org.freedesktop.portal.FileChooser`. The call returns a `Request` object whose
//! `Response` signal is the answer, so the signal is followed before the call is made (the object's path comes from the
//! caller's bus name and a token the caller chooses). The wait has no timer: it ends with the answer, with the caller's
//! `stop` (the request is then closed) or when the portal goes away, also while the portal has not returned from a call.
//! It runs where the caller runs it, never on the UI
//! thread.
//!
//! On macOS the panel is not built yet: the answer is [`Answer::Unavailable`].

use std::future::Future;
use std::path::PathBuf;

/// What the user is asked to choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// A folder.
    Folder,
    /// A file that exists.
    File,
    /// The name and place of a new file: NAME is the one offered first, FOLDER the one shown first.
    NewFile {
        name: String,
        folder: Option<PathBuf>,
    },
}
/// How a request ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Chosen(PathBuf),
    Cancelled,
    /// There is no chooser here, or it ended without an answer: what to tell the user.
    Unavailable(String),
}

/// What the user is told when no portal answers.
pub const NO_PORTAL: &str = "No file chooser answers on this desktop. Install xdg-desktop-portal and a backend for \
                             your desktop, or open a folder with `drgnx PATH`.";

/// Ask the desktop's chooser over the session bus, over window PARENT (`wayland:HANDLE`; empty: no parent), until it
/// answers or STOP completes.
#[cfg(target_os = "linux")]
pub async fn choose(parent: &str, ask: Ask, stop: impl Future<Output = ()>) -> Answer {
    match zbus::Connection::session().await {
        Ok(conn) => portal::choose(&conn, parent, ask, stop).await,
        Err(e) => {
            tracing::warn!("no session bus: {e}");
            Answer::Unavailable(NO_PORTAL.to_owned())
        }
    }
}

/// No panel on this system yet.
#[cfg(not(target_os = "linux"))]
pub async fn choose(_parent: &str, _ask: Ask, _stop: impl Future<Output = ()>) -> Answer {
    Answer::Unavailable(
        "The file panel of this system is not built yet. Open a folder with `drgnx PATH`."
            .to_owned(),
    )
}

#[cfg(target_os = "linux")]
pub mod portal {
    //! The portal's calls, on a connection the caller gives (a test gives one to a mock portal).

    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::future::{Future, poll_fn};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::pin::pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::task::Poll;

    use zbus::export::futures_core::Stream;
    use zbus::{OwnedObjectPath, OwnedVariant, Variant};

    use super::{Answer, Ask, NO_PORTAL};

    const BUS: &str = "org.freedesktop.portal.Desktop";
    const OBJECT: &str = "/org/freedesktop/portal/desktop";
    const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
    const REQUEST: &str = "org.freedesktop.portal.Request";
    /// The first version of the chooser that opens folders.
    const FOLDERS: u32 = 3;

    /// The path of the `Request` object of TOKEN for the caller CONN.
    fn request_path(conn: &zbus::Connection, token: &str) -> String {
        // a peer connection has no bus name
        let sender = conn.unique_name().map_or_else(
            || "p2p".to_owned(),
            |n| n.trim_start_matches(':').replace('.', "_"),
        );
        format!("{OBJECT}/request/{sender}/{token}")
    }

    /// [`super::choose`] on CONN.
    pub async fn choose(
        conn: &zbus::Connection,
        parent: &str,
        ask: Ask,
        stop: impl Future<Output = ()>,
    ) -> Answer {
        match call(conn, parent, ask, stop).await {
            Ok(answer) => answer,
            Err(e) => {
                tracing::warn!("the file chooser failed: {e}");
                Answer::Unavailable(NO_PORTAL.to_owned())
            }
        }
    }

    /// The call and its wait. STOP and a portal that loses its name end all of it, also while the portal has not
    /// returned from a call: a hung portal holds nothing of the editor.
    async fn call(
        conn: &zbus::Connection,
        parent: &str,
        ask: Ask,
        stop: impl Future<Output = ()>,
    ) -> zbus::Result<Answer> {
        let chooser = zbus::Proxy::new(conn, BUS, OBJECT, CHOOSER).await?;
        // followed before the first call to the portal. A peer connection has no names: there the calls and the signal's
        // stream end with the peer
        let mut owners = match conn.unique_name() {
            Some(_) => Some(chooser.receive_owner_changed().await?),
            None => None,
        };
        // the path of the request object, once a call that opens a dialog is on its way
        let sent = Mutex::new(String::new());

        enum End {
            Done(zbus::Result<Answer>),
            Gone,
            Stopped,
        }
        let end = {
            let mut asked = pin!(asking(conn, &chooser, parent, &ask, &sent));
            let mut stop = pin!(stop);
            poll_fn(|cx| {
                if stop.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(End::Stopped);
                }
                if let Poll::Ready(done) = asked.as_mut().poll(cx) {
                    return Poll::Ready(End::Done(done));
                }
                while let Some(Poll::Ready(owner)) = owners.as_mut().map(|o| pin!(o).poll_next(cx))
                {
                    // a new owner (the portal was started by the call) is not a loss
                    if owner.flatten().is_none() {
                        return Poll::Ready(End::Gone);
                    }
                }
                Poll::Pending
            })
            .await
        };
        match end {
            End::Done(done) => done,
            End::Gone => Ok(Answer::Unavailable(NO_PORTAL.to_owned())),
            End::Stopped => {
                // the dialog goes with the request; a portal that hangs is not waited for
                let path = saman::lock(&sent).clone();
                if !path.is_empty() {
                    let request = zbus::Proxy::new(conn, BUS, path, REQUEST).await?;
                    if let Err(e) = request.call_noreply("Close", &()).await {
                        tracing::debug!("the chooser's request was not closed: {e}");
                    }
                }
                Ok(Answer::Cancelled)
            }
        }
    }

    /// Ask CHOOSER and wait for the answer; SENT gets the request object's path when the dialog is asked for.
    async fn asking(
        conn: &zbus::Connection,
        chooser: &zbus::Proxy<'_>,
        parent: &str,
        ask: &Ask,
        sent: &Mutex<String>,
    ) -> zbus::Result<Answer> {
        if *ask == Ask::Folder {
            let version: u32 = chooser.get_property("version").await?;
            if version < FOLDERS {
                return Ok(Answer::Unavailable(format!(
                    "The desktop's portal cannot choose a folder (its file chooser is version {version}; {FOLDERS} \
                     is needed). Update xdg-desktop-portal, or open a folder with `drgnx PATH`."
                )));
            }
        }
        static ASKED: AtomicU64 = AtomicU64::new(0);
        // unguessable enough for a name on the user's own bus, and new for each request
        let token = format!(
            "drgnx_{}_{}_{}",
            std::process::id(),
            ASKED.fetch_add(1, Ordering::Relaxed),
            stund::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos()),
        );
        let expected = request_path(conn, &token);
        saman::lock(sent).clone_from(&expected);
        // followed before the call, so that an answer that comes at once is not lost
        let mut request = zbus::Proxy::new(conn, BUS, expected.clone(), REQUEST).await?;
        let mut answers = request.receive_signal("Response").await?;

        let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
        options.insert("handle_token", Variant::from(token.as_str()));
        options.insert("modal", Variant::from(true));
        let (method, title) = match ask {
            Ask::Folder => {
                options.insert("directory", Variant::from(true));
                ("OpenFile", "Open a folder")
            }
            Ask::File => ("OpenFile", "Open a file"),
            Ask::NewFile { name, folder } => {
                options.insert("current_name", Variant::from(name.as_str()));
                if let Some(folder) = folder {
                    // a byte string that ends in a zero, as the portal asks
                    let mut bytes = folder.as_os_str().as_bytes().to_vec();
                    bytes.push(0);
                    options.insert("current_folder", Variant::from(bytes));
                }
                ("SaveFile", "New file")
            }
        };
        let handle: OwnedObjectPath = chooser.call(method, &(parent, title, options)).await?;
        saman::lock(sent).clear();
        saman::lock(sent).push_str(handle.as_str());
        if handle.as_str() != expected {
            // an old portal names the object its own way
            request = zbus::Proxy::new(conn, BUS, handle.as_str().to_owned(), REQUEST).await?;
            answers = request.receive_signal("Response").await?;
        }
        let message = poll_fn(|cx| pin!(&mut answers).poll_next(cx)).await;
        let Some(m) = message else {
            return Ok(Answer::Unavailable(NO_PORTAL.to_owned()));
        };
        let (code, results): (u32, HashMap<String, OwnedVariant>) = m.body().deserialize()?;
        Ok(answer(code, &results))
    }

    /// What a `Response` with CODE and RESULTS says.
    fn answer(code: u32, results: &HashMap<String, OwnedVariant>) -> Answer {
        match code {
            0 => results
                .get("uris")
                .and_then(|v| v.try_clone().ok())
                .and_then(|v| Vec::<String>::try_from(v).ok())
                .and_then(|uris| uris.first().and_then(|u| path_of(u)))
                .map_or_else(
                    || Answer::Unavailable("The file chooser named no file.".to_owned()),
                    Answer::Chosen,
                ),
            1 => Answer::Cancelled,
            _ => Answer::Unavailable("The file chooser ended without an answer.".to_owned()),
        }
    }

    /// The path a `file://` URI names (its percent escapes are bytes); none for another kind of URI.
    pub fn path_of(uri: &str) -> Option<PathBuf> {
        let rest = uri.strip_prefix("file://")?;
        // a host before the path is this host
        let path = &rest[rest.find('/')?..];
        let mut bytes = Vec::with_capacity(path.len());
        let mut left = path.as_bytes();
        while let Some((&b, tail)) = left.split_first() {
            left = tail;
            if b == b'%'
                && let Some(hex) = tail.get(..2)
                && let Ok(hex) = std::str::from_utf8(hex)
                && let Ok(v) = u8::from_str_radix(hex, 16)
            {
                bytes.push(v);
                left = &tail[2..];
            } else {
                bytes.push(b);
            }
        }
        Some(PathBuf::from(OsString::from_vec(bytes)))
    }
}
