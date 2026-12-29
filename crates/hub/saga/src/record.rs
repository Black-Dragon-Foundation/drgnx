//! Records as fields (`docs/develop/records.md`, "Records and their views"): what a plan, its tasks and waves, and a spec
//! hold as facts, read from a view file once at adoption ([`parse_plan`], [`parse_spec`]) and written back as the same
//! bytes ([`render_plan`], [`render_spec`]).  The prose stays text (a task's body, a spec's sections); every fact is a
//! field (a task's status and reason, what it depends on, its files, its estimate, its steps).  A render is
//! deterministic: the same fields give the same bytes, and fields read from a text render as that text.

use crate::plan::{self, Section, Step};
use crate::spec::{self, SpecSection};
use crate::status;

/// What is wrong with a view file, so it is not adopted: the file, the task (when one), the line (1-based) and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseProblem {
    pub file: String,
    pub task: Option<String>,
    pub line: u32,
    pub message: String,
}

impl std::fmt::Display for ParseProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.task {
            Some(t) => write!(f, "{}:{}: task {t}: {}", self.file, self.line, self.message),
            None => write!(f, "{}:{}: {}", self.file, self.line, self.message),
        }
    }
}

/// The kind of work a task is (`**Kind:**`): what stages it needs (work tracking §5.13). Heavier kinds need more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkKind {
    Trivial,
    Bugfix,
    Feature,
    Design,
}

impl WorkKind {
    pub fn word(self) -> &'static str {
        match self {
            WorkKind::Trivial => "trivial",
            WorkKind::Bugfix => "bugfix",
            WorkKind::Feature => "feature",
            WorkKind::Design => "design",
        }
    }

    pub fn parse(word: &str) -> Option<WorkKind> {
        [
            WorkKind::Trivial,
            WorkKind::Bugfix,
            WorkKind::Feature,
            WorkKind::Design,
        ]
        .into_iter()
        .find(|k| k.word() == word.trim())
    }
}

/// The model tier of a task (`**Tier:**`): the harness maps each to its own models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Mechanical,
    Standard,
    Capable,
}

impl Tier {
    pub fn word(self) -> &'static str {
        match self {
            Tier::Mechanical => "mechanical",
            Tier::Standard => "standard",
            Tier::Capable => "capable",
        }
    }

    pub fn parse(word: &str) -> Option<Tier> {
        [Tier::Mechanical, Tier::Standard, Tier::Capable]
            .into_iter()
            .find(|t| t.word() == word.trim())
    }

    /// One tier up; the top tier stays.
    pub fn up(self) -> Tier {
        match self {
            Tier::Mechanical => Tier::Standard,
            Tier::Standard | Tier::Capable => Tier::Capable,
        }
    }
}

/// A test a task's plan names as its red: a compile-only red counts for a row marked `red: compile` (a new API).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedRow {
    pub name: String,
    pub compile: bool,
}

/// One row of a plan's mutations table: the mutation `m`, its task, what it changes and the row that must turn red.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRow {
    pub m: String,
    pub task: String,
    pub mutation: String,
    pub row: String,
}

/// One task of a plan.  `body` is the task's whole text (its heading, its body and the sections after it before the
/// next task); `status` and `reason` are what its status line says (or its ticks, without one).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskFields {
    pub number: String,
    pub title: String,
    pub status: String,
    pub reason: Option<String>,
    pub depends: Vec<String>,
    pub files: Vec<String>,
    pub estimate_days: Option<f32>,
    pub steps: Vec<Step>,
    pub body: String,
    /// `**Kind:**`; none: the writer did not say (the tracker takes `feature`).
    pub kind: Option<WorkKind>,
    /// The tests its plan names as its red (`**Tests:**` bullets, or `**Red rows:**`).
    pub red_rows: Vec<RedRow>,
    /// `**Tier:**`.
    pub model_tier: Option<Tier>,
}

/// A wave of a plan: its heading's name, its estimate (`(… 6 days)` in the heading), its tasks' numbers.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaveFields {
    pub name: String,
    pub estimate_days: Option<f32>,
    pub tasks: Vec<String>,
}

/// A plan: its head (the text before the first task), its tasks, the text after the last one (`rest`), its waves and
/// the paths each lane owns (a table with an `Owns` column).  `status` is the plan's own: done when every task is
/// closed, `in-review` when every open one is in review, `running` when any moved, else `open`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlanFields {
    pub title: String,
    pub view_path: String,
    pub status: String,
    pub head: String,
    pub owns: Vec<(String, Vec<String>)>,
    pub tasks: Vec<TaskFields>,
    pub waves: Vec<WaveFields>,
    pub rest: String,
    /// The rows of the plan's mutations table (a table with `m`, `Task`, `Mutation` and `Row…` columns).
    pub mutations: Vec<MutationRow>,
}

