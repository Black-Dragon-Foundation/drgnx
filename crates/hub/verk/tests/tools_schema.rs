//! The 16 coordination tools as a client sees them: their names (the Lisp's), the size of `tools/list` against the
//! 6k-token budget (storage §6.1), and what every tool does with a bad argument (Task 8).

use mimir::Tool;
use serde_json::{Value, json};
use verk::{Ctx, ToolSets, tools, tools_for};

/// The tool names the Lisp coordination server (`drgnx-coord-mcp.el`, deleted with the Lisp runtime) defined, in the
/// order it listed them: frozen here, as the parity goldens are.
fn lisp_names() -> Vec<String> {
    [
        "hello",
        "report_edit",
        "report_test",
        "ask_user",
        "list_agents",
        "send_message",
        "read_inbox",
        "ack",
        "read_decisions",
        "record_decision",
        "claim_task",
        "update_task",
        "complete_task",
        "task_status",
        "work_status",
        "escalate",
    ]
    .iter()
    .map(|n| (*n).to_owned())
    .collect()
}

#[test]
fn tool_names_are_the_lisp_names() {
    let mut lisp = lisp_names();
    // the two settings tools (unified-settings Task 32), the job tools (Task 15), `report_submit` and the plan tools
    // (Task 21) are Rust's only; the Lisp server is frozen
    let mut rust: Vec<String> = tools_for(ToolSets {
        tracker: false,
        debug: true,
    })
    .iter()
    .map(|t| t.name().to_owned())
    .filter(|n| {
        !matches!(
            n.as_str(),
            "settings_get"
                | "settings_change"
                | "ui_call"
                | "report_submit"
                | "plan_read"
                | "plan_write"
                | "records_read"
                | "records_write"
                | "extensions_suggest"
                | "huddle_reply"
                | "comment_reply"
                | "procedure_get"
        ) && !n.starts_with("job_")
            && !n.starts_with("debug_")
    })
    .collect();
    lisp.sort();
    rust.sort();
    assert_eq!(rust, lisp);
}

/// `tools/list`'s `tools` as `mimir` serves it: in name order, each with its description, input schema and (when it
/// declares one) output schema.
fn listing(mut all: Vec<Box<dyn Tool<Ctx>>>) -> Value {
    all.sort_by(|a, b| a.name().cmp(b.name()));
    Value::Array(
        all.iter()
            .map(|t| {
                let mut o = json!({
                    "name": t.name(),
                    "description": t.description(),
                    "inputSchema": t.input_schema(),
                });
                if let Some(s) = t.output_schema() {
                    o["outputSchema"] = s;
                }
                o
            })
            .collect(),
    )
}

