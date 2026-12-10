//! The rules of `cargo xtask fix`, by their command-line names.

mod blocking;

use super::Rule;

/// The rule called NAME.
pub fn named(name: &str) -> Option<Box<dyn Rule>> {
    match name {
        "blocking" => Some(Box::new(blocking::Blocking)),
        "unblock" => Some(Box::new(blocking::Unblock)),
        _ => None,
    }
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
