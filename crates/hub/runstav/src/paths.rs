//! Where a hub's files are (design 3.1): the same rule as Lisp's `drgnx-paths-dir 'data` and `drgnx-hub-socket`
//! (`core/drgnx-paths.el`, `core/drgnx-hub-client.el`), oddities of the host's `expand-file-name` kept.  The shared
//! fixture `test/fixtures/hub-socket-cases.json` pins Lisp, the conformance harness and this module.  A relative env
//! value is out of scope (a DEFERRED row).

use rustix::fs::{FileType, Mode, OFlags};
use sha1::{Digest, Sha1};
use std::fmt;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use stig::Xdg;

/// The longest socket path used (bytes): `sun_path` holds 104 on macOS, with its NUL.
pub const MAX_SOCKET_PATH: usize = 103;

pub use stig::Env;

/// A path that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    /// Over [`MAX_SOCKET_PATH`] bytes even under `<tmp>`.
    TooLong(PathBuf),
    /// A session id that is not a file name of letters, digits, `-` and `_`.
    BadName(String),
    /// A folder of a rooted hub that could not be made.
    Unmade(PathBuf),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            PathError::TooLong(p) => write!(
                f,
                "the socket path {} is over {MAX_SOCKET_PATH} bytes (set TMPDIR to a shorter directory)",
                p.display()
            ),
            PathError::BadName(n) => write!(
                f,
                "the session id {n:?} is not a name of letters, digits, - and _"
            ),
            PathError::Unmade(p) => write!(f, "cannot make the folder {}", p.display()),
        }
    }
}

impl std::error::Error for PathError {}

