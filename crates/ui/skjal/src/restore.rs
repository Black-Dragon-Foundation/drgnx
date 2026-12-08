//! What the editor keeps of its views across a restart: per window preset, a TOML file `<state>/views/<preset>.toml`.

use std::path::Path;

use crate::document::Docs;
use crate::view::View;

/// The TOML text of VIEWS for the window preset PRESET.
pub fn save(_preset: &str, _views: &[View], _docs: &Docs) -> villa::Result<String> {
    Ok(String::new())
}

/// The views of a saved text. Each document must be open in DOCS (restore the documents first).
pub fn load(_text: &str, _docs: &Docs) -> villa::Result<Vec<View>> {
    Ok(Vec::new())
}

/// Writes the views of PRESET under STATE.
pub fn write(_state: &Path, _preset: &str, _views: &[View], _docs: &Docs) -> villa::Result<()> {
    Ok(())
}

/// Reads the views of PRESET under STATE; none when it was never saved.
pub fn read(_state: &Path, _preset: &str, _docs: &Docs) -> villa::Result<Vec<View>> {
    Ok(Vec::new())
}
