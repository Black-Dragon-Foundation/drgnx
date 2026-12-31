//! The Seatbelt profile (SBPL) from a spec (Task 9; docs/develop/gleipnir.md, "macOS: Seatbelt"). Pure text, built on
//! every target, so its goldens and order checks run on Linux. Running `sandbox-exec` is `backend::macos`.
//!
//! macOS has no mount namespace: every path is seen at its own place, and what the program may touch is the profile's
//! allow list. Seatbelt denies by default and the last matching rule decides, so the order of the rules is the
//! policy ([`profile`] lists it). There is no SBPL evaluator here (review M6): the goldens pin the text, the order
//! checks pin the rule order, and the macOS rows check the real thing.

use crate::spec::{Mode, Net, Target, ValidSpec};
use crate::validate::{Refusal, Rule};
use std::path::{Component, Path, PathBuf};
use std::{fs, io};

/// The rules every profile starts with: Codex's Seatbelt base policy, unchanged (Apache-2.0; `sbpl/base.sbpl` names
/// the source). `(version 1)`, `(deny default)`, process exec and fork, the `hw.*` and `kern.*` sysctls (zsh exits
/// silently without them on macOS 26.5), user lookup, POSIX IPC and pseudo-terminals. No AppleEvents, no `lsopen`, no
/// LaunchServices and no Keychain.
pub const BASE: &str = include_str!("sbpl/base.sbpl");

/// The most bytes an SBPL string may hold between its quotes, escapes counted: `sandbox-exec` refuses a longer
/// literal ("Error reading string").
pub const MAX_LITERAL: usize = 1024;

/// Where the users' homes are on macOS.
pub const USERS_DIR: &str = "/Users";

/// What every profile reads, with everything under it, by true name: the system's roots, `/bin` and `/sbin` (real
/// directories on macOS), the process's own descriptors (`/dev/fd`), `/private/var/select` (the link `/bin/sh` and
/// xcrun follow), the time zones and xcode-select's link. Never all of `/dev`: [`DEVICES`].
pub const SYSTEM_READ: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library",
    "/opt/homebrew",
    "/private/etc",
    "/dev/fd",
    "/private/var/select",
    "/private/var/db/timezone",
    "/private/var/db/xcode_select_link",
];

/// The devices every profile reads, each by its own name: never the user's other terminals (`/dev/ttysN`, whose
/// keystrokes a process of the same user could read) nor disks. `/dev/tty` is the controlling terminal.
pub const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/dtracehelper",
];

/// Under the system's roots but never readable: Homebrew's data (the databases of Postgres, MySQL, Redis).
pub const SYSTEM_HIDDEN: &[&str] = &["/opt/homebrew/var", "/usr/local/var"];

/// The top-level links into `/private`: their own metadata only, so a path through one resolves. What they lead to
/// is allowed or not by its true name.
pub const LINKS: &[&str] = &["/tmp", "/var", "/etc"];

/// The system resolver's socket: every host name lookup goes through it. `Net::Shared` only.
pub const DNS_SOCKET: &str = "/private/var/run/mDNSResponder";

/// The resolver's configuration, read by resolvers that do not ask mDNSResponder (Go's). `Net::Shared` only.
pub const DNS_FILES: &[&str] = &["/private/var/run/resolv.conf"];

/// The mach services a networked CLI needs (TLS trust, the network's configuration, user dirs): Codex's
/// `seatbelt_network_policy.sbpl` (same commit and licence as the base) without `com.apple.SecurityServer`.
/// `Net::Shared` only: trustd and ocspd fetch certificate URLs outside the sandbox, a way past `(deny network*)`.
pub const NET_SERVICES: &[&str] = &[
    "com.apple.bsd.dirhelper",
    "com.apple.system.opendirectoryd.membership",
    "com.apple.networkd",
    "com.apple.ocspd",
    "com.apple.trustd.agent",
    "com.apple.SystemConfiguration.DNSConfiguration",
    "com.apple.SystemConfiguration.configd",
];

/// The build addition's devices beyond [`DEVICES`]: read by name (the automounter's no-wait node, which `realpath`
/// of `/net` paths opens).
pub const BUILD_DEVICES: &[&str] = &["/dev/autofs_nowait"];

/// The devices a build writes data to (never creates or unlinks): DTrace's helper, which every binary linked with
/// probes opens at start, and the controlling terminal.
pub const BUILD_DEVICE_WRITES: &[&str] = &["/dev/dtracehelper", "/dev/tty"];

/// The metadata a build's tools stat beyond [`LINKS`]: the true names of the temporary folders.
pub const BUILD_METADATA: &[&str] = &["/private/tmp", "/private/var/tmp"];

/// A build's `/bin/sh` here-documents, as regexes: bash 3.2 ignores TMPDIR for them and makes `sh-thd*` directly in
/// `/private/var/tmp` or `/private/tmp` (by true name), reads it back and unlinks it. A build may read and write those
/// names there and nothing else of either folder (the user's ruling, 2026-11-11); the files are bash's own (`O_EXCL`,
/// mode 0600).
pub const BUILD_HEREDOCS: &[&str] = &[
    "^/private/tmp/sh-thd[^/]*$",
    "^/private/var/tmp/sh-thd[^/]*$",
];

/// The folders [`BUILD_HEREDOCS`] are in, `file-write-data` on the folder itself only: bash takes a folder for its
/// here-documents only if `access(W_OK)` says it is writable (macOS CI round 21: without it bash fell back to the
/// read-only working directory). No data is written to a folder; making, removing or renaming in it stays denied.
pub const BUILD_HEREDOC_DIRS: &[&str] = &["/private/tmp", "/private/var/tmp"];

/// The mach services a build asks: the group membership the xcrun shims check, and the per-user folder's helper.
pub const BUILD_SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.membership",
    "com.apple.bsd.dirhelper",
];

/// What a Mac runner's build job may use beyond a session's profile (spike S2; docs/develop/gleipnir.md, "The build
/// addition"): every sysctl read, the whole Xcode app read-only when the developer dir is in one (xcodebuild, which
/// make's shim runs, loads its SharedFrameworks), the account's per-user folder read and written (clang's module
/// cache, the compilers' temporary files), [`BUILD_DEVICES`], [`BUILD_DEVICE_WRITES`], [`BUILD_METADATA`],
/// [`BUILD_SERVICES`] and [`BUILD_HEREDOCS`]. Never part of a session's profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacBuild {
    /// The account's per-user folder by true name (`getconf DARWIN_USER_DIR`'s parent, under `/private/var/folders`).
    pub user_dir: PathBuf,
}

/// The caller's macOS facts. Gleipnir reads neither itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacContext {
    /// The true name of the developer dir xcode-select's link selects (the Command Line Tools, or Xcode's
    /// `Contents/Developer`): `/usr/bin/git` is xcrun's shim and runs the git there, so the profile reads it. `None`:
    /// nothing beyond the system's roots.
    pub developer_dir: Option<PathBuf>,
    /// Where the users' homes are ([`USERS_DIR`]): denied before every allow.
    pub users_dir: PathBuf,
    /// A Mac runner's build job: the build addition ([`MacBuild`]); none for a session.
    pub build: Option<MacBuild>,
}

impl Default for MacContext {
    fn default() -> MacContext {
        MacContext {
            developer_dir: None,
            users_dir: PathBuf::from(USERS_DIR),
            build: None,
        }
    }
}

