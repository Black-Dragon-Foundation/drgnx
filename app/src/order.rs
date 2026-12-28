//! An order that a test forces: the code says that it reached a point between two of its steps, and the test's act for that
//! point runs there, on the same thread. So a row shows what comes between a read and the watch of the same state, with no
//! sleep and no second try.

use std::cell::RefCell;
use std::collections::BTreeMap;

/// A point between two steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Point {
    /// `App::with` read the fonts' settings.
    FontsRead,
    /// `App::with` took the hub link's state, and the task that follows the link does not run yet.
    LinkRead,
    /// `ChromeDocs` chose the folder that it will watch.
    ChromeFolderChosen,
    /// `ChromeDocs::new` loaded the overrides.
    ChromeLoaded,
}

type Act = Box<dyn FnOnce(&saman::Blocking)>;

thread_local! {
    static ACTS: RefCell<BTreeMap<Point, Act>> = const { RefCell::new(BTreeMap::new()) };
}

/// F runs once, when this thread reaches P.
pub(crate) fn at(p: Point, f: impl FnOnce(&saman::Blocking) + 'static) {
    ACTS.with_borrow_mut(|acts| acts.insert(p, Box::new(f)));
}

/// This thread reached P.
pub(crate) fn reached(p: Point, b: &saman::Blocking) {
    let act = ACTS.with_borrow_mut(|acts| acts.remove(&p));
    if let Some(f) = act {
        f(b);
    }
}