/// A spec or decision record: its head (title and status line), its `## ` sections, its status (the graph's word) and
/// its template (`design`, `plan`; none until one is set).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpecFields {
    pub title: String,
    pub view_path: String,
    pub status: String,
    pub head: String,
    pub sections: Vec<SpecSection>,
    pub template: Option<String>,
}

/// TEXT, the plan at VIEW_PATH, as fields; every status word it cannot map is a problem naming the file, the task and
/// the word.
pub fn parse_plan(text: &str, view_path: &str) -> Result<PlanFields, Vec<ParseProblem>> {
    let doc = plan::parse(text);
    let mut problems = Vec::new();
    let mut tasks = Vec::new();
    let mut waves: Vec<WaveFields> = Vec::new();
    let joined = |ss: &[Section]| {
        ss.iter()
            .map(|s| format!("{}{}", s.heading, s.body))
            .collect::<String>()
    };
    let head = joined(&doc.preamble);
    waves.extend(doc.preamble.iter().filter_map(wave_of));
    for t in &doc.tasks {
        let own = format!("{}{}", t.heading, t.body);
        let at = t.body_span.start - t.heading.len();
        let Some((status, reason)) = own_status(&own).or_else(|| {
            let l = status::status_line(&own)?;
            problems.push(ParseProblem {
                file: view_path.to_owned(),
                task: Some(t.number.clone()),
                line: line_at(text, at + l.start),
                message: status::UnknownStatus { word: l.word }.to_string(),
            });
            None
        }) else {
            continue;
        };
        if let Some(w) = waves.last_mut() {
            w.tasks.push(t.number.clone());
        }
        waves.extend(t.after.iter().filter_map(wave_of));
        tasks.push(TaskFields {
            number: t.number.clone(),
            title: t.title.clone(),
            status,
            reason,
            depends: label_line(&t.body, "**Depends:**")
                .map(task_numbers)
                .unwrap_or_default(),
            files: t.files.clone(),
            estimate_days: label_line(&t.body, "**Estimate:**").and_then(days),
            steps: t.steps.clone(),
            body: format!("{own}{}", joined(&t.after)),
            kind: kind_of_text(&t.body),
            red_rows: red_rows_of(&t.body),
            model_tier: tier_of_text(&t.body),
        });
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(PlanFields {
        title: doc.title.clone(),
        view_path: view_path.to_owned(),
        status: plan_status(tasks.iter().map(|t| t.status.as_str())).to_owned(),
        owns: owns(&head),
        head,
        tasks,
        waves,
        rest: joined(&doc.rest),
        mutations: mutations_of(text),
    })
}

/// The first word of the line labelled LABEL in BODY, without backticks, in lower case.
fn label_word(body: &str, label: &str) -> Option<String> {
    let w = label_line(body, label)?
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| c == '`' || c == ',' || c == ';' || c == '.');
    Some(w.to_lowercase())
}

/// The kind of work a task body says (`**Kind:**`); none when it says none.
pub fn kind_of_text(body: &str) -> Option<WorkKind> {
    WorkKind::parse(&label_word(body, "**Kind:**")?)
}

/// The model tier a task body says (`**Tier:**`).
pub fn tier_of_text(body: &str) -> Option<Tier> {
    Tier::parse(&label_word(body, "**Tier:**")?)
}

/// The red rows a task body names: the bullets under its `**Tests:**` (or `**Red rows:**`) step. A bullet's name is its
/// first code span; `(red: compile)` says its red is a compile failure.
pub fn red_rows_of(body: &str) -> Vec<RedRow> {
    let mut rows = Vec::new();
    let mut inside = false;
    for l in body.lines() {
        let top = l.trim_start();
        let indented = l.len() > top.len();
        if !indented && (top.starts_with("- [") || top.starts_with("* [")) {
            inside = top.contains("**Tests:**") || top.contains("**Red rows:**");
            continue;
        }
        if !inside {
            continue;
        }
        if !indented && !top.is_empty() {
            inside = false;
            continue;
        }
        let Some(bullet) = top.strip_prefix("- ").or_else(|| top.strip_prefix("* ")) else {
            continue;
        };
        let Some(open) = bullet.find('`') else {
            continue;
        };
        let rest = &bullet[open + 1..];
        let Some(close) = rest.find('`') else {
            continue;
        };
        rows.push(RedRow {
            name: rest[..close].to_owned(),
            compile: bullet.contains("red: compile"),
        });
    }
    rows
}

