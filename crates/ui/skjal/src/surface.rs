//! What the extension API's `buffers` and `views` interfaces need from the editor: the open documents and views, which the
//! editor's document owner holds (one owner; the API keeps no list of its own). The API names a document or a view by the
//! number the owner gave it. The document owner (`mynd::DocStore`, Send and Sync, so the extension host's thread edits
//! through it with no wait on the UI thread) implements this, so the owner needs no dependency on the extension host
//! (`sattr`, which calls it); tests implement it over a [`crate::Docs`].

use std::ops::Range;

use skra::WriterId;

/// The open documents and views, as the extension API reads and edits them.
pub trait Surface: Send {
    /// The text of the chars START..END of document DOC (clamped to the text).
    fn text(&self, doc: u64, start: usize, end: usize) -> villa::Result<String>;

    /// The document's language (`rust`, `text`).
    fn language(&self, doc: u64) -> villa::Result<String>;

    /// The writers that have edited the document.
    fn writers(&self, doc: u64) -> villa::Result<Vec<WriterId>>;

    /// Replaces DEL chars at AT with INS, as an edit by the writer BY. `Refused` on a read-only document, `Invalid`
    /// past the end of the text.
    fn edit(
        &mut self,
        b: &saman::Blocking,
        doc: u64,
        by: WriterId,
        at: usize,
        del: usize,
        ins: String,
    ) -> villa::Result<()>;

    /// The user's selections in VIEW now, as `(anchor, head)` in chars.
    fn cursors(&self, view: u64) -> villa::Result<Vec<(usize, usize)>>;

    /// The text of the rows ROWS of the view's document, each with its newline.
    fn projection(&self, view: u64, rows: Range<usize>) -> villa::Result<String>;
}
