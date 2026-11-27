//! Unit readers: a tool's own listing of its units (packages, workspaces, modules) as [`Unit`]s. Each reader is a named
//! plugin of a preset's `[units]` (`reader = NAME`); the `lines` reader is the general one, so a tool that can print
//! `NAME DIR DEP…` needs no reader of its own. Pure: they read text.

pub mod cargo_metadata;
pub mod lines;
pub mod npm_workspaces;

/// A unit of a project: its name, its directory (relative to the project root) and the names of the units it depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub name: String,
    pub dir: String,
    pub deps: Vec<String>,
}
