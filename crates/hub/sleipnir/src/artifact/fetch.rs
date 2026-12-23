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

use forseti::ArtifactKey;
use forseti::artifact::Variant;

use super::store::{PartDir, Store};
use crate::sync::register::Register;

/// The record's file in a committed fetch.
pub const RECORD: &str = "fetch.json";

/// What a fetch made: the key, its files (`path` to SHA-256 hex), the hosts its proxy connected to, the bytes and the
/// root: the SHA-256 (hex) over the sorted `path sha256` lines, one a line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRecord {
    pub key: String,
    /// The pack's name for the entry (`deps-cargo`): a later fetch of the same name finds this folder as its `{prev}`
    /// ([`newest`]). Empty in a record written before the name was kept: such a folder is nobody's earlier folder.
    #[serde(default)]
    pub name: String,
    /// When it was committed, epoch seconds: the newest earlier folder is the one with the largest.
    #[serde(default)]
    pub made: u64,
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
            name: String::new(),
            made: 0,
            root: root_of(&inputs),
            inputs,
            hosts_opened,
            bytes,
        }
    }
}

/// Which fetch a build makes: its key and the pack's name for the entry.
#[derive(Clone, Copy, Debug)]
pub struct FetchOf<'a> {
    pub key: &'a str,
    pub name: &'a str,
}

/// Ends a fetch's build: PASSED (the job's verdict) writes the record of what the part holds (OF: its key and entry
/// name; HOSTS: what the proxy connected to; made at NOW) and commits PART into REG at NOW, returning its folder; a job
/// that did not pass drops the part.
pub fn finish(
    b: &saman::Blocking,
    part: PartDir,
    passed: bool,
    of: FetchOf<'_>,
    hosts: &[String],
    reg: &mut Register,
    now: u64,
) -> villa::Result<Option<PathBuf>> {
    if !passed {
        part.abandon(b);
        return Ok(None);
    }
    if let Err(e) = write_record(b, part.path(), of, hosts, now) {
        part.abandon(b);
        return Err(e);
    }
    part.commit(b, reg, now).map(Some)
}

/// The record of the fetch OF, made at NOW, written into the part folder PART.
fn write_record(
    b: &saman::Blocking,
    part: &Path,
    of: FetchOf<'_>,
    hosts: &[String],
    now: u64,
) -> villa::Result<()> {
    let (inputs, bytes) = inputs_of(b, part)?;
    let rec = FetchRecord {
        name: of.name.to_string(),
        made: now,
        ..FetchRecord::new(of.key, inputs, hosts.to_vec(), bytes)
    };
    let text =
        serde_json::to_vec_pretty(&rec).map_err(|e| villa::Error::internal(e.to_string()))?;
    super::blobs::keeping_time(b, part, || {
        eitri::fs::write(b, part.join(RECORD), text)
            .map_err(|e| villa::Error::io(format!("{RECORD}: {e}")))
    })
}

/// The folder of the newest committed fetch of PROJECT, VARIANT and the entry NAME in STORE whose key is not NOT_KEY:
/// the earlier folder a new fetch of NAME starts from (`{prev}`). Read from the records in the store at each call.
pub fn newest(
    b: &saman::Blocking,
    store: &Store,
    project: &str,
    variant: Variant,
    name: &str,
    not_key: &ArtifactKey,
) -> Option<PathBuf> {
    let prefix = Store::name(project, variant, "fetch", &ArtifactKey(String::new()));
    let dir = store.dir();
    let mut best: Option<(u64, PathBuf)> = None;
    for e in eitri::fs::read_dir(b, &dir).ok()?.flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let Some(key) = file.strip_prefix(&prefix) else {
            continue;
        };
        if key == not_key.0 {
            continue;
        }
        // the committed folder of that key (a name that is no key, or a part, is none)
        let Some(at) = store.path(b, project, variant, "fetch", &ArtifactKey(key.to_string()))
        else {
            continue;
        };
        // a record that does not read is nobody's earlier folder
        let Some(rec) = eitri::fs::read_to_string(b, at.join(RECORD))
            .ok()
            .and_then(|t| serde_json::from_str::<FetchRecord>(&t).ok())
        else {
            continue;
        };
        if rec.name == name && best.as_ref().is_none_or(|(m, _)| rec.made > *m) {
            best = Some((rec.made, at));
        }
    }
    best.map(|(_, at)| at)
}

