//! Smiðja ("smithy, workshop"): drgnx's workbench model (design §4).
//!
//! One placement authority: features state intents (open, select, show context, navigate, overlays, layout) and the
//! model decides regions, groups, tabs, selection and focus; the host realises what it says. Pure Rust with no I/O, no
//! host types and no drawing: it knows logical sizes (columns on a terminal) and decides what fits. Kinds, places and
//! pages are data the hub and Lisp declare. Persistence is text in and out; the glue reads and writes the files.
//!
//! `smidja` draws nothing and hit-tests nothing: the caller's documents draw the chrome and say what is under the
//! pointer (`drag::Over`).
//!
//! The rules W1–W10 (§4.5) are checked by `rules`, after every intent of random sequences (`sim`).
//!
//! `smidja` keeps no state (`read`): the caller's one store gives a [`WorkbenchRead`], an intent runs on a [`Draft`]
//! (one call's working copy) inside [`transact`], and the [`Change`]s it made go back to the store in one write.

pub mod decl;
pub mod drag;
pub mod focus;
pub mod fold;
pub mod intent;
pub mod keep;
pub mod layout;
pub mod model;
pub mod multi;
pub mod persist;
pub mod preset;
pub mod query;
pub mod read;
pub mod realise;
pub mod rules;
pub mod sim;
pub mod temp;
pub mod val;

pub use decl::{Decl, Defaults, KindTable, PageKind, PanelDecl, Place};
pub use drag::{Card, CardId, Cards, Drag, DropCommand, Over, Zone};
pub use focus::{BottomRef, Dir, FocusTarget, Vis};
pub use fold::{FOLD_CELLS, FOLD_PX, FoldTable};
pub use intent::{Allowed, How, Intent, OpenOpts, TabFields, Target, allowed};
pub use keep::KeptLayout;
pub use layout::{Dir4, LayoutSnapshot, MoveTarget, Side, SnapGroup, SnapNode, SnapTab};
pub use model::{
    Attention, Axis, Draft, Focus, Fold, Group, GroupId, Node, Origin, OsWindow, Overlay,
    OverlayId, OverlayKind, PlaceState, Rect, Ref, Refusal, Region, Selection, SideFold, Source,
    Tab, TabId, TempLayout, Version, WinId, WinSize, WindowEdge,
};
pub use multi::TearOut;
pub use persist::{Pending, Resolved, load};
pub use preset::{CenterSpec, Preset, SideSpec};
pub use query::{QueryItem, Role, Snapshot};
pub use read::{Change, Parts, Rest, WorkbenchRead, transact};
pub use realise::{GroupReal, Realisation, RegionReal};
pub use rules::{Rule, RuleBroken, check_rule, check_rules, check_step};