/// `expand-file-name` of an absolute name, as the host's C code canonicalises it (fileio.c): "/./" and "/x/../" go,
/// repeated "/" collapse except a leading "//", three or more leading "/" become one, and ".." at the root
/// stays when something follows it ("/../b") and goes when it is last ("/.." is kept, "/../.." is "/").
fn normalize(name: &str) -> String {
    let mut nm = name.as_bytes();
    if nm.starts_with(b"///") {
        while nm.starts_with(b"//") {
            nm = &nm[1..];
        }
    }
    let at = |i: usize| nm.get(i).copied().unwrap_or(0);
    let mut out: Vec<u8> = Vec::with_capacity(nm.len());
    let mut p = 0;
    while p < nm.len() {
        if nm[p] != b'/' {
            out.push(nm[p]);
            p += 1;
        } else if at(p + 1) == b'.' && (at(p + 2) == b'/' || p + 2 >= nm.len()) {
            // "/." : the whole name "/." keeps its "/", otherwise the "/." goes
            if out.is_empty() && p + 2 >= nm.len() {
                out.push(b'/');
            }
            p += 2;
        } else if at(p + 1) == b'.'
            && at(p + 2) == b'.'
            && !out.is_empty()
            && (at(p + 3) == b'/' || p + 3 >= nm.len())
        {
            // "/..": drop the last component, and its "/"
            while let Some(c) = out.pop() {
                if c == b'/' {
                    break;
                }
            }
            // keep an initial "/" only when this is the whole name
            if out.is_empty() && p + 3 >= nm.len() {
                out.push(b'/');
            }
            p += 3;
        } else if p > 0 && at(p + 1) == b'/' {
            p += 1; // collapse repeated "/" (a leading "//" stays: p == 0 copies the first)
        } else {
            out.push(b'/');
            p += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn as_directory(s: &str) -> String {
    if s.ends_with('/') {
        s.to_string()
    } else {
        format!("{s}/")
    }
}

/// `(expand-file-name NAME DIR)` for a relative NAME and an absolute DIR (not itself canonicalised first, as in the host).
fn expand_in(name: &str, dir: &str) -> String {
    normalize(&format!("{}{}", as_directory(dir), name))
}

/// The editor's folders for ENV: `stig`'s one rule set (`DRGNX_PROFILE`, `DRGNX_CONFIG_DIR`/`DRGNX_DATA_DIR`, the XDG
/// variables, HOME), over an environment given as a value. An environment with no HOME reads it as "/", and a profile
/// that is none of default, dev or test as the default.
fn dirs(env: &Env) -> stig::Dirs {
    let look = |k: &str| match env.get(k) {
        Some(v) => Some(std::ffi::OsString::from(v)),
        None if k == stig::HOME_VAR => Some("/".into()),
        None => None,
    };
    stig::Dirs::from_lookup(look)
        .or_else(|_| stig::Dirs::from_lookup(|k| if k == "DRGNX_PROFILE" { None } else { look(k) }))
        .unwrap_or_else(|_| stig::Dirs::under(Path::new("/")))
}

/// DIR as a canonical name ending in "/" (`expand-file-name`'s rules, [`normalize`]).
fn directory(dir: &Path) -> String {
    as_directory(&normalize(&dir.to_string_lossy()))
}

/// The data folder: a name ending in "/".
pub fn data_dir(env: &Env) -> PathBuf {
    PathBuf::from(directory(&dirs(env).data))
}

/// The config folder: a name ending in "/".
pub fn config_dir(env: &Env) -> PathBuf {
    PathBuf::from(directory(&dirs(env).config))
}

fn state(env: &Env) -> String {
    directory(&dirs(env).state)
}

/// The state folder: a name ending in "/" (`runtime.db` and the hub's log are under its `hub/`).
pub fn state_dir(env: &Env) -> PathBuf {
    PathBuf::from(state(env))
}

/// The folder of the editor's journals for the project at ROOT: `<state>/hub/streams/journals/<key>`, a pure function of
/// the state folder and ROOT, so the editor and the hub name one folder with no call between them.
pub fn journal_dir(env: &Env, root: &Path) -> PathBuf {
    journal_dir_in(&state_dir(env).join("hub").join("streams"), root)
}

/// [`journal_dir`] under the streams folder STREAMS (`<state>/hub/streams`): the hub's streams service holds that folder,
/// and names the journals' folder with this one function.
pub fn journal_dir_in(streams: &Path, root: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let key: String = Sha256::digest(root.as_os_str().as_encoded_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    streams.join("journals").join(key)
}

/// The one folder of the journals of all the files that the editor opens, under the streams folder STREAMS: a file has one
/// journal, whichever project opened it.
pub fn file_journals_in(streams: &Path) -> PathBuf {
    journal_dir_in(streams, Path::new("/"))
}

/// The cache folder: a name ending in "/" (Hrafn's models are under its `models/`).
pub fn cache_dir(env: &Env) -> PathBuf {
    PathBuf::from(directory(&dirs(env).cache))
}

/// `<tmp>`, the host's `temporary-file-directory` on Linux and macOS: the first of TMPDIR, TMP, TEMP that is set, else
/// /tmp.  A relative value counts for nothing, as a relative XDG variable does (the editor would read it against its
/// own folder, the hub against its own).
fn temporary_file_directory(env: &Env) -> String {
    let t = ["TMPDIR", "TMP", "TEMP"]
        .iter()
        .filter_map(|n| env.get(n))
        .find(|t| t.starts_with('/'))
        .unwrap_or("/tmp");
    as_directory(&normalize(t))
}

/// `<tmp>/drgnx-hub-UID/`: where a socket goes whose usual path is too long.
fn private_tmp(env: &Env) -> String {
    expand_in(
        &format!("drgnx-hub-{}", env.uid),
        &temporary_file_directory(env),
    )
}

/// `(drgnx-hub-socket)`: `$XDG_RUNTIME_DIR/drgnx/hub-HASH.sock` when that is a directory, else
/// `<state>/hub/hub-HASH.sock`; over 103 bytes, `<tmp>/drgnx-hub-UID/hub-HASH.sock`.  HASH is sha1 of the data dir
/// (with its trailing "/") cut to 8 hex.
pub fn socket_path(b2: &saman::Blocking, env: &Env) -> PathBuf {
    let data = data_dir(env);
    let hex: String = Sha1::digest(data.as_os_str().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("hub-{}.sock", &hex[..8]);
    let path = match env
        .xdg(Xdg::Runtime)
        .filter(|r| eitri::fs::metadata(b2, r).is_ok_and(|m| m.is_dir()))
    {
        Some(run) => expand_in(&name, &expand_in("drgnx", run)),
        None => expand_in(&name, &expand_in("hub", &state(env))),
    };
    if path.len() <= MAX_SOCKET_PATH {
        return PathBuf::from(path);
    }
    PathBuf::from(expand_in(&name, &private_tmp(env)))
}

/// BASE with every directory of a hub derived from ROOT, so nothing of the user's own hub is read or written: the
/// runtime dir `ROOT/run` (made 0700), state, cache, XDG data and config, `DRGNX_DATA_DIR` and `DRGNX_CONFIG_DIR`,
/// `TMPDIR`, and no supervisor.  `HOME`, `PATH` and `LANG` come from BASE; so does `MISE_DATA_DIR`, else it names
/// BASE's own mise folder (a moved `XDG_DATA_HOME` must not hide the mise installs).  A ROOT whose socket would be over
/// [`MAX_SOCKET_PATH`] is refused before anything is made.
pub fn rooted(b: &saman::Blocking, root: &Path, base: &Env) -> Result<Env, PathError> {
    let longest = "/run/drgnx/hub-00000000.sock";
    if root.as_os_str().len() + longest.len() > MAX_SOCKET_PATH {
        return Err(PathError::TooLong(
            root.join(longest.trim_start_matches('/')),
        ));
    }
    let run = root.join("run");
    for dir in [run.clone(), root.join("tmp")] {
        private_dir(b, &dir).map_err(|_| PathError::Unmade(dir.clone()))?;
    }
    let at = |d: &str| root.join(d).to_string_lossy().into_owned();
    let mise = match base.get("MISE_DATA_DIR") {
        Some(m) => m.to_owned(),
        None => match (base.xdg(Xdg::Data), base.home()) {
            (Some(d), _) => format!("{}/mise", d.trim_end_matches('/')),
            (None, Some(h)) => format!("{}/.local/share/mise", h.trim_end_matches('/')),
            (None, None) => String::new(),
        },
    };
    let mut vars: Vec<(&str, String)> = vec![
        (Xdg::Runtime.var(), run.to_string_lossy().into_owned()),
        (Xdg::State.var(), at("state")),
        (Xdg::Cache.var(), at("cache")),
        (Xdg::Data.var(), at("xdg-data")),
        (Xdg::Config.var(), at("xdg-config")),
        ("DRGNX_DATA_DIR", at("data")),
        ("DRGNX_CONFIG_DIR", at("config")),
        ("TMPDIR", at("tmp")),
        ("RATATOSKR_SUPERVISOR", "none".to_owned()),
    ];
    if !mise.is_empty() {
        vars.push(("MISE_DATA_DIR", mise));
    }
    for keep in [stig::HOME_VAR, "PATH", "LANG"] {
        if let Some(v) = base.get(keep) {
            vars.push((keep, v.to_owned()));
        }
    }
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    Ok(Env::new(&pairs, base.uid))
}

/// `hub-HASH.cap` beside SOCKET.
pub fn cap_path(socket: &Path) -> PathBuf {
    socket.with_extension("cap")
}

/// `hub-HASH.ctl.sock` beside SOCKET: the control plane's socket (`runstav::control`).
pub fn ctl_path(socket: &Path) -> PathBuf {
    socket.with_extension("ctl.sock")
}

/// `hub-HASH.NAME.sock` beside SOCKET: the path of the service NAME, whose control socket is beside it ([`ctl_path`]).
pub fn service_socket(socket: &Path, name: &str) -> PathBuf {
    socket.with_extension(format!("{name}.sock"))
}

/// `hub-HASH.sock.lock` beside SOCKET.
pub fn lock_path(socket: &Path) -> PathBuf {
    let mut p = socket.as_os_str().to_owned();
    p.push(".lock");
    PathBuf::from(p)
}

/// The agent-class hub socket in a session dir ([`session_dir`]), design §4.2.
pub const SESSION_HUB_SOCKET: &str = "hub.sock";

/// The coordination tools' socket in a session dir (`mcp/session`): whoever connects to it is that session's agent.
pub const SESSION_MCP_SOCKET: &str = "mcp.sock";

/// The search tool's socket in a session dir (when `agents.mcp` holds `search`): the `search` MCP tool, pinned to
/// the session's working folder.
pub const SESSION_SEARCH_SOCKET: &str = "search.sock";

/// The plugins' abilities socket in a session dir (when the session starts with an enabled ability): the `drgnx-plugins`
/// MCP server, apart from the hub's own tools.
pub const SESSION_PLUGINS_SOCKET: &str = "plugins.sock";

/// The gateway's socket in a session dir (`gateway/register` with `sid`): a token issued for it is good only there.
pub const SESSION_GATEWAY_SOCKET: &str = "gateway.sock";

/// The session's provider proxy in a session dir: the sandbox's relay port reaches it (`agents::net` in Ratatoskr).
pub const SESSION_PROXY_SOCKET: &str = "proxy.sock";

/// The trace supervisor's hand-off socket in a session dir: Gleipnir's open tracer offers its listener there
/// (`work::trace` in Ratatoskr).
pub const SESSION_TRACE_SOCKET: &str = "trace.sock";

/// A browser session's web proxy in a session dir.
pub const SESSION_WEB_SOCKET: &str = "web.sock";

/// A browser session's CDP endpoint in a session dir.
pub const SESSION_CDP_SOCKET: &str = "cdp.sock";

/// The keychain bus of a session whose CLI keeps its login in the Secret Service: a D-Bus proxy that reaches
/// `org.freedesktop.secrets` alone (`net::SecretsBus` in einherjar).
pub const SESSION_SECRETS_SOCKET: &str = "secrets.sock";

/// The longest socket name a session dir holds (`hub.sock`, `mcp.sock`, `search.sock`, `gateway.sock`, `proxy.sock`,
/// `trace.sock`, `web.sock`, `cdp.sock`, `secrets.sock`): it sizes the fallback.
const SESSION_LONGEST_SOCKET: &str = SESSION_GATEWAY_SOCKET;

/// Where session dirs are made, for the hub SOCKET names: `<socket dir>/s` and `<tmp>/drgnx-hub-UID/s` (the
/// fallback).  Gleipnir's run parents: a sandbox is given one direct child of these.
pub fn session_parents(env: &Env, socket: &Path) -> [PathBuf; 2] {
    [
        socket.parent().unwrap_or(Path::new("/")).join("s"),
        PathBuf::from(expand_in("s", &private_tmp(env))),
    ]
}

/// One agent session's private directory (design §4.2): `<socket dir>/s/SID/`, holding that session's sockets
/// (`hub.sock`, agent class; later `mcp.sock`, `search.sock`, `gateway.sock`): a sandbox is given `s/SID` alone.  When
/// its longest
/// socket would be over 103 bytes, `<tmp>/drgnx-hub-UID/s/SID/`; over there too, [`PathError::TooLong`].  SID is a
/// name of letters, digits, `-` and `_` ([`PathError::BadName`] otherwise).
pub fn session_dir(env: &Env, socket: &Path, sid: &str) -> Result<PathBuf, PathError> {
    let name_ok = !sid.is_empty()
        && sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !name_ok {
        return Err(PathError::BadName(sid.to_string()));
    }
    let fits = |dir: &Path| dir.join(SESSION_LONGEST_SOCKET).as_os_str().len() <= MAX_SOCKET_PATH;
    let [beside, under_tmp] = session_parents(env, socket).map(|p| p.join(sid));
    if fits(&beside) {
        return Ok(beside);
    }
    if fits(&under_tmp) {
        return Ok(under_tmp);
    }
    Err(PathError::TooLong(under_tmp.join(SESSION_LONGEST_SOCKET)))
}

/// [`session_dir`], made: its root (the socket dir, or `<tmp>/drgnx-hub-UID`), `s/` and `s/SID/` each made private
/// ([`private_dir`]: 0700, ours, not a link) and then checked with [`trusted_dir`].  An unusable path is
/// `InvalidInput`.
pub fn make_session_dir(
    b: &saman::Blocking,
    env: &Env,
    socket: &Path,
    sid: &str,
) -> io::Result<PathBuf> {
    let dir = session_dir(env, socket, sid)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let parent = dir.parent().unwrap_or(Path::new("/"));
    for d in [parent.parent().unwrap_or(Path::new("/")), parent, &dir] {
        private_dir(b, d)?;
        trusted_dir(b, d)?;
    }
    Ok(dir)
}

/// Make DIR a private directory of this user's: made (with its missing parents) mode 0700 from the start when it is
/// not there; then refused unless it is a directory, not a link (one would be followed to wherever it points, and
/// that chmodded) and owned by this uid; then chmodded 0700 through the descriptor that was checked.  The Lisp hub's
/// `drgnx-hub--private-dir`.
pub fn private_dir(b: &saman::Blocking, dir: &Path) -> io::Result<()> {
    match eitri::fs::symlink_metadata(b, dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?,
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let not_private = |why: &str| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} {why}", dir.display()),
        )
    };
    // O_NOFOLLOW: a link in the last component fails (ELOOP) instead of being followed
    let fd = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| not_private(&format!("is not a directory of its own (a link?): {e}")))?;
    let st = rustix::fs::fstat(&fd)?;
    if FileType::from_raw_mode(st.st_mode as _) != FileType::Directory {
        return Err(not_private("is not a directory"));
    }
    if st.st_uid != rustix::process::geteuid().as_raw() {
        return Err(not_private("belongs to another user"));
    }
    rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700))?;
    Ok(())
}

