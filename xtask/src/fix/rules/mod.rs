//! The rules of `cargo xtask fix`, by their command-line names.

mod blocking;
mod paths;

use super::Rule;

/// The rule called NAME.
pub fn named(name: &str) -> Option<Box<dyn Rule>> {
    match name {
        "blocking" => Some(Box::new(blocking::Blocking)),
        "unblock" => Some(Box::new(blocking::Unblock)),
        "paths" => Some(Box::new(paths::Paths)),
        _ => None,
    }
}

/// The `paths` rule, for the engine's tests.
#[cfg(test)]
pub fn paths() -> impl Rule {
    paths::Paths
}

/// The `blocking` rule, for the engine's tests.
#[cfg(test)]
pub fn blocking() -> impl Rule {
    blocking::Blocking
}

/// The `unblock` rule, for the engine's tests.
#[cfg(test)]
pub fn unblock() -> impl Rule {
    blocking::Unblock
}
