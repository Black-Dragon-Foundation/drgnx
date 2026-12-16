//! The `files` download: a fetch whose preset is `files` has no container step. The runner reads a list of
//! `URL SHA256 [NAME]` lines, downloads each URL, checks its SHA-256 and writes `<out>/<NAME>` (docs/guide/job-packs.md,
//! "files").
//!
//! - **Hosts.** A URL's host and port must be covered by the entry's `hosts` (the same entries the proxy reads,
//!   `gleipnir::net::host::parse_allow`): one that is not is refused before any download.
//! - **Sums.** A download whose SHA-256 is not the listed one fails the whole fetch, and no file of it is left.
//! - **Transport.** [`Get`] is what downloads: the runner's HTTP client through the job's proxy.

use std::path::{Path, PathBuf};

use gleipnir::net::host::{AllowEntry, parse_allow, parse_target};
use sha2::{Digest, Sha256};

/// What downloads a URL: its body, a piece at a time, into SINK (a file is never held whole in memory).
pub trait Get {
    fn get(&self, url: &str, sink: &mut dyn std::io::Write) -> villa::Result<()>;
}

/// The files download over HTTP through the job's proxy (`http://host:port`, a CONNECT tunnel for each URL, redirects
/// followed up to [`REDIRECTS`]; each host it leads to is the proxy's to allow or refuse). It runs the client on a
/// runtime of its own, so it is called from a thread that is in none.
pub struct ProxyGet {
    client: bifrost::upstream::Upstream,
    runtime: saman::Executor,
}

/// The most redirects one download follows.
pub const REDIRECTS: u8 = 5;

impl ProxyGet {
    /// A getter through the proxy at PROXY (`http://host:port`).
    pub fn new(proxy: &str) -> villa::Result<ProxyGet> {
        let client =
            bifrost::upstream::Upstream::through(bifrost::upstream::UpstreamOpts::default(), proxy)
                .map_err(|e| villa::Error::unavailable(format!("the http client: {e}")))?;
        let runtime = saman::Executor::new(1)
            .map_err(|e| villa::Error::unavailable(format!("the http client's runtime: {e}")))?;
        Ok(ProxyGet { client, runtime })
    }
}

impl Get for ProxyGet {
    fn get(&self, url: &str, sink: &mut dyn std::io::Write) -> villa::Result<()> {
        let client = &self.client;
        self.runtime
            .block_on(async {
                client
                    .download(url, REDIRECTS, &mut |piece| sink.write_all(piece))
                    .await
            })
            .map_err(|e| villa::Error::unavailable(format!("{url}: {e}")))
    }
}

/// A file being written: every byte goes to the file and into the sum.
struct Summing {
    file: std::fs::File,
    sum: Sha256,
    bytes: u64,
}

impl std::io::Write for Summing {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(buf)?;
        self.sum.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// What a download made: each file's name and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilesReport {
    pub files: Vec<(String, u64)>,
}

/// Downloads the files of LIST (`URL SHA256 [NAME]` per line, `#` comments; NAME is the URL's last path part when
/// absent) into OUT with GET, each URL under HOSTS (`host:port` or `*.suffix:port` entries).
pub fn fetch(
    b: &saman::Blocking,
    list: &str,
    out: &Path,
    hosts: &[String],
    get: &dyn Get,
) -> villa::Result<FilesReport> {
    fetch_with_store(b, list, out, hosts, get, None)
}

