//! The UI's models: the stores the documents read (docs/develop/workbench.md). Each state has one store here and one
//! writer; a document reads it through a model's field or a cell, never a copy.
//!
//! | State | Store | Writer |
//! |---|---|---|
//! | the workbench: windows, groups, tabs, focus, selection, overlays | [`workbench`]'s models | [`crate::frame::App`]'s intents, through [`workbench::Models::write`] |
//! | the hub link | [`hub::Link`]'s cell | `App::poll_hub`, on each message of the link |
//! | the index of the open project | [`crate::index`]'s cell | `App::poll_hub` |
//! | the chrome's view models (title row, status bar, breadcrumb, strip, dock headers) | [`chrome`]'s cells: views of the rows above, never a source | [`chrome::Chrome::sync`] and [`chrome::Chrome::sync_groups`], in the transition that changes a source |
//! | each window's view (regions, widths, the centre's tree of groups) | [`view`]'s models: a view of the workbench, never a source | [`view::Views::sync`], in the same step as the workbench write |
//! | the notices | `tidindi::Notices` (its `version`); [`notices`] holds only the window the chrome shows | `tidindi`; [`notices::Rows::sync`] rebuilds the window at a new version |

pub mod chrome;
pub mod hub;
pub mod notices;
pub mod view;
pub mod workbench;

use std::collections::HashSet;
use tafl::{Dyn, IntoDyn, Key, List, Model, Obj, Splice, Wr};

/// A model field that a document does not read: a value of the workbench's own types, kept whole in its model. It is
/// the store's data, not a copy of other data: the models hold it once. A reader by name (Luau, an agent) sees nil.
#[derive(Clone, PartialEq, Debug, Hash)]
pub struct Keep<T>(pub T);

impl<T> IntoDyn for Keep<T> {
    fn to_dyn(&self) -> Dyn {
        Dyn::Nil
    }
}

/// Bring LIST to the objects of WANT, in that order. HAVE is what the list holds now, each item with its id; an item of
/// HAVE that WANT lacks is removed, a new one inserted, and one out of place moved. The items' own fields are the
/// caller's. (A list's only writer is the model that owns it; this is how it writes.)
pub fn order<T: Model>(w: &mut Wr, list: List<T>, have: &[(u64, Obj<T>)], want: &[(u64, Obj<T>)]) {
    let wanted: HashSet<u64> = want.iter().map(|x| x.0).collect();
    let gone: Vec<Key> = have
        .iter()
        .filter(|(id, _)| !wanted.contains(id))
        .map(|(_, o)| o.key())
        .collect();
    if !gone.is_empty() {
        list.splice(w, Splice::Remove { keys: gone });
    }
    let mut cur: Vec<(u64, Obj<T>)> = have
        .iter()
        .filter(|(id, _)| wanted.contains(id))
        .copied()
        .collect();
    // the ids in `cur`: a new row is not looked for in it, so a list that grows costs one pass
    let held: HashSet<u64> = cur.iter().map(|x| x.0).collect();
    // the items of `cur` before `next` stand in their place; a run of new items goes in as one splice, since each
    // splice looks for the item it follows from the start of the list
    let mut next = 0;
    let mut new = Vec::new();
    let mut after = None;
    let mut prev: Option<Key> = None;
    let put = |w: &mut Wr, after: Option<Key>, items: &mut Vec<_>| {
        if !items.is_empty() {
            let items = std::mem::take(items);
            list.splice(w, Splice::Insert { after, items });
        }
    };
    for (id, o) in want {
        if !held.contains(id) {
            if new.is_empty() {
                after = prev;
            }
            new.push(o.model_ref());
        } else {
            put(w, after, &mut new);
            // the usual case is a row in its place; else it is found from there on
            if cur.get(next).is_some_and(|c| c.0 == *id) {
                next += 1;
            } else if let Some(p) = cur.iter().skip(next).position(|(c, _)| c == id) {
                list.splice(
                    w,
                    Splice::Move {
                        key: o.key(),
                        after: prev,
                    },
                );
                cur.remove(next + p);
            }
        }
        prev = Some(o.key());
    }
    put(w, after, &mut new);
}
