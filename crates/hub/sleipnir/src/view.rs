//! `drgnx-view`'s code: how a test process enters the view of its unit (`docs/develop/sleipnir.md`, "The view").
//!
//! The runner mounts the `drgnx-view` binary at `/run/drgnx/view` and a table at `/run/drgnx/view.d`: one file per
//! unit executable (named by the sha256 of its path, [`entry_name`]) that holds the executable's sha256 and the
//! [`UnitView`] the hub resolved, and `mounts.json` ([`MountClasses`]), which says which mount points of the container
//! are the tree, the output folder, the git folders and the covered ones. The wrapper holds no project logic and no
//! closure logic: it binds what the table says.
//!
//! `drgnx-view EXE ARGS…` ([`run`]) checks the program, enters the view ([`enter`]) and `exec`s the program through
//! the descriptor it opened, so the program that runs is the program that was hashed. Every failure is a line of the
//! form of [`Refusal`] and exit code 1.

pub mod sys;
#[cfg(test)]
mod tests;

use sha2::{Digest, Sha256};
use std::convert::Infallible;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use sys::{NEW_USER_AND_MOUNT, Ns, Sys};

// the table's types are the same on every platform: the runner writes them (`crate::viewtable`)
pub use crate::viewtable::{
    ExeEntry, FAILURES_DIR, FileStat, HELPER, MOUNTS_FILE, MountClasses, SEEN_DIR, Seen, TABLE_DIR,
    ViewFailure, entry_name, failure_name,
};

/// Why the wrapper ends with code 1. `Display` is the one line it writes.
#[derive(Debug)]
pub enum Refusal {
    /// The table has no file for the program.
    NotListed(PathBuf),
    /// The program's sha256 is not the table's.
    Changed { unit: String, path: PathBuf },
    /// The table or the program cannot be read.
    Table(PathBuf, io::Error),
    /// A step of the view failed.
    Step {
        unit: String,
        step: String,
        err: io::Error,
    },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NotListed(p) => write!(
                f,
                "drgnx view: {} is no listed unit executable",
                p.display()
            ),
            Refusal::Changed { path, .. } => write!(
                f,
                "drgnx view: {} is not the program that was hashed",
                path.display()
            ),
            Refusal::Table(p, e) => write!(f, "drgnx view: cannot read {}: {e}", p.display()),
            Refusal::Step { unit, step, err } => {
                write!(
                    f,
                    "drgnx view: cannot make the view of {unit}: {step}: {err}"
                )
            }
        }
    }
}

impl std::error::Error for Refusal {}

/// EXE's entry of the table in DIR, or none when it has no file.
pub fn read_entry(sys: &dyn Sys, dir: &Path, exe: &Path) -> Result<Option<ExeEntry>, Refusal> {
    let file = dir.join(entry_name(exe));
    match sys.read_file(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| Refusal::Table(file, io::Error::new(io::ErrorKind::InvalidData, e))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Refusal::Table(file, e)),
    }
}

/// The mount classes of the table in DIR.
pub fn read_classes(sys: &dyn Sys, dir: &Path) -> Result<MountClasses, Refusal> {
    let file = dir.join(MOUNTS_FILE);
    let bytes = sys
        .read_file(&file)
        .map_err(|e| Refusal::Table(file.clone(), e))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| Refusal::Table(file, io::Error::new(io::ErrorKind::InvalidData, e)))
}

/// Whether the sha256 of PROGRAM is WANT (64 hex digits).
pub fn check_program(program: &File, want: &str) -> io::Result<bool> {
    let mut f = program;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(got == want)
}

/// Whether the folder SEEN holds a record that the program of EXE with STAT has the sha256 WANT: then its content was
/// hashed already in this attempt and the file is the same file, so it is not hashed again.
pub fn trusted(sys: &dyn Sys, seen: &Path, exe: &Path, want: &str, stat: &FileStat) -> bool {
    let Ok(bytes) = sys.read_file(&seen.join(entry_name(exe))) else {
        return false;
    };
    // a record that cannot be read is no record: the program is hashed again
    serde_json::from_slice::<Seen>(&bytes).is_ok_and(|r| r.sha256 == want && r.stat == *stat)
}

/// Leaves the record of the program of EXE (hashed to WANT while it had STAT) in SEEN, in place of the one there: the
/// record follows the newest hash (a copy of the same program, with a new inode and ctime, is hashed once and trusted
/// after that). The replace is atomic, so a reader never sees a part of a record. A folder that is not there (a runner that mounts none) holds no
/// record, and no word is said.
pub fn record_seen(sys: &dyn Sys, seen: &Path, exe: &Path, want: &str, stat: &FileStat) {
    if !sys.is_dir(seen) {
        return;
    }
    let record = Seen {
        sha256: want.into(),
        stat: *stat,
    };
    let Ok(bytes) = serde_json::to_vec(&record) else {
        return;
    };
    match sys.replace(&seen.join(entry_name(exe)), &bytes) {
        Ok(()) => {}
        Err(e) => sys.note(&format!(
            "drgnx view: cannot write the seen record of {}: {e}",
            exe.display()
        )),
    }
}

