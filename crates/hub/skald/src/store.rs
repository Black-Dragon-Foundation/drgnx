//! What is installed from the signed list (docs/develop/packs.md, "The signed list"):
//! `<config>/extensions.lock.toml` names each extension and the hash of its files, and
//! `<data>/extensions/ID/HASH/` has them. The hub is the only writer. Nothing here starts work or keeps a state: an
//! install is [`place`], the record of it is [`write`].

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::list::{self, List, Ready, Row, Seen};
use crate::manifest::{Grammar, Manifest};
use crate::signature::{self, PublicKey};
use crate::{dir, job, registry};

/// The record's name in the config folder.
pub const FILE: &str = "extensions.lock.toml";
/// The format of the record.
pub const SCHEMA: i64 = 1;
/// The list and its signature, in the list repository.
pub const LIST: &str = "list.toml";
pub const SIGNATURE: &str = "list.toml.sig";
/// The most bytes of a record, a list, or a signature that are read.
const MAX_TEXT: u64 = 1 << 20;
/// The most bytes of a ready parser.
const MAX_LIBRARY: u64 = 64 << 20;

/// The record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    pub schema: i64,
    /// The extensions that the user removed: nothing installs them again without a new yes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    /// What was taken of the signed lists.
    #[serde(default)]
    pub seen: Seen,
    /// The pack lock of an older release as it was at the last comparison ([`crate::adopt`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_lock: Option<String>,
    /// Every version that a list withdrew, as `id version`: a later list does not say it again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withdrawn: Vec<String>,
    #[serde(default, rename = "extension", skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<Entry>,
}

/// One installed extension: the files in `<data>/extensions/ID/HASH/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub version: String,
    /// The hash over all its files: the user's yes is for it.
    pub hash: String,
    pub address: String,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parsers: Vec<Parser>,
    /// File endings of our list that the user gave this extension on its card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endings: Vec<String>,
    /// The version before this one, which stays on the disk: "Go back".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Box<Entry>>,
}

/// A parser that is in place: `<data>/grammars/NAME/COMMIT/`, with the hash of its library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parser {
    pub name: String,
    pub commit: String,
    pub lib_sha256: String,
}

impl Store {
    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.extensions.iter().find(|e| e.id == id)
    }

    /// ENTRY in place of the one with its id.
    /// Installs ENTRY over a version of its id: that one stays as the version to go back to.
    pub fn replace(&mut self, mut entry: Entry) {
        if let Some(mut old) = self.get(&entry.id).cloned() {
            entry.previous = if old.hash == entry.hash {
                old.previous.take()
            } else {
                old.previous = None;
                Some(Box::new(old))
            };
        }
        self.put(entry);
    }

    pub fn put(&mut self, entry: Entry) {
        self.removed.retain(|id| *id != entry.id);
        self.extensions.retain(|e| e.id != entry.id);
        self.extensions.push(entry);
        self.extensions.sort_by(|a, b| a.id.cmp(&b.id));
    }

    /// The extension ID goes, and is remembered as removed.
    pub fn remove(&mut self, id: &str) {
        self.extensions.retain(|e| e.id != id);
        if !self.removed.iter().any(|r| r == id) {
            self.removed.push(id.to_owned());
        }
    }
}

/// The record in the folder CONFIG; no file: an empty one. One of another format is an error and stays as it is.
pub fn read(b: &saman::Blocking, config: &Path) -> villa::Result<Store> {
    let at = config.join(FILE);
    let unread = |why: String| {
        villa::Error::invalid(format!("{} could not be read.", at.display())).with_detail(why)
    };
    let empty = Store {
        schema: SCHEMA,
        ..Store::default()
    };
    if !eitri::fs::exists(b, &at).map_err(|e| unread(e.to_string()))? {
        return Ok(empty);
    }
    let bytes = eitri::fs::read_capped(b, &at, MAX_TEXT).map_err(|e| unread(e.to_string()))?;
    let text = String::from_utf8(bytes).map_err(|e| unread(e.to_string()))?;
    let store: Store = toml::from_str(&text).map_err(|e| unread(e.to_string()))?;
    if store.schema != SCHEMA {
        return Err(unread(format!(
            "it has schema {}: this drgnx reads schema {SCHEMA}",
            store.schema
        )));
    }
    Ok(store)
}

