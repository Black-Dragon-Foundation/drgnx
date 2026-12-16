//! `drgnx browser install`: a Chrome for Testing headless shell, downloaded over HTTPS, checked against a digest that
//! drgnx ships, unpacked safely and moved into place whole.
//!
//! Chrome for Testing publishes download URLs and no digests, so drgnx carries its own table (`pins.json`: a version,
//! its release date and a sha256 per platform) and installs only a version in it.  The table is refreshed with each
//! drgnx release.  Nothing runs this but the command: no hub path, no timer, no prompt.
//!
//! The install is atomic: everything happens in `<data>/browsers/V.partial/`, which is replaced when it is found, and a
//! failure of any kind removes it.  `V/` appears only by a rename of a complete `V.partial/` that holds
//! `installed.json`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bifrost::upstream::{Upstream, UpstreamOpts};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::resolve::{InstalledFile, browsers_dir, version_key};

/// The shipped table.
const PINS: &str = include_str!("pins.json");

/// The headless shell's file inside the archive's one folder.
const BINARY: &str = "chrome-headless-shell";

/// How long the server may stay silent mid-download.
const STALL: Duration = Duration::from_secs(60);

/// One pinned version.
#[derive(Clone, Debug, Deserialize)]
pub struct Pin {
    pub version: String,
    /// The day it was released (`YYYY-MM-DD`): the doctor's age warning counts from here.
    pub released: String,
    pub platforms: BTreeMap<String, PlatformPin>,
}

/// One platform's download.  A null digest means the platform is not pinned yet: it cannot be installed.
#[derive(Clone, Debug, Deserialize)]
pub struct PlatformPin {
    pub url: String,
    pub sha256: Option<String>,
}

/// The shipped pins (test builds: `DRGNX_TEST_PINS` names a file that replaces them).
pub fn pins(b: &saman::Blocking) -> Vec<Pin> {
    if let Some(path) = pins_override() {
        let text = eitri::fs::read_to_string(b, path).expect("DRGNX_TEST_PINS is readable");
        return serde_json::from_str(&text).expect("DRGNX_TEST_PINS is a pin table");
    }
    serde_json::from_str(PINS).expect("pins.json is a pin table")
}

/// The file that replaces the shipped table: only a test build reads `DRGNX_TEST_PINS`.  The read stays in [`pins`], so
/// that its token is used in a shipped build too.
#[cfg(feature = "test-hooks")]
fn pins_override() -> Option<PathBuf> {
    std::env::var_os("DRGNX_TEST_PINS").map(PathBuf::from)
}

#[cfg(not(feature = "test-hooks"))]
fn pins_override() -> Option<PathBuf> {
    None
}

/// This machine's key in the table, when drgnx has one for it.
pub fn platform_key() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("macos", "aarch64") => Some("mac-arm64"),
        ("macos", "x86_64") => Some("mac-x64"),
        _ => None,
    }
}

/// Where the archive comes from.
#[derive(Clone, Debug)]
pub(crate) enum Base {
    /// The pin's URL, which must be https.
    Pinned,
    /// Tests and test builds: `<dir>/<version>/<platform>/<file name of the URL>` on disk.
    #[cfg(any(test, feature = "test-hooks"))]
    Dir(PathBuf),
    /// Tests: the pin's URL with any scheme (a local server).
    #[cfg(test)]
    PlainHttp,
}

/// A finished install.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Installed {
    pub version: String,
    pub released: String,
    pub dir: PathBuf,
    pub binary: PathBuf,
    pub sha256: String,
    /// It was there already; nothing was downloaded.
    pub already: bool,
}

pub(crate) use stofn::unpack::{InstallError, Limits, io_err, unpack};

/// The folder an install unpacks into: [`Partial::discard`] removes it, [`Partial::keep`] lets it stay. A drop that
/// has neither removes it only while the thread unwinds from a panic; the next install replaces a leftover.
struct Partial {
    dir: PathBuf,
    armed: bool,
}

impl Partial {
    fn keep(mut self) {
        self.armed = false;
    }

    /// The folder removed, on the blocking class.
    async fn discard(mut self) {
        self.armed = false;
        let dir = self.dir.clone();
        match on_pool(move |b| eitri::fs::remove_dir_all(b, &dir).map_err(|e| io_err(&dir, e)))
            .await
        {
            Ok(()) => {}
            Err(e) => tracing::debug!(error = %e, "the partial install's folder was not removed"),
        }
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if self.armed {
            saman::unwinding(|b| {
                annall::done(
                    eitri::fs::remove_dir_all(b, &self.dir),
                    "fs::remove_dir_all",
                );
            });
        }
    }
}

