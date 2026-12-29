//! The views that hold a session's conversation (`agents/talk/open`), and the editor that an agent's UI calls go to.
//! One owner of both, with the session as its key: the first call of a session takes an editor, and the session keeps it
//! until that editor closes its last view of the session or its connection ends.
//!
//! test-pattern: table (views, focus and calls of two editors)

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

/// One view of one connection on one session.
struct View {
    conn: u64,
    holder: String,
    session: String,
    opened: u64,
    /// The stamp of the user's last key or click in it; 0: none.
    focus: u64,
}

/// What a session's UI calls are bound to.
struct Bound {
    conn: Option<u64>,
    /// Another editor than before: its pane ids are not the earlier ones, until the agent listed its panes.
    moved: bool,
}

#[derive(Default)]
struct Inner {
    views: Vec<View>,
    stamp: u64,
    bound: HashMap<String, Bound>,
}

/// The editor a call goes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Chosen {
    pub conn: u64,
    /// The call names a pane or a subscription of the editor before.
    pub stale: bool,
}

#[derive(Default)]
pub(crate) struct Holders {
    inner: Mutex<Inner>,
}

impl Inner {
    /// CONN's last view of SESSION is gone: its calls are not bound to it now.
    fn unbind(&mut self, session: &str, conn: u64) {
        if self
            .views
            .iter()
            .any(|v| v.conn == conn && v.session == session)
        {
            return;
        }
        if let Some(b) = self.bound.get_mut(session)
            && b.conn == Some(conn)
        {
            b.conn = None;
        }
    }

    fn take(&mut self, conn: u64, holder: &str) -> Option<String> {
        let at = self
            .views
            .iter()
            .position(|v| v.conn == conn && v.holder == holder)?;
        Some(self.views.remove(at).session)
    }
}

impl Holders {
    /// CONN's view HOLDER holds SESSION from now on (and no other session).
    pub(crate) fn hold(&self, conn: u64, holder: &str, session: &str) {
        let mut inner = saman::lock(&self.inner);
        let before = inner.take(conn, holder);
        inner.stamp += 1;
        let opened = inner.stamp;
        inner.views.push(View {
            conn,
            holder: holder.to_owned(),
            session: session.to_owned(),
            opened,
            focus: 0,
        });
        if let Some(before) = before {
            inner.unbind(&before, conn);
        }
    }

    /// CONN's view HOLDER holds nothing now; false when it held nothing.
    pub(crate) fn close(&self, conn: u64, holder: &str) -> bool {
        let mut inner = saman::lock(&self.inner);
        let Some(session) = inner.take(conn, holder) else {
            return false;
        };
        inner.unbind(&session, conn);
        true
    }

    pub(crate) fn focus(&self, conn: u64, holder: &str) -> bool {
        let mut inner = saman::lock(&self.inner);
        inner.stamp += 1;
        let stamp = inner.stamp;
        inner
            .views
            .iter_mut()
            .find(|v| v.conn == conn && v.holder == holder)
            .map(|v| v.focus = stamp)
            .is_some()
    }

    /// The connections with a view of SESSION.
    pub(crate) fn conns(&self, session: &str) -> Vec<u64> {
        let inner = saman::lock(&self.inner);
        let conns: BTreeSet<u64> = inner
            .views
            .iter()
            .filter(|v| v.session == session)
            .map(|v| v.conn)
            .collect();
        conns.into_iter().collect()
    }

    /// Connection CONN ended.
    pub(crate) fn gone(&self, conn: u64) {
        let mut inner = saman::lock(&self.inner);
        inner.views.retain(|v| v.conn != conn);
        for b in inner.bound.values_mut() {
            if b.conn == Some(conn) {
                b.conn = None;
            }
        }
    }

    /// The editor of SESSION's call. CONNECTED says whether a connection is there, SHOWING are the connections that
    /// asked for the session's entries. LISTS: the call lists the panes; NAMES: it names a pane or a subscription.
    pub(crate) fn choose(
        &self,
        session: &str,
        showing: &[u64],
        connected: impl Fn(u64) -> bool,
        lists: bool,
        names: bool,
    ) -> Option<Chosen> {
        let mut inner = saman::lock(&self.inner);
        let used = inner
            .views
            .iter()
            .filter(|v| v.session == session && connected(v.conn))
            .max_by_key(|v| (v.focus, v.opened))
            .map(|v| v.conn);
        let holds = |conn: u64| {
            inner
                .views
                .iter()
                .any(|v| v.conn == conn && v.session == session)
        };
        let before = inner.bound.get(session).map(|b| (b.conn, b.moved));
        let kept = before
            .and_then(|(conn, _)| conn)
            .filter(|&c| connected(c) && (holds(c) || showing.contains(&c)));
        let conn = kept
            .or(used)
            .or_else(|| showing.iter().copied().find(|&c| connected(c)))?;
        // an editor that was taken after another one has other pane ids
        let changed = kept.is_none() && before.is_some();
        let moved = (changed || before.is_some_and(|(_, m)| m)) && !lists;
        inner.bound.insert(
            session.to_owned(),
            Bound {
                conn: Some(conn),
                moved,
            },
        );
        Some(Chosen {
            conn,
            stale: moved && names,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen(h: &Holders, lists: bool, names: bool) -> Option<Chosen> {
        h.choose("s1", &[], |_| true, lists, names)
    }

    fn at(conn: u64) -> Option<Chosen> {
        Some(Chosen { conn, stale: false })
    }

    #[test]
    fn the_first_ui_call_goes_to_the_editor_that_you_used_last() {
        let h = Holders::default();
        h.hold(1, "a", "s1");
        h.hold(2, "b", "s1");
        assert!(h.focus(1, "a"));
        assert_eq!(chosen(&h, false, false), at(1));

        let h = Holders::default();
        h.hold(1, "a", "s1");
        h.hold(2, "b", "s1");
        assert_eq!(chosen(&h, false, false), at(2), "with no mark: opened last");
    }

    #[test]
    fn a_second_ui_call_goes_to_the_same_editor() {
        let h = Holders::default();
        h.hold(1, "a", "s1");
        assert_eq!(chosen(&h, false, false), at(1));
        h.hold(2, "b", "s1");
        assert!(h.focus(2, "b"));
        assert_eq!(chosen(&h, false, true), at(1));
    }

    #[test]
    fn a_pane_of_an_editor_that_left_is_refused() {
        let h = Holders::default();
        h.hold(1, "a", "s1");
        h.hold(2, "b", "s1");
        assert!(h.focus(1, "a"));
        assert_eq!(chosen(&h, false, false), at(1));
        h.gone(1);
        assert_eq!(
            chosen(&h, false, true),
            Some(Chosen {
                conn: 2,
                stale: true
            })
        );
        assert_eq!(chosen(&h, true, false), at(2), "it lists the panes");
        assert_eq!(chosen(&h, false, true), at(2));
    }

    #[test]
    fn a_list_alone_gets_no_ui_call() {
        let h = Holders::default();
        assert_eq!(chosen(&h, false, false), None);
        h.hold(1, "a", "s2");
        assert_eq!(chosen(&h, false, false), None);
    }

    #[test]
    fn one_of_two_holders_closes_and_the_other_stays() {
        let h = Holders::default();
        h.hold(1, "a", "s1");
        h.hold(2, "b", "s1");
        assert!(h.close(1, "a"));
        assert!(!h.close(1, "a"));
        assert_eq!(h.conns("s1"), [2]);
        h.gone(2);
        assert!(h.conns("s1").is_empty());
    }
}
