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

/// What downloads a URL's bytes.
pub trait Get {
    fn get(&self, url: &str) -> villa::Result<Vec<u8>>;
}

/// What a download made: each file's name and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilesReport {
    pub files: Vec<(String, u64)>,
}

/// Downloads the files of LIST (`URL SHA256 [NAME]` per line, `#` comments; NAME is the URL's last path part when
/// absent) into OUT with GET, each URL under HOSTS (`host:port` or `*.suffix:port` entries).
pub fn fetch(
    list: &str,
    out: &Path,
    hosts: &[String],
    get: &dyn Get,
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
            let bytes = get.get(&l.url)?;
            let sum: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if sum != l.sha256 {
                return Err(villa::Error::invalid(format!(
                    "{}: the download of {} is not the listed file (it is {sum}, the list has {})",
                    l.name, l.url, l.sha256
                )));
            }
            let part = out.join(format!(".{}.part", l.name));
            eitri::fs::write(&part, &bytes)
                .map_err(|e| villa::Error::io(format!("{}: {e}", part.display())))?;
            parts.push((part, out.join(&l.name), bytes.len() as u64));
        }
        Ok(())
    })();
    if let Err(e) = made {
        for (part, _, _) in &parts {
            remove(part);
        }
        return Err(e);
    }
    let mut files = vec![];
    for ((part, to, size), l) in parts.iter().zip(&lines) {
        eitri::fs::rename(part, to)
            .map_err(|e| villa::Error::io(format!("{}: {e}", to.display())))?;
        files.push((l.name.clone(), *size));
    }
    Ok(FilesReport { files })
}

/// A part that was not kept is removed; one that is already gone is no failure.
fn remove(p: &Path) {
    match std::fs::remove_file(p) {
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
        let plain = !name.is_empty()
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c));
        if !plain {
            return Err(bad(
                "the file's name is a plain word (give one as the third field)",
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
        fn get(&self, url: &str) -> villa::Result<Vec<u8>> {
            self.asked.set(self.asked.get() + 1);
            self.bodies
                .get(url)
                .cloned()
                .ok_or_else(|| villa::Error::not_found(format!("{url}: no such file")))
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
        let t = tempfile::tempdir().unwrap();
        let body = b"tool bytes";
        let list = format!(
            "# the tool\n{URL} {}\n{URL} {} other.tgz\n",
            sha(body),
            sha(body)
        );
        let r = fetch(&list, t.path(), &hosts(), &Fake::with(URL, body)).unwrap();
        assert_eq!(
            r.files,
            [
                ("tool-1.2.tar.gz".to_string(), body.len() as u64),
                ("other.tgz".to_string(), body.len() as u64)
            ]
        );
        assert_eq!(
            std::fs::read(t.path().join("tool-1.2.tar.gz")).unwrap(),
            body
        );
    }

    /// [D] tmpfs root: a download that is not the listed bytes fails the fetch and leaves no file of it, nor of an
    /// earlier line.
    #[test]
    fn a_wrong_sum_fails_and_leaves_no_file() {
        let t = tempfile::tempdir().unwrap();
        let list = format!(
            "{URL} {} good.tgz\n{URL} {} bad.tgz\n",
            sha(b"tool bytes"),
            sha(b"other bytes")
        );
        let r = fetch(&list, t.path(), &hosts(), &Fake::with(URL, b"tool bytes"));
        assert!(r.is_err(), "a wrong sum passed");
        assert!(
            r.unwrap_err().to_string().contains("bad.tgz"),
            "the file is named"
        );
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0);
    }

    /// [D] tmpfs root: a URL whose host the entry's `hosts` do not cover is refused before any download, the host named.
    #[test]
    fn a_url_off_the_hosts_is_refused_before_download() {
        let t = tempfile::tempdir().unwrap();
        let other = "https://evil.example.net/x.tgz";
        let list = format!("{URL} {}\n{other} {}\n", sha(b"a"), sha(b"b"));
        let fake = Fake::with(URL, b"a");
        let r = fetch(&list, t.path(), &hosts(), &fake);
        assert!(r.is_err(), "a host off the list was reached");
        assert!(r.unwrap_err().to_string().contains("evil.example.net:443"));
        assert_eq!(fake.asked.get(), 0, "something was downloaded first");
        // a suffix entry covers a name under it
        let sub = vec!["*.example.org:443".to_string()];
        let ok = fetch(&format!("{URL} {}\n", sha(b"a")), t.path(), &sub, &fake);
        assert!(ok.is_ok(), "{ok:?}");
    }
}
