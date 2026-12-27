//! The research tools of a bound outside agent (work tracking §5.15): `research_write`, `finding_add` and `source_add`.
//! A research is a record with numbered sources; a finding is a claim that stands alone, graded, with evidence from
//! sources that are records too. The file in `docs/research/` is the research's mirror.

use mimir::Fail;
use mimir::{BoxFuture, Tool};
use runstav::registry::Class;
use serde_json::json;

use super::guard::{CoordTool, guarded};
use super::{Coord, Identity, Who};
use norn::lifecycle;
use norn::write::memory::Scope;
use norn::write::research::{
    self as res, Evidence, FindingFields, Grade, ReadHow, ResearchFields, SourceFields, SourceLine,
};

/// The refusal of a grade that is not one of the words.
fn not_a_grade(word: &str) -> String {
    format!(
        "{word:?} is not a grade: first-hand, secondhand, vendor, self-reported or our-inference"
    )
}

fn how_of(text: Option<&str>) -> Result<ReadHow, Fail> {
    match text {
        None => Ok(ReadHow::FirstHand),
        Some(t) => ReadHow::parse(t).ok_or_else(|| {
            Fail::args(format!(
                "{t:?} is not a read_how: first-hand, extracted or snippet"
            ))
        }),
    }
}

/// `source_add`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct SourceAddArgs {
    /// The URL, or `path@commit`
    locator: String,
    title: Option<String>,
    authors: Option<String>,
    published: Option<String>,
    /// first-hand, snippet or extracted
    read_how: Option<String>,
    /// Hash of the content you fetched
    content_hash: Option<String>,
    licence: Option<String>,
}

pub struct SourceAdd;

impl CoordTool for SourceAdd {
    type Args = SourceAddArgs;
    const NAME: &'static str = "source_add";
    const DESCRIPTION: &'static str = "Record a source you read (locator, how you read it, a content hash); the same locator is one source.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: SourceAddArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let read_how = how_of(a.read_how.as_deref())?;
            let added = coord
                .db()
                .write(who.tx_meta("mcp:source_add"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    Ok(res::source_add(
                        tx,
                        SourceFields {
                            locator: a.locator,
                            title: a.title,
                            authors: a.authors,
                            published: a.published,
                            read_at: None,
                            read_how,
                            content_hash: a.content_hash,
                            licence: a.licence,
                        },
                        &caller,
                    )?)
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({"id": added.id, "created": added.created, "hash_changed": added.hash_changed}).to_string())
        })
    }
}

/// `research_write`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct ResearchWriteArgs {
    title: String,
    /// What the research asks
    question: Option<String>,
    /// How it was done
    method: Option<String>,
    /// The text of the research, with its numbered claims and `[S1]` citations
    body: String,
    /// The sources: each line is `locator (how it was read)`; line 1 is S1
    sources: Vec<String>,
    /// org (default) or project:NAME
    scope: Option<String>,
    /// The spec, decision or task it was done for
    for_ids: Option<Vec<String>>,
    /// The user's words that asked for it
    asked_words: Option<String>,
    read_how: Option<String>,
}

pub struct ResearchWrite;

impl CoordTool for ResearchWrite {
    type Args = ResearchWriteArgs;
    const NAME: &'static str = "research_write";
    const DESCRIPTION: &'static str = "Save a research (title, question, method, body with claims, numbered sources); its sources become records.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: ResearchWriteArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let scope = match a.scope.as_deref() {
                None => Scope::Org,
                Some(t) => Scope::parse(t).ok_or_else(|| {
                    Fail::args(format!("scope is `org` or `project:NAME`, not {t:?}"))
                })?,
            };
            let read_how = how_of(a.read_how.as_deref())?;
            let sources: Vec<SourceLine> = a
                .sources
                .iter()
                .enumerate()
                .map(|(i, rest)| SourceLine {
                    n: i as u32 + 1,
                    rest: rest.clone(),
                    locator: res::locator_of(rest),
                })
                .collect();
            let (id, created) = coord
                .db()
                .write(who.tx_meta("mcp:research_write"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    Ok(res::research_write(
                        tx,
                        ResearchFields {
                            title: a.title,
                            question: a.question,
                            method: a.method,
                            head: a.body,
                            sources,
                            tail: String::new(),
                            no_final_newline: false,
                            scope,
                            path: None,
                            for_ids: a.for_ids.unwrap_or_default(),
                            asked_words: a.asked_words,
                            read_how,
                        },
                        &caller,
                    )?)
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({"id": id, "created": created}).to_string())
        })
    }
}

