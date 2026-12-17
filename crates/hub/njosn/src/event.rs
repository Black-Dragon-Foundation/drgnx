//! What the listener says about the calls it sees: one value type for the runner's recorder, the sandbox's trace and
//! the forwarding of a nested listener. Plain data; it serialises (a path that is not UTF-8 keeps its bytes).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use forseti::recorded::Loss;
use serde::{Deserialize, Serialize};

/// A task, so that a reused pid is never the same task: `start` is field 22 of `/proc/<tid>/stat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TaskId {
    pub tid: u32,
    pub tgid: u32,
    pub start: u64,
}

/// The group of the call that an event comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CallKind {
    Open,
    Stat,
    List,
    Exec,
    Change,
    Socket,
    View,
    Process,
    Nesting,
}

/// One step of a resolved path: a link on the way, or the end of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    #[serde(with = "pathwire")]
    pub path: PathBuf,
    /// The path is a symbolic link (it is followed).
    pub link: bool,
    /// The path exists now. A missing path names its nearest existing parent's child, never the parent.
    pub exists: bool,
    pub dir: bool,
}

/// The address of a `connect`, `bind` or `sendto`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SockAddr {
    Unix(#[serde(with = "pathwire")] PathBuf),
    Abstract(Vec<u8>),
    Inet(SocketAddr),
    /// Any other family (its number).
    Other(u16),
}

/// One notified call, as the answering thread read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub seq: u64,
    pub task: TaskId,
    pub kind: CallKind,
    /// The call's number on the native architecture.
    pub nr: u32,
    /// The path argument as given (maybe relative).
    #[serde(with = "pathwire_opt")]
    pub path: Option<PathBuf>,
    /// For a relative path: the directory it is relative to (the working directory, or the dirfd's target).
    #[serde(with = "pathwire_opt")]
    pub base: Option<PathBuf>,
    /// The call's flags (an open's, a clone's, an exec's).
    pub flags: u64,
    /// The links on the way and the end of the path, in the task's own view; empty when it could not be resolved.
    pub resolved: Vec<Resolved>,
    /// The address of a socket call.
    pub addr: Option<SockAddr>,
}

/// `O_WRONLY | O_RDWR | O_CREAT | O_TRUNC`, Linux's numbers on every architecture njosn filters.
const WRITE_FLAGS: u64 = 0o1 | 0o2 | 0o100 | 0o1000;

impl Call {
    /// The path, absolute when it can be: as given, or joined to its base.
    pub fn full(&self) -> Option<PathBuf> {
        let p = self.path.as_ref()?;
        if p.is_absolute() {
            Some(p.clone())
        } else {
            self.base.as_ref().map(|b| b.join(p))
        }
    }

    /// Opened to write (or create or truncate) by its flags, or a call that changes the path.
    pub fn writes(&self) -> bool {
        match self.kind {
            CallKind::Open => self.flags & WRITE_FLAGS != 0,
            CallKind::Change => true,
            _ => false,
        }
    }
}

/// Something that happened to the traced tasks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Call(Call),
    /// A task seen for the first time; `parent` is the nearest known ancestor (never `None` while one is known).
    Born {
        task: TaskId,
        parent: Option<TaskId>,
    },
    /// The task ran a new program (confirmed by `/proc/<tid>/exe`).
    Exec {
        task: TaskId,
        #[serde(with = "pathwire")]
        exe: PathBuf,
        #[serde(with = "oswire_vec")]
        argv: Vec<OsString>,
    },
    Gone {
        task: TaskId,
    },
    /// The task that owns the loopback socket which call `call` (a `connect`) went to, found in the answering thread
    /// while the call waits (the tables are gone after the job); none: not found. The reducer reads data that passes
    /// between units from it.
    Owner {
        call: u64,
        owner: Option<TaskId>,
    },
    Loss {
        task: Option<TaskId>,
        loss: Loss,
    },
}

/// Why a listener ended with an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndError {
    Errno(i32),
    /// The outer listener ended before the end frame (a forwarded listener).
    OuterGone,
}

/// Answer times: `(upper bound in ns, count)`; the bounds are 1, 2, 4 ... 1,048,576 µs, and the last one is open.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Histogram {
    pub buckets: Vec<(u64, u64)>,
}

