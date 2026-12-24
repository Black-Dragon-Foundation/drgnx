//! What one ranked query takes from the texts that are not on disk (MCP plan §0 point 10): which paths' stored chunks
//! leave the lists, which chunks of the overlay texts rank, which of them still need a vector, and which files the
//! answer must name as not ranked by meaning. A text that the editor holds unsaved gets no vector at all.

use hrafn::cache::QuantRow;
use hrafn::index::Unstored;
use hrafn::query::{Extra, MemChunk};

use super::mem_vectors::Key;

/// One path whose text is not the disk's.
#[derive(Debug)]
pub enum Text {
    /// An overlay text, cut into the chunks that would be embedded.
    Overlay(Vec<Unstored>),
    /// Unsaved in the editor.
    Unsaved,
    /// The overlay deletes the path.
    Gone,
}

/// The query's part that is not in the store.
#[derive(Debug, Default)]
pub struct Plan {
    pub extra: Extra,
    /// The paths that have a text with no vector: unsaved ones, and overlay ones with a chunk that has none yet.
    pub unranked: Vec<String>,
    /// The chunks to embed, each key once.
    pub missing: Vec<(Key, String)>,
}

/// The plan of TEXTS, where VECTOR gives the vector of a key (from the cache or from memory).
pub fn plan(_texts: Vec<(String, Text)>, _vector: impl Fn(&Key) -> Option<QuantRow>) -> Plan {
    Plan::default()
}

#[cfg(test)]
mod tests;