/// [`fetch`] that asks the runner's content store (the folder STORE: the runner root, `blobs/` under it) first: a line
/// whose SHA-256 the store holds (verified by hash) is a copy of that blob at its NAME and makes no request; the
/// others are downloaded as [`fetch`] does. None: no store.
pub fn fetch_with_store(
    b: &saman::Blocking,
    list: &str,
    out: &Path,
    hosts: &[String],
    get: &dyn Get,
    store: Option<&Path>,
) -> villa::Result<FilesReport> {
    let allowed: Vec<AllowEntry> = hosts
        .iter()
        .map(|h| parse_allow(h))
        .collect::<villa::Result<_>>()?;
    // every line is read and every host judged before anything is downloaded
    let mut lines = vec![];
    for raw in list.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = Line::read(line)?;
        let target = parse_target(&line.host)
            .map_err(|e| villa::Error::invalid(format!("{}: {e}", line.url)))?;
        if !allowed.iter().any(|a| a.matches(&target)) {
            return Err(villa::Error::refused(format!(
                "{}: the host {target} is not one the entry's `hosts` cover",
                line.url
            )));
        }
        lines.push(line);
    }
    // each download is checked in full and kept as `.NAME.part` beside its final name; a failure removes them all, so a
    // fetch leaves its files whole or none
    let mut parts: Vec<(PathBuf, PathBuf, u64)> = vec![];
    let made = (|| -> villa::Result<()> {
        for l in &lines {
            // a name may have folders (`id/1_Pooling/config.json`): the part is beside the file's final name
            let to = out.join(&l.name);
            let part = to.with_file_name(format!(
                ".{}.part",
                to.file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            ));
            if let Some(dir) = part.parent() {
                eitri::fs::create_dir_all(b, dir)
                    .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
            }
            remove(b, &part);
            // the store first: a blob of this sum (verified by hash) is copied (a reflink where the file system has
            // them, else the bytes), and nothing is requested. Never a hard link: the part is mounted into a container
            // `rw,Z`, which relabels and may write every inode in it, and a shared inode would take that from the other
            // jobs and from the blob. A copy that fails is a download.
            if let Some(root) = store
                && let Some(blob) = super::blobs::find(b, root, &l.sha256)?
                && eitri::fs::copy(b, &blob, &part).is_ok()
            {
                let size = eitri::fs::symlink_metadata(b, &part).map_or(0, |m| m.len());
                parts.push((part, to, size));
                continue;
            }
            let file = eitri::fs::append(b, &part, true)
                .map_err(|e| villa::Error::io(format!("{}: {e}", part.display())))?;
            // listed before it is written, so that a failure removes it
            parts.push((part.clone(), to, 0));
            let mut w = Summing {
                file,
                sum: Sha256::new(),
                bytes: 0,
            };
            get.get(&l.url, &mut w)?;
            std::io::Write::flush(&mut w)
                .map_err(|e| villa::Error::io(format!("{}: {e}", part.display())))?;
            let sum: String = w
                .sum
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if sum != l.sha256 {
                return Err(villa::Error::invalid(format!(
                    "{}: the download of {} is not the listed file (it is {sum}, the list has {})",
                    l.name, l.url, l.sha256
                )));
            }
            if let Some(last) = parts.last_mut() {
                last.2 = w.bytes;
            }
        }
        Ok(())
    })();
    if let Err(e) = made {
        for (part, _, _) in &parts {
            remove(b, part);
        }
        return Err(e);
    }
    let mut files = vec![];
    for ((part, to, size), l) in parts.iter().zip(&lines) {
        eitri::fs::rename(b, part, to)
            .map_err(|e| villa::Error::io(format!("{}: {e}", to.display())))?;
        files.push((l.name.clone(), *size));
    }
    Ok(FilesReport { files })
}

/// A `files` fetch job as the runner runs it (`sleipnir files-fetch`): what to read, where to write, and the network.
pub struct Job<'a> {
    /// The tree the job reads: its lists are the files that match PINS (globs, `/`-separated, relative to it).
    pub src: &'a Path,
    pub pins: &'a [String],
    /// The list itself (the hub made it from the lock files, `derived.fetch.list`): when set, it is the job's list and no
    /// pin is read.
    pub list: Option<&'a str>,
    /// The runner's folder, whose `blobs/` the download asks first ([`fetch_with_store`]); none: no store.
    pub store: Option<&'a Path>,
    pub out: &'a Path,
    /// The entry's `hosts`: what the job's proxy allows.
    pub hosts: &'a [String],
    /// Where the proxy appends each host it reached and each target it refused (one a line), for `fetch.json` and the
    /// failure's text.
    pub reached: Option<&'a Path>,
    pub refused: Option<&'a Path>,
    /// Names the proxy resolves to a fixed address (a test's local server); a job has none.
    pub pinned: Vec<(String, std::net::IpAddr)>,
}

