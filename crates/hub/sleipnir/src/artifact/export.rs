//! An artifact sent to another machine (artifact placement spec §6.2): the source runner's half of a copy.
//!
//! - **`command` and `fetch`:** a tar stream of the committed folder, entries in path order with their modes and their
//!   times, and no owners. A committed folder never changes, so one folder always gives the same bytes: a lost link
//!   resumes at an offset of the same stream. The target keeps the times, so a build that reads the copy sees no change
//!   where none was (a build script that watches a folder).
//! - **`image`:** `podman save --format oci-archive` of the image into a staging file under `exports/`. The staging file
//!   is its own register item, `export:<variant>:<project>:<key>`: it counts on the disk, and the guard may remove it
//!   alone, never the artifact with it. Its folder is `exports/<name>/{claim,stream.tar}`: the item is `Making` before
//!   the first byte, the maker and each copy that reads the stream hold `claim` shared, and a second maker that finds a
//!   live one is told to try again (`unavailable`) and removes nothing.

use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use forseti::artifact::Variant;
use forseti::disk::state::{Event, ItemState};
use forseti::disk::{DiskItem, ItemKind};
use forseti::{ArtifactKey, JobTrust};

use crate::artifact::store::{Entry, entries};
use crate::sync::register::{Change, Register, Size};

/// The folder of the staging folders under the runner folder: `exports/<name>/{claim,stream.tar}`.
pub const DIR: &str = "exports";
/// The stream's file in a staging folder.
pub const STREAM: &str = "stream.tar";
/// The claim of a staging folder: its maker and each copy that reads the stream hold it shared.
pub const CLAIM: &str = "claim";

/// The register id of the staging file of artifact KEY of PROJECT and VARIANT.
pub fn staging_id(variant: Variant, project: &str, key: &ArtifactKey) -> String {
    format!("export:{}:{project}:{}", variant.name(), key.0)
}

/// A staging file made: where it is, its register id and its size.
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    pub path: PathBuf,
    pub id: String,
    pub total: u64,
}

/// Writes the tar stream of folder DIR into OUT (entries in path order, with modes and times; no owners). Returns the
/// bytes written.
pub fn write_tar(b2: &saman::Blocking, dir: &Path, out: &mut dyn Write) -> villa::Result<u64> {
    let tar_err = |p: &str, e: std::io::Error| {
        villa::Error::io(format!("the export of {p}: {e}")).with_source(e)
    };
    let mut counted = Counted { out, n: 0 };
    {
        let mut b = tar::Builder::new(&mut counted);
        for (rel, path, e) in entries(b2, dir)? {
            let mut h = tar::Header::new_gnu();
            // the entry's own time: a committed folder never changes, so one folder still gives one stream
            let m = eitri::fs::symlink_metadata(b2, &path).map_err(|e| tar_err(&rel, e))?;
            h.set_mtime(u64::try_from(m.mtime()).unwrap_or(0));
            h.set_uid(0);
            h.set_gid(0);
            match e {
                Entry::Dir => {
                    h.set_entry_type(tar::EntryType::Directory);
                    h.set_mode(0o755);
                    h.set_size(0);
                    b.append_data(&mut h, &rel, std::io::empty())
                        .map_err(|e| tar_err(&rel, e))?;
                }
                Entry::Link(target) => {
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_mode(0o777);
                    h.set_size(0);
                    b.append_link(&mut h, &rel, &target)
                        .map_err(|e| tar_err(&rel, e))?;
                }
                Entry::File { mode, size } => {
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_mode(mode);
                    h.set_size(size);
                    let f = eitri::fs::open(b2, &path).map_err(|e| tar_err(&rel, e))?;
                    b.append_data(&mut h, &rel, f)
                        .map_err(|e| tar_err(&rel, e))?;
                }
            }
        }
        b.finish().map_err(|e| tar_err("the end", e))?;
    }
    Ok(counted.n)
}

/// A writer that counts what goes through it.
struct Counted<'a> {
    out: &'a mut dyn Write,
    n: u64,
}