/// One evidence of a finding.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct EvidenceArg {
    /// The source's id (from `memory op=source`)
    source: String,
    /// A section, a figure, or path:line
    at: Option<String>,
    quote: Option<String>,
}

/// `finding_add`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct FindingAddArgs {
    /// The claim; it must stand alone
    claim: String,
    /// first-hand, secondhand, vendor, self-reported or our-inference
    grade: String,
    evidence: Vec<EvidenceArg>,
    /// The research it was found in
    research: Option<String>,
    number: Option<u32>,
    supports: Option<Vec<String>>,
    contradicts: Option<Vec<String>>,
    /// Specs, decisions or memories that rest on it
    for_records: Option<Vec<String>>,
    read_how: Option<String>,
}

pub struct FindingAdd;

impl CoordTool for FindingAdd {
    type Args = FindingAddArgs;
    const NAME: &'static str = "finding_add";
    const DESCRIPTION: &'static str = "Add a finding: a claim that stands alone, its grade and its evidence (sources that are records).";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: FindingAddArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            let grade = Grade::parse(&a.grade).ok_or_else(|| Fail::args(not_a_grade(&a.grade)))?;
            let read_how = how_of(a.read_how.as_deref())?;
            let id = coord
                .db()
                .write(who.tx_meta("mcp:finding_add"), move |tx| {
                    let caller = lifecycle::caller_of(tx);
                    Ok(res::finding_add(
                        tx,
                        FindingFields {
                            claim: a.claim,
                            grade,
                            evidence: a
                                .evidence
                                .into_iter()
                                .map(|e| Evidence {
                                    source: e.source,
                                    at: e.at,
                                    quote: e.quote,
                                })
                                .collect(),
                            research: a.research,
                            number: a.number,
                            supports: a.supports.unwrap_or_default(),
                            contradicts: a.contradicts.unwrap_or_default(),
                            for_records: a.for_records.unwrap_or_default(),
                            read_how,
                        },
                        &caller,
                        true,
                    )?)
                })
                .await
                .map_err(crate::fail::of_coord)?;
            coord.hub().notify();
            Ok(json!({"id": id}).to_string())
        })
    }
}

/// `research_recall`'s arguments.
#[derive(serde::Deserialize, schemars::JsonSchema)]
pub struct ResearchRecallArgs {
    /// The question
    query: String,
    /// How many findings (5 by default)
    limit: Option<u32>,
    /// Only this grade
    grade: Option<String>,
    /// Only findings changed at or after this time (seconds since the epoch)
    since: Option<f64>,
}

pub struct ResearchRecall;

impl CoordTool for ResearchRecall {
    type Args = ResearchRecallArgs;
    const NAME: &'static str = "research_recall";
    const DESCRIPTION: &'static str =
        "Findings for a question, ranked, each with its grade and its sources.";
    fn run<'a>(
        &'a self,
        coord: &'a Coord,
        who: &'a Identity,
        a: ResearchRecallArgs,
    ) -> BoxFuture<'a, Result<String, Fail>> {
        Box::pin(async move {
            who.me()?;
            if let Some(g) = a.grade.as_deref()
                && Grade::parse(g).is_none()
            {
                return Err(Fail::args(not_a_grade(g)));
            }
            let args = json!({"query": a.query, "k": a.limit.unwrap_or(5), "grade": a.grade, "since": a.since});
            coord
                .hub()
                .memory_op(
                    Class::Agent,
                    "research-recall",
                    args,
                    who.home().map(|h| h.to_path_buf()),
                )
                .await
        })
    }
}

/// This file's tools, in the order of [`super::OUTSIDE_MEMORY_TOOLS`] after the memory tools.
pub fn tools() -> Vec<Box<dyn Tool<super::Ctx>>> {
    vec![
        guarded(SourceAdd),
        guarded(ResearchWrite),
        guarded(FindingAdd),
        guarded(ResearchRecall),
    ]
}
