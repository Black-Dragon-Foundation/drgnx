//! What the tests of the `it` binary share against the real binary: a hub in its own root ([`hub`]), the more a test of
//! this binary asks of it, and a line client.

mod hub;

pub use hub::{BIN, FAILED_AFTER, Hub, Root, ask, ping, send};

use holl::proc::{Command, Io};
use runstav::paths;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

impl Root {
    pub fn log_dir(&self) -> PathBuf {
        self.dir.path().join("s/drgnx/hub/log")
    }

    /// The first line of the stall file that says a stall (`stalled: …`), if the hub wrote one.
    pub fn stalled(&self, b: &saman::Blocking) -> Option<String> {
        hub::stalled_in(b, &self.stall_file())
    }

    /// The text of every `.jsonl` log under this root's state folder: the hub's and its services'.
    #[cfg(feature = "test-hooks")]
    pub fn logs(&self, b: &saman::Blocking) -> String {
        let mut files = Vec::new();
        hub::files_under(b, &self.dir.path().join("s"), 6, &mut files);
        files
            .iter()
            .filter(|f| f.extension().is_some_and(|e| e == "jsonl"))
            .filter_map(|f| eitri::fs::read_to_string(b, f).ok())
            .collect()
    }
}

/// The journal of `doc` in the folder JOURNALS names its file, FILE, when nothing of it does yet: the hub takes a journal
/// for the project of its file.
pub fn name_journal(b: &saman::Blocking, journals: &Path, doc: skra::DocId, file: &Path) {
    if skra::Journal::file_of(b, journals, doc).is_some() {
        return;
    }
    let dir = journals.join(format!("{:016x}", doc.0));
    eitri::fs::create_dir_all(b, &dir).unwrap();
    let seg = skra::Segment::open(b, &dir, "0000.seg").unwrap();
    seg.append(&skra::Record::Text {
        doc,
        path: Some(file.to_path_buf()),
        text: Vec::new(),
    })
    .unwrap();
    seg.sync(b).unwrap();
}

/// The evidence quotes a hub's log, its stack dumps and its last stall, and of every other file only the name and the
/// size: a key is never printed, when its bytes are text too, and nor is a file whose name only looks like one of those.
#[test]
fn the_evidence_quotes_a_closed_list_of_files_and_never_a_key() {
    saman::entry(|b| {
        let state = tempfile::tempdir().unwrap();
        let hub = state.path().join("drgnx/hub");
        for (name, text) in [
            ("log/hub-2026-01-02.jsonl", "a line of the log"),
            ("log/stacks-1798135596102.txt", "a stack dump"),
            ("last-stall.txt", "stalled: canary-0"),
            ("streams/seal.key", "the text of a key"),
            ("log/stacks-key.txt", "a text of another file"),
        ] {
            let file = hub.join(name);
            eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
            eitri::fs::write(b, &file, text).unwrap();
        }
        let said = hub::files_evidence(b, state.path());
        for quoted in ["a line of the log", "a stack dump", "stalled: canary-0"] {
            assert!(said.contains(quoted), "{quoted} is not in: {said}");
        }
        for (name, size, text) in [
            ("streams/seal.key", 17, "the text of a key"),
            ("log/stacks-key.txt", 22, "a text of another file"),
        ] {
            let line = format!("{name} ({size} bytes, not quoted)");
            assert!(said.contains(&line), "{line} is not in: {said}");
            assert!(!said.contains(text), "{name} is quoted: {said}");
        }
    })
    .unwrap();
}

/// How long a wait on a hub's index may take before the test calls it failed: below nextest's end (5 minutes), so that
/// the test fails with its own message (the last answer and the hub's stderr), never by nextest's kill, which prints
/// neither. Never what makes anything pass.
pub const SETTLED_AFTER: u64 = 240;

/// `skuld::wait_until(what, secs, ...)` for a hub's test: LOOK notes into its argument the last thing it saw (a status
/// answer), and a wait that is not met fails with that text and the hub's stderr, which holds every warning and error of
/// its log and its panics. A wait with a bound near nextest's end uses [`SETTLED_AFTER`].
pub fn wait_with_hub<T>(
    hub: &Hub,
    b: &saman::Blocking,
    what: &str,
    secs: u64,
    mut look: impl FnMut(&mut String) -> Option<T>,
) -> T {
    let mut last = String::new();
    let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        skuld::wait_until(what, secs, || look(&mut last))
    }));
    match waited {
        Ok(found) => found,
        Err(_) => panic!(
            "{what}: not within {secs} s\nthe last answer: {last}\nthe hub's stderr (its log's warnings and errors):\n{}",
            hub.stderr_text(b)
        ),
    }
}