impl Write for Counted<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let k = self.out.write(buf)?;
        self.n += k as u64;
        Ok(k)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Makes the staging file of image artifact KEY of PROJECT and VARIANT: SAVE writes the archive at the path it is
/// given, and the file is added to REG as its own item at NOW.
pub fn stage_image(
    b: &saman::Blocking,
    reg: &mut Register,
    project: &str,
    variant: Variant,
    key: &ArtifactKey,
    save: &dyn Fn(&Path) -> villa::Result<()>,
    now: u64,
) -> villa::Result<Staged> {
    let of = Of {
        project,
        variant,
        kind: "image",
        key,
    };
    stage(b, reg, &of, save, now)
}

/// The artifact a staging file is made of: its project, variant, kind and key.
pub struct Of<'a> {
    pub project: &'a str,
    pub variant: Variant,
    pub kind: &'a str,
    pub key: &'a ArtifactKey,
}

/// Makes the staging file of artifact OF: SAVE writes the stream (a folder's tar, an image's archive) at the path it
/// is given, which no file holds then; the file is added to REG as its own item at NOW.
pub fn stage(
    b: &saman::Blocking,
    reg: &mut Register,
    of: &Of<'_>,
    save: &dyn Fn(&Path) -> villa::Result<()>,
    now: u64,
) -> villa::Result<Staged> {
    let Of {
        project,
        variant,
        kind,
        key,
    } = *of;
    let io = |p: &Path, e: std::io::Error| {
        villa::Error::io(format!("{}: {e}", p.display())).with_source(e)
    };
    let name = crate::artifact::store::Store::name(project, variant, kind, key);
    let folder = reg.root().join(DIR).join(&name);
    let path = folder.join(STREAM);
    let id = staging_id(variant, project, key);
    // the key names the artifact's content and the stream is the same bytes each time, so the stream of an earlier
    // copy, when it is as long as its item says (it was whole when the item was `Kept`), is the stream again
    let whole = |reg: &Register| {
        let (item, rel) = reg.get(&id)?;
        (reg.state(&id) != Some(ItemState::Making)
            && reg.root().join(&rel) == folder
            && item.bytes > 0
            && eitri::fs::metadata(b, &path).is_ok_and(|m| m.len() == item.bytes))
        .then_some(item.bytes)
    };
    if let Some(total) = whole(reg) {
        reg.transition(b, &id, Change::Used, now)?;
        return Ok(Staged { path, id, total });
    }
    // the one decision of who makes is the maker's lock, taken alone: a maker that is alive (this serve's, another's) holds
    // it, and a second maker is told to try again (`unavailable`), touching nothing of the first's (rule R3). Taken before
    // the entry is read or written, so no moment has a `Making` entry and no live lock.
    let _maker = crate::sync::guard::take_lock(b, reg.root(), &id, true)?;
    // read again under the lock: the maker that held it may have made the stream whole
    let fresh = Register::open(b, reg.root())?;
    if let Some(total) = whole(&fresh) {
        reg.transition(b, &id, Change::Used, now)?;
        return Ok(Staged { path, id, total });
    }
    if fresh.get(&id).is_some() {
        // a stream that is not whole (or the entry of a dead maker) goes with its entry; the folder is made again
        reg.remove(b, &id)?;
        match eitri::fs::remove_dir_all(b, &folder) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(&folder, e)),
            _ => {}
        }
    }
    // R1: the entry is `Making` before the folder and before the first byte; the claim shows the live maker
    reg.transition(
        b,
        &id,
        Change::Add {
            item: DiskItem {
                id: id.clone(),
                kind: ItemKind::Artifact,
                owner: project.into(),
                machine: String::new(),
                bytes: 0,
                last_used: now,
                created: now,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: JobTrust::PrivateKeys,
            },
            rel: Path::new(DIR).join(&name),
            making: true,
        },
        now,
    )?;
    eitri::fs::create_dir_all(b, &folder).map_err(|e| io(&folder, e))?;
    let _making = eitri::claim::take(b, &folder.join(CLAIM))
        .map_err(|e| villa::Error::unavailable(format!("the stream of {}: {e}", key.0)))?;
    save(&path)?;
    let total = eitri::fs::metadata(b, &path)
        .map_err(|e| io(&path, e))?
        .len();
    // its size comes last: an item that was just made is read again, and this size is the length of the stream
    reg.transition(b, &id, Change::State(Event::Made), now)?;
    reg.transition(
        b,
        &id,
        Change::Sized(Size {
            bytes: total,
            shared: 0,
            sizing: Default::default(),
        }),
        now,
    )?;
    Ok(Staged { path, id, total })
}

