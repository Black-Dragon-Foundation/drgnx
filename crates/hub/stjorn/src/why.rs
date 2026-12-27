//! `why ID` (work tracking §5.15): what a record rests on, as a tree. A spec, decision or memory rests on findings
//! (`rests_on`) and on memories it was derived from (`derived_from`); a finding cites sources (`cites`), each with its
//! grade and its locator. The tree is read from the store at the call; it is never kept.

use norn::kept::KeptOut;
use norn::store::{CoordDb, CoordError};
use serde_json::{Value, json};
use std::sync::Arc;

/// How deep the tree goes: a record, its findings, their sources, and one level more.
const DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct WhyNode {
    pub id: String,
    pub kind: String,
    pub line: String,
    /// A finding's grade.
    pub grade: Option<String>,
    pub children: Vec<WhyNode>,
}

impl WhyNode {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "line": self.line, "grade": self.grade,
            "children": self.children.iter().map(WhyNode::to_json).collect::<Vec<_>>(),
        })
    }

    /// The tree as indented lines.
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.lines(0, &mut out);
        out
    }

    fn lines(&self, depth: usize, out: &mut String) {
        let grade = self
            .grade
            .as_deref()
            .map(|g| format!(" [{g}]"))
            .unwrap_or_default();
        out.push_str(&format!(
            "{}{} {}{}: {}\n",
            "  ".repeat(depth),
            self.kind,
            self.id,
            grade,
            self.line
        ));
        for c in &self.children {
            c.lines(depth + 1, out);
        }
    }
}

fn targets(conn: &urdr::Connection, id: &str) -> Result<Vec<String>, CoordError> {
    let mut st = conn.prepare(
        "select distinct d.id from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
         where s.id = ?1 and l.kind in ('rests_on', 'derived_from', 'cites') and l.tx_to = ?2 \
         and d.retired_tx is null order by d.id",
    )?;
    Ok(st
        .query_map((id, urdr::graph::schema::SENTINEL), |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

fn node(
    conn: &urdr::Connection,
    id: &str,
    depth: usize,
    seen: &mut Vec<String>,
    kept: &KeptOut,
) -> Result<Option<WhyNode>, CoordError> {
    let Some(e) = urdr::graph::entity::by_id(conn, id)?.filter(|e| e.retired_tx.is_none()) else {
        return Ok(None);
    };
    if kept.keeps(&e.id) {
        return Ok(None);
    }
    let line = match e.kind.as_str() {
        "finding" => e.data["claim"].as_str().map(str::to_owned),
        "source" => e.data["locator"].as_str().map(str::to_owned),
        _ => None,
    }
    .or(e.title.clone())
    .unwrap_or_default();
    let grade = (e.kind == "finding")
        .then(|| e.data["grade"].as_str().map(str::to_owned))
        .flatten();
    let mut children = Vec::new();
    if depth < DEPTH && !seen.contains(&e.id) {
        seen.push(e.id.clone());
        for t in targets(conn, &e.id)? {
            if let Some(n) = node(conn, &t, depth + 1, seen, kept)? {
                children.push(n);
            }
        }
    }
    Ok(Some(WhyNode {
        id: e.id,
        kind: e.kind,
        line,
        grade,
        children,
    }))
}

/// The tree under the record ID, without what KEPT keeps out; none when there is no such live record or it is kept out.
pub async fn why(db: &CoordDb, id: &str, kept: Arc<KeptOut>) -> villa::Result<Option<WhyNode>> {
    let id = id.to_owned();
    kept.read(db, move |c, kept| node(c, &id, 0, &mut Vec::new(), kept))
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))
}

#[cfg(test)]
mod tests;
