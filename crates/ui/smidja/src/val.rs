//! A command's arguments as a tree: what a hit target or a finished drag hands to the command it runs.

/// One argument value.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Nil,
    Int(i64),
    Float(f64),
    Str(String),
    Sym(String),
    List(Vec<Val>),
}
