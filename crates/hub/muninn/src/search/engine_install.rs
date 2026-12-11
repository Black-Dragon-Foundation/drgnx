//! The local engine's install (MP-20): this machine's pinned llama.cpp release asset ([`hrafn_embed::ENGINES`]),
//! downloaded only with a consent that names it and its size, checked by its sum, and unpacked into a folder of its own.
//!
//! The archive lands as `<dir>/<file>.part`. A sum that does not match keeps the `.part` and says where (a download
//! that is off can be looked at; the next install fetches it over). A good archive is unpacked into `<dir>/bin.new` by
//! the hub's safe unpackers (`zip`, or `tar` and `flate2`): only files, folders and links that stay inside, no entry
//! absolute or climbing, no name twice, sizes bounded. `llama-server` is made executable, the folder becomes
//! `<dir>/bin`, the archive goes, and only then is [`MARKER`] written, so [`installed`] never sees half an install.

use super::download::{Consent, DownloadError, fetch_one};
use hrafn_embed::{EngineAsset, GgufSpec, ModelFile};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use stofn::unpack::Limits;

/// The file in an engine's folder that says its asset was unpacked whole: the asset's sum.
pub const MARKER: &str = ".installed";

/// `<cache>/engines/<asset id>`.
pub fn dir_for(cache: &Path, asset: &EngineAsset) -> PathBuf {
    cache.join("engines").join(asset.id())
}

/// Where SPEC's GGUF lives under the models folder MODELS: `<models>/<id>/<file>`.
pub fn gguf_path(models: &Path, spec: &GgufSpec) -> PathBuf {
    models.join(spec.id).join(spec.file)
}

/// Where ASSET's `llama-server` lives once installed in DIR.
pub fn exe_path(asset: &EngineAsset, dir: &Path) -> PathBuf {
    dir.join("bin").join(asset.binary)
}

/// `llama-server` of ASSET in DIR, when the asset was unpacked whole there: the download's own check, so a download
/// asked again skips what it holds. Whether the engine may run is the install row's, never this.
pub fn installed(b: &saman::Blocking, asset: &EngineAsset, dir: &Path) -> Option<PathBuf> {
    let mark = eitri::fs::read_to_string(b, dir.join(MARKER)).ok()?;
    if mark.trim() != asset.sha256 {
        return None;
    }
    let exe = exe_path(asset, dir);
    eitri::fs::is_file(b, &exe).then_some(exe)
}

/// ASSET from the folder FROM (its archive, and its runtime's, as the download names them) into DIR: each checked by its
/// sum, then unpacked as a download is.
pub async fn import(
    asset: &EngineAsset,
    from: &Path,
    dir: &Path,
) -> Result<PathBuf, super::install::ImportError> {
    let mut files = vec![ModelFile {
        name: asset.file_name(),
        sha256: asset.sha256,
        bytes: asset.bytes,
    }];
    if let Some(rt) = asset.runtime {
        files.push(ModelFile {
            name: rt.file_name(),
            sha256: rt.sha256,
            bytes: rt.bytes,
        });
    }
    let (asset, from, dir) = (*asset, from.to_path_buf(), dir.to_path_buf());
    crate::clock::blocking(move |b| {
        for f in &files {
            super::install::place(b, &from, &dir, f)?;
        }
        unpack(b, &asset, &dir).map_err(|e| super::install::ImportError::Io(format!("{e:?}")))
    })
    .await
    .map_err(|e| super::install::ImportError::Io(e.to_string()))?
}

/// ASSET into DIR with CONSENT (it names the asset and its bytes): the path of its `llama-server`.
pub async fn install(
    asset: &EngineAsset,
    consent: &Consent,
    dir: &Path,
) -> Result<PathBuf, DownloadError> {
    install_with(asset, consent, dir, &|_| {}).await
}

