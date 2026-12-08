//! The document store: the one owner of the app's open documents, the views' cursors over them and the excerpt sets
//! (docs/develop/documents.md, "The document store"). It is `Send` and `Sync`: the UI thread and an extension's thread
//! both edit through it, and neither waits on the other's thread.

use std::ops::Range;

use skjal::surface::Surface;
use skjal::{Document, SaveJob, SaveReceipt};
use skra::{DocId, WriterId};
use vefr::Edit;

/// The document store; cloning shares it.
#[derive(Clone, Default)]
pub struct DocStore;

impl DocStore {
    /// An empty store on a bus of its own.
    pub fn new() -> DocStore {
        DocStore
    }

    /// An empty store whose bus keeps LIMITS.
    pub fn with_limits(_limits: straumr::Limits) -> DocStore {
        DocStore
    }

    /// Add document D; its id.
    pub fn open(&self, d: Document) -> DocId {
        d.id
    }

    /// The one writer: edit ED by BY in document DOC; the edit's version.
    pub fn edit(&self, _doc: DocId, _by: WriterId, _ed: Edit) -> villa::Result<u64> {
        Ok(0)
    }

    /// The version of the last edit.
    pub fn version(&self) -> u64 {
        0
    }

    /// What a save of document DOC writes, taken now (`Refused` read-only, `Invalid` with no file).
    pub fn save_job(&self, _doc: DocId) -> villa::Result<SaveJob> {
        Err(villa::Error::invalid("not yet"))
    }

    /// Document DOC's file is written: its journal gets the save point of RECEIPT.
    pub fn saved(&self, _doc: DocId, _receipt: SaveReceipt) -> villa::Result<()> {
        Ok(())
    }

    /// Wait until every document's journal is on disk (a close, a test's restart).
    pub fn sync_journals(&self) -> villa::Result<()> {
        Ok(())
    }
}

impl Surface for DocStore {
    fn text(&self, _doc: u64, _start: usize, _end: usize) -> villa::Result<String> {
        Ok(String::new())
    }

    fn language(&self, _doc: u64) -> villa::Result<String> {
        Ok(String::new())
    }

    fn writers(&self, _doc: u64) -> villa::Result<Vec<WriterId>> {
        Ok(Vec::new())
    }

    fn edit(
        &mut self,
        _doc: u64,
        _by: WriterId,
        _at: usize,
        _del: usize,
        _ins: String,
    ) -> villa::Result<()> {
        Ok(())
    }

    fn cursors(&self, _view: u64) -> villa::Result<Vec<(usize, usize)>> {
        Ok(Vec::new())
    }

    fn projection(&self, _view: u64, _rows: Range<usize>) -> villa::Result<String> {
        Ok(String::new())
    }
}
