//! A keyed job on this machine (docs/guide/runners.md, "Keys"; docs/develop/hub.md, "Keyed jobs here"): its keys come
//! from the hub's memory over a key socket of its own, as a runner's job gets them from its job helper, and never touch
//! disk.
//!
//! - [`JobKeys`] answers `drgnx-key`'s one request line ([`sleipnir::keyline`]): only a key the job names, once the
//!   hub holds it (asked for with `runners/need-keys`, waited for up to [`keyline::KEY_WAIT`]). Every value it hands
//!   out is added to the job's [`Redactor`] first, so the job's log never holds it; the first hand-out of each key is
//!   recorded as `key_sent` with runner `local` (attempt 0: no runner attempt). A key that doesn't come makes the job's
//!   result `infra: key not delivered` (its `why`, written before the `timeout` answer); one that the hub refuses does
//!   so at once, with the reason in the job's log.
//! - [`serve`] puts it behind a path socket: mode 0600 from the moment it is seen, this user's connections only, and
//!   removed when the job ends. A container job reaches the same answers through its relay sidecar's key streams.

use crate::runners::keys::{self, Keys, Undelivered};
use crate::runners::redact::Redactor;
use runstav::methods::runners::AuditKind;
use secrecy::ExposeSecret;
use sleipnir::keyline;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use zeroize::Zeroizing;

/// The runner a local hand-out is recorded on.
pub const LOCAL_RUNNER: &str = "local";
/// How long a connection has to send its request line.
const REQUEST_LIMIT: Duration = Duration::from_secs(10);

/// One keyed job's keys on this machine.
pub struct JobKeys {
    job: String,
    names: Vec<String>,
    keys: Arc<Keys>,
    dir: PathBuf,
    wait: Duration,
    redact: Arc<Mutex<Redactor>>,
    sent: Mutex<HashSet<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

/// The `why` of a job whose key never came.
pub fn not_delivered() -> String {
    format!("infra: {}", forseti::classify::infra::KEY_NOT_DELIVERED)
}

impl JobKeys {
    /// Job JOB (its folder DIR) naming the keys NAMES, answered from KEYS, each waited for up to WAIT. Its redactor
    /// starts with the values the hub holds now.
    pub fn new(
        job: &str,
        names: Vec<String>,
        keys: Arc<Keys>,
        dir: &Path,
        wait: Duration,
    ) -> Arc<JobKeys> {
        let held = keys.values(job, &names);
        Arc::new(JobKeys {
            job: job.to_string(),
            names,
            keys,
            dir: dir.to_path_buf(),
            wait,
            redact: Arc::new(Mutex::new(Redactor::new(&held))),
            sent: Mutex::new(HashSet::new()),
        })
    }

    /// The job's redactor: what reads its output masks every key handed to it.
    pub fn redactor(&self) -> Arc<Mutex<Redactor>> {
        self.redact.clone()
    }

    /// The answer to one request line REQ (without its newline).
    pub async fn answer(&self, req: &str) -> Zeroizing<Vec<u8>> {
        let Some(name) = keyline::requested(req) else {
            return Zeroizing::new(keyline::not_a_request());
        };
        if !self.names.iter().any(|n| n == name) {
            return Zeroizing::new(keyline::not_listed(name));
        }
        let value = match self.keys.wait_for(&self.job, name, self.wait).await {
            Ok(value) => value,
            Err(no) => {
                // recorded first: by the time drgnx-key exits 75, the result reads it
                self.not_delivered(name, &no).await;
                return Zeroizing::new(keyline::TIMEOUT.to_vec());
            }
        };
        let v = value.expose_secret().as_bytes();
        if v.len() > keyline::MAX_KEY || v.contains(&0) {
            let why = format!(
                "no key {name}: a NUL in it, or over {} bytes\n",
                keyline::MAX_KEY
            );
            return Zeroizing::new(why.into_bytes());
        }
        // masked before it leaves: the job can print it only after this
        lock(&self.redact).add(&value);
        let mut out = Zeroizing::new(keyline::ok_head(v.len()).into_bytes());
        out.extend_from_slice(v);
        if lock(&self.sent).insert(name.to_string()) {
            let r = hofr::JobRef {
                job: self.job.clone(),
                attempt: 0,
                nonce: hofr::Nonce([0; 16]),
            };
            let at = crate::clock::wall_secs() as u64;
            if let Some(row) = keys::row(AuditKind::Sent, &r, name, LOCAL_RUNNER, at) {
                self.keys.record(row);
            }
        }
        out
    }

