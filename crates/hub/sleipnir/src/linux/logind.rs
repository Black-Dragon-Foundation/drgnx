//! The event source of presence on Linux: logind's sessions (allocator design 5.5). `gdbus monitor` on the system bus
//! streams logind's signals as text lines; a line that says a session came, went or changed makes one re-read of every
//! session with `busctl --json` (the values are never parsed from the stream). No timer: the thread waits on the
//! child's pipe. A machine with no `gdbus` or `busctl`, or no system bus, has no source: it is always away.
//!
//! `busctl monitor` is not used: the bus refuses it to a user that is not root.

use std::io::BufRead;
use std::path::Path;
use std::time::Duration;

use crate::serve::presence::{Seen, Session};

const BUSCTL: &str = "/usr/bin/busctl";
const GDBUS: &str = "/usr/bin/gdbus";
const LOGIN1: &str = "org.freedesktop.login1";
const SESSION_PATHS: &str = "/org/freedesktop/login1/session/";
const TOOL_LIMIT: Duration = Duration::from_secs(10);

/// Whether a line of `gdbus monitor` says that a session came, went or changed.
pub fn is_session_signal(line: &str) -> bool {
    let Some((path, rest)) = line.split_once(": ") else {
        return false;
    };
    let member = rest.split_once(" (").map_or(rest, |(m, _)| m);
    (path.starts_with(SESSION_PATHS)
        && member == "org.freedesktop.DBus.Properties.PropertiesChanged")
        || member == "org.freedesktop.login1.Manager.SessionNew"
        || member == "org.freedesktop.login1.Manager.SessionRemoved"
}

