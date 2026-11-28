//! Views rendered from records (`docs/develop/records.md`, "Records and their views"): after a change to an adopted
//! file's records the view is written again from them, atomically, and only when its bytes change.  Each render's
//! digest is kept, newest first, with the version of every piece it showed: the watcher tells the hub's own writes
//! and a checkout of an earlier render from an edit by them, and a record changed since the last render from one
//! that was not.

use super::adopt::ViewEntry;
use super::structure::{self, villa_of};
use super::{kv_get, kv_put, pieces, sync_bodies, write_atomic};
use crate::coord::fail;
use norn::store::CoordDb;
use saga::view;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// How many render digests a view keeps (a checkout of one of them is no edit).
const RENDERS_KEEP: usize = 32;

/// What a render did: whether it wrote the file, and the digest of the view's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub written: bool,
    pub digest: String,
}

/// What the hub keeps of a view's renders (`kv` `records-rendered:PATH`): their digests, newest first, and of each
/// piece the newest one showed its version and the digest of its text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Kept {
    pub renders: Vec<String>,
    pub pieces: BTreeMap<String, (i64, String)>,
}

fn key(path: &Path) -> String {
    format!("records-rendered:{}", path.to_string_lossy())
}

/// What the hub keeps of the renders of the view at PATH.
pub(super) async fn kept(db: &CoordDb, path: &Path) -> villa::Result<Kept> {
    let k = key(path);
    let text = db
        .read(move |c| Ok(kv_get(c, &k)))
        .await
        .map_err(|e| villa_of(fail(e)))?;
    Ok(text
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

/// VIEW written from its records: the graph's statuses into the pieces' text, the pieces in order, the file replaced
/// atomically when its bytes differ; the render's digest and piece versions are kept.
pub async fn render_view(db: &CoordDb, view: &ViewEntry) -> villa::Result<Rendered> {
    let path = &view.path;
    sync_bodies(db, path).await.map_err(villa_of)?;
    let text = structure::render(db, path).await?;
    let digest = view::digest(&text);
    let now = crate::fsio::read_to_string(path).ok();
    let written = now.as_deref() != Some(text.as_str());
    if written {
        write_atomic(path, &text)
            .map_err(|e| villa::Error::internal(format!("{}: {e}", path.display())))?;
    }
    let was = kept(db, path).await?;
    let mut k = was.clone();
    if k.renders.first() != Some(&digest) {
        k.renders.retain(|d| *d != digest);
        k.renders.insert(0, digest.clone());
        k.renders.truncate(RENDERS_KEEP);
    }
    k.pieces = pieces(db, path)
        .await
        .map_err(villa_of)?
        .into_iter()
        .map(|p| (p.id, (p.ver, view::digest(&p.body))))
        .collect();
    if k != was {
        let json = serde_json::to_string(&k).map_err(|e| villa::Error::internal(e.to_string()))?;
        kv_put(db, vec![(key(path), Some(json))])
            .await
            .map_err(villa_of)?;
    }
    Ok(Rendered { written, digest })
}

/// The digests of the renders of the view at PATH, newest first.
pub async fn renders(db: &CoordDb, path: &Path) -> villa::Result<Vec<String>> {
    Ok(kept(db, path).await?.renders)
}

/// Where a decision's view is, and whether this render wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionView {
    pub path: std::path::PathBuf,
    pub written: bool,
}

/// Decision N (`decision:N`, as `record_decision` made it) written as its view `docs/decisions/<repo>/NNNN-<slug>.md`
/// under ROOT (work tracking §5.8), so Hrafn indexes it with the other docs: its title, status, reason, origin and
/// sources.  `<repo>` is the repository under ROOT the decision's paths name first, else ROOT's own folder name.  The
/// file is replaced atomically, only when its bytes change.
pub async fn render_decision(db: &CoordDb, root: &Path, n: i64) -> villa::Result<DecisionView> {
    let e = db
        .read(move |c| Ok(urdr::graph::entity::by_id(c, &format!("decision:{n}"))?))
        .await
        .map_err(|e| villa_of(fail(e)))?
        .ok_or_else(|| villa::Error::invalid(format!("no decision #{n}")))?;
    let title = e.title.clone().unwrap_or_else(|| format!("Decision {n}"));
    let repo = e.data["paths"]
        .as_str()
        .into_iter()
        .flat_map(|p| p.split([',', ' ', '\n']))
        .filter_map(|p| Path::new(p.trim()).components().next())
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .find(|c| root.join(c).join(".git").exists())
        .or_else(|| root.file_name().map(|f| f.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "org".into());
    let path = root
        .join("docs/decisions")
        .join(repo)
        .join(format!("{n:04}-{}.md", saga::spec::slug(&title)));
    let text = decision_text(&e, &title);
    let written = crate::fsio::read_to_string(&path).ok().as_deref() != Some(text.as_str());
    if written {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| villa::Error::internal(format!("{}: {e}", dir.display())))?;
        }
        write_atomic(&path, &text)
            .map_err(|e| villa::Error::internal(format!("{}: {e}", path.display())))?;
    }
    Ok(DecisionView { path, written })
}

