//! mynd (*mynd*, a picture, a form): the UI's documents (docs/develop/documents.md).
//!
//! A document is a function that runs once per instance and builds blocks through a [`Ui`]; only its formulas re-run
//! (`tafl`). A model type has one [`Present`]ation everywhere it is shown, and a menu of typed commands. The frame lays
//! the blocks out (flow, blocks, tracks), shapes their text through `stafr`, emits display items (`glitnir` prims with
//! stable ids) and their exact damage, and answers hits. Input, focus, keys, fields, typed drag and drop, and the
//! meaning (accessibility) cells build on the same blocks.

mod agent;
mod block;
mod commands;
mod damage;
mod drag;
mod field;
mod focus;
mod form;
mod frame;
mod host;
mod input;
mod items;
mod keys;
mod layers;
pub mod layout;
mod link;
pub mod lua;
mod markup;
mod meaning;
mod menu;
mod pick;
mod present;
pub mod save;
pub mod spatial;
mod store;
mod ui;
mod value;
pub mod view;
mod why;

pub use agent::{Address, Event, Grants, Mark, ObjRef, PaneInfo, Projection, SubId};
pub use block::{Axis, BlockId, BlockName, InstanceId, Pad, Role, Size, Style};
pub use drag::{Drag, ShapeDrag};
pub use form::{Form, Level};
pub use frame::{Counters, WindowFrame};
pub use host::{Args, Documents, Placement};
pub use input::{Button, Handled, PointerEv, TextEv};
pub use keys::context_terms;
pub use layout::{Anchor, Heights, Hit, LpRect, Placed};
pub use link::{LinkLine, Site};
/// The keys the documents take (`Documents::key`) and the keymap they resolve through: the app gets them from here.
pub use lykill::{KeyCode, KeyContext, KeyEvent, Keymap, Named, Profile, Resolution, format_chord};
pub use markup::{Markup, Subject, override_file};
pub use menu::Menu;
pub use present::{Commands, Present};
pub use store::DocStore;
pub use tafl::{List, Obj, Rd, model};
pub use ui::{BlockRef, Field, ListBlock, Track, Ui};
pub use value::Icon;
pub use why::{Why, WhyLine};
