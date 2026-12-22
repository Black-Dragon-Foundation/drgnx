//! A read-only view stacked on a closed layer (P6 B, docs/develop/sleipnir.md "A view over a build before its merge").
//!
//! The runner's own mount of a view's layer ([`crate::linux::ownmount`]) takes the view's lower folder. A view that must see a build's
//! closed layer over its folder's `data` needs two, so the pool mounts a read-only overlay of the two
//! (`lowerdir+=layers/lK/upper,lowerdir+=data`, each path named from the folder, the mount run in it) at the view's own
//! `layers/lM/lower`, in podman's user and mount namespace (`podman unshare mount`), and that mount is the lower of the
//! view's own layer mount. The folder's record names the stack
//! (`LayerState::Open { over }`); the view's release and the runner's restart unmount it by that record, never by what
//! the files show.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use forseti::disk::folder::{Event, Folder, LayerState, Owner};
use rustix::fs::{FlockOperation, flock};

use super::layer::{LAYERS, make};
use super::{Pick, Picked, Pool, Register, io_err};
use crate::sync::pick::Closed;

/// The folder of a view's layer where its stack is mounted.
pub const LOWER: &str = "lower";

/// A test build mounts nothing: it marks the mount point with this file, which names the layer the stack is over, and
/// its unmount removes the file.
#[cfg(test)]
pub const TEST_MARK: &str = ".stack";

#[cfg(test)]
thread_local! {
    /// A test's failed mount: each stack mounted on this thread fails while it is set ([`fail_mounts_here`]).
    static FAIL_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Each stack mounted on this thread fails while ON (a test of a stack that does not mount).
#[cfg(test)]
pub fn fail_mounts_here(on: bool) {
    FAIL_HERE.with(|f| f.set(on));
}

/// A mount or an unmount waits no longer than this for podman.
#[cfg(not(test))]
const UNSHARE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// P as an overlay option can carry it: UTF-8, with no `,`, `:` or `\`.
fn carried(p: &Path) -> villa::Result<&str> {
    p.to_str()
        .filter(|s| !s.contains([',', ':', '\\']))
        .ok_or_else(|| {
            villa::Error::refused(format!(
                "{}: an overlay option can't carry this path",
                p.display()
            ))
        })
}

/// The overlay option of a read-only stack of LOWERS (top first, each a path relative to the folder the mount runs in):
/// one `lowerdir+` for each lower, so the list has no length limit and each value stays short (the kernel's fd-based mount
/// API takes an option value of at most 256 bytes; one `lowerdir=` list of absolute paths passed it at 2 lowers). The one
/// builder of the stack mount and of the share probe ([`crate::sync::share::stack_probe_options`]).
pub fn stack_option(lowers: &[&str]) -> String {
    let mut words: Vec<String> = lowers.iter().map(|l| format!("lowerdir+={l}")).collect();
    words.push("userxattr".into());
    words.join(",")
}

/// A mount the pool runs: podman's arguments (after `podman`) and the folder it runs in (the spawn's own folder: `serve`
/// never changes its own).
#[derive(Clone, Debug, PartialEq)]
pub struct MountCall {
    pub cwd: PathBuf,
    pub args: Vec<OsString>,
}

/// P relative to the folder FOLDER, as an overlay option can carry it: a path under FOLDER, UTF-8, with no `,`, `:` or `\`.
fn carried_in<'a>(folder: &Path, p: &'a Path) -> villa::Result<&'a str> {
    let rel = p.strip_prefix(folder).map_err(|_| {
        villa::Error::refused(format!(
            "{}: not in the folder {}: a stack names its paths from the folder",
            p.display(),
            folder.display()
        ))
    })?;
    carried(rel)
}

/// The call that mounts at AT a read-only overlay of the closed layers' uppers UPPERS (a chain, its top first) on the
/// folder's DATA, run in the folder FOLDER, every path named from it: `unshare mount -t overlay overlay -o
/// lowerdir+=layers/lK/upper,...,lowerdir+=data,userxattr layers/lM/lower`. An overlay with lower folders only is
/// read-only. A path that is not in FOLDER, or that an option string can't carry (a `,`, a `:` or a `\`, or not UTF-8),
/// is refused.
pub fn mount_args(
    folder: &Path,
    at: &Path,
    uppers: &[PathBuf],
    data: &Path,
) -> villa::Result<MountCall> {
    let (at, data) = (carried_in(folder, at)?, carried_in(folder, data)?);
    let mut lowers = uppers
        .iter()
        .map(|u| carried_in(folder, u))
        .collect::<villa::Result<Vec<_>>>()?;
    lowers.push(data);
    let mut args: Vec<OsString> = ["unshare", "mount", "-t", "overlay", "overlay", "-o"]
        .into_iter()
        .map(OsString::from)
        .collect();
    args.push(stack_option(&lowers).into());
    args.push(at.into());
    Ok(MountCall {
        cwd: folder.to_path_buf(),
        args,
    })
}

