//! The value under the pointer while a program is stopped: the pointer rests on a name, and a card says what it holds.

use std::path::Path;
use std::time::Duration;

use kvardi::Lp;
use mynd::view::ViewModel;
use runstav::methods::debug::DebugEvaluated;
use serde_json::json;
use tafl::Obj;

use super::value::Told;
use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// How long the pointer rests on a name before its value is asked for.
const REST: Duration = Duration::from_millis(500);

/// The name that the pointer is on, and the wait for it to stay there (none without a hub). The wait ends with this.
pub(super) struct Rest {
    on: (u64, Obj<ViewModel>, String, u64),
    _wait: Option<saman::Task<()>>,
}

impl App {
    /// The pointer of window OS is at AT: a stopped program's name under it is looked at once the pointer stays.
    pub(crate) fn debug_pointer(&mut self, os: u64, at: (Lp, Lp)) {
        let Some(root) = self.debug_root(os) else {
            return;
        };
        let session = self.debugger.get(&root).and_then(|d| d.data.session());
        if session.is_none_or(|s| s.stop.is_none()) {
            return;
        }
        // on the card the pointer stays with the name that the card is of
        if self.on_list(os, at) {
            return;
        }
        let under = self.docs.documents().name_under(os, at);
        let on = under.map(|(view, name, version, _)| (os, view, name, version));
        let link = self.link.clone();
        let Some(d) = self.debugger.get_mut(&root) else {
            return;
        };
        if d.rest.as_ref().map(|r| &r.on) == on.as_ref() {
            return;
        }
        // the pointer left the name, and it is not on its card: the card goes, and the text takes the hover again
        let left = d.rest.take().is_some();
        let Some(on) = on else {
            if left {
                self.resting_card_close(os);
            }
            return;
        };
        if left {
            self.resting_card_close(os);
        }
        let Some(d) = self.debugger.get_mut(&root) else {
            return;
        };
        let (name, version) = (on.2.clone(), on.3);
        let wait = link.map(|link| {
            let told = DebugMsg::Value(Told::Rested { os, name, version });
            let pool = link.pool().clone();
            pool.spawn("app:debug-hover", async move {
                // no event says that the pointer stays: only the time that passes does
                stund::sleep(REST).await;
                link.tell(Msg::Debug(Box::new((root, told))));
            })
        });
        d.rest = Some(Rest { on, _wait: wait });
    }

    /// A press or a scroll in window OS: the card of a rest goes, and no wait for one is left.
    pub(crate) fn rest_card_ends(&mut self, os: u64) -> Changed {
        for d in self.debugger.values_mut() {
            d.rest = None;
        }
        self.resting_card_close(os)
    }

    /// The name under the pointer of window OS that waits to be looked at (a test reads it).
    #[cfg(test)]
    pub(crate) fn debug_rests_on(&self, os: u64) -> Option<String> {
        let rests = self.debugger.values().filter_map(|d| d.rest.as_ref());
        rests
            .filter(|r| r.on.0 == os)
            .map(|r| r.on.2.clone())
            .next()
    }

    /// The card of VALUE for the name under AT of window OS, as the answer to a rest there draws it (a scene and a test
    /// have no hub to ask). False when no name is there or no program is stopped.
    pub(crate) fn debug_hover_card(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        at: (Lp, Lp),
        value: &str,
    ) -> bool {
        let Some(root) = self.debug_root(os) else {
            return false;
        };
        let Some((view, expr, version, line)) = self.docs.documents().name_under(os, at) else {
            return false;
        };
        let Some(d) = self.debugger.get_mut(&root) else {
            return false;
        };
        d.values.tip = Some((os, view, version, Some(line)));
        let got = Ok(DebugEvaluated {
            result: value.to_owned(),
            ty: None,
            reference: None,
            epoch: None,
        });
        self.debug_tip_told(b, &root, &DebugMsg::Value(Told::Tip { expr, got }))
    }

    /// The wait for NAME ended: when the pointer of window OS is still on it, its value is asked for.
    pub(super) fn debug_rested(&mut self, root: &Path, os: u64, name: &str, version: u64) {
        let Some((_, at)) = self.pointer.filter(|(window, _)| *window == os) else {
            return;
        };
        let at = self.lp_at(os, at);
        let Some((view, under, now, line)) = self.docs.documents().name_under(os, at) else {
            return;
        };
        if under != name || now != version {
            return;
        }
        let Some(d) = self.debugger.get_mut(root) else {
            return;
        };
        let Some(session) = d.data.session().filter(|s| s.stop.is_some()) else {
            return;
        };
        let session = session.id.clone();
        d.values.tip = Some((os, view, version, Some(line)));
        let expr = under;
        let params = json!({ "session": session, "expr": expr, "context": "hover" });
        ask!(
            self,
            root.to_path_buf(),
            DebugEvaluated,
            "debug/evaluate",
            params,
            DEADLINE,
            move |got| DebugMsg::Value(Told::Tip { expr, got })
        );
    }
}
