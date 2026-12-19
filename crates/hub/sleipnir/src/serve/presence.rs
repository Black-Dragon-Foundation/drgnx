//! Presence: whether a person works at this machine (allocator design 5.5). The owner of the mode is [`Presence`]; its one
//! input is [`Seen`], the machine's sessions as the platform's event source ([`crate::linux::logind`] on Linux) last
//! told them. No timer asks: a change arrives as an event, and the loop sends a `ready` with the new mode at once.
//!
//! A person's session has a seat or a terminal. The hub's own SSH session, and a builder's, have neither, so they never
//! make a machine "present". The idle time is the desktop's own setting (logind's `IdleHint`); the runner has no idle
//! timer.

use forseti::ceiling::Mode;

/// One login session of the machine, as logind says it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    /// The seat the session sits at (`seat0`); none: no seat.
    pub seat: Option<String>,
    /// The terminal (`tty2`, `pts/3`); none: no terminal.
    pub tty: Option<String>,
    pub active: bool,
    /// The desktop says the person is idle (`IdleHint`).
    pub idle: bool,
    /// The screen is locked (`LockedHint`).
    pub locked: bool,
}

/// Every session of the machine now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub sessions: Vec<Session>,
}

/// Whether S is a person's session: it has a seat or a terminal.
pub fn person(s: &Session) -> bool {
    s.seat.is_some() || s.tty.is_some()
}

/// Present: at least one person's session that is active, not locked and not idle, of any type (graphical, SSH with a
/// terminal, a text console). Otherwise away.
pub fn mode_of(seen: &Seen) -> Mode {
    if seen
        .sessions
        .iter()
        .any(|s| person(s) && s.active && !s.locked && !s.idle)
    {
        Mode::Present
    } else {
        Mode::Away
    }
}

/// The mode of this machine. Away until a [`Seen`] says otherwise.
#[derive(Debug, Default)]
pub struct Presence {
    mode: Mode,
}

impl Presence {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Takes SEEN. True when the mode changed (the loop then sends a `ready`).
    pub fn apply(&mut self, seen: &Seen) -> bool {
        let now = mode_of(seen);
        let changed = now != self.mode;
        self.mode = now;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(seat: Option<&str>, tty: Option<&str>) -> Session {
        Session {
            id: "1".into(),
            seat: seat.map(Into::into),
            tty: tty.map(Into::into),
            active: true,
            idle: false,
            locked: false,
        }
    }

    fn seen(s: Session) -> Seen {
        Seen { sessions: vec![s] }
    }

    // [D] pure: a person's session that is active, not locked and not idle is a person at the machine
    #[test]
    fn present_is_active_unlocked_and_not_idle() {
        assert_eq!(mode_of(&seen(session(Some("seat0"), None))), Mode::Present);
    }

    // [D] pure: a locked screen is away
    #[test]
    fn locked_is_away() {
        let mut s = session(Some("seat0"), Some("tty2"));
        s.locked = true;
        assert_eq!(mode_of(&seen(s)), Mode::Away);
    }

    // [D] pure: the desktop's idle hint is away
    #[test]
    fn idle_is_away() {
        let mut s = session(Some("seat0"), Some("tty2"));
        s.idle = true;
        assert_eq!(mode_of(&seen(s)), Mode::Away);
    }

    // [D] pure: a session that is not the active one of its seat is away
    #[test]
    fn an_inactive_session_is_away() {
        let mut s = session(Some("seat0"), None);
        s.active = false;
        assert_eq!(mode_of(&seen(s)), Mode::Away);
    }

    // [D] pure: no session at all is away
    #[test]
    fn no_session_is_away() {
        assert_eq!(mode_of(&Seen::default()), Mode::Away);
    }

    // [D] pure: the hub's own SSH session has no seat and no terminal: it is no person, though it is active
    #[test]
    fn an_ssh_session_with_no_terminal_is_not_a_person() {
        let s = session(None, None);
        assert!(!person(&s));
        assert_eq!(mode_of(&seen(s)), Mode::Away);
    }

    // [D] pure: an SSH login with a terminal (`pts/3`), active and not idle, is a person
    #[test]
    fn an_ssh_login_with_a_terminal_is_present() {
        let s = session(None, Some("pts/3"));
        assert!(person(&s));
        assert_eq!(mode_of(&seen(s)), Mode::Present);
    }

    // [D] pure: the owner says whether the mode changed, so the loop sends a `ready` for a change only
    #[test]
    fn the_mode_is_told_when_it_changes_only() {
        let mut p = Presence::default();
        assert_eq!(p.mode(), Mode::Away);
        assert!(!p.apply(&Seen::default()));
        assert!(p.apply(&seen(session(Some("seat0"), None))));
        assert_eq!(p.mode(), Mode::Present);
        assert!(!p.apply(&seen(session(Some("seat0"), None))));
    }
}