/// Why a hub directory fails [`trusted_dir`], in the Lisp client's words (`drgnx-hub--untrusted`).
fn untrusted(dir: &Path, is_dir: bool, uid: u32, mode: u32) -> Option<String> {
    let mode = mode & 0o777;
    if !is_dir {
        Some(format!("{} is not a directory", dir.display()))
    } else if uid != rustix::process::geteuid().as_raw() {
        Some(format!("{} belongs to another user", dir.display()))
    } else if mode & 0o077 != 0 {
        Some(format!(
            "{} is open to other users (mode {mode:o}; it must be 700)",
            dir.display()
        ))
    } else {
        None
    }
}

/// The hub directory DIR (the socket's), opened without following a link, once it is a real directory owned by this
/// euid with no access for others (`mode & 0o077 == 0`): nothing but this user can then have made what is in it.
/// Every client path (a ping, a v0 call, a user connection, the lock's holder, and so `ensure`, `stop`, `status`,
/// `doctor` and `restart`) checks it before it reads, connects to or signals anything.  A refusal is
/// `PermissionDenied` with the Lisp client's text; a directory that is not there is `NotFound` (no hub).  What is in it
/// is read through the descriptor ([`open_in_trusted`]), so a directory swapped in after the check is never read.
pub fn trusted_dir(b: &saman::Blocking, dir: &Path) -> io::Result<std::os::fd::OwnedFd> {
    let refuse = |why: String| io::Error::new(io::ErrorKind::PermissionDenied, why);
    let fd = match rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} does not exist (no hub)", dir.display()),
            ));
        }
        // a link (ELOOP), a file (ENOTDIR), another user's (EACCES): say which from what is there
        Err(e) => {
            let why = eitri::fs::symlink_metadata(b, dir).ok().and_then(|m| {
                use std::os::unix::fs::MetadataExt;
                untrusted(dir, m.is_dir(), m.uid(), m.mode())
            });
            return Err(refuse(why.unwrap_or_else(|| {
                format!("{} cannot be opened: {e}", dir.display())
            })));
        }
    };
    let st = rustix::fs::fstat(&fd)?;
    let is_dir = FileType::from_raw_mode(st.st_mode as _) == FileType::Directory;
    match untrusted(dir, is_dir, st.st_uid, st.st_mode as u32) {
        Some(why) => Err(refuse(why)),
        None => Ok(fd),
    }
}

