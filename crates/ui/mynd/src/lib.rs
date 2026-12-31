//! mynd (*mynd*, a picture, a form): the UI's documents (docs/develop/documents.md).
//!
//! A document is a function that runs once per instance and builds blocks through a [`Ui`]; only its formulas re-run
//! (`tafl`). A model type has one [`Present`]ation everywhere it is shown, and a menu of typed commands. The frame lays
//! the blocks out (flow, blocks, tracks), shapes their text through `stafr`, emits display items (`glitnir` prims with
//! stable ids) and their exact damage, and answers hits. Input, focus, keys, fields, typed drag and drop, and the
//! meaning (accessibility) cells build on the same blocks.

mod agent;
mod block;
pub mod cells;
mod chooser;
mod commands;
mod control;
mod damage;
mod drag;
mod field;
mod focus;
mod form;
mod frame;
mod host;
mod rules;
pub use rules::Rules;
mod input;
mod items;
mod keys;
pub mod kit;
mod layers;
pub mod layout;
mod line;
mod link;
pub mod lua;
mod markup;
mod meaning;
mod pick;
mod picked;
mod picture;
mod present;
pub mod save;
mod scroll;
pub mod spatial;
mod store;
mod ui;
mod under;
mod value;
pub mod view;
mod why;

pub use agent::{Address, Event, Grants, Mark, ObjRef, PaneInfo, Projection, SubId};
pub use block::{Axis, BlockId, BlockName, Ink, InstanceId, Pad, Role, Size, Style};
pub use chooser::{Bounds, Chosen, Given};
pub use control::Dot;
pub use drag::{Drag, ShapeDrag};
pub use form::{Form, Level};
pub use frame::{BoxFact, Counters, WindowFrame};
pub use host::{Args, Documents, Placement};
pub use input::{Button, Handled, KeysMark, Offer, PointerEv, TextEv};
pub use keys::context_terms;
pub use layout::{Anchor, Heights, Hit, LpRect, Placed};
pub use line::{Case, Cut, Move, Tweak};
pub use link::{LinkLine, Site};
pub use markup::{Markup, Subject, override_file};
pub use picked::{Spot, step_in};
pub use picture::{Drawn, Pixels, Shown};
pub use present::{Commands, Present};
pub use scroll::{Target, Wheel};
pub use skuggsja::highlight::{HighlightOff, Highlighter, Told, token_of};
pub use skuggsja::remote::Piece;
pub use store::{DiskLook, DocStore};
pub use tafl::{List, Obj, Rd, model};
pub use ui::{BlockRef, Field, ListBlock, Track, Ui};
pub use under::Under;
pub mod back;
pub use value::Icon;
pub use view::{
    Erase, FindAt, FindScan, Found, Grip, Highlighting, Indent, LineOp, Look, LookPlace, Looked,
    MarkDot, MarkStop, Marks, Motion, PASTE_MAX, PLACES_MOST, PastePlace, Pointed, Press, Scan,
    Scanned, ScrollBy, Taken, TooMany, WrapRule, cursors_word, indent_of, tab_unit, thousands,
};
pub use why::{Why, WhyLine};
