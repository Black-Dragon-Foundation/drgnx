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
}

/// The size of the files MANIFEST lists in DIR.
pub fn size_of(manifest: &Manifest, dir: &Path) -> u64 {
    manifest
        .sha256
        .keys()
        .filter_map(|rel| std::fs::metadata(dir.join(rel)).ok())
        .map(|m| m.len())
        .sum()
}

fn made(path: &Path) -> villa::Result<()> {
    std::fs::create_dir_all(path).map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))
}

/// The build in FROM as a version of LAYOUT. ASK is `<bin> version --json` of a binary: the staged one must say it is the
/// commit and build the manifest names, with the manifest's runner protocol.
///
/// A version of that name that is there already and passes the checks is kept as it is (an update that ran twice).
pub fn stage(
    layout: &Layout,
    from: &Path,
    ask: &dyn Fn(&Path) -> villa::Result<Value>,
) -> villa::Result<Staged> {
    let manifest = Manifest::read(from)?;
    // the files of FROM are the build the manifest names, whatever else FROM holds
    manifest.verify(from)?;
    let id = version_id(&manifest.commit, &manifest.build_id);
    let dest = layout.version(&id);
    if dest.is_dir() && judged(&manifest, &dest, ask).is_ok() {
        return Ok(Staged {
            bytes: size_of(&manifest, &dest),
            id,
            dir: dest,
        });
    }
    let new = layout.staging(&id);
    if new.exists() {
        std::fs::remove_dir_all(&new)
            .map_err(|e| villa::Error::io(format!("{}: {e}", new.display())))?;
    }
    made(&new)?;
    let copied = copy_and_judge(&manifest, from, &new, ask);
    if let Err(e) = copied {
        // a half version never stays: the next update starts from nothing
        annall::done(std::fs::remove_dir_all(&new), "stage cleanup");
        return Err(e);
    }
    if dest.exists() {
        // a version of this name that failed its checks is no use
        std::fs::remove_dir_all(&dest)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dest.display())))?;
    }
    eitri::rename_dir(&new, &dest)?;
    Ok(Staged {
        bytes: size_of(&manifest, &dest),
        id,
        dir: dest,
    })
}

/// Every file of MANIFEST copied from FROM into NEW, then NEW judged.
fn copy_and_judge(
    manifest: &Manifest,
    from: &Path,
    new: &Path,
    ask: &dyn Fn(&Path) -> villa::Result<Value>,
) -> villa::Result<()> {
    for rel in manifest.sha256.keys() {
        let to = new.join(rel);
        if let Some(parent) = to.parent() {
            made(parent)?;
        }
        hlaup::copy(&from.join(rel), &to)
            .map_err(|e| villa::Error::io(format!("{}: {e}", rel.display())))?;
    }
    hlaup::copy(&from.join(manifest::FILE), &new.join(manifest::FILE))
        .map_err(|e| villa::Error::io(format!("{}: {e}", manifest::FILE)))?;
    judged(manifest, new, ask)?;
    std::fs::File::open(new)
        .and_then(|d| d.sync_all())
        .map_err(|e| villa::Error::io(format!("{}: {e}", new.display())))
}

/// DIR holds the build MANIFEST names: every sha256, and the binary says the same commit, build and runner protocol.
fn judged(
    manifest: &Manifest,
    dir: &Path,
    ask: &dyn Fn(&Path) -> villa::Result<Value>,
) -> villa::Result<()> {
    manifest.verify(dir)?;
    let said = ask(&dir.join("bin").join("ratatoskr"))?;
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
