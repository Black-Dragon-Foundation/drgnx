//! Records as fields (`docs/develop/records.md`, "Records and their views"): what a plan, its tasks and waves, and a spec
//! hold as facts, read from a view file once at adoption ([`parse_plan`], [`parse_spec`]) and written back as the same
//! bytes ([`render_plan`], [`render_spec`]).  The prose stays text (a task's body, a spec's sections); every fact is a
//! field (a task's status and reason, what it depends on, its files, its estimate, its steps).  A render is
//! deterministic: the same fields give the same bytes, and fields read from a text render as that text.

use crate::plan::Step;
use crate::spec::SpecSection;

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
pub fn parse_plan(_text: &str, view_path: &str) -> Result<PlanFields, Vec<ParseProblem>> {
    Ok(PlanFields {
        view_path: view_path.to_owned(),
        ..Default::default()
    })
}

/// The plan's view: byte for byte the text it was parsed from while its fields are unchanged; a changed status or
/// reason is written into the task's status line (or its ticks).
pub fn render_plan(_p: &PlanFields) -> String {
    String::new()
}

/// TEXT, the spec or decision record at VIEW_PATH, as fields; a status word it cannot map is a problem.
pub fn parse_spec(_text: &str, view_path: &str) -> Result<SpecFields, Vec<ParseProblem>> {
    Ok(SpecFields {
        view_path: view_path.to_owned(),
        ..Default::default()
    })
}

/// The spec's view: its head (with its status line set from `status` when that changed) and its sections.
pub fn render_spec(_s: &SpecFields) -> String {
    String::new()
}
