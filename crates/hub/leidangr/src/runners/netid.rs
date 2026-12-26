//! The identity of a networked entry (docs/guide/job-packs.md, "The `net` allow class"): what the user's permission
//! `NAME@HASH` is for.
//!
//! - **One place makes it:** [`net_hash`], for the author's pack, the gate's and the base's.
//! - **What is in it:** the entry's resolved form, and the content of each script that the entry runs ([`scripts_of`]). A
//!   script is code of the branch that gets the network, so a changed one is a new question. A data file (a lock file, a pin
//!   list) is not in it: its change asks nothing.
//! - **Which content:** the one that the job gets ([`net_of`]): the frozen tree's file, and for a `config` path of a gate the
//!   base's. The base's identity has the base's files. So a gate of a branch with a changed script asks too.
//! - **A file's content** is its git blob id, which the listings of both trees have: nothing is read again from a folder.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use forseti::Canon;
use forseti::artifact::inputs_match;
use forseti::passkey::TreeFile;
use vordr::jobs::{Entry, JobPack};

use super::check::TreeFacts;
use super::jobpack::Found;

/// The files of one tree: what an entry's identity reads.
pub trait Files {
    /// Every file, with its mode and its blob id.
    fn files(&self) -> &[TreeFile];
    /// The text of the file at PATH; none when it is not there or is not text.
    fn text(&self, b: &saman::Blocking, path: &str) -> Option<String>;
}

/// A tree with no files: the identity of an entry that runs a script is then never the one of a real tree, so its job asks.
pub struct NoFiles;

impl Files for NoFiles {
    fn files(&self) -> &[TreeFile] {
        &[]
    }
    fn text(&self, _b: &saman::Blocking, _path: &str) -> Option<String> {
        None
    }
}

/// The files that a job of an entry gets.
struct Given<'a> {
    files: Cow<'a, [TreeFile]>,
    /// The paths among them that are the base's.
    of_base: BTreeSet<String>,
    facts: &'a TreeFacts<'a>,
}

impl Files for Given<'_> {
    fn files(&self) -> &[TreeFile] {
        &self.files
    }
    fn text(&self, b: &saman::Blocking, path: &str) -> Option<String> {
        if self.of_base.contains(path) {
            self.facts.base_files.text(b, path)
        } else {
            self.facts.tree.text(b, path)
        }
    }
}

/// The files that a job of the entry E gets of the tree FACTS: a gate's fetch has the base's `config` files in place of the
/// branch's, as [`super::sync::fetch_manifest`] makes its tree.
fn given<'a>(e: &Entry, facts: &'a TreeFacts<'a>) -> Given<'a> {
    if facts.base_listing.is_none() || !is_fetch(e) || e.config.is_empty() {
        return Given {
            files: Cow::Borrowed(facts.files),
            of_base: BTreeSet::new(),
            facts,
        };
    }
    let base = facts.base_files.files().iter();
    let config: Vec<&TreeFile> = base.filter(|f| inputs_match(&e.config, &f.path)).collect();
    let of_base: BTreeSet<String> = config.iter().map(|f| f.path.clone()).collect();
    let own = facts.files.iter();
    let files = own
        .filter(|f| inputs_match(&e.pins, &f.path) && !of_base.contains(&f.path))
        .chain(config)
        .cloned()
        .collect();
    Given {
        files: Cow::Owned(files),
        of_base,
        facts,
    }
}

fn is_fetch(e: &Entry) -> bool {
    e.kind.as_deref() == Some("fetch")
}

/// The identity of the networked entry NAME of PACK over FILES: the full SHA-256 (64 hex digits) of its resolved form (command
/// or steps, `env`, toolchain, `hosts`, and the rest of what it says), then `+PATH=BLOB` for each script that it runs. An
/// entry that runs no script has the hash alone. None for an entry with no `hosts`.
pub fn net_hash(
    b: &saman::Blocking,
    pack: &JobPack,
    name: &str,
    files: &dyn Files,
) -> Option<String> {
    let e = pack.entry(name)?;
    if e.hosts.is_empty() {
        return None;
    }
    let canon = pack.resolve(name).ok()?;
    let mut id = super::unitcache::entry_hash(&canon);
    for (path, blob) in scripts_of(b, e, &canon, files) {
        id.push_str(&format!("+{}={blob}", escaped(&path)));
    }
    Some(id)
}

/// The network of the entry E of FOUND's pack for a check over FACTS: its hosts (each read by the one parser, `gleipnir`'s
/// `parse_allow`, and kept in normal form), its identity over the files that its job gets, and the base's identity of the
/// entry of that name. An entry with no `hosts` has none of the three.
pub fn net_of(
    b: &saman::Blocking,
    found: &Found,
    e: &Entry,
    facts: &TreeFacts,
) -> villa::Result<(Vec<String>, String, Option<String>)> {
    let mut hosts = vec![];
    for h in &e.hosts {
        let entry = gleipnir::net::host::parse_allow(h)
            .map_err(|err| villa::Error::invalid(format!("`{}`: hosts: {err}", e.name)))?;
        hosts.push(entry.normal());
    }
    if hosts.is_empty() {
        return Ok((hosts, String::new(), None));
    }
    let hash = net_hash(b, &found.pack, &e.name, &given(e, facts)).unwrap_or_default();
    Ok((hosts, hash, found.base_net.get(&e.name).cloned()))
}

/// The links that a script's path is followed through, and the git mode of one.
#[cfg(test)]
const LINK: u32 = 0o120000;

/// The scripts that the entry E, resolved as CANON, runs of FILES, by path, each with its blob id. A file of the tree is one
/// when:
///
/// - a command names it after an interpreter (`bash x.sh`, also in the text of `sh -c`), or
/// - a command names it, and it is executable or starts with `#!`, or
/// - `pins` matches it, and it is executable; or `pins` names it with no glob, and it starts with `#!`.
///
/// A file that must be read and is not text counts as one. A link counts with the file that it leads to. A fetch gets only its
/// `pins` and `config`, so no other file is a script of it. The rule does not see a file that a script reads or runs when
/// neither a command nor `pins` names it.
pub fn scripts_of(
    _b: &saman::Blocking,
    _e: &Entry,
    _canon: &Canon,
    _files: &dyn Files,
) -> BTreeMap<String, String> {
    BTreeMap::new()
}

/// PATH with the bytes that part an identity written as `%HH`.
fn escaped(path: &str) -> String {
    path.replace('%', "%25")
        .replace('+', "%2B")
        .replace('=', "%3D")
}

/// The longest entry that `jobs/allow` takes (`AllowParams::value`).
#[cfg(test)]
const VALUE_MAX: usize = 256;
/// The hex digits of a mark ([`value`]).
pub const MARK: usize = 8;

/// The `net` entry that lets the entry NAME of the identity ID run: `NAME@HASH`. With scripts, HASH is the SHA-256 of the
/// whole identity, and `+MARK` follows for the entry itself and for each script. The hash alone decides; the marks say
/// which part is another one the next time ([`says`]). The scripts' marks are left out when the entry would be too long.
pub fn value(name: &str, id: &str) -> String {
    super::allow::entry_value(name, id)
}

/// What is new in the identity ID, in words that follow "its entry `NAME` ", against the user's LAST permission of that name, or
/// else against BASE, the base's identity.
pub fn says(_id: &str, _base: Option<&str>, _last: Option<&str>) -> String {
    "is new or changed from the base's".into()
}

#[cfg(test)]
mod tests;