/// STORE written, in one step.
pub fn write(b: &saman::Blocking, config: &Path, store: &Store) -> villa::Result<()> {
    let text = toml::to_string(store).map_err(|e| villa::Error::internal(e.to_string()))?;
    eitri::fs::create_dir_all(b, config)?;
    eitri::fs::write_atomic(b, &config.join(FILE), &text)?;
    Ok(())
}

/// A list that was taken: its signature is good, and it is not older than what drgnx has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taken {
    pub list: List,
    /// What [`Store::seen`] becomes.
    pub seen: Seen,
}

/// Why a list is not taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Untaken {
    /// A file of it could not be read.
    Read(String),
    Signature(signature::Refused),
    List(list::Refused),
}

impl std::fmt::Display for Untaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use list::Refused as L;
        match self {
            Untaken::Read(why) => write!(f, "The list of extensions could not be read: {why}"),
            Untaken::Signature(_) => {
                f.write_str("The signature of the list of extensions is not ours.")
            }
            Untaken::List(L::Format(why)) => write!(f, "The list of extensions is refused: {why}"),
            Untaken::List(L::Old) => {
                f.write_str("This list of extensions is older than the one that drgnx has.")
            }
            Untaken::List(L::Jump) => {
                f.write_str("The number of this list of extensions is too far ahead.")
            }
            Untaken::List(L::Ended) => f.write_str("The key of this list of extensions has ended."),
        }
    }
}

/// The list of the folder FOLDER (of our list repository, or of the release), checked against KEYS and against SEEN.
/// The bytes that are checked are the bytes that are read: the file is opened one time.
pub fn open_list(
    b: &saman::Blocking,
    folder: &Path,
    keys: &[PublicKey],
    seen: Seen,
) -> Result<Taken, Untaken> {
    let get = |name: &str| {
        eitri::fs::read_capped(b, folder.join(name), MAX_TEXT)
            .map_err(|e| Untaken::Read(format!("{name}: {e}")))
    };
    let (bytes, armored) = (get(LIST)?, get(SIGNATURE)?);
    let key = signature::check(&bytes, &armored, keys).map_err(Untaken::Signature)?;
    let list = list::read(&bytes).map_err(Untaken::List)?;
    // the script that signs refuses such a row too; a list can be signed without it
    let foreign = list.rows.iter().find(|row| {
        !keys.get(key).is_some_and(|key| {
            row.addresses()
                .all(|address| signature::our_repository(key, &row.id, address))
        })
    });
    if let Some(row) = foreign {
        let why = format!("the row {:?} names a repository that is not ours", row.id);
        return Err(Untaken::List(list::Refused::Format(why)));
    }
    let seen = list::accept(list.number, key, seen).map_err(Untaken::List)?;
    Ok(Taken { list, seen })
}

/// What the user reads when the files are not those of the hash of their row.
pub const NOT_THE_LIST: &str = "The downloaded files do not match the signed list.";

/// What the user reads when a part of an install fails: WHY is a whole sentence.
fn said(why: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(why.to_string())
}

/// [`said`] for a failure with words of a program or of the system: what did not work, in words for a person, then
/// those words.
fn failed_with(what: &str, detail: impl std::fmt::Display) -> villa::Error {
    let detail = detail.to_string();
    said(format!("{what}: {}.", detail.trim_end_matches('.')))
}

fn disk(e: std::io::Error) -> villa::Error {
    failed_with("The files cannot be written", e)
}

fn job_failed(e: job::JobError) -> villa::Error {
    match e {
        job::JobError::Fetch(why) => failed_with("The download did not work", why),
        job::JobError::Tree(why) => failed_with("A file of the extension cannot be installed", why),
        other => failed_with("The files cannot be written", other),
    }
}

/// Where the files of an extension come from: the network, or a folder on this computer.
pub trait Source {
    /// The hash that the library of GRAMMAR at COMMIT on this computer must have to be taken as it is.
    fn trusted(&self, _grammar: &str, _commit: &str) -> Option<String> {
        None
    }