/// The stack of a layer mounted at AT (made if it is not there): the closed layers' UPPERS (top first) on the folder's
/// DATA.
pub fn mount(
    b: &saman::Blocking,
    folder: &Path,
    at: &Path,
    uppers: &[PathBuf],
    data: &Path,
) -> villa::Result<()> {
    let call = mount_args(folder, at, uppers, data)?;
    eitri::fs::create_dir_all(b, at)
        .map_err(|e| villa::Error::io(format!("{}: the view's stack: {e}", at.display())))?;
    #[cfg(test)]
    {
        if FAIL_HERE.with(std::cell::Cell::get) {
            return Err(villa::Error::io(format!(
                "{}: the view's stack: a test's failed mount",
                at.display()
            )));
        }
        let _call = call;
        let names: Vec<String> = uppers.iter().map(|u| u.display().to_string()).collect();
        eitri::replace_file(b, &at.join(TEST_MARK), names.join("\n").as_bytes())
            .map_err(|e| villa::Error::io(format!("{}: the view's stack: {e}", at.display())))
    }
    #[cfg(not(test))]
    {
        let out = crate::tool::limited_in(
            b,
            Path::new("podman"),
            &call.args,
            &[],
            Some(&call.cwd),
            UNSHARE_LIMIT,
        )
        .map_err(|e| villa::Error::io(format!("{}: the view's stack: {e}", at.display())))?;
        if out.status.success() {
            Ok(())
        } else {
            // the option's length with the tool's words: an option the kernel refuses says "bad option" and nothing more
            let option = call.args.get(6).map_or(0, |o| o.len());
            Err(villa::Error::io(format!(
                "{}: the view's stack ({} lower(s), an option of {option} bytes): {}",
                at.display(),
                uppers.len() + 1,
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

/// The stack mounted at AT unmounted. A failure is said, never fatal: the folder's merge waits for no mount, and the
/// mount of a view whose container ended is read by no one (podman's namespace drops it when podman's own process ends).
pub fn unmount(b: &saman::Blocking, at: &Path) {
    #[cfg(test)]
    {
        let mark = at.join(TEST_MARK);
        if let Err(e) = eitri::fs::remove_file(b, &mark)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            annall::eline!("the output pool: {}: the view's stack: {e}", at.display());
        }
    }
    #[cfg(not(test))]
    {
        let args = [
            std::ffi::OsStr::new("unshare"),
            "umount".as_ref(),
            at.as_os_str(),
        ];
        match crate::tool::limited(b, Path::new("podman"), &args, &[], UNSHARE_LIMIT) {
            Ok(out) if out.status.success() => {}
            Ok(out) => annall::eline!(
                "the output pool: {}: the view's stack: {}",
                at.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => annall::eline!("the output pool: {}: the view's stack: {e}", at.display()),
        }
    }
}

/// The mounts of the layers of folder ID (record REC, under the runner folder ROOT) that a restart closes: of each open
/// layer whose job is gone (not in LIVE), the runner's own mount ([`crate::linux::ownmount`]) and a view's stack are
/// unmounted, read from the record before the restart closes it.
pub fn unmount_dead_views(
    b: &saman::Blocking,
    root: &Path,
    id: &str,
    rec: &Folder,
    live: &[String],
) {
    let layers = root
        .join(super::POOL)
        .join(id.strip_prefix(super::ID_PREFIX).unwrap_or(id))
        .join(LAYERS);
    for l in &rec.layers {
        if !matches!(l.state, LayerState::Open { .. }) || live.contains(&l.id) {
            continue;
        }
        // the runner's own mount of the layer (its job-exec died before its unmount), then a view's stack under it
        crate::linux::ownmount::unmount(
            b,
            &crate::linux::ownmount::point(&layers.join(&l.id).join("work")),
        );
        if matches!(l.state, LayerState::Open { over: Some(_), .. }) {
            unmount(b, &layers.join(&l.id).join(LOWER));
        }
    }
}

impl Pool {
    /// The folder of SHARE in the partition PART that a new view stacks on, with the layer it stacks on: a folder whose
    /// merge waits and that no writer waits for ([`Folder::view_stack`]), the one used last when there are more.
    pub(super) fn stackable(
        &self,
        b: &saman::Blocking,
        reg: &Register,
        part: &Path,
        share: &str,
    ) -> Option<(PathBuf, u32, String)> {
        if share.is_empty() {
            return None;
        }
        super::scratch::lendable(b, part)
            .into_iter()
            .filter_map(|dir| {
                let id = self.id_of(&dir);
                let rec = reg.folder(&id)?;
                if rec.owner.share != share {
                    return None;
                }
                let over = rec.view_stack()?.id.clone();
                let n = super::number(&dir)?;
                Some((reg.used_seq(&id), (dir, n, over)))
            })
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, s)| s)
    }

    /// The folder at DIR (number N, record REC, which is not lendable now: its merge runs or waits, or it owes its walk) as
    /// a job of WHO on TREE could use it: each good closed layer of it, the newest first, with the distance of the layer's
    /// own source and whether a new writer stacks on it (the settle scheduler's rule 2). A layer takes a stack while no
    /// writer waits for the folder's merge and its chain is under the stack bound (the lower of what the file system
    /// mounts, PROBE, and `jobs.sizing.merge.stack-max`); past the drain mark it still does. PROBE none: the probe failed;
    /// the closed layer is itself the proof that overlays mount here, so the mount is tried. The merge takes the newest
    /// good layer and drops the others: an older one is worth a stack and never a wait. A layer that a layer at least as
    /// close is built on is left out, also where that one takes no stack: it holds less, and a job that went below a chain
    /// at its bound would keep the merge that ends the chain from starting. Empty: a folder of another share,
    /// or one of WHO's stage without a share that takes no stack.
    pub(super) fn coming(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        (dir, n, rec): (&Path, u32, &Folder),
        (who, tree): (&Owner, &[(String, String)]),
        probe: Option<u32>,
    ) -> Vec<Coming> {
        let same_share = !who.share.is_empty() && rec.owner.share == who.share;
        let mine = !who.stage.is_empty() && rec.owner.stage == who.stage;
        if !(same_share || mine) {
            return vec![];
        }
        let id = self.id_of(dir);
        let seq = reg.used_seq(&id);
        let coming = |meta: &super::Meta, over: &str, stacks: bool| Coming {
            facts: Closed {
                distance: Self::distance(meta, tree),
                same_worktree: !who.worktree.is_empty() && rec.owner.worktree == who.worktree,
                seq,
                stacks,
            },
            merge_waits: rec.merge_waiting(),
            at: (dir.to_path_buf(), n, over.to_string()),
            id: id.clone(),
        };
        let good: Vec<&str> = rec
            .layers
            .iter()
            .rev()
            .filter(|l| matches!(l.state, LayerState::Closed { good: true, .. }))
            .map(|l| l.id.as_str())
            .collect();
        // a folder whose merge ended owes its walk only: its own source is the one to compare
        if good.is_empty() {
            let meta = self.meta_of(b, reg, dir);
            return Vec::from_iter(same_share.then(|| coming(&meta, "", false)));
        }
        let probe = probe.unwrap_or(u32::MAX);
        let mut out = vec![];
        // the layers seen so far: what each is built on, and how far it is
        let mut seen: Vec<(Vec<String>, usize)> = vec![];
        for (i, over) in good.into_iter().enumerate() {
            let chain = rec.chain(over);
            let stacks = rec.view_stack().is_some() && self.merge.stacks(chain.len() as u32, probe);
            let c = coming(&self.stacked_meta(b, reg, dir, over), over, stacks);
            let distance = c.facts.distance;
            let built_on = seen
                .iter()
                .any(|(up, d)| *d <= distance && up.iter().any(|l| l == over));
            seen.push((chain, distance));
            // a stage with no share waits for no folder: it starts another one
            if !built_on && (stacks || (i == 0 && same_share)) {
                out.push(c);
            }
        }
        out
    }

    /// A view's layer over folder DIR (number N), stacked on its closed layer OVER, opened: the layer's own `lock` is taken
    /// shared for the lease's life and the view is on the folder's record with `over`, under the partition's lock the
    /// caller holds (an open layer keeps every merge off the folder from here on). Its stack is not mounted yet: the
    /// caller lets the partition's lock go first ([`Pool::mount_view`]).
    pub(super) fn open_view(
        &self,
        b: &saman::Blocking,
        reg: &mut Register,
        owner: Owner,
        (dir, n, over): (PathBuf, u32, String),
    ) -> Result<OpenView, super::BorrowError> {
        let layer = make(b, &dir)?;
        let lock = eitri::open_lock(b, &layer.lock_path(), 0o600)
            .map_err(|e| io_err("a layer's lock", e))?;
        flock(&lock, FlockOperation::LockShared).map_err(|e| io_err("a layer's lock", e))?;
        let id = self.id_of(&dir);
        let name = layer.name();
        // the record first: a restart that finds the view open with no job unmounts its stack by the record
        if let Err(e) = reg.folder_event(b, &id, None, |_| Event::LayerOpen {
            id: name,
            owner,
            over: Some(over.clone()),
        }) {
            self.remove_layer(b, &layer);
            return Err(e.into());
        }
        // the lease builds over OVER, the top of its chain: its mtimes come from OVER's source, not the folder's
        let meta = self.stacked_meta(b, reg, &dir, &over);
        // the stack is the chain of OVER, top first (one layer for a view over a folder whose layers do not stack)
        let mut chain = reg.folder(&id).map(|f| f.chain(&over)).unwrap_or_default();
        chain.reverse();
        Ok(OpenView {
            picked: Picked {
                n,
                dir,
                hold: lock,
                meta,
                pick: Pick::New,
                seed: None,
                layer: Some(layer),
                plain: false,
            },
            chain,
        })
    }

    /// The stack of view V mounted (a process in podman's user and mount namespace), with no lock of the partition held:
    /// no borrow of the partition waits for it (audit, `select`). A stack that does not mount closes the view as not good,
    /// under the partition's lock again (its folder stays for the settle's drop, as the record names it): the caller lends
    /// a plain view instead.
    pub(super) fn mount_view(
        &self,
        b: &saman::Blocking,
        part: &Path,
        v: OpenView,
    ) -> Result<Picked, super::BorrowError> {
        let OpenView { mut picked, chain } = v;
        let Some(layer) = picked.layer.as_mut() else {
            return Err(villa::Error::internal("a view with no layer").into());
        };
        let (id, name) = (self.id_of(&picked.dir), layer.name());
        let at = layer.folder().join(LAYERS).join(&name).join(LOWER);
        let uppers: Vec<PathBuf> = chain
            .iter()
            .map(|l| picked.dir.join(LAYERS).join(l).join("upper"))
            .collect();
        // a test notes whether the partition's lock is free when the mount runs
        #[cfg(test)]
        if let Some(probe) = &self.on_unlocked
            && let Err(e) = probe(b, &picked.dir)
        {
            annall::eline!("the output pool: {id}: a test's probe: {e}");
        }
        let Err(e) = mount(b, &picked.dir, &at, &uppers, &picked.dir.join("data")) else {
            layer.lower = Some(at);
            return Ok(picked);
        };
        annall::eline!("the output pool: {id}: no stacked view: {e}");
        unmount(b, &at);
        let gate =
            eitri::open_lock(b, &part.join("lock"), 0o600).map_err(|e| io_err("its lock", e))?;
        flock(&gate, FlockOperation::LockExclusive).map_err(|e| io_err("its lock", e))?;
        let mut reg = Register::open(b, &self.root)?;
        if let Err(e) = reg.folder_event(b, &id, None, |_| Event::LayerClose {
            id: name,
            source: None,
            good: false,
            entries: 0,
        }) {
            annall::eline!("the output pool: {id}: the unmounted view: {e}");
        }
        // the layer is on record: its folder stays until the settle drops the folder's layers, so the next layer gets a
        // name of its own (`make` takes the first free `lK`)
        Err(e.into())
    }
}

/// A folder that is not lendable now and that a job could stack on or wait for ([`Pool::coming`]).
pub(super) struct Coming {
    /// What `pick::decide` asks of it.
    pub facts: Closed,
    /// Its register id.
    pub id: String,
    /// It waits for its merge (not: its merge runs, or it owes its walk).
    pub merge_waits: bool,
    /// The folder, its number and the layer a stack goes on ([`Pool::open_view`]; empty where `facts.stacks` is false).
    pub at: (PathBuf, u32, String),
}

/// A view (or a stacked writer) opened on the record whose stack is not mounted yet ([`Pool::open_view`]): the lease to
/// be, and the chain of closed layers it stacks on, top first.
pub(super) struct OpenView {
    picked: Picked,
    chain: Vec<String>,
}
