//! Compiles with default features; with `gated` it has a type error.

pub fn fine() -> u32 {
    1
}

#[cfg(feature = "gated")]
pub fn broken() -> u32 {
    "not a number"
}
