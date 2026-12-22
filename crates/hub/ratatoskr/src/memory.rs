//! The hub's side of recall (work tracking §5.12, §5.15): Hrafn answers which memory and research files match a
//! question, and [`stjorn::recall`] maps the files back to their records and judges them. The memory tools
//! (`memory_recall`, `research_recall`, `why`) and the hook's session-start and prompt events end here
//! (`verk::Hub::memory_op`, `memory/read`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use stjorn::host::Host as _;
use stjorn::recall::{
    Boxed, BriefQuery, RecallQuery, Search, Tier, brief, recall, research_recall,
};
use stjorn::records::memories::{memory_root, mirror_kind_of};

use crate::front::Front;

/// The most memories a recall gives a vector at read time (the rest of a backlog is the entity round's).
const MEANING_FILL: usize = 16;

/// Hrafn as recall's search.
pub struct HrafnSearch {
    pub front: Arc<Front>,
}

impl Search for HrafnSearch {
    fn files<'a>(&'a self, root: &'a Path, query: &'a str, k: usize) -> Boxed<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let params = json!({
                "root": root, "text": query, "scope": "docs", "mode": "meaning",
                "k": k.clamp(1, 100),
            });
            let Ok(q) = serde_json::from_value::<runstav::methods::search::QueryParams>(params)
            else {
                return Vec::new();
            };
            let Ok(answer) = self.front.search.query(&self.front, &q).await else {
                return Vec::new();
            };
            let mut out: Vec<PathBuf> = Vec::new();
            for h in &answer.hits {
                let p = root.join(&h.path);
                if mirror_kind_of(root, &p).is_some() && !out.contains(&p) {
                    out.push(p);
                }
            }
            out
        })
    }

    fn meaning<'a>(&'a self, query: &'a str, k: usize) -> Boxed<'a, stjorn::recall::Meant> {
        Box::pin(async move {
            let db = self.front.tools().db().clone();
            let entries = crate::server::embed_entries(&self.front).await;
            let each: Vec<&dyn urdr::graph::search::Embedder> =
                entries.iter().map(|(_, e)| e.as_ref()).collect();
            // close the lag at read time: the memories with no vector yet (at most 16) go through the entity round
            if let Some(g) = self.front.tools.graph() {
                let deny = g
                    .deny
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                crate::embed::fill_kind(&db, &each, &deny, "memory", MEANING_FILL).await;
            }
            stjorn::recall::meaning_over(&db, &each, query, k).await
        })
    }

    fn episodic<'a>(&'a self, query: &'a str, k: usize) -> Boxed<'a, Vec<(String, String)>> {
        Box::pin(async move {
            let Ok(p) = serde_json::from_value(json!({ "query": query })) else {
                return Vec::new();
            };
            let caller = stofn::caller::Caller {
                class: runstav::registry::Class::User,
                sid: None,
                job: None,
                conn_id: 0,
            };
            match crate::agents::past::search(&self.front, &caller, p).await {
                Ok(hits) => hits
                    .hits
                    .into_iter()
                    .take(k)
                    .map(|h| {
                        let s = serde_json::to_value(&h.session).unwrap_or(Value::Null);
                        let id = s["id"]
                            .as_str()
                            .or(s["title"].as_str())
                            .unwrap_or("session");
                        (id.to_owned(), h.snippet)
                    })
                    .collect(),
                Err(_) => Vec::new(),
            }
        })
    }
}

#[cfg(test)]
mod wiring_tests;

/// The project scope a folder stands for: the name of the repository folder around it (none: the org's memories only).
fn scope_of(b: &saman::Blocking, home: &Option<PathBuf>) -> Option<String> {
    let home = home.as_deref()?;
    home.ancestors()
        .find(|a| eitri::fs::present(b, a.join(".git")))
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
}