    /// The repository of ROW into the folder AT, which is not there yet. The answer is the folder of the extension in
    /// it, before [`Row::folder`], and the commit that was read.
    fn repository(
        &self,
        b: &saman::Blocking,
        row: &Row,
        at: &Path,
    ) -> villa::Result<(PathBuf, String)>;
    /// The ready library READY of ROW as a file, under AT.
    fn library(
        &self,
        b: &saman::Blocking,
        row: &Row,
        ready: &Ready,
        at: &Path,
    ) -> villa::Result<PathBuf>;
}

/// What this computer has, before what another source gives: the text of the download when it has the hash of the row,
/// and each parser on the disk that the older install's lock names with its hash. So a removed language comes back
/// with no network.
pub struct Kept<'a> {
    texts: Option<PathBuf>,
    grammars: PathBuf,
    lock: crate::lock::Lock,
    or: &'a dyn Source,
}

impl<'a> Kept<'a> {
    /// TEXTS: the download's texts; DATA and CONFIG: this user's. A lock that does not read names nothing.
    pub fn new(
        b: &saman::Blocking,
        texts: Option<PathBuf>,
        data: &Path,
        config: &Path,
        or: &'a dyn Source,
    ) -> Kept<'a> {
        let lock = eitri::fs::read_capped(b, config.join(crate::lock::FILE), MAX_TEXT)
            .ok()
            .and_then(|bytes| crate::lock::read(&bytes).ok())
            .unwrap_or_default();
        Kept {
            texts,
            grammars: data.join("grammars"),
            lock,
            or,
        }
    }

    /// The download's text of ROW, when it is the one that the list names.
    fn text(&self, b: &saman::Blocking, row: &Row) -> Option<PathBuf> {
        let at = self.texts.as_ref()?.join(&row.id);
        (row.folder.is_none() && job::tree_hash(b, &at).is_ok_and(|hash| hash == row.hash))
            .then_some(at)
    }

    /// Whether all of ROW is on this computer.
    pub fn holds(&self, b: &saman::Blocking, row: &Row) -> bool {
        let Some(manifest) = self
            .text(b, row)
            .and_then(|at| dir::manifest_of(b, &at).ok())
        else {
            return false;
        };
        let ready = platform().and_then(|p| row.ready.get(p));
        own(&manifest).all(|(name, commit)| {
            let listed = ready.and_then(|r| r.iter().find(|r| r.grammar == name));
            on_disk(b, &self.grammars, name, commit).is_some_and(|sha256| {
                listed.is_some_and(|r| r.sha256 == sha256)
                    || self.trusted(name, commit) == Some(sha256)
            })
        })
    }
}

impl Source for Kept<'_> {
    fn trusted(&self, grammar: &str, commit: &str) -> Option<String> {
        self.lock
            .grammars
            .iter()
            .find(|r| r.name == grammar && r.commit == commit)
            .map(|r| r.lib_sha256.clone())
    }

    fn repository(
        &self,
        b: &saman::Blocking,
        row: &Row,
        at: &Path,
    ) -> villa::Result<(PathBuf, String)> {
        match self.text(b, row) {
            Some(text) => Ok((text, row.commit.clone())),
            None => self.or.repository(b, row, at),
        }
    }

    fn library(
        &self,
        b: &saman::Blocking,
        row: &Row,
        ready: &Ready,
        at: &Path,
    ) -> villa::Result<PathBuf> {
        self.or.library(b, row, ready, at)
    }
}

/// The grammars that MANIFEST builds itself, by name and commit.
fn own(manifest: &Manifest) -> impl Iterator<Item = (&str, &str)> {
    manifest
        .grammars
        .iter()
        .filter(|g| g.from_pack.is_none())
        .filter_map(|g| Some((g.name.as_str(), g.commit.as_deref()?)))
}

/// The hash of the library of NAME at COMMIT under GRAMMARS, when there is one.
fn on_disk(b: &saman::Blocking, grammars: &Path, name: &str, commit: &str) -> Option<String> {
    let lib = registry::lib_path(grammars, name, commit);
    let bytes = eitri::fs::read_capped(b, &lib, MAX_LIBRARY).ok()?;
    Some(job::sha256(&bytes))
}