/// [`install`], PROGRESS given the archive's bytes held.
pub async fn install_with(
    asset: &EngineAsset,
    consent: &Consent,
    dir: &Path,
    progress: &(dyn Fn(u64) + Sync),
) -> Result<PathBuf, DownloadError> {
    if consent.model != asset.id() || consent.bytes != asset.total_bytes() {
        return Err(DownloadError::NoConsent);
    }
    let (a, at) = (*asset, dir.to_owned());
    let there = crate::clock::blocking(move |b| installed(b, &a, &at))
        .await
        .map_err(|e| {
            tracing::warn!("engine install: {e}");
            DownloadError::Disk
        })?;
    if let Some(exe) = there {
        progress(asset.total_bytes());
        return Ok(exe);
    }
    let url = asset.url.parse().map_err(|_| DownloadError::Http(400))?;
    let file = ModelFile {
        name: asset.file_name(),
        sha256: asset.sha256,
        bytes: asset.bytes,
    };
    fetch_one(url, dir, &file, true, progress).await?;
    if let Some(rt) = asset.runtime {
        let url = rt.url.parse().map_err(|_| DownloadError::Http(400))?;
        let file = ModelFile {
            name: rt.file_name(),
            sha256: rt.sha256,
            bytes: rt.bytes,
        };
        let base = asset.bytes;
        fetch_one(url, dir, &file, true, &|have| progress(base + have)).await?;
    }
    let (asset, dir) = (*asset, dir.to_path_buf());
    crate::clock::blocking(move |b| unpack(b, &asset, &dir))
        .await
        .map_err(|e| DownloadError::Archive(e.to_string()))?
}

/// The verified archive in DIR unpacked into `DIR/bin`, its server made executable, the archive removed and the marker
/// written last.
fn unpack(b: &saman::Blocking, asset: &EngineAsset, dir: &Path) -> Result<PathBuf, DownloadError> {
    let disk = |e: std::io::Error| {
        tracing::warn!("engine install: {e}");
        DownloadError::Disk
    };
    let archive = dir.join(asset.file_name());
    let (staging, bin) = (dir.join("bin.new"), dir.join("bin"));
    if eitri::fs::present(b, &staging) {
        eitri::fs::remove_dir_all(b, &staging).map_err(disk)?;
    }
    eitri::fs::create_dir_all(b, &staging).map_err(disk)?;
    // a CUDA runtime unpacks to a few GiB (cuBLAS alone is over one)
    let limits = Limits {
        entry: 2 << 30,
        unpacked: 6 << 30,
        ..Limits::default()
    };
    let unpack_one = |file: &str| {
        let path = dir.join(file);
        if file.ends_with(".zip") {
            stofn::unpack::unpack(b, &path, &staging, limits)
        } else {
            stofn::unpack::unpack_tgz(b, &path, &staging, limits, None)
        }
        .map_err(|e| format!("{file}: {e}"))
    };
    let mut unpacked = unpack_one(asset.file_name());
    if unpacked.is_ok()
        && let Some(rt) = asset.runtime
    {
        unpacked = unpack_one(rt.file_name());
    }
    if let Err(e) = unpacked {
        annall::done(
            eitri::fs::remove_dir_all(b, &staging),
            "std::fs::remove_dir_all",
        );
        return Err(DownloadError::Archive(e));
    }
    let exe = staging.join(asset.binary);
    if !eitri::fs::symlink_metadata(b, &exe).is_ok_and(|m| m.is_file()) {
        annall::done(
            eitri::fs::remove_dir_all(b, &staging),
            "std::fs::remove_dir_all",
        );
        return Err(DownloadError::Archive(format!(
            "{} holds no {}",
            asset.file_name(),
            asset.binary
        )));
    }
    eitri::fs::set_permissions(b, &exe, std::fs::Permissions::from_mode(0o755)).map_err(disk)?;
    annall::done(
        eitri::fs::remove_file(b, dir.join(MARKER)),
        "std::fs::remove_file",
    );
    if eitri::fs::present(b, &bin) {
        eitri::fs::remove_dir_all(b, &bin).map_err(disk)?;
    }
    eitri::fs::rename(b, &staging, &bin).map_err(disk)?;
    eitri::fs::remove_file(b, &archive).map_err(disk)?;
    if let Some(rt) = asset.runtime {
        eitri::fs::remove_file(b, dir.join(rt.file_name())).map_err(disk)?;
    }
    eitri::fs::write(b, dir.join(MARKER), asset.sha256).map_err(disk)?;
    Ok(bin.join(asset.binary))
}
