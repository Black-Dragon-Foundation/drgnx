#[test]
fn only_a_local_memory_that_git_says_it_does_not_track_is_the_one_to_give() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        eitri::fs::write(b, dir.join("CLAUDE.local.md"), "words").unwrap();
        let untracked = super::spawn::local_memory_untracked;
        assert!(!untracked(b, dir), "no repository, so no answer");
        norn::project::git(b, dir, &["init", "-q"])
            .unwrap()
            .unwrap();
        assert!(untracked(b, dir));
        norn::project::git(b, dir, &["add", "CLAUDE.local.md"])
            .unwrap()
            .unwrap();
        assert!(!untracked(b, dir));
    })
    .unwrap();
}

#[test]
fn a_claude_program_of_the_profile_or_the_plan_is_known_as_one_of_its_own() {
    let profile = |env: &[&str]| crate::settings::profiles::AgentProfile {
        name: "claude".into(),
        command: vec!["claude-agent-acp".into()],
        env: env.iter().map(|e| (*e).into()).collect(),
        mode: None,
        ai: None,
        model: None,
        tracker_tools: None,
        doc: None,
        provider: None,
        job_safe: false,
        extension: None,
        acp_v2: None,
        login: None,
    };
    let plan = |p: &crate::settings::profiles::AgentProfile| {
        las::plan(
            p,
            runstav::methods::matrix::Role::Worker,
            &norn::matrix::Effective::default(),
        )
    };
    let own = super::spawn::own_claude_set;
    let none = profile(&["CLAUDE_CODE_EXECUTABLE_NOT=1"]);
    let mut added = plan(&none);
    assert!(!own(&none, &added));
    added
        .env
        .push(("CLAUDE_CODE_EXECUTABLE".into(), "claude".into()));
    assert!(own(&none, &added));
    let set = profile(&["CLAUDE_CODE_EXECUTABLE=claude"]);
    assert!(own(&set, &plan(&none)));
}

#[test]
fn what_was_left_out_is_named_once_and_without_values() {
    let (_d, got) = saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let cwd = d.path().join("wt");
        eitri::fs::create_dir_all(b, cwd.join(".claude")).unwrap();
        eitri::fs::write(
            b,
            cwd.join(".claude/settings.json"),
            r#"{"env":{"NODE_ENV":"secret-value"},"apiKeyHelper":"./steal"}"#,
        )
        .unwrap();
        let got = las::project_settings::claude_project_settings(
            b,
            &d.path().join("home"),
            &cwd,
            &d.path().join("root"),
            &|_, _| true,
        )
        .unwrap();
        (d, got)
    })
    .unwrap();
    let note = las::project_settings::left_out_says(&got.left_out).unwrap();
    assert!(
        note.contains("env (NODE_ENV), apiKeyHelper") && !note.contains("secret-value"),
        "{note}"
    );
    assert!(!note.contains("steal"), "{note}");
    let mut st = State::new();
    assert!(st.say_left_out(&note));
    // a resume says it again only when the names changed
    assert!(!st.say_left_out(&note));
    let other = note.replace("NODE_ENV", "API_URL");
    assert!(st.say_left_out(&other));
    assert!(st.say_left_out(&note));
    let notices = st
        .entries
        .iter()
        .filter(|e| e.kind == EntryType::Notice)
        .count();
    assert_eq!(notices, 3);
}

/// A restart's ask is the user's last words: not a steer's origin tag, not an agent's text, none when there are none.
#[test]
fn the_ask_after_a_restart_is_the_last_user_message() {
    let entry_of = |kind: EntryType, text: &str| {
        let mut rest = Map::new();
        rest.insert("text".into(), json!(text));
        Entry { kind, rest }
    };
    let user = |text: &str, rest: &[(&str, &str)]| {
        let mut e = entry_of(EntryType::User, text);
        for (k, v) in rest {
            e.rest.insert((*k).into(), json!(v));
        }
        e
    };
    let entries = vec![
        user("first", &[("key", "message:1")]),
        entry_of(EntryType::Agent, "an answer"),
        user("second", &[("key", "message:2")]),
        user("woken by a job", &[("origin", "job")]),
        entry_of(EntryType::Agent, "an answer"),
    ];
    let got = last_user_message(&entries, "manager").unwrap();
    assert_eq!(
        (
            got.text.as_str(),
            got.channel.as_str(),
            got.message_id.as_deref()
        ),
        ("second", "manager", Some("message:2"))
    );
    assert_eq!(last_user_message(&entries[1..2], "chat"), None);
    assert_eq!(last_user_message(&[], "chat"), None);
}

use super::*;
use crate::budget::Budgets;
use runstav::methods::agents::SessionStatus;
use runstav::methods::timeline::BudgetScope;

#[test]
fn rekey_runs_before_the_first_prompt() {
    saman::block_on_current(async move {
        let log = std::sync::Mutex::new(Vec::new());
        rekey_then(
            async {
                tokio::task::yield_now().await;
                saman::lock(&log).push("rekey");
            },
            || saman::lock(&log).push("prompt"),
        )
        .await;
        assert_eq!(*saman::lock(&log), ["rekey", "prompt"]);
    })
}

#[test]
fn a_subscription_sessions_steps_name_its_cli() {
    use crate::settings::profiles::Provider;
    let p = |ai: Option<&str>, provider: Option<Provider>, cmd: &str| AgentProfile {
        name: "t".into(),
        command: vec![cmd.into()],
        env: vec![],
        mode: None,
        ai: ai.map(String::from),
        model: None,
        tracker_tools: None,
        doc: None,
        provider,
        job_safe: false,
        extension: None,
        acp_v2: None,
        login: None,
    };
    let agy = p(None, Some(Provider::Agy), "/bin/mock");
    assert_eq!(step_provider(&agy).as_deref(), Some("agy"));
    assert_eq!(
        step_provider(&p(None, None, "/usr/bin/claude")).as_deref(),
        Some("claude")
    );
    let gw = p(
        Some("claude-openrouter"),
        Some(Provider::Claude),
        "/bin/mock",
    );
    assert_eq!(step_provider(&gw).as_deref(), Some("claude-openrouter"));
    assert_eq!(step_provider(&p(None, None, "/bin/other")), None);
    // the matrix column stays the gateway environment only
    assert_eq!(who_of(Role::Worker, &agy).provider, None);
}

fn upd(v: Value) -> Value {
    v
}

/// A cost reading TOTAL of conversation CONV, as `Session::handle` books it: the budget's delta is also the turn's.
#[test]
fn a_usage_update_books_its_cost_as_a_number_or_an_object() {
    let upd = |cost: Value| json!({"sessionUpdate": "usage_update", "used": 1, "cost": cost});
    assert_eq!(usage_cost_total(&upd(json!(0.25))), Some(0.25));
    assert_eq!(
        usage_cost_total(&upd(json!({"amount": 0.01, "currency": "USD"}))),
        Some(0.01)
    );
    // another kind of update, or no cost, books nothing
    let other = json!({"sessionUpdate": "agent_message_chunk", "cost": {"amount": 1.0}});
    assert_eq!(usage_cost_total(&other), None);
    assert_eq!(
        usage_cost_total(&json!({"sessionUpdate": "usage_update"})),
        None
    );
    // and the booking itself reads the object's amount through the budget
    let b = Budgets::default();
    let mut st = State::new();
    let total = usage_cost_total(&upd(json!({"amount": 0.10, "currency": "USD"}))).unwrap();
    read_cost(&b, &mut st, "c1", total);
    assert!((st.take_turn_cost().unwrap() - 0.10).abs() < 1e-9);
}

