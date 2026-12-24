//! What the binary is: the numbers are in `kvedja::version`; the build id is this crate's (`build.rs`), so a change in
//! `ratatoskr` alone is a new build for restart-when-idle.

use serde_json::Value;

pub use kvedja::version::*;

/// When this binary was compiled (unix seconds, from build.rs, which runs again when a source file changes): what
/// tells two builds of one commit apart (`unknown`, the same `HEAD-dirty` while developing).
pub const BUILD_ID: &str = env!("DRGNX_BUILD_ID");

/// The build id this binary says: its stamp's (written after the build, by the install), else [`BUILD_ID`].
pub fn build_id() -> &'static str {
    kvedja::stamp::build_id().unwrap_or(BUILD_ID)
}

/// `version --json`.
pub fn json() -> Value {
    kvedja::version::json(build_id())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_json_names_this_crates_build_id() {
        assert_eq!(super::json()["build_id"], super::build_id());
    }
}
