//! What the binary is: the numbers are in `kvedja::version`; the build id is this crate's (`build.rs`), so a change in
//! `ratatoskr` alone is a new build for restart-when-idle.

use serde_json::Value;

pub use kvedja::version::*;

/// When this binary was compiled (unix seconds, from build.rs, which runs again when a source file changes): what
/// tells two builds of one commit apart (`unknown`, the same `HEAD-dirty` while developing).
pub const BUILD_ID: &str = env!("DRGNX_BUILD_ID");

/// `version --json`.
pub fn json() -> Value {
    kvedja::version::json(BUILD_ID)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_json_names_this_crates_build_id() {
        assert_eq!(super::json()["build_id"], super::BUILD_ID);
    }
}