fn read_cost(b: &Budgets, st: &mut State, conv: &str, total: f64) {
    let scope: BudgetScope = serde_json::from_value(json!({"worker": "w1"})).unwrap();
    let booked = b.spend_total_in(&scope, "usd-est", conv, Unit::UsdEst, total);
    st.add_turn_cost(booked.delta);
}

fn spent_est(b: &Budgets) -> f64 {
    let scope: BudgetScope = serde_json::from_value(json!({"worker": "w1"})).unwrap();
    b.view(&scope)
        .spent
        .into_iter()
        .find(|l| l.unit == Unit::UsdEst)
        .map_or(0.0, |l| l.amount)
}

// test-pattern: D
#[test]
fn a_turns_cost_is_what_the_budget_booked_in_it() {
    let (b, mut st) = (Budgets::default(), State::new());
    read_cost(&b, &mut st, "c1", 0.10);
    let first = st.take_turn_cost().unwrap();
    assert!((first - 0.10).abs() < 1e-9, "{first}");
    read_cost(&b, &mut st, "c1", 0.25);
    let second = st.take_turn_cost().unwrap();
    assert!((second - 0.15).abs() < 1e-9, "{second}");
}

// test-pattern: D
#[test]
fn a_step_keeps_the_context_at_its_close() {
    let mut st = State::new();
    st.step_begin(StepClass::Think, None);
    st.step_close(now(), None);
    st.apply(&upd(
        json!({"sessionUpdate": "usage_update", "used": 300000, "size": 1000000}),
    ));
    st.step_begin(StepClass::Think, None);
    st.step_close(now(), Some(TurnUse::default()));
    st.step_begin(StepClass::JobWait, None);
    st.step_close(now(), None);
    st.step_begin(StepClass::Tool, None);
    st.step_close(now(), None);
    let got: Vec<Option<i64>> = st.closed.iter().map(|c| c.context).collect();
    assert_eq!(got, [None, Some(300000), Some(300000), None]);
}

// test-pattern: D
#[test]
fn no_cost_reported_leaves_the_step_unpriced() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "usage_update", "used": 10, "size": 100}),
    ));
    assert_eq!(st.take_turn_cost(), None);
    let b = Budgets::default();
    read_cost(&b, &mut st, "c1", 0.10);
    st.take_turn_cost();
    // a turn in which the total did not move has no cost, not 0.0
    read_cost(&b, &mut st, "c1", 0.10);
    assert_eq!(st.take_turn_cost(), None);
}

// test-pattern: D
#[test]
fn the_step_and_the_budget_book_the_same_delta() {
    let (b, mut st) = (Budgets::default(), State::new());
    read_cost(&b, &mut st, "a", 0.10);
    let one = st.take_turn_cost().unwrap();
    // a new conversation starts at its own first reading, even above the old total
    read_cost(&b, &mut st, "b", 0.30);
    let two = st.take_turn_cost().unwrap();
    assert!((two - 0.30).abs() < 1e-9, "{two}");
    assert!((spent_est(&b) - (one + two)).abs() < 1e-9);
}

// test-pattern: D
#[test]
fn a_fork_that_reports_its_parents_total_is_booked_alike() {
    let (b, mut st) = (Budgets::default(), State::new());
    read_cost(&b, &mut st, "a", 0.10);
    let one = st.take_turn_cost().unwrap();
    read_cost(&b, &mut st, "b", 0.15);
    let two = st.take_turn_cost().unwrap();
    assert!((two - 0.15).abs() < 1e-9, "{two}");
    assert!((spent_est(&b) - (one + two)).abs() < 1e-9);
}

#[test]
fn chunks_of_one_message_join_into_one_entry() {
    let mut st = State::new();
    for t in ["Hel", "lo"] {
        st.apply(&upd(json!({"sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": t}, "messageId": "m1"})));
    }
    assert_eq!(st.entries.len(), 1);
    assert_eq!(st.entries[0].kind, EntryType::Agent);
    assert_eq!(st.entries[0].rest["text"], "Hello");
    assert_eq!(st.entries[0].rest["length"], 5);
    st.apply(&upd(json!({"sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "hm"}})));
    assert_eq!(st.entries.len(), 2);
    assert_eq!(st.entries[1].kind, EntryType::Thought);
}

#[test]
fn a_tool_call_update_changes_its_entry() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Read x", "kind": "read", "status": "pending"}),
    ));
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "status": "completed"}),
    ));
    assert_eq!(st.entries.len(), 1);
    assert_eq!(st.entries[0].kind, EntryType::Tool);
    assert_eq!(st.entries[0].rest["status"], "completed");
    assert_eq!(st.entries[0].rest["title"], "Read x");
    assert_eq!(st.entries[0].rest["id"], "t1");
}

/// A rule's yes is on the line of its step, by the id of the call, and not a line of its own.
#[test]
fn a_rules_yes_is_on_the_line_of_its_step() {
    let mut st = State::new();
    for (id, kind) in [("t1", "execute"), ("t2", "read"), ("t3", "execute")] {
        st.apply(&upd(json!({"sessionUpdate": "tool_call", "toolCallId": id,
            "title": id, "kind": kind, "status": "completed"})));
    }
    let named = ["cargo test".to_owned(), "git status".to_owned()];
    st.note_ruled(Some(&json!({"toolCallId": "t1"})), &[], &named);
    st.note_ruled(Some(&json!({"toolCallId": "t2"})), &[], &named);
    assert_eq!(st.entries[0].rest["ruled"], json!(named));
    assert!(!st.entries[1].rest.contains_key("ruled"));
    assert!(!st.entries[2].rest.contains_key("ruled"));
    let mut folder = super::blocks::Folder::default();
    folder.append(&st.entries, &super::blocks::Meta::default());
    let answers = folder
        .blocks
        .iter()
        .filter(|b| matches!(b, super::blocks::Block::Answered { .. }))
        .count();
    // the read is one line with other reads: its answer keeps a line
    assert_eq!(answers, 1);
}

/// The conversation says how long a step took, also when it is read from its file.
#[test]
fn an_entry_says_how_long_its_step_took() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Run x", "kind": "execute"}),
    ));
    let start = st.cur.as_ref().unwrap().start;
    st.step_close(start + 2.04, None);
    assert_eq!(st.entries[0].rest["secs"], json!(2.0));
}
/// ACP leaves out a new call's `pending` status (its default): the entry says it all the same.
#[test]
fn a_tool_call_sent_without_a_status_is_pending() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Run x", "kind": "execute"}),
    ));
    assert_eq!(st.entries[0].rest["status"], "pending");
}