    /// Key NAME didn't come, for NO: the job's result is `infra: key not delivered` (unless it already ended
    /// otherwise), and its log says which key and why.
    async fn not_delivered(&self, name: &str, no: &Undelivered) {
        let why = self.dir.join("why");
        if !eitri::fs::present_async(&why).await {
            annall::done(
                eitri::fs::write_async(&why, not_delivered()).await,
                "eitri::fs::write",
            );
        }
        let why = match no {
            Undelivered::Late(_) => {
                format!("the hub didn't hold it within {} s", self.wait.as_secs())
            }
            Undelivered::Refused(why) => why.clone(),
        };
        let line = format!("drgnx: {}: {name} ({why})\n", not_delivered());
        annall::done(
            eitri::fs::append_async(self.dir.join("log"), true, line).await,
            "the log's line",
        );
    }
}

/// A container job's relay sidecar asks [`JobKeys`] through its key streams.
pub struct Source(pub Arc<JobKeys>);

struct Answer(Zeroizing<Vec<u8>>);

impl ferja::owner::KeyAnswer for Answer {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl ferja::owner::KeySource for Source {
    fn answer(&self, request: &str) -> ferja::owner::AnswerFuture {
        let (k, req) = (self.0.clone(), request.to_string());
        Box::pin(async move {
            Box::new(Answer(k.answer(&req).await)) as Box<dyn ferja::owner::KeyAnswer>
        })
    }
}

/// The static `drgnx-key` for a podman architecture (`amd64`, `arm64`), as `drgnx runtime install` names it next to
/// the hub: `drgnx-key-<arch>-linux-musl`.
pub fn static_key_name(podman_arch: &str) -> String {
    let arch = if podman_arch == "arm64" {
        "aarch64"
    } else {
        "x86_64"
    };
    format!("drgnx-key-{arch}-linux-musl")
}

/// A job's key socket: its answers stop when it is dropped; [`Socket::end_async`] also removes the file.
pub struct Socket {
    path: PathBuf,
    task: crate::clock::Spawned<()>,
}

impl Socket {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The answers stopped and the socket's file removed, on the `FS` class.
    pub async fn end_async(self) {
        self.task.abort();
        let path = self.path.clone();
        annall::done(
            saman::blocking::FS
                .run("leidangr-key-socket-end", move |b| {
                    annall::done(eitri::fs::remove_file(b, &path), "std::fs::remove_file");
                })
                .await,
            "the key socket's end",
        );
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.task.abort();
        // the file goes only here when a panic unwinds; the owner's end ([`Socket::end_async`]) removes it
        saman::unwinding(|b| {
            annall::done(
                eitri::fs::remove_file(b, &self.path),
                "std::fs::remove_file",
            );
        });
    }
}

/// Binds PATH (mode 0600 before it is seen: bound under a temporary name beside it, then renamed) and answers each of
/// this user's connections from KEYS: one request line, one answer.
pub fn serve(b: &saman::Blocking, path: &Path, keys: Arc<JobKeys>) -> io::Result<Socket> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().unwrap_or(Path::new("/"));
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(path.file_name().unwrap_or_default());
    tmp_name.push(".tmp");
    let tmp = dir.join(tmp_name);
    annall::done(eitri::fs::remove_file(b, &tmp), "std::fs::remove_file");
    let l = eitri::socket::listen_unix(b, &tmp)?;
    eitri::fs::set_permissions(b, &tmp, std::fs::Permissions::from_mode(0o600))?;
    eitri::fs::rename(b, &tmp, path)?;
    l.set_nonblocking(true)?;
    let l = tokio::net::UnixListener::from_std(l)?;
    let task = crate::clock::spawn("exec:key-socket", async move {
        while let Ok((s, _)) = l.accept().await {
            let keys = keys.clone();
            crate::clock::spawn("exec:key-answer", async move { one(s, &keys).await });
        }
    });
    Ok(Socket {
        path: path.to_path_buf(),
        task,
    })
}

async fn one(s: tokio::net::UnixStream, keys: &JobKeys) {
    let mine = s
        .peer_cred()
        .is_ok_and(|c| c.uid() == rustix::process::getuid().as_raw());
    if !mine {
        return;
    }
    let (r, mut w) = s.into_split();
    let mut line = String::new();
    let mut r = BufReader::new(r).take(keyline::MAX_LINE);
    let read = r.read_line(&mut line);
    if !matches!(
        crate::clock::real_timeout(REQUEST_LIMIT, read).await,
        Ok(Ok(_))
    ) {
        return;
    }
    let answer = keys.answer(line.trim_end_matches('\n')).await;
    annall::done(w.write_all(&answer).await, "keys");
    annall::done(w.shutdown().await, "keys");
}

/// Copies a keyed job's output OUT into its LOG (appended: a relay's lines may be there already), each chunk through
/// REDACT, and what it held back at the end. WROTE is told the log's length after each write (the log feed's tell, on
/// a blocking thread: the feed reads the new bytes).
pub async fn pump(
    mut out: impl tokio::io::AsyncRead + Unpin,
    log: PathBuf,
    redact: Arc<Mutex<Redactor>>,
    wrote: impl Fn(&saman::Blocking, u64) + Send + Sync + 'static,
) {
    use zeroize::Zeroize;
    let wrote = Arc::new(wrote);
    let tell = |len: u64| {
        let w = wrote.clone();
        async move {
            if let Err(e) = crate::clock::blocking(move |b| w(b, len)).await {
                tracing::warn!("exec: a keyed job's log growth was not told: {e}");
            }
        }
    };
    // each chunk is appended (and synced) on the FS class: no worker waits on the disk
    let mut len = tokio::fs::metadata(&log).await.map_or(0, |m| m.len());
    let mut buf = vec![0u8; 16 << 10];
    loop {
        let n = match out.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let masked = lock(&redact).redact(&buf[..n]);
        buf[..n].zeroize();
        if eitri::fs::append_async(&log, true, &masked).await.is_err() {
            break;
        }
        len += masked.len() as u64;
        tell(len).await;
    }
    let rest = lock(&redact).finish();
    annall::done(eitri::fs::append_async(&log, true, &rest).await, "keys");
    if !rest.is_empty() {
        tell(len + rest.len() as u64).await;
    }
}

/// The argv that runs ARGV with each of KEYS in the variable of its name, through `drgnx-key` at BIN.
pub fn wrapped_argv(bin: &Path, keys: &[String], argv: &[String]) -> Vec<String> {
    let mut a = vec![bin.to_string_lossy().into_owned(), "exec".into()];
    a.extend(keys.iter().map(|k| format!("{k}={k}")));
    a.push("--".into());
    a.extend(argv.iter().cloned());
    a
}

/// Where job ID's key socket goes: in the session's own folder for a session's job (the only sockets its sandbox may
/// reach are there), else in the job's folder DIR; a path over a socket's limit falls back to the hub's private
/// temporary folder. None: no path fits.
pub fn socket_path(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    session: Option<&str>,
    dir: &Path,
    id: &str,
) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let fits = |p: &Path| p.as_os_str().as_bytes().len() <= runstav::paths::MAX_SOCKET_PATH;
    let hub = runstav::paths::socket_path(b, env);
    let name = format!("k-{id}.sock");
    if let Some(sid) = session {
        let p = runstav::paths::session_dir(env, &hub, sid).ok()?.join(name);
        return fits(&p).then_some(p);
    }
    let own = dir.join("key.sock");
    if fits(&own) {
        return Some(own);
    }
    let [_, under_tmp] = runstav::paths::session_parents(env, &hub);
    let p = under_tmp.parent()?.join(name);
    fits(&p).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::SecretString;
    use std::io::{Read, Write};

