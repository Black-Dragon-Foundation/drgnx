//! The coverage check: every listed class has chunks, and so has every non-empty file.

use crate::files::{Class, Listed};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoverageError {
    /// Files of this class are listed, and none of them has a chunk.
    ClassWithNoChunks(Class),
    /// A non-empty file has no chunk.
    FileWithoutChunks(String),
}

/// The files and chunks of each class of the base tree (`tree = 0`), `(class, files, chunks)`, by class: the one
/// definition of the index's size that `search/status` and `search/list` both print. A worktree's overlay has its own
/// rows and chunks; they are not the project's.
pub fn class_counts(c: &rusqlite::Connection) -> rusqlite::Result<Vec<(String, u64, u64)>> {
    let mut st = c.prepare(
        "select f.class, count(*), coalesce(sum(n.n), 0) from file f
         left join (select parse, count(*) as n from chunk group by parse) n
           on n.parse = f.parse
         where f.tree = 0 group by f.class order by f.class",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?.try_into().unwrap_or(0),
                r.get::<_, i64>(2)?.try_into().unwrap_or(0),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// What is wrong with the chunks of `listed`: `chunks_per_file` maps a path to its chunk count.
pub fn coverage(listed: &[Listed], chunks_per_file: &HashMap<String, u32>) -> Vec<CoverageError> {
    let n = |l: &Listed| chunks_per_file.get(&l.path).copied().unwrap_or(0);
    let mut errors = Vec::new();
    for class in [Class::Code, Class::Test, Class::Docs] {
        let mut files = listed.iter().filter(|l| l.class == class).peekable();
        if files.peek().is_some() && files.all(|l| n(l) == 0) {
            errors.push(CoverageError::ClassWithNoChunks(class));
        }
    }
    for l in listed {
        if l.size > 0 && n(l) == 0 {
            errors.push(CoverageError::FileWithoutChunks(l.path.clone()));
        }
    }
    errors
}