/// Install the newest pinned version, or VERSION when it is pinned, under DATA_DIR.  LOG gets one line before the
/// download starts.
pub async fn install(
    data_dir: &Path,
    version: Option<&str>,
    log: &dyn Fn(&str),
) -> Result<Installed, InstallError> {
    #[cfg(feature = "test-hooks")]
    let base = std::env::var_os("DRGNX_TEST_CFT_BASE")
        .and_then(|b| b.into_string().ok())
        .map_or(Base::Pinned, |b| {
            Base::Dir(PathBuf::from(b.strip_prefix("file://").unwrap_or(&b)))
        });
    #[cfg(not(feature = "test-hooks"))]
    let base = Base::Pinned;
    // the pins may come from a file (test builds): read on the blocking `FS` class
    let pins = saman::blocking::FS
        .run("kanna-pins", pins)
        .await
        .map_err(|e| InstallError::Io(e.to_string()))?;
    install_with(data_dir, &pins, version, &base, Limits::default(), log).await
}

pub(crate) async fn install_with(
    data_dir: &Path,
    pins: &[Pin],
    version: Option<&str>,
    base: &Base,
    limits: Limits,
    log: &dyn Fn(&str),
) -> Result<Installed, InstallError> {
    let platform =
        platform_key().ok_or_else(|| InstallError::PlatformNotPinned("this one".into()))?;
    let pin = choose(pins, version)?;
    let plat = pin
        .platforms
        .get(platform)
        .ok_or_else(|| InstallError::PlatformNotPinned(platform.into()))?;
    let expected = plat
        .sha256
        .as_deref()
        .map(str::to_ascii_lowercase)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| InstallError::PlatformNotPinned(platform.into()))?;
    let root = browsers_dir(data_dir);
    let dir = root.join(&pin.version);
    let installed_json = dir.join("installed.json");
    if let Ok(text) = eitri::fs::read_to_string_async(&installed_json).await
        && let Ok(file) = serde_json::from_str::<InstalledFile>(&text)
    {
        return Ok(Installed {
            binary: dir.join(&file.binary),
            version: file.version,
            released: file.released,
            dir,
            sha256: file.sha256,
            already: true,
        });
    }

    let partial = root.join(format!("{}.partial", pin.version));
    let (r2, p2) = (root.clone(), partial.clone());
    let guard = on_pool(move |b| {
        eitri::fs::create_dir_all(b, &r2).map_err(|e| io_err(&r2, e))?;
        eitri::fs::set_permissions(b, &r2, fs::Permissions::from_mode(0o700))
            .map_err(|e| io_err(&r2, e))?;
        // a leftover of an earlier try is ours to replace (a link is removed, never followed)
        match eitri::fs::symlink_metadata(b, &p2) {
            Ok(m) if m.is_dir() => eitri::fs::remove_dir_all(b, &p2).map_err(|e| io_err(&p2, e))?,
            Ok(_) => eitri::fs::remove_file(b, &p2).map_err(|e| io_err(&p2, e))?,
            Err(_) => {}
        }
        eitri::fs::create_dir(b, &p2).map_err(|e| io_err(&p2, e))?;
        Ok(Partial {
            dir: p2,
            armed: true,
        })
    })
    .await?;

    let fetched = async {
        log(&format!(
            "downloading chrome-headless-shell {} for {platform}",
            pin.version
        ));
        let zip_path = partial.join("download.zip");
        let got = download(&plat.url, &pin.version, platform, base, &zip_path, limits).await?;
        if got != expected {
            return Err(InstallError::DigestMismatch {
                expected: expected.clone(),
                got,
            });
        }
        let binary_rel = format!("{}/{BINARY}", file_stem(&plat.url));
        let file = InstalledFile {
            version: pin.version.clone(),
            released: pin.released.clone(),
            sha256: expected.clone(),
            at: crate::clock::wall()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            binary: binary_rel.clone(),
        };
        let (partial2, dir2, rel2) = (partial.clone(), dir.clone(), binary_rel.clone());
        on_pool(move |b| {
            // the browser is run from these files: their write descriptors kept out of the hub's other forks (hlaup)
            hlaup::private_fds(b, |b| unpack(b, &zip_path, &partial2, limits))
                .map_err(|e| io_err(&partial2, e))??;
            eitri::fs::remove_file(b, &zip_path).map_err(|e| io_err(&zip_path, e))?;
            finish(b, &partial2, &dir2, &rel2, &file)
        })
        .await?;
        Ok(binary_rel)
    }
    .await;
    // the leftover folder goes at the end of a failed install: explicit, never a drop's
    let binary_rel = match fetched {
        Ok(rel) => rel,
        Err(e) => {
            guard.discard().await;
            return Err(e);
        }
    };
    guard.keep();
    Ok(Installed {
        binary: dir.join(binary_rel),
        version: pin.version.clone(),
        released: pin.released.clone(),
        dir,
        sha256: expected,
        already: false,
    })
}

/// F on the blocking pool: the install's file work never runs on the hub's async threads.
async fn on_pool<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> Result<T, InstallError> + Send + 'static,
) -> Result<T, InstallError> {
    crate::clock::blocking(f)
        .await
        .map_err(|e| InstallError::Io(e.to_string()))?
}

