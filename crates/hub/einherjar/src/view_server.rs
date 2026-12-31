//! The hub's side of a chat's private view (`skyggna::private_view`, the process `private-view`): started before the
//! agent, fed the looks at the user's deny list, and ended with the session's network. The mount is a folder of the
//! session beside the folders of its sockets, and the sandbox gets it at the path of the project.
//!
//! **One owner.** The [`ViewServer`] is the view's life: it serves from `start` until [`ViewServer::end`], or until its
//! process ends by itself ([`ViewServer::ended`]). Its standard input is its life, so a hub that dies ends it too, and
//! what such an end leaves mounted goes at the next start of the hub ([`clear`]).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use norn::deny::SharedDeny;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot, watch};

/// How long the process has to say that it serves, and to end. A deadline on another program: no event can stand in for
/// one that never says anything.
const ANSWER: Duration = Duration::from_secs(10);

/// The program that unmounts a FUSE mount for a user.
const UNMOUNT: &str = "fusermount3";

/// The folder of the views of the hub whose folder of sockets is SOCKETS.
pub fn views_in(sockets: &Path) -> PathBuf {
    sockets.join("v")
}

/// What a chat is told when there is no view for it.
fn no_view(why: &str) -> io::Error {
    io::Error::other(format!(
        "A chat in a project reads it through a view that keeps private files back, and there is none: {why}. It needs \
         /dev/fuse and `fusermount3` (the package fuse3). A chat with no project starts as before."
    ))
}

/// One session's view.
pub(crate) struct ViewServer {
    at: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    ended: watch::Receiver<bool>,
    pump: saman::Task<()>,
}

/// The process behind a view, as the task that serves it holds it.
struct Process {
    child: draugr::Child,
    orders: ChildStdin,
    said: Lines<BufReader<ChildStdout>>,
}

impl Process {
    async fn order(&mut self, line: &Value) -> io::Result<()> {
        self.orders
            .write_all(format!("{line}\n").as_bytes())
            .await?;
        self.orders.flush().await
    }
}

/// The answer to the look NUMBER of a process that has the list of generation HAS.
async fn answer(deny: SharedDeny, number: u64, has: Option<u64>) -> Value {
    match deny.for_process(has).await {
        Ok(list) => json!({"answer": number, "list": list}),
        Err(why) => json!({"answer": number, "error": why.message()}),
    }
}

/// Serve PROCESS until STOP, or until the process or its pipes end; true when they ended with no STOP.
async fn serve(
    mut process: Process,
    deny: SharedDeny,
    mut stop: oneshot::Receiver<()>,
) -> (Process, bool) {
    let mut words = deny.words();
    words.mark_unchanged();
    let (answers, mut answered) = mpsc::unbounded_channel();
    let mut by_itself = true;
    loop {
        let order = tokio::select! {
            line = process.said.next_line() => {
                let Ok(Some(line)) = line else { break };
                let line: Value = serde_json::from_str(&line).unwrap_or_default();
                if let Some(number) = line["look"].as_u64() {
                    let (deny, answers, has) = (deny.clone(), answers.clone(), line["has"].as_u64());
                    saman::spawn("private-view:answer", async move {
                        let said = answer(deny, number, has).await;
                        saman::delivered(answers.send(said), "a look of a view");
                    })
                    .detach("ends with its answer");
                }
                None
            }
            Some(said) = answered.recv() => Some(said),
            changed = words.changed() => {
                if changed.is_err() { break }
                Some(json!({"moved": true}))
            }
            _ = &mut stop => {
                by_itself = false;
                break;
            }
        };
        if let Some(order) = order
            && process.order(&order).await.is_err()
        {
            break;
        }
    }
    (process, by_itself)
}

/// What is mounted on AT is unmounted, and the folder goes. A view that ended well has nothing mounted any more.
fn remove(b: &saman::Blocking, at: &Path, path: Option<OsString>) {
    if eitri::fs::remove_dir(b, at).is_ok() {
        return;
    }
    if let Some(program) = super::net::on_path(b, path, UNMOUNT) {
        let spec = draugr::Spec {
            program,
            args: vec!["-u".into(), "-z".into(), at.into()],
            env: Vec::new(),
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        };
        annall::done(
            draugr::run(b, spec, ANSWER),
            "the unmount of a private view",
        );
    }
    annall::done(eitri::fs::remove_dir(b, at), "the folder of a private view");
}

/// Every view that an earlier hub left in FOLDER is removed. Only at the hub's start, when no session runs.
pub fn clear(b: &saman::Blocking, folder: &Path, path: Option<OsString>) {
    let Ok(entries) = eitri::fs::read_dir(b, folder) else {
        return;
    };
    for entry in entries.flatten() {
        remove(b, &entry.path(), path.clone());
    }
}