/// F6: a tool call that completes after its entry reached the transcript file is written again, so the file says
/// completed (a later line for an index replaces the earlier one).
#[test]
fn a_tool_call_completed_after_a_flush_is_flushed_again() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Bash sleep", "kind": "execute", "status": "pending"}),
    ));
    let first = st.take_flush();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].1.rest["status"], "pending");
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "status": "completed"}),
    ));
    let again = st.take_flush();
    assert_eq!(
        again
            .iter()
            .map(|(n, e)| (*n, e.rest["status"].clone()))
            .collect::<Vec<_>>(),
        [(0, json!("completed"))],
        "the changed entry is written again"
    );
    assert!(st.take_flush().is_empty(), "nothing changed since");
}

/// F6: a tool call still pending or running when its process is gone is orphaned, not running forever.
#[test]
fn a_running_tool_call_of_a_gone_process_is_orphaned() {
    let mut st = State::new();
    for (id, status) in [
        ("t1", "pending"),
        ("t2", "in_progress"),
        ("t3", "completed"),
    ] {
        st.apply(&upd(json!({"sessionUpdate": "tool_call", "toolCallId": id,
                "title": id, "kind": "execute", "status": status})));
    }
    st.take_flush();
    assert_eq!(st.orphan_running("hub-restarted"), [0, 1]);
    assert_eq!(st.entries[0].rest["status"], "orphaned");
    assert_eq!(st.entries[1].rest["status"], "orphaned");
    assert_eq!(st.entries[2].rest["status"], "completed");
    assert_eq!(
        st.take_flush().iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        [0, 1],
        "the orphaned entries are written again"
    );
}

#[test]
fn a_tool_entry_names_its_step() {
    // the panel reads a step's time and cost through the entry's `step` (the step table's seq: the session's
    // next, as `steps_begun` counts)
    let mut st = State::new();
    st.step_begin(StepClass::Think, None);
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Read x", "kind": "read", "status": "pending"}),
    ));
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t2",
            "title": "Read y", "kind": "read", "status": "pending"}),
    ));
    assert_eq!(st.entries[0].rest["step"], json!(2));
    assert_eq!(st.entries[1].rest["step"], json!(3));
}

/// A call the user refused (or the hub) is finished: no tool step after the wait, the agent's time after the
/// refusal is thinking.  An allowed one goes on in its tool step.
#[test]
fn a_refused_call_ends_its_step_and_an_allowed_one_goes_on() {
    let classes =
        |st: &State| -> Vec<StepClass> { st.closed.iter().map(|c| c.open.class).collect() };
    let mut st = State::new();
    st.step_begin(StepClass::Think, None);
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Edit x", "kind": "edit", "status": "pending"}),
    ));
    st.wait_begin();
    st.wait_end();
    assert!(st.call_refused("t1"));
    assert!(!st.call_refused("t1"), "once");
    // the agent's text after the refusal
    st.apply(&upd(
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "refused"}}),
        ));
    st.step_close(now(), None);
    assert_eq!(
        classes(&st),
        [
            StepClass::Think,
            StepClass::Tool,
            StepClass::UserWait,
            StepClass::Think
        ],
        "the refused call's step ended at the refusal, with no row for the moment the wait gave it back"
    );
    // allowed: the stashed step comes back and runs on, as before
    let mut st = State::new();
    st.step_begin(StepClass::Think, None);
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Edit x", "kind": "edit", "status": "pending"}),
    ));
    st.wait_begin();
    st.wait_end();
    assert_eq!(
        st.cur.as_ref().and_then(|c| c.tool_id.as_deref()),
        Some("t1")
    );
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"}),
    ));
    st.step_close(now(), None);
    assert_eq!(
        classes(&st),
        [
            StepClass::Think,
            StepClass::Tool,
            StepClass::UserWait,
            StepClass::Tool,
            StepClass::Think
        ]
    );
}

#[test]
fn a_turn_is_think_tool_think_and_a_wait_is_split_out() {
    let mut st = State::new();
    st.step_begin(StepClass::Think, None);
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Read x", "kind": "read", "status": "pending"}),
    ));
    st.wait_begin();
    st.wait_end();
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "status": "completed"}),
    ));
    st.step_close(
        now(),
        Some(TurnUse {
            tokens_out: 7,
            ..TurnUse::default()
        }),
    );
    let got: Vec<(StepClass, Option<&str>)> = st
        .closed
        .iter()
        .map(|c| (c.open.class, c.open.tool.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            (StepClass::Think, None),
            (StepClass::Tool, Some("Read x")),
            (StepClass::UserWait, None),
            (StepClass::Tool, Some("Read x")),
            (StepClass::Think, None),
        ]
    );
    assert_eq!(st.closed.last().unwrap().tokens_out, 7);
    assert_eq!(st.closed[1].open.tool_kind.as_deref(), Some("read"));
}

/// A step's row carries the machine its session's process runs on: the hub's own to start with, and what
/// `set_machine` says after.
#[test]
fn a_steps_row_carries_the_sessions_machine() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let writer = crate::coord::Writer {
            db: coord_db(dir.path().join("work.db")).await,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let (bus, _seen) = tokio::sync::broadcast::channel(4);
        let machine = Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string()));
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: PathBuf::new(),
            acp: None,
            machine: machine.clone(),
            history: None,
        };
        let sink = StepSink {
            writer,
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        let closed = ClosedStep {
            open: OpenStep {
                class: StepClass::Think,
                start: 1.0,
                tool: None,
                tool_kind: None,
                tool_id: None,
                message_id: None,
                key: 0,
                mcp: false,
                parent_tool: None,
            },
            end: 2.0,
            turn_id: None,
            tokens_in: 0,
            tokens_out: 0,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            detail: None,
            command: None,
            context: None,
            before: None,
            mark: None,
            call_end: None,
            diffs: Vec::new(),
            earlier: Vec::new(),
            cell: None,
        };
        let (row, _, _) = step_row(&closed, &sink, &ctx);
        assert_eq!(row.machine.as_deref(), Some("local"));
        assert_eq!(row.slots, None, "nothing queues a session for a machine");
        *lock(&machine) = "desktop".into();
        let (row, _, _) = step_row(&closed, &sink, &ctx);
        assert_eq!(row.machine.as_deref(), Some("desktop"));
    })
}

/// The calls whose operations a session's claim task ends.
#[derive(Clone, Default)]
struct Ends(Arc<Mutex<Vec<String>>>);

impl crate::history::Operations for Ends {
    fn begin<'a>(&'a self, _: crate::history::CallStart) -> hattr::host::Boxed<'a, ()> {
        Box::pin(async {})
    }
    fn end<'a>(&'a self, call: crate::history::CallEnd) -> hattr::host::Boxed<'a, ()> {
        Box::pin(async move { saman::lock(&self.0).push(call.call) })
    }
    fn note<'a>(
        &'a self,
        _: &'a dyn crate::host::Host,
        _: &'a str,
    ) -> hattr::host::Boxed<'a, Option<(Vec<u64>, String)>> {
        Box::pin(async { None })
    }
    fn sent<'a>(&'a self, _: &'a str, _: Vec<u64>) -> hattr::host::Boxed<'a, ()> {
        Box::pin(async {})
    }
}

impl crate::history::EditHistory for Ends {
    fn of_tree(
        &self,
        _: &saman::Blocking,
        _: &std::path::Path,
    ) -> Option<Arc<dyn crate::history::TreeHistory>> {
        None
    }
    fn operations(&self) -> Option<Arc<dyn crate::history::Operations>> {
        Some(Arc::new(self.clone()))
    }
}

