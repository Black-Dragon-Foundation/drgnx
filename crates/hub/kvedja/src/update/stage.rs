//! Step 4 of the update: a build copied into `versions/<id>.new/`, every sha256 checked, the new binary asked what it is,
//! the folder synced and renamed to `versions/<id>/` (design §6.2). Nothing of the install changes before the rename, and
//! a rename is all that gives the version its name.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::manifest::{self, Manifest};
use super::swap::{Layout, version_id};

/// A version in `versions/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub id: String,
    pub dir: PathBuf,
    /// What its files take, bytes.
    pub bytes: u64,
    /// The commit its manifest names, in full: the object id, whatever the user typed to choose it.
    pub commit: String,
}

/// The size of the files MANIFEST lists in DIR.
pub fn size_of(b: &saman::Blocking, manifest: &Manifest, dir: &Path) -> u64 {
    manifest
        .sha256
        .keys()
        .filter_map(|rel| eitri::fs::metadata(b, dir.join(rel)).ok())
        .map(|m| m.len())
        .sum()
}

fn made(b: &saman::Blocking, path: &Path) -> villa::Result<()> {
    eitri::fs::create_dir_all(b, path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))
}

/// The build in FROM as a version of LAYOUT. ASK is `<bin> version --json` of a binary: the staged one must say it is the
/// commit and build the manifest names, with the manifest's runner protocol.
///
/// A version of that name that is there already and passes the checks is kept as it is (an update that ran twice).
pub fn stage(
    b: &saman::Blocking,
    layout: &Layout,
    from: &Path,
    ask: &dyn Fn(&Path) -> villa::Result<Value>,
) -> villa::Result<Staged> {
    let manifest = Manifest::read(b, from)?;
    // the files of FROM are the build the manifest names, whatever else FROM holds
    manifest.verify(b, from)?;
    let id = version_id(&manifest.commit, &manifest.build_id);
    let dest = layout.version(&id);
    if eitri::fs::is_dir(b, &dest) && judged(b, &manifest, &dest, ask).is_ok() {
        return Ok(Staged {
            bytes: size_of(b, &manifest, &dest),
            commit: manifest.commit.clone(),
            id,
            dir: dest,
        });
    }
    let new = layout.staging(&id);
    if eitri::fs::present(b, &new) {
        eitri::fs::remove_dir_all(b, &new)
            .map_err(|e| villa::Error::io(format!("{}: {e}", new.display())))?;
    }
    made(b, &new)?;
    let copied = copy_and_judge(b, &manifest, from, &new, ask);
    if let Err(e) = copied {
        // a half version never stays: the next update starts from nothing
        annall::done(eitri::fs::remove_dir_all(b, &new), "stage cleanup");
        return Err(e);
    }
    if eitri::fs::present(b, &dest) {
        // a version of this name that failed its checks is no use
        eitri::fs::remove_dir_all(b, &dest)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dest.display())))?;
    }
    eitri::rename_dir(b, &new, &dest)?;
    // the record may name this version next: its files and its name are on the disk first
    super::folders::flush(b, &dest)?;
    Ok(Staged {
        bytes: size_of(b, &manifest, &dest),
        commit: manifest.commit.clone(),
        id,
        dir: dest,
    })
}

/// The first update of an install made before `versions/`: `bin/ratatoskr` is a file and `bundle/` stands beside it, and
/// no `current` names a version. The old binary and bundle are kept as a version and made current, so the update that
/// follows makes them `previous` (`update --back` and a rollback need one). Returns the new version's id; none when the
/// install is not flat. The user's own `.bak-*` copies in `bundle/` are not part of it, and nothing is removed.
///
/// ASK is `<bin> version --json`: the old build's own answer names its version, and a build that cannot say is `flat`.
pub fn adopt_flat(
    b: &saman::Blocking,
    layout: &Layout,
    ask: &dyn Fn(&Path) -> villa::Result<Value>,
) -> villa::Result<Option<String>> {
    let bin = layout.root.join("bin").join(super::swap::OLD_PROGRAM);
    if layout.current_id(b).is_some()
        || !eitri::fs::symlink_metadata(b, &bin).is_ok_and(|m| m.is_file())
    {
        return Ok(None);
    }
    let said = ask(&bin).unwrap_or(Value::Null);
    let text = |k: &str| {
        said.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("flat")
            .to_string()
    };
    let (commit, build_id) = (text("commit"), text("build_id"));
    let id = version_id(&commit, &build_id);
    let (dest, new) = (layout.version(&id), layout.staging(&id));
    if eitri::fs::present(b, &new) {
        eitri::fs::remove_dir_all(b, &new)
            .map_err(|e| villa::Error::io(format!("{}: {e}", new.display())))?;
    }
    made(b, &new.join("bin"))?;
    let copied = copy_flat(b, layout, &bin, &new).and_then(|()| {
        let mut m = Manifest::compute(b, &new, &build_id)?;
        m.commit = commit;
        // a build from before `versions/` reads no record of the store folders
        m.state_form = 0;
        if let Some(p) = said.get("runner_proto").and_then(Value::as_u64) {
            m.runner_proto = u32::try_from(p).unwrap_or(m.runner_proto);
        }
        m.write(b, &new)
    });
    if let Err(e) = copied {
        annall::done(eitri::fs::remove_dir_all(b, &new), "adopt cleanup");
        return Err(e);
    }
    if eitri::fs::present(b, &dest) {
        eitri::fs::remove_dir_all(b, &dest)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dest.display())))?;
    }
    eitri::rename_dir(b, &new, &dest)?;
    super::folders::flush(b, &dest)?;
    super::swap::swap(b, layout, &id)?;
    Ok(Some(id))
}

