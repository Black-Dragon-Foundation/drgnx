//! What is done on the disk to a pack: the source of a pack of another person comes into a staging folder and is read
//! ([`offer`]), the tree that the user said yes to is built into its version folder ([`build`]), and what no record names
//! goes ([`clear`]). The hub's owner of the states calls these; nothing here keeps a state.
//!
//! ```text
//! <data>/packs/.staging/op-N/     a source on its way, the pack's name not read yet
//! <data>/packs/.staging/NAME/     a source that waits for the user's yes, or that is built
//! <data>/packs/NAME/TREE/         one version
//! <data>/packs/NAME/source.toml   the record that names it
//! ```

use std::path::{Path, PathBuf};

use crate::builtin;
use crate::check::{Claims, Source};
use crate::installed::{self, Built, Origin, Record};
use crate::job::{self, Options, Query, Unit};
use crate::lock::Lock;
use crate::state::State;

/// The folder of the sources on their way, under `<data>/packs`.
pub const STAGING: &str = ".staging";

/// The version that an installed shipped pack has in [`State::Installed`]: its pins are this binary's.
pub const SHIPPED: &str = "shipped";

/// The query files of a pack that are tried against its libraries, when the pack has them.
const QUERIES: [&str; 2] = [HIGHLIGHTS, "queries/edits.scm"];
const HIGHLIGHTS: &str = "queries/highlights.scm";

/// The most of a query file that is read.
const MAX_QUERY: u64 = 1 << 20;

/// Where the user says a pack is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    Folder(PathBuf),
    /// A git repository, at a commit, or at its head as it is now.
    Git {
        address: String,
        commit: Option<String>,
    },
}

/// A language server that a pack's source names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedServer {
    pub command: String,
    /// The pack's own word on what the server runs of the project.
    pub project_code: Option<String>,
}

/// A pack's source that was read: what the user is asked about.
#[derive(Clone, Debug)]
pub struct Offer {
    pub name: String,
    /// The tree hash of the staged source.
    pub tree: String,
    pub origin: Origin,
    /// The grammars that would be fetched and compiled.
    pub units: Vec<Unit>,
    /// The language servers that the pack names: each command, and what the pack says it runs of the project. A yes to
    /// the pack starts none of them.
    pub servers: Vec<NamedServer>,
    /// The staged source.
    pub dir: PathBuf,
}

impl Offer {
    /// What a yes lets happen, a line each.
    pub fn rights(&self) -> Vec<String> {
        let grammars = self.units.iter().map(|u| {
            format!(
                "fetches the grammar {} from {} at {} and compiles it",
                u.name, u.repo, u.commit
            )
        });
        let servers = self.servers.iter().map(|s| {
            format!(
                "names the language server {}; what it can run of the project, as the pack says it (not checked): {}",
                s.command,
                s.project_code.as_deref().unwrap_or("the pack does not say")
            )
        });
        grammars.chain(servers).collect()
    }
}

/// Why a build failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildError {
    /// The staged source is not the tree that the user said yes to.
    Changed,
    Failed(String),
}

fn failed(e: impl std::fmt::Display) -> BuildError {
    BuildError::Failed(e.to_string())
}

/// Removes the folder DIR when it is there.
pub fn discard(b: &saman::Blocking, dir: &Path) {
    if eitri::fs::present(b, dir)
        && let Err(e) = eitri::fs::remove_dir_all(b, dir)
    {
        tracing::warn!("{} stays: {e}", dir.display());
    }
}

/// The pack at WANTED, brought into the folder AT (which goes first) and checked. A repository is fetched by the sandboxed
/// child of OPTS; a folder is copied, and what is built is the copy. A failure leaves no folder AT.
pub fn offer(
    b: &saman::Blocking,
    at: &Path,
    wanted: &Wanted,
    opts: &Options,
) -> villa::Result<Offer> {
    discard(b, at);
    let offered = read_source(b, at, wanted, opts).map_err(villa::Error::invalid);
    if offered.is_err() {
        discard(b, at);
    }
    offered
}