/// The object paths of `ListSessions`' answer (`busctl --json=short`).
pub fn session_paths(json: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    v["data"][0]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r[4].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// One session from `GetAll` of `org.freedesktop.login1.Session`; none for a class that is not a person's login (the
/// greeter, a lock screen).
pub fn session_of(json: &str) -> Option<Session> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let p = &v["data"][0];
    if p["Class"]["data"].as_str()? != "user" {
        return None;
    }
    let text = |k: &str| {
        p[k]["data"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let flag = |k: &str| p[k]["data"].as_bool().unwrap_or(false);
    Some(Session {
        id: text("Id")?,
        seat: p["Seat"]["data"][0]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        tty: text("TTY"),
        active: flag("Active"),
        idle: flag("IdleHint"),
        locked: flag("LockedHint"),
    })
}

fn busctl(b: &saman::Blocking, args: &[&str]) -> Option<String> {
    let mut all = vec!["--system", "--json=short"];
    all.extend_from_slice(args);
    let out = crate::tool::limited(b, Path::new(BUSCTL), &all, &[], TOOL_LIMIT).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Every session of the machine now.
pub fn read_all(b: &saman::Blocking) -> Seen {
    let list = busctl(
        b,
        &[
            "call",
            LOGIN1,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "ListSessions",
        ],
    )
    .unwrap_or_default();
    let sessions = session_paths(&list)
        .iter()
        .filter_map(|path| {
            busctl(
                b,
                &[
                    "call",
                    LOGIN1,
                    path,
                    "org.freedesktop.DBus.Properties",
                    "GetAll",
                    "s",
                    "org.freedesktop.login1.Session",
                ],
            )
        })
        .filter_map(|j| session_of(&j))
        .collect();
    Seen { sessions }
}

/// A running source: the `gdbus` child. Its thread reads the child's lines and ends when the child does.
pub struct Logind {
    child: draugr::StdChild,
}

impl Logind {
    /// Starts the source: CHANGED is called on the thread with every session of the machine, once at the start and again
    /// at each change that makes a difference. None when the tools or the bus are not there.
    pub fn start(
        b: &saman::Blocking,
        name: &str,
        changed: impl Fn(Seen) -> bool + Send + 'static,
    ) -> Option<Logind> {
        if !eitri::fs::present(b, GDBUS) || !eitri::fs::present(b, BUSCTL) {
            return None;
        }
        let spec = crate::tool::spec(
            b,
            Path::new(GDBUS),
            &["monitor", "--system", "--dest", LOGIN1],
            &[],
        );
        let opts = draugr::Opts {
            stdout: draugr::Redirect::Pipe,
            stderr: draugr::Redirect::Null,
            ..draugr::Opts::default()
        };
        let mut child = draugr::spawn_direct(b, &spec, &opts).ok()?;
        let stdout = child.stdout.take()?;
        saman::spawn_thread(name, move |b| {
            let mut last = read_all(b);
            if !changed(last.clone()) {
                return;
            }
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if !is_session_signal(&line) {
                    continue;
                }
                let now = read_all(b);
                if now != last {
                    last = now.clone();
                    if !changed(now) {
                        return;
                    }
                }
            }
        })
        .ok()?;
        Some(Logind { child })
    }
}

impl Drop for Logind {
    /// The child ends (its pipe closes, so the thread ends too) and is reaped.
    fn drop(&mut self) {
        annall::done(self.child.kill(), "logind monitor kill");
        annall::done(self.child.wait().map(|_| ()), "logind monitor wait");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn getall(class: &str, seat: &str, tty: &str, locked: bool) -> String {
        format!(
            r#"{{"type":"a{{sv}}","data":[{{"Id":{{"type":"s","data":"3"}},"Seat":{{"type":"(so)","data":["{seat}","/x"]}},"TTY":{{"type":"s","data":"{tty}"}},"Class":{{"type":"s","data":"{class}"}},"Active":{{"type":"b","data":true}},"IdleHint":{{"type":"b","data":false}},"LockedHint":{{"type":"b","data":{locked}}}}}]}}"#
        )
    }

    // [D] a recorded `GetAll` answer with `LockedHint true` is one session that is locked
    #[test]
    fn a_busctl_answer_parses_to_a_session_change() {
        let s = session_of(&getall("user", "seat0", "tty2", true)).unwrap();
        assert_eq!(s.id, "3");
        assert_eq!(s.seat.as_deref(), Some("seat0"));
        assert_eq!(s.tty.as_deref(), Some("tty2"));
        assert!(s.active && s.locked && !s.idle);
    }

    // [D] a session with no seat and no terminal (the hub's own SSH login) keeps both as none
    #[test]
    fn an_empty_seat_and_terminal_are_none() {
        let s = session_of(&getall("user", "", "", false)).unwrap();
        assert_eq!((s.seat, s.tty), (None, None));
    }

    // [D] the greeter is not a person's session
    #[test]
    fn a_greeter_is_not_a_session() {
        assert_eq!(session_of(&getall("greeter", "seat0", "tty1", false)), None);
    }

    // [D] `ListSessions` gives the object paths to read
    #[test]
    fn the_session_list_gives_the_paths() {
        let json = r#"{"type":"a(susso)","data":[[["3",1000,"u","seat0","/org/freedesktop/login1/session/_33"],["4",1000,"u","","/org/freedesktop/login1/session/_34"]]]}"#;
        assert_eq!(
            session_paths(json),
            vec![
                "/org/freedesktop/login1/session/_33",
                "/org/freedesktop/login1/session/_34"
            ]
        );
    }

    // [D] a `gdbus monitor` line says when a session changed; a seat or a manager property does not
    #[test]
    fn a_gdbus_line_says_when_a_session_changed() {
        let props = "/org/freedesktop/login1/session/_33: org.freedesktop.DBus.Properties.PropertiesChanged ('org.freedesktop.login1.Session', {'LockedHint': <true>}, @as [])";
        assert!(is_session_signal(props));
        assert!(is_session_signal(
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.SessionNew ('5', objectpath '/org/freedesktop/login1/session/_35')"
        ));
        assert!(is_session_signal(
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.SessionRemoved ('5', objectpath '/x')"
        ));
        assert!(!is_session_signal(
            "/org/freedesktop/login1/seat/seat0: org.freedesktop.DBus.Properties.PropertiesChanged ('x', {}, @as [])"
        ));
        assert!(!is_session_signal(
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForSleep (false,)"
        ));
        assert!(!is_session_signal(""));
    }
}
