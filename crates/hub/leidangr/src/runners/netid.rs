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
use forseti::passkey::{self, TreeFile};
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
    if is_fetch(e)
        && let Some(path) = unpinned(b, e, &found.pack.resolve(&e.name)?, facts)
    {
        return Err(villa::Error::invalid(format!(
            "`{}`: a step runs `{path}`, and neither its `pins` nor its `config` names it: the fetch does not get the \
             file. Add it to `pins`",
            e.name
        )));
    }
    let hash = net_hash(b, &found.pack, &e.name, &given(e, facts)).unwrap_or_default();
    Ok((hosts, hash, found.base_net.get(&e.name).cloned()))
}

/// The programs that run a file which their arguments name. A version at the end of the word does not count (`python3.13`).
const INTERPRETERS: [&str; 19] = [
    "sh", "bash", "dash", "zsh", "ksh", "fish", "busybox", "python", "pypy", "node", "deno", "bun",
    "ruby", "perl", "lua", "luajit", "php", "Rscript", "pwsh",
];

fn interprets(word: &str) -> bool {
    let name = word.rsplit('/').next().unwrap_or(word);
    INTERPRETERS.contains(&name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'))
}

/// The keys of an entry that hold commands.
const COMMANDS: [&str; 5] = ["steps", "run", "build", vordr::PREPARE, "units"];

/// The links that a script's path is followed through, and the git mode of one.
const LINKS: usize = 8;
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
    b: &saman::Blocking,
    e: &Entry,
    canon: &Canon,
    files: &dyn Files,
) -> BTreeMap<String, String> {
    let tree = Tree::new(b, canon, files);
    let gets = |p: &str| !is_fetch(e) || inputs_match(&e.pins, p) || inputs_match(&e.config, p);
    let mut out = BTreeMap::new();
    for (path, _) in tree.named(canon) {
        if gets(&path) {
            tree.add(&path, &mut out);
        }
    }
    if is_fetch(e) {
        let literal = |p: &str| e.pins.iter().any(|g| g == p);
        for f in files.files() {
            if inputs_match(&e.pins, &f.path)
                && (tree.executable(&f.path) || literal(&f.path) && tree.is_script(&f.path))
            {
                tree.add(&f.path, &mut out);
            }
        }
    }
    out
}

/// The file of the frozen tree that a step of the fetch E (resolved: CANON) runs as its program, or as the operand of an
/// interpreter, and that the fetch does not get.
fn unpinned(b: &saman::Blocking, e: &Entry, canon: &Canon, facts: &TreeFacts) -> Option<String> {
    let whole = Given {
        files: Cow::Borrowed(facts.files),
        of_base: BTreeSet::new(),
        facts,
    };
    let tree = Tree::new(b, canon, &whole);
    let gets = |p: &str| inputs_match(&e.pins, p) || inputs_match(&e.config, p);
    let mut ran = tree.named(canon).into_iter();
    ran.find(|(path, run)| *run && !gets(path))
        .map(|(path, _)| path)
}

/// What ends a command in the text of a shell, and what parts its words.
const ENDS: [char; 7] = [';', '&', '|', '(', ')', '`', '\n'];
const GAPS: [char; 9] = [' ', '\t', '\r', '"', '\'', '<', '>', '=', '$'];

/// Where a reader of a command's words is.
#[derive(Clone, Copy)]
struct At {
    /// The next word is the command's program.
    start: bool,
    /// The next file of the tree is what an interpreter runs.
    operand: bool,
    /// What asks for that file is the `.` or the `source` of a shell, and only options stand after it.
    sourced: bool,
    /// Inside the text of a shell.
    text: bool,
}

/// One tree as the commands of an entry name its files.
struct Tree<'a> {
    b: &'a saman::Blocking,
    files: &'a dyn Files,
    by_path: BTreeMap<&'a str, &'a TreeFile>,
    /// The folder that the commands run in, from the tree's top.
    dir: &'a str,
}