    fn held(pairs: &[(&str, &str)]) -> Arc<Keys> {
        let k = Arc::new(Keys::default());
        k.take(
            pairs
                .iter()
                .map(|(n, v)| (n.to_string(), SecretString::from(v.to_string()))),
        );
        k
    }

    /// One request on the socket at PATH, as `drgnx-key` sends it; the whole answer.
    fn ask(b: &saman::Blocking, path: &Path, req: &str) -> Vec<u8> {
        let mut s = eitri::socket::connect_unix(b, path).unwrap();
        s.write_all(format!("{req}\n").as_bytes()).unwrap();
        let mut out = vec![];
        std::io::BufReader::new(s).read_to_end(&mut out).unwrap();
        out
    }

    /// [D] A job's key socket is its user's alone (0600), answers `get NAME` with the value for a key the job names,
    /// refuses one it doesn't name and a line that isn't a request, records the first hand-out as `key_sent` on
    /// `local`, masks the value in the job's redactor before it leaves, and is gone once dropped.
    #[test]
    fn the_key_socket_answers_the_jobs_own_keys_only() {
        saman::Executor::new(2).unwrap().block_on(async move {
            use std::os::unix::fs::PermissionsExt;
            let d = tempfile::tempdir().unwrap();
            let keys = held(&[("TOKEN", "v-3q8Zk"), ("OTHER", "o-9")]);
            let jk = JobKeys::new(
                "x1",
                vec!["TOKEN".into()],
                keys.clone(),
                d.path(),
                Duration::from_secs(5),
            );
            let path = d.path().join("key.sock");
            let (at, served) = (path.clone(), jk.clone());
            let sock = crate::clock::blocking(move |b| serve(b, &at, served))
                .await
                .unwrap()
                .unwrap();
            let mode = eitri::fs::metadata_async(&path)
                .await
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
            let p = path.clone();
            let (a, b, c, e) = crate::clock::blocking(move |b| {
                (
                    ask(b, &p, "get TOKEN"),
                    ask(b, &p, "get TOKEN"),
                    ask(b, &p, "get OTHER"),
                    ask(b, &p, "TOKEN"),
                )
            })
            .await
            .unwrap();
            assert_eq!(a, b"ok 7\nv-3q8Zk");
            assert_eq!(b, a);
            assert_eq!(c, b"no the job doesn't name the key OTHER\n");
            assert_eq!(e, b"no not `get NAME`\n");
            let rows = keys.audit(Some("x1"), None);
            assert_eq!(rows.len(), 1, "one row for the first hand-out: {rows:?}");
            assert_eq!(
                (rows[0].kind, rows[0].key.as_str(), rows[0].runner.as_str()),
                (AuditKind::Sent, "TOKEN", LOCAL_RUNNER)
            );
            let mut r = saman::lock(&jk.redactor()).redact(b"say v-3q8Zk.");
            r.extend(saman::lock(&jk.redactor()).finish());
            assert_eq!(r, b"say *******.");
            sock.end_async().await;
            assert!(!eitri::fs::present_async(&path).await);
        })
    }