/// What `tools/list` may weigh: the 23 tools (the 21 of answer 1, option A, and the two settings tools every agent
/// has) and the 18 without the tracker set, each the size measured when the settings tools came (unified-settings
/// Task 32: 15,564 and 8,930 bytes) plus 10 %, at most 40,000 bytes (call 10).
/// Re-measured 17,295 when `links` joined every tracker tool, `task_read` took `kind` and `work_status` took its paging
/// arguments (174 bytes over the old figure); 17,365 when `task_write` named the states accepted, superseded and parked
/// and a plan task took a status `reason` (user doors, Task 3b: 70 bytes); 17,686 when `my_grants` joined the tracker
/// set (hub flakes: 321 bytes); 17,810 when `task_read get` read a note by its id, `work_status` named its counts and
/// `report_edit` took `claim` (work tracking, Tasks 0, 5 and 7: 124 bytes); 17,945 when `task_write`'s link took
/// `wait` (work tracking, Task 8: 135 bytes); 18,071 when `graph_read` took `op=overlap` (Task 13: 126 bytes); 18,622
/// when `report_edit` took `tool` (listed as a string) and the sources of `record_decision` and the notes took the
/// user's words (Tasks 16 and 17: 551 bytes, measured in run wt-w3-mut); 18,900 when `report_test` took `run` and
/// `plan_write` took `spec` (Wave 5: 187 bytes over; the gate measured 18,809); 19,400 when the `code` tool joined the
/// list (agent workbench, Task 3: measured 19,348, 448 bytes over); 20,400 when the `code` tool got its real description
/// (its ops with their main arguments and the rules of use, about 1,000 bytes: Hrafn repair B1, agent reach) and its
/// `search` took `path`: measured 20,259 (run h2-meas2), and the budget is that plus a margin of 141 bytes (0.7 %). The
/// 18 alone stay at 10,676 (`code` is not among them). Task 4 folds the whole list into seven tools.
/// 21,100 when `change` and `tx` joined it: measured 21,073, with each description cut to one line. 21,291 (measured, no
/// margin) when `change` got the ops `imports`, `signature` and `move`, with their arguments.
/// 21,500 since `ui_call` joined every agent's list (435 bytes; measured 21,456): the manager's word of 2026-12-26.
const BUDGET_BYTES: usize = 21_500;
/// `ui_call`, which every agent has (the editor's UI as typed objects: one tool, the command and its arguments).
const BUDGET_UI: usize = 600; // 435 measured
/// Re-measured 10,047 when `work_status` took its paging arguments (224 bytes over 9,823); raised by the whole list's
/// growth, 124 bytes, when `work_status` named its counts and `report_edit` took `claim` (work tracking, Tasks 5 and 7);
/// 10,489 when `report_edit` took `tool` and the sources the user's words (Tasks 16 and 17: 318 bytes, measured).
const BUDGET_BYTES_16: usize = 10_700; // 10,676 measured: `change` and `tx` are not among the 18
/// The four job tools (agent system part 1, Task 15) on top of the 18; the whole list stays under 40,000 bytes.
const BUDGET_JOBS: usize = 6_000;
/// The three tools the rest of part 1 added for every worker (Task 21): `report_submit`, `plan_read`, `plan_write`.
/// Their schemas come from the plan methods' types.  Measured after the schemas were trimmed (`guard::compact_schema`):
/// 4,105 bytes together (report_submit 2,058, plan_write 1,756, plan_read 277, plus the list's own brackets); 4,266
/// since a plan's task names its role, profile and body (161 bytes, no descriptions); 4,448 since `plan_write` takes
/// a new plan's view file, `path` (182 bytes with its description); 6,868 since every session also gets
/// `records_read` and `records_write` (norn outside agents, Task 11: 2,420 bytes, their schemas the record methods').; 6,920 since a plan task takes a
/// status `reason` (user doors, Task 3b: 20 bytes, no description); 7,085 since `plan_write` names its spec (Wave 5);
/// 7,573 since `plan_write` carries each task's `model_tier` and the plan's `mutations` table (parity P1, gap 5: 488
/// bytes, the row type with no description).
const BUDGET_PART1: usize = 7_700; // 7,573 measured in run par-p1-fix
/// `extensions_suggest`, which every agent has (the Extensions view: an agent suggests, the user installs).
const BUDGET_EXTENSIONS: usize = 800;
/// `huddle_reply`, which every agent has (a huddle's position).
const BUDGET_HUDDLE: usize = 800;
/// `comment_reply`, which every agent has (an answer in a paragraph comment's thread).
const BUDGET_COMMENT: usize = 600;
/// `procedure_get`, which every agent has (the job's pack's procedures).
const BUDGET_PROCEDURE: usize = 600;
/// The seven debugger tools a session gets once its project debugs (graphical debugging D4; the matrix's `debug.*` rows
/// decide each call).
const BUDGET_DEBUG: usize = 5_000;
const _: () = assert!(
    BUDGET_BYTES
        + BUDGET_JOBS
        + BUDGET_EXTENSIONS
        + BUDGET_HUDDLE
        + BUDGET_COMMENT
        + BUDGET_PROCEDURE
        + BUDGET_DEBUG
        + BUDGET_UI
        <= 40_000
);

/// What a bound outside agent's list adds to every outside agent's (`records::outside_tools`: the plan and record
/// tools, MP-3).  6,083 since `queue_read` and `queue_write` joined it (work tracking, Task 9: 1,183 bytes over 4,900);
/// 7,559 since `lane_read`, `lane_write` and `flake_read` did (Tasks 14 and 15: 1,476 bytes more); 8,069 since the
/// lifecycles (w5: `queue_write`'s `repo`, `lane_write`'s states and `reason`, 510 bytes more); 17,500 since the
/// memory and research tools joined it (work tracking, Wave 4: nine write tools and the recall tools; the gate
/// measured 17,229 bytes, in the line `the outside tools: N bytes`); 21,500 since the loop tools joined it (Wave 5:
/// `work_next`, `dispatch`, `impl_report`, `review_finding_add`, `review_done` and `ruling_add`; the gate measured
/// 20,853 bytes); 23,500 since the stream tools joined it (editing model Task 14: `stream_read`, `stream_edit` and
/// `stream_write`, 2,004 bytes more; the gate measured 22,857 bytes, 2.8 % under).
const BUDGET_OUTSIDE: usize = 23_500;

/// What a bound outside agent's whole list (the base tools and the outside tools) may weigh: 40,000 up to Wave 5; 42,900
/// since the stream tools joined it (editing model Task 14: measured 41,666 bytes, 18,809 base and 22,857 outside, in
/// the line `the base tools: N bytes; ...`; 3 % over). 42,912 (measured) with the three new ops of `change`.
/// 43,100 since `ui_call` joined (435 bytes; measured 43,084): the manager's word of 2026-12-26.
const BUDGET_OUTSIDE_LIST: usize = 43_100;

