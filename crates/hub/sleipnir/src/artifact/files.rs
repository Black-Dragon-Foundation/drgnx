//! The `files` download: a fetch whose preset is `files` has no container step. The runner reads a list of
//! `URL SHA256 [NAME]` lines, downloads each URL, checks its SHA-256 and writes `<out>/<NAME>` (docs/guide/job-packs.md,
//! "files").
//!
//! - **Hosts.** A URL's host and port must be covered by the entry's `hosts` (the same entries the proxy reads,
//!   `gleipnir::net::host::parse_allow`): one that is not is refused before any download.
//! - **Sums.** A download whose SHA-256 is not the listed one fails the whole fetch, and no file of it is left.
//! - **Transport.** [`Get`] is what downloads: the runner's HTTP client through the job's proxy.

use std::path::Path;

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
    _list: &str,
    _out: &Path,
    _hosts: &[String],
    _get: &dyn Get,
) -> villa::Result<FilesReport> {
    Ok(FilesReport { files: vec![] })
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