/// The Seatbelt profile of a spec validated for [`Target::Macos`]. In order (SBPL: the last matching rule decides):
///
/// 1. [`BASE`];
/// 2. AF_UNIX sockets may be made (pipes to children); connecting to one is decided at step 13;
/// 3. `(deny file-read* (subpath "/Users") …)`, before every allow;
/// 4. `/` itself, and the metadata of [`LINKS`] and of every directory above an allowed path (stat, never list);
/// 5. reads: [`SYSTEM_READ`], the developer dir (with `loopback`, an Xcode one's `../SharedFrameworks` too),
///    (shared) [`DNS_FILES`], `read`, `write`, `home`, `run`, `tmp`;
/// 6. [`DEVICES`], each by name; for a build ([`MacBuild`]), its addition: every sysctl, [`BUILD_DEVICES`],
///    [`BUILD_DEVICE_WRITES`], [`BUILD_SERVICES`] and [`BUILD_HEREDOCS`] (its per-user folder and Xcode app are in steps 5 and 8, its
///    [`BUILD_METADATA`] in step 4);
/// 7. [`SYSTEM_HIDDEN`] denied;
/// 8. writes: `write`, `home` when `rw`, `tmp`;
/// 9. `binds`, in order: readable, and writable for `rw` or denied writes for `ro` (the pins);
/// 10. `hide`: neither readable nor writable;
/// 11. no unlink (so no rename) of a writable root, nor of a directory between one and a pin or a hidden path; no
///     clone of a directory above a hidden path (`hide`, [`SYSTEM_HIDDEN`]): `clonefile` copies a whole tree, hidden
///     files too, and Seatbelt checks only the directory named;
/// 12. the network: shared allows outbound IP anywhere, AF_SYSTEM and [`NET_SERVICES`]; isolated is
///     `(deny network*)` and outbound to `localhost` on `mac_tcp_ports` only; with `loopback`, `localhost` on
///     `mac_loopback_ports` bound, accepted and connected to, and Unix sockets under `tmp` bound and accepted;
/// 13. every Unix socket denied, then each of `sockets` (and, shared, [`DNS_SOCKET`]) allowed by `path-literal`.
///
/// Every deny also holds for every case of its path (a `regex` of character classes: APFS ignores case, and whether
/// Seatbelt does is unverified); allows stay exact, so a path spelled otherwise is simply not allowed. Every path is
/// one [`quote`]d string. Refused: a spec for another target, a context path that is not absolute and in canonical
/// form, a developer dir that is `/` or holds `users_dir`, and a path SBPL cannot hold ([`quote`]).
pub fn profile(spec: &ValidSpec, mac: &MacContext) -> Result<String, Refusal> {
    if spec.target() != Target::Macos {
        let msg = format!(
            "sbpl: the spec was validated for {:?}, not Macos",
            spec.target()
        );
        return Err(malformed(msg, None));
    }
    let s = spec.spec();
    let users = context_path("users_dir", &mac.users_dir)?;
    if users == "/" {
        return Err(malformed(
            "sbpl: users_dir is /".into(),
            Some(&mac.users_dir),
        ));
    }
    let dev = match &mac.developer_dir {
        None => None,
        Some(d) => {
            let d = context_path("developer_dir", Path::new(d))?;
            if within(users, d) {
                let msg = format!("sbpl: developer_dir {d} holds {users}");
                return Err(malformed(msg, Some(Path::new(d))));
            }
            Some(d)
        }
    };
    let build = match &mac.build {
        None => None,
        Some(b) => {
            let u = context_path("build.user_dir", &b.user_dir)?;
            if u == "/" || within(u, users) || within(users, u) {
                let msg = format!("sbpl: build.user_dir {u} is / or meets {users}");
                return Err(malformed(msg, Some(&b.user_dir)));
            }
            Some(u)
        }
    };
    // the Xcode app around an Xcode developer dir (`…/Xcode.app/Contents/Developer`), for a build
    let xcode = build.and(dev).and_then(|d| {
        let app = d.strip_suffix("/Contents/Developer")?;
        app.ends_with(".app").then_some(app)
    });
    let shared = s.net == Net::Shared;
    let home = s.home.as_ref();
    let run = s.run.as_ref().map(|b| text(&b.source)).transpose()?;
    let tmp = s.tmp.as_deref().map(text).transpose()?;
    let read = texts(&s.read)?;
    let write = texts(&s.write)?;
    let hide = texts(&s.hide)?;
    let sockets = texts(&s.sockets)?;
    let home_src = home.map(|h| text(&h.source)).transpose()?;
    let binds = s
        .binds
        .iter()
        .map(|b| Ok((b.mode, text(&b.source)?)))
        .collect::<Result<Vec<_>, Refusal>>()?;

    let loopback = matches!(s.net, Net::Isolated { loopback: true, .. });
    // A debug session's LLDB.framework: Xcode keeps it beside its developer dir, not in it.
    let frameworks = dev
        .filter(|_| loopback)
        .and_then(|d| d.strip_suffix("/Contents/Developer"))
        .map(|app| format!("{app}/Contents/SharedFrameworks"));
    let mut reads: Vec<&str> = SYSTEM_READ.to_vec();
    reads.extend(dev);
    reads.extend(frameworks.as_deref());
    reads.extend(xcode.into_iter().chain(build));
    if shared {
        reads.extend(DNS_FILES);
    }
    reads.extend(read.iter().chain(&write).copied());
    reads.extend(home_src.into_iter().chain(run).chain(tmp));
    let reads = dedup(reads);
    let writes: Vec<&str> = write
        .iter()
        .copied()
        .chain(home.filter(|h| h.mode == Mode::Rw).and(home_src))
        .chain(tmp)
        .chain(build)
        .collect();
    let rw_binds = binds.iter().filter(|b| b.0 == Mode::Rw).map(|b| b.1);
    let ro_binds = binds.iter().filter(|b| b.0 == Mode::Ro).map(|b| b.1);
    let roots: Vec<&str> = writes.iter().copied().chain(rw_binds).collect();
    let protected: Vec<&str> = ro_binds.chain(hide.iter().copied()).collect();
    let moves = move_blocks(&roots, &protected);
    let hidden: Vec<&str> = hide.iter().chain(SYSTEM_HIDDEN).copied().collect();
    let clones = ancestors(&hidden);
    let meta_of: Vec<&str> = reads
        .iter()
        .chain(DEVICES)
        .copied()
        .chain(binds.iter().map(|b| b.1))
        .chain(sockets.iter().copied())
        .collect();
    let build_meta: &[&str] = if build.is_some() { BUILD_METADATA } else { &[] };
    let meta = dedup(
        LINKS
            .iter()
            .chain(build_meta)
            .copied()
            .chain(ancestors(&meta_of))
            .collect(),
    );
    let mut unix: Vec<&str> = sockets.clone();
    if shared {
        unix.push(DNS_SOCKET);
    }

    let mut out: Vec<String> = vec![
        "; gleipnir: the rules from the spec (gleipnir::sbpl::profile)".into(),
        "(allow system-socket (socket-domain AF_UNIX))".into(),
    ];
    let mut push = |r: Option<String>| out.extend(r);
    push(deny_any_case("file-read*", "subpath", &[users])?);
    push(rule("allow", "file-read*", "literal", &["/"])?);
    push(rule("allow", "file-read-metadata", "literal", &meta)?);
    push(rule("allow", "file-read*", "subpath", &reads)?);
    push(rule("allow", "file-read*", "literal", DEVICES)?);
    if build.is_some() {
        out_build(&mut push)?;
    }
    push(deny_any_case("file-read*", "subpath", SYSTEM_HIDDEN)?);
    push(rule("allow", "file-write*", "subpath", &writes)?);
    for (mode, p) in &binds {
        push(rule("allow", "file-read*", "subpath", &[p])?);
        push(match mode {
            Mode::Rw => rule("allow", "file-write*", "subpath", &[p])?,
            Mode::Ro => deny_any_case("file-write*", "subpath", &[p])?,
        });
    }
    if let Some(p) = &s.private {
        let root = text(&p.root)?;
        push(private_rule("deny", root, &p.names)?);
        push(private_rule("allow", root, &p.except)?);
        push(private_rule("deny", root, &p.listed)?);
        // any folder below the root may hold a private file, and a clone is judged by the folder it names alone
        push(deny_any_case("file-clone", "subpath", &[root])?);
    }
    push(deny_any_case("file-read* file-write*", "subpath", &hide)?);
    push(deny_any_case("file-write-unlink", "literal", &moves)?);
    push(deny_any_case("file-clone", "literal", &clones)?);
    match &s.net {
        Net::Shared => {
            push(Some("(allow network-outbound (remote ip \"*:*\"))".into()));
            push(Some(
                "(allow system-socket (require-all (socket-domain AF_SYSTEM) (socket-protocol 2)))"
                    .into(),
            ));
            push(rule("allow", "mach-lookup", "global-name", NET_SERVICES)?);
        }
        Net::None => push(Some("(deny network*)".into())),
        Net::Isolated {
            mac_tcp_ports,
            loopback,
            mac_loopback_ports,
            ..
        } => {
            push(Some("(deny network*)".into()));
            for port in mac_tcp_ports {
                push(Some(format!(
                    "(allow network-outbound (remote ip \"localhost:{port}\"))"
                )));
            }
            if *loopback {
                for port in mac_loopback_ports {
                    let ip = format!("\"localhost:{port}\"");
                    push(Some(format!("(allow network-bind (local ip {ip}))")));
                    push(Some(format!("(allow network-inbound (local ip {ip}))")));
                    push(Some(format!("(allow network-outbound (remote ip {ip}))")));
                }
                if let Some(t) = tmp {
                    let t = quote(t)?;
                    push(Some(format!(
                        "(allow network-bind (local unix-socket (subpath {t})))"
                    )));
                    push(Some(format!(
                        "(allow network-inbound (local unix-socket (subpath {t})))"
                    )));
                }
            }
        }
    }
    push(Some("(deny network-outbound (remote unix-socket))".into()));
    // the loopback flag: connect to the session's own sockets under tmp (after the deny, which would undo it)
    if let Net::Isolated { loopback: true, .. } = &s.net
        && let Some(t) = tmp
    {
        push(Some(format!(
            "(allow network-outbound (remote unix-socket (subpath {})))",
            quote(t)?
        )));
    }
    for sock in unix {
        push(Some(format!(
            "(allow network-outbound (remote unix-socket (path-literal {})))",
            quote(sock)?
        )));
    }
    Ok(format!("{BASE}\n{}\n", out.join("\n")))
}

/// The build addition's own rules (the paths are in the reads, writes and metadata): every sysctl, the build's devices
/// and services, and its here-documents ([`BUILD_HEREDOCS`]).
fn out_build(push: &mut impl FnMut(Option<String>)) -> Result<(), Refusal> {
    push(Some("(allow sysctl-read)".into()));
    push(rule("allow", "file-read*", "literal", BUILD_DEVICES)?);
    push(rule(
        "allow",
        "file-write-data",
        "literal",
        BUILD_DEVICE_WRITES,
    )?);
    push(rule("allow", "mach-lookup", "global-name", BUILD_SERVICES)?);
    push(rule(
        "allow",
        "file-read* file-write*",
        "regex",
        BUILD_HEREDOCS,
    )?);
    push(rule(
        "allow",
        "file-write-data",
        "literal",
        BUILD_HEREDOC_DIRS,
    )?);
    Ok(())
}

/// `s` as an SBPL string: in double quotes, with `"` and `\` escaped by a backslash. Refused: a control character
/// (newline, tab, NUL, DEL, C1: SBPL's reader would take some as escapes, and no path needs one) and a literal of more
/// than [`MAX_LITERAL`] bytes between the quotes.
pub fn quote(s: &str) -> Result<String, Refusal> {
    let short: String = s.chars().take(40).collect();
    if s.chars().any(char::is_control) {
        let msg = format!("sbpl: {s:?} holds a control character");
        return Err(malformed(msg, None));
    }
    let mut body = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if c == '"' || c == '\\' {
            body.push('\\');
        }
        body.push(c);
    }
    if body.len() > MAX_LITERAL {
        let msg = format!(
            "sbpl: {short:?}… is longer than a Seatbelt string may be ({MAX_LITERAL} bytes)"
        );
        return Err(malformed(msg, None));
    }
    Ok(format!("\"{body}\""))
}

/// A new directory for a session's `TMPDIR`: `parent/gleipnir-SID-RANDOM`, mode 0700, made with `mkdir` (so nothing
/// planted before is used: an existing name is never reused, another random suffix is tried), returned as its true
/// name. `sid` is a plain name: letters, digits, `.`, `_`, `-`, not starting with `.` or `-`, at most 64 bytes.
/// Removing it is the caller's job.
pub fn session_tmpdir(b: &saman::Blocking, parent: &Path, sid: &str) -> io::Result<PathBuf> {
    use rustix::fs::{Mode as Perm, OFlags};
    use std::os::unix::fs::DirBuilderExt;
    let plain = !sid.is_empty()
        && sid.len() <= 64
        && sid.starts_with(|c: char| c.is_ascii_alphanumeric())
        && sid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !plain {
        let msg = format!("{sid:?} is not a session id for a directory name");
        return Err(io::Error::new(io::ErrorKind::InvalidInput, msg));
    }
    for _ in 0..8 {
        let mut bytes = [0u8; 8];
        io::Read::read_exact(&mut eitri::fs::open(b, "/dev/urandom")?, &mut bytes)?;
        let dir = parent.join(format!("gleipnir-{sid}-{:016x}", u64::from_ne_bytes(bytes)));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                // The umask can only take bits away; set 0700 exactly, on the directory itself, never through a link.
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                let fd = rustix::fs::open(&dir, flags, Perm::empty())?;
                rustix::fs::fchmod(&fd, Perm::from_raw_mode(0o700))?;
                return eitri::fs::canonicalize(b, &dir);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no fresh name for a session TMPDIR after 8 tries",
    ))
}

fn malformed(message: String, path: Option<&Path>) -> Refusal {
    Refusal {
        rule: Rule::Malformed,
        path: path.map(Path::to_path_buf),
        message,
    }
}

/// A spec path as text: validation already refused anything but UTF-8.
fn text(p: &Path) -> Result<&str, Refusal> {
    p.to_str().ok_or_else(|| Refusal {
        rule: Rule::NotUtf8,
        path: Some(p.to_path_buf()),
        message: format!("sbpl: {} is not UTF-8", p.display()),
    })
}

fn texts(ps: &[PathBuf]) -> Result<Vec<&str>, Refusal> {
    ps.iter().map(|p| text(p)).collect()
}

/// A context path: UTF-8, absolute and in canonical form (no `//`, `.`, `..` or trailing slash).
fn context_path<'a>(key: &str, p: &'a Path) -> Result<&'a str, Refusal> {
    let t = text(p)?;
    let canonical = p.is_absolute()
        && p.components().collect::<PathBuf>().as_os_str() == p.as_os_str()
        && p.components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    if !canonical {
        let msg = format!("sbpl: {key} {t:?} is not an absolute path in canonical form");
        return Err(malformed(msg, Some(p)));
    }
    Ok(t)
}

/// Is `p` `dir` or inside it, ignoring case (macOS)? Paths in canonical form, so components are the whole answer.
fn within(p: &str, dir: &str) -> bool {
    Path::new(&p.to_lowercase()).starts_with(dir.to_lowercase())
}