/// A copy of our repositories in one folder ("Install from a folder"): each repository under the last part of its
/// address, and each ready library as `ready/SHA256`. What is read from it must have the hashes of the signed list, as
/// from the network.
pub struct Folder(pub PathBuf);

impl Folder {
    /// Where the list is in FOLDER: in the list repository, or in FOLDER itself.
    pub fn list(b: &saman::Blocking, folder: &Path) -> PathBuf {
        let repo = folder.join(repository_name(list::LIST_ADDRESS));
        if eitri::fs::is_dir(b, &repo) {
            repo
        } else {
            folder.to_path_buf()
        }
    }
}

/// The last part of an address.
fn repository_name(address: &str) -> &str {
    let address = address.trim_end_matches('/');
    let address = address.strip_suffix(".git").unwrap_or(address);
    address.rsplit('/').next().unwrap_or(address)
}

impl Source for Folder {
    fn repository(
        &self,
        b: &saman::Blocking,
        row: &Row,
        _at: &Path,
    ) -> villa::Result<(PathBuf, String)> {
        let name = repository_name(&row.address);
        // any name that a person gave the repository, as long as it is one folder's name
        if matches!(name, "" | "." | "..") || name.contains(['\\', ':']) {
            return Err(said(format!(
                "The address {:?} names no repository.",
                row.address
            )));
        }
        let repo = self.0.join(name);
        if eitri::fs::is_dir(b, &repo) {
            Ok((repo, row.commit.clone()))
        } else {
            Err(said(format!("The folder has no {name}.")))
        }
    }

    fn library(
        &self,
        _b: &saman::Blocking,
        _row: &Row,
        ready: &Ready,
        _at: &Path,
    ) -> villa::Result<PathBuf> {
        if ready.sha256.len() != 64 || !ready.sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(said("The list has a damaged entry."));
        }
        Ok(self.0.join("ready").join(&ready.sha256))
    }
}

/// The repositories from the network, by the sandboxed child of the options: only the row's host is reached.
pub struct Git<'a>(pub &'a job::Options);

impl Source for Git<'_> {
    fn repository(
        &self,
        b: &saman::Blocking,
        row: &Row,
        at: &Path,
    ) -> villa::Result<(PathBuf, String)> {
        let commit =
            job::fetch_tree(b, &row.address, &row.commit, at, self.0).map_err(job_failed)?;
        Ok((at.to_path_buf(), commit))
    }

    fn library(
        &self,
        b: &saman::Blocking,
        row: &Row,
        ready: &Ready,
        at: &Path,
    ) -> villa::Result<PathBuf> {
        let address = ready.address.as_deref().unwrap_or(&row.address);
        job::fetch_tree(b, address, &ready.commit, at, self.0).map_err(job_failed)?;
        // the commit of a ready library has one file
        let mut files = eitri::fs::read_dir(b, at).map_err(disk)?;
        match (files.next(), files.next()) {
            (Some(Ok(file)), None) => Ok(file.path()),
            _ => Err(said(format!(
                "The download of the parser of {:?} is not one file.",
                row.id
            ))),
        }
    }
}

/// The name of this computer's platform in the list; `None`: the list has no ready parsers for it.
pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("macos", "aarch64") => Some("macos-arm64"),
        _ => None,
    }
}

/// The folder of the files of the extension ID with the hash HASH, under DATA.
pub fn folder(data: &Path, id: &str, hash: &str) -> PathBuf {
    data.join("extensions").join(id).join(hash)
}

/// An installed extension as its readers see it: its manifest, and the folder of its files.
#[derive(Debug)]
pub struct Installed {
    pub manifest: Manifest,
    pub folder: PathBuf,
}

/// Every extension of STORE whose folder reads, by id. One that does not is left out, and the log says why.
pub fn installed(b: &saman::Blocking, data: &Path, store: &Store) -> Vec<Installed> {
    store
        .extensions
        .iter()
        .filter_map(|e| {
            let folder = folder(data, &e.id, &e.hash);
            dir::manifest_of(b, &folder)
                .inspect_err(|err| tracing::warn!("extension {}: {}", e.id, err.message))
                .ok()
                .map(|manifest| Installed { manifest, folder })
        })
        .collect()
}