/// The hub's weekly memory check, asked on the hub's timer: it runs when a week has passed since the stored last-run
/// time ([`stjorn::health::weekly`]).
pub async fn weekly(front: &Arc<Front>) {
    let db = front.tools().db().clone();
    let Ok(live) = stjorn::records::mirror::live(&db).await else {
        return;
    };
    // memories are records with no file: the check runs with no org folder too, and says that it did not look at the
    // anchor files (the typed reason, logged)
    let root = match memory_root(&live, None) {
        Ok(root) => Some(root),
        Err(why) => {
            tracing::info!("the weekly memory check does not look at anchor files: {why}");
            None
        }
    };
    match stjorn::health::weekly(&db, root.as_deref(), front.tools().now()).await {
        Ok(found) if !found.is_empty() => {
            tracing::info!("the weekly memory check found {} things", found.len())
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("the weekly memory check failed: {e}"),
    }
}

/// OP asked for the caller working in HOME: the answer as text (JSON, or the brief's lines).
pub async fn op(
    front: &Arc<Front>,
    op: &str,
    args: Value,
    home: Option<PathBuf>,
) -> villa::Result<String> {
    let db = front.tools().db().clone();
    let live = stjorn::records::mirror::live(&db).await?;
    // a memory is a record with no file: recall needs no org folder. The folder only serves the files' route; with none
    // ([`memory_root`]'s typed reason) that route is not asked.
    let root = memory_root(&live, None).ok();
    let search = HrafnSearch {
        front: front.clone(),
    };
    let scope = crate::clock::blocking(move |b| scope_of(b, &home)).await?;
    let text = |k: &str| args[k].as_str().map(str::to_owned);
    match op {
        "recall" => {
            let tier = match args["tier"].as_str() {
                None | Some("records") => Tier::Records,
                Some("episodic") => Tier::Episodic,
                Some(t) => {
                    return Err(villa::Error::invalid(format!(
                        "tier is records or episodic, not {t:?}"
                    )));
                }
            };
            let hits = recall(
                &db,
                &search,
                RecallQuery {
                    query: text("query"),
                    task: text("task"),
                    k: args["k"].as_u64().unwrap_or(5).clamp(1, 20) as usize,
                    tier,
                    root,
                    scope,
                },
            )
            .await?;
            Ok(
                json!({"hits": hits.iter().map(stjorn::recall::Hit::to_json).collect::<Vec<_>>()})
                    .to_string(),
            )
        }
        "brief" => {
            let task = text("task");
            let title = match &task {
                Some(t) => {
                    let t = t.clone();
                    db.read(move |c| Ok(urdr::graph::entity::by_id(c, &t)?.and_then(|e| e.title)))
                        .await
                        .map_err(|e| villa::Error::internal(e.to_string()))?
                }
                None => None,
            };
            brief(
                &db,
                &search,
                BriefQuery {
                    root,
                    scope,
                    task,
                    task_title: title,
                    first_message: text("first_message"),
                },
            )
            .await
        }
        "research-recall" => {
            let grade = match text("grade") {
                Some(g) => Some(
                    norn::write::research::Grade::parse(&g)
                        .ok_or_else(|| villa::Error::invalid(format!("not a grade: {g:?}")))?,
                ),
                None => None,
            };
            let hits = research_recall(
                &db,
                &search,
                root.as_deref(),
                &text("query").unwrap_or_default(),
                args["k"].as_u64().unwrap_or(5).clamp(1, 20) as usize,
                grade,
                args["since"].as_f64(),
            )
            .await?;
            Ok(json!({"findings": hits.iter().map(stjorn::recall::FindingHit::to_json).collect::<Vec<_>>()}).to_string())
        }
        "why" => {
            let id = text("id").ok_or_else(|| villa::Error::invalid("why needs a record's id"))?;
            let tree = stjorn::why::why(&db, &id)
                .await?
                .ok_or_else(|| villa::Error::not_found("no such record"))?;
            Ok(json!({"tree": tree.to_json(), "text": tree.text()}).to_string())
        }
        "recall-set" => {
            let file =
                text("jsonl").ok_or_else(|| villa::Error::invalid("recall-set needs a file"))?;
            let lines = eitri::fs::read_to_string_async(&file).await?;
            let r = stjorn::health::recall_at_5(&db, &search, root.as_deref(), &lines).await?;
            Ok(json!({"recall_at_5": r}).to_string())
        }
        other => Err(villa::Error::invalid(format!(
            "no such memory read: {other}"
        ))),
    }
}
