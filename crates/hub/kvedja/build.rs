//! Embeds `DRGNX_BUILD_COMMIT` (default "unknown") and `DRGNX_CHECKOUT` (default empty), which install.sh and
//! `drgnx update` set, so `version --json` can say what the binary was built from. The build id (the time of the
//! binary's build) is `ratatoskr`'s own build script's: it moves with that crate's sources, and a hub tells a new
//! binary on disk by it.

fn main() -> villa::Result<()> {
    annall::cli_out("cargo:rerun-if-env-changed=DRGNX_BUILD_COMMIT")?;
    annall::cli_out("cargo:rerun-if-env-changed=DRGNX_CHECKOUT")?;
    annall::cli_out("cargo:rerun-if-changed=build.rs")?;
    let commit = std::env::var("DRGNX_BUILD_COMMIT")
        .ok()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let checkout = std::env::var("DRGNX_CHECKOUT").unwrap_or_default();
    annall::cli_out(&format!("cargo:rustc-env=DRGNX_BUILD_COMMIT={commit}"))?;
    annall::cli_out(&format!("cargo:rustc-env=DRGNX_CHECKOUT={checkout}"))?;
    Ok(())
}
