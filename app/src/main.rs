//! The drgnx editor's binary. A placeholder: the editor is built in stages, starting with the foundations
//! (the standards every crate uses), so this binary only says what it is.

fn main() -> villa::Result<()> {
    annall::cli_out(&format!(
        "drgnx {} (foundations stage: not an editor yet)",
        env!("CARGO_PKG_VERSION")
    ))
}