impl<'a> Tree<'a> {
    fn new(b: &'a saman::Blocking, canon: &'a Canon, files: &'a dyn Files) -> Tree<'a> {
        let dir = match canon.get("dir") {
            Some(Canon::Str(d)) => d.as_str(),
            _ => "",
        };
        let by_path = files.files().iter().map(|f| (f.path.as_str(), f)).collect();
        Tree {
            b,
            files,
            by_path,
            dir,
        }
    }

    /// The file of the tree that WORD names: from `{src}`, from the commands' folder, or from the top.
    fn file(&self, word: &str) -> Option<String> {
        let from = |dir: &str, word: &str| {
            joined(dir, word).filter(|p| self.by_path.contains_key(p.as_str()))
        };
        match word.strip_prefix("{src}/") {
            Some(rest) => from("", rest),
            None => from(self.dir, word).or_else(|| from("", word)),
        }
    }

    /// PATH and what it leads to through links, the last one at the end.
    fn chain(&self, path: &str) -> Vec<&'a TreeFile> {
        let mut out: Vec<&TreeFile> = self.by_path.get(path).copied().into_iter().collect();
        while let Some(last) = out.last().copied().filter(|f| f.mode == Some(LINK))
            && out.len() <= LINKS
            && let Some(to) = self.files.text(self.b, &last.path)
            && let Some(next) = joined(folder(&last.path), &to)
            && let Some(f) = self.by_path.get(next.as_str())
        {
            out.push(f);
        }
        out
    }

    fn executable(&self, path: &str) -> bool {
        let last = self.chain(path).last().and_then(|f| f.mode);
        last.is_some_and(|m| m != LINK && m & 0o100 != 0)
    }

    fn is_script(&self, path: &str) -> bool {
        self.executable(path)
            || self.chain(path).last().is_some_and(|f| {
                let text = self.files.text(self.b, &f.path);
                text.is_none_or(|t| t.starts_with("#!"))
            })
    }

    fn add(&self, path: &str, out: &mut BTreeMap<String, String>) {
        for f in self.chain(path) {
            out.insert(f.path.clone(), f.blob.clone());
        }
    }

    /// The scripts that the commands of CANON name; true with one that a command certainly runs: its own program, or the operand
    /// of an interpreter, and not in the text of a shell (where a `cd` can stand before it).
    fn named(&self, canon: &Canon) -> Vec<(String, bool)> {
        let mut commands = vec![];
        for key in COMMANDS {
            if let Some(c) = canon.get(key) {
                argvs(c, &mut commands);
            }
        }
        let mut out = vec![];
        for argv in commands {
            let mut at = At {
                start: true,
                operand: false,
                sourced: false,
                text: false,
            };
            for word in argv {
                if self.file(word).is_some() || !word.contains(ENDS) && !word.contains(GAPS) {
                    self.word(word, &mut at, &mut out);
                    continue;
                }
                for command in word.split(ENDS) {
                    let mut inner = At {
                        start: true,
                        operand: false,
                        sourced: false,
                        text: true,
                    };
                    for w in command.split(GAPS).filter(|w| !w.is_empty()) {
                        self.word(w, &mut inner, &mut out);
                    }
                }
                at.start = false;
                // an option with a value (`--rcfile=x`) stands before what the interpreter runs
                at.operand &= word.starts_with('-');
            }
        }
        out
    }

    /// One WORD of a command, read AT its place: a script goes to OUT.
    fn word(&self, word: &str, at: &mut At, out: &mut Vec<(String, bool)>) {
        let start = std::mem::replace(&mut at.start, false);
        if at.operand && word.starts_with('-') {
            at.operand = if at.sourced {
                // the two that a shell's `.` takes (the folder of `-p` may be a part of the word); before any other option
                // the `.` is a folder (`find . -name x`)
                word == "--" || word.starts_with("-p")
            } else {
                // after `-c` stands a text, not a file
                word.starts_with("--") || !word.ends_with('c')
            };
        } else if let Some(path) = self.file(word) {
            if at.operand || self.is_script(&path) {
                out.push((path, !at.text && (start || at.operand)));
            }
            at.operand = false;
        } else if interprets(word) {
            at.operand = true;
            at.sourced = false;
        } else if at.text && matches!(word, "." | "source") {
            // the folder that stands after an interpreter's options leaves it what it runs
            at.sourced |= !at.operand;
            at.operand = true;
        } else {
            // a word that no file of the tree has (`$LIB`) may be what the `.` read: an option after it proves no folder
            at.sourced = false;
        }
    }
}