fn step(unit: &str, name: &str, r: io::Result<()>) -> Result<(), Refusal> {
    r.map_err(|err| Refusal::Step {
        unit: unit.into(),
        step: name.into(),
        err,
    })
}

/// A user namespace and a mount namespace for this process, with the identity map of its ids (an unprivileged process
/// writes `gid_map` only after `setgroups` is denied).
pub fn unshare_user_mount(ns: &dyn Ns) -> Result<(), (&'static str, io::Error)> {
    let (uid, gid) = ns.ids();
    ns.unshare(NEW_USER_AND_MOUNT).map_err(|e| ("unshare", e))?;
    ns.write_file(Path::new("/proc/self/setgroups"), b"deny")
        .map_err(|e| ("setgroups", e))?;
    ns.write_file(
        Path::new("/proc/self/uid_map"),
        format!("{uid} {uid} 1\n").as_bytes(),
    )
    .map_err(|e| ("uid_map", e))?;
    ns.write_file(
        Path::new("/proc/self/gid_map"),
        format!("{gid} {gid} 1\n").as_bytes(),
    )
    .map_err(|e| ("gid_map", e))
}

/// Whether this process can make the namespaces of a view. It changes the process's own namespaces: the caller is a
/// process that ends at once (`drgnx-view --probe`).
pub fn probe(ns: &dyn Ns) -> bool {
    unshare_user_mount(ns).is_ok()
}

/// What the runner's facts say about views: whether the `drgnx-view` of the bundle folder DIR can make the namespaces of
/// a view on this host (it runs `--probe`), and the sha256 of that program (the scheme of every output key holds it).
/// A folder with no such program: no view and no digest.
pub fn host_probe(b: &saman::Blocking, dir: &Path) -> (bool, String) {
    let program = dir.join("drgnx-view");
    let Ok(bytes) = eitri::read_file(b, &program, 256 << 20) else {
        return (false, String::new());
    };
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let spec = draugr::Spec {
        program,
        args: vec!["--probe".into()],
        env: draugr::env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    match draugr::run(b, spec, std::time::Duration::from_secs(30)) {
        Ok(out) if out.status.success() => (true, digest),
        _ => (false, digest),
    }
}

/// The path of the entry REL under the root ROOT.
fn under(root: &str, rel: &str) -> PathBuf {
    Path::new(root).join(rel)
}

/// Replaces the mount at ROOT by a tmpfs that shows only ENTRIES (paths relative to ROOT), each as a read-only mount.
fn show_only(sys: &dyn Sys, unit: &str, root: &str, entries: &[String]) -> Result<(), Refusal> {
    let name = |s: &str| format!("{s} {root}");
    let tree = match sys.clone_tree(Path::new(root)) {
        Ok(t) => t,
        // a container with no such folder (no output folder) has nothing to show there
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(Refusal::Step {
                unit: unit.into(),
                step: name("clone"),
                err,
            });
        }
    };
    let mut shown = Vec::new();
    for rel in entries {
        // an entry inside another entry is shown with it (and could not be made inside a read-only mount)
        if entries
            .iter()
            .any(|o| o != rel && Path::new(rel).starts_with(o))
        {
            continue;
        }
        match sys.clone_entry(&tree, Path::new(rel)) {
            Ok(d) => shown.push((rel, d)),
            // an entry that is not in the tree shows nothing: the hub's list may name a word that is no file
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(Refusal::Step {
                    unit: unit.into(),
                    step: format!("{} {rel}", name("bind")),
                    err,
                });
            }
        }
    }
    drop(tree);
    step(
        unit,
        &name("tmpfs"),
        sys.tmpfs(Path::new(root), "size=4m,mode=0755", false),
    )?;
    for (rel, d) in &shown {
        step(
            unit,
            &format!("{} {rel}", name("attach")),
            sys.attach(d, &under(root, rel)),
        )?;
    }
    step(unit, &name("seal"), sys.seal(Path::new(root)))
}

/// Makes the mounts of the view of ENT in this mount namespace (the classes of the design's 6.2).
pub fn mount_view(sys: &dyn Sys, ent: &ExeEntry, classes: &MountClasses) -> Result<(), Refusal> {
    let unit = ent.view.unit.as_str();
    let mut tree: Vec<String> = ent.view.tree.clone();
    let mut hide: Vec<&String> = classes.hidden.iter().collect();
    for g in &classes.git {
        match Path::new(g).strip_prefix(&classes.tree) {
            // inside the tree: shown with the entries when the view has git, covered with the tree when it has not
            Ok(rel) if ent.view.git => tree.push(rel.to_string_lossy().into_owned()),
            Ok(_) => {}
            Err(_) if ent.view.git => {}
            Err(_) => hide.push(g),
        }
    }
    let mut outputs: Vec<String> = ent.view.outputs.clone();
    outputs.extend(ent.view.exes.iter().map(|(p, _)| p.clone()));
    show_only(sys, unit, &classes.tree, &tree)?;
    show_only(sys, unit, &classes.out_root, &outputs)?;
    for path in hide {
        if sys.exists(Path::new(path)) {
            step(unit, &format!("hide {path}"), sys.hide(Path::new(path)))?;
        }
    }
    for path in &classes.scratch {
        if sys.exists(Path::new(path)) {
            step(
                unit,
                &format!("scratch {path}"),
                sys.tmpfs(Path::new(path), "size=64m,mode=1777", false),
            )?;
        }
    }
    Ok(())
}