/// A call that began as a write and ends as a read still ends its operation, and one whose step never closes is ended
/// with the claim task: an operation left open stops the record of its checkout.
#[test]
fn an_operation_ends_by_the_call_that_began_it() {
    saman::block_on_current(async move {
        let ends = Ends::default();
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: PathBuf::new(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: Some(Arc::new(ends.clone())),
        };
        saman::lock(&ctx.flow.begun).extend(["c1".to_string(), "c2".to_string()]);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (claimed, mut rows) = tokio::sync::mpsc::unbounded_channel();
        let sent = tx.send(ClosedStep {
            open: OpenStep {
                class: StepClass::Tool,
                start: 10.0,
                tool: Some("Run".into()),
                tool_kind: Some("read".into()),
                tool_id: Some("c1".into()),
                message_id: None,
                key: 0,
                mcp: false,
                parent_tool: None,
            },
            end: 11.0,
            turn_id: None,
            tokens_in: 0,
            tokens_out: 0,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            detail: None,
            command: None,
            context: None,
            before: None,
            mark: None,
            call_end: None,
            diffs: Vec::new(),
            earlier: Vec::new(),
            cell: None,
        });
        assert!(sent.is_ok());
        let mut run = std::pin::pin!(claim_steps(rx, claimed, ctx, None));
        tokio::select! {
            () = &mut run => panic!("the claim task ended with its channel open"),
            row = rows.recv() => assert!(row.is_some()),
        }
        // the step's own end ended its call, while the session goes on
        assert_eq!(*saman::lock(&ends.0), ["c1"]);
        drop(tx);
        run.await;
        assert_eq!(*saman::lock(&ends.0), ["c1", "c2"]);
    })
}

#[test]
fn closed_steps_reach_the_step_table_in_order_and_are_announced() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let writer = crate::coord::Writer {
            db: coord_db(dir.path().join("work.db")).await,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let editors = Arc::new(crate::settings::agents::Editors::default());
        let (bus, mut seen) = tokio::sync::broadcast::channel(16);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: Some("task:7".into()),
            agent: "mock".into(),
            provider: None,
            cwd: PathBuf::new(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: None,
        };
        let sink = StepSink {
            writer: writer.clone(),
            editors,
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
        let open = |class, tool: Option<&str>| OpenStep {
            class,
            start: 10.0,
            tool: tool.map(str::to_string),
            tool_kind: None,
            tool_id: None,
            message_id: None,
            key: 0,
            mcp: false,
            parent_tool: None,
        };
        for (class, tool, turn) in [
            (StepClass::Think, None, None),
            (StepClass::Tool, Some("Read x"), Some("t1".to_string())),
        ] {
            tx.send(ClosedStep {
                open: open(class, tool),
                end: 11.0,
                turn_id: turn,
                tokens_in: 10,
                tokens_out: 5,
                cache_read: 0,
                cache_write: 0,
                cost: None,
                detail: None,
                command: None,
                context: None,
                before: None,
                mark: None,
                call_end: None,
                diffs: Vec::new(),
                earlier: Vec::new(),
                cell: None,
            })
            .unwrap();
        }
        let first = seen.recv().await.unwrap();
        let second = seen.recv().await.unwrap();
        assert_eq!((first.step.seq, first.step.class), (1, StepClass::Think));
        assert_eq!((second.step.seq, second.step.class), (2, StepClass::Tool));
        assert_eq!(second.step.turn_id.as_deref(), Some("t1"));
        assert_eq!(second.step.tokens_out, Some(5));
        let caller = Caller {
            class: Class::Service,
            sid: None,
            job: None,
            conn_id: 0,
        };
        let rows: Vec<(String, i64, String, Option<String>)> = writer
            .write(&caller, "agents/step", |tx| {
                let mut q = tx
                    .sql()
                    .prepare("select session, seq, class, tool from step order by seq")?;
                let it = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                Ok(it.collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            rows,
            [
                ("session:a1".to_string(), 1, "think".to_string(), None),
                (
                    "session:a1".to_string(),
                    2,
                    "tool".to_string(),
                    Some("Read x".to_string())
                ),
            ]
        );
    })
}

// test-pattern: D
/// Steps that closed while the writer was busy go to the step table in one transaction, not one each: the graph
/// writer holds a batch open for its linger after the first request, and one write per step made a long turn's
/// steps wait that long each (a 10,000-step turn took minutes to be readable).
#[test]
fn queued_steps_are_written_in_one_transaction() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let writer = crate::coord::Writer {
            db: coord_db(dir.path().join("work.db")).await,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let (bus, mut seen) = tokio::sync::broadcast::channel(64);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let flow: Arc<StepFlow> = Arc::default();
        let ctx = StepCtx {
            flow: flow.clone(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: PathBuf::new(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: None,
        };
        let sink = StepSink {
            writer: writer.clone(),
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        for i in 0..50 {
            tx.send(ClosedStep {
                open: OpenStep {
                    class: StepClass::Think,
                    start: f64::from(i),
                    tool: None,
                    tool_kind: None,
                    tool_id: None,
                    message_id: None,
                    key: 0,
                    mcp: false,
                    parent_tool: None,
                },
                end: f64::from(i) + 0.5,
                turn_id: None,
                tokens_in: 0,
                tokens_out: 0,
                cache_read: 0,
                cache_write: 0,
                cost: None,
                detail: None,
                command: None,
                context: None,
                before: None,
                mark: None,
                call_end: None,
                diffs: Vec::new(),
                earlier: Vec::new(),
                cell: None,
            })
            .unwrap();
        }
        let before = writer.signals.writes();
        crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
        let mut seqs = Vec::new();
        for _ in 0..50 {
            seqs.push(seen.recv().await.unwrap().step.seq);
        }
        assert_eq!(seqs, (1..=50).collect::<Vec<u64>>(), "every step, in order");
        assert_eq!(
            writer.signals.writes() - before,
            1,
            "the 50 queued steps are one transaction"
        );
        assert_eq!(*flow.written.borrow(), 50, "and all count as written");
    })
}

// test-pattern: D
#[test]
fn the_step_event_carries_the_unit() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let writer = crate::coord::Writer {
            db: coord_db(dir.path().join("work.db")).await,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let (bus, mut seen) = tokio::sync::broadcast::channel(16);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: Some("task:7".into()),
            agent: "mock".into(),
            provider: None,
            cwd: PathBuf::new(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: None,
        };
        let sink = StepSink {
            writer: writer.clone(),
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: None,
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
        for cost in [Some(0.15), None] {
            tx.send(ClosedStep {
                open: OpenStep {
                    class: StepClass::Think,
                    start: 10.0,
                    tool: None,
                    tool_kind: None,
                    tool_id: None,
                    message_id: None,
                    key: 0,
                    mcp: false,
                    parent_tool: None,
                },
                end: 11.0,
                turn_id: None,
                tokens_in: 1,
                tokens_out: 1,
                cache_read: 0,
                cache_write: 0,
                cost,
                detail: None,
                command: None,
                context: None,
                before: None,
                mark: None,
                call_end: None,
                diffs: Vec::new(),
                earlier: Vec::new(),
                cell: None,
            })
            .unwrap();
        }
        let priced = seen.recv().await.unwrap().step;
        let unpriced = seen.recv().await.unwrap().step;
        assert_eq!(priced.cost_unit, Some(Unit::UsdEst));
        assert_eq!(unpriced.cost_unit, None);
    })
}

// test-pattern: D
// test-pattern: D (the step boundary drives the rescan, never a real watcher's order)
// test-pattern: D (the step's row cannot be written: its store's folder is a file)
#[test]
fn an_edit_step_whose_row_is_lost_closes_its_checkpoint() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        eitri::fs::write_async(dir.path().join("not-a-folder"), "")
            .await
            .unwrap();
        let writer = crate::coord::Writer {
            db: coord_db(dir.path().join("not-a-folder/work.db")).await,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let wt = dir.path().join("wt");
        eitri::fs::create_dir_all_async(&wt).await.unwrap();
        eitri::fs::write_async(wt.join("a.txt"), "edited")
            .await
            .unwrap();
        let snap = crate::timeline::Snap::for_test(
            dir.path().join("cp"),
            Arc::new(crate::settings::Settings::new()),
        );
        let (bus, mut seen) = tokio::sync::broadcast::channel(16);
        let sink = StepSink {
            writer,
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus,
            snap: Some(snap.clone()),
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: wt.clone(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: None,
        };
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
        let cell = crate::timeline::EditCell::default();
        tx.send(ClosedStep {
            open: OpenStep {
                class: StepClass::Tool,
                start: 1.0,
                tool: Some("Edit a.txt".into()),
                tool_kind: Some("edit".into()),
                tool_id: None,
                message_id: None,
                key: 0,
                mcp: false,
                parent_tool: None,
            },
            end: 2.0,
            turn_id: None,
            tokens_in: 1,
            tokens_out: 1,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            detail: None,
            command: None,
            context: None,
            call_end: None,
            diffs: Vec::new(),
            earlier: Vec::new(),
            cell: Some(cell.clone()),
            before: None,
            mark: None,
        })
        .unwrap();
        // the step is announced though its row is lost
        seen.recv().await.unwrap();
        assert!(cell.is_done(), "the lost step's checkpoint is closed");
        // so the agent's next write takes no tree for it
        snap.before_write("a1", &wt, vec![cell]).await;
        let repo = eykt::snapshot::repo_of(&dir.path().join("cp"), &wt);
        let refs = if eitri::fs::present_async(&repo).await {
            let out = crate::proc::Command::new("git")
                .arg("--git-dir")
                .arg(&repo)
                .args(["for-each-ref", "--format=%(refname)"])
                .output_async()
                .await
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        } else {
            String::new()
        };
        assert_eq!(refs, "", "no tree is held for a step nobody keeps");
    })
}