/// The unpacked PARTIAL becomes DIR: its binary is checked and made executable, the marker FILE written, an earlier
/// crash's folder replaced, the whole moved into place.
fn finish(
    b: &saman::Blocking,
    partial: &Path,
    dir: &Path,
    binary_rel: &str,
    file: &InstalledFile,
) -> Result<(), InstallError> {
    let binary = partial.join(binary_rel);
    match eitri::fs::symlink_metadata(b, &binary) {
        Ok(m) if m.is_file() => {}
        _ => {
            return Err(InstallError::Archive(format!(
                "the archive has no {binary_rel}"
            )));
        }
    }
    eitri::fs::set_permissions(b, &binary, fs::Permissions::from_mode(0o755))
        .map_err(|e| io_err(&binary, e))?;
    let text = serde_json::to_string_pretty(file).expect("installed.json serializes");
    let marker = partial.join("installed.json");
    // the archive may not carry the marker: only a finished install has one
    if eitri::fs::symlink_metadata(b, &marker).is_ok() {
        return Err(InstallError::Unsafe(
            "the archive has an installed.json".into(),
        ));
    }
    eitri::fs::write(b, &marker, text).map_err(|e| io_err(&marker, e))?;
    // a folder without a marker is an earlier crash's; it is not an install
    if eitri::fs::symlink_metadata(b, dir).is_ok() {
        eitri::fs::remove_dir_all(b, dir).map_err(|e| io_err(dir, e))?;
    }
    eitri::fs::rename(b, partial, dir).map_err(|e| io_err(dir, e))?;
    Ok(())
}

/// The pin to install: the newest, or the one named VERSION.
fn choose<'a>(pins: &'a [Pin], version: Option<&str>) -> Result<&'a Pin, InstallError> {
    let pinned = || pins.iter().map(|p| p.version.clone()).collect::<Vec<_>>();
    match version {
        Some(v) => pins
            .iter()
            .find(|p| p.version == v)
            .ok_or_else(|| InstallError::NotPinned {
                asked: v.into(),
                pinned: pinned(),
            }),
        None => pins
            .iter()
            .filter_map(|p| Some((version_key(&p.version)?, p)))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, p)| p)
            .ok_or_else(|| InstallError::NotPinned {
                asked: "newest".into(),
                pinned: pinned(),
            }),
    }
}

/// The last segment of URL without `.zip`: the archive's one top folder.
fn file_stem(url: &str) -> String {
    let name = url.rsplit('/').next().unwrap_or(url);
    name.strip_suffix(".zip").unwrap_or(name).to_string()
}

/// Writes the archive to PATH and hashes it as it comes; the sha256 as lower-case hex.
struct Sink {
    file: File,
    hasher: Sha256,
    written: u64,
    max: u64,
}

impl Sink {
    fn push(&mut self, chunk: &[u8]) -> Result<(), InstallError> {
        self.written += chunk.len() as u64;
        if self.written > self.max {
            return Err(InstallError::TooLarge(format!(
                "the download passed {} bytes",
                self.max
            )));
        }
        self.hasher.update(chunk);
        self.file
            .write_all(chunk)
            .map_err(|e| InstallError::Io(format!("writing the download: {e}")))
    }