impl ViewServer {
    /// The view of the folder ROOT on the folder AT (made here), served by HUB (the hub's own program) with the deny
    /// list DENY. It serves when this returns.
    pub(crate) async fn start(
        hub: PathBuf,
        root: PathBuf,
        at: PathBuf,
        deny: SharedDeny,
        path: Option<OsString>,
    ) -> io::Result<ViewServer> {
        // a list that cannot be read: no chat in a project starts
        if let Err(why) = deny.look().await.search() {
            return Err(no_view(&why.to_string()));
        }
        let folder = at.clone();
        let before = path.clone();
        crate::clock::blocking(move |b| {
            remove(b, &folder, before);
            eitri::fs::create_dir_all(b, &folder)
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))??;
        let spec = draugr::Spec {
            program: hub,
            args: vec![
                "private-view".into(),
                "serve".into(),
                "--root".into(),
                root.into(),
                "--at".into(),
                at.clone().into(),
            ],
            env: path
                .iter()
                .map(|p| (OsString::from("PATH"), p.clone()))
                .collect(),
            cwd: None,
            stdin_null: false,
            pass_fds: Vec::new(),
            new_session: false,
        };
        let mut child = draugr::spawn_with(spec, &draugr::Opts::default()).await?;
        let (Some(orders), Some(said)) = (child.take_stdin(), child.take_stdout()) else {
            return Err(no_view("its process has no pipes"));
        };
        let mut process = Process {
            child,
            orders,
            said: BufReader::new(said).lines(),
        };
        let first = stund::real::timeout(ANSWER, process.said.next_line()).await;
        let first: Value = match first {
            Ok(Ok(Some(line))) => serde_json::from_str(&line).unwrap_or_default(),
            _ => Value::Null,
        };
        if first["serving"] != json!(true) {
            let why = first["failed"]
                .as_str()
                .map_or_else(|| process.child.stderr_tail(), str::to_owned);
            end_process(process, at, path).await;
            return Err(no_view(&why));
        }
        let (stop, stopped) = oneshot::channel();
        let (over, ended) = watch::channel(false);
        let folder = at.clone();
        let pump = saman::spawn("private-view:serve", async move {
            let (process, by_itself) = serve(process, deny, stopped).await;
            if by_itself {
                saman::delivered(over.send(true), "the end of a view");
            }
            end_process(process, folder, path).await;
        });
        Ok(ViewServer {
            at,
            stop: Some(stop),
            ended,
            pump,
        })
    }

    /// The folder that the view is mounted on.
    pub(crate) fn at(&self) -> &Path {
        &self.at
    }

    /// Becomes true when the view serves no more though nobody ended it.
    pub(crate) fn ended(&self) -> watch::Receiver<bool> {
        self.ended.clone()
    }

    /// The view's end: its process ends, and the mount and its folder go.
    pub(crate) async fn end(mut self) {
        drop(self.stop.take());
        annall::done(self.pump.await, "the private view's end");
    }
}

/// The input of PROCESS closes, it is waited for, and what is mounted on AT goes.
async fn end_process(process: Process, at: PathBuf, path: Option<OsString>) {
    let Process {
        mut child,
        orders,
        said,
    } = process;
    drop(orders);
    drop(said);
    annall::done(
        child.wait_deadline(ANSWER).await,
        "the private view's process",
    );
    let removed = crate::clock::blocking(move |b| remove(b, &at, path)).await;
    annall::done(removed, "the private view's folder");
}

#[cfg(test)]
mod tests {
    use super::*;
    use norn::deny::DenyList;

    /// A program in DIR that says the line FIRST and ends.
    fn says(b: &saman::Blocking, dir: &Path, first: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let at = dir.join("private-view");
        eitri::fs::write(b, &at, format!("#!/bin/sh\necho '{first}'\n")).unwrap();
        eitri::fs::set_permissions(b, &at, std::fs::Permissions::from_mode(0o755)).unwrap();
        at
    }

    fn start(first: &str, broken: bool) -> (tempfile::TempDir, io::Result<bool>) {
        let dir = tempfile::tempdir().unwrap();
        let got = saman::entry(|b| {
            let config = dir.path().join("config");
            eitri::fs::create_dir_all(b, &config).unwrap();
            if broken {
                let list = config.join(norn::deny::DENY_FILE);
                eitri::fs::write(b, list, "not a list [").unwrap();
            }
            let load = DenyList::load(b, &dir.path().join("home"), &config);
            let deny = SharedDeny::new(load);
            let program = says(b, dir.path(), first);
            let at = dir.path().join("at");
            let root = dir.path().to_path_buf();
            let pool = saman::Executor::new(2).unwrap();
            pool.drive(async move {
                let view = ViewServer::start(program, root, at, deny, None).await?;
                let mut ended = view.ended();
                let over = stund::real::timeout(ANSWER, ended.wait_for(|over| *over)).await;
                view.end().await;
                Ok(matches!(over, Ok(Ok(_))))
            })
        })
        .unwrap();
        (dir, got)
    }

    #[test]
    fn no_view_no_start() {
        let (_dir, got) = start(r#"{"failed": "no /dev/fuse here"}"#, false);
        let why = got.unwrap_err().to_string();
        assert!(
            why.contains("no /dev/fuse here") && why.contains("fuse3"),
            "{why}"
        );
    }

    #[test]
    fn a_broken_deny_list_no_start() {
        let (dir, got) = start(r#"{"serving": true}"#, true);
        assert!(got.is_err());
        saman::entry(|b| assert!(!eitri::fs::present(b, dir.path().join("at")))).unwrap();
    }

    #[test]
    fn the_end_of_the_server_is_told_and_its_folder_goes() {
        let (dir, got) = start(r#"{"serving": true}"#, false);
        assert!(got.unwrap(), "the end was not told");
        saman::entry(|b| assert!(!eitri::fs::present(b, dir.path().join("at")))).unwrap();
    }

    #[test]
    fn a_start_of_the_hub_removes_old_views() {
        let dir = tempfile::tempdir().unwrap();
        saman::entry(|b| {
            let views = views_in(dir.path());
            eitri::fs::create_dir_all(b, views.join("S1")).unwrap();
            eitri::fs::create_dir_all(b, views.join("S2")).unwrap();
            clear(b, &views, None);
            assert_eq!(eitri::fs::read_dir(b, &views).unwrap().count(), 0);
        })
        .unwrap();
    }
}