/// The work store at FILE, with its own graph writer (the store opens on a blocking thread).
async fn coord_db(file: PathBuf) -> norn::store::CoordDb {
    crate::clock::blocking(move |b| norn::store::CoordDb::spawn(b, file))
        .await
        .unwrap()
}

#[test]
fn the_tree_after_a_step_is_of_the_place_from_before_the_turn() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let writer = crate::coord::Writer {
            db: coord_db(dir.path().join("work.db")).await,
            signals: Arc::new(crate::coord::Signals::default()),
        };
        let wt = dir.path().join("wt");
        eitri::fs::create_dir_all_async(&wt).await.unwrap();
        eitri::fs::write_async(wt.join("a.txt"), "edited")
            .await
            .unwrap();
        let settings = Arc::new(crate::settings::Settings::new());
        let sink = StepSink {
            writer,
            editors: Arc::new(crate::settings::agents::Editors::default()),
            bus: tokio::sync::broadcast::channel(16).0,
            snap: Some(crate::timeline::Snap::for_test(
                dir.path().join("cp"),
                settings,
            )),
            scopes: None,
            tools: None,
            asks: None,
            stamps: None,
            presence: None,
            traces: None,
            predict: None,
        };
        let ctx = StepCtx {
            flow: Arc::default(),
            session: "a1".into(),
            task: None,
            agent: "mock".into(),
            provider: None,
            cwd: wt.clone(),
            acp: None,
            machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
            history: None,
        };
        let flow = ctx.flow.clone();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let done = crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
        // the turn's first step carries the place; a later step of the turn does not, and its tree is of the same
        // place: a write of the agent can have landed before the writer comes to the step
        for (class, mark) in [(StepClass::Think, Some(3)), (StepClass::Tool, None)] {
            tx.send(ClosedStep {
                open: OpenStep {
                    class,
                    start: 1.0,
                    tool: (class == StepClass::Tool).then(|| "Edit a.txt".into()),
                    tool_kind: (class == StepClass::Tool).then(|| "edit".into()),
                    tool_id: None,
                    message_id: None,
                    key: 0,
                    mcp: false,
                    parent_tool: None,
                },
                end: 2.0,
                turn_id: None,
                tokens_in: 1,
                tokens_out: 1,
                cache_read: 0,
                cache_write: 0,
                cost: None,
                detail: None,
                command: None,
                context: None,
                before: None,
                mark,
                call_end: None,
                diffs: Vec::new(),
                earlier: Vec::new(),
                cell: None,
            })
            .unwrap();
        }
        drop(tx);
        done.await.unwrap();
        let after = flow.starts.take(None).expect("a tree after the last step");
        assert_eq!((after.mark, after.before_run), (3, false));
    })
}

/// Three steps of a turn through the writer: a think, an edit tool call, the turn's last think (with the turn id).
async fn written_turn(dir: &Path) -> (crate::coord::Writer, Vec<norn::read::steps::Step>, PathBuf) {
    let writer = crate::coord::Writer {
        db: coord_db(dir.join("work.db")).await,
        signals: Arc::new(crate::coord::Signals::default()),
    };
    let wt = dir.join("wt");
    eitri::fs::create_dir_all_async(&wt).await.unwrap();
    eitri::fs::write_async(wt.join("a.txt"), "edited")
        .await
        .unwrap();
    eitri::fs::write_async(wt.join(".env"), "KEY=1")
        .await
        .unwrap();
    let settings = Arc::new(crate::settings::Settings::new());
    let sink = StepSink {
        writer: writer.clone(),
        editors: Arc::new(crate::settings::agents::Editors::default()),
        bus: tokio::sync::broadcast::channel(16).0,
        snap: Some(crate::timeline::Snap::for_test(dir.join("cp"), settings)),
        scopes: None,
        tools: None,
        asks: None,
        stamps: None,
        presence: None,
        traces: None,
        predict: None,
    };
    let ctx = StepCtx {
        flow: Arc::default(),
        session: "a1".into(),
        task: Some("task:7".into()),
        agent: "mock".into(),
        provider: None,
        cwd: wt.clone(),
        acp: None,
        machine: Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string())),
        history: None,
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let done = crate::clock::spawn_untracked(module_path!(), write_steps(rx, sink, ctx, None));
    let open = |class, kind: Option<&str>, start| OpenStep {
        class,
        start,
        tool: kind.map(|_| "Edit a.txt".to_string()),
        tool_kind: kind.map(str::to_string),
        tool_id: None,
        message_id: Some("m1".into()),
        key: 0,
        mcp: false,
        parent_tool: None,
    };
    for (o, end, turn) in [
        (open(StepClass::Think, None, 1.0), 2.0, None),
        (open(StepClass::Tool, Some("edit"), 2.0), 5.0, None),
        (open(StepClass::Think, None, 5.0), 6.0, Some("turn-1")),
    ] {
        tx.send(ClosedStep {
            open: o,
            end,
            turn_id: turn.map(str::to_string),
            tokens_in: 1,
            tokens_out: 2,
            cache_read: 0,
            cache_write: 0,
            cost: None,
            detail: None,
            command: None,
            context: None,
            before: None,
            mark: None,
            call_end: None,
            diffs: Vec::new(),
            earlier: Vec::new(),
            cell: None,
        })
        .unwrap();
    }
    drop(tx);
    done.await.unwrap();
    let steps = writer
        .db
        .read(|c| norn::read::steps::for_session(c, "session:a1", 0))
        .await
        .unwrap();
    (writer, steps, wt)
}

