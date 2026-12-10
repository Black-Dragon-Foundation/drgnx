//! The `fetch` kind: an artifact made by a job with a network, whose steps download what a later stage uses offline
//! (docs/develop/sleipnir.md, "Artifacts").
//!
//! - **Out.** The steps write the job's `{out}`, the artifact's `.part` folder, as a `command` artifact's do. The job's
//!   tree holds only the entry's `pins`, `tree` paths and `config` (the hub's freeze).
//! - **Record.** [`finish`] writes [`RECORD`] beside what was fetched, then commits: the files with their SHA-256, the
//!   hosts the job's proxy connected to, the bytes and the root over the files. A fetch is a kind of its own in the
//!   store, so a `command` use never finds it.
//! - A fetch that did not pass commits nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::store::PartDir;
use crate::sync::register::Register;

/// The record's file in a committed fetch.
pub const RECORD: &str = "fetch.json";

/// What a fetch made: the key, its files (`path` to SHA-256 hex), the hosts its proxy connected to, the bytes and the
/// root: the SHA-256 (hex) over the sorted `path sha256` lines, one a line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRecord {
    pub key: String,
    pub inputs: BTreeMap<String, String>,
    pub hosts_opened: Vec<String>,
    pub bytes: u64,
    pub root: String,
}

/// The root over INPUTS: the SHA-256 (hex) of the lines `path sha256\n`, in path order.
pub fn root_of(inputs: &BTreeMap<String, String>) -> String {
    let mut h = Sha256::new();
    for (path, sum) in inputs {
        h.update(format!("{path} {sum}\n"));
    }
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The regular files under DIR (but [`RECORD`] at its top): `path` (relative, `/`-separated) to SHA-256 hex, and their
/// bytes together. A link is recorded by its target's text, never followed.
pub fn inputs_of(
    b: &saman::Blocking,
    dir: &Path,
) -> villa::Result<(BTreeMap<String, String>, u64)> {
    let mut files = BTreeMap::new();
    let mut bytes = 0;
    walk(b, dir, "", &mut files, &mut bytes)?;
    Ok((files, bytes))
}

fn walk(
    b: &saman::Blocking,
    dir: &Path,
    rel: &str,
    out: &mut BTreeMap<String, String>,
    bytes: &mut u64,
) -> villa::Result<()> {
    let io = |p: &Path, e: std::io::Error| villa::Error::io(format!("{}: {e}", p.display()));
    for e in eitri::fs::read_dir(b, dir).map_err(|e| io(dir, e))? {
        let e = e.map_err(|e| io(dir, e))?;
        let name = e.file_name().to_string_lossy().into_owned();
        if rel.is_empty() && name == RECORD {
            continue;
        }
        let path = e.path();
        let at = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        let kind = eitri::fs::symlink_metadata(b, &path).map_err(|e| io(&path, e))?;
        if kind.is_dir() {
            walk(b, &path, &at, out, bytes)?;
        } else if kind.is_symlink() {
            let target = eitri::fs::read_link(b, &path).map_err(|e| io(&path, e))?;
            let text = target.to_string_lossy().into_owned();
            *bytes += text.len() as u64;
            out.insert(at, hex(&Sha256::digest(text.as_bytes())));
        } else if kind.is_file() {
            let mut f = eitri::fs::open(b, &path).map_err(|e| io(&path, e))?;
            let mut h = Sha256::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = std::io::Read::read(&mut f, &mut buf).map_err(|e| io(&path, e))?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                *bytes += n as u64;
            }
            out.insert(at, hex(&h.finalize()));
        }
    }
    Ok(())
}

impl FetchRecord {
    /// The record of the fetch KEY that made INPUTS (BYTES in all) with its proxy connected to HOSTS.
    pub fn new(
        key: &str,
        inputs: BTreeMap<String, String>,
        hosts_opened: Vec<String>,
        bytes: u64,
    ) -> FetchRecord {
        FetchRecord {
            key: key.to_string(),
            root: root_of(&inputs),
            inputs,
            hosts_opened,
            bytes,
        }
    }
}

