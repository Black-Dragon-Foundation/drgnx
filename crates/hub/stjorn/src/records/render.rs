//! Decisions' mirrors (`docs/develop/records.md`, "Records and their mirrors"): a decision is written as its file
//! `docs/decisions/<repo>/NNNN-<slug>.md`, a read-only mirror of the decision entity (a hand edit of it is held with
//! its bytes; a decision changes through its tools).  Every mirror's render itself is the mirror's move
//! ([`super::mirror`]).

use super::structure::villa_of;
use crate::coord::fail;
use norn::store::CoordDb;
use saga::view;
use std::path::Path;

/// Where a decision's mirror is, and whether this render wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionView {
    pub path: std::path::PathBuf,
    pub written: bool,
}

/// Decision N (`decision:N`, as `record_decision` made it) written as its view `docs/decisions/<repo>/NNNN-<slug>.md`
/// under ROOT (work tracking §5.8), so Hrafn indexes it with the other docs: its title, status, reason, origin and
/// sources.  `<repo>` is the repository under ROOT the decision's paths name first, else ROOT's own folder name.  The
/// file is replaced atomically, only when its bytes change.  A file that the user keeps out, or that waits
/// ([`super::mirror::Lane::refusal`]), is neither read nor written, and is not made a mirror; the decision itself stays.
pub async fn render_decision(
    lane: &super::mirror::MirrorLane,
    db: &CoordDb,
    root: &Path,
    n: i64,
) -> villa::Result<DecisionView> {
    let e = db
        .read(move |c| Ok(urdr::graph::entity::by_id(c, &format!("decision:{n}"))?))
        .await
        .map_err(|e| villa_of(fail(e)))?
        .ok_or_else(|| villa::Error::invalid(format!("no decision #{n}")))?;
    let title = e.title.clone().unwrap_or_else(|| format!("Decision {n}"));
    // the repository is looked for and the file read on a blocking class: no worker waits for the disk
    let (files, list, paths, root_dir) = (
        super::mirror::Files::of(lane),
        lane.list().await?,
        e.data["paths"].as_str().map(str::to_owned),
        root.to_path_buf(),
    );
    let (path, refused, was) = crate::clock::blocking(move |b| {
        files.hit();
        let repo = paths
            .iter()
            .flat_map(|p| p.split([',', ' ', '\n']))
            .filter_map(|p| Path::new(p.trim()).components().next())
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .find(|c| eitri::fs::present(b, root_dir.join(c).join(".git")))
            .or_else(|| {
                root_dir
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "org".into());
        let path = root_dir
            .join("docs/decisions")
            .join(repo)
            .join(format!("{n:04}-{}.md", saga::spec::slug(&title)));
        let refused = list.refusal(b, &path).is_some();
        let was = if refused { None } else { digest(b, &path) };
        (path, refused, was)
    })
    .await?;
    if refused {
        return Ok(DecisionView {
            path,
            written: false,
        });
    }
    let head = format!("decision:{n}");
    match super::mirror::head(db, &path).await? {
        Some(_) => {
            super::mirror::records_changed(lane, db, &path).await?;
        }
        None => {
            super::mirror::attach(lane, db, &path, &head, super::mirror::DECISION, Some(root))
                .await?;
        }
    }
    let at = path.clone();
    let after = crate::clock::blocking(move |b| digest(b, &at)).await?;
    Ok(DecisionView {
        path,
        written: after != was,
    })
}

/// The digest of the file at P (none: no file, or not text).
fn digest(b: &saman::Blocking, p: &Path) -> Option<String> {
    eitri::fs::read_to_string(b, p)
        .ok()
        .map(|t| view::digest(&t))
}

/// Every live decision rendered under the org folder the adopted mirrors live in (the folder above their `docs/`):
/// the follower's pass after a write.  With no adopted mirror there is no org folder, and nothing is rendered.  How
/// many files were written.
pub async fn render_decisions(
    lane: &super::mirror::MirrorLane,
    db: &CoordDb,
) -> villa::Result<usize> {
    let mirrors = super::mirror::live(db).await?;
    let Some(root) = mirrors.iter().find_map(|p| {
        p.ancestors()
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
        if render_decision(lane, db, &root, n).await?.written {
            written += 1;
        }
    }
    Ok(written)
}

/// A decision's view text: its title, status, kind, origin, author and paths, its reason, then its sources (the user's
/// words quoted).
pub(super) fn decision_text(e: &urdr::graph::entity::Ent, title: &str) -> String {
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