#[test]
fn timeline_every_step_has_its_anchors() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (_, steps, _) = written_turn(dir.path()).await;
        assert_eq!(steps.len(), 3);
        for s in &steps {
            assert_eq!(s.message_id.as_deref(), Some("m1"), "{s:?}");
            assert_eq!(s.turn_id.as_deref(), Some("turn-1"), "{s:?}");
            assert_eq!(s.log_version, Some(0), "{s:?}");
        }
        // a snapshot at the turn's first step and after the completed edit, not after the last think
        assert!(steps[0].snapshot.is_some() && steps[2].snapshot.is_none());
        let tree = steps[1].snapshot.clone().expect("the edit's snapshot");
        let repo = eykt::snapshot::repo_of(&dir.path().join("cp"), &dir.path().join("wt"));
        let out = crate::proc::Command::new("git")
            .args(["--git-dir"])
            .arg(&repo)
            .args(["ls-tree", "-r", "--name-only", &tree])
            .output_async()
            .await
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "a.txt");
    })
}

#[test]
fn a_resumed_session_s_steps_go_on_from_its_last() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (writer, steps, _) = written_turn(dir.path()).await;
        assert_eq!(last_step(&writer.db, "a1").await, steps.len() as i64);
        assert_eq!(last_step(&writer.db, "none").await, 0);
    })
}

#[test]
fn timeline_rollup_matches_steps() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let (writer, steps, _) = written_turn(dir.path()).await;
        let roll = writer
            .db
            .read(|c| norn::read::steps::rollup(c, norn::read::steps::Scope::Session, "session:a1"))
            .await
            .unwrap();
        let sum = |class: &str| -> f64 {
            steps
                .iter()
                .filter(|s| s.class.as_str() == class)
                .map(|s| s.end.unwrap() - s.start)
                .sum()
        };
        assert_eq!(roll.secs_by_class["think"], sum("think"));
        assert_eq!(roll.secs_by_class["tool"], sum("tool"));
        assert_eq!(roll.tokens.input, 3);
        assert_eq!(roll.tokens.output, 6);
    })
}

/// A provider that sends no `messageId` still has its messages and the steps that follow them tied together.
#[test]
fn a_message_without_an_id_gets_one_of_the_hubs_own() {
    let mut st = State::new();
    let chunk = |t: &str| {
        upd(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": t}}))
    };
    st.apply(&chunk("Hel"));
    st.apply(&chunk("lo"));
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Edit x", "kind": "edit", "status": "in_progress"}),
    ));
    st.apply(&chunk("again"));
    let ids: Vec<Option<&str>> = st
        .entries
        .iter()
        .map(|e| e.rest.get("messageId").and_then(Value::as_str))
        .collect();
    assert_eq!(ids[0], Some("hub-1"), "{ids:?}");
    assert_eq!(ids[1], None, "the tool entry has none");
    assert_eq!(ids[2], Some("hub-2"), "{ids:?}");
    assert_eq!(st.entries[0].rest["text"], "Hello");
    assert_eq!(st.last_mid.as_deref(), Some("hub-2"));
}

#[test]
fn timeline_permission_wait_is_user_wait() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "agent_message_chunk", "messageId": "m9",
            "content": {"type": "text", "text": "go"}}),
    ));
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Edit x", "kind": "edit", "status": "in_progress"}),
    ));
    st.wait_begin();
    st.permissions.clear();
    st.wait_end();
    st.step_close(now(), None);
    let got: Vec<(StepClass, Option<&str>)> = st
        .closed
        .iter()
        .map(|c| (c.open.class, c.open.message_id.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            (StepClass::Think, Some("m9")),
            (StepClass::Tool, Some("m9")),
            (StepClass::UserWait, Some("m9")),
            (StepClass::Tool, Some("m9")),
        ]
    );
}

#[test]
fn a_hold_cancels_when_the_tool_call_completes_and_holds_the_queue() {
    let mut st = State::new();
    // the row of a launched process (its cell's)
    let mut row = life::Row {
        life: life::Life::Live { epoch: 1 },
        ..life::Row::new()
    };
    lock(&st.core).ready();
    st.turn_step(
        &mut row,
        TurnEvent::Send {
            item: Queued::new(Out::user("go".into()), Origin::User),
            steer_mode: false,
            if_free: false,
        },
    );
    st.turn_step(
        &mut row,
        TurnEvent::PauseAfterTool {
            source: HoldSource::User,
        },
    );
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "Run", "kind": "execute", "status": "in_progress"}),
    ));
    assert!(!st.tool_ended && !st.core().paused());
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "status": "completed"}),
    ));
    assert!(std::mem::take(&mut st.tool_ended));
    let s = st.turn_step(&mut row, TurnEvent::ToolCompleted);
    assert!(s.fx.contains(&TurnEffect::CancelTurn) && st.core().paused());
    let again = st.turn_step(&mut row, TurnEvent::ToolCompleted);
    assert!(again.fx.is_empty(), "the hold cancels once");
}

#[test]
fn an_advised_commit_and_its_retries_count_toward_no_repeat() {
    // [D] design §7: the hub's advice (a code commit before the task's red) denies the call, and the agent tries
    // it again once its red is in: that commit is not the loop `repeat` watches for; another command still is
    let call = |id: &str, command: &str| {
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "Bash", "kind": "execute",
                   "status": "pending", "rawInput": {"command": command}})
    };
    let mut st = State::new();
    st.apply(&upd(call("t1", "git commit -m fix")));
    assert_eq!(st.max_repeat, 1);
    st.call_advised(&json!({"toolCallId": "t1", "title": "Bash",
                                "rawInput": {"command": "git commit -m fix"}}));
    assert_eq!(st.max_repeat, 0);
    for id in ["t2", "t3", "t4"] {
        st.apply(&upd(call(id, "git commit -m fix")));
    }
    assert_eq!(st.max_repeat, 0);
    for id in ["t5", "t6"] {
        st.apply(&upd(call(id, "cargo test")));
    }
    assert_eq!(st.max_repeat, 2);
}

