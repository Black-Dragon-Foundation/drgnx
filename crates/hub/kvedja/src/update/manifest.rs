//! The build manifest (design §6.1, §6.4): `manifest.json` beside a build's `bin/` and `bundle/`, with the numbers that
//! tell one build from another and the sha256 of every file the install copies. `ratatoskr version --manifest DIR` writes
//! it from the binary itself, so what it says is what the binary is.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The manifest's file name.
pub const FILE: &str = "manifest.json";

/// The folders of a build the manifest hashes (`share/` holds the editor's icons).
const HASHED: [&str; 3] = ["bin", "bundle", "share"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub commit: String,
    pub build_id: String,
    pub hub_proto: u32,
    pub runner_proto: u32,
    pub records: u32,
    /// The schema number each store file kind has in this build.
    pub schemas: BTreeMap<String, u32>,
    /// The newest form of the state file that this build reads ([`runstav::install::FORM`]); 0: a build from before the
    /// state file, which opens the stores at number 0 only.
    #[serde(default)]
    pub state_form: u32,
    /// The sha256 of each file, by its path under the build's folder.
    pub sha256: BTreeMap<PathBuf, String>,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        // writing to a String cannot fail
        annall::done(write!(s, "{b:02x}"), "hex");
        s
    })
}

/// The sha256 of BYTES, as the manifest writes one.
pub(super) fn sha256_of(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The sha256 of the file at PATH, read in chunks.
fn hash_of(b: &saman::Blocking, path: &Path) -> villa::Result<String> {
    let mut file = eitri::open_read(b, path)?;
    let mut sum = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        sum.update(&buf[..n]);
    }
    Ok(hex(&sum.finalize()))
}

/// Every regular file under DIR/REL, as paths under DIR (links are not followed and not listed).
fn files_under(
    b: &saman::Blocking,
    dir: &Path,
    rel: &Path,
    out: &mut Vec<PathBuf>,
) -> villa::Result<()> {
    let Ok(entries) = eitri::fs::read_dir(b, dir.join(rel)) else {
        return Ok(());
    };
    for e in entries.flatten() {
        let name = rel.join(e.file_name());
        match e.file_type() {
            Ok(t) if t.is_dir() => files_under(b, dir, &name, out)?,
            Ok(t) if t.is_file() => out.push(name),
            _ => {}
        }
    }
    Ok(())
}

impl Manifest {
    /// The manifest of the build in DIR (`bin/`, `bundle/`), from this binary's own numbers: it describes the build it
    /// is part of, so it is the binary of DIR that runs this. BUILD_ID is the binary's (`ratatoskr::version::BUILD_ID`).
    pub fn compute(b: &saman::Blocking, dir: &Path, build_id: &str) -> villa::Result<Manifest> {
        let mut files = Vec::new();
        for part in HASHED {
            files_under(b, dir, Path::new(part), &mut files)?;
        }
        files.sort();
        let mut sha256 = BTreeMap::new();
        for f in files {
            let sum = hash_of(b, &dir.join(&f))?;
            sha256.insert(f, sum);
        }
        let schemas = urdr::schema::all()
            .map(|s| (s.file.to_string(), s.target()))
            .collect();
        Ok(Manifest {
            commit: crate::version::commit().to_string(),
            build_id: build_id.to_string(),
            hub_proto: crate::version::PROTO,
            runner_proto: hofr::PROTO_VERSION,
            records: crate::version::RECORDS,
            schemas,
            state_form: runstav::install::FORM,
            sha256,
        })
    }

    /// The manifest in DIR.
    pub fn read(b: &saman::Blocking, dir: &Path) -> villa::Result<Manifest> {
        let file = dir.join(FILE);
        let text = eitri::fs::read_to_string(b, &file)
            .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))?;
        serde_json::from_str(&text)
            .map_err(|e| villa::Error::invalid(format!("{}: {e}", file.display())))
    }

    /// The manifest written in DIR.
    pub fn write(&self, b: &saman::Blocking, dir: &Path) -> villa::Result<()> {
        let text =
            serde_json::to_string_pretty(self).map_err(|e| villa::Error::invalid(e.to_string()))?;
        eitri::fs::write(b, dir.join(FILE), text)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dir.join(FILE).display())))
    }

    /// Every file the manifest lists is in DIR with its sha256; one byte changed, or one file missing, is an error that
    /// names the file.
    pub fn verify(&self, b: &saman::Blocking, dir: &Path) -> villa::Result<()> {
        for (rel, want) in &self.sha256 {
            let path = dir.join(rel);
            let got = hash_of(b, &path).map_err(|e| {
                villa::Error::invalid(format!("{} cannot be read: {e}", rel.display()))
            })?;
            if &got != want {
                return Err(villa::Error::invalid(format!(
                    "{} is not the file of this build (its sha256 differs)",
                    rel.display()
                )));
            }
        }
        Ok(())
    }
}

/// Where the runner bundle of the build that EXE is part of is: `bundle/` beside the build's `bin/` (or beside the
/// folder a development build runs from). The link is followed first, so the install's stable path
/// (`bin/ratatoskr -> ../current/bin/ratatoskr`) finds the bundle of the version `current` names, on Linux and on macOS.
pub fn bundle_beside(b: &saman::Blocking, exe: &Path) -> PathBuf {
    let real = eitri::fs::canonicalize(b, exe).unwrap_or_else(|_| exe.to_path_buf());
    real.parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("bundle"), |d| d.join("bundle"))
}

/// Why a hub that runs build COMMIT with runner protocol RUNNER_PROTO cannot hand MANIFEST's bundle to a runner: the
/// bundle is of another build. None: it is the hub's own, or the hub runs from a development tree that has no manifest.
pub fn foreign_reason(
    manifest: Option<&Manifest>,
    commit: &str,
    runner_proto: u32,
) -> Option<String> {
    let m = manifest?;
    if m.commit != commit || m.runner_proto != runner_proto {
        return Some(format!(
            "the hub's bundle is not its own build (bundle {} proto {}, hub {commit} proto {runner_proto}): run drgnx update",
            m.commit, m.runner_proto
        ));
    }
    None
}

/// What the runners' registry is given for the hub that runs the binary EXE (build COMMIT, runner protocol
/// RUNNER_PROTO): where its bundle is, and why that bundle is not its own (none when it is, or there is no manifest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleSet {
    pub dir: PathBuf,
    pub foreign: Option<String>,
}

pub fn bundle_set(b: &saman::Blocking, exe: &Path, commit: &str, runner_proto: u32) -> BundleSet {
    let dir = bundle_beside(b, exe);
    let manifest = dir.parent().and_then(|d| Manifest::read(b, d).ok());
    BundleSet {
        foreign: foreign_reason(manifest.as_ref(), commit, runner_proto),
        dir,
    }
}

/// [`bundle_set`] for this process.
pub fn own_bundle_set(b: &saman::Blocking, exe: &Path) -> BundleSet {
    bundle_set(b, exe, crate::version::commit(), hofr::PROTO_VERSION)
}

/// [`foreign_reason`] for this process: the manifest beside the running binary.
pub fn own_bundle_reason(b: &saman::Blocking) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    own_bundle_set(b, &exe).foreign
}