/// The rows of the plan's mutations table: a table whose header has `m`, `Task`, `Mutation` and a `Row…` column.
pub fn mutations_of(text: &str) -> Vec<MutationRow> {
    let mut out = Vec::new();
    for t in crate::md::tables(text) {
        let col = |name: &str| t.header.iter().position(|h| h.trim().starts_with(name));
        let (Some(m), Some(task), Some(mutation), Some(row)) =
            (col("m"), col("Task"), col("Mutation"), col("Row"))
        else {
            continue;
        };
        if t.header[m].trim() != "m" {
            continue;
        }
        for r in &t.rows {
            let cell = |i: usize| r.get(i).map(|c| c.trim().trim_matches('`').to_owned());
            let (Some(m), Some(task), Some(mutation), Some(row)) =
                (cell(m), cell(task), cell(mutation), cell(row))
            else {
                continue;
            };
            let m = if m.chars().all(|c| c.is_ascii_digit()) {
                format!("m{m}")
            } else {
                m
            };
            out.push(MutationRow {
                m,
                task,
                mutation,
                row,
            });
        }
    }
    out
}

/// The statuses that close a task: nothing is left to do.
const CLOSED: [&str; 4] = ["done", "dropped", "accepted", "superseded"];

/// A plan's own status from its tasks': done when every one is closed, `in-review` when every open one is in review,
/// `running` when any moved, else `open`.
pub fn plan_status<'a>(tasks: impl Iterator<Item = &'a str>) -> &'static str {
    let all: Vec<&str> = tasks.collect();
    let open: Vec<&str> = all
        .iter()
        .copied()
        .filter(|s| !CLOSED.contains(s))
        .collect();
    if all.is_empty() {
        "open"
    } else if open.is_empty() {
        "done"
    } else if open.iter().all(|s| *s == "in-review") {
        "in-review"
    } else if all.iter().any(|s| *s != "open") {
        "running"
    } else {
        "open"
    }
}

/// The status and reason a task's own text OWN says: its status line's (a synonym mapped), else its ticks'; `None`
/// when the line's word is no status.
fn own_status(own: &str) -> Option<(String, Option<String>)> {
    match status::status_line(own) {
        Some(l) => {
            let s = status::adopt_status(&l.word).ok()?;
            Some((s.to_owned(), (!l.reason.is_empty()).then_some(l.reason)))
        }
        None => Some((
            status::status_of("task", "task", own).unwrap_or_else(|| "open".into()),
            None,
        )),
    }
}

/// The 1-based line of byte AT in TEXT.
fn line_at(text: &str, at: usize) -> u32 {
    u32::try_from(text[..at].matches('\n').count() + 1).unwrap_or(u32::MAX)
}

/// The text after LABEL on the first line of BODY that starts with it.
fn label_line<'a>(body: &'a str, label: &str) -> Option<&'a str> {
    body.lines()
        .find_map(|l| l.strip_prefix(label))
        .map(str::trim)
}

/// The task numbers a `**Depends:**` line names (`Task 3, 4b and Task 7`); none for `—` or `none`.
fn task_numbers(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric() && c != '.')
        .map(|w| w.trim_matches('.'))
        .filter(|w| {
            w.starts_with(|c: char| c.is_ascii_digit()) && crate::md::task_number(w) == Some(*w)
        })
        .map(str::to_owned)
        .collect()
}

/// The days of an estimate (`0.5 days`, `Sonnet; 6 days`): the number before the first `day` word.
fn days(s: &str) -> Option<f32> {
    let words: Vec<&str> = s
        .split([' ', ';', ',', '(', ')'])
        .filter(|w| !w.is_empty())
        .collect();
    let i = words.iter().position(|w| w.starts_with("day"))?;
    words.get(i.checked_sub(1)?)?.parse().ok()
}

/// The wave a section starts, when its heading (level 1 or 2) is `Wave …`: its name (up to ` —` or ` (`) and the
/// estimate in its parentheses.
fn wave_of(s: &Section) -> Option<WaveFields> {
    let title = s.title();
    if s.level > 2 || !title.starts_with("Wave ") {
        return None;
    }
    let cut = [" —", " –", " ("]
        .iter()
        .filter_map(|m| title.find(m))
        .min()
        .unwrap_or(title.len());
    let estimate_days = title.rfind('(').and_then(|i| days(&title[i..]));
    Some(WaveFields {
        name: title[..cut].trim().to_owned(),
        estimate_days,
        tasks: Vec::new(),
    })
}

/// The paths each lane owns: the rows of every table in HEAD with an `Owns` column (the lane in the first column).
pub(crate) fn owns(head: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for t in crate::md::tables(head) {
        let Some(col) = t.header.iter().position(|h| h.contains("Owns")) else {
            continue;
        };
        for r in &t.rows {
            let (Some(lane), Some(cell)) = (r.first(), r.get(col)) else {
                continue;
            };
            let paths = cell
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect();
            out.push((lane.clone(), paths));
        }
    }
    out
}

