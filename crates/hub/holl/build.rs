//! Embeds `DRGNX_BUILD_ID`: when this binary was compiled, for a binary nobody stamped (a development build). The commit
//! and the checkout are not compiled in: they are the binary's stamp, written after the build (`kvedja::stamp`), so a
//! new commit does not recompile the crates that say them.

fn main() -> villa::Result<()> {
    // a build id that moves with the sources: the script runs again when any file of this crate or of the binary's
    // changes
    for watched in [
        "src",
        "Cargo.toml",
        "../ratatoskr/src",
        "../ratatoskr/Cargo.toml",
    ] {
        annall::cli_out(&format!("cargo:rerun-if-changed={watched}"))?;
    }
    let build_id = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    annall::cli_out(&format!("cargo:rustc-env=DRGNX_BUILD_ID={build_id}"))?;
    Ok(())
}
