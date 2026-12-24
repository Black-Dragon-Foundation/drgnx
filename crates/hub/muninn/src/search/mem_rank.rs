//! What one ranked query takes from the texts that are not on disk (MCP plan §0 point 10): which paths' stored chunks
//! leave the lists, which chunks of the overlay texts rank, which of them still need a vector, and which files the
//! answer must name as not ranked by meaning. A text that the editor holds unsaved gets no vector at all.

use std::collections::HashSet;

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
pub fn plan(texts: Vec<(String, Text)>, vector: impl Fn(&Key) -> Option<QuantRow>) -> Plan {
    let mut out = Plan::default();
    let mut asked = HashSet::new();
    for (path, text) in texts {
        out.extra.hidden.insert(path.clone());
        let chunks = match text {
            Text::Overlay(chunks) => chunks,
            Text::Unsaved => {
                out.unranked.push(path);
                continue;
            }
            Text::Gone => continue,
        };
        let mut all = true;
        for c in chunks {
            match vector(&c.key) {
                Some(row) => out.extra.chunks.push(MemChunk {
                    path: path.clone(),
                    line_start: c.line_start,
                    line_end: c.line_end,
                    symbol: c.symbol,
                    class: c.class.to_owned(),
                    generated: false,
                    embed_text: c.embed_text,
                    row,
                }),
                None => {
                    all = false;
                    if asked.insert(c.key) {
                        out.missing.push((c.key, c.embed_text));
                    }
                }
            }
        }
        if !all {
            out.unranked.push(path);
        }
    }
    out
}

#[cfg(test)]
mod tests;