fn read_source(
    b: &saman::Blocking,
    at: &Path,
    wanted: &Wanted,
    opts: &Options,
) -> Result<Offer, String> {
    eitri::fs::create_dir_all(b, at).map_err(|e| format!("the staging folder: {e}"))?;
    let dir = at.join("tree");
    let origin = match wanted {
        Wanted::Folder(path) => {
            job::copy_tree(b, path, &dir).map_err(|e| e.to_string())?;
            Origin::Folder { path: path.clone() }
        }
        Wanted::Git { address, commit } => {
            let commit = commit.as_deref().unwrap_or(crate::fetch::HEAD);
            let commit =
                job::fetch_tree(b, address, commit, &dir, opts).map_err(|e| e.to_string())?;
            Origin::Git {
                address: address.clone(),
                commit,
            }
        }
    };
    let mut claims = Claims::default();
    for m in builtin::manifests() {
        claims.add_pack(m);
    }
    let report = crate::dir::check_dir(b, &dir, Source::Fetched, &claims);
    if !report.problems.is_empty() {
        let lines: Vec<String> = report
            .problems
            .iter()
            .map(|p| format!("{}: {}", p.path, p.message))
            .collect();
        return Err(format!("the pack is refused: {}", lines.join("; ")));
    }
    let manifest = report
        .manifest
        .ok_or_else(|| "the pack has no manifest".to_owned())?;
    if builtin::get(&manifest.pack).is_some() {
        return Err(format!(
            "{} is the name of a pack that drgnx ships",
            manifest.pack
        ));
    }
    let units = manifest
        .grammars
        .iter()
        .filter_map(|g| {
            Some(Unit {
                name: g.name.clone(),
                repo: g.repo.clone()?,
                commit: g.commit.clone()?,
                tree_sha256: g.tree_sha256.clone()?,
                src: g.src.clone().unwrap_or_else(|| "src".into()),
                part_bytes_most: g.part_bytes_most,
            })
        })
        .collect();
    let tree = job::tree_hash(b, &dir).map_err(|e| e.to_string())?;
    Ok(Offer {
        name: manifest.pack,
        tree,
        origin,
        units,
        servers: manifest
            .servers
            .iter()
            .map(|s| NamedServer {
                command: s.command.join(" "),
                project_code: s.project_code.clone(),
            })
            .collect(),
        dir,
    })
}

/// The query files that the check of an extension folder compiles, against the first grammar of the pack.
const CHECKED: [&str; 6] = [
    HIGHLIGHTS,
    "queries/folds.scm",
    "queries/tags.scm",
    "queries/chunks.scm",
    "queries/edits.scm",
    "queries/inline.scm",
];

/// The parser test of the extension folder DIR: each grammar that MANIFEST pins is built with OPTS (fetched, or read
/// from its sources) in the sandbox, the pack's queries are compiled against it, and it parses the rows of
/// [`job::STRESS_ROWS`]. Nothing is installed: the staging folder of OPTS is removed. The answer is the number of
/// grammars.
pub fn check_grammars(
    b: &saman::Blocking,
    dir: &Path,
    manifest: &crate::Manifest,
    opts: &Options,
) -> villa::Result<usize> {
    let failed = |e: String| villa::Error::invalid(e);
    let units: Vec<Unit> = manifest
        .grammars
        .iter()
        .filter_map(|g| {
            Some(Unit {
                name: g.name.clone(),
                repo: g.repo.clone()?,
                commit: g.commit.clone()?,
                tree_sha256: g.tree_sha256.clone()?,
                src: g.src.clone().unwrap_or_else(|| "src".into()),
                part_bytes_most: g.part_bytes_most,
            })
        })
        .collect();
    let Some(main) = units.first().map(|u| u.name.clone()) else {
        return Ok(0);
    };
    let inline = format!("{main}-inline");
    let mut queries = Vec::new();
    let second = [(inline.as_str(), "queries/highlights-inline.scm")];
    for (grammar, file) in CHECKED.iter().map(|f| (main.as_str(), *f)).chain(second) {
        let at = dir.join(file);
        if !eitri::fs::present(b, &at) {
            continue;
        }
        queries.push(Query {
            grammar: grammar.to_owned(),
            file: file.to_owned(),
            text: eitri::read_string(b, &at, MAX_QUERY).map_err(|e| failed(e.to_string()))?,
        });
    }
    let mut opts = opts.clone();
    opts.stress = true;
    let built = job::run(b, &units, &queries, &opts).map_err(|e| failed(e.to_string()));
    discard(b, &opts.staging);
    built.map(|staged| staged.len())
}