/// What [`place`] put on the disk.
#[derive(Debug)]
pub struct Placed {
    pub entry: Entry,
    /// The grammars that neither the list nor this computer has a ready library for.
    pub unbuilt: Vec<Grammar>,
}

/// The extension of ROW, from SOURCE into its folder under DATA, with its ready parsers. STAGING is a folder of this
/// call alone. Nothing is in place before all files have the hashes of the list; a failure leaves what was there.
pub fn place(
    b: &saman::Blocking,
    data: &Path,
    row: &Row,
    source: &dyn Source,
    staging: &Path,
) -> villa::Result<Placed> {
    crate::operate::discard(b, staging);
    let placed = place_from(b, data, row, source, staging);
    crate::operate::discard(b, staging);
    placed
}

/// The files of an extension as they are at its source, before anything is in place.
#[derive(Debug)]
pub struct Looked {
    pub manifest: Manifest,
    /// The copy of its folder, under the staging folder of the call.
    pub tree: PathBuf,
    pub hash: String,
    /// The commit that was read.
    pub commit: String,
}

/// Fetches the folder of ROW from SOURCE into STAGING and reads it. Nothing else is written, and nothing is run. A
/// ROW with no hash is taken as it is: its address is given by the user, who reads what came before the yes.
pub fn look(
    b: &saman::Blocking,
    row: &Row,
    source: &dyn Source,
    staging: &Path,
) -> villa::Result<Looked> {
    let io = disk;
    eitri::fs::create_dir_all(b, staging).map_err(io)?;
    let (mut from, commit) = source.repository(b, row, &staging.join("repository"))?;
    // no part of the folder is a link that leads out of the repository
    for part in row.folder.iter().flat_map(|f| f.split('/')) {
        from.push(part);
        if !eitri::fs::symlink_metadata(b, &from).map_err(io)?.is_dir() {
            return Err(said(format!("The repository has no folder {part}.")));
        }
    }
    let tree = staging.join("tree");
    job::copy_tree(b, &from, &tree).map_err(job_failed)?;
    // the hash is of the copy: what is checked is what stays
    let hash = job::tree_hash(b, &tree).map_err(job_failed)?;
    if !row.hash.is_empty() && hash != row.hash {
        return Err(said(NOT_THE_LIST));
    }
    let manifest = dir::manifest_of(b, &tree)
        .map_err(|e| failed_with("The description of the extension cannot be read", e.message))?;
    if !row.id.is_empty() && manifest.pack != row.id {
        return Err(said(format!(
            "The downloaded extension is {:?}, not {:?}.",
            manifest.pack, row.id
        )));
    }
    Ok(Looked {
        manifest,
        tree,
        hash,
        commit,
    })
}

fn place_from(
    b: &saman::Blocking,
    data: &Path,
    row: &Row,
    source: &dyn Source,
    staging: &Path,
) -> villa::Result<Placed> {
    let io = disk;
    // what is put in place is exactly what a signed list or the user's yes names
    if row.hash.is_empty() || row.id.is_empty() {
        return Err(said("The list does not name the files of this extension."));
    }
    let Looked {
        manifest,
        tree,
        hash,
        commit,
    } = look(b, row, source, staging)?;
    let (parsers, unbuilt) = libraries(b, data, row, &manifest, source, staging)?;
    let dest = folder(data, &row.id, &hash);
    if job::tree_hash(b, &dest).ok().as_ref() != Some(&hash) {
        crate::operate::discard(b, &dest);
        eitri::fs::create_dir_all(b, data.join("extensions").join(&row.id)).map_err(io)?;
        eitri::fs::rename(b, &tree, &dest).map_err(io)?;
    }
    Ok(Placed {
        entry: Entry {
            id: row.id.clone(),
            version: row.version.clone(),
            hash,
            address: row.address.clone(),
            commit,
            parsers,
            endings: Vec::new(),
            previous: None,
        },
        unbuilt,
    })
}

