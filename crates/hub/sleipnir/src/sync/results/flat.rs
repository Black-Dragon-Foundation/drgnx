//! The flat folder: one part in place of the many parts of a result, made of hard links, so no byte is copied.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use eitri::LockFile;
use forseti::results::{Event, Name, Part, State};
use forseti::{JobTrust, PruneDecl};

use super::files::{Seen, close, closed, seen, whiteout};
use super::{
    Change, DiskItem, FILES, FLAT, LOCK, dir_of, io_err, item_id, lose_part, make_folder,
    shared_lock,
};
use crate::sync::register::{PARTS, Register, epoch_s};

/// A result that is in one part now.
#[derive(Clone, Debug, PartialEq)]
pub struct Flat {
    /// How many parts it had.
    pub from: usize,
    pub secs: f64,
}

/// The result that [`flatten`] worked on.
#[derive(Clone, Debug, PartialEq)]
pub struct Tried {
    pub name: Name,
    /// None: it stays on its parts.
    pub flat: Option<Flat>,
    /// The error that the join ended with. None: it has none, also when the result changed before.
    pub why: Option<String>,
}

/// A flat folder for one result under ROOT: the newest that is owed one ([`forseti::results::Results::owed_flat`], MOST parts)
/// and is not in SKIP. None: no result is owed one. One in a call, so the caller's other work comes between two of them. Jobs
/// that read the parts keep them.
pub fn flatten(
    b: &saman::Blocking,
    root: &Path,
    most: usize,
    skip: &BTreeSet<Name>,
) -> villa::Result<Option<Tried>> {
    let mut reg = Register::open(b, root)?;
    let owed = reg.results().owed_flat(most);
    let next = owed.into_iter().find(|r| !skip.contains(&r.name));
    let Some(name) = next.map(|r| r.name.clone()) else {
        return Ok(None);
    };
    let (flat, why) = match one(b, &mut reg, root, &name) {
        Ok(Some(f)) => {
            annall::eline!(
                "sleipnir serve: the results of builds: {name}: {} parts are one folder in {:.2} s",
                f.from,
                f.secs
            );
            (Some(f), None)
        }
        Ok(None) => (None, None),
        Err(e) => {
            annall::eline!("the results of builds: {name} stays on its parts: {e}");
            (None, Some(e.to_string()))
        }
    };
    Ok(Some(Tried { name, flat, why }))
}

/// The flat folder of NAME; none when the result changed since it was named.
fn one(
    b: &saman::Blocking,
    reg: &mut Register,
    root: &Path,
    name: &Name,
) -> villa::Result<Option<Flat>> {
    let lap = stund::Lap::start();
    let Some((parts, flat, _locks)) = begin(b, reg, root, name)? else {
        return Ok(None);
    };
    for p in &parts {
        if matches!(seen(b, &dir_of(root, p)), Seen::Changed) {
            let p = p.clone();
            return reg
                .results_step(b, move |s| lose_part(s, &p))
                .map(|()| None);
        }
    }
    let dir = dir_of(root, &flat);
    let lowers: Vec<PathBuf> = parts.iter().map(|p| dir_of(root, p).join(FILES)).collect();
    link_tree(b, &lowers, &dir.join(FILES))?;
    if let (Some(top), Some(rule)) = (lowers.first(), closed(b, &dir_of(root, &parts[0]))?.used) {
        drop_unused(b, &dir.join(FILES), &top.join(&rule.used), &rule)?;
    }
    close(b, &dir, None)?;
    // the files are those of durable parts: only the names are new
    let Seen::Same(look) = seen(b, &dir) else {
        return Err(io_err("a flat folder", "its files cannot be read"));
    };
    let mut dirs = look.dirs;
    dirs.extend([dir, root.join(PARTS)]);
    eitri::commit_metadata(b, &dirs)?;
    reg.results_step(b, |s| {
        s.event(&Event::Flattened {
            name: name.clone(),
            from: parts.clone(),
            flat: flat.clone(),
        })?;
        s.joined(&flat, &parts);
        Ok(())
    })?;
    Ok(Some(Flat {
        from: parts.len(),
        secs: lap.secs(),
    }))
}

/// The parts of a result, the name of its flat folder, and the locks of all of them.
type Begun = (Vec<Part>, Part, Vec<LockFile>);