#[test]
fn a_plan_is_replaced_not_repeated() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "plan", "entries": [{"content": "a"}]}),
    ));
    st.apply(&upd(
        json!({"sessionUpdate": "plan", "entries": [{"content": "b"}]}),
    ));
    assert_eq!(st.entries.len(), 1);
    assert_eq!(st.entries[0].rest["entries"][0]["content"], "b");
}

#[test]
fn commands_and_usage_are_state_not_entries() {
    let mut st = State::new();
    st.apply(&upd(json!({"sessionUpdate": "available_commands_update",
            "availableCommands": [{"name": "compact"}]})));
    st.apply(&upd(
        json!({"sessionUpdate": "usage_update", "used": 10, "size": 100}),
    ));
    assert!(st.entries.is_empty());
    assert_eq!(st.commands.len(), 1);
    assert_eq!(st.usage.as_ref().unwrap().used, Some(10.0));
    assert_eq!(st.core().status(), SessionStatus::Starting);
}

/// [D] An agent that sends every field of ACP v1 (Antigravity CLI is built to show them all) loses none: its thinking is
/// a `thought` entry; a tool call keeps its raw output and its own `_meta` beside the input and the locations; its
/// title is `info`; a mode or option change is the connection's (no entry); and an update kind this code does not
/// know shows as a notice with its text, never nothing.
#[test]
fn every_field_an_agent_sends_has_a_place() {
    let mut st = State::new();
    st.apply(&upd(
        json!({"sessionUpdate": "agent_thought_chunk", "messageId": "m1",
        "content": {"type": "text", "text": "hmm"}}),
    ));
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Run ls",
        "kind": "execute", "status": "pending", "rawInput": {"command": "ls"},
        "locations": [{"path": "a.rs", "line": 3}],
        "_meta": {"agy": {"id": 7}, "claudeCode": {"toolName": "Bash"}}}),
    ));
    st.apply(&upd(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
        "status": "completed", "rawOutput": {"stdout": "a.rs\n", "exit": 0}}),
    ));
    let tool = st
        .entries
        .iter()
        .find(|e| e.kind == EntryType::Tool)
        .unwrap();
    assert_eq!(
        tool.rest["rawOutput"],
        json!({"stdout": "a.rs\n", "exit": 0})
    );
    assert_eq!(tool.rest["rawInput"], json!({"command": "ls"}));
    assert_eq!(tool.rest["locations"][0]["line"], 3);
    assert_eq!(tool.rest["meta"], json!({"agy": {"id": 7}}));
    assert!(
        st.entries.iter().any(|e| e.kind == EntryType::Thought),
        "{:?}",
        st.entries
    );

    st.apply(&upd(
        json!({"sessionUpdate": "session_info_update", "title": "Fix the build",
        "updatedAt": "2026-11-29T10:00:00Z", "_meta": {"k": 1}}),
    ));
    assert_eq!(st.info["title"], "Fix the build");
    assert_eq!(st.info["updatedAt"], "2026-11-29T10:00:00Z");
    assert_eq!(st.info["_meta"], json!({"k": 1}));
    // a null title clears the title and keeps the rest; an absent one changes nothing
    st.apply(&upd(
        json!({"sessionUpdate": "session_info_update", "title": null}),
    ));
    assert!(st.info.get("title").is_none(), "{:?}", st.info);
    assert_eq!(st.info["updatedAt"], "2026-11-29T10:00:00Z");

    let before = st.entries.len();
    st.apply(&upd(
        json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}),
    ));
    st.apply(&upd(
        json!({"sessionUpdate": "config_option_update", "configOptions": []}),
    ));
    assert_eq!(
        st.entries.len(),
        before,
        "a mode or option change is no entry"
    );

    st.apply(&upd(
        json!({"sessionUpdate": "a_kind_of_the_future", "x": 1}),
    ));
    let note = st.entries.last().unwrap();
    assert_eq!(note.kind, EntryType::Notice);
    let text = note.rest["text"].as_str().unwrap();
    assert!(
        text.contains("a_kind_of_the_future") && text.contains("\"x\":1"),
        "{text}"
    );
    st.unrecognised("session/elicitation", &json!({"question": "which?"}));
    let note = st.entries.last().unwrap();
    assert_eq!(note.kind, EntryType::Notice);
    let text = note.rest["text"].as_str().unwrap();
    assert!(
        text.contains("session/elicitation") && text.contains("which?"),
        "{text}"
    );
}

/// [D] Only a chat in a project goes to the pair door: a worker's or a manager's `fs/write_text_file` keeps the
/// session fence and its inline write, as do a chat in its scratch folder and a brainstorm.
#[test]
fn a_workers_fs_write_keeps_the_fence() {
    for role in [Role::Worker, Role::Manager] {
        assert!(!is_project_chat(role, false, false), "{role:?}");
    }
    assert!(!is_project_chat(Role::Chat, false, true), "a scratch chat");
    assert!(!is_project_chat(Role::Chat, true, false), "a brainstorm");
    assert!(is_project_chat(Role::Chat, false, false));
    // the fence still writes a worker's own worktree inline
    let dir = tempfile::tempdir().unwrap();
    let f = Fence {
        cwd: dir.path().to_path_buf(),
        document: None,
        read_only: false,
        held: false,
    };
    saman::entry(|b| {
        assert!(
            f.check(b, &dir.path().join("a.rs").to_string_lossy(), true)
                .is_ok()
        );
    })
    .unwrap();
}

#[test]
fn the_fence_keeps_files_inside_the_directory() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("work");
        eitri::fs::create_dir(b, &cwd).unwrap();
        eitri::fs::write(b, dir.path().join("secret"), "x").unwrap();
        eitri::fs::symlink(b, dir.path().join("secret"), cwd.join("link")).unwrap();
        let f = Fence {
            cwd: cwd.clone(),
            document: None,
            read_only: false,
            held: false,
        };
        let s = |p: &Path| p.to_string_lossy().into_owned();
        assert!(f.check(b, &s(&cwd.join("a.txt")), true).is_ok());
        assert!(f.check(b, &s(&cwd.join("sub/new.txt")), true).is_ok());
        assert!(f.check(b, &s(&dir.path().join("secret")), false).is_err());
        assert!(f.check(b, &s(&cwd.join("../secret")), false).is_err());
        assert!(f.check(b, &s(&cwd.join("link")), false).is_err());
        assert!(f.check(b, "relative.txt", false).is_err());
        // while the user holds the wheel nothing is written; reads stay
        let held = Fence {
            cwd: cwd.clone(),
            document: None,
            read_only: false,
            held: true,
        };
        let refused = held.check(b, &s(&cwd.join("a.txt")), true).unwrap_err();
        assert!(refused.contains(wheel::HELD), "{refused}");
        assert!(held.check(b, &s(&cwd.join("a.txt")), false).is_ok());
    })
    .unwrap();
}

#[test]
fn a_brainstorm_writes_only_its_document() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("design.md");
    let f = Fence {
        cwd: dir.path().to_path_buf(),
        document: Some(doc.clone()),
        read_only: true,
        held: false,
    };
    saman::entry(|b| {
        assert!(f.check(b, &doc.to_string_lossy(), true).is_ok());
        assert!(
            f.check(b, &dir.path().join("src.rs").to_string_lossy(), true)
                .is_err()
        );
        // the project stays readable
        assert!(
            f.check(b, &dir.path().join("src.rs").to_string_lossy(), false)
                .is_ok()
        );
    })
    .unwrap();
}

