//! Decorations: sets of model objects, each a range of the document held as `vefr` anchors, so an edit above moves it
//! and the set is never rebuilt. Background kinds (a selection, a match, the current line, a diff's added and removed
//! lines) are drawn in the row under the text; a [`Deco::Presented`] item is its type's object (its menu and its
//! default command work on it).

use tafl::{AnyList, AnyObj, Dyn, Engine, Formula, IntoDyn, List, Model, Obj, Rd, SlabId, Stage};
use vefr::Anchor;

/// What a decoration is drawn as.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Deco {
    Selection,
    Match,
    CurrentLine,
    Added,
    Removed,
    Cursor,
    /// The line of a source that a hovered block was built by (the hover link of show markup): a whole-row background.
    Link,
    /// The item is its type's object: drawn underlined, with its type's menu and default command.
    Presented,
    /// A place that a language server reports: a line under it, red for an error and yellow for a warning.
    Problem,
}

/// A position in a document, held as an anchor: a model field (`Mark { from: TextPos, to: TextPos }`) that edits move.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TextPos(pub Anchor);

impl IntoDyn for TextPos {
    fn to_dyn(&self) -> Dyn {
        Dyn::Num(self.0.at as f64)
    }
}

/// A model type whose objects are ranges of a document: a decoration set's item.
pub trait Ranged: Model {
    fn range(it: Obj<Self>, r: &Rd) -> (TextPos, TextPos);
}

/// One decoration's range and its object.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Range {
    pub from: Anchor,
    pub to: Anchor,
    pub obj: AnyObj,
}

/// What reads the range of an object whose type is known by name only.
pub(crate) type RangeFn = fn(AnyObj, &Rd) -> Option<(TextPos, TextPos)>;

/// SET's ranges, a formula in slab S.
pub(crate) fn ranges_of<T: Ranged>(e: &mut Engine, s: SlabId, set: List<T>) -> Formula<Vec<Range>> {
    e.formula(s, Stage::Formula, move |r| {
        set.window(r, 0..set.len(r))
            .iter()
            .map(|it| {
                let (from, to) = T::range(it, r);
                Range {
                    from: from.0,
                    to: to.0,
                    obj: it.erase(),
                }
            })
            .collect()
    })
}

/// SET's ranges through RANGE (Luau's sets).
pub(crate) fn ranges_any(
    e: &mut Engine,
    s: SlabId,
    set: AnyList,
    range: RangeFn,
) -> Formula<Vec<Range>> {
    e.formula(s, Stage::Formula, move |r| {
        set.window(r, 0..set.len(r))
            .into_iter()
            .filter_map(|o| {
                let (from, to) = range(o, r)?;
                Some(Range {
                    from: from.0,
                    to: to.0,
                    obj: o,
                })
            })
            .collect()
    })
}

/// The range reader of a [`Ranged`] type, for a set whose type is known by name.
pub(crate) fn range_fn<T: Ranged>() -> RangeFn {
    |o, r| o.downcast::<T>().map(|it| T::range(it, r))
}