/// The parts of NAME locked, and an empty folder for its flat one. No record names that one yet: its lock keeps it, and
/// when this ends with an error the next sweep takes it.
fn begin(
    b: &saman::Blocking,
    reg: &mut Register,
    root: &Path,
    name: &Name,
) -> villa::Result<Option<Begun>> {
    reg.results_step(b, |s| {
        let Some(State::Ready { parts, .. }) = s.results().get(name).map(|r| r.state.clone())
        else {
            return Ok(None);
        };
        let mut locks = parts
            .iter()
            .map(|p| shared_lock(b, &dir_of(root, p).join(LOCK)))
            .collect::<villa::Result<Vec<_>>>()?;
        // a removal of a folder that had the name may still go on in the trash: its restart would take a new one of this name
        let flat = (1..)
            .map(|k| Part(format!("{}{FLAT}{k}", parts[0].0)))
            .find(|p| !s.knows(&item_id(&p.0)) && !eitri::fs::present(b, dir_of(root, p)))
            .unwrap_or_else(|| parts[0].clone());
        let now = epoch_s();
        let id = item_id(&flat.0);
        let item = DiskItem {
            id: id.clone(),
            kind: forseti::disk::ItemKind::Output,
            owner: String::new(),
            machine: String::new(),
            bytes: 0,
            last_used: now,
            created: now,
            name: Some(name.output.clone()),
            budget_bytes: None,
            shared: 0,
            family: None,
            sizing: Default::default(),
            trust: JobTrust::Private,
        };
        s.item(
            &id,
            Change::Add {
                item,
                rel: Path::new(PARTS).join(&flat.0),
                making: false,
            },
        )?;
        locks.push(make_folder(b, &dir_of(root, &flat))?);
        Ok(Some((parts, flat, locks)))
    })
}

/// The tree that an overlay of LOWERS (top first) shows, in the folder TO: its folders are new, and each file and each link
/// is one more name of the entry in its part.
pub(super) fn link_tree(b: &saman::Blocking, lowers: &[PathBuf], to: &Path) -> villa::Result<()> {
    if !eitri::fs::is_dir(b, to) {
        eitri::fs::create_dir(b, to).map_err(|e| io_err("a flat folder", e))?;
    }
    link_level(b, lowers, to).map_err(|e| io_err("a flat folder", format!("{}: {e}", to.display())))
}

fn link_level(b: &saman::Blocking, lowers: &[PathBuf], to: &Path) -> std::io::Result<()> {
    let mut names: BTreeMap<OsString, Vec<PathBuf>> = BTreeMap::new();
    for l in lowers {
        for e in eitri::fs::read_dir(b, l)? {
            let e = e?;
            names.entry(e.file_name()).or_default().push(e.path());
        }
    }
    for (name, all) in names {
        let at = to.join(&name);
        let top = eitri::fs::symlink_metadata(b, &all[0])?;
        if whiteout(&top) {
            continue;
        }
        if !top.is_dir() {
            if top.is_file() || top.is_symlink() {
                eitri::fs::hard_link(b, &all[0], &at)?;
            }
            continue;
        }
        // the folders of this name down to the first entry that hides what is under it
        let mut dirs = vec![];
        for p in all {
            let m = eitri::fs::symlink_metadata(b, &p)?;
            if !m.is_dir() {
                break;
            }
            let hides = crate::platform::opaque_dir(b, &p);
            dirs.push(p);
            if hides {
                break;
            }
        }
        eitri::fs::create_dir(b, &at)?;
        link_level(b, &dirs, &at)?;
        let mode = top.permissions().mode() | 0o700;
        eitri::fs::set_permissions(b, &at, Permissions::from_mode(mode))?;
        eitri::fs::open(b, &at)?
            .set_times(std::fs::FileTimes::new().set_modified(top.modified()?))?;
    }
    Ok(())
}

/// The units in FILES that the job did not use, removed: LIST has the keys of the used ones, one on a line. With no list, or
/// an empty one, everything stays.
fn drop_unused(
    b: &saman::Blocking,
    files: &Path,
    list: &Path,
    rule: &PruneDecl,
) -> villa::Result<()> {
    let text = eitri::fs::read_to_string(b, list).unwrap_or_default();
    let used: BTreeSet<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if used.is_empty() {
        return Ok(());
    }
    let key = regex::Regex::new(&rule.key)
        .map_err(|e| villa::Error::invalid(format!("a prune key: {e}")))?;
    let mut seen = 0;
    for d in &rule.dirs {
        for unit in
            crate::sync::outputs::unused_units(b, &files.join(d), (&key, &used), 2, &mut seen)
        {
            let rel = unit.strip_prefix(files).unwrap_or(&unit);
            crate::sync::guard::remove_beneath(b, files, rel)
                .map_err(|e| io_err("an unused unit", e))?;
        }
    }
    Ok(())
}