    fn finish(self) -> String {
        self.hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

async fn download(
    url: &str,
    version: &str,
    platform: &str,
    base: &Base,
    to: &Path,
    limits: Limits,
) -> Result<String, InstallError> {
    let file = eitri::create_exclusive_async(to, 0o600)
        .await
        .map_err(std::io::Error::from)
        .map_err(|e| io_err(to, e))?;
    let mut sink = Sink {
        file,
        hasher: Sha256::new(),
        written: 0,
        max: limits.download,
    };
    let _only_when_used_elsewhere = (&version, &platform);
    #[cfg(any(test, feature = "test-hooks"))]
    if let Base::Dir(dir) = base {
        let path = dir
            .join(version)
            .join(platform)
            .join(url.rsplit('/').next().unwrap_or(url));
        sink = on_pool(move |b| {
            use std::io::Read;
            let mut src = eitri::fs::open(b, &path).map_err(|e| io_err(&path, e))?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = src.read(&mut buf).map_err(|e| io_err(&path, e))?;
                if n == 0 {
                    break;
                }
                sink.push(&buf[..n])?;
            }
            Ok(sink)
        })
        .await?;
    } else {
        over_http(url, plain(base), &mut sink, limits).await?;
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    over_http(url, plain(base), &mut sink, limits).await?;
    sink.file = eitri::sync::file_async(sink.file)
        .await
        .map_err(|e| InstallError::Io(format!("writing the download: {e}")))?;
    Ok(sink.finish())
}

/// URL's body into the new file TO, over https only, hashed as it comes: its sha256 as lower-case hex.  Debug: Install
/// Adapter's downloads (`debug/install.rs`) go through here too.
pub async fn fetch(url: &str, to: &Path, limits: Limits) -> Result<String, InstallError> {
    let file = eitri::create_exclusive_async(to, 0o600)
        .await
        .map_err(std::io::Error::from)
        .map_err(|e| io_err(to, e))?;
    let mut sink = Sink {
        file,
        hasher: Sha256::new(),
        written: 0,
        max: limits.download,
    };
    over_http(url, false, &mut sink, limits).await?;
    sink.file = eitri::sync::file_async(sink.file)
        .await
        .map_err(|e| InstallError::Io(format!("writing the download: {e}")))?;
    Ok(sink.finish())
}

/// Whether BASE lets the download use any scheme (a test's local server).
fn plain(base: &Base) -> bool {
    #[cfg(test)]
    {
        matches!(base, Base::PlainHttp)
    }
    #[cfg(not(test))]
    {
        let _only_when_used_elsewhere = &base;
        false
    }
}

/// How many redirects a pinned download may follow.
const MAX_HOPS: usize = 5;

/// A redirect's LOCATION resolved against the URL just asked, AT (RFC 3986, the parts a download's redirect uses): an
/// absolute URL is itself, `//host/x` keeps the scheme and changes the host, `/x` keeps the host, `?q` keeps the path, and
/// `b` or `../b` is relative to AT's folder (dot segments removed). Anything else (a scheme this does not follow) comes
/// back as it is, for the https-only check.
fn resolve_location(at: &str, location: &str) -> String {
    if location.contains("://") {
        return location.to_owned();
    }
    let Some((scheme, rest)) = at.split_once("://") else {
        return location.to_owned();
    };
    if let Some(host_and_path) = location.strip_prefix("//") {
        return format!("{scheme}://{host_and_path}");
    }
    let (authority, path_query) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
    let path = path_query.split(['?', '#']).next().unwrap_or("");
    let path = if path.is_empty() { "/" } else { path };
    let (path, tail) = if location.starts_with('/') {
        (location, "")
    } else if location.starts_with('?') {
        (path, location)
    } else {
        let dir = &path[..=path.rfind('/').unwrap_or(0)];
        let joined = format!("{dir}{location}");
        return format!("{scheme}://{authority}{}", dot_segments(&joined));
    };
    format!("{scheme}://{authority}{}{tail}", dot_segments(path))
}

/// PATH (maybe with a `?query`) without its `.` and `..` segments.
fn dot_segments(path: &str) -> String {
    let (path, tail) = path
        .find(['?', '#'])
        .map_or((path, ""), |i| path.split_at(i));
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/').skip(1) {
        match seg {
            "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    let trailing = matches!(path.rsplit('/').next(), Some("." | ".."));
    let mut r = format!("/{}", out.join("/"));
    if trailing && !r.ends_with('/') {
        r.push('/');
    }
    format!("{r}{tail}")
}

/// URL's body into SINK, over https (or http when PLAIN), through the same client the gateway uses (so the proxy
/// variables and the platform's certificate store apply).
async fn over_http(
    url: &str,
    plain: bool,
    sink: &mut Sink,
    limits: Limits,
) -> Result<(), InstallError> {
    if !url.starts_with("https://") && !plain {
        return Err(InstallError::NotHttps(url.into()));
    }
    let up = Upstream::new(UpstreamOpts::default())
        .map_err(|e| InstallError::Network(format!("{e:?}")))?;
    // a pinned download may be redirected (a release asset to its storage, a mirror): at most MAX_HOPS hops, each over
    // https (or http for a test's server), and what arrives is checked against the pinned digest either way
    let mut at = url.to_owned();
    let mut hops = 0;
    let resp = loop {
        let uri: bifrost::Uri = at
            .parse()
            .map_err(|_| InstallError::Network(format!("not a URL: {at}")))?;
        let req = http::Request::get(uri)
            .header("user-agent", "drgnx-browser-install")
            .body(Full::new(Bytes::new()))
            .map_err(|e| InstallError::Network(e.to_string()))?;
        let resp = up
            .send(req)
            .await
            .map_err(|e| InstallError::Network(format!("{e:?}")))?;
        if !resp.status().is_redirection() || resp.status() == http::StatusCode::NOT_MODIFIED {
            break resp;
        }
        hops += 1;
        let next = resp
            .headers()
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                InstallError::Network(format!(
                    "the server said {} with no Location",
                    resp.status()
                ))
            })?
            .to_owned();
        if hops > MAX_HOPS {
            return Err(InstallError::Network(format!(
                "more than {MAX_HOPS} redirects from {url}"
            )));
        }
        let joined = resolve_location(&at, &next);
        at = if joined.starts_with("https://") || (plain && joined.starts_with("http://")) {
            joined
        } else {
            return Err(InstallError::NotHttps(next));
        };
    };
    if resp.status() != http::StatusCode::OK {
        return Err(InstallError::Network(format!(
            "the server said {}",
            resp.status()
        )));
    }
    if let Some(len) = resp
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        && len > limits.download
    {
        return Err(InstallError::TooLarge(format!(
            "the server announces {len} bytes"
        )));
    }
    let mut body = resp.into_body();
    loop {
        // timer: peer-may-vanish — a server that stops sending gives no notice; each frame has a bound
        let frame = crate::clock::timeout(STALL, body.frame())
            .await
            .map_err(|_| InstallError::Network("the server stopped sending".into()))?;
        match frame {
            None => return Ok(()),
            Some(Err(e)) => return Err(InstallError::Network(e.to_string())),
            Some(Ok(f)) => {
                if let Ok(data) = f.into_data() {
                    sink.push(&data)?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_location_is_resolved_against_the_url_just_asked() {
        let at = "https://h.example:8443/a/b/c.tgz?x=1";
        for (loc, want) in [
            ("https://other/y", "https://other/y"),
            ("//cdn.example/z", "https://cdn.example/z"),
            ("/abs/p", "https://h.example:8443/abs/p"),
            ("d.tgz", "https://h.example:8443/a/b/d.tgz"),
            ("../d.tgz", "https://h.example:8443/a/d.tgz"),
            ("./e/../d.tgz", "https://h.example:8443/a/b/d.tgz"),
            ("../../../../d", "https://h.example:8443/d"),
            ("?y=2", "https://h.example:8443/a/b/c.tgz?y=2"),
            ("ftp://x/y", "ftp://x/y"),
        ] {
            assert_eq!(resolve_location(at, loc), want, "{loc}");
        }
        assert_eq!(resolve_location("https://h", "b"), "https://h/b");
    }

    use super::*;
    use std::io;

    /// A zip of the entries (name, bytes, unix mode).
    fn zip_of(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, bytes, mode) in entries {
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .unix_permissions(*mode);
            if *mode == 0o120777 {
                w.add_symlink(*name, std::str::from_utf8(bytes).unwrap(), opts)
                    .unwrap();
                continue;
            }
            w.start_file(*name, opts).unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    const V: &str = "100.0.0.1";

    /// A fixture folder holding ZIP for version V, and the pin table that names its digest (DIGEST).
    fn fixture(b: &saman::Blocking, root: &Path, zip: &[u8], digest: &str) -> (Base, Vec<Pin>) {
        let platform = platform_key().unwrap();
        let dir = root.join("cft").join(V).join(platform);
        eitri::fs::create_dir_all(b, &dir).unwrap();
        eitri::fs::write(b, dir.join("chrome-headless-shell-x.zip"), zip).unwrap();
        let pin: Pin = serde_json::from_value(serde_json::json!({
            "version": V, "released": "2026-01-02",
            "platforms": { platform: {
                "url": "https://example.invalid/chrome-headless-shell-x.zip", "sha256": digest } }
        }))
        .unwrap();
        (Base::Dir(root.join("cft")), vec![pin])
    }

    /// [`fixture`] for an async test: written on the blocking `FS` class, never on the test's runtime thread.
    async fn fixture_on_fs(root: &Path, zip: &[u8], digest: &str) -> (Base, Vec<Pin>) {
        let (root, zip, digest) = (root.to_path_buf(), zip.to_vec(), digest.to_string());
        saman::blocking::FS
            .run("kanna-test-fixture", move |b| {
                fixture(b, &root, &zip, &digest)
            })
            .await
            .unwrap()
    }

    /// The installs under DATA ([`super::super::resolve::installed`]), read on the blocking `FS` class.
    async fn installed_on_fs(data: &Path) -> usize {
        let data = data.to_path_buf();
        saman::blocking::FS
            .run("kanna-test-installed", move |b| {
                super::super::resolve::installed(b, &data).len()
            })
            .await
            .unwrap()
    }

    fn good_zip() -> Vec<u8> {
        zip_of(&[
            (
                "chrome-headless-shell-x/chrome-headless-shell",
                b"#!/bin/sh\necho hi\n",
                0o644,
            ),
            ("chrome-headless-shell-x/lib/data.bin", b"data", 0o644),
        ])
    }

    async fn run(
        root: &Path,
        pins: &[Pin],
        base: &Base,
        version: Option<&str>,
    ) -> Result<Installed, InstallError> {
        install_with(
            &root.join("data"),
            pins,
            version,
            base,
            Limits::default(),
            &|_| {},
        )
        .await
    }

    fn leftovers(b: &saman::Blocking, root: &Path) -> Vec<String> {
        eitri::fs::read_dir(b, browsers_dir(&root.join("data")))
            .map(|r| {
                r.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn the_shipped_table_is_sound() {
        saman::entry(|b| {
            let pins = pins(b);
            assert!(!pins.is_empty());
            for p in &pins {
                assert!(version_key(&p.version).is_some(), "{}", p.version);
                assert_eq!(p.released.len(), 10);
                for (name, plat) in &p.platforms {
                    assert!(
                        plat.url.starts_with(
                            "https://storage.googleapis.com/chrome-for-testing-public/"
                        )
                    );
                    assert!(
                        plat.url.contains(&format!("/{}/{name}/", p.version)),
                        "{name}"
                    );
                    if let Some(s) = &plat.sha256 {
                        assert!(
                            s.len() == 64
                                && s.bytes()
                                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                        );
                    }
                }
                assert!(p.platforms["linux64"].sha256.is_some());
            }
        })
        .unwrap();
    }

    #[test]
    fn an_install_lands_whole() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let tmp = tempfile::tempdir().unwrap();
                let zip = good_zip();
                let (base, pins) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                let done = run(tmp.path(), &pins, &base, None).await.unwrap();
                assert!(!done.already);
                assert_eq!(done.version, V);
                assert_eq!(
                    eitri::fs::metadata_async(&done.binary)
                        .await
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o755
                );
                assert_eq!(
                    eitri::fs::read_async(done.dir.join("chrome-headless-shell-x/lib/data.bin"))
                        .await
                        .unwrap(),
                    b"data"
                );
                assert!(!eitri::fs::present_async(&done.dir.join("download.zip")).await);
                assert_eq!(leftovers(b, tmp.path()), [V]);
                let marker: InstalledFile = serde_json::from_str(
                    &eitri::fs::read_to_string_async(done.dir.join("installed.json"))
                        .await
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(
                    (marker.version.as_str(), marker.sha256.as_str()),
                    (V, sha(&zip).as_str())
                );
                // again: nothing is downloaded
                let again = run(
                    tmp.path(),
                    &pins,
                    &Base::Dir(tmp.path().join("nowhere")),
                    None,
                )
                .await
                .unwrap();
                assert!(again.already);
                assert_eq!(again.binary, done.binary);
            })
        })
        .unwrap();
    }

    #[test]
    fn digest_mismatch_leaves_nothing() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let tmp = tempfile::tempdir().unwrap();
                let (base, pins) = fixture_on_fs(tmp.path(), &good_zip(), &"ab".repeat(32)).await;
                let err = run(tmp.path(), &pins, &base, None).await.unwrap_err();
                assert!(matches!(err, InstallError::DigestMismatch { .. }), "{err}");
                assert_eq!(leftovers(b, tmp.path()), Vec::<String>::new());
            })
        })
        .unwrap();
    }