/// Runs JOB: its lists are read, a proxy of the job's own (the allow-list, on a loopback port) is started for its
/// life, and [`fetch`] downloads through it.
pub fn run_job(b: &saman::Blocking, job: &Job) -> villa::Result<FilesReport> {
    let list = list_of(b, job)?;
    let allow = crate::net::allow_list(&job.hosts.join("\n"))?;
    let mut cfg = crate::net::proxy_config(allow);
    cfg.pinned = job.pinned.clone();
    let runtime = saman::Executor::new(2)
        .map_err(|e| villa::Error::unavailable(format!("the proxy's runtime: {e}")))?;
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    // the job's own pool, driven on this thread: no runtime is entered here, so the job runs under any caller
    let (proxy, port, events) = runtime.drive(async {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| villa::Error::io(format!("the job's proxy: {e}")))?;
        let port = l
            .local_addr()
            .map_err(|e| villa::Error::io(format!("the job's proxy: {e}")))?
            .port();
        let proxy = gleipnir::net::proxy::start(
            cfg,
            std::sync::Arc::new(gleipnir::net::proxy::SystemResolver),
            tx,
        );
        proxy.listen(gleipnir::net::proxy::Listener::Tcp(l), 0);
        let events = crate::net::record_events(
            rx,
            job.refused.map(Path::to_path_buf),
            job.reached.map(Path::to_path_buf),
        );
        Ok::<_, villa::Error>((proxy, port, events))
    })?;
    let made = ProxyGet::new(&format!("http://127.0.0.1:{port}"))
        .and_then(|get| fetch_with_store(b, &list, job.out, job.hosts, &get, job.store));
    // the proxy ends, its event channel with it, and every line it said is written before the job reports
    drop(proxy);
    if let Err(e) = runtime.drive(events) {
        annall::eline!("sleipnir files-fetch: the proxy's events: {e}");
    }
    made
}

/// The list of JOB: the list the hub made when it has one, else the lists its pins name in its source.
fn list_of(b: &saman::Blocking, job: &Job) -> villa::Result<String> {
    match job.list {
        Some(list) => Ok(list.to_string()),
        None => lists_of(b, job.src, job.pins),
    }
}

/// The text of the files under SRC whose path (relative, `/`-separated) matches one of PINS, in path order, one after the
/// other. A link is never followed.
fn lists_of(b: &saman::Blocking, src: &Path, pins: &[String]) -> villa::Result<String> {
    let mut found: Vec<(String, PathBuf)> = vec![];
    let mut stack: Vec<(String, PathBuf)> = vec![(String::new(), src.to_path_buf())];
    while let Some((rel, dir)) = stack.pop() {
        let rd = eitri::fs::read_dir(b, &dir)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
        for e in rd {
            let e = e.map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
            let name = e.file_name().to_string_lossy().into_owned();
            let at = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let kind = e
                .file_type()
                .map_err(|x| villa::Error::io(format!("{}: {x}", e.path().display())))?;
            if kind.is_dir() {
                stack.push((at, e.path()));
            } else if kind.is_file() && pins.iter().any(|g| forseti::artifact::glob_match(g, &at)) {
                found.push((at, e.path()));
            }
        }
    }
    found.sort();
    let mut text = String::new();
    for (_, p) in found {
        text.push_str(
            &eitri::read_string(b, &p, 8 << 20)
                .map_err(|e| villa::Error::io(format!("{}: {e}", p.display())))?,
        );
        text.push('\n');
    }
    Ok(text)
}

/// A part that was not kept is removed; one that is already gone is no failure.
fn remove(b: &saman::Blocking, p: &Path) {
    match eitri::fs::remove_file(b, p) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => annall::eline!("sleipnir files: {}: {e}", p.display()),
    }
}

/// One line of the list.
struct Line {
    url: String,
    /// `host:port` of the URL, with the scheme's own port when it names none.
    host: String,
    sha256: String,
    name: String,
}