/// A copy of the folder FROM at TO (which must not exist) made of hard links: no byte is copied, and a removal of FROM
/// takes nothing from TO. With no FROM, TO is an empty folder.
pub fn link_copy(b: &saman::Blocking, from: Option<&Path>, to: &Path) -> villa::Result<()> {
    let io = |p: &Path, e: std::io::Error| villa::Error::io(format!("{}: {e}", p.display()));
    eitri::fs::create_dir(b, to).map_err(|e| io(to, e))?;
    let Some(from) = from else {
        return Ok(());
    };
    for e in eitri::fs::read_dir(b, from).map_err(|e| io(from, e))? {
        let e = e.map_err(|e| io(from, e))?;
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let kind = eitri::fs::symlink_metadata(b, &src).map_err(|e| io(&src, e))?;
        if kind.is_dir() {
            link_copy(b, Some(&src), &dst)?;
        } else if kind.is_symlink() {
            let target = eitri::fs::read_link(b, &src).map_err(|e| io(&src, e))?;
            eitri::fs::symlink(b, target, &dst).map_err(|e| io(&dst, e))?;
        } else if kind.is_file() {
            eitri::fs::hard_link(b, &src, &dst).map_err(|e| io(&dst, e))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// [D] tmpfs root: the record that the runner writes beside a fetch's files leaves the root folder with the time the
    /// job gave it.
    #[test]
    fn the_record_of_a_fetch_keeps_the_root_folders_time() {
        use std::os::unix::fs::MetadataExt;
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let key = ArtifactKey("c".repeat(64));
            let part = Store::at(t.path())
                .begin(b, "p", Variant::Any, "fetch", &key)
                .unwrap()
                .part()
                .unwrap();
            eitri::fs::write(b, part.path().join("Cargo.lock"), b"lock").unwrap();
            eitri::fs::open(b, part.path())
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
                .unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let of = FetchOf {
                key: &key.0,
                name: "deps-cargo",
            };
            let at = finish(b, part, true, of, &[], &mut reg, 5)
                .unwrap()
                .expect("committed");
            assert!(eitri::fs::present(b, at.join(RECORD)));
            let root = eitri::fs::symlink_metadata(b, &at).unwrap();
            assert_eq!(root.mtime(), 0, "the root's time");
        })
        .unwrap();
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
            let of = FetchOf {
                key: &key.0,
                name: "deps-cargo",
            };
            let at = finish(b, part, true, of, &hosts, &mut reg, 5)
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
                finish(
                    b,
                    part,
                    false,
                    FetchOf { key: &k2.0, ..of },
                    &[],
                    &mut reg,
                    6
                )
                .unwrap(),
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

    /// The cargo preset's fetch step (the shell text of its `[fetch]` `steps`), as the runner hands it to `sh -c`.
    fn cargo_fetch_script() -> String {
        let preset = include_str!("../../../vordr/presets/cargo.toml");
        let fetch = &preset[preset.find("\n[fetch]\n").expect("a [fetch] table")..];
        let line = fetch
            .lines()
            .find(|l| l.starts_with("steps = "))
            .expect("the fetch's steps");
        let (a, z) = (line.find('\'').unwrap(), line.rfind('\'').unwrap());
        line[a + 1..z].to_string()
    }

    fn sh(b: &saman::Blocking, args: &[&str]) -> (bool, String) {
        let out = crate::tool::limited(
            b,
            Path::new("/bin/sh"),
            args,
            &[],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    /// Every file under DIR with its bytes, by path.
    fn tree(b: &saman::Blocking, dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let (ok, list) = sh(
            b,
            &[
                "-c",
                "cd \"$0\" && find . -type f | sort",
                &dir.display().to_string(),
            ],
        );
        assert!(ok);
        list.lines()
            .map(|p| (p.to_string(), eitri::fs::read(b, dir.join(p)).unwrap()))
            .collect()
    }

    /// [D] tmpfs root (incremental deps-cargo): the cargo preset's fetch step keeps each vendored crate of the earlier
    /// folder (`{prev}`, its second argument) whose `.cargo-checksum.json` is the one this crate file gives, unpacks the
    /// others, and says how many of each; a crate whose file changed is unpacked again; with an empty earlier folder it
    /// unpacks all. The folder it makes is the same, file by file, as a fetch with no earlier folder.
    #[test]
    fn the_cargo_fetch_step_keeps_unchanged_crates_of_the_earlier_folder() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let script = cargo_fetch_script();
            // OUT/crates/NAME.crate for each (name, lib.rs text)
            let crates = |out: &Path, set: &[(&str, &str)]| {
                for (n, text) in set {
                    let s = t.path().join("src").join(n);
                    eitri::fs::create_dir_all(b, s.join("src")).unwrap();
                    eitri::fs::write(b, s.join("src/lib.rs"), text.as_bytes()).unwrap();
                    eitri::fs::create_dir_all(b, out.join("crates")).unwrap();
                    let (ok, _) = sh(
                        b,
                        &[
                            "-c",
                            // the same files give the same bytes, as a registry's crate file does
                            "tar --sort=name --mtime=@0 --owner=0 --group=0 -cf - -C \"$2\" \"$1\" | gzip -n > \"$0/crates/$1.crate\"",
                            &out.display().to_string(),
                            n,
                            &t.path().join("src").display().to_string(),
                        ],
                    );
                    assert!(ok, "{n}");
                }
            };
            let fetch = |out: &Path, prev: &Path| {
                let (ok, said) = sh(
                    b,
                    &["-c", &script, &out.display().to_string(), &prev.display().to_string()],
                );
                assert!(ok, "{said}");
                said
            };
            let empty = t.path().join("empty");
            eitri::fs::create_dir_all(b, &empty).unwrap();
            let one = t.path().join("one");
            crates(&one, &[("a-1.0.0", "pub fn a() {}"), ("b-1.0.0", "pub fn b() {}")]);
            assert!(fetch(&one, &empty).contains("vendor: 0 kept, 2 unpacked"));
            let two = t.path().join("two");
            let set = [
                ("a-1.0.0", "pub fn a() {}"),
                ("b-1.0.0", "pub fn b() { 2 }"),
                ("c-1.0.0", "pub fn c() {}"),
            ];
            crates(&two, &set);
            // b's file changed: unpacked again, with a; c is new
            let said = fetch(&two, &one);
            assert!(said.contains("vendor: 1 kept, 2 unpacked"), "{said}");
            let fresh = t.path().join("fresh");
            crates(&fresh, &set);
            fetch(&fresh, &empty);
            assert_eq!(tree(b, &two), tree(b, &fresh));
        })
        .unwrap();
    }

    /// [D] tmpfs root (incremental deps-cargo): the earlier folder of a fetch is the newest committed fetch of the same
    /// project, variant and entry name whose key is not the one being built, read from the records in the store; another
    /// name, another project or none committed is no earlier folder.
    #[test]
    fn the_newest_earlier_fetch_of_the_same_entry_is_found_in_the_store() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let store = Store::at(t.path());
            let mut reg = Register::open(b, t.path()).unwrap();
            let mut commit = |project: &str, name: &str, c: char, now: u64| {
                let key = ArtifactKey(c.to_string().repeat(64));
                let part = store
                    .begin(b, project, Variant::Any, "fetch", &key)
                    .unwrap()
                    .part()
                    .unwrap();
                eitri::fs::write(b, part.path().join("f"), name.as_bytes()).unwrap();
                finish(
                    b,
                    part,
                    true,
                    FetchOf { key: &key.0, name },
                    &[],
                    &mut reg,
                    now,
                )
                .unwrap()
                .unwrap()
            };
            let a = commit("p", "deps-cargo", 'a', 5);
            let bb = commit("p", "deps-cargo", 'b', 7);
            commit("p", "other", 'c', 9);
            commit("q", "deps-cargo", 'e', 11);
            let rec: FetchRecord =
                serde_json::from_str(&eitri::fs::read_to_string(b, bb.join(RECORD)).unwrap())
                    .unwrap();
            assert_eq!((rec.name.as_str(), rec.made), ("deps-cargo", 7));
            let d = ArtifactKey("d".repeat(64));
            let key_b = ArtifactKey("b".repeat(64));
            assert_eq!(
                newest(b, &store, "p", Variant::Any, "deps-cargo", &d),
                Some(bb)
            );
            // the key being built is never its own earlier folder
            assert_eq!(
                newest(b, &store, "p", Variant::Any, "deps-cargo", &key_b),
                Some(a)
            );
            assert_eq!(newest(b, &store, "p", Variant::Any, "none", &d), None);
            assert_eq!(newest(b, &store, "r", Variant::Any, "deps-cargo", &d), None);
        })
        .unwrap();
    }
}