    #[test]
    fn zip_slip_and_symlinks_are_refused() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let outside = tempfile::tempdir().unwrap();
                let target = outside.path().join("evil");
                let abs = target.to_str().unwrap().to_string();
                let link_mode = 0o120777;
                let cases: Vec<(&str, Vec<u8>)> = vec![
                    ("climbs", zip_of(&[("../../evil", b"x", 0o644)])),
                    ("absolute", {
                        // the writer strips a leading slash: write an X and turn it into one in the bytes
                        let named = format!("X{}", &abs[1..]);
                        let mut z = zip_of(&[(&named, b"x", 0o644)]);
                        let at: Vec<usize> = (0..z.len() - named.len())
                            .filter(|i| &z[*i..*i + named.len()] == named.as_bytes())
                            .collect();
                        assert_eq!(
                            at.len(),
                            2,
                            "the name is in the local header and the directory"
                        );
                        for i in at {
                            z[i] = b'/';
                        }
                        z
                    }),
                    (
                        "symlink",
                        zip_of(&[("d/ok", b"x", 0o644), ("d/link", abs.as_bytes(), link_mode)]),
                    ),
                    (
                        "a file over a folder",
                        zip_of(&[("d", b"x", 0o644), ("d/f", b"y", 0o644)]),
                    ),
                    ("the same name twice", {
                        // the writer refuses a repeated name: make two of the same length, then rename one in the bytes
                        let mut z = zip_of(&[("d/f", b"x", 0o644), ("d/g", b"y", 0o644)]);
                        let at: Vec<usize> = (0..z.len() - 2)
                            .filter(|i| &z[*i..*i + 3] == b"d/g")
                            .collect();
                        assert_eq!(
                            at.len(),
                            2,
                            "the name is in the local header and the directory"
                        );
                        for i in at {
                            z[i + 2] = b'f';
                        }
                        z
                    }),
                ];
                for (what, zip) in cases {
                    let tmp = tempfile::tempdir().unwrap();
                    let (base, pins) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                    let err = run(tmp.path(), &pins, &base, None).await.unwrap_err();
                    assert!(
                        matches!(
                            err,
                            InstallError::Unsafe(_)
                                | InstallError::Io(_)
                                | InstallError::Archive(_)
                        ),
                        "{what}: {err}"
                    );
                    if what != "a file over a folder" && what != "the same name twice" {
                        assert!(matches!(err, InstallError::Unsafe(_)), "{what}: {err}");
                    }
                    assert_eq!(leftovers(b, tmp.path()), Vec::<String>::new(), "{what}");
                    assert!(
                        !eitri::fs::present_async(&target).await,
                        "{what}: wrote outside"
                    );
                }
            })
        })
        .unwrap();
    }

    #[test]
    fn an_archive_without_the_binary_or_over_the_limits_fails_clean() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let tmp = tempfile::tempdir().unwrap();
                let zip = zip_of(&[("chrome-headless-shell-x/other", b"x", 0o755)]);
                let (base, pins) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                let err = run(tmp.path(), &pins, &base, None).await.unwrap_err();
                assert!(matches!(err, InstallError::Archive(_)), "{err}");
                assert_eq!(leftovers(b, tmp.path()), Vec::<String>::new());
                // an entry larger than the limit, however it is declared
                let zip = good_zip();
                let (base, pins) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                let small = Limits {
                    entry: 8,
                    ..Limits::default()
                };
                let err =
                    install_with(&tmp.path().join("data"), &pins, None, &base, small, &|_| {})
                        .await
                        .unwrap_err();
                assert!(matches!(err, InstallError::TooLarge(_)), "{err}");
                let small = Limits {
                    download: 10,
                    ..Limits::default()
                };
                let err =
                    install_with(&tmp.path().join("data"), &pins, None, &base, small, &|_| {})
                        .await
                        .unwrap_err();
                assert!(matches!(err, InstallError::TooLarge(_)), "{err}");
                let small = Limits {
                    entries: 1,
                    ..Limits::default()
                };
                let err =
                    install_with(&tmp.path().join("data"), &pins, None, &base, small, &|_| {})
                        .await
                        .unwrap_err();
                assert!(matches!(err, InstallError::TooLarge(_)), "{err}");
                assert_eq!(leftovers(b, tmp.path()), Vec::<String>::new());
            })
        })
        .unwrap();
    }

    #[test]
    fn a_partial_install_is_ignored_and_replaced() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let tmp = tempfile::tempdir().unwrap();
                let data = tmp.path().join("data");
                // an earlier try died halfway: a partial folder with junk, and a link where a folder would go
                let partial = browsers_dir(&data).join(format!("{V}.partial"));
                eitri::fs::create_dir_all_async(partial.join("chrome-headless-shell-x"))
                    .await
                    .unwrap();
                eitri::fs::write_async(
                    partial.join("chrome-headless-shell-x/chrome-headless-shell"),
                    "half",
                )
                .await
                .unwrap();
                eitri::fs::write_async(partial.join("download.zip"), "half")
                    .await
                    .unwrap();
                eitri::fs::write_async(partial.join("junk"), "x")
                    .await
                    .unwrap();
                assert_eq!(
                    installed_on_fs(&data).await,
                    0,
                    "a partial folder is not an install"
                );
                let zip = good_zip();
                let (base, pins) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                let done = run(tmp.path(), &pins, &base, None).await.unwrap();
                assert_eq!(
                    eitri::fs::read_async(&done.binary).await.unwrap(),
                    b"#!/bin/sh\necho hi\n"
                );
                assert!(!eitri::fs::present_async(&done.dir.join("junk")).await);
                assert_eq!(leftovers(b, tmp.path()), [V]);
                assert_eq!(installed_on_fs(&data).await, 1);
                // and a version folder with no marker (a crash between the steps) is replaced too
                eitri::fs::remove_file_async(done.dir.join("installed.json"))
                    .await
                    .unwrap();
                eitri::fs::write_async(done.dir.join("junk"), "x")
                    .await
                    .unwrap();
                let done = run(tmp.path(), &pins, &base, None).await.unwrap();
                assert!(!done.already && !eitri::fs::present_async(&done.dir.join("junk")).await);
            })
        })
        .unwrap();
    }

    #[test]
    fn only_pinned_versions_install() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let tmp = tempfile::tempdir().unwrap();
                let zip = good_zip();
                let (base, mut pins) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                let err = run(tmp.path(), &pins, &base, Some("1.2.3.4"))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(&err, InstallError::NotPinned { asked, .. } if asked == "1.2.3.4"),
                    "{err}"
                );
                let err = run(tmp.path(), &pins, &base, Some("../../x"))
                    .await
                    .unwrap_err();
                assert!(matches!(err, InstallError::NotPinned { .. }), "{err}");
                // a platform without a digest cannot be installed
                pins[0].platforms.values_mut().for_each(|p| p.sha256 = None);
                let err = run(tmp.path(), &pins, &base, None).await.unwrap_err();
                assert!(matches!(err, InstallError::PlatformNotPinned(_)), "{err}");
                // a pin whose URL is not https is refused before any request
                let (_, mut pins) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                pins[0]
                    .platforms
                    .values_mut()
                    .for_each(|p| p.url = "http://example.invalid/a.zip".into());
                let err = run(tmp.path(), &pins, &Base::Pinned, None)
                    .await
                    .unwrap_err();
                assert!(matches!(err, InstallError::NotHttps(_)), "{err}");
                assert_eq!(leftovers(b, tmp.path()), Vec::<String>::new());
                // the newest of several wins
                let (base, mut two) = fixture_on_fs(tmp.path(), &zip, &sha(&zip)).await;
                let mut older = two[0].clone();
                older.version = "99.0.0.1".into();
                two.insert(0, older);
                assert_eq!(run(tmp.path(), &two, &base, None).await.unwrap().version, V);
            })
        })
        .unwrap();
    }

    /// A pinned download may be redirected, a few hops, and only to https (or, for a test's server, http): the digest is
    /// what holds the content, the redirect only says where it is.
    #[test]
    fn a_download_follows_redirects_a_few_hops_and_refuses_the_rest() {
        saman::block_on_current(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            crate::clock::spawn_untracked(module_path!(), async move {
                while let Ok((mut s, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let path = String::from_utf8_lossy(&buf[..n])
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_owned();
                    let reply = match path.as_str() {
                    "/a" => format!("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{port}/b\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"),
                    "/b" => "HTTP/1.1 301 Moved\r\nlocation: /c\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned(),
                    "/rel/x" => "HTTP/1.1 302 Found\r\nlocation: b\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned(),
                    "/rel/dot/x" => "HTTP/1.1 302 Found\r\nlocation: ../b\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned(),
                    "/rel/b" => "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello".to_owned(),
                    "/proto" => format!("HTTP/1.1 302 Found\r\nlocation: //127.0.0.1:{port}/c\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"),
                    "/c" => "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello".to_owned(),
                    "/loop" => format!("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{port}/loop\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"),
                    "/ftp" => "HTTP/1.1 302 Found\r\nlocation: ftp://x/y\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned(),
                    _ => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned(),
                };
                    annall::done(s.write_all(reply.as_bytes()).await, "install");
                }
            });
            let get = |path: &'static str| async move {
                let dir = tempfile::tempdir().unwrap();
                let file = eitri::create_exclusive_async(&dir.path().join("d"), 0o600)
                    .await
                    .unwrap();
                let mut sink = Sink {
                    file,
                    hasher: Sha256::new(),
                    written: 0,
                    max: 1 << 20,
                };
                over_http(
                    &format!("http://127.0.0.1:{port}{path}"),
                    true,
                    &mut sink,
                    Limits::default(),
                )
                .await
                .map(|()| sink.finish())
            };
            // two hops (an absolute http one, a relative one) reach the body
            assert_eq!(get("/a").await.unwrap(), sha(b"hello"));
            // a relative Location (`b`, `../b`) is resolved against the URL just asked; `//host/x` keeps the scheme and
            // changes the host, it is never a path on the current host
            assert_eq!(get("/rel/x").await.unwrap(), sha(b"hello"));
            assert_eq!(get("/rel/dot/x").await.unwrap(), sha(b"hello"));
            assert_eq!(get("/proto").await.unwrap(), sha(b"hello"));
            assert!(
                get("/loop")
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("redirects")
            );
            assert!(matches!(get("/ftp").await, Err(InstallError::NotHttps(_))));
            // without the test's plain http an `http://` start is refused before any request
            let dir = tempfile::tempdir().unwrap();
            let file = eitri::create_exclusive_async(&dir.path().join("d"), 0o600)
                .await
                .unwrap();
            let mut sink = Sink {
                file,
                hasher: Sha256::new(),
                written: 0,
                max: 1 << 20,
            };
            assert!(matches!(
                over_http(
                    &format!("http://127.0.0.1:{port}/a"),
                    false,
                    &mut sink,
                    Limits::default()
                )
                .await,
                Err(InstallError::NotHttps(_))
            ));
        })
    }

    /// The network path, against a local plain-HTTP server.
    #[test]
    fn a_download_over_http_streams_and_is_checked() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let zip = good_zip();
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let body = zip.clone();
                crate::clock::spawn_untracked(module_path!(), async move {
                    while let Ok((mut s, _)) = listener.accept().await {
                        let mut buf = [0u8; 2048];
                        annall::done(s.read(&mut buf).await, "install");
                        let head = format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        annall::done(s.write_all(head.as_bytes()).await, "install");
                        annall::done(s.write_all(&body).await, "install");
                    }
                });
                for (digest, ok) in [(sha(&zip), true), ("cd".repeat(32), false)] {
                    let tmp = tempfile::tempdir().unwrap();
                    let (_, mut pins) = fixture_on_fs(tmp.path(), &zip, &digest).await;
                    pins[0].platforms.values_mut().for_each(|p| {
                        p.url = format!("http://127.0.0.1:{port}/chrome-headless-shell-x.zip")
                    });
                    let got = run(tmp.path(), &pins, &Base::PlainHttp, None).await;
                    assert_eq!(got.is_ok(), ok, "{got:?}");
                    assert_eq!(
                        leftovers(b, tmp.path()),
                        if ok { vec![V.to_string()] } else { vec![] }
                    );
                }
            })
        })
        .unwrap();
    }
}