impl Hub {
    pub fn start(b: &saman::Blocking, root: &Root, n: usize) -> Hub {
        Hub::start_with(b, root, n, &[])
    }

    pub fn start_with(b: &saman::Blocking, root: &Root, n: usize, extra: &[&str]) -> Hub {
        Hub::start_from(b, Path::new(BIN), root, n, extra)
    }

    /// This hub's test blocks its workers on purpose: its end does not fail the test for the stall line.
    #[cfg(feature = "test-hooks")]
    pub fn stall_expected(&mut self) {
        self.stalls_expected = true;
    }

    /// This hub, of ROOT, did not answer in time: its stall lines, logs, stderr and threads as they are now go to the
    /// test's output, where they outlive the root.
    #[cfg(feature = "test-hooks")]
    pub fn say_evidence(&self, b: &saman::Blocking, root: &Root) {
        hub::hung_evidence(b, root.dir.path(), &self.stderr, &self.stalls, self.pid());
    }

    /// How long the machine's work waits now, and what each thread of this hub and of its services does.
    #[cfg(all(feature = "test-hooks", target_os = "linux"))]
    pub fn machine_evidence(&self, b: &saman::Blocking) -> Vec<String> {
        hub::machine_evidence(b, self.pid())
    }

    /// What RUN gives. When it is not there after WITHIN, the evidence of this hub, of ROOT, is taken at that moment: after
    /// the answer, nothing shows any more what it waited for.
    #[cfg(feature = "test-hooks")]
    pub fn watched<T>(
        &self,
        b: &saman::Blocking,
        root: &Root,
        within: std::time::Duration,
        run: impl FnOnce() -> T,
    ) -> T {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let (done, waits) = channel::<()>();
        let (told, tells) = channel::<()>();
        let (dir, stderr, stalls, pid) = (
            root.dir.path().to_path_buf(),
            self.stderr.clone(),
            self.stalls.clone(),
            self.pid(),
        );
        saman::spawn_thread("hub-late", move |b| {
            let _told = told;
            if let Err(RecvTimeoutError::Timeout) = saman::recv_timeout(b, &waits, within) {
                hub::hung_evidence(b, &dir, &stderr, &stalls, pid);
            }
        })
        .unwrap();
        let given = run();
        drop(done);
        // the thread sends nothing: its end closes the channel
        annall::done(saman::recv(b, &tells), "the evidence is told");
        given
    }

    /// The hub's exit status, when it has ended: waited for, not looked for.
    pub fn wait_exit(&mut self, b: &saman::Blocking) -> ExitStatus {
        if self.status.is_none() {
            self.status = Some(
                saman::recv_timeout(b, &self.ended, FAILED_AFTER)
                    .expect("the hub is still running"),
            );
        }
        self.status.unwrap()
    }
}

/// A connection, its lines read in order (the challenge first).  A gated one stamps each line it sends with the next
/// `__seq` of a count its connections share, as the delivery gate does.
pub struct Client {
    pub stream: UnixStream,
    pub reader: BufReader<UnixStream>,
    seq: Option<Arc<AtomicU64>>,
}

impl Client {
    pub fn open(b: &saman::Blocking, socket: &Path) -> Client {
        let stream = eitri::socket::connect_unix(b, socket).unwrap();
        stream.set_read_timeout(Some(FAILED_AFTER)).unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Client {
            stream,
            reader,
            seq: None,
        }
    }

    /// A connection whose lines carry `__seq` from SEQ.
    #[cfg(feature = "test-hooks")]
    pub fn gated(b: &saman::Blocking, socket: &Path, seq: &Arc<AtomicU64>) -> Client {
        Client {
            seq: Some(seq.clone()),
            ..Client::open(b, socket)
        }
    }

    pub fn send(&mut self, mut v: Value) {
        if let Some(seq) = &self.seq {
            v["__seq"] = json!(seq.fetch_add(1, Ordering::SeqCst) + 1);
        }
        writeln!(self.stream, "{v}").unwrap();
    }

    /// The next line: `Ok(None)` when the hub closed the connection, `Err` when the read failed (a timeout: the hub did
    /// not send for [`FAILED_AFTER`]).
    pub fn read(&mut self) -> std::io::Result<Option<Value>> {
        let mut s = String::new();
        match self.reader.read_line(&mut s)? {
            0 => Ok(None),
            _ => Ok(Some(serde_json::from_str(&s).unwrap())),
        }
    }

    pub fn line(&mut self) -> Option<Value> {
        self.read().ok().flatten()
    }

