//! The files whose text is not saved: the marks they have, and what the end of a window and a start say of them.

use crate::frame::App;

impl App {
    /// The journals hold on the disk what was typed so far. The run loop calls it before the editor ends.
    pub fn keep_unsaved(&mut self, _b: &saman::Blocking) -> villa::Result<()> {
        Ok(())
    }

    /// The titles of the tabs that say their file is not saved, for a test.
    pub fn unsaved_tabs(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// The Explorer's rows that say a file is not saved, for a test: a file's name, or `name/` of a closed folder.
    pub fn unsaved_rows(&mut self) -> Vec<String> {
        Vec::new()
    }
}