/// Writes the tar stream of folder DIR into a new file AT (none is there).
pub fn tar_into(b: &saman::Blocking, dir: &Path, at: &Path) -> villa::Result<()> {
    let mut f = eitri::open_append(b, at, Some(0o600))
        .map_err(|e| villa::Error::io(format!("{}: {e}", at.display())))?;
    write_tar(b, dir, &mut f)?;
    eitri::sync::data(b, &f)
        .map_err(|e| villa::Error::io(format!("{}: {e}", at.display())).with_source(e))
}

/// The holder name of copy COPY in the register.
fn holder(copy: &str) -> String {
    format!("copy {copy}")
}

/// Copy COPY reads item ID (an artifact, or its staging file) from NOW: the item is held (`active`), so the guard never
/// plans it and refuses an order for it, until [`release`]. An item another copy holds stays held.
pub fn hold(
    b: &saman::Blocking,
    reg: &mut Register,
    id: &str,
    copy: &str,
    now: u64,
) -> villa::Result<()> {
    if let Some(ItemState::Held { .. }) = reg.state(id) {
        return Ok(());
    }
    reg.transition(b, id, Change::State(Event::Hold(holder(copy))), now)
        .map(|_| ())
}

/// The copy that read item ID ended at NOW: the item is at rest again.
pub fn release(b: &saman::Blocking, reg: &mut Register, id: &str, now: u64) -> villa::Result<()> {
    match reg.state(id) {
        Some(ItemState::Held { by }) if by.starts_with("copy ") => reg
            .transition(b, id, Change::State(Event::Release), now)
            .map(|_| ()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::artifact::item_id;

    // [D] tmpfs root (spec §6.2, §7.3, review finding 4): an image's staging archive is its own register item under the
    // runner folder, its size counted; it goes alone: the image artifact's item stays when the archive's goes
    #[test]
    fn the_staging_archive_is_its_own_item_and_goes_alone() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = ArtifactKey("e".repeat(64));
            let art = item_id(Variant::Gate, "p", &k);
            reg.add(
                b,
                DiskItem {
                    id: art.clone(),
                    kind: ItemKind::Artifact,
                    owner: "p".into(),
                    machine: String::new(),
                    bytes: 0,
                    last_used: 5,
                    created: 5,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    trust: JobTrust::PrivateKeys,
                },
                Path::new("artifacts/the-image"),
            )
            .unwrap();
            let save = |at: &Path| {
                eitri::replace_file(b, at, vec![7u8; 1000].as_slice())
                    .map_err(|e| villa::Error::io(format!("{e}")))
            };
            let s = stage_image(b, &mut reg, "p", Variant::Gate, &k, &save, 9).unwrap();
            assert_eq!(s.id, staging_id(Variant::Gate, "p", &k));
            assert_ne!(s.id, art);
            assert_eq!(s.total, 1000);
            assert!(s.path.starts_with(t.path().join(DIR)), "{:?}", s.path);
            let (item, rel) = reg.get(&s.id).expect("the archive is an item");
            assert_eq!(t.path().join(rel).join(STREAM), s.path);
            assert_eq!((item.kind, item.owner.as_str()), (ItemKind::Artifact, "p"));
            reg.remove(b, &s.id).unwrap();
            assert!(reg.get(&s.id).is_none());
            assert!(
                reg.get(&art).is_some(),
                "the artifact went with its archive"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (runner disk owners design, test 19; B9) A staging item is `Making` before `save` writes its first
    // byte: a `save` that fails half way leaves a half stream under a `Making` entry, and the next start finds no live
    // maker and removes both.
    #[test]
    fn export_staging_is_making_before_save() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = ArtifactKey("c".repeat(64));
            let id = staging_id(Variant::Gate, "p", &k);
            let seen = std::cell::RefCell::new(None);
            let save = |at: &Path| {
                eitri::replace_file(b, at, b"half").unwrap();
                *seen.borrow_mut() = Some(Register::open(b, t.path()).unwrap().state(&id));
                Err(villa::Error::io("the save failed half way"))
            };
            let of = Of {
                project: "p",
                variant: Variant::Gate,
                kind: "image",
                key: &k,
            };
            assert!(stage(b, &mut reg, &of, &save, 9).is_err());
            assert_eq!(
                *seen.borrow(),
                Some(Some(ItemState::Making)),
                "the item is `Making` before the first byte"
            );
            crate::sync::guard::restart(b, &mut reg);
            assert_eq!(reg.state(&id), None, "the entry is gone");
            let left: Vec<_> = eitri::fs::read_dir(b, t.path().join(DIR))
                .map(|d| d.filter_map(Result::ok).collect())
                .unwrap_or_default();
            assert!(left.is_empty(), "a staging file stays: {left:?}");
        })
        .unwrap();
    }

    // [D] tmpfs root (test 20; B9, N copies) A second copy of one key that comes while the first one's `save` runs finds a
    // live maker: it is told `busy` (unavailable, to be tried again) and never removes the file the first one writes.
    #[test]
    fn a_second_export_of_one_key_never_removes_the_first_ones_file() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = ArtifactKey("d".repeat(64));
            let of = Of {
                project: "p",
                variant: Variant::Gate,
                kind: "image",
                key: &k,
            };
            let second = std::cell::RefCell::new(None);
            let save = |at: &Path| {
                eitri::replace_file(b, at, b"first copy's bytes").unwrap();
                // another copy asks for the same key now
                let mut reg2 = Register::open(b, t.path()).unwrap();
                let other = |_: &Path| Ok(());
                let r = stage(b, &mut reg2, &of, &other, 10);
                *second.borrow_mut() = Some(r.err().map(|e| e.kind()));
                Ok(())
            };
            let first = stage(b, &mut reg, &of, &save, 9).unwrap();
            assert_eq!(
                *second.borrow(),
                Some(Some(villa::Kind::Unavailable)),
                "the second copy is told busy"
            );
            assert_eq!(
                eitri::fs::read_to_string(b, &first.path).unwrap(),
                "first copy's bytes",
                "the first one's file was removed or written over"
            );
        })
        .unwrap();
    }

    // [D] tmpfs root (runners repair batch 11: the same image was saved twice in one day, 61 s and 89 s): a staging file
    // is the artifact's stream, and the key names the artifact's content, so a second stage of the key finds the file and
    // saves nothing again; a file that is not as long as its item says is not used
    #[test]
    fn a_staging_file_of_a_key_is_used_again_while_it_is_whole() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let mut reg = Register::open(b, t.path()).unwrap();
            let k = ArtifactKey("e".repeat(64));
            let saves = std::cell::Cell::new(0u32);
            let save = |at: &Path| {
                saves.set(saves.get() + 1);
                eitri::replace_file(b, at, vec![7u8; 1000].as_slice())
                    .map_err(|e| villa::Error::io(format!("{e}")))
            };
            let of = Of {
                project: "p",
                variant: Variant::Gate,
                kind: "image",
                key: &k,
            };
            let first = stage(b, &mut reg, &of, &save, 9).unwrap();
            let again = stage(b, &mut reg, &of, &save, 10).unwrap();
            assert_eq!(saves.get(), 1, "the archive was saved again");
            assert_eq!(first, again);
            // a file cut short (a lost write) is made again
            eitri::replace_file(b, &first.path, vec![0u8; 10].as_slice()).unwrap();
            let third = stage(b, &mut reg, &of, &save, 11).unwrap();
            assert_eq!(saves.get(), 2);
            assert_eq!(third.total, 1000);
        })
        .unwrap();
    }
}