    /// The answer with ID; the lines before it are returned too. A close and a read that timed out are two failures,
    /// and each says which it is.
    pub fn answer(&mut self, id: u64) -> (Value, Vec<Value>) {
        let mut before = vec![];
        loop {
            let v = match self.read() {
                Ok(Some(v)) => v,
                Ok(None) => {
                    panic!("the connection closed before the answer {id}; lines before: {before:?}")
                }
                Err(e) => panic!(
                    "no answer {id} within {FAILED_AFTER:?} ({e}): the hub did not send; lines before: {before:?}"
                ),
            };
            if v["id"] == json!(id) {
                return (v, before);
            }
            before.push(v);
        }
    }

    /// `hello` with a valid proof, as id 0: a user connection.
    pub fn hello(&mut self, b: &saman::Blocking, socket: &Path) {
        use runstav::proof;
        let challenge = self.line().expect("the challenge");
        let hub_nonce = challenge["data"]["nonce"].as_str().expect("a nonce");
        let cap = proof::Cap::read(b, &paths::cap_path(socket)).unwrap();
        let mine = proof::nonce().unwrap();
        self.send(json!({"id": 0, "method": "hello", "params": {
            "proto": 1, "nonce": mine, "proof": proof::client_proof(&cap, hub_nonce, &mine)}}));
        let (a, _) = self.answer(0);
        assert_eq!(a["result"]["class"], "user", "{a}");
    }

    /// The model volume's built-in model installed in the hub through `search/model-import` (call ID), as a user
    /// installs one: its files checked, then linked or copied, and its install row written. Files put into the cache by
    /// hand are no install.
    pub fn import_builtin(&mut self, id: u64) {
        let volume =
            stig::var("DRGNX_TEST_MODELS").expect("DRGNX_TEST_MODELS names the model volume");
        let spec = hrafn_embed::default_model();
        self.send(
            json!({"id": id, "method": "search/model-import", "params": {
            "model": spec.id, "from": Path::new(&volume).join(spec.id)}}),
        );
        let (a, _) = self.answer(id);
        assert_eq!(a["result"]["model"], spec.id, "the import: {a}");
    }
}

/// `ratatoskr-mock`, in the test build's profile folder ([`skuld::profile_dir`]); built once when it is not there.
#[cfg(feature = "test-hooks")]
pub fn mock_binary(b: &saman::Blocking) -> PathBuf {
    skuld::workspace_bin_built(b, "domr", "ratatoskr-mock", None)
}

/// The end of a child's exec, as a state a test can wait for.  `Command::spawn` can return while the child is still
/// the forked copy of this test binary, so `/proc/PID/exe` names the test until the exec; the child holds a close-on-exec
/// end of a pipe, which closes at the exec. On Linux (7.2) the close-on-exec files close before `/proc/PID/exe` names the
/// new image (seen on 1 child in 6000-8000 when 8 threads spawn at once), so the wait then also waits for that.
pub struct ExecHandshake {
    pipe: std::io::PipeReader,
    /// The child's pid: Linux's wait reads its `/proc/PID/exe`.
    #[cfg(target_os = "linux")]
    pid: u32,
}

impl ExecHandshake {
    /// Spawn CMD; the handshake ends when the child has exec'd.
    pub fn spawn(
        b: &saman::Blocking,
        cmd: &mut Command,
    ) -> std::io::Result<(draugr::StdChild, ExecHandshake)> {
        let (reader, writer) = std::io::pipe()?;
        let child = cmd.spawn(b, Io::Inherit, Io::Inherit, Io::Inherit)?;
        drop(writer);
        let handshake = ExecHandshake {
            pipe: reader,
            #[cfg(target_os = "linux")]
            pid: child.id(),
        };
        Ok((child, handshake))
    }

    /// Block until the child has exec'd and `/proc/PID/exe` names its new image.
    pub fn wait(mut self, b: &saman::Blocking) {
        // Linux reads `/proc` with it; macOS has nothing to read
        _ = b;
        let mut sink = Vec::new();
        std::io::Read::read_to_end(&mut self.pipe, &mut sink).unwrap();
        // past the exec's point of no return: the image change follows (the deadline only bounds a failure)
        #[cfg(target_os = "linux")]
        {
            let me = eitri::fs::read_link(b, "/proc/self/exe").unwrap();
            skuld::wait_until("the child's /proc/PID/exe naming its new image", 10, || {
                (!eitri::fs::read_link(b, format!("/proc/{}/exe", self.pid))
                    .is_ok_and(|exe| exe == me))
                .then_some(())
            });
        }
    }
}