/// Builds OFFER with OPTS (their staging folder is this call's) and puts the version under PACKS. The record is written
/// last, so a failure changes nothing of what is installed. A tree that is installed already is left as it is.
pub fn build(
    b: &saman::Blocking,
    packs: &Path,
    offer: &Offer,
    opts: &Options,
) -> Result<(), BuildError> {
    if job::tree_hash(b, &offer.dir).map_err(failed)? != offer.tree {
        return Err(BuildError::Changed);
    }
    let now = installed::read(b, packs, &offer.name).map_err(failed)?;
    if now.is_some_and(|i| i.record.tree == offer.tree) {
        return Ok(());
    }
    let mut queries = Vec::new();
    for file in QUERIES {
        let at = offer.dir.join(file);
        if !eitri::fs::present(b, &at) {
            continue;
        }
        let text = eitri::read_string(b, &at, MAX_QUERY).map_err(failed)?;
        for unit in &offer.units {
            queries.push(Query {
                grammar: unit.name.clone(),
                file: file.to_owned(),
                text: text.clone(),
            });
        }
    }
    let built = job::run(b, &offer.units, &queries, opts).map_err(failed)?;
    let pack = packs.join(&offer.name);
    eitri::fs::create_dir_all(b, &pack).map_err(failed)?;
    let new = pack.join(format!(".new-{}", offer.tree));
    discard(b, &new);
    let placed = place(b, offer, &built, &new, &pack.join(&offer.tree));
    if placed.is_err() {
        discard(b, &new);
    }
    let grammars = placed?;
    let mut record = Record::new(offer.tree.clone(), offer.origin.clone(), grammars);
    record.highlights =
        eitri::fs::present(b, offer.dir.join(HIGHLIGHTS)).then(|| HIGHLIGHTS.to_owned());
    installed::write(b, packs, &offer.name, &record).map_err(failed)
}

/// The staged source and the libraries of BUILT into NEW, and NEW to VERSION.
fn place(
    b: &saman::Blocking,
    offer: &Offer,
    built: &[job::Staged],
    new: &Path,
    version: &Path,
) -> Result<Vec<Built>, BuildError> {
    job::copy_tree(b, &offer.dir, new).map_err(failed)?;
    let mut grammars = Vec::new();
    for s in built {
        let lib = new.join(format!("libtree-sitter-{}.{}", s.name, job::LIB_EXT));
        eitri::fs::copy(b, &s.lib, &lib).map_err(failed)?;
        grammars.push(Built {
            name: s.name.clone(),
            commit: s.commit.clone(),
            tree_sha256: s.tree_sha256.clone(),
            lib_sha256: s.lib_sha256.clone(),
            abi: s.abi,
        });
    }
    // a folder of this tree that no record names is what a stop left
    discard(b, version);
    eitri::rename_dir(b, new, version).map_err(failed)?;
    Ok(grammars)
}

/// Removes the record of the pack NAME under PACKS: from here nothing loads its libraries. Its version folders go at the
/// next start ([`clear`]), when no process of this run can have them.
pub fn forget(b: &saman::Blocking, packs: &Path, name: &str) -> villa::Result<()> {
    match eitri::fs::remove_file(b, packs.join(name).join(installed::FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(villa::Error::io(format!("the record of {name}: {e}"))),
    }
}

/// The packs whose operation a stop of the hub ended, by their staged sources, which all go.
pub fn interrupted(b: &saman::Blocking, packs: &Path) -> Vec<String> {
    let staging = packs.join(STAGING);
    let Ok(entries) = eitri::fs::read_dir(b, &staging) else {
        return Vec::new();
    };
    let names = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| !name.starts_with("op-"))
        .collect();
    discard(b, &staging);
    names
}

/// Removes from each pack's folder under PACKS the version folders that its record does not name. Nothing else is
/// touched: a file, a link, another name, a pack whose record does not read, and a folder that a process has mapped.
pub fn clear(b: &saman::Blocking, packs: &Path) {
    let Ok(entries) = eitri::fs::read_dir(b, packs) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name == STAGING || !folder(b, &entry.path()) {
            continue;
        }
        let named = match installed::read(b, packs, &name) {
            Ok(installed) => installed.map(|i| i.record.tree),
            Err(e) => {
                tracing::warn!(pack = %name, "its record does not read, so nothing of it is removed: {e}");
                continue;
            }
        };
        let Ok(versions) = eitri::fs::read_dir(b, entry.path()) else {
            continue;
        };
        for version in versions.filter_map(Result::ok) {
            let Ok(tree) = version.file_name().into_string() else {
                continue;
            };
            let ours = tree.starts_with(".new-")
                || (!tree.is_empty() && tree.bytes().all(|c| c.is_ascii_alphanumeric()));
            let at = version.path();
            if !ours || named.as_deref() == Some(tree.as_str()) || !folder(b, &at) {
                continue;
            }
            if mapped(b, &at) {
                tracing::info!(folder = %at.display(), "a process has it mapped: it stays");
                continue;
            }
            tracing::info!(folder = %at.display(), "no record names it: removed");
            discard(b, &at);
        }
    }
}