/// The ready libraries of MANIFEST's grammars into `<data>/grammars`, and the grammars with none.
fn libraries(
    b: &saman::Blocking,
    data: &Path,
    row: &Row,
    manifest: &Manifest,
    source: &dyn Source,
    staging: &Path,
) -> villa::Result<(Vec<Parser>, Vec<Grammar>)> {
    let io = disk;
    let ready = platform()
        .and_then(|p| row.ready.get(p))
        .map_or(&[][..], Vec::as_slice);
    let (mut parsers, mut unbuilt) = (Vec::new(), Vec::new());
    for (n, grammar) in manifest.grammars.iter().enumerate() {
        // a grammar of another pack has its library from that pack
        let Some(commit) = grammar
            .commit
            .as_deref()
            .filter(|_| grammar.from_pack.is_none())
        else {
            continue;
        };
        if !list::plain_id(&grammar.name) || !commit.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(said(format!(
                "The parser {:?} of this extension has no proper name and version.",
                grammar.name
            )));
        }
        let listed = ready.iter().find(|r| r.grammar == grammar.name);
        // the parser that is here already, when the list or the older lock names its bytes
        let here = on_disk(b, &data.join("grammars"), &grammar.name, commit).filter(|sha256| {
            listed.is_some_and(|r| r.sha256 == *sha256)
                || source.trusted(&grammar.name, commit).as_ref() == Some(sha256)
        });
        if let Some(lib_sha256) = here {
            parsers.push(Parser {
                name: grammar.name.clone(),
                commit: commit.to_owned(),
                lib_sha256,
            });
            continue;
        }
        let Some(ready) = listed else {
            unbuilt.push(grammar.clone());
            continue;
        };
        let file = source.library(b, row, ready, &staging.join(format!("ready-{n}")))?;
        if !eitri::fs::symlink_metadata(b, &file).map_err(io)?.is_file() {
            return Err(said(format!(
                "The downloaded parser of {} is not a file.",
                grammar.name
            )));
        }
        // read one time: the bytes with the right hash are the bytes that are written
        let bytes = eitri::fs::read_capped(b, &file, MAX_LIBRARY).map_err(io)?;
        if job::sha256(&bytes) != ready.sha256 {
            return Err(said(format!(
                "The downloaded parser of {} does not match the signed list.",
                grammar.name
            )));
        }
        let lib = registry::lib_path(&data.join("grammars"), &grammar.name, commit);
        let beside = lib.with_extension("new");
        if let Some(parent) = lib.parent() {
            eitri::fs::create_dir_all(b, parent).map_err(io)?;
        }
        eitri::fs::write(b, &beside, &bytes).map_err(io)?;
        eitri::fs::rename(b, &beside, &lib).map_err(io)?;
        parsers.push(Parser {
            name: grammar.name.clone(),
            commit: commit.to_owned(),
            lib_sha256: ready.sha256.clone(),
        });
    }
    Ok((parsers, unbuilt))
}

/// The folder of `<data>/extensions` with the newest signed list that was taken: the hub writes it.
pub const TAKEN: &str = ".list";

/// Removes each folder of `<data>/extensions` and of `<data>/foreign-parsers` that STORE does not name. An open
/// library stays in memory.
pub fn clear(b: &saman::Blocking, data: &Path, store: &Store) {
    crate::foreign::clear(b, data, store);
    let under = |dir: &Path| {
        eitri::fs::read_dir(b, dir)
            .into_iter()
            .flatten()
            .filter_map(|e| Some(e.ok()?.path()))
            .collect::<Vec<_>>()
    };
    for id in under(&data.join("extensions")) {
        let name = id.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        // the hub's own folders have names that no id can have
        if [crate::operate::STAGING, TAKEN].contains(&name) {
            continue;
        }
        match store.get(name) {
            None => crate::operate::discard(b, &id),
            Some(entry) => {
                for hash in under(&id) {
                    let name = hash.file_name().and_then(|n| n.to_str());
                    let kept = entry.previous.as_ref().map(|p| p.hash.as_str());
                    if name != Some(entry.hash.as_str()) && name != kept {
                        crate::operate::discard(b, &hash);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
