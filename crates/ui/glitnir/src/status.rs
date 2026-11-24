//! The status codes the scene, damage and image calls return in their `Err`.

pub const GLITNIR_OK: i32 = 0;
/// A decode panicked (the image decoders catch it and answer this).
pub const GLITNIR_E_PANIC: i32 = -1;
pub const GLITNIR_E_ARG: i32 = -2;
/// A call in the wrong state (a scene call for a root without a scene).
pub const GLITNIR_E_STATE: i32 = -3;