/// Whether AT is a folder itself, not a link to one.
fn folder(b: &saman::Blocking, at: &Path) -> bool {
    eitri::fs::symlink_metadata(b, at).is_ok_and(|m| m.is_dir())
}

/// Whether a process has a file under DIR mapped, as far as `/proc` says (a system without it has no answer, and there a
/// mapped file that is removed stays for its process).
fn mapped(b: &saman::Blocking, dir: &Path) -> bool {
    let Ok(processes) = eitri::fs::read_dir(b, "/proc") else {
        return false;
    };
    let under = format!("{}/", dir.display());
    processes.filter_map(Result::ok).any(|p| {
        let numbered = p
            .file_name()
            .to_str()
            .is_some_and(|n| n.bytes().all(|c| c.is_ascii_digit()));
        numbered
            && eitri::read_string(b, &p.path().join("maps"), 8 << 20)
                .is_ok_and(|maps| maps.contains(&under))
    })
}

/// The state that the lock LOCK says the shipped pack NAME has.
pub fn shipped_state(lock: &Lock, name: &str) -> State {
    if lock.removed_packs.iter().any(|r| r == name) {
        return State::Removed;
    }
    let units = builtin::units(name).unwrap_or_default();
    let there = units.iter().all(|u| {
        lock.grammars
            .iter()
            .any(|g| g.name == u.unit().name && g.commit == u.unit().commit)
    });
    if there {
        State::Installed {
            version: SHIPPED.to_owned(),
        }
    } else {
        State::Absent
    }
}

/// LOCK without the shipped pack NAME: its name among the removed ones, and the rows of its grammars gone, except of a
/// grammar that another installed pack has too.
pub fn without_pack(mut lock: Lock, name: &str) -> Lock {
    let of = |pack: &str| -> Vec<String> {
        builtin::units(pack)
            .unwrap_or_default()
            .iter()
            .map(|u| u.unit().name.clone())
            .collect()
    };
    let mine = of(name);
    let others: Vec<String> = builtin::manifests()
        .iter()
        .filter(|m| m.pack != name)
        .filter(|m| matches!(shipped_state(&lock, &m.pack), State::Installed { .. }))
        .flat_map(|m| of(&m.pack))
        .collect();
    lock.grammars
        .retain(|g| !mine.contains(&g.name) || others.contains(&g.name));
    if !lock.removed_packs.iter().any(|r| r == name) {
        lock.removed_packs.push(name.to_owned());
    }
    lock
}