/// The plan's view: byte for byte the text it was parsed from while its fields are unchanged; a changed status or
/// reason is written into the task's status line (or its ticks).
pub fn render_plan(p: &PlanFields) -> String {
    let mut out = p.head.clone();
    for t in &p.tasks {
        out.push_str(&task_text(t));
    }
    out.push_str(&p.rest);
    out
}

/// A ruling of the controller, as a plan's view lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RulingLine {
    pub what: String,
    pub why: String,
    pub cost_if_wrong: String,
}

/// The plan's view with its rulings listed in a section at its end (none: the plan's text as it is).
pub fn render_plan_with_rulings(p: &PlanFields, rulings: &[RulingLine]) -> String {
    let mut out = render_plan(p);
    out.push_str(&rulings_section(rulings));
    out
}

/// The heading line of the rulings section a plan's view ends with.
const RULINGS_HEAD: &str = "\n## Rulings\n\n- **";

/// The section a plan's view ends with for RULINGS (none: empty).
pub fn rulings_section(rulings: &[RulingLine]) -> String {
    if rulings.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n## Rulings\n\n");
    for r in rulings {
        out.push_str(&format!(
            "- **{}** — {}. Cost if wrong: {}.\n",
            r.what, r.why, r.cost_if_wrong
        ));
    }
    out
}

/// TEXT without the rulings section a plan's view ends with: the section is a view of records, never a part of the plan
/// (the last `## Rulings` section whose first line is a ruling's).
pub fn strip_rulings(text: &str) -> &str {
    match text.rfind(RULINGS_HEAD) {
        Some(i) => &text[..i],
        None => text,
    }
}

/// T's text with its status and reason written in: unchanged when its text says them already.
pub fn task_text(t: &TaskFields) -> String {
    // the task's own text (heading and body) and the sections after it
    let doc = plan::parse(&t.body);
    let Some(d) = doc.tasks.first() else {
        return t.body.clone();
    };
    let (own, after) = t
        .body
        .split_at((d.heading.len() + d.body.len()).min(t.body.len()));
    if own_status(own).as_ref() == Some(&(t.status.clone(), t.reason.clone())) {
        return t.body.clone();
    }
    let new = match t.reason.as_deref().filter(|r| !r.is_empty()) {
        // a reason needs the line, whatever the status
        Some(r) => status::with_line(own, Some((&t.status, r))),
        None => {
            status::task_with_status(own, &t.status, Some("")).unwrap_or_else(|| own.to_owned())
        }
    };
    format!("{new}{after}")
}

/// TEXT, the spec or decision record at VIEW_PATH, as fields; a status word it cannot map is a problem.
pub fn parse_spec(text: &str, view_path: &str) -> Result<SpecFields, Vec<ParseProblem>> {
    let d = spec::parse(text);
    let status = match d.status.as_deref() {
        None => "open".to_owned(),
        Some(raw) => spec_word(raw).map_err(|e| {
            let at = text.find("Status").unwrap_or(0);
            vec![ParseProblem {
                file: view_path.to_owned(),
                task: None,
                line: line_at(text, at),
                message: e.to_string(),
            }]
        })?,
    };
    Ok(SpecFields {
        title: d.title.unwrap_or_default(),
        view_path: view_path.to_owned(),
        status,
        head: d.head,
        sections: d.sections,
        template: None,
    })
}

/// A spec's status word as the graph's: approved, accepted, adopted and final are done; proposed and draft open;
/// superseded and rejected dropped; any other status word as itself, a synonym as its status, else an error.
fn spec_word(raw: &str) -> Result<String, status::UnknownStatus> {
    let w = raw.split_whitespace().next().unwrap_or("");
    let w = w
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
        .to_lowercase();
    Ok(match w.as_str() {
        "approved" | "accepted" | "adopted" | "final" => "done",
        "proposed" | "draft" => "open",
        "superseded" | "rejected" => "dropped",
        _ => status::adopt_status(&w).map_err(|_| status::UnknownStatus {
            word: raw.to_owned(),
        })?,
    }
    .to_owned())
}

/// The spec's view: its head (with its status line set from `status` when that changed) and its sections.
pub fn render_spec(s: &SpecFields) -> String {
    let was = spec::parse(&s.head).status.map(|w| spec_word(&w));
    let mut out = match was {
        Some(Ok(w)) if w != s.status => {
            let word = match s.status.as_str() {
                "done" => "approved",
                "dropped" => "superseded",
                "open" => "proposed",
                other => other,
            };
            spec::with_status(&s.head, word)
        }
        _ => s.head.clone(),
    };
    for x in &s.sections {
        out.push_str(&x.heading);
        out.push_str(&x.body);
    }
    out
}