/// Ends a fetch's build: PASSED (the job's verdict) writes the record of what the part holds (HOSTS: what the proxy
/// connected to) and commits PART into REG at NOW, returning its folder; a job that did not pass drops the part.
pub fn finish(
    b: &saman::Blocking,
    part: PartDir,
    passed: bool,
    key: &str,
    hosts: &[String],
    reg: &mut Register,
    now: u64,
) -> villa::Result<Option<PathBuf>> {
    if !passed {
        part.abandon(b);
        return Ok(None);
    }
    if let Err(e) = write_record(b, part.path(), key, hosts) {
        part.abandon(b);
        return Err(e);
    }
    part.commit(b, reg, now).map(Some)
}

/// The record of the fetch KEY written into the part folder PART.
fn write_record(
    b: &saman::Blocking,
    part: &Path,
    key: &str,
    hosts: &[String],
) -> villa::Result<()> {
    let (inputs, bytes) = inputs_of(b, part)?;
    let rec = FetchRecord::new(key, inputs, hosts.to_vec(), bytes);
    let text =
        serde_json::to_vec_pretty(&rec).map_err(|e| villa::Error::internal(e.to_string()))?;
    eitri::fs::write(b, part.join(RECORD), text)
        .map_err(|e| villa::Error::io(format!("{RECORD}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::store::Store;
    use forseti::ArtifactKey;
    use forseti::artifact::Variant;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// [D] tmpfs root: the record names every file with its SHA-256, the hosts and the bytes, and its root is the SHA-256
    /// over the sorted `path sha256` lines; a fetch that did not pass commits nothing.
    #[test]
    fn fetch_json_records_the_inputs_hosts_and_root() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let key = ArtifactKey("c".repeat(64));
            let part = store
                .begin(b, "p", Variant::Any, "fetch", &key)
                .unwrap()
                .part()
                .unwrap();
            eitri::fs::create_dir_all(b, part.path().join("vendor/a")).unwrap();
            eitri::fs::write(b, part.path().join("vendor/a/lib.rs"), b"pub fn a() {}").unwrap();
            eitri::fs::write(b, part.path().join("Cargo.lock"), b"lock").unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let hosts = ["crates.io:443".to_string()];
            let at = finish(b, part, true, &key.0, &hosts, &mut reg, 5)
                .unwrap()
                .expect("committed");
            let text =
                eitri::fs::read_to_string(b, at.join(RECORD)).expect("a record beside the files");
            let rec: FetchRecord = serde_json::from_str(&text).unwrap();
            assert_eq!(rec.key, key.0);
            assert_eq!(rec.hosts_opened, hosts);
            assert_eq!(rec.bytes, (b"pub fn a() {}".len() + b"lock".len()) as u64);
            let want: BTreeMap<String, String> = [
                ("Cargo.lock".to_string(), sha(b"lock")),
                ("vendor/a/lib.rs".to_string(), sha(b"pub fn a() {}")),
            ]
            .into();
            assert_eq!(rec.inputs, want);
            let lines: String = want.iter().map(|(p, h)| format!("{p} {h}\n")).collect();
            assert_eq!(rec.root, sha(lines.as_bytes()));
            // a fetch that did not pass leaves nothing the store answers
            let k2 = ArtifactKey("d".repeat(64));
            let part = store
                .begin(b, "p", Variant::Any, "fetch", &k2)
                .unwrap()
                .part()
                .unwrap();
            assert_eq!(
                finish(b, part, false, &k2.0, &[], &mut reg, 6).unwrap(),
                None
            );
            assert_eq!(store.path(b, "p", Variant::Any, "fetch", &k2), None);
        })
        .unwrap();
    }

    /// [D] The root depends on the files and the paths: one byte or one name changed is another root; the order the
    /// map holds them in is the path order.
    #[test]
    fn the_root_changes_with_a_file_or_a_name() {
        let a: BTreeMap<String, String> = [("a".to_string(), sha(b"1"))].into();
        let b: BTreeMap<String, String> = [("a".to_string(), sha(b"2"))].into();
        let c: BTreeMap<String, String> = [("b".to_string(), sha(b"1"))].into();
        assert_eq!(root_of(&a).len(), 64);
        assert_ne!(root_of(&a), root_of(&b));
        assert_ne!(root_of(&a), root_of(&c));
        assert_eq!(root_of(&a), root_of(&a.clone()));
    }
}