/// What the full tier's whole `tools/list` may weigh: the process tier's (at most 40,000) and the debugger's seven
/// (`BUDGET_DEBUG`) and the two record-conflict tools (under 1,000).  Set before its first measurement (Task 36): the
/// gate prints the figure in the line `the full tier's list: N bytes`.
///
/// 47,500 since the stream tools joined the process tier (Task 14; measured 46,119 bytes, 3 % over; 46,000 before).
/// 47,550 since `ui_call` joined (435 bytes; measured 47,537): the manager's word of 2026-12-26.
const BUDGET_FULL: usize = 47_550;

const PART1_TOOLS: [&str; 5] = [
    "report_submit",
    "plan_read",
    "plan_write",
    "records_read",
    "records_write",
];

#[test]
fn the_tool_list_fits_the_budget() {
    let bytes = json!({"tools": listing(tools())}).to_string().len();
    let without_tracker = || {
        tools_for(ToolSets {
            tracker: false,
            debug: true,
        })
    };
    let bytes16 = json!({"tools": listing(without_tracker())})
        .to_string()
        .len();
    let jobs = json!({"tools": listing(verk::jobs::tools())})
        .to_string()
        .len();
    let part1_tools: Vec<_> = without_tracker()
        .into_iter()
        .filter(|t| PART1_TOOLS.contains(&t.name()))
        .collect();
    assert_eq!(
        part1_tools.len(),
        PART1_TOOLS.len(),
        "every session has the plan and record tools"
    );
    let part1 = json!({"tools": listing(part1_tools)}).to_string().len();
    // a bound outside agent: every outside agent's list and the four plan and record tools
    let outside = json!({"tools": listing(verk::records::outside_tools())})
        .to_string()
        .len();
    annall::cli_err(&format!(
        "the outside tools: {outside} bytes (budget {BUDGET_OUTSIDE})"
    ))
    .unwrap();
    assert!(
        outside <= BUDGET_OUTSIDE,
        "the outside tools are {outside} bytes, over {BUDGET_OUTSIDE}"
    );
    annall::cli_err(&format!(
        "the base tools: {bytes} bytes; a bound outside agent's whole list: {} bytes (budget {BUDGET_OUTSIDE_LIST})",
        bytes + outside
    ))
    .unwrap();
    // the full tier: the process tier's list, the debugger's six and the two record-conflict tools
    let full = json!({"tools": listing(verk::outside_tools_for_tier(verk::ToolTier::Full))})
        .to_string()
        .len();
    annall::cli_err(&format!(
        "the full tier's list: {full} bytes (budget {BUDGET_FULL})"
    ))
    .unwrap();
    // both figures are printed before either assert, so one failing run shows every number
    assert!(
        bytes + outside <= BUDGET_OUTSIDE_LIST,
        "a bound outside agent's list is {} bytes ({bytes} base and {outside} outside), over {BUDGET_OUTSIDE_LIST}",
        bytes + outside
    );
    assert!(
        full <= BUDGET_FULL,
        "the full tier's list is {full} bytes, over {BUDGET_FULL}"
    );
    let debug = json!({"tools": listing(verk::debug::tools())})
        .to_string()
        .len();
    annall::cli_err(&format!(
        "the debugger tools: {debug} bytes (budget {BUDGET_DEBUG})"
    ))
    .unwrap();
    assert!(
        debug <= BUDGET_DEBUG,
        "the debugger tools are {debug} bytes, over {BUDGET_DEBUG}"
    );
    let ext = json!({"tools": listing(verk::extensions::tools())})
        .to_string()
        .len();
    let huddle = json!({"tools": listing(verk::huddle::tools())})
        .to_string()
        .len();
    assert!(
        huddle <= BUDGET_HUDDLE,
        "huddle_reply is {huddle} bytes, over {BUDGET_HUDDLE}"
    );
    let comment = json!({"tools": listing(verk::comment::tools())})
        .to_string()
        .len();
    assert!(
        comment <= BUDGET_COMMENT,
        "comment_reply is {comment} bytes, over {BUDGET_COMMENT}"
    );
    let procedure = json!({"tools": listing(verk::procedure::tools())})
        .to_string()
        .len();
    assert!(
        procedure <= BUDGET_PROCEDURE,
        "procedure_get is {procedure} bytes, over {BUDGET_PROCEDURE}"
    );
    let ui = json!({"tools": listing(verk::ui::tools())})
        .to_string()
        .len();
    assert!(ui <= BUDGET_UI, "ui_call is {ui} bytes, over {BUDGET_UI}");
    assert!(
        ext <= BUDGET_EXTENSIONS,
        "extensions_suggest is {ext} bytes, over {BUDGET_EXTENSIONS}"
    );
    assert!(
        jobs <= BUDGET_JOBS,
        "the job tools are {jobs} bytes, over {BUDGET_JOBS}"
    );
    assert!(
        part1 <= BUDGET_PART1,
        "report_submit and the plan tools are {part1} bytes, over {BUDGET_PART1}"
    );
    // the numbers go in the ledger
    annall::cli_err(&format!(
        "tools/list for the 23 tools: {bytes} bytes (budget {BUDGET_BYTES}); the 18, the jobs, part 1's three and extensions_suggest: {bytes16} (the 18 alone: budget {BUDGET_BYTES_16}; the 4 job tools {jobs} of {BUDGET_JOBS} + the 3 part-1 tools {part1} of {BUDGET_PART1} + extensions_suggest {ext} of {BUDGET_EXTENSIONS})"
    ))
    .unwrap();
    assert!(
        bytes <= BUDGET_BYTES,
        "tools/list is {bytes} bytes, over the {BUDGET_BYTES} budget: trim the descriptions"
    );
    // the 18 alone: what the list weighs without the job tools, part 1's three and extensions_suggest
    let base = bytes16 - jobs - part1 - ext - huddle - comment - procedure - debug - ui;
    annall::cli_err(&format!("the 18 alone: {base} bytes")).unwrap();
    assert!(
        base <= BUDGET_BYTES_16,
        "tools/list without the tracker, job and part-1 tools is {base} bytes, over {BUDGET_BYTES_16}"
    );
}