/// Enters the view of ENT and starts PROGRAM with ARGS (ARGS[0] is the program's name). It returns only with the reason
/// that it did not start.
pub fn enter(
    sys: &dyn Sys,
    ent: &ExeEntry,
    classes: &MountClasses,
    program: &File,
    args: &[OsString],
) -> Refusal {
    let unit = ent.view.unit.as_str();
    let run = || -> Result<Infallible, Refusal> {
        let cwd = sys.getcwd();
        let caps = sys.caps();
        unshare_user_mount(sys).map_err(|(s, err)| Refusal::Step {
            unit: unit.into(),
            step: s.into(),
            err,
        })?;
        step(unit, "private", sys.make_private())?;
        mount_view(sys, ent, classes)?;
        // the old working folder still holds the full tree: a second `chdir` puts it in the view (and `..` stays there)
        let cwd = cwd.map_err(|err| Refusal::Step {
            unit: unit.into(),
            step: "getcwd".into(),
            err,
        })?;
        step(unit, "chdir", sys.chdir(&cwd))?;
        step(unit, "cloexec", sys.cloexec_inherited())?;
        let caps = caps.map_err(|err| Refusal::Step {
            unit: unit.into(),
            step: "capget".into(),
            err,
        })?;
        step(unit, "capset", sys.set_caps(&caps))?;
        let mut shown: Vec<&str> = ent.view.tree.iter().map(String::as_str).collect();
        shown.extend(ent.view.outputs.iter().map(String::as_str));
        shown.extend(ent.view.exes.iter().map(|(p, _)| p.as_str()));
        sys.note(&format!(
            "drgnx view: unit {unit} sees only: {} (a read elsewhere gets ENOENT; add the path to the unit's view-extra)",
            shown.join(" ")
        ));
        Err(Refusal::Step {
            unit: unit.into(),
            step: "exec".into(),
            err: sys.exec_fd(program, args),
        })
    };
    match run() {
        Err(r) => r,
        Ok(never) => match never {},
    }
}

/// Leaves the record of a view that could not be made in DIR (one file for each unit: the first failure of the unit
/// stays). A record that cannot be written is said on stderr and the wrapper goes on to refuse as it did.
pub fn record_failure(sys: &dyn Sys, dir: &Path, f: &crate::viewtable::ViewFailure) {
    let Ok(mut bytes) = serde_json::to_vec(f) else {
        return;
    };
    bytes.push(b'\n');
    match sys.create_new(&dir.join(failure_name(&f.unit)), &bytes) {
        Ok(()) => {}
        // the unit has its record already: the first one stays
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => sys.note(&format!(
            "drgnx view: cannot write the record of {}: {e}",
            f.unit
        )),
    }
}

/// `drgnx-view EXE ARGS…`: the whole of the wrapper. It returns only with the reason that the program did not start.
pub fn run(sys: &dyn Sys, table: &Path, seen: &Path, exe: &Path, args: &[OsString]) -> Refusal {
    let ent = match read_entry(sys, table, exe) {
        Ok(Some(e)) => e,
        Ok(None) => return Refusal::NotListed(exe.into()),
        Err(r) => return r,
    };
    let program = match sys.open_read(exe) {
        Ok(f) => f,
        Err(e) => return Refusal::Table(exe.into(), e),
    };
    // the stat is read before the hash: a write during the hash changes the ctime, and the next enter hashes again
    let stat = match program.metadata() {
        Ok(m) => FileStat::of(&m),
        Err(e) => return Refusal::Table(exe.into(), e),
    };
    if !trusted(sys, seen, exe, &ent.sha256, &stat) {
        match check_program(&program, &ent.sha256) {
            Ok(true) => record_seen(sys, seen, exe, &ent.sha256, &stat),
            Ok(false) => {
                return Refusal::Changed {
                    unit: ent.view.unit,
                    path: exe.into(),
                };
            }
            Err(e) => return Refusal::Table(exe.into(), e),
        }
    }
    let classes = match read_classes(sys, table) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let mut argv = vec![exe.as_os_str().to_owned()];
    argv.extend(args.iter().cloned());
    let listing = args.iter().any(|a| {
        classes
            .skip_args
            .iter()
            .any(|s| a.to_str() == Some(s.as_str()))
    });
    if listing {
        // a listing names the tests and gives no result: the checked program runs in the full mount namespace
        return Refusal::Step {
            unit: ent.view.unit,
            step: "exec".into(),
            err: sys.exec_fd(&program, &argv),
        };
    }
    enter(sys, &ent, &classes, &program, &argv)
}