/// The commands in C: each list of words.
fn argvs<'a>(c: &'a Canon, out: &mut Vec<Vec<&'a str>>) {
    match c {
        Canon::List(l) => {
            let words: Vec<&str> = l
                .iter()
                .filter_map(|x| match x {
                    Canon::Str(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            if !words.is_empty() {
                out.push(words);
            }
            l.iter().for_each(|x| argvs(x, out));
        }
        Canon::Plist(kv) => kv.iter().for_each(|(_, x)| argvs(x, out)),
        _ => {}
    }
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// PATH from the folder DIR, both in the tree, with no `.` and no `..`; none for a path out of the tree.
fn joined(dir: &str, path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = vec![];
    for p in dir.split('/').chain(path.split('/')) {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// PATH with the bytes that part an identity written as `%HH`.
fn escaped(path: &str) -> String {
    path.replace('%', "%25")
        .replace('+', "%2B")
        .replace('=', "%3D")
}

/// The entry's own hash in the identity ID, and its scripts as `(path, PATH=BLOB)`.
fn parts(id: &str) -> (&str, Vec<(String, &str)>) {
    let mut words = id.split('+');
    let entry = words.next().unwrap_or_default();
    let path = |w: &str| {
        let p = w.split_once('=').map_or(w, |(p, _)| p);
        p.replace("%3D", "=")
            .replace("%2B", "+")
            .replace("%25", "%")
    };
    (entry, words.map(|w| (path(w), w)).collect())
}

/// The longest entry that `jobs/allow` takes (`AllowParams::value`).
const VALUE_MAX: usize = 256;
/// The hex digits of a mark ([`value`]).
pub const MARK: usize = 8;

fn mark(part: &str) -> String {
    passkey::entry_hash(part)[..MARK].to_string()
}

/// The `net` entry that lets the entry NAME of the identity ID run: `NAME@HASH`. With scripts, HASH is the SHA-256 of the
/// whole identity, and `+MARK` follows for the entry itself and for each script. The hash alone decides; the marks say
/// which part is another one the next time ([`says`]). The scripts' marks are left out when the entry would be too long.
pub fn value(name: &str, id: &str) -> String {
    let (entry, scripts) = parts(id);
    if scripts.is_empty() {
        return format!("{name}@{id}");
    }
    let head = format!("{name}@{}+{}", passkey::entry_hash(id), mark(entry));
    let marks: String = scripts
        .iter()
        .map(|(_, part)| format!("+{}", mark(part)))
        .collect();
    if head.len() + marks.len() > VALUE_MAX {
        return head;
    }
    head + &marks
}

/// What is new in the identity ID, in words that follow "its entry `NAME` ", against the user's LAST permission of that name, or
/// else against BASE, the base's identity.
pub fn says(id: &str, base: Option<&str>, last: Option<&str>) -> String {
    let (entry, scripts) = parts(id);
    let of_base = base.map(|b| value("", b));
    let (old, whose) = match last {
        Some(l) => (Some(l), "what you allowed last"),
        None => (of_base.as_deref(), "the base's"),
    };
    let mut marks = old
        .and_then(|v| v.split_once('@'))
        .map(|(_, h)| h.split('+').collect::<Vec<_>>())
        .unwrap_or_default();
    let hash = (!marks.is_empty()).then(|| marks.remove(0));
    let same = match marks.first() {
        Some(m) => *m == mark(entry),
        None => hash == Some(entry),
    };
    let new: Vec<String> = scripts
        .iter()
        .filter(|(_, part)| !marks.iter().skip(1).any(|m| *m == mark(part)))
        .map(|(path, _)| format!("`{path}`"))
        .collect();
    let runs = match &new[..] {
        [] => None,
        [one] => Some(format!(
            "the script {one}, which is new or changed from {whose}"
        )),
        all => Some(format!(
            "the scripts {}, which are new or changed from {whose}",
            all.join(", ")
        )),
    };
    match (same, runs) {
        (true, Some(runs)) => format!("runs {runs}"),
        (true, None) => format!("runs other scripts than {whose}"),
        (false, None) => format!("is new or changed from {whose}"),
        (false, Some(runs)) => format!("is new or changed from {whose}, and it runs {runs}"),
    }
}

#[cfg(test)]
mod tests;