#[test]
fn no_tool_takes_an_identity_or_class_or_project() {
    let banned = [
        "agent", "from", "sender", "as", "identity", "class", "project", "actor",
    ];
    for tool in tools() {
        let schema = tool.input_schema();
        let props = schema.get("properties").and_then(Value::as_object);
        for key in props.into_iter().flat_map(|p| p.keys()) {
            // `access_request` names the project it asks to read, not the caller's
            let own = tool.name() == "access_request" && key == "project";
            assert!(
                own || !banned.contains(&key.as_str()),
                "{} takes `{key}`",
                tool.name()
            );
        }
    }
}

/// The JSON type names of a property's schema (`"type": "string"` or `["string", "null"]`), without `null`.
fn types(prop: &Value) -> Vec<&str> {
    match prop.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts
            .iter()
            .filter_map(Value::as_str)
            .filter(|t| *t != "null")
            .collect(),
        _ => Vec::new(),
    }
}

/// A valid value for a property: by its type, else a list of strings (the tools that take a list or a text).
fn valid_value(prop: &Value) -> Value {
    // a property of a list of values takes the first of them (`code`'s `op`)
    if let Some(first) = prop
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
    {
        return first.clone();
    }
    match types(prop).first().copied() {
        Some("string") => json!("x"),
        Some("integer") => json!(1),
        _ => json!(["x"]),
    }
}

/// A value of the wrong type for a property, when its schema names one type.
fn wrong_value(prop: &Value) -> Option<Value> {
    match types(prop).as_slice() {
        ["string"] => Some(json!(7)),
        ["integer"] => Some(json!("x")),
        _ => None,
    }
}

#[test]
fn a_bad_argument_for_every_tool() {
    for tool in tools() {
        let name = tool.name();
        let schema = tool.input_schema();
        let props = schema
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let required: Vec<String> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|r| {
                r.iter()
                    .filter_map(|k| k.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let valid: serde_json::Map<String, Value> = required
            .iter()
            .map(|k| (k.clone(), valid_value(&props[k])))
            .collect();
        assert_eq!(
            tool.check(&Value::Object(valid.clone())),
            Ok(()),
            "{name}: the valid arguments"
        );

        // an unknown key
        let mut args = valid.clone();
        args.insert("zzz".into(), json!(1));
        let e = tool.check(&Value::Object(args)).unwrap_err();
        assert_eq!(e.path, "zzz", "{name}");
        assert!(e.message.starts_with("unknown key: "), "{name}: {e}");

        // a wrong type, on the first property with one type to get wrong
        if let Some((key, wrong)) = props
            .iter()
            .find_map(|(k, p)| wrong_value(p).map(|w| (k, w)))
        {
            let mut args = valid.clone();
            args.insert(key.clone(), wrong);
            let e = tool.check(&Value::Object(args)).unwrap_err();
            assert_eq!(e.path, *key, "{name}: a wrong type for `{key}`: {e}");
        } else {
            assert!(props.is_empty(), "{name}: no property to get wrong");
        }

        // a missing required key
        if let Some(key) = required.first() {
            let mut args = valid.clone();
            args.remove(key);
            let e = tool.check(&Value::Object(args)).unwrap_err();
            assert_eq!(e.path, *key, "{name}: `{key}` missing: {e}");
        }
    }
}