    /// [D] A key the hub doesn't hold yet is asked for and handed out when it comes; one that never comes is answered
    /// `timeout`, after the job's `why` says `infra: key not delivered` and its log names the key.
    #[test]
    fn a_key_that_comes_late_is_handed_out_and_one_that_never_comes_is_infra() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let d = tempfile::tempdir().unwrap();
            let keys = Arc::new(Keys::default());
            let (tx, mut asked) = tokio::sync::mpsc::unbounded_channel();
            keys.set_tell(move |ev, data| {
                annall::done(tx.send(format!("{ev} {data}")), "tx send");
            });
            let jk = JobKeys::new(
                "x2",
                vec!["LATE".into(), "NEVER".into()],
                keys.clone(),
                d.path(),
                Duration::from_secs(2),
            );
            let late = crate::clock::spawn_untracked(module_path!(), {
                let jk = jk.clone();
                async move { jk.answer("get LATE").await }
            });
            let first = asked.recv().await.expect("the ask");
            assert!(first.contains("runners/need-keys"), "{first}");
            keys.take([("LATE".to_string(), SecretString::from("l-1".to_string()))]);
            assert_eq!(&late.await.unwrap()[..], b"ok 3\nl-1");
            assert!(!eitri::fs::present_async(&d.path().join("why")).await);
            assert_eq!(&jk.answer("get NEVER").await[..], keyline::TIMEOUT);
            assert_eq!(
                eitri::fs::read_to_string_async(d.path().join("why"))
                    .await
                    .unwrap(),
                "infra: key not delivered"
            );
            let log = eitri::fs::read_to_string_async(d.path().join("log"))
                .await
                .unwrap();
            assert!(log.contains("NEVER"), "{log}");
        })
    }

    #[cfg(feature = "test-hooks")]
    /// [D] In the jobs service: a key that the hub refuses is not waited for. The job's `why` and its log say it at once.
    #[test]
    fn a_key_that_the_hub_refuses_ends_the_wait_with_the_reason() {
        crate::clock::on_virtual(async {
            let d = tempfile::tempdir().unwrap();
            let keys = Arc::new(Keys::leased());
            let hub = Arc::downgrade(&keys);
            keys.set_lease(move |want| {
                let keys = hub.upgrade().expect("the keys");
                crate::clock::spawn_untracked(module_path!(), async move {
                    keys.leases(|l| l.settle(&want, 1, Err("no longer listed".into())));
                });
            });
            keys.leases(|l| {
                l.told(crate::port::KeyNames {
                    generation: 1,
                    held: ["GONE".to_string()].into(),
                    listed: Default::default(),
                })
            });
            let jk = JobKeys::new(
                "x3",
                vec!["GONE".into()],
                keys,
                d.path(),
                Duration::from_secs(3600),
            );
            let within = Duration::from_secs(10);
            let answer = crate::clock::real_timeout(within, jk.answer("get GONE")).await;
            assert_eq!(
                &answer.expect("waited for a refused key")[..],
                keyline::TIMEOUT
            );
            let read = async |name: &str| {
                eitri::fs::read_to_string_async(d.path().join(name))
                    .await
                    .unwrap()
            };
            assert_eq!(read("why").await, "infra: key not delivered");
            let log = read("log").await;
            assert!(
                log.contains("GONE") && log.contains("no longer listed"),
                "{log}"
            );
        })
    }
}
