//! Embeds `DRGNX_BUILD_ID`: when this binary was compiled. `DRGNX_BUILD_COMMIT` and `DRGNX_CHECKOUT` are `kvedja`'s
//! build script's (`kvedja::version`).

fn main() -> villa::Result<()> {
    // a build id that moves with the sources: the script runs again when any file of the crate changes
    annall::cli_out("cargo:rerun-if-changed=src")?;
    annall::cli_out("cargo:rerun-if-changed=Cargo.toml")?;
    let build_id = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    annall::cli_out(&format!("cargo:rustc-env=DRGNX_BUILD_ID={build_id}"))?;
    Ok(())
}