/// The file NAME in a directory [`trusted_dir`] gave, opened for reading without following a link, when it is a
/// regular file owned by this euid (`NotFound` when it is not there; else a refusal).
pub fn open_in_trusted(
    _b: &saman::Blocking,
    dir: &std::os::fd::OwnedFd,
    name: &Path,
) -> io::Result<std::fs::File> {
    let fd = rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let st = rustix::fs::fstat(&fd)?;
    let refuse = |why: &str| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} {why}", name.display()),
        )
    };
    if FileType::from_raw_mode(st.st_mode as _) != FileType::RegularFile {
        return Err(refuse("is not a file"));
    }
    if st.st_uid != rustix::process::geteuid().as_raw() {
        return Err(refuse("belongs to another user"));
    }
    Ok(std::fs::File::from(fd))
}

/// Refused unless NAME in a directory [`trusted_dir`] gave is this euid's (it is not followed when a link); `NotFound`
/// when it is not there.  The socket, before a client connects to it.
pub fn owned_in_trusted(
    _b: &saman::Blocking,
    dir: &std::os::fd::OwnedFd,
    name: &Path,
) -> io::Result<()> {
    let st = rustix::fs::statat(dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
        .map_err(io::Error::from)?;
    if st.st_uid != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another user", name.display()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use stig::HOME_VAR as HOME;

    #[test]
    fn socket_cases_fixture() {
        saman::entry(|b| {
            let file = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../test/fixtures/hub-socket-cases.json"
            );
            let cases: serde_json::Value =
                serde_json::from_str(&crate::testfs::read(b, file).expect("the fixture file"))
                    .expect("the fixture's JSON");
            let cases = cases.as_array().expect("an array");
            assert!(cases.len() >= 13, "the fixture needs at least 13 cases");
            for c in cases {
                let vars: Vec<(&str, &str)> = c["env"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str().unwrap()))
                    .collect();
                let env = Env::new(&vars, 4242);
                assert_eq!(
                    data_dir(&env).to_str().unwrap(),
                    c["data_dir"].as_str().unwrap(),
                    "data_dir of {}",
                    c["env"]
                );
                let want = c["socket"].as_str().unwrap().replace("$UID", "4242");
                assert_eq!(
                    socket_path(b, &env).to_str().unwrap(),
                    want,
                    "socket of {}",
                    c["env"]
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn journal_dir_is_a_pure_function_of_the_project_root() {
        let env = Env::new(&[(HOME, "/hm"), (Xdg::State.var(), "/xs")], 1);
        let at = |root: &str| journal_dir(&env, Path::new(root));
        let streams = state_dir(&env).join("hub").join("streams").join("journals");
        // the key is the first 8 bytes of the root's SHA-256, in hex
        assert_eq!(at("/work/proj"), streams.join("277ae841cc3b5609"));
        assert_eq!(at("/work/other"), streams.join("b243c00cfdc9b86d"));
        assert_eq!(
            at("/work/proj"),
            at("/work/proj"),
            "the same root, the same folder"
        );
        let other_state = Env::new(&[(HOME, "/hm"), (Xdg::State.var(), "/ys")], 1);
        assert_ne!(
            journal_dir(&other_state, Path::new("/work/proj")),
            at("/work/proj"),
            "another state folder, another journal folder"
        );
    }

    #[test]
    fn config_dir_follows_drgnx_paths_dir() {
        let e = |vars: &[(&str, &str)]| config_dir(&Env::new(vars, 1));
        assert_eq!(
            e(&[(HOME, "/hm"), ("DRGNX_CONFIG_DIR", "/c/x")]),
            Path::new("/c/x/")
        );
        assert_eq!(
            e(&[(HOME, "/hm"), (Xdg::Config.var(), "/xc")]),
            Path::new("/xc/drgnx/")
        );
        // a relative value counts for nothing
        assert_eq!(
            e(&[(HOME, "/hm"), ("DRGNX_CONFIG_DIR", "c")]),
            Path::new("/hm/.config/drgnx/")
        );
    }

    #[test]
    fn cache_dir_follows_drgnx_paths_dir() {
        let e = |vars: &[(&str, &str)]| cache_dir(&Env::new(vars, 1));
        assert_eq!(e(&[(HOME, "/hm")]), Path::new("/hm/.cache/drgnx/"));
        assert_eq!(
            e(&[(HOME, "/hm"), (Xdg::Cache.var(), "/xc")]),
            Path::new("/xc/drgnx/")
        );
    }

    #[test]
    fn the_cap_and_the_lock_are_beside_the_socket() {
        let s = Path::new("/r/drgnx/hub-546b5fa5.sock");
        assert_eq!(cap_path(s), Path::new("/r/drgnx/hub-546b5fa5.cap"));
        assert_eq!(lock_path(s), Path::new("/r/drgnx/hub-546b5fa5.sock.lock"));
    }

    #[test]
    fn a_root_derives_every_hub_directory() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let base = Env::new(&[(HOME, "/hm/u"), ("PATH", "/bin"), ("LANG", "C")], 4242);
            let env = rooted(b, root.path(), &base).unwrap();
            assert_eq!(env.home(), Some("/hm/u"));
            assert_eq!(env.get("PATH"), Some("/bin"));
            assert_eq!(env.get("RATATOSKR_SUPERVISOR"), Some("none"));
            for (what, dir) in [
                ("data", data_dir(&env)),
                ("config", config_dir(&env)),
                ("state", state_dir(&env)),
                ("cache", cache_dir(&env)),
                ("socket", socket_path(b, &env)),
            ] {
                assert!(dir.starts_with(root.path()), "{what}: {}", dir.display());
            }
            let run = root.path().join("run");
            assert_eq!(env.get(Xdg::Runtime.var()), run.to_str());
            assert_eq!(
                eitri::fs::metadata(b, &run).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert!(
                Path::new(env.get("TMPDIR").unwrap()).starts_with(root.path()),
                "the temp dir is the root's"
            );
        })
        .unwrap();
    }

    #[test]
    fn a_root_keeps_the_callers_mise_folder() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let moved = Env::new(&[(HOME, "/hm/u"), (Xdg::Data.var(), "/d")], 1);
            let env = rooted(b, root.path(), &moved).unwrap();
            assert_eq!(env.get("MISE_DATA_DIR"), Some("/d/mise"));
            let set = Env::new(&[(HOME, "/hm/u"), ("MISE_DATA_DIR", "/m")], 1);
            let root2 = tempfile::tempdir().unwrap();
            let env = rooted(b, root2.path(), &set).unwrap();
            assert_eq!(env.get("MISE_DATA_DIR"), Some("/m"));
            let plain = Env::new(&[(HOME, "/hm/u")], 1);
            let root3 = tempfile::tempdir().unwrap();
            let env = rooted(b, root3.path(), &plain).unwrap();
            assert_eq!(env.get("MISE_DATA_DIR"), Some("/hm/u/.local/share/mise"));
        })
        .unwrap();
    }

    #[test]
    fn a_root_too_deep_for_a_socket_is_refused() {
        saman::entry(|b| {
            let deep = PathBuf::from(format!("/{}", "r".repeat(119)));
            let base = Env::new(&[(HOME, "/hm/u")], 1);
            assert!(matches!(
                rooted(b, &deep, &base),
                Err(PathError::TooLong(_))
            ));
            assert!(
                !eitri::fs::present(b, &deep),
                "nothing was made for a refused root"
            );
        })
        .unwrap();
    }

    /// An agent session's sockets are in `s/SID/`, within 103 bytes.
    #[test]
    fn session_dirs_are_within_103_bytes() {
        saman::entry(|b| {
            let env = Env::new(
                &[
                    (HOME, "/hm/u"),
                    (Xdg::Runtime.var(), "/tmp"),
                    ("DRGNX_DATA_DIR", "/srv/a"),
                ],
                4242,
            );
            let socket = socket_path(b, &env);
            let s1 = session_dir(&env, &socket, "s1").unwrap();
            assert_eq!(s1, Path::new("/tmp/drgnx/s/s1"));
            assert_eq!(
                session_parents(&env, &socket),
                [
                    PathBuf::from("/tmp/drgnx/s"),
                    PathBuf::from("/tmp/drgnx-hub-4242/s")
                ]
            );
            // a name only: never a path, a dot name or empty
            for bad in ["", ".", "..", "a/b", "../d", "a b", "a\0b", "é"] {
                assert_eq!(
                    session_dir(&env, &socket, bad),
                    Err(PathError::BadName(bad.into())),
                    "{bad:?}"
                );
            }
            for good in ["s1", "0123456789ab", "a-b_C"] {
                assert!(session_dir(&env, &socket, good).is_ok(), "{good:?}");
            }
            // sized for gateway.sock: 103 bytes fit beside the socket, 104 go under <tmp>
            let t = Env::new(&[(HOME, "/hm/u"), ("TMPDIR", "/var/tmp")], 4242);
            let sid = "0123456789ab";
            let room = |n: usize| {
                // "<dir>/hub-546b5fa5.sock" whose "<dir>/s/SID/gateway.sock" is n bytes
                let dir = format!(
                    "/{}",
                    "d".repeat(n - "/s/0123456789ab/gateway.sock".len() - 1)
                );
                PathBuf::from(format!("{dir}/hub-546b5fa5.sock"))
            };
            let fits = session_dir(&t, &room(103), sid).unwrap();
            assert_eq!(fits.join("gateway.sock").as_os_str().len(), 103);
            assert!(fits.starts_with(room(103).parent().unwrap()));
            // every socket a session dir holds fits where its longest does
            for name in [
                SESSION_HUB_SOCKET,
                SESSION_MCP_SOCKET,
                SESSION_SEARCH_SOCKET,
                SESSION_PLUGINS_SOCKET,
                SESSION_GATEWAY_SOCKET,
                SESSION_PROXY_SOCKET,
                SESSION_TRACE_SOCKET,
                SESSION_WEB_SOCKET,
                SESSION_CDP_SOCKET,
                SESSION_SECRETS_SOCKET,
            ] {
                assert!(
                    fits.join(name).as_os_str().len() <= MAX_SOCKET_PATH,
                    "{name}"
                );
            }
            assert_eq!(
                session_dir(&t, &room(104), sid).unwrap(),
                Path::new("/var/tmp/drgnx-hub-4242/s/0123456789ab")
            );
            let long_tmp = format!("/{}", "t".repeat(80));
            let t = Env::new(&[(HOME, "/hm/u"), ("TMPDIR", &long_tmp)], 4242);
            assert!(matches!(
                session_dir(&t, &room(104), sid),
                Err(PathError::TooLong(_))
            ));
        })
        .unwrap();
    }

    #[test]
    fn make_session_dir_makes_each_level_private_and_refuses_a_link() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mode = |p: &Path| {
                eitri::fs::symlink_metadata(b, p)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777
            };
            let run = root.path().join("run");
            let env = Env::new(
                &[
                    (HOME, "/hm/u"),
                    (Xdg::Runtime.var(), run.to_str().unwrap()),
                    ("DRGNX_DATA_DIR", "/srv/a"),
                ],
                4242,
            );
            eitri::fs::create_dir(b, &run).unwrap();
            let socket = socket_path(b, &env);
            let made = make_session_dir(b, &env, &socket, "s1").unwrap();
            assert_eq!(made, run.join("drgnx/s/s1"));
            for d in [run.join("drgnx"), run.join("drgnx/s"), made.clone()] {
                assert_eq!(mode(&d), 0o700, "{d:?}");
            }
            // again: the same, fine
            assert_eq!(make_session_dir(b, &env, &socket, "s1").unwrap(), made);
            // a session dir that is a link (to the backend's dir, say) is refused and not followed
            let backend = run.join("drgnx/hub-x.d");
            eitri::fs::create_dir(b, &backend).unwrap();
            eitri::fs::symlink(b, &backend, run.join("drgnx/s/s2")).unwrap();
            assert!(make_session_dir(b, &env, &socket, "s2").is_err());
            // and so is s/ itself as a link
            eitri::fs::remove_dir_all(b, run.join("drgnx/s")).unwrap();
            eitri::fs::symlink(b, &backend, run.join("drgnx/s")).unwrap();
            assert!(make_session_dir(b, &env, &socket, "s3").is_err());
            assert!(!eitri::fs::present(b, backend.join("s3")));
            // a bad name is refused before anything is made
            let e = make_session_dir(b, &env, &socket, "../x").unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        })
        .unwrap();
    }

    #[test]
    fn private_dir_refuses_a_link_and_another_mode() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mode = |p: &Path| {
                eitri::fs::symlink_metadata(b, p)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777
            };
            // made 0700, parents too
            let d = root.path().join("a/b");
            private_dir(b, &d).unwrap();
            assert!(eitri::fs::is_dir(b, &d));
            assert_eq!(mode(&d), 0o700);
            // a directory of another mode is made 0700
            let open = root.path().join("open");
            eitri::fs::create_dir(b, &open).unwrap();
            eitri::fs::set_permissions(b, &open, std::fs::Permissions::from_mode(0o755)).unwrap();
            private_dir(b, &open).unwrap();
            assert_eq!(mode(&open), 0o700);
            // a link to a directory is refused, and what it points at is not chmodded
            let target = root.path().join("target");
            eitri::fs::create_dir(b, &target).unwrap();
            eitri::fs::set_permissions(b, &target, std::fs::Permissions::from_mode(0o755)).unwrap();
            let link = root.path().join("link");
            eitri::fs::symlink(b, &target, &link).unwrap();
            assert!(private_dir(b, &link).is_err());
            assert_eq!(mode(&target), 0o755);
            // a dangling link is refused and not followed
            let dangling = root.path().join("dangling");
            eitri::fs::symlink(b, root.path().join("nowhere"), &dangling).unwrap();
            assert!(private_dir(b, &dangling).is_err());
            assert!(!eitri::fs::present(b, root.path().join("nowhere")));
            // a file is refused
            let file = root.path().join("file");
            crate::testfs::write(b, &file, "").unwrap();
            assert!(private_dir(b, &file).is_err());
        })
        .unwrap();
    }

    #[test]
    fn private_dir_refuses_another_users_directory() {
        saman::entry(|b| {
            // review M14: only root can make one here (the container's root job)
            if !rustix::process::geteuid().is_root() {
                return;
            }
            let root = tempfile::tempdir().unwrap();
            let theirs = root.path().join("theirs");
            eitri::fs::create_dir(b, &theirs).unwrap();
            eitri::fs::set_permissions(b, &theirs, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::chown(&theirs, Some(65534), Some(65534)).unwrap();
            let e = private_dir(b, &theirs).unwrap_err();
            assert!(e.to_string().ends_with("belongs to another user"), "{e}");
            // and it is not chmodded
            assert_eq!(
                eitri::fs::metadata(b, &theirs)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        })
        .unwrap();
    }

    /// The refusal's text, or "ok".
    fn judged(b: &saman::Blocking, dir: &Path) -> String {
        match trusted_dir(b, dir) {
            Ok(_) => "ok".into(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => format!("missing: {e}"),
            Err(e) => {
                assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{e}");
                e.to_string()
            }
        }
    }

    #[test]
    fn trusted_dir_takes_only_a_private_directory_of_this_user() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let d = root.path().join("drgnx");
            assert!(judged(b, &d).starts_with("missing: "), "{}", judged(b, &d));
            eitri::fs::create_dir(b, &d).unwrap();
            for (mode, ok) in [
                (0o700, true),
                (0o500, true),
                (0o755, false),
                (0o711, false),
                (0o770, false),
                (0o701, false),
            ] {
                eitri::fs::set_permissions(b, &d, std::fs::Permissions::from_mode(mode)).unwrap();
                let got = judged(b, &d);
                if ok {
                    assert_eq!(got, "ok", "mode {mode:o}");
                } else {
                    assert!(
                        got.ends_with(&format!(
                            "is open to other users (mode {mode:o}; it must be 700)"
                        )),
                        "{got}"
                    );
                }
            }
            eitri::fs::set_permissions(b, &d, std::fs::Permissions::from_mode(0o700)).unwrap();
            // a link to a private directory is refused (never followed), and so is a file
            let link = root.path().join("link");
            eitri::fs::symlink(b, &d, &link).unwrap();
            assert!(
                judged(b, &link).ends_with("is not a directory"),
                "{}",
                judged(b, &link)
            );
            let file = root.path().join("file");
            crate::testfs::write(b, &file, "").unwrap();
            assert!(
                judged(b, &file).ends_with("is not a directory"),
                "{}",
                judged(b, &file)
            );
            // another user's (only root can make one here)
            if rustix::process::geteuid().is_root() {
                let theirs = root.path().join("theirs");
                eitri::fs::create_dir(b, &theirs).unwrap();
                eitri::fs::set_permissions(b, &theirs, std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                std::os::unix::fs::chown(&theirs, Some(65534), Some(65534)).unwrap();
                assert!(
                    judged(b, &theirs).ends_with("belongs to another user"),
                    "{}",
                    judged(b, &theirs)
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn what_is_in_a_trusted_dir_is_read_through_it_never_through_a_link() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let d = root.path().join("drgnx");
            eitri::fs::create_dir(b, &d).unwrap();
            eitri::fs::set_permissions(b, &d, std::fs::Permissions::from_mode(0o700)).unwrap();
            let fd = trusted_dir(b, &d).unwrap();
            crate::testfs::write(b, d.join("hub-x.cap"), "c").unwrap();
            let mut text = String::new();
            std::io::Read::read_to_string(
                &mut open_in_trusted(b, &fd, Path::new("hub-x.cap")).unwrap(),
                &mut text,
            )
            .unwrap();
            assert_eq!(text, "c");
            assert!(owned_in_trusted(b, &fd, Path::new("hub-x.cap")).is_ok());
            // not there
            let missing = open_in_trusted(b, &fd, Path::new("nope")).unwrap_err();
            assert_eq!(missing.kind(), io::ErrorKind::NotFound);
            assert_eq!(
                owned_in_trusted(b, &fd, Path::new("nope"))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::NotFound
            );
            // a link to a file elsewhere is not followed
            let outside = root.path().join("outside");
            crate::testfs::write(b, &outside, "secret").unwrap();
            eitri::fs::symlink(b, &outside, d.join("hub-y.cap")).unwrap();
            assert!(open_in_trusted(b, &fd, Path::new("hub-y.cap")).is_err());
            // a directory is no file
            eitri::fs::create_dir(b, d.join("sub")).unwrap();
            assert!(
                open_in_trusted(b, &fd, Path::new("sub"))
                    .unwrap_err()
                    .to_string()
                    .ends_with("is not a file")
            );
            if rustix::process::geteuid().is_root() {
                std::os::unix::fs::chown(d.join("hub-x.cap"), Some(65534), Some(65534)).unwrap();
                for e in [
                    open_in_trusted(b, &fd, Path::new("hub-x.cap")).unwrap_err(),
                    owned_in_trusted(b, &fd, Path::new("hub-x.cap")).unwrap_err(),
                ] {
                    assert!(e.to_string().ends_with("belongs to another user"), "{e}");
                }
            }
        })
        .unwrap();
    }
}