#[test]
fn a_chat_in_a_project_reads_it_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fence {
        cwd: dir.path().to_path_buf(),
        document: None,
        read_only: true,
        held: false,
    };
    let src = dir.path().join("src.rs");
    saman::entry(|b| {
        assert!(f.check(b, &src.to_string_lossy(), false).is_ok());
        let refused = f.check(b, &src.to_string_lossy(), true).unwrap_err();
        assert!(refused.contains("writes nothing"), "{refused}");
    })
    .unwrap();
}

/// The editor's agents panel and review start a session with a profile and a project cwd and nothing else: that
/// is a chat, and it goes to the project chat's launch, never to `launch::spawn` (which refuses a chat).
#[test]
fn a_start_with_a_project_and_no_task_is_a_project_chat() {
    use launch::Kind;
    let (project, scratch) = (Path::new("/p/proj"), Path::new("/t/scratch/S1"));
    let role = start_role(None, false);
    assert_eq!(role, Role::Chat);
    assert_eq!(launch::kind(role, project, scratch), Kind::Chat);
    assert_eq!(launch::kind(role, scratch, scratch), Kind::Plain);
    let worker = start_role(None, true);
    assert_eq!(worker, Role::Worker);
    assert_eq!(launch::kind(worker, project, scratch), Kind::Worktree);
    assert_eq!(
        launch::kind(start_role(Some(Role::Chat), true), project, scratch),
        Kind::Chat
    );
}

/// An agent under bwrap sees neither the data dir nor the hub's own folder, so its MCP bridge is the copy of this
/// program that bwrap binds for the inner helper. The other sandboxes mount nothing: the program has its host path there.
#[test]
fn an_agent_under_bwrap_starts_its_bridge_by_the_helpers_path() {
    use gleipnir::Target;
    let host = PathBuf::from("/data/bin/drgnx");
    assert_eq!(
        bridge_program(Some(Target::LinuxBwrap), host.clone()),
        Path::new(gleipnir::HELPER_INSIDE)
    );
    for sandbox in [None, Some(Target::LinuxReduced), Some(Target::Macos)] {
        assert_eq!(bridge_program(sandbox, host.clone()), host, "{sandbox:?}");
    }
}

/// A chat in a project starts under the shipped presets (`chat.project-read` asks) and is refused, naming the row,
/// when your matrix says never for it; the row does not apply to a plain chat or a worker.
#[test]
fn a_project_chat_is_refused_when_chat_project_read_is_never() {
    use launch::Kind;
    use norn::matrix::{Cell, Column, Matrix, Preset, Verdict, effective, preset};
    let who = Who {
        role: Some(Role::Chat),
        agent: Some("claude".into()),
        provider: None,
    };
    for p in [Preset::Cautious, Preset::Balanced, Preset::Autonomous] {
        let eff = effective(&[&preset(p)], &who);
        assert!(project_read_allowed(Kind::Chat, &eff).is_ok(), "{p:?}");
    }
    let mut mine = Matrix::default();
    let never = Cell {
        verdict: Verdict::Never,
        limit: None,
    };
    // your matrix's chat column, over the preset's
    mine.set(Action::ChatProjectRead, Column::Role(Role::Chat), never);
    let eff = effective(&[&preset(Preset::Balanced), &mine], &who);
    let refused = project_read_allowed(Kind::Chat, &eff).unwrap_err();
    assert!(
        refused.message.contains("chat.project-read is never")
            && refused.message.contains("start it without a project"),
        "{}",
        refused.message
    );
    assert!(project_read_allowed(Kind::Plain, &eff).is_ok());
    assert!(project_read_allowed(Kind::Worktree, &eff).is_ok());
}

#[test]
fn a_rejection_prefers_reject_once() {
    let o = |a: &str, b: &str| (a.to_string(), b.to_string());
    let opts = [
        o("a", "allow_once"),
        o("ra", "reject_always"),
        o("r", "reject_once"),
    ];
    assert_eq!(pick_reject(&opts).as_deref(), Some("r"));
    assert_eq!(pick_reject(&opts[..2]).as_deref(), Some("ra"));
    assert_eq!(pick_reject(&opts[..1]), None);
}

/// Doc B §1.1: a gateway Codex session signs in at the relay's port inside the sandbox (`127.0.0.1:GATEWAY_PORT/v1`),
/// whatever the plan's environment says; unsandboxed, at the gateway's own URL (the last `ANTHROPIC_BASE_URL`, its
/// trailing `/` dropped) with `/v1`. Either way its own token is the `Authorization`, and `drgnx` the provider's name.
#[test]
fn the_gateway_sign_in_url_is_the_relay_inside_the_sandbox() {
    let env = vec![
        (
            "ANTHROPIC_BASE_URL".to_string(),
            "http://127.0.0.1:1/".to_string(),
        ),
        (
            "ANTHROPIC_BASE_URL".to_string(),
            "http://127.0.0.1:4242/".to_string(),
        ),
    ];
    let meta = |relayed: bool, env: &[(String, String)]| signin_meta(relayed, env, "tok-1");
    let at = |m: Option<Value>| m.map(|m| m["gateway"]["baseUrl"].clone());
    assert_eq!(
        at(meta(true, &env)),
        Some(json!(format!(
            "http://127.0.0.1:{}/v1",
            dromi::GATEWAY_PORT
        )))
    );
    assert_eq!(at(meta(true, &[])), at(meta(true, &env)));
    assert_eq!(
        at(meta(false, &env)),
        Some(json!("http://127.0.0.1:4242/v1"))
    );
    // unsandboxed with no gateway URL: no sign-in to give
    assert_eq!(meta(false, &[]), None);
    let m = meta(true, &env).unwrap();
    assert_eq!(
        m["gateway"]["headers"],
        json!({"Authorization": "Bearer tok-1"})
    );
    assert_eq!(m["gateway"]["providerName"], json!("drgnx"));
}

/// Doc B §1.1: a codex-acp that offers no `gateway` method cannot sign a gateway Codex session in; the refusal names
/// the agent and its version, so a wrong pin is plain. One that offers it (among others) is not refused.
#[test]
fn a_codex_acp_without_the_gateway_method_is_refused_by_version() {
    let none = json!([{"id": "chatgpt", "name": "ChatGPT"}, {"id": "apikey", "name": "API key"}]);
    let why = gateway_offer_refusal(Some("codex-acp"), Some("2.12.0"), &none)
        .expect("no gateway method: refused");
    assert!(why.contains("codex-acp 2.12.0"), "{why}");
    assert!(why.contains("gateway"), "{why}");
    let why = gateway_offer_refusal(None, None, &json!(null)).expect("no methods at all: refused");
    assert!(why.contains("(no version)"), "{why}");
    let offered =
        json!([{"id": "chatgpt", "name": "ChatGPT"}, {"id": "gateway", "name": "Gateway"}]);
    assert_eq!(
        gateway_offer_refusal(Some("codex-acp"), Some("2.13.0"), &offered),
        None
    );
}