/// The flat install's binary BIN and its `bundle/` copied into NEW (a version folder being made).
fn copy_flat(b: &saman::Blocking, layout: &Layout, bin: &Path, new: &Path) -> villa::Result<()> {
    let program = Path::new("bin").join(super::swap::OLD_PROGRAM);
    hlaup::copy(b, bin, &new.join(&program))
        .map_err(|e| villa::Error::io(format!("{}: {e}", program.display())))?;
    copy_tree(b, &layout.root.join("bundle"), &new.join("bundle"))
}

/// The files under FROM copied to TO, a name with `.bak-` in it left out (a backup the user made by hand); links are
/// not followed. No FROM: nothing to copy.
fn copy_tree(b: &saman::Blocking, from: &Path, to: &Path) -> villa::Result<()> {
    let Ok(entries) = eitri::fs::read_dir(b, from) else {
        return Ok(());
    };
    for e in entries.flatten() {
        let name = e.file_name();
        if name.to_string_lossy().contains(".bak-") {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            made(b, &dst)?;
            copy_tree(b, &src, &dst)?;
        } else if kind.is_file() {
            made(b, to)?;
            hlaup::copy(b, &src, &dst)
                .map_err(|e| villa::Error::io(format!("{}: {e}", src.display())))?;
        }
    }
    Ok(())
}

/// Every file of MANIFEST copied from FROM into NEW, then NEW judged.
fn copy_and_judge(
    b: &saman::Blocking,
    manifest: &Manifest,
    from: &Path,
    new: &Path,
    ask: &dyn Fn(&Path) -> villa::Result<Value>,
) -> villa::Result<()> {
    for rel in manifest.sha256.keys() {
        let to = new.join(rel);
        if let Some(parent) = to.parent() {
            made(b, parent)?;
        }
        hlaup::copy(b, &from.join(rel), &to)
            .map_err(|e| villa::Error::io(format!("{}: {e}", rel.display())))?;
    }
    hlaup::copy(b, &from.join(manifest::FILE), &new.join(manifest::FILE))
        .map_err(|e| villa::Error::io(format!("{}: {e}", manifest::FILE)))?;
    judged(b, manifest, new, ask)?;
    eitri::sync::dir(b, new).map_err(|e| villa::Error::io(format!("{}: {e}", new.display())))
}

/// DIR holds the build MANIFEST names: every sha256, and the binary says the same commit, build and runner protocol.
fn judged(
    b: &saman::Blocking,
    manifest: &Manifest,
    dir: &Path,
    ask: &dyn Fn(&Path) -> villa::Result<Value>,
) -> villa::Result<()> {
    manifest.verify(b, dir)?;
    let said = ask(&dir.join("bin").join(super::swap::program_in(manifest)))?;
    let text = |k: &str| said.get(k).and_then(Value::as_str).unwrap_or("");
    if text("commit") != manifest.commit || text("build_id") != manifest.build_id {
        return Err(villa::Error::invalid(format!(
            "the staged binary says it is {} ({}), not {} ({})",
            text("commit"),
            text("build_id"),
            manifest.commit,
            manifest.build_id
        )));
    }
    if said.get("runner_proto").and_then(Value::as_u64) != Some(u64::from(manifest.runner_proto)) {
        return Err(villa::Error::invalid(format!(
            "the staged binary speaks runner protocol {}, the manifest says {}",
            said.get("runner_proto").unwrap_or(&Value::Null),
            manifest.runner_proto
        )));
    }
    Ok(())
}