impl Line {
    fn read(line: &str) -> villa::Result<Line> {
        let bad = |why: &str| villa::Error::invalid(format!("{line:?}: {why}"));
        let mut w = line.split_whitespace();
        let url = w
            .next()
            .ok_or_else(|| bad("a line is `URL SHA256 [NAME]`"))?;
        let sha256 = w
            .next()
            .ok_or_else(|| bad("a line is `URL SHA256 [NAME]`"))?;
        let name = w.next();
        if w.next().is_some() {
            return Err(bad("a line is `URL SHA256 [NAME]`"));
        }
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(bad("the sum is the 64 lower-case hex digits of a SHA-256"));
        }
        let (rest, port) = if let Some(r) = url.strip_prefix("https://") {
            (r, 443)
        } else if let Some(r) = url.strip_prefix("http://") {
            (r, 80)
        } else {
            return Err(bad("a URL is http:// or https://"));
        };
        let (auth, path) = rest.split_once('/').unwrap_or((rest, ""));
        if auth.is_empty() || auth.contains('@') {
            return Err(bad("a URL names a host and no user"));
        }
        let host = if auth.contains(':') {
            auth.to_string()
        } else {
            format!("{auth}:{port}")
        };
        let last = path.split(['?', '#']).next().unwrap_or("");
        let name = name
            .map(String::from)
            .or_else(|| last.rsplit('/').next().map(String::from))
            .unwrap_or_default();
        // a name is plain words with `/` between them: no empty part, none that starts with a dot (so no `..`)
        let plain = !name.is_empty()
            && name.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
            });
        if !plain {
            return Err(bad(
                "the file's name is plain words, with `/` between them (give one as the third field)",
            ));
        }
        Ok(Line {
            url: url.to_string(),
            host,
            sha256: sha256.to_string(),
            name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::cell::Cell;
    use std::collections::BTreeMap;

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A server of fixed bodies, which counts its requests.
    struct Fake {
        bodies: BTreeMap<String, Vec<u8>>,
        asked: Cell<u32>,
    }

    impl Fake {
        fn with(url: &str, body: &[u8]) -> Fake {
            Fake {
                bodies: [(url.to_string(), body.to_vec())].into(),
                asked: Cell::new(0),
            }
        }
    }

    impl Get for Fake {
        fn get(&self, url: &str, sink: &mut dyn std::io::Write) -> villa::Result<()> {
            self.asked.set(self.asked.get() + 1);
            let body = self
                .bodies
                .get(url)
                .ok_or_else(|| villa::Error::not_found(format!("{url}: no such file")))?;
            sink.write_all(body)
                .map_err(|e| villa::Error::io(e.to_string()))
        }
    }

    const URL: &str = "https://dl.example.org/pkg/tool-1.2.tar.gz";

    fn hosts() -> Vec<String> {
        vec!["dl.example.org:443".into()]
    }

    /// [D] tmpfs root: a listed file is downloaded, its sum checked, and written under its name (the URL's last part
    /// when the line gives none); a comment line is skipped.
    #[test]
    fn a_listed_file_is_written_under_its_name() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let body = b"tool bytes";
            let list = format!(
                "# the tool\n{URL} {}\n{URL} {} other.tgz\n",
                sha(body),
                sha(body)
            );
            let r = fetch(b, &list, t.path(), &hosts(), &Fake::with(URL, body)).unwrap();
            assert_eq!(
                r.files,
                [
                    ("tool-1.2.tar.gz".to_string(), body.len() as u64),
                    ("other.tgz".to_string(), body.len() as u64)
                ]
            );
            assert_eq!(
                eitri::fs::read(b, t.path().join("tool-1.2.tar.gz")).unwrap(),
                body
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (runner content store): a listed file whose sum the store holds makes no request and is a copy of
    /// the blob (its own inode); a file the store lacks is downloaded; a blob whose bytes
    /// are not its name's sum is not used (the file is downloaded, the blob stays as it was).
    #[test]
    fn a_listed_file_in_the_store_makes_no_request_and_is_a_copy() {
        use std::os::unix::fs::MetadataExt;
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, out) = (t.path().join("runner"), t.path().join("out"));
            let (held, fresh, damaged) = (b"held crate", b"fresh crate", b"damaged crate");
            let blobs = root.join("blobs");
            eitri::fs::create_dir_all(b, &blobs).unwrap();
            eitri::fs::create_dir_all(b, &out).unwrap();
            let blob = blobs.join(format!("{}-444", sha(held)));
            eitri::replace_file(b, &blob, held).unwrap();
            eitri::replace_file(b, &blobs.join(format!("{}-444", sha(damaged))), b"not it")
                .unwrap();
            let (u_held, u_fresh, u_dam) = (
                "https://dl.example.org/held.crate",
                "https://dl.example.org/fresh.crate",
                "https://dl.example.org/damaged.crate",
            );
            let list = format!(
                "{u_held} {} held.crate\n{u_fresh} {} fresh.crate\n{u_dam} {} damaged.crate\n",
                sha(held),
                sha(fresh),
                sha(damaged)
            );
            let get = Fake {
                bodies: [
                    (u_fresh.to_string(), fresh.to_vec()),
                    (u_dam.to_string(), damaged.to_vec()),
                ]
                .into(),
                asked: Cell::new(0),
            };
            let r = fetch_with_store(b, &list, &out, &hosts(), &get, Some(&root)).unwrap();
            assert_eq!(r.files.len(), 3, "{r:?}");
            assert_eq!(get.asked.get(), 2, "the held file is not asked for");
            assert_eq!(eitri::fs::read(b, out.join("held.crate")).unwrap(), held);
            assert_eq!(eitri::fs::read(b, out.join("fresh.crate")).unwrap(), fresh);
            assert_eq!(
                eitri::fs::read(b, out.join("damaged.crate")).unwrap(),
                damaged
            );
            let (a, c) = (
                eitri::fs::symlink_metadata(b, out.join("held.crate")).unwrap(),
                eitri::fs::symlink_metadata(b, &blob).unwrap(),
            );
            assert_ne!(
                (a.dev(), a.ino()),
                (c.dev(), c.ino()),
                "a copy: a folder that a container relabels holds no inode of the store"
            );
            assert_eq!(c.nlink(), 1);
            let d = eitri::fs::symlink_metadata(b, out.join("damaged.crate")).unwrap();
            assert_eq!(
                d.nlink(),
                1,
                "a downloaded file is not linked to the bad blob"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (the install proof ipf10: two `deps-cargo` makes at once, with crates in common, and one failed at its
    /// first `tar`: "crates/accesskit-0.25.2.crate: Cannot open: Permission denied") A folder the job's container mounts
    /// with a private SELinux label (`rw,Z`) is relabelled whole at the mount, and a file of it that is another inode's
    /// name too (a hard link of the store's blob, which a second job's folder links as well) takes the label from the
    /// last container that mounts it, so the first loses its right to read it. Two downloads at once from one store share
    /// no inode: with each other, with the store, or with anything else.
    #[test]
    fn two_downloads_at_once_from_one_store_share_no_inode() {
        use std::os::unix::fs::MetadataExt;
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path().join("runner");
            let blobs = root.join("blobs");
            eitri::fs::create_dir_all(b, &blobs).unwrap();
            let held = [b"crate one".as_slice(), b"crate two".as_slice()];
            for body in held {
                eitri::replace_file(b, &blobs.join(format!("{}-444", sha(body))), body).unwrap();
            }
            let list = format!(
                "https://dl.example.org/one.crate {} one.crate\nhttps://dl.example.org/two.crate {} two.crate\n",
                sha(held[0]),
                sha(held[1])
            );
            let get = Fake::with("https://dl.example.org/none", b"");
            let outs = [t.path().join("out-a"), t.path().join("out-b")];
            for out in &outs {
                eitri::fs::create_dir_all(b, out).unwrap();
                fetch_with_store(b, &list, out, &hosts(), &get, Some(&root)).unwrap();
            }
            let mut inodes = std::collections::BTreeSet::new();
            let mut files = 0;
            for dir in [&outs[0], &outs[1], &blobs] {
                for e in eitri::fs::read_dir(b, dir).unwrap() {
                    let m = eitri::fs::symlink_metadata(b, e.unwrap().path()).unwrap();
                    inodes.insert((m.dev(), m.ino()));
                    files += 1;
                }
            }
            assert_eq!(files, 6);
            assert_eq!(inodes.len(), files, "a file of one folder is another folder's inode too");
            assert_eq!(get.asked.get(), 0, "the store's files are not asked for");
        })
        .unwrap();
    }

    /// [D] tmpfs root (C1 b of the concurrency audit) A step of a job writes a fetched file in place (a `chmod`, then a
    /// redirect into it). The write changes that job's file only: the blob of the store, and with it every artifact that
    /// links it, keeps its bytes.
    #[test]
    fn a_write_in_a_fetched_file_leaves_the_blob_as_it_was() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, out) = (t.path().join("runner"), t.path().join("out"));
            let body = b"held crate";
            eitri::fs::create_dir_all(b, root.join("blobs")).unwrap();
            eitri::fs::create_dir_all(b, &out).unwrap();
            let blob = root.join("blobs").join(format!("{}-644", sha(body)));
            eitri::replace_file(b, &blob, body).unwrap();
            let list = format!("https://dl.example.org/h.crate {} h.crate\n", sha(body));
            let get = Fake::with("https://dl.example.org/none", b"");
            fetch_with_store(b, &list, &out, &hosts(), &get, Some(&root)).unwrap();
            let other = t.path().join("other");
            eitri::replace_file(b, &other, b"changed").unwrap();
            eitri::fs::copy(b, &other, out.join("h.crate")).unwrap();
            assert_eq!(eitri::fs::read(b, out.join("h.crate")).unwrap(), b"changed");
            assert_eq!(eitri::fs::read(b, &blob).unwrap(), body);
        })
        .unwrap();
    }

    /// [D] tmpfs root (runner content store): a list line off the entry's hosts is refused even when the store holds the
    /// file (the host check comes first, as for a download).
    #[test]
    fn a_stored_file_off_the_hosts_is_refused_all_the_same() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let (root, out) = (t.path().join("runner"), t.path().join("out"));
            let body = b"held crate";
            eitri::fs::create_dir_all(b, root.join("blobs")).unwrap();
            eitri::fs::create_dir_all(b, &out).unwrap();
            eitri::replace_file(
                b,
                &root.join("blobs").join(format!("{}-444", sha(body))),
                body,
            )
            .unwrap();
            let list = format!(
                "https://evil.example.net/held.crate {} held.crate\n",
                sha(body)
            );
            let get = Fake {
                bodies: BTreeMap::new(),
                asked: Cell::new(0),
            };
            let e = fetch_with_store(b, &list, &out, &hosts(), &get, Some(&root)).unwrap_err();
            assert!(e.to_string().contains("evil.example.net"), "{e}");
            assert!(
                eitri::fs::read_dir(b, &out).unwrap().next().is_none(),
                "nothing written"
            );
        })
        .unwrap();
    }

    /// [D] tmpfs root (two-phase fetch): a job that has the hub's list downloads that list and reads no pin: a source
    /// with no list file, and no pin, is no failure.
    #[test]
    fn a_job_with_the_hubs_list_reads_no_pin() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let src = t.path().join("src");
            eitri::fs::create_dir_all(b, &src).unwrap();
            // a list file that a pin would read, and that must not be read
            eitri::replace_file(b, &src.join("other.txt"), b"https://x y z\n").unwrap();
            let pins = vec!["other.txt".to_string()];
            let mut job = Job {
                src: &src,
                pins: &pins,
                list: Some("# the hub's list\nhttps://dl.example.org/a.crate abc a.crate\n"),
                store: None,
                out: t.path(),
                hosts: &hosts(),
                reached: None,
                refused: None,
                pinned: vec![],
            };
            assert_eq!(
                list_of(b, &job).unwrap(),
                "# the hub's list\nhttps://dl.example.org/a.crate abc a.crate\n"
            );
            job.list = None;
            assert_eq!(list_of(b, &job).unwrap(), "https://x y z\n\n");
        })
        .unwrap();
    }

    /// [D] tmpfs root: a name may have folders (a model's `id/1_Pooling/config.json`), which are made; a name that leaves the
    /// folder (`..`, a leading `/`, a hidden part) is refused before any download.
    #[test]
    fn a_name_with_folders_is_written_in_them_and_one_that_leaves_is_refused() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let body = b"tool bytes";
            let list = format!("{URL} {} model/1_Pooling/config.json\n", sha(body));
            let fake = Fake::with(URL, body);
            let r = fetch(b, &list, t.path(), &hosts(), &fake).unwrap();
            assert_eq!(
                r.files,
                [("model/1_Pooling/config.json".to_string(), body.len() as u64)]
            );
            assert_eq!(
                eitri::fs::read(b, t.path().join("model/1_Pooling/config.json")).unwrap(),
                body
            );
            for bad in ["../x", "/x", "a//b", ".hidden/x", "a/.b"] {
                let out = t.path().join("out");
                eitri::fs::create_dir_all(b, &out).unwrap();
                let list = format!("{URL} {} {bad}\n", sha(body));
                let before = fake.asked.get();
                assert!(
                    fetch(b, &list, &out, &hosts(), &fake).is_err(),
                    "{bad} was taken"
                );
                assert_eq!(fake.asked.get(), before, "{bad}: downloaded first");
            }
        })
        .unwrap();
    }

    /// [D] tmpfs root: a download that is not the listed bytes fails the fetch and leaves no file of it, nor of an
    /// earlier line.
    #[test]
    fn a_wrong_sum_fails_and_leaves_no_file() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let list = format!(
                "{URL} {} good.tgz\n{URL} {} bad.tgz\n",
                sha(b"tool bytes"),
                sha(b"other bytes")
            );
            let r = fetch(
                b,
                &list,
                t.path(),
                &hosts(),
                &Fake::with(URL, b"tool bytes"),
            );
            assert!(r.is_err(), "a wrong sum passed");
            assert!(
                r.unwrap_err().to_string().contains("bad.tgz"),
                "the file is named"
            );
            assert_eq!(eitri::fs::read_dir(b, t.path()).unwrap().count(), 0);
        })
        .unwrap();
    }

    /// [D] tmpfs root: a URL whose host the entry's `hosts` do not cover is refused before any download, the host named.
    #[test]
    fn a_url_off_the_hosts_is_refused_before_download() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let other = "https://evil.example.net/x.tgz";
            let list = format!("{URL} {}\n{other} {}\n", sha(b"a"), sha(b"b"));
            let fake = Fake::with(URL, b"a");
            let r = fetch(b, &list, t.path(), &hosts(), &fake);
            assert!(r.is_err(), "a host off the list was reached");
            assert!(r.unwrap_err().to_string().contains("evil.example.net:443"));
            assert_eq!(fake.asked.get(), 0, "something was downloaded first");
            // a suffix entry covers a name under it
            let sub = vec!["*.example.org:443".to_string()];
            let ok = fetch(b, &format!("{URL} {}\n", sha(b"a")), t.path(), &sub, &fake);
            assert!(ok.is_ok(), "{ok:?}");
        })
        .unwrap();
    }

    /// [D] a local proxy: the real getter asks it for a CONNECT to the URL's host and reads the file through the tunnel; a
    /// redirect to a second host is a second CONNECT, and the sum of what arrives is checked.
    #[test]
    fn the_getter_goes_through_the_proxy_and_follows_a_redirect() {
        saman::entry(|b2| {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let body = b"tool bytes through a tunnel";
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let server = saman::Executor::new(1).unwrap();
        let log = seen.clone();
        let port = server.block_on(async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            saman::spawn("files-test-proxy", async move {
                loop {
                    let Ok((mut s, _)) = l.accept().await else {
                        return;
                    };
                    let log = log.clone();
                    saman::spawn("files-test-tunnel", async move {
                        async fn head(s: &mut tokio::net::TcpStream) -> String {
                            let mut buf = Vec::new();
                            let mut b = [0u8; 512];
                            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                let n = s.read(&mut b).await.unwrap_or(0);
                                if n == 0 {
                                    break;
                                }
                                buf.extend_from_slice(&b[..n]);
                            }
                            String::from_utf8_lossy(&buf).into_owned()
                        }
                        let connect = head(&mut s).await;
                        let target = connect.split_whitespace().nth(1).unwrap_or("").to_string();
                        saman::lock(&log).push(format!("CONNECT {target}"));
                        drop(
                            s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                                .await,
                        );
                        let request = head(&mut s).await;
                        // the request line names a path, or (through a proxy) the whole URL: the path is what counts
                        let line = request.split_whitespace().nth(1).unwrap_or("");
                        let path = match line.split_once("://") {
                            Some((_, rest)) => rest.find('/').map_or("/", |i| &rest[i..]),
                            None => line,
                        }
                        .to_string();
                        let answer = match (target.as_str(), path.as_str()) {
                            ("dl.example.test:80", "/old") => {
                                b"HTTP/1.1 302 Found\r\nLocation: http://cdn.example.test/new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                            }
                            ("cdn.example.test:80", "/new") => {
                                let mut a = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    27
                                )
                                .into_bytes();
                                a.extend_from_slice(b"tool bytes through a tunnel");
                                a
                            }
                            _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                        };
                        drop(s.write_all(&answer).await);
                    })
                    .detach("a test tunnel ends with its connection");
                }
            })
            .detach("a test proxy ends with its runtime");
            port
        });
        let t = tempfile::tempdir().unwrap();
        let get = ProxyGet::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let list = format!("http://dl.example.test/old {} tool.bin\n", sha(body));
        let r = fetch(b2, &list, t.path(), &["dl.example.test:80".to_string()], &get)
            .unwrap_or_else(|e| panic!("{e}; the proxy saw {:?}", saman::lock(&seen)));
        assert_eq!(r.files, [("tool.bin".to_string(), body.len() as u64)]);
        assert_eq!(eitri::fs::read(b2, t.path().join("tool.bin")).unwrap(), body);
        assert_eq!(
            *saman::lock(&seen),
            ["CONNECT dl.example.test:80", "CONNECT cdn.example.test:80"]
        );
        // a body that is not the listed file fails, whatever the tunnel said
        let bad = format!("http://dl.example.test/old {} other.bin\n", sha(b"else"));
        let r = fetch(b2, &bad, t.path(), &["dl.example.test:80".to_string()], &get);
        assert!(r.is_err(), "a wrong sum passed through the proxy");
        assert!(!eitri::fs::present(b2, t.path().join("other.bin")));
    }).unwrap();
    }

    /// [D] A job really downloads through its own proxy: the lists are the files of `src` that the pins match, the proxy
    /// (gleipnir's, the allow-list on a loopback port) reaches a local server under a pinned name, the file is checked and
    /// written, the proxy's `reached` file names the host, and a host the entry does not list is refused before any
    /// download.
    #[test]
    fn a_files_job_downloads_through_its_proxy_and_records_what_it_reached() {
        saman::entry(|b| {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let body: &[u8] = b"the tool, through the real proxy";
            let server = saman::Executor::new(1).unwrap();
            let port = server.block_on(async move {
                let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = l.local_addr().unwrap().port();
                saman::spawn("files-test-origin", async move {
                    loop {
                        let Ok((mut s, _)) = l.accept().await else {
                            return;
                        };
                        saman::spawn("files-test-origin-conn", async move {
                        let mut buf = [0u8; 1024];
                        drop(s.read(&mut buf).await);
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        drop(s.write_all(head.as_bytes()).await);
                        drop(s.write_all(body).await);
                    })
                    .detach("a test origin connection ends with its client");
                    }
                })
                .detach("a test origin ends with its runtime");
                port
            });
            let t = tempfile::tempdir().unwrap();
            let (src, out) = (t.path().join("src"), t.path().join("out"));
            eitri::fs::create_dir_all(b, src.join("lists")).unwrap();
            eitri::fs::create_dir_all(b, &out).unwrap();
            let line = format!(
                "http://dl.example.test:{port}/tool.bin {} tool.bin\n",
                sha(body)
            );
            eitri::fs::write(b, src.join("lists/models.txt"), line.as_bytes()).unwrap();
            // not a pin: its line must not be read
            eitri::fs::write(
                b,
                src.join("notes.txt"),
                "http://elsewhere.example.test/x 00 x\n".as_bytes(),
            )
            .unwrap();
            let (reached, refused) = (t.path().join("reached"), t.path().join("refused"));
            let hosts = vec![format!("dl.example.test:{port}")];
            let pins = vec!["lists/*.txt".to_string()];
            let pinned = vec![("dl.example.test".to_string(), "127.0.0.1".parse().unwrap())];
            let r = run_job(
                b,
                &Job {
                    src: &src,
                    pins: &pins,
                    list: None,
                    store: None,
                    out: &out,
                    hosts: &hosts,
                    reached: Some(&reached),
                    refused: Some(&refused),
                    pinned: pinned.clone(),
                },
            )
            .unwrap();
            assert_eq!(r.files, [("tool.bin".to_string(), body.len() as u64)]);
            assert_eq!(eitri::fs::read(b, out.join("tool.bin")).unwrap(), body);
            let said = eitri::read_string(b, &reached, 1 << 20).unwrap();
            assert!(said.contains("dl.example.test"), "reached: {said:?}");
            // a list that names a host the entry does not list is refused before any download
            eitri::fs::write(
                b,
                src.join("lists/more.txt"),
                format!("http://other.example.test:{port}/x {} x\n", sha(body)).as_bytes(),
            )
            .unwrap();
            let out2 = t.path().join("out2");
            eitri::fs::create_dir_all(b, &out2).unwrap();
            let e = run_job(
                b,
                &Job {
                    src: &src,
                    pins: &pins,
                    list: None,
                    store: None,
                    out: &out2,
                    hosts: &hosts,
                    reached: None,
                    refused: None,
                    pinned,
                },
            )
            .unwrap_err();
            assert!(e.to_string().contains("other.example.test"), "{e}");
            assert_eq!(
                eitri::fs::read_dir(b, &out2).unwrap().count(),
                0,
                "nothing was downloaded"
            );
        })
        .unwrap();
    }
}