fn dedup(v: Vec<&str>) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::with_capacity(v.len());
    for p in v {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Every directory above `paths` but `/`, without duplicates, in order.
fn ancestors<'a>(paths: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    for p in paths {
        let mut d = *p;
        while let Some(i) = d.rfind('/').filter(|&i| i > 0) {
            d = &d[..i];
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

/// The directories that must not be unlinked or renamed, since a rename carries a path's contents to a name no rule
/// covers: every root, then every directory from a root down to the parent of each protected path (a read-only pin or
/// a hidden path) inside it. The protected paths themselves have their own denies. A path outside a root stops at
/// its first parent, which is outside too.
fn move_blocks<'a>(roots: &[&'a str], protected: &[&'a str]) -> Vec<&'a str> {
    let mut out = roots.to_vec();
    for p in protected {
        for r in roots {
            let mut d = *p;
            while let Some(i) = d.rfind('/').filter(|&i| i > 0) {
                d = &d[..i];
                if !within(d, r) {
                    break;
                }
                out.push(d);
            }
        }
    }
    dedup(out)
}

/// One rule, one filter a line: `(ACTION OPS\n  (FILTER "p")…)`; `None` without paths.
fn rule(action: &str, ops: &str, filter: &str, paths: &[&str]) -> Result<Option<String>, Refusal> {
    if paths.is_empty() {
        return Ok(None);
    }
    let mut r = format!("({action} {ops}");
    for p in paths {
        r.push_str(&format!("\n  ({filter} {})", quote(p)?));
    }
    r.push(')');
    Ok(Some(r))
}

/// PATH as its bytes can be written: as it is, and in the composed and the decomposed Unicode form where those differ
/// (`é` as one letter, or `e` with a mark). The user sees one name; a rule compares bytes.
fn unicode_forms(path: &str) -> Vec<String> {
    use unicode_normalization::UnicodeNormalization as _;
    let mut all = vec![path.to_owned()];
    if !path.is_ascii() {
        for other in [path.nfc().collect::<String>(), path.nfd().collect()] {
            if !all.contains(&other) {
                all.push(other);
            }
        }
    }
    all
}

/// The regex of the pattern GLOB ([`crate::spec::Private`]) below ROOT, in every case of the letters.
fn glob_regex(root: &str, glob: &str) -> String {
    let literal = |re: &mut String, text: &mut String| {
        if !text.is_empty() {
            let any_case = case_regex(text, false);
            let body = any_case.strip_prefix('^').unwrap_or(&any_case);
            re.push_str(body.strip_suffix('$').unwrap_or(body));
            text.clear();
        }
    };
    let (mut re, mut text) = (String::from("^"), format!("{root}/"));
    let mut rest = glob;
    while let Some(c) = rest.chars().next() {
        let (piece, taken) = if rest.starts_with("**/") {
            ("(.*/)?", 3)
        } else if rest == "**" {
            (".*", 2)
        } else if c == '*' {
            ("[^/]*", 1)
        } else if c == '?' {
            ("[^/]", 1)
        } else {
            text.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        };
        literal(&mut re, &mut text);
        re.push_str(piece);
        rest = &rest[taken..];
    }
    literal(&mut re, &mut text);
    re.push('$');
    re
}

/// ACTION on reading each file that one of GLOBS means below ROOT.
fn private_rule(action: &str, root: &str, globs: &[String]) -> Result<Option<String>, Refusal> {
    if globs.is_empty() {
        return Ok(None);
    }
    let mut r = format!("({action} file-read*");
    for glob in globs {
        for form in unicode_forms(root) {
            let re = quote(&glob_regex(&form, glob)).map_err(|_| {
                malformed(
                    format!(
                        "sbpl: {glob} below {root} is too long to be kept private: its any-case form is longer than a Seatbelt string may be ({MAX_LITERAL} bytes)"
                    ),
                    Some(Path::new(glob)),
                )
            })?;
            r.push_str(&format!("\n  (regex {re})"));
        }
    }
    r.push(')');
    Ok(Some(r))
}

/// A deny of `ops` on each path as `filter` and again as [`case_regex`], so it holds for every case of the path.
fn deny_any_case(ops: &str, filter: &str, paths: &[&str]) -> Result<Option<String>, Refusal> {
    if paths.is_empty() {
        return Ok(None);
    }
    let mut r = format!("(deny {ops}");
    for entry in paths {
        for p in unicode_forms(entry) {
            let re = case_regex(&p, filter == "subpath");
            // a path whose every-case form does not fit one Seatbelt string is refused by name, never left open. The
            // whole entry is named, so that it can be shortened, or its folder listed
            let re = quote(&re).map_err(|_| {
                malformed(
                    format!(
                        "sbpl: {entry} is too long to be hidden: its any-case form is longer than a Seatbelt string may be ({MAX_LITERAL} bytes)"
                    ),
                    Some(Path::new(entry)),
                )
            })?;
            r.push_str(&format!("\n  ({filter} {})\n  (regex {re})", quote(&p)?));
        }
    }
    r.push(')');
    Ok(Some(r))
}

/// Letters case-insensitive APFS also takes for a lowercase letter, beyond its own two cases: Unicode case folding
/// (CaseFolding.txt) maps U+212A KELVIN SIGN to `k`, U+017F LONG S to `s` and U+212B ANGSTROM SIGN to `å`. A deny of
/// `.secrets` must also hold for `.ſecrets` (gate review S8), whichever spelling Seatbelt compares.
const FOLDS_TO: &[(char, char)] = &[('k', '\u{212A}'), ('s', '\u{17F}'), ('å', '\u{212B}')];

/// The letters that case-insensitive APFS folds to several: Unicode's full case folding (CaseFolding.txt, status F,
/// Unicode 16.0; © Unicode, Inc., under the Unicode License v3), the entries whose result is ASCII letters: `ß` and `ẞ`
/// (`ss`) and the Latin ligatures U+FB00 to U+FB06. The macOS 27 runner's controls reached a hidden `straße` as
/// `STRASSE`, `config` as `conﬁg` and `flags` as `ﬂags`, and not a hidden `id` as `İd` (`İ` folds to `i` and a
/// combining dot, which is no ASCII letters, so it is no entry here), the pattern of full folding: so every entry is
/// taken, each folded text with its spellings. The other F entries end in a combining mark or a non-ASCII letter
/// (`ŉ`, `ǰ`, `ẖ`, Greek, Armenian), which no ASCII path holds.
const FULL_FOLDS: &[(&str, &[char])] = &[
    ("ss", &['\u{DF}', '\u{1E9E}']),
    ("ff", &['\u{FB00}']),
    ("fi", &['\u{FB01}']),
    ("fl", &['\u{FB02}']),
    ("ffi", &['\u{FB03}']),
    ("ffl", &['\u{FB04}']),
    ("st", &['\u{FB05}', '\u{FB06}']),
];

/// More than this many bytes of regex while building one: the path is refused (see [`case_regex`]).
const REGEX_BUDGET: usize = 16 * 1024;

/// `c` as the letters it stands for, lowercase ASCII: a [`FULL_FOLDS`] letter as its folded text, `ſ` as `s`, an ASCII
/// letter lowercased; any other character as itself.
fn fold_letters(c: char) -> Vec<char> {
    if let Some((text, _)) = FULL_FOLDS
        .iter()
        .find(|(_, spellings)| spellings.contains(&c))
    {
        text.chars().collect()
    } else if c == '\u{17F}' {
        vec!['s']
    } else {
        vec![c.to_ascii_lowercase()]
    }
}

/// `path` as a regex that matches it in any case: an ASCII letter as a class of both cases (`[Gg]`), a letter with
/// more spellings ([`FOLDS_TO`]: `(k|K|K)`) or a non-ASCII letter with case variants as a group of them (`(é|É)`), a
/// regex metacharacter escaped. Letters that [`FULL_FOLDS`] folds to several are matched by their folded text: each
/// stretch of the path where a folded text can start (`ss`, `ff`, `fi`, `fl`, `ffi`, `ffl`, `st`, overlapping ones
/// together) is a group of every way to spell it ([`fold_zone`]: `ß` and `ss` both give
/// `((s|S|ſ)(s|S|ſ)|(ß|ẞ))`), so a hidden `straße` is closed as `STRASSE`, a hidden `.ssh` as `.ßh`, `config` as
/// `conﬁg` and `office` as `oﬃce`. No `(?i)`, which SBPL is not known to support. `whole`: the path and everything under
/// it (as `subpath`); else the path alone (as `literal`). A path whose regex outgrows [`REGEX_BUDGET`] gets one longer
/// than [`MAX_LITERAL`], which [`quote`] refuses: it is never cut short.
fn case_regex(path: &str, whole: bool) -> String {
    let cs: Vec<char> = path.chars().flat_map(fold_letters).collect();
    // where a folded text starts, and where it ends
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for i in 0..cs.len() {
        for (text, _) in FULL_FOLDS {
            let n = text.chars().count();
            if cs.len() - i >= n && text.chars().zip(&cs[i..]).all(|(a, &b)| a == b) {
                spans.push((i, i + n));
            }
        }
    }
    let mut re = String::from("^");
    let mut i = 0;
    while i < cs.len() {
        // the zone starting here: the spans that overlap, joined
        let mut end = spans
            .iter()
            .filter(|&&(a, _)| a == i)
            .map(|&(_, b)| b)
            .max()
            .unwrap_or(i);
        if end == i {
            re.push_str(&letter_regex(cs[i]));
            i += 1;
            continue;
        }
        let mut grown = true;
        while grown {
            grown = false;
            for &(a, b) in &spans {
                if a < end && b > end {
                    end = b;
                    grown = true;
                }
            }
        }
        match fold_zone(&cs, &spans, i, end) {
            Some(z) => re.push_str(&z),
            None => return format!("^{}", "x".repeat(MAX_LITERAL + 1)),
        }
        i = end;
        if re.len() > REGEX_BUDGET {
            return format!("^{}", "x".repeat(MAX_LITERAL + 1));
        }
    }
    re.push_str(if whole { "(/.*)?$" } else { "$" });
    re
}

/// Every spelling of the folded letters `cs[lo..hi]` as one regex: the letters one by one, or a [`FULL_FOLDS`] character
/// for the letters of a span. Split at the middle: a spelling either has a boundary there (the first half's spellings,
/// then the second's) or a span across it (the letters either side, and the span's characters in between). Exact, and
/// its size grows as a power of the length (15 s's: 919 bytes), where listing every spelling grows as their number does.
/// `None` once it outgrows [`REGEX_BUDGET`].
fn fold_zone(cs: &[char], spans: &[(usize, usize)], lo: usize, hi: usize) -> Option<String> {
    match hi - lo {
        0 => return Some(String::new()),
        1 => return Some(letter_regex(cs[lo])),
        _ => {}
    }
    let m = lo + (hi - lo) / 2;
    let mut alts = vec![format!(
        "{}{}",
        fold_zone(cs, spans, lo, m)?,
        fold_zone(cs, spans, m, hi)?
    )];
    for &(a, b) in spans {
        if lo <= a && a < m && m < b && b <= hi {
            let text: String = cs[a..b].iter().collect();
            let spellings = FULL_FOLDS.iter().find(|(t, _)| *t == text)?.1;
            let own = if spellings.len() == 1 {
                spellings[0].to_string()
            } else {
                format!(
                    "({})",
                    spellings
                        .iter()
                        .map(char::to_string)
                        .collect::<Vec<_>>()
                        .join("|")
                )
            };
            alts.push(format!(
                "{}{own}{}",
                fold_zone(cs, spans, lo, a)?,
                fold_zone(cs, spans, b, hi)?
            ));
        }
    }
    let re = format!("({})", alts.join("|"));
    (re.len() <= REGEX_BUDGET).then_some(re)
}

/// `c` in each of its cases, as a regex: `[Gg]`, `(k|K|K)`, `(é|É)`, or `c` itself, escaped if a metacharacter.
fn letter_regex(c: char) -> String {
    let lower = single(c.to_lowercase());
    // c, its lowercase and uppercase, the uppercase of its lowercase (a Kelvin sign's lowercase is `k`, whose
    // uppercase is `K`), and the other spellings of that lowercase.
    let mut vars: Vec<char> = vec![c];
    let more = [
        lower,
        single(c.to_uppercase()),
        lower.and_then(|l| single(l.to_uppercase())),
    ];
    let folds = FOLDS_TO
        .iter()
        .filter(|(base, _)| Some(*base) == lower)
        .map(|&(_, extra)| extra);
    for v in more.into_iter().flatten().chain(folds) {
        if !vars.contains(&v) {
            vars.push(v);
        }
    }
    if c.is_ascii_alphabetic() && vars.len() == 2 {
        format!("[{}{}]", c.to_ascii_uppercase(), c.to_ascii_lowercase())
    } else if vars.len() > 1 {
        let alts: Vec<String> = vars.iter().map(char::to_string).collect();
        format!("({})", alts.join("|"))
    } else if ".^$*+?()[]{}|\\".contains(c) {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

/// The one character `it` yields, or `None` when it yields none or several (`ß` uppercases to `SS`).
fn single(mut it: impl Iterator<Item = char>) -> Option<char> {
    let one = it.next()?;
    it.next().is_none().then_some(one)
}

/// A small S-expression reader for the order checks and the `sbpl_quote` fuzz target (review M4): lists, `;`
/// comments, `"…"` strings with `\"` and `\\` (any other escape is an error), `#"…"` regex strings without escapes, and
/// atoms. Unbalanced input and an unclosed string are errors.
#[cfg(any(test, feature = "fuzzing"))]
pub mod sexp {
    /// One form.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Sexp {
        List(Vec<Sexp>),
        Str(String),
        Atom(String),
    }

    /// Every top-level form of `text`.
    pub fn read(text: &str) -> villa::Result<Vec<Sexp>> {
        let mut stack: Vec<Vec<Sexp>> = vec![Vec::new()];
        let mut cs = text.char_indices().peekable();
        while let Some((at, c)) = cs.next() {
            let form = match c {
                ';' => {
                    cs.find(|&(_, c)| c == '\n');
                    continue;
                }
                '(' => {
                    stack.push(Vec::new());
                    continue;
                }
                ')' if stack.len() > 1 => Sexp::List(stack.pop().unwrap_or_default()),
                ')' => return Err(villa::Error::invalid(format!("an unmatched ) at {at}"))),
                '"' => Sexp::Str(string(&mut cs, true, at)?),
                '#' if cs.peek().is_some_and(|&(_, c)| c == '"') => {
                    cs.next();
                    Sexp::Str(string(&mut cs, false, at)?)
                }
                c if c.is_whitespace() => continue,
                c => {
                    let mut a = String::from(c);
                    while let Some(&(_, c)) = cs.peek() {
                        if c.is_whitespace() || "();\"".contains(c) {
                            break;
                        }
                        a.push(c);
                        cs.next();
                    }
                    Sexp::Atom(a)
                }
            };
            if let Some(list) = stack.last_mut() {
                list.push(form);
            }
        }
        match <[_; 1]>::try_from(stack) {
            Ok([top]) => Ok(top),
            Err(_) => Err(villa::Error::invalid("a list is not closed")),
        }
    }

    /// The rest of a string opened at `at`. `escapes`: `\"` and `\\` (any other escape is an error); else a `#"…"`
    /// string, which ends at the next `"`.
    fn string(
        cs: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
        escapes: bool,
        at: usize,
    ) -> villa::Result<String> {
        let mut s = String::new();
        loop {
            match cs.next() {
                None => {
                    return Err(villa::Error::invalid(format!(
                        "the string at {at} is not closed"
                    )));
                }
                Some((_, '"')) => return Ok(s),
                Some((_, '\\')) if escapes => match cs.next() {
                    Some((_, c @ ('"' | '\\'))) => s.push(c),
                    other => {
                        return Err(villa::Error::invalid(format!(
                            "the escape {other:?} in the string at {at}"
                        )));
                    }
                },
                Some((_, c)) => s.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sexp::{self, Sexp};
    use super::*;
    use crate::spec::{Bind, Layers, Spec};
    use std::os::unix::fs::PermissionsExt;

    // ---- fixtures ----

    const TMP: &str = "/private/var/folders/zz/T/gleipnir-S1-0123";
    const DEV: &str = "/Applications/Xcode.app/Contents/Developer";

    fn bind(mode: Mode, p: &str) -> Bind {
        Bind {
            mode,
            source: p.into(),
            dest: p.into(),
        }
    }

    fn isolated() -> Net {
        Net::Isolated {
            relay: vec![],
            mac_tcp_ports: vec![3128, 3129],
            loopback: false,
            mac_loopback_ports: vec![],
        }
    }

    /// A job's spec on a Mac: the task folder writable with its `.git` pinned and a `.env` hidden, a private home, an
    /// object store, the session dir with one socket and a TMPDIR.
    fn spec(net: Net) -> Spec {
        Spec {
            read: vec!["/opt/tools/node".into()],
            write: vec!["/w/task".into()],
            hide: vec!["/w/task/conf/.env".into()],
            sockets: vec!["/w/run/s/S1/gw.sock".into()],
            binds: vec![bind(Mode::Ro, "/w/task/.git"), bind(Mode::Rw, "/w/objects")],
            home: Some(bind(Mode::Rw, "/w/state/home-1")),
            run: Some(bind(Mode::Ro, "/w/run/s/S1")),
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            chdir: "/w/task".into(),
            net,
            tmp: Some(TMP.into()),
            layers: Layers::for_target(Target::Macos),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        }
    }

    fn mac() -> MacContext {
        MacContext {
            developer_dir: Some(DEV.into()),
            users_dir: USERS_DIR.into(),
            build: None,
        }
    }

    const USER_DIR: &str = "/private/var/folders/zz/abc123";

    fn build() -> MacContext {
        MacContext {
            build: Some(MacBuild {
                user_dir: USER_DIR.into(),
            }),
            ..mac()
        }
    }

    fn try_prof(spec: Spec, mac: &MacContext) -> Result<String, Refusal> {
        profile(&ValidSpec::assume_valid(spec, Target::Macos), mac)
    }

    fn prof(spec: Spec) -> String {
        try_prof(spec, &mac()).unwrap()
    }

    // ---- reading the profile back ----

    /// The profile's own rules: everything after the base, which every profile starts with.
    fn own(text: &str) -> Vec<Sexp> {
        assert!(text.starts_with(BASE), "the profile starts with the base");
        sexp::read(&text[BASE.len()..]).unwrap()
    }

    fn atom(s: &Sexp) -> Option<&str> {
        match s {
            Sexp::Atom(a) => Some(a),
            _ => None,
        }
    }

    fn string(s: &Sexp) -> Option<&str> {
        match s {
            Sexp::Str(a) => Some(a),
            _ => None,
        }
    }

    fn items(s: &Sexp) -> &[Sexp] {
        match s {
            Sexp::List(l) => l,
            _ => panic!("not a list: {s:?}"),
        }
    }

    /// A rule `(ACTION OP… FILTER…)`: its action, its operations (the atoms) and its filters (the lists).
    struct R<'a> {
        action: &'a str,
        ops: Vec<&'a str>,
        filters: Vec<&'a Sexp>,
    }

    fn rule(f: &Sexp) -> R<'_> {
        let l = items(f);
        R {
            action: atom(&l[0]).unwrap(),
            ops: l[1..].iter().filter_map(atom).collect(),
            filters: l[1..]
                .iter()
                .filter(|x| matches!(x, Sexp::List(_)))
                .collect(),
        }
    }

    fn rules(forms: &[Sexp]) -> Vec<R<'_>> {
        forms.iter().map(rule).collect()
    }

    /// The strings of a rule's filters named `name`: `(subpath "a") (subpath "b")` → `["a", "b"]`.
    fn args<'a>(r: &R<'a>, name: &str) -> Vec<&'a str> {
        r.filters
            .iter()
            .filter(|f| atom(&items(f)[0]) == Some(name))
            .filter_map(|f| items(f).get(1).and_then(string))
            .collect()
    }

    fn is(r: &R<'_>, action: &str, ops: &[&str]) -> bool {
        r.action == action && r.ops == ops
    }

    /// The index of the one rule that matches `pred`.
    fn one(rs: &[R<'_>], what: &str, pred: impl Fn(&R<'_>) -> bool) -> usize {
        let hits: Vec<usize> = (0..rs.len()).filter(|&i| pred(&rs[i])).collect();
        assert_eq!(hits.len(), 1, "{what}: {hits:?}");
        hits[0]
    }

    /// One piece of a [`re_match`] regex: a character out of a set (or, negated, not out of it), a group of alternatives,
    /// or a piece any number of times or at most once.
    enum Re {
        One(Vec<char>),
        Not(Vec<char>),
        Alt(Vec<Vec<Re>>),
        Star(Box<Re>),
        Maybe(Box<Re>),
    }

    /// The alternatives of `cs` from `at` to the `)` that closes `depth` (or the end, at depth 0).
    fn re_parse(cs: &[char], at: &mut usize, depth: usize, re: &str) -> Vec<Vec<Re>> {
        let mut alts = vec![Vec::new()];
        while let Some(&c) = cs.get(*at) {
            *at += 1;
            let piece = match c {
                '\\' => {
                    *at += 1;
                    Re::One(vec![cs[*at - 1]])
                }
                '[' => {
                    let end = *at
                        + cs[*at..]
                            .iter()
                            .position(|&c| c == ']')
                            .expect("a closed class");
                    let set = cs[*at..end].to_vec();
                    *at = end + 1;
                    match set.split_first() {
                        Some(('^', rest)) => Re::Not(rest.to_vec()),
                        _ => Re::One(set),
                    }
                }
                '.' => Re::Not(Vec::new()),
                '*' | '?' => {
                    let last = alts.last_mut().unwrap();
                    let before = Box::new(last.pop().expect("a piece to repeat"));
                    last.push(if c == '*' {
                        Re::Star(before)
                    } else {
                        Re::Maybe(before)
                    });
                    continue;
                }
                '(' => Re::Alt(re_parse(cs, at, depth + 1, re)),
                ')' if depth > 0 => return alts,
                '|' if depth > 0 => {
                    alts.push(Vec::new());
                    continue;
                }
                '^' | '$' | '+' | ')' | ']' | '{' | '}' | '|' => {
                    panic!("unescaped {c} in {re}")
                }
                c => Re::One(vec![c]),
            };
            alts.last_mut().unwrap().push(piece);
        }
        assert_eq!(depth, 0, "an unclosed ( in {re}");
        alts
    }

    /// Every position `seq` can end at in `s` when it starts at `from`.
    fn re_ends(seq: &[Re], s: &[char], from: usize) -> Vec<usize> {
        let mut at = vec![from];
        for piece in seq {
            let mut next = Vec::new();
            for &p in &at {
                match piece {
                    Re::One(set) => {
                        if s.get(p).is_some_and(|c| set.contains(c)) {
                            next.push(p + 1);
                        }
                    }
                    Re::Not(set) => {
                        if s.get(p).is_some_and(|c| !set.contains(c)) {
                            next.push(p + 1);
                        }
                    }
                    Re::Alt(alts) => alts.iter().for_each(|a| next.extend(re_ends(a, s, p))),
                    Re::Maybe(one) => {
                        next.push(p);
                        next.extend(re_ends(std::slice::from_ref(&**one), s, p));
                    }
                    Re::Star(one) => {
                        let mut seen = vec![p];
                        let mut from = 0;
                        while from < seen.len() {
                            for end in re_ends(std::slice::from_ref(&**one), s, seen[from]) {
                                if !seen.contains(&end) {
                                    seen.push(end);
                                }
                            }
                            from += 1;
                        }
                        next.extend(seen);
                    }
                }
            }
            next.sort_unstable();
            next.dedup();
            at = next;
        }
        at
    }

    /// Does `re`, a regex [`profile`] made (`^`, `\c`, `[Aa]`, groups of alternatives such as `(é|É)` or `(ss|ß)`,
    /// nested, then `(/.*)?$` or `$`), match `s`? Only that shape is understood; anything else fails the test.
    fn re_match(re: &str, s: &str) -> bool {
        let (body, whole) = if let Some(b) = re.strip_suffix("(/.*)?$") {
            (b, true)
        } else {
            (re.strip_suffix('$').expect("ends in $"), false)
        };
        let cs: Vec<char> = body
            .strip_prefix('^')
            .expect("starts with ^")
            .chars()
            .collect();
        let alts = re_parse(&cs, &mut 0, 0, re);
        let sc: Vec<char> = s.chars().collect();
        re_ends(&[Re::Alt(alts)], &sc, 0)
            .into_iter()
            .any(|e| e == sc.len() || (whole && sc[e] == '/'))
    }

    /// A deny's paths and regexes, in pairs: `(F "p") (regex "r")`.
    fn deny_pairs<'a>(r: &R<'a>, filter: &str) -> Vec<(&'a str, &'a str)> {
        let paths = args(r, filter);
        let res = args(r, "regex");
        assert_eq!(paths.len(), res.len(), "a regex for every path");
        paths.into_iter().zip(res).collect()
    }

    // ---- the tests ----

    #[test]
    fn golden_shared() {
        let p = prof(spec(Net::Shared));
        insta::assert_snapshot!("golden_shared", &p[BASE.len()..]);
    }

    #[test]
    fn golden_build() {
        let p = try_prof(spec(isolated()), &build()).unwrap();
        insta::assert_snapshot!("golden_build", &p[BASE.len()..]);
    }

    /// [D] The build addition: every sysctl read, the whole Xcode app and the per-user folder read, the per-user folder
    /// written, the build's devices, metadata and services; the reads before Homebrew's data is denied, everything
    /// before the network is (the last matching rule decides). A session's profile has none of it.
    #[test]
    fn the_build_addition_only_for_a_build() {
        let p = try_prof(spec(isolated()), &build()).unwrap();
        let forms = own(&p);
        let rs = rules(&forms);
        let sysctl = one(&rs, "every sysctl", |r| {
            is(r, "allow", &["sysctl-read"]) && r.filters.is_empty()
        });
        let read = one(&rs, "the reads", |r| {
            is(r, "allow", &["file-read*"]) && args(r, "subpath").contains(&"/usr")
        });
        for want in ["/Applications/Xcode.app", USER_DIR] {
            assert!(args(&rs[read], "subpath").contains(&want), "{want}");
        }
        let write = one(&rs, "the writes", |r| {
            is(r, "allow", &["file-write*"]) && args(r, "subpath").contains(&"/w/task")
        });
        assert!(args(&rs[write], "subpath").contains(&USER_DIR));
        let dev = one(&rs, "the build's devices", |r| {
            is(r, "allow", &["file-read*"]) && args(r, "literal") == BUILD_DEVICES
        });
        let dw = one(&rs, "device writes", |r| {
            is(r, "allow", &["file-write-data"]) && args(r, "literal") == BUILD_DEVICE_WRITES
        });
        assert_eq!(args(&rs[dw], "literal"), BUILD_DEVICE_WRITES);
        let svc = one(&rs, "the build's services", |r| {
            is(r, "allow", &["mach-lookup"])
        });
        assert_eq!(args(&rs[svc], "global-name"), BUILD_SERVICES);
        let meta = one(&rs, "metadata", |r| is(r, "allow", &["file-read-metadata"]));
        for m in BUILD_METADATA {
            assert!(args(&rs[meta], "literal").contains(m), "{m}");
        }
        let hidden = one(&rs, "Homebrew's data denied", |r| {
            is(r, "deny", &["file-read*"]) && args(r, "subpath") == SYSTEM_HIDDEN
        });
        let net = one(&rs, "no network", |r| is(r, "deny", &["network*"]));
        // the reads before Homebrew's data is denied; the writes (step 8) after it, which denies only reads
        for i in [sysctl, read, dev, dw, svc] {
            assert!(i < hidden && i < net, "{i} before {hidden} and {net}");
        }
        assert!(hidden < write && write < net, "{hidden} < {write} < {net}");

        let session = prof(spec(isolated()));
        let srs_forms = own(&session);
        let srs = rules(&srs_forms);
        assert!(!srs.iter().any(|r| is(r, "allow", &["sysctl-read"])));
        assert!(
            !srs.iter()
                .any(|r| is(r, "allow", &["file-write-data"]) || is(r, "allow", &["mach-lookup"]))
        );
        // the app's metadata is read (an ancestor of the developer dir), never the app itself
        assert!(
            !session.contains("(subpath \"/Applications/Xcode.app\")")
                && !session.contains(USER_DIR)
        );
    }

    /// [D] A build's /bin/sh here-documents: bash 3.2 ignores TMPDIR for them and makes `sh-thd*` in /private/tmp or
    /// /private/var/tmp, so a build may read and write those names there, directly in those folders, and nothing else
    /// of either; a session may not.
    #[test]
    fn a_build_makes_only_its_here_documents_in_tmp() {
        let p = try_prof(spec(isolated()), &build()).unwrap();
        let forms = own(&p);
        let rs = rules(&forms);
        let hd = one(&rs, "the here-documents", |r| {
            is(r, "allow", &["file-read*", "file-write*"]) && !args(r, "regex").is_empty()
        });
        let res = args(&rs[hd], "regex");
        assert_eq!(res, BUILD_HEREDOCS);
        // each is `^<folder>/sh-thd[^/]*$`: a name directly in the folder
        let matches = |re: &str, s: &str| {
            let prefix = re
                .strip_prefix('^')
                .and_then(|r| r.strip_suffix("[^/]*$"))
                .expect("^<prefix>[^/]*$");
            s.strip_prefix(prefix)
                .is_some_and(|rest| !rest.contains('/'))
        };
        let any = |s: &str| res.iter().any(|re| matches(re, s));
        for ok in [
            "/private/tmp/sh-thd.a1b2",
            "/private/var/tmp/sh-thd-1794375920",
        ] {
            assert!(any(ok), "{ok}");
        }
        for no in [
            "/private/tmp/other",
            "/private/tmp/sh-thd.d/inside",
            "/private/tmp/x/sh-thd1",
            "/tmp/sh-thd1",
            "/private/var/folders/sh-thd1",
        ] {
            assert!(!any(no), "{no}");
        }
        // the folders themselves only `file-write-data` (bash's access check), by name
        let dirs = one(&rs, "the here-documents' folders", |r| {
            is(r, "allow", &["file-write-data"]) && args(r, "literal") == BUILD_HEREDOC_DIRS
        });
        // the rest of /tmp stays out: no other rule names either folder for writing
        for r in &rs {
            if is(r, "allow", &["file-write*"]) {
                let (sub, lit) = (args(r, "subpath"), args(r, "literal"));
                for a in sub.iter().chain(&lit) {
                    assert!(
                        !a.starts_with("/private/tmp") && !a.starts_with("/private/var/tmp"),
                        "{a}"
                    );
                }
            }
        }
        let net = one(&rs, "no network", |r| is(r, "deny", &["network*"]));
        assert!(hd < net && dirs < net);
        assert!(!prof(spec(isolated())).contains("sh-thd"));
    }

    /// [D] A build's per-user folder must be absolute, canonical and outside the users' homes.
    #[test]
    fn a_build_user_dir_is_checked() {
        let in_homes = format!("{USERS_DIR}/u/tmp");
        for bad in ["var/folders/x", "/private/var/folders/../x", &in_homes, "/"] {
            let m = MacContext {
                build: Some(MacBuild {
                    user_dir: bad.into(),
                }),
                ..mac()
            };
            assert!(try_prof(spec(isolated()), &m).is_err(), "{bad}");
        }
    }

    #[test]
    fn golden_isolated() {
        let p = try_prof(spec(isolated()), &MacContext::default()).unwrap();
        insta::assert_snapshot!("golden_isolated", &p[BASE.len()..]);
    }

    const HOSTILE_Q: &str = r#"/w/q"x\y"#;
    const HOSTILE_RULE: &str = r#"/w/q"x\y/x") (allow default) (""#;

    fn hostile() -> Spec {
        let mut s = spec(Net::Shared);
        s.write = vec![HOSTILE_Q.into()];
        s.hide = vec![HOSTILE_RULE.into()];
        s.binds = vec![bind(Mode::Ro, "/w/q\"x\\y/a b")];
        s.chdir = HOSTILE_Q.into();
        s
    }

    #[test]
    fn golden_hostile_names() {
        let p = prof(hostile());
        insta::assert_snapshot!("golden_hostile_names", &p[BASE.len()..]);
        let forms = own(&p);
        let rs = rules(&forms);
        assert!(!rs.iter().any(|r| r.ops.contains(&"default")));
        let w = one(&rs, "the writes", |r| is(r, "allow", &["file-write*"]));
        assert_eq!(args(&rs[w], "subpath"), [HOSTILE_Q, "/w/state/home-1", TMP]);
        let h = one(&rs, "the hide", |r| {
            is(r, "deny", &["file-read*", "file-write*"])
        });
        assert_eq!(args(&rs[h], "subpath"), [HOSTILE_RULE]);
        let pin = one(&rs, "the pin", |r| is(r, "deny", &["file-write*"]));
        assert_eq!(args(&rs[pin], "subpath"), ["/w/q\"x\\y/a b"]);
        let (_, re) = deny_pairs(&rs[h], "subpath")[0];
        assert!(re_match(re, &HOSTILE_RULE.to_uppercase()));
    }

    #[test]
    fn denies_by_default() {
        for net in [Net::Shared, isolated()] {
            let p = prof(spec(net));
            let all = sexp::read(&p).unwrap();
            assert_eq!(
                all[0],
                Sexp::List(vec![Sexp::Atom("version".into()), Sexp::Atom("1".into())])
            );
            let rs = rules(&all[1..]);
            assert!(is(&rs[0], "deny", &["default"]) && rs[0].filters.is_empty());
            assert_eq!(rs.iter().filter(|r| r.ops.contains(&"default")).count(), 1);
            // An allow without a filter allows that operation everywhere: only the base's four.
            let bare: Vec<&str> = rs
                .iter()
                .filter(|r| r.action == "allow" && r.filters.is_empty())
                .flat_map(|r| r.ops.clone())
                .collect();
            assert_eq!(
                bare,
                [
                    "process-exec",
                    "process-fork",
                    "ipc-posix-sem",
                    "pseudo-tty"
                ]
            );
        }
    }

    #[test]
    fn users_denied_before_every_allow() {
        let mut s = spec(Net::Shared);
        s.write = vec!["/Users/_u/task".into()];
        s.hide = vec![];
        s.binds = vec![];
        let p = prof(s);
        let forms = own(&p);
        let rs = rules(&forms);
        let deny = one(&rs, "the /Users deny", |r| {
            is(r, "deny", &["file-read*"]) && args(r, "subpath") == [USERS_DIR]
        });
        let (_, re) = deny_pairs(&rs[deny], "subpath")[0];
        assert!(re_match(re, "/users/_u/.ssh/id_canary") && re_match(re, "/USERS"));
        for (i, r) in rs.iter().enumerate() {
            if r.action == "allow" && r.ops.iter().any(|o| o.starts_with("file-")) {
                assert!(
                    i > deny,
                    "allow {:?} at {i} before the /Users deny at {deny}",
                    r.ops
                );
            }
        }
        // /Users and the home: their metadata only (stat, never list); the task folder by subpath.
        let meta = one(&rs, "metadata", |r| is(r, "allow", &["file-read-metadata"]));
        let lits = args(&rs[meta], "literal");
        assert!(lits.contains(&"/Users") && lits.contains(&"/Users/_u"));
        let reads = one(&rs, "the reads", |r| {
            is(r, "allow", &["file-read*"]) && !args(r, "subpath").is_empty()
        });
        let subs = args(&rs[reads], "subpath");
        assert!(subs.contains(&"/Users/_u/task"));
        assert!(!subs.iter().any(|s| *s == "/Users" || *s == "/Users/_u"));
        // The deny follows the context's users dir.
        let other = MacContext {
            users_dir: "/Homes".into(),
            ..mac()
        };
        let p = try_prof(spec(Net::Shared), &other).unwrap();
        let forms = own(&p);
        let rs = rules(&forms);
        one(&rs, "the /Homes deny", |r| {
            is(r, "deny", &["file-read*"]) && args(r, "subpath") == ["/Homes"]
        });
    }

    #[test]
    fn no_appleevents_lsopen_launchservices_keychain() {
        for net in [Net::Shared, isolated()] {
            let shared = net == Net::Shared;
            let p = prof(spec(net));
            for word in [
                "appleevent-send",
                "lsopen",
                "com.apple.coreservices.launchservicesd",
                "com.apple.SecurityServer",
                "global-name-prefix",
                "global-name-regex",
            ] {
                assert!(!p.contains(word), "{word}");
            }
            let all = sexp::read(&p).unwrap();
            let rs = rules(&all[1..]);
            let mut names: Vec<&str> = rs
                .iter()
                .filter(|r| r.ops.contains(&"mach-lookup"))
                .flat_map(|r| {
                    assert_eq!(r.action, "allow");
                    assert!(!r.filters.is_empty(), "a bare mach-lookup allow");
                    args(r, "global-name")
                })
                .collect();
            names.sort_unstable();
            let mut want = vec![
                "com.apple.PowerManagement.control",
                "com.apple.system.opendirectoryd.libinfo",
            ];
            if shared {
                want.extend(NET_SERVICES);
            }
            want.sort_unstable();
            assert_eq!(names, want);
        }
    }

    #[test]
    fn unix_sockets_only_the_sessions() {
        for net in [Net::Shared, isolated()] {
            let shared = net == Net::Shared;
            let p = prof(spec(net));
            let forms = own(&p);
            let rs = rules(&forms);
            let unix = |r: &R<'_>| {
                r.filters
                    .iter()
                    .any(|f| items(f).iter().any(|x| atom(x) == Some("unix-socket")))
            };
            let deny = one(&rs, "the unix deny", |r| {
                is(r, "deny", &["network-outbound"]) && unix(r)
            });
            assert_eq!(rs[deny].filters.len(), 1);
            assert_eq!(
                items(rs[deny].filters[0]).len(),
                2,
                "(remote unix-socket), no path"
            );
            let mut allowed = Vec::new();
            for (i, r) in rs.iter().enumerate().filter(|(_, r)| unix(r)) {
                if i == deny {
                    continue;
                }
                assert!(i > deny && is(r, "allow", &["network-outbound"]));
                let remote = items(r.filters[0]);
                assert_eq!(remote.len(), 3, "{remote:?}");
                let lit = items(&remote[2]);
                assert_eq!(atom(&lit[0]), Some("path-literal"));
                allowed.push(string(&lit[1]).unwrap());
            }
            let mut want = vec!["/w/run/s/S1/gw.sock"];
            if shared {
                want.push(DNS_SOCKET);
            }
            assert_eq!(allowed, want);
            assert!(!p.contains("path-regex") && !p.contains("path-prefix"));
            assert!(
                !rs.iter()
                    .any(|r| r.action == "allow" && r.ops.contains(&"network*"))
            );
        }
    }

    #[test]
    fn isolated_only_listed_localhost_ports_and_no_trustd() {
        let p = prof(spec(isolated()));
        let forms = own(&p);
        let rs = rules(&forms);
        let deny = one(&rs, "(deny network*)", |r| is(r, "deny", &["network*"]));
        assert!(rs[deny].filters.is_empty());
        let mut ips = Vec::new();
        for (i, r) in rs.iter().enumerate() {
            if r.action == "allow" && r.ops.iter().any(|o| o.starts_with("network")) {
                assert!(i > deny);
                assert_eq!(r.ops, ["network-outbound"]);
                let remote = items(r.filters[0]);
                if atom(&remote[1]) == Some("ip") {
                    ips.push(string(&remote[2]).unwrap());
                }
            }
        }
        assert_eq!(ips, ["localhost:3128", "localhost:3129"]);
        for word in [
            "trustd",
            "ocspd",
            "networkd",
            "SystemConfiguration",
            "AF_SYSTEM",
            "*:*",
            "mDNSResponder",
            "resolv.conf",
        ] {
            assert!(!p.contains(word), "{word}");
        }
        // The control: shared has every one of them.
        let s = prof(spec(Net::Shared));
        for word in [
            "trustd",
            "AF_SYSTEM",
            "\"*:*\"",
            "mDNSResponder",
            "resolv.conf",
        ] {
            assert!(s.contains(word), "{word}");
        }
        assert!(!s.contains("(deny network*)"));
        // No port listed: nothing at all.
        let mut none = spec(Net::Isolated {
            relay: vec![],
            mac_tcp_ports: vec![],
            loopback: false,
            mac_loopback_ports: vec![],
        });
        none.sockets = vec![];
        let p = prof(none);
        assert!(!p.contains("remote ip"));
    }

    /// `Net::None`: every network operation denied and none allowed back, not even `localhost`.
    #[test]
    fn no_network_denies_all_of_it() {
        let p = prof(spec(Net::None));
        assert!(p.contains("(deny network*)"));
        assert!(
            !p.contains("remote ip") && !p.contains("network-bind"),
            "{p}"
        );
    }

    /// A debug session (`loopback`): its own localhost ports bound, accepted and connected to, nothing wider (no
    /// `localhost:*`: the Mac's loopback is the host's); Unix sockets bound and accepted under its tmp only; Xcode's
    /// SharedFrameworks read, never written. Without the flag none of it.
    #[test]
    fn loopback_only_its_own_ports_tmp_sockets_and_frameworks() {
        let net = |loopback, ports: Vec<u16>| Net::Isolated {
            relay: vec![],
            mac_tcp_ports: vec![3128],
            loopback,
            mac_loopback_ports: ports,
        };
        let p = prof(spec(net(true, vec![47001, 47002])));
        let forms = own(&p);
        let rs = rules(&forms);
        let deny = one(&rs, "(deny network*)", |r| is(r, "deny", &["network*"]));
        let mut seen = Vec::new();
        for (i, r) in rs.iter().enumerate() {
            if r.action == "allow" && r.ops.iter().any(|o| o.starts_with("network")) {
                assert!(i > deny);
                let f = items(r.filters[0]);
                let kind = atom(&f[1]).unwrap();
                let what = match kind {
                    "ip" => string(&f[2]).unwrap().to_string(),
                    "unix-socket" => {
                        let sub = items(&f[2]);
                        format!("{} {}", atom(&sub[0]).unwrap(), string(&sub[1]).unwrap())
                    }
                    other => panic!("{other}"),
                };
                seen.push(format!("{} {} {what}", r.ops[0], atom(&f[0]).unwrap()));
            }
        }
        let tmp = |op: &str, dir: &str| format!("{op} {dir} subpath {TMP}");
        let mut want = vec!["network-outbound remote localhost:3128".to_string()];
        for port in [47001, 47002] {
            want.push(format!("network-bind local localhost:{port}"));
            want.push(format!("network-inbound local localhost:{port}"));
            want.push(format!("network-outbound remote localhost:{port}"));
        }
        want.push(tmp("network-bind", "local"));
        want.push(tmp("network-inbound", "local"));
        // connect under tmp (node's inspector, js-debug's watchdog): after the unix deny, so it is not undone
        want.push(tmp("network-outbound", "remote"));
        // the session dir's one socket (step 13), as without the flag
        want.push("network-outbound remote path-literal /w/run/s/S1/gw.sock".into());
        assert_eq!(seen, want);
        let unix_deny = one(&rs, "the unix deny", |r| {
            is(r, "deny", &["network-outbound"])
                && r.filters
                    .iter()
                    .any(|f| items(f).iter().any(|x| atom(x) == Some("unix-socket")))
        });
        let tmp_connect = rs
            .iter()
            .position(|r| {
                is(r, "allow", &["network-outbound"])
                    && r.filters.iter().any(|f| {
                        items(f)
                            .iter()
                            .filter(|x| matches!(x, Sexp::List(_)))
                            .any(|x| items(x).iter().any(|y| atom(y) == Some("subpath")))
                    })
            })
            .expect("connect under tmp");
        assert!(tmp_connect > unix_deny);
        assert!(!p.contains("localhost:*") && !p.contains("\"*:*\""));
        let fw = "/Applications/Xcode.app/Contents/SharedFrameworks";
        let names = |r: &R<'_>| -> Vec<String> {
            r.filters
                .iter()
                .flat_map(|f| items(f).iter().filter_map(string).map(str::to_string))
                .collect()
        };
        assert!(
            rs.iter()
                .any(|r| is(r, "allow", &["file-read*"]) && names(r).iter().any(|n| n == fw))
        );
        for r in rs
            .iter()
            .filter(|r| r.action == "allow" && r.ops.iter().any(|o| o.starts_with("file-write")))
        {
            assert!(!names(r).iter().any(|n| n.starts_with("/Applications")));
        }
        // Without the flag: no loopback port, no socket bind, no frameworks.
        let off = prof(spec(net(false, vec![])));
        for word in ["network-bind", "network-inbound", "SharedFrameworks"] {
            assert!(!off.contains(word), "{word}");
        }
        // The Command Line Tools' developer dir has no SharedFrameworks beside it: nothing added.
        let clt = MacContext {
            developer_dir: Some("/Library/Developer/CommandLineTools".into()),
            users_dir: USERS_DIR.into(),
            build: None,
        };
        let p = try_prof(spec(net(true, vec![47001])), &clt).unwrap();
        assert!(!p.contains("SharedFrameworks"));
    }

    #[test]
    fn pins_and_hide_are_case_insensitive_denies() {
        let p = prof(spec(Net::Shared));
        let forms = own(&p);
        let rs = rules(&forms);
        let pin = one(&rs, "the pin", |r| is(r, "deny", &["file-write*"]));
        let pairs = deny_pairs(&rs[pin], "subpath");
        assert_eq!(pairs.len(), 1);
        let (path, re) = pairs[0];
        assert_eq!(path, "/w/task/.git");
        for hit in [
            "/w/task/.git",
            "/w/task/.GIT/config",
            "/W/Task/.Git/hooks/x",
            "/w/task/.gIt/COMMONDIR",
        ] {
            assert!(re_match(re, hit), "{hit}");
        }
        for miss in ["/w/task/.gitx", "/w/task/x.git", "/w/task/.gi", "/w/task"] {
            assert!(!re_match(re, miss), "{miss}");
        }
        // The pin is readable, and comes after the task folder's write allow, so it wins.
        let writes = one(&rs, "the writes", |r| {
            is(r, "allow", &["file-write*"]) && args(r, "subpath").contains(&"/w/task")
        });
        assert!(pin > writes);
        let h = one(&rs, "the hide", |r| {
            is(r, "deny", &["file-read*", "file-write*"])
        });
        let (path, re) = deny_pairs(&rs[h], "subpath")[0];
        assert_eq!(path, "/w/task/conf/.env");
        for hit in [
            "/w/task/conf/.ENV",
            "/w/task/CONF/.env",
            "/w/task/conf/.Env/x",
        ] {
            assert!(re_match(re, hit), "{hit}");
        }
        assert!(h > pin);
        // A non-ASCII letter: a group of its cases; a metacharacter escaped.
        let re = case_regex("/w/café/ß+x", true);
        assert!(re.contains("(é|É)") && re.contains("(ß|ẞ))\\+"), "{re}");
        for hit in ["/w/CAFÉ/ß+X", "/w/Café/ß+x/y"] {
            assert!(re_match(&re, hit), "{hit}");
        }
        assert!(!re_match(&re, "/w/cafe/ß+x"));
        // Gate review S8: the letters APFS's case folding gives more spellings: k (Kelvin sign), s (long s), å
        // (Angstrom sign), from either case and from the odd spelling itself.
        let re = case_regex("/w/.kubes/å", false);
        assert!(
            re.contains("(k|K|\u{212A})") && re.contains("(s|S|\u{17F})"),
            "{re}"
        );
        assert!(re.contains("(å|Å|\u{212B})"), "{re}");
        for hit in [
            "/w/.kubes/å",
            "/w/.KUBES/Å",
            "/w/.\u{212A}ube\u{17F}/\u{212B}",
            "/W/.kUbEs/å",
        ] {
            assert!(re_match(&re, hit), "{hit}");
        }
        assert!(!re_match(&re, "/w/.cubes/å"));
        // GL-T9-3: APFS folds ß (and ẞ) to "ss", one letter to two (the macOS 27 runner's control reached a hidden
        // `straße` as `STRASSE`). Each spelling stands for the others, in both directions: a hidden `.ssh` read as
        // `.ßh`, and a run of s's split into ß's anywhere.
        let re = case_regex("/w/straße", false);
        for hit in [
            "/w/straße",
            "/w/STRASSE",
            "/w/strasse",
            "/w/StraSse",
            "/w/STRAẞE",
            "/w/stra\u{17F}\u{17F}e",
        ] {
            assert!(re_match(&re, hit), "{hit} by {re}");
        }
        for miss in ["/w/strase", "/w/strasssE", "/w/straßse"] {
            assert!(!re_match(&re, miss), "{miss} by {re}");
        }
        let re = case_regex("/w/.ssh", true);
        for hit in ["/w/.ssh/id", "/w/.ßh", "/w/.ẞH/id", "/w/.SSH"] {
            assert!(re_match(&re, hit), "{hit} by {re}");
        }
        let re = case_regex("/w/sss", false);
        for hit in ["/w/sss", "/w/ßs", "/w/sß", "/w/Sẞ"] {
            assert!(re_match(&re, hit), "{hit} by {re}");
        }
        assert!(!re_match(&re, "/w/ßß"), "{re}");
        assert_eq!(
            case_regex("/ß", false),
            "^/((s|S|\u{17F})(s|S|\u{17F})|(ß|\u{1E9E}))$"
        );
        // Every run of up to 9 s's matches exactly its spellings: the s's and ß's whose s count is the run's.
        for n in 0..=9 {
            let re = case_regex(&format!("/{}", "s".repeat(n)), false);
            for len in 0..=n {
                for bits in 0..1u32 << len {
                    let w: String = (0..len)
                        .map(|i| if bits >> i & 1 == 1 { 'ß' } else { 's' })
                        .collect();
                    let count = len + bits.count_ones() as usize;
                    assert_eq!(re_match(&re, &format!("/{w}")), count == n, "{w} by {re}");
                }
            }
        }
        // Review of GL-T9-3: a run's group grows with the square of its length, not with its number of spellings
        // (Fibonacci): 15 s's fit in one SBPL string, and 40 build at once (and are refused by `quote`).
        assert!(case_regex(&format!("/{}", "s".repeat(15)), false).len() <= MAX_LITERAL);
        assert!(case_regex(&"s".repeat(40), false).len() < 8 * 1024);
        // The macOS 27 runner's control reached a hidden `config` as `con\u{FB01}g` and `flags` as `\u{FB02}ags`: APFS
        // folds the ligatures \u{FB01} and \u{FB02} to "fi" and "fl". Each spelling stands for the other, either way.
        for (path, hits, misses) in [
            (
                "/w/config",
                &["/w/con\u{FB01}g", "/w/CONFIG", "/w/conFIg"][..],
                &["/w/con\u{FB02}g", "/w/cong"][..],
            ),
            (
                "/w/con\u{FB01}g",
                &["/w/config", "/w/CONFIG", "/w/con\u{FB01}g"][..],
                &["/w/conflg"][..],
            ),
            (
                "/w/flags",
                &["/w/\u{FB02}ags", "/w/FLAGS"][..],
                &["/w/\u{FB01}ags"][..],
            ),
            (
                "/w/\u{FB02}ow",
                &["/w/flow", "/w/FLOW"][..],
                &["/w/fow"][..],
            ),
            (
                "/w/ffi",
                &["/w/f\u{FB01}", "/w/FFI"][..],
                &["/w/\u{FB01}f"][..],
            ),
        ] {
            let re = case_regex(path, false);
            for hit in hits {
                assert!(re_match(&re, hit), "{hit} by {re}");
            }
            for miss in misses {
                assert!(!re_match(&re, miss), "{miss} by {re}");
            }
        }
        // a pair's group stands for its two letters alone: the regex grows with the path
        assert!(case_regex(&"fi".repeat(40), false).len() < 40 * 32);
        // Unicode's full case folding (CaseFolding.txt, status F) maps every Latin ligature U+FB00..FB06 and ß to ASCII
        // letters, and APFS takes ß, ﬁ and ﬂ (not İ, whose fold has a combining dot): so the others are taken too, each
        // spelling standing for every other, whatever the letters round it and however they are split into ligatures.
        for (path, hits, misses) in [
            (
                "/w/o\u{FB00}",
                &["/w/off", "/w/OFF", "/w/o\u{FB00}", "/w/oFf"][..],
                &["/w/of", "/w/o\u{FB01}"][..],
            ),
            (
                "/w/office",
                &[
                    "/w/o\u{FB03}ce",
                    "/w/o\u{FB00}ice",
                    "/w/of\u{FB01}ce",
                    "/w/OFFICE",
                ][..],
                &["/w/o\u{FB04}ce", "/w/ofce"][..],
            ),
            (
                "/w/waffle",
                &["/w/wa\u{FB04}e", "/w/wa\u{FB00}le", "/w/waf\u{FB02}e"][..],
                &["/w/wa\u{FB03}e"][..],
            ),
            (
                "/w/list",
                &["/w/li\u{FB05}", "/w/li\u{FB06}", "/w/liST", "/w/li\u{17F}t"][..],
                &["/w/lit", "/w/li\u{FB05}t"][..],
            ),
            (
                "/w/last",
                &["/w/la\u{FB06}", "/w/la\u{FB05}", "/w/LAST"][..],
                &["/w/las"][..],
            ),
            // ß and the st ligatures share s's: "sst" is ßt, sﬅ and ßt alike
            (
                "/w/\u{DF}t",
                &["/w/sst", "/w/s\u{FB05}", "/w/s\u{FB06}", "/w/\u{1E9E}T"][..],
                &["/w/st", "/w/\u{FB05}"][..],
            ),
            (
                "/w/s\u{FB05}",
                &["/w/sst", "/w/\u{DF}t", "/w/\u{17F}\u{FB06}"][..],
                &["/w/sts"][..],
            ),
            // f's run into ligatures: "fff" is ﬀf and fﬀ; "ffff" is ﬀﬀ
            (
                "/w/ffff",
                &["/w/\u{FB00}\u{FB00}", "/w/f\u{FB00}f", "/w/FF\u{FB00}"][..],
                &["/w/fff"][..],
            ),
            ("/w/\u{130}", &["/w/\u{130}"][..], &["/w/i", "/w/I"][..]),
        ] {
            let re = case_regex(path, false);
            for hit in hits {
                assert!(re_match(&re, hit), "{hit} by {re}");
            }
            for miss in misses {
                assert!(!re_match(&re, miss), "{miss} by {re}");
            }
        }
        // a ligature's group stands for the folded letters alone: the regex grows with the path, and a path near the
        // limit still fits whole
        assert!(case_regex(&"\u{FB03}".repeat(40), false).len() < 40 * 160);
        let near = format!("/{}", "f".repeat(15));
        assert!(
            case_regex(&near, false).len() <= MAX_LITERAL,
            "{}",
            case_regex(&near, false).len()
        );
        // a path whose regex cannot fit is refused by name, quickly (never cut short, never a hidden name dropped)
        for long in [
            "f".repeat(400),
            "s\u{FB05}".repeat(300),
            "/w/".to_owned() + &"a".repeat(1100),
        ] {
            let e = deny_any_case("file-read*", "subpath", &[long.as_str()]).unwrap_err();
            assert!(
                format!("{e:?}").contains("longer than a Seatbelt string"),
                "{e:?}"
            );
        }
        assert_eq!(case_regex("/\u{212A}", false), "^/(\u{212A}|k|K)$");
        assert_eq!(case_regex("/g", false), "^/[Gg]$");
        // Homebrew's data, in every case too.
        let brew = one(&rs, "homebrew", |r| {
            is(r, "deny", &["file-read*"]) && args(r, "subpath") == SYSTEM_HIDDEN
        });
        let (_, re) = deny_pairs(&rs[brew], "subpath")[0];
        assert!(re_match(re, "/opt/HomeBrew/var/postgres"));
        // Allows stay exact: no allow carries a regex.
        assert!(
            !rs.iter()
                .any(|r| r.action == "allow" && !args(r, "regex").is_empty())
        );
        assert!(!p.contains("(?i)"));
    }

    #[test]
    fn a_deny_holds_both_unicode_forms() {
        let mut s = spec(Net::Shared);
        s.hide = vec!["/w/task/caf\u{e9}".into()];
        let p = try_prof(s, &mac()).unwrap();
        for form in ["/w/task/caf\u{e9}", "/w/task/cafe\u{301}"] {
            assert!(
                p.contains(&format!("(subpath \"{form}\")")),
                "{form:?}\n{p}"
            );
        }
    }

    #[test]
    fn a_too_long_entry_is_refused_by_its_name() {
        let mut s = spec(Net::Shared);
        let long = format!("/w/task/{}/end", "x".repeat(300));
        s.hide = vec![long.clone().into()];
        let refused = try_prof(s, &mac()).unwrap_err();
        assert!(refused.message.contains(&long), "{}", refused.message);
        assert_eq!(refused.path.as_deref(), Some(Path::new(&long)));
    }

    fn private(names: Vec<String>, except: Vec<String>, listed: &[&str]) -> Spec {
        let mut s = spec(Net::Shared);
        s.private = Some(crate::spec::Private {
            root: "/w/task".into(),
            names,
            except,
            listed: listed.iter().map(|l| l.to_string()).collect(),
        });
        s
    }

    /// Whether the profile P lets PATH be read, as its private rules say in their order.
    fn read_by(p: &str, path: &str) -> bool {
        let forms = own(p);
        let mut open = true;
        for r in rules(&forms) {
            let hit = args(&r, "regex").iter().any(|re| re_match(re, path));
            if args(&r, "subpath").is_empty() && args(&r, "literal").is_empty() && hit {
                open = r.action == "allow";
            }
        }
        open
    }

    #[test]
    fn each_name_of_the_table_is_denied_by_the_profile() {
        let (names, except) = stig::secret::path_patterns();
        let p = prof(private(names, except, &[]));
        let secrets = stig::secret::NAMES.iter().chain(stig::secret::PLACES);
        let more = [
            "a.pem",
            "x/y/deploy.key",
            ".env.local",
            "prod.env",
            "id_rsa",
            ".ssh/config",
            "_netrc",
        ];
        for name in secrets.copied().chain(more) {
            for at in [name.to_owned(), format!(".tool/{name}")] {
                assert!(stig::secret::named(&at), "{at}");
                let path = format!("/w/task/{at}");
                assert!(!read_by(&p, &path), "{path} is read");
                assert!(
                    !read_by(&p, &path.to_uppercase().replace("/W/TASK", "/w/task")),
                    "{path} in capitals"
                );
            }
        }
        for at in [
            "main.rs",
            ".env.example",
            "id_rsa.pub",
            "locales/en/auth.json",
            "netrc.py",
        ] {
            assert!(!stig::secret::named(at), "{at}");
            assert!(read_by(&p, &format!("/w/task/{at}")), "{at} is not read");
        }
    }

    #[test]
    fn a_glob_entry_becomes_its_pattern() {
        let p = prof(private(vec![], vec![], &["notes/*.txt", "keep/**"]));
        for denied in ["notes/a.txt", "NOTES/A.TXT", "keep/a", "keep/a/b"] {
            assert!(!read_by(&p, &format!("/w/task/{denied}")), "{denied}");
        }
        for open in ["notes/sub/a.txt", "notes/a.md", "keeper"] {
            assert!(read_by(&p, &format!("/w/task/{open}")), "{open}");
        }
    }

    #[test]
    fn a_name_with_pattern_letters_is_quoted() {
        let p = prof(private(vec![], vec![], &["a+(b).[c]"]));
        assert!(!read_by(&p, "/w/task/a+(b).[c]"));
        assert!(read_by(&p, "/w/task/aab.c"));
    }

    #[test]
    fn a_project_with_patterns_denies_every_clone_in_it() {
        let p = prof(private(vec![], vec![], &[]));
        let forms = own(&p);
        let rs = rules(&forms);
        let clones = rs
            .iter()
            .any(|r| is(r, "deny", &["file-clone"]) && args(r, "subpath").contains(&"/w/task"));
        assert!(clones, "{p}");
    }

    #[test]
    fn a_list_entry_that_does_not_fit_is_named() {
        let long = format!("{}/end", "x".repeat(300));
        let refused = try_prof(private(vec![], vec![], &[&long]), &mac()).unwrap_err();
        assert!(refused.message.contains(&long), "{}", refused.message);
    }

    #[test]
    fn unlink_denied_on_roots_and_ancestors() {
        let p = prof(spec(Net::Shared));
        let forms = own(&p);
        let rs = rules(&forms);
        let u = one(&rs, "the unlink deny", |r| {
            is(r, "deny", &["file-write-unlink"])
        });
        let pairs = deny_pairs(&rs[u], "literal");
        let dirs: Vec<&str> = pairs.iter().map(|(p, _)| *p).collect();
        // The writable roots (write, home, tmp, the rw bind), then the dirs between a root and a pin's or a hidden
        // path's parent; never the pin or the hidden path itself (their own denies cover them).
        assert_eq!(
            dirs,
            [
                "/w/task",
                "/w/state/home-1",
                TMP,
                "/w/objects",
                "/w/task/conf"
            ]
        );
        let (_, re) = pairs[0];
        assert!(re_match(re, "/W/TASK") && !re_match(re, "/w/task/a.el"));
        // The last rule of the file rules: after the hide.
        let h = one(&rs, "the hide", |r| {
            is(r, "deny", &["file-read*", "file-write*"])
        });
        assert!(u > h);
        // A read-only home is no root: neither writable nor in the unlink list.
        let mut s = spec(Net::Shared);
        s.home = Some(bind(Mode::Ro, "/w/state/home-1"));
        let p = prof(s);
        let forms = own(&p);
        let rs = rules(&forms);
        let u = one(&rs, "the unlink deny", |r| {
            is(r, "deny", &["file-write-unlink"])
        });
        assert!(!args(&rs[u], "literal").contains(&"/w/state/home-1"));
        let w = one(&rs, "the writes", |r| {
            is(r, "allow", &["file-write*"]) && args(r, "subpath").contains(&"/w/task")
        });
        assert!(!args(&rs[w], "subpath").contains(&"/w/state/home-1"));
    }

    #[test]
    fn clone_denied_on_every_dir_above_a_hidden_path() {
        // MAC-SB-10 (j): a clonefile of /w/task/conf copied conf/.env to a name no rule covers. Every directory above a
        // hidden path (the spec's and the system's), in every case; never the hidden path itself (its deny covers it).
        let p = prof(spec(Net::Shared));
        let forms = own(&p);
        let rs = rules(&forms);
        let c = one(&rs, "the clone deny", |r| is(r, "deny", &["file-clone"]));
        let pairs = deny_pairs(&rs[c], "literal");
        let dirs: Vec<&str> = pairs.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            dirs,
            [
                "/w/task/conf",
                "/w/task",
                "/w",
                "/opt/homebrew",
                "/opt",
                "/usr/local",
                "/usr"
            ]
        );
        let (_, re) = pairs[0];
        assert!(re_match(re, "/W/TASK/CONF") && !re_match(re, "/w/task/conf/.env"));
        // After every allow of the file rules, so no later allow lets a clone through.
        let u = one(&rs, "the unlink deny", |r| {
            is(r, "deny", &["file-write-unlink"])
        });
        assert!(c > u);
        // Without a hidden path of its own the spec still hides the system's.
        let mut s = spec(Net::Shared);
        s.hide = vec![];
        let p = prof(s);
        let forms = own(&p);
        let rs = rules(&forms);
        let c = one(&rs, "the clone deny", |r| is(r, "deny", &["file-clone"]));
        assert_eq!(
            args(&rs[c], "literal"),
            ["/opt/homebrew", "/opt", "/usr/local", "/usr"]
        );
    }

    #[test]
    fn devices_by_name_only() {
        for net in [Net::Shared, isolated()] {
            let p = prof(spec(net));
            let forms = own(&p);
            let rs = rules(&forms);
            let d = one(&rs, "the devices", |r| {
                is(r, "allow", &["file-read*"])
                    && !args(r, "literal").is_empty()
                    && args(r, "literal") != ["/"]
            });
            assert_eq!(args(&rs[d], "literal"), DEVICES);
            for r in rs.iter().filter(|r| r.action == "allow") {
                let full = r
                    .ops
                    .iter()
                    .any(|o| *o == "file-read*" || o.starts_with("file-write"));
                for p in args(r, "subpath").into_iter().chain(args(r, "literal")) {
                    if full && (p == "/dev" || p.starts_with("/dev/")) {
                        assert!(DEVICES.contains(&p) || p == "/dev/fd", "{:?} {p}", r.ops);
                        assert!(!r.ops.iter().any(|o| o.starts_with("file-write")), "{p}");
                    }
                }
            }
        }
    }

    #[test]
    fn hw_sysctls_present() {
        let p = prof(spec(Net::Shared));
        let all = sexp::read(&p).unwrap();
        let rs = rules(&all[1..]);
        let s = one(&rs, "sysctl-read", |r| is(r, "allow", &["sysctl-read"]));
        let names = args(&rs[s], "sysctl-name");
        for n in [
            "hw.ncpu",
            "hw.memsize",
            "hw.pagesize",
            "hw.logicalcpu_max",
            "kern.osproductversion",
        ] {
            assert!(names.contains(&n), "{n}");
        }
        let prefixes = args(&rs[s], "sysctl-name-prefix");
        for n in ["hw.optional.arm.", "hw.optional.armv8_", "hw.perflevel"] {
            assert!(prefixes.contains(&n), "{n}");
        }
    }

    #[test]
    fn quotes_hostile_paths() {
        assert_eq!(quote(r#"/a"b\c"#).unwrap(), r#""/a\"b\\c""#);
        for s in [
            HOSTILE_Q,
            HOSTILE_RULE,
            "/w/a b",
            "/w/é/ü",
            "\\",
            "\"\"",
            ")(",
            "; not a comment",
            "",
        ] {
            let q = quote(s).unwrap();
            assert_eq!(sexp::read(&q).unwrap(), [Sexp::Str(s.into())], "{s}");
        }
        for bad in [
            "/a\nb",
            "/a\tb",
            "/a\0b",
            "/a\x7fb",
            "/a\u{85}b",
            "/a\rb",
            "\x1b[0m",
        ] {
            let r = quote(bad).unwrap_err();
            assert_eq!(r.rule, Rule::Malformed, "{bad:?}");
        }
        let at = "a".repeat(MAX_LITERAL);
        assert!(quote(&at).is_ok());
        assert_eq!(quote(&format!("{at}a")).unwrap_err().rule, Rule::Malformed);
        // Escapes count: 1023 bytes and a quote are 1025 between the quotes.
        let esc = format!("{}\"", "a".repeat(MAX_LITERAL - 1));
        assert!(quote(&esc).is_err());
        // The profile refuses such a path instead of writing it.
        let mut s = spec(Net::Shared);
        s.read = vec!["/w/a\tb".into()];
        assert_eq!(try_prof(s, &mac()).unwrap_err().rule, Rule::Malformed);
        // A deny's regex is about four times its path: a long hidden path is refused, not cut.
        let mut s = spec(Net::Shared);
        s.hide = vec![format!("/w/task/{}", "x".repeat(300)).into()];
        assert_eq!(try_prof(s, &mac()).unwrap_err().rule, Rule::Malformed);
    }

    #[test]
    fn balanced_parentheses() {
        for s in [spec(Net::Shared), spec(isolated()), hostile()] {
            let p = prof(s);
            let all = sexp::read(&p).unwrap();
            assert!(all.len() > 20);
            for f in &all {
                let head = atom(&items(f)[0]).unwrap();
                assert!(["version", "allow", "deny"].contains(&head), "{head}");
            }
        }
        for bad in [
            "(version 1)\n(allow file-read* (subpath \"/a\")",
            "(version 1))",
            "(allow file-read* (subpath \"/a))",
            "(allow file-read* (subpath \"/a\\n\"))",
        ] {
            assert!(sexp::read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_another_target_and_a_bad_context() {
        let v = ValidSpec::assume_valid(spec(Net::Shared), Target::LinuxBwrap);
        assert_eq!(profile(&v, &mac()).unwrap_err().rule, Rule::Malformed);
        for dev in [
            "/",
            "/Applications/../Users",
            "relative/dev",
            "/a//b",
            "/a/",
        ] {
            let m = MacContext {
                developer_dir: Some(dev.into()),
                ..mac()
            };
            assert_eq!(
                try_prof(spec(Net::Shared), &m).unwrap_err().rule,
                Rule::Malformed,
                "{dev}"
            );
        }
        for users in ["/", "Users", "/Users/"] {
            let m = MacContext {
                users_dir: users.into(),
                ..mac()
            };
            assert_eq!(
                try_prof(spec(Net::Shared), &m).unwrap_err().rule,
                Rule::Malformed,
                "{users}"
            );
        }
        // The developer dir is read by its true name, and only when given.
        let p = prof(spec(Net::Shared));
        assert!(p.contains(&format!("(subpath \"{DEV}\")")));
        let p = try_prof(spec(Net::Shared), &MacContext::default()).unwrap();
        assert!(!p.contains("Xcode.app"));
    }

    #[test]
    fn session_tmpdir_is_private_fresh_and_its_true_name() {
        saman::entry(|b2| {
            let top = tempfile::Builder::new()
                .prefix("glp-")
                .tempdir_in("/tmp")
                .unwrap();
            let real = top.path().join("real");
            eitri::fs::create_dir(b2, &real).unwrap();
            let link = top.path().join("link");
            eitri::fs::symlink(b2, &real, &link).unwrap();
            let a = session_tmpdir(b2, &link, "S1").unwrap();
            let b = session_tmpdir(b2, &link, "S1").unwrap();
            assert_ne!(a, b);
            for d in [&a, &b] {
                assert_eq!(d, &eitri::fs::canonicalize(b2, d).unwrap());
                assert!(d.starts_with(eitri::fs::canonicalize(b2, &real).unwrap()));
                let m = eitri::fs::symlink_metadata(b2, d).unwrap();
                assert!(m.is_dir());
                assert_eq!(m.permissions().mode() & 0o7777, 0o700);
                let name = d.file_name().unwrap().to_str().unwrap();
                assert!(name.starts_with("gleipnir-S1-") && name.len() > "gleipnir-S1-".len() + 8);
            }
            let long = "x".repeat(65);
            for bad in ["", ".x", "-x", "a/b", "..", "a b", "a\nb", long.as_str()] {
                let e = session_tmpdir(b2, &real, bad).unwrap_err();
                assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
            }
        })
        .unwrap();
    }
}