/// Every live decision rendered under the org folder the adopted views live in (the folder above their `docs/`): the
/// follower's pass after a write.  With no adopted view there is no org folder, and nothing is rendered.  How many
/// files were written.
pub async fn render_decisions(db: &CoordDb) -> villa::Result<usize> {
    let views = super::adopt::views(db).await?;
    let Some(root) = views.iter().find_map(|v| {
        v.path
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "docs"))
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    }) else {
        return Ok(0);
    };
    let ns: Vec<i64> = db
        .read(|c| {
            let mut st = c.prepare(
                "select id from entity where kind = 'decision' and retired_tx is null order by n",
            )?;
            let ids = st.query_map([], |r| r.get::<_, String>(0))?;
            let mut ns = Vec::new();
            for id in ids {
                if let Some(n) = id?.strip_prefix("decision:").and_then(|n| n.parse().ok()) {
                    ns.push(n);
                }
            }
            Ok(ns)
        })
        .await
        .map_err(|e| villa_of(fail(e)))?;
    let mut written = 0;
    for n in ns {
        if render_decision(db, &root, n).await?.written {
            written += 1;
        }
    }
    Ok(written)
}

/// A decision's view text: its title, status, kind, origin, author and paths, its reason, then its sources (the user's
/// words quoted).
fn decision_text(e: &urdr::graph::entity::Ent, title: &str) -> String {
    let d = &e.data;
    let mut t = format!("# {title}\n\n");
    let mut field = |name: &str, v: Option<&str>| {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            t.push_str(&format!("**{name}:** {v}\n"));
        }
    };
    field("Status", e.status.as_deref());
    field("Kind", d["kind"].as_str());
    field("Origin", d["origin"].as_str());
    field("Author", d["author"].as_str());
    field("Task", d["task"].as_str());
    field("Paths", d["paths"].as_str());
    t.push_str("\n## Decision\n\n");
    t.push_str(e.body.as_deref().unwrap_or("(no reason given)").trim_end());
    t.push('\n');
    let sources = d["sources"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if !sources.is_empty() {
        t.push_str("\n## Sources\n\n");
        for s in sources {
            if let Some(said) = s["said"].as_str() {
                t.push_str(&format!("- the user: “{}”\n", said.trim()));
            } else if let Some(url) = s["url"].as_str() {
                t.push_str(&format!("- <{url}>\n"));
            } else if let Some(p) = s["path"].as_str() {
                match s["lines"].as_array().map(Vec::as_slice) {
                    Some([a, b]) => t.push_str(&format!("- `{p}`:{a}–{b}\n")),
                    _ => t.push_str(&format!("- `{p}`\n")),
                }
            }
        }
    }
    t
}

#[cfg(test)]
mod tests;