/// The shipped packs that the files at PATHS need and that are not installed, by name.
pub fn missing<'a>(
    paths: impl Iterator<Item = &'a str>,
    installed: impl Fn(&str) -> bool,
) -> Vec<String> {
    let used: std::collections::BTreeSet<&str> = paths
        .filter_map(|p| builtin::language_of(Path::new(p)))
        .filter(|id| builtin::get(id).is_some())
        .collect();
    used.into_iter()
        .filter(|id| !installed(id))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::LockGrammar;

    fn rows(pack: &str) -> Vec<LockGrammar> {
        builtin::units(pack)
            .unwrap()
            .iter()
            .map(|u| LockGrammar {
                name: u.unit().name.clone(),
                commit: u.unit().commit.clone(),
                lib_sha256: "s".to_owned(),
            })
            .collect()
    }

    fn lock(packs: &[&str]) -> Lock {
        Lock {
            schema: crate::lock::SCHEMA,
            grammars: packs.iter().flat_map(|p| rows(p)).collect(),
            ..Lock::default()
        }
    }

    /// test-pattern: example rows. The lock says what a shipped pack is: installed with every grammar at its pin, removed
    /// by name whatever rows are left, and installed from the start with no grammar.
    #[test]
    fn the_lock_says_what_a_shipped_pack_is() {
        let installed = State::Installed {
            version: SHIPPED.to_owned(),
        };
        assert_eq!(shipped_state(&lock(&[]), "rust"), State::Absent);
        assert_eq!(shipped_state(&lock(&["rust"]), "rust"), installed);
        assert_eq!(shipped_state(&lock(&[]), "no-grammar"), installed);
        let without = without_pack(lock(&["rust", "go"]), "rust");
        assert_eq!(shipped_state(&without, "rust"), State::Removed);
        assert_eq!(shipped_state(&without, "go"), installed);
        assert_eq!(without.grammars, rows("go"));
        assert_eq!(without_pack(without.clone(), "rust"), without);
    }

    /// test-pattern: example rows. A pack whose pin is newer than the installed library is not installed: the editor
    /// offers it again, and nothing opens the older library.
    #[test]
    fn a_library_of_an_older_pin_is_not_installed_and_is_not_opened() {
        let mut old = lock(&["yaml"]);
        old.grammars[0].commit = "0".repeat(40);
        assert_eq!(shipped_state(&old, "yaml"), State::Absent);
        let text = crate::lock::to_text(&old).unwrap();
        let opened = crate::registry::from_lock(text.as_bytes(), Path::new("/g")).unwrap();
        assert!(opened.is_empty());
    }

    /// test-pattern: example rows. What the hub reads again after a removal has no row for the pack's files: the lock's
    /// grammars for a shipped pack, the records for another one.
    #[test]
    fn remove_makes_the_files_text_again_without_a_restart() {
        let loads = |lock: &Lock| -> Vec<String> {
            let text = crate::lock::to_text(lock).unwrap();
            let entries = crate::registry::from_lock(text.as_bytes(), Path::new("/g")).unwrap();
            entries.iter().map(|e| e.name().to_owned()).collect()
        };
        let before = lock(&["rust"]);
        assert!(loads(&before).contains(&"rust".to_owned()));
        assert!(!loads(&without_pack(before, "rust")).contains(&"rust".to_owned()));
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let packs = d.path();
            eitri::fs::create_dir_all(b, packs.join("mylang/abc1")).unwrap();
            let origin = Origin::Folder {
                path: PathBuf::from("/nowhere"),
            };
            let record = Record::new("abc1".to_owned(), origin, Vec::new());
            installed::write(b, packs, "mylang", &record).unwrap();
            assert_eq!(installed::all(b, packs).len(), 1);
            forget(b, packs, "mylang").unwrap();
            assert!(installed::all(b, packs).is_empty());
            forget(b, packs, "mylang").unwrap();
        })
        .unwrap();
    }

    /// test-pattern: example rows.
    #[test]
    fn missing_names_each_shipped_pack_that_the_files_need_once() {
        let files = ["a.rs", "b.rs", "go.mod", "c.go", "notes.md", "x.unknown"];
        let got = missing(files.into_iter(), |name| name == "go");
        assert_eq!(got, ["markdown", "rust"]);
    }

    /// test-pattern: example rows. Only a version folder that no record names goes.
    #[test]
    fn clear_removes_only_the_version_folders_that_no_record_names() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let packs = d.path();
            for folder in [
                "good/abc1",
                "good/old2",
                "good/.new-abc1",
                "good/not a version",
                "other/abc1",
                "gone/abc1",
                ".staging/good",
            ] {
                eitri::fs::create_dir_all(b, packs.join(folder)).unwrap();
            }
            let record = Record::new(
                "abc1".to_owned(),
                Origin::Folder {
                    path: PathBuf::from("/nowhere"),
                },
                Vec::new(),
            );
            installed::write(b, packs, "good", &record).unwrap();
            eitri::replace_file(
                b,
                &packs.join("other").join(installed::FILE),
                b"schema = 9\n",
            )
            .unwrap();
            clear(b, packs);
            let there = |f: &str| eitri::fs::present(b, packs.join(f));
            assert!(there("good/abc1"));
            assert!(!there("good/old2"));
            assert!(!there("good/.new-abc1"));
            assert!(there("good/not a version"));
            assert!(there("other/abc1"), "its record does not read");
            assert!(!there("gone/abc1"));
            assert!(there(".staging/good"));
        })
        .unwrap();
    }

    /// test-pattern: example rows.
    #[test]
    fn interrupted_names_the_staged_packs_and_removes_the_sources() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let packs = d.path();
            for folder in [".staging/mylang/tree", ".staging/op-3/tree"] {
                eitri::fs::create_dir_all(b, packs.join(folder)).unwrap();
            }
            assert_eq!(interrupted(b, packs), ["mylang"]);
            assert!(!eitri::fs::present(b, packs.join(STAGING)));
            assert!(interrupted(b, packs).is_empty());
        })
        .unwrap();
    }
}