/// What the listener did, when it ended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub counts: BTreeMap<CallKind, u64>,
    /// Notifications that went away before the answer (a signal and a restart, or an exit).
    pub aborted: u64,
    pub losses: u64,
    /// Calls of the ignored thread group.
    pub ignored: u64,
    /// Continued without reading (reading off).
    pub unread: u64,
    pub notifications: u64,
    pub error: Option<EndError>,
    pub answer_ns: Histogram,
}

/// A path or a byte string that keeps its bytes: text when it is UTF-8, bytes when it is not.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Wire {
    Text(String),
    Bytes(Vec<u8>),
}

fn to_wire(bytes: &[u8]) -> Wire {
    match std::str::from_utf8(bytes) {
        Ok(s) => Wire::Text(s.to_owned()),
        Err(_) => Wire::Bytes(bytes.to_vec()),
    }
}

fn from_wire(w: Wire) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    match w {
        Wire::Text(s) => OsString::from(s),
        Wire::Bytes(b) => OsString::from_vec(b),
    }
}

mod pathwire {
    use super::*;
    use serde::{Deserializer, Serializer};
    use std::os::unix::ffi::OsStrExt;

    pub fn serialize<S: Serializer>(p: &Path, s: S) -> Result<S::Ok, S::Error> {
        to_wire(p.as_os_str().as_bytes()).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
        Ok(PathBuf::from(from_wire(Wire::deserialize(d)?)))
    }
}

mod pathwire_opt {
    use super::*;
    use serde::{Deserializer, Serializer};
    use std::os::unix::ffi::OsStrExt;

    pub fn serialize<S: Serializer>(p: &Option<PathBuf>, s: S) -> Result<S::Ok, S::Error> {
        p.as_ref()
            .map(|p| to_wire(p.as_os_str().as_bytes()))
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
        Ok(Option::<Wire>::deserialize(d)?.map(|w| PathBuf::from(from_wire(w))))
    }
}

mod oswire_vec {
    use super::*;
    use serde::{Deserializer, Serializer};
    use std::os::unix::ffi::OsStrExt;

    pub fn serialize<S: Serializer>(v: &[OsString], s: S) -> Result<S::Ok, S::Error> {
        v.iter()
            .map(|a| to_wire(a.as_bytes()))
            .collect::<Vec<_>>()
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<OsString>, D::Error> {
        Ok(Vec::<Wire>::deserialize(d)?
            .into_iter()
            .map(from_wire)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn call(kind: CallKind, flags: u64, path: &str, base: Option<&str>) -> Call {
        Call {
            seq: 0,
            task: TaskId {
                tid: 1,
                tgid: 1,
                start: 1,
            },
            kind,
            nr: 0,
            path: Some(path.into()),
            base: base.map(PathBuf::from),
            flags,
            resolved: Vec::new(),
            addr: None,
        }
    }

    /// Read or write by the flags; a relative path joins its base.
    #[test]
    fn an_open_is_a_write_by_its_flags() {
        let o =
            |path: &str, base: Option<&str>, flags: u64| call(CallKind::Open, flags, path, base);
        assert!(!o("a", Some("/w"), 0).writes());
        assert_eq!(o("a", Some("/w"), 0).full(), Some(PathBuf::from("/w/a")));
        assert_eq!(o("a", None, 0).full(), None);
        assert_eq!(o("/x/a", None, 0).full(), Some(PathBuf::from("/x/a")));
        for f in [0o1, 0o2, 0o100, 0o1000, 0o1101] {
            assert!(o("c", Some("/w"), f).writes(), "{f:o}");
        }
        assert!(
            !o("c", Some("/w"), 0o2000000 | 0o400000).writes(),
            "O_CLOEXEC | O_NOFOLLOW read"
        );
        assert!(call(CallKind::Change, 0, "/x", None).writes());
        assert!(!call(CallKind::Stat, 0o1, "/x", None).writes());
    }

    /// A path that is not UTF-8 keeps its bytes through the wire form.
    #[test]
    fn a_path_that_is_not_utf8_round_trips() {
        let mut c = call(CallKind::Open, 0, "/x", None);
        c.path = Some(PathBuf::from(OsString::from_vec(b"/a/\xff\xfe".to_vec())));
        let e = Event::Call(c);
        let line = serde_json::to_string(&e).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), e);
        let ok = Event::Call(call(CallKind::Open, 0, "/a/b", Some("/w")));
        let line = serde_json::to_string(&ok).unwrap();
        assert!(line.contains("\"/a/b\""), "{line}");
        assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), ok);
    }
}
