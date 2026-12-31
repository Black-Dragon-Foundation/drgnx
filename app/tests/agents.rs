//! The Agents panel on the real hub link (`drgnx::agents`): what the user sees of the hub's rows, and what the hub is
//! asked for when they press a key or a button. test-pattern: real socket (the stub hub of `erindi::stub`); the rows are
//! fixed by the test and its bus changes pushed as the hub would.

use std::future::Future;
use std::task::Poll;
use std::time::Duration;

use drgnx::frame::App;
use lykill::{KeyCode, KeyEvent, Named};
use serde_json::{Value, json};
use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ShellEvent};

use crate::common;
use crate::explorer::{Wire, app_at, listing, pool, until, woken};

pub(crate) const WIDE: (i32, i32) = (1440, 900);
/// Longer than a new card waits before a key answers it.
const RIPE: Duration = Duration::from_millis(350);
const NARROW: (i32, i32) = (640, 900);

/// The row of the agent ID, whose name is NAME, with the fields of MORE.
pub(crate) fn agent(id: &str, name: &str, more: &Value) -> Value {
    let mut row = json!({
        "id": id, "name": name, "sign": "C", "number": 1, "folder": "/srv/aurora",
        "life": {"state": "live"}, "holds": [], "turn": 1, "working": true, "since": 1_700_000_000.0,
        "files": 0, "requests": [], "queue": [], "outside": false, "needs_you": false,
    });
    let fields = row.as_object_mut().expect("a row");
    fields.extend(more.as_object().expect("its fields").clone());
    row
}

/// An agent that asks the questions with these ids.
pub(crate) fn asks(id: &str, name: &str, questions: &[u64]) -> Value {
    let questions: Vec<Value> = questions
        .iter()
        .map(|q| {
            json!({"id": q, "title": format!("step {q}"), "kind": "execute", "options": [
                {"id": "yes", "name": "Yes", "kind": "allow_once"},
                {"id": "no", "name": "No", "kind": "reject_once"},
            ]})
        })
        .collect();
    agent(id, name, &json!({"needs_you": true, "requests": questions}))
}

pub(crate) fn out_of_budget(id: &str, name: &str) -> Value {
    let limit = json!({
        "card": 7, "scope": {"task": "bl-1"}, "unit": "usd", "limit": 5.0, "spent": 5.02,
    });
    let hold = json!({"hold": "budget", "pausing": false, "limits": [limit]});
    agent(
        id,
        name,
        &json!({"working": false, "needs_you": true, "holds": [hold]}),
    )
}

/// An app over the stub hub, with one project open. The fields drop in this order: the app before its link's pool.
pub(crate) struct Bench<'b> {
    pub b: &'b saman::Blocking,
    pub app: App,
    pub stub: Wire,
    pub rt: saman::Executor,
    pub dir: tempfile::TempDir,
    version: u64,
    pub windows: Vec<u64>,
}

/// The conversation with BLOCKS, as `agents/talk/open` and `agents/talk/page` answer it. EARLIER: there are more before
/// them.
pub(crate) fn talk(blocks: &[Value], earlier: bool, later: bool) -> Value {
    json!({"source": {"from": "live"}, "epoch": 1, "seq": 0, "blocks": blocks,
        "earlier": earlier, "later": later, "tail": {"requests": [], "queue": []}})
}

impl<'b> Bench<'b> {
    /// A project with the agents ROWS, in a window of SIZE.
    pub fn start(b: &'b saman::Blocking, size: (i32, i32), rows: &[Value]) -> Bench<'b> {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let stub = Wire::start(&rt);
        stub.answer("explorer/list", listing(&["a.rs"]));
        stub.answer("agents/talk/open", talk(&[], false, false));
        stub.answer("agents/get", json!({"seq": 1, "session": {"id": "a"}}));
        let root = dir.path().join("proj");
        eitri::fs::create_dir_all(b, &root).unwrap();
        let root = eitri::fs::canonicalize(b, root).unwrap();
        let mut app = app_at(b, &rt, dir.path(), stub.socket());
        common::configure(&mut app, 1, size);
        common::draw(&mut app, b, 1);
        let mut bench = Bench {
            b,
            app,
            stub,
            rt,
            dir,
            version: 0,
            windows: vec![1],
        };
        bench.answers(rows, &[]);
        bench.app.open_now(b, &root).unwrap();
        bench
    }

    /// APP, which started again over STUB.
    pub fn over(
        b: &'b saman::Blocking,
        app: App,
        stub: Wire,
        rt: saman::Executor,
        dir: tempfile::TempDir,
    ) -> Bench<'b> {
        Bench {
            b,
            app,
            stub,
            rt,
            dir,
            version: 1,
            windows: vec![1],
        }
    }

    /// The next answers of the hub have ROWS, and the agents OTHERS of other projects.
    pub fn answers(&mut self, rows: &[Value], others: &[Value]) {
        self.version += 1;
        self.stub.answer(
            "agents/rows",
            json!({"instance": "i1", "version": self.version, "project": "7", "rows": rows, "others": others}),
        );
    }

    /// The bus says that the agents IDS changed.
    pub fn event(&self, ids: &[&str]) {
        self.stub.push(&json!({"event": "bus/change", "data": {
            "store": "agents", "instance_id": "i1", "version": self.version,
            "delta": {"kind": "agents", "ids": ids}}}));
    }

    /// The hub has ROWS now, and its bus says that all of them changed.
    pub fn becomes(&mut self, rows: &[Value]) {
        self.answers(rows, &[]);
        let ids: Vec<&str> = rows.iter().filter_map(|r| r["id"].as_str()).collect();
        self.event(&ids);
    }

    /// The agent ID is gone from the hub, which has ROWS now.
    pub fn goes(&mut self, id: &str, rows: &[Value]) {
        self.answers(rows, &[]);
        self.event(&[id]);
    }

    pub fn turn(&mut self) {
        for os in self.windows.clone() {
            common::turn(&mut self.app, self.b, os);
        }
    }

    /// Takes what the link tells until WANT is so.
    pub fn until(&mut self, what: &str, want: impl Fn(&mut App) -> bool) {
        let bound = stund::Instant::now() + Duration::from_secs(10);
        loop {
            self.turn();
            if want(&mut self.app) {
                return;
            }
            let left = bound.saturating_duration_since(stund::Instant::now());
            let app = &self.app;
            let told = self
                .rt
                .block_on(async { stund::timeout(left, woken(app)).await });
            assert!(
                told.is_ok(),
                "never {what}: {:?} in {} with {:?}",
                words(&self.app, 1),
                self.app.window_text(1),
                notices(&mut self.app)
            );
            self.app.poll_hub(self.b).expect("what the link told");
        }
    }

    /// Takes what the link tells until the panel of window 1 says WANT.
    pub fn says(&mut self, want: &str) {
        self.until(want, |app| says(app, 1, want));
    }

    pub fn asked(&mut self, method: &str) -> Value {
        self.rt.block_on(until(&mut self.stub, method))
    }

    /// The next request of METHOD, which the app sends only after it took what the link tells.
    pub fn asked_later(&mut self, method: &str) -> Value {
        let bound = stund::Instant::now() + Duration::from_secs(10);
        while self.stub.waiting(method) == 0 {
            self.turn();
            let left = bound.saturating_duration_since(stund::Instant::now());
            let (app, stub) = (&self.app, &mut self.stub);
            let came = self.rt.block_on(async {
                let mut told = std::pin::pin!(woken(app));
                let mut asked = std::pin::pin!(stub.arrives());
                let either = std::future::poll_fn(|cx| {
                    if told.as_mut().poll(cx).is_ready() || asked.as_mut().poll(cx).is_ready() {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                });
                stund::timeout(left, either).await
            });
            assert!(
                came.is_ok(),
                "the hub never got {method}: {:?} in {} with {:?}",
                words(&self.app, 1),
                self.app.window_text(1),
                notices(&mut self.app)
            );
            self.app.poll_hub(self.b).expect("what the link told");
        }
        self.asked(method)
    }

    /// How many requests of METHOD the hub got that no wait took. An act that is sent now arrives after them.
    pub fn sent(&mut self, method: &str) -> usize {
        self.press(1, "agent.take-over");
        self.asked("agents/wheel/take");
        self.stub.waiting(method)
    }

    pub fn press(&mut self, os: u64, id: &str) {
        common::press(&mut self.app, self.b, os, id, None);
    }

    pub fn key(&mut self, ev: KeyEvent) {
        // a key answers a card only when it is not new
        if self.app.agents_ask_has_keys(1) {
            stund::sleep_blocking(RIPE);
        }
        common::key(&mut self.app, self.b, 1, ev);
    }

    pub fn second_window(&mut self) {
        self.app.add_window(2, (1440, 900), 120);
        common::configure(&mut self.app, 2, WIDE);
        self.windows.push(2);
        self.turn();
    }

    /// Window OS goes to another project, the folder NAME beside the one of the start; it is there when this returns.
    pub fn goes_to(&mut self, os: u64, name: &str) {
        let root = self.dir.path().join(name);
        eitri::fs::create_dir_all(self.b, &root).unwrap();
        let root = eitri::fs::canonicalize(self.b, root).unwrap();
        self.app.open_path(os, &root);
        self.until("in the other project", |app| {
            app.project_at(os).is_some_and(|p| p.root() == root)
        });
    }

    /// The secondary button goes down on what says WORDS in the panel of window 1, and up.
    pub fn secondary(&mut self, words: &str) {
        let at = place(&self.app, 1, words);
        self.right(at, true);
        self.right(at, false);
    }

    /// The pointer goes to AT in window 1, and the secondary button goes DOWN there or up.
    pub fn right(&mut self, at: (f32, f32), down: bool) {
        let ev = |state| PointerEv {
            x: f64::from(at.0),
            y: f64::from(at.1),
            button: 0x111,
            state,
        };
        let state = if down { NHSHELL_BUTTON_PRESSED } else { 0 };
        for event in [
            ShellEvent::PointerMotion(ev(0)),
            ShellEvent::Button(ev(state)),
        ] {
            self.app.step(Record::new(event, 1, 0)).unwrap();
            self.turn();
        }
    }

    /// The secondary button goes down on what says WORDS, and up on the row ROW of the menu that opened.
    pub fn drag_to_row(&mut self, words: &str, row: &str) {
        self.right(place(&self.app, 1, words), true);
        let at = self.row(row);
        self.right(at, false);
    }

    /// A place on the row WORDS of the menu of window 1.
    fn row(&self, words: &str) -> (f32, f32) {
        let boxes = self.app.menu_boxes(1);
        let row = boxes.iter().find(|x| x.text == words);
        let r = row.unwrap_or_else(|| panic!("no row {words}")).rect;
        (r.x.0 + 4.0, r.y.0 + r.h.0 / 2.0)
    }

    /// The words of the rows of the menu of window 1.
    pub fn menu(&self) -> Vec<String> {
        self.app.menu_rows(1).into_iter().map(|r| r.0).collect()
    }

    /// The user clicks the row WORDS of that menu.
    pub fn choose(&mut self, words: &str) {
        let at = self.row(words);
        common::click(&mut self.app, self.b, 1, at);
        assert_eq!(self.menu(), Vec::<String>::new());
    }

    /// The user clicks the button with three dots whose tag is TAG in window 1.
    pub fn more(&mut self, tag: &str) {
        let r = self.app.place_of(1, tag);
        let r = r.unwrap_or_else(|| panic!("no button {tag}"));
        let at = (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0);
        common::click(&mut self.app, self.b, 1, at);
        self.turn();
    }

    /// The user clicks what says WORDS in the panel of window OS.
    pub fn click(&mut self, os: u64, words: &str) {
        let at = place(&self.app, os, words);
        common::click(&mut self.app, self.b, os, at);
    }
}

pub(crate) fn named(n: Named) -> KeyEvent {
    KeyEvent::plain(KeyCode::Named(n))
}

fn allow() -> KeyEvent {
    KeyEvent {
        ctrl: true,
        ..named(Named::Enter)
    }
}

fn allow_again() -> KeyEvent {
    KeyEvent {
        shift: true,
        ..allow()
    }
}

/// An agent that asks to run a command, and offers a yes for this chat too.
fn asks_with_again(id: &str) -> Value {
    let ask = json!({"id": 1, "title": "cargo test -p norn", "kind": "execute", "options": [
        {"id": "yes", "name": "Yes", "kind": "allow_once"},
        {"id": "chat", "name": "Allow in this chat", "kind": "allow_always"},
        {"id": "no", "name": "No", "kind": "reject_once"},
    ]});
    agent(id, "Claude", &json!({"needs_you": true, "requests": [ask]}))
}

/// What the hub answers to `agents/rules/card`, with BEFORE as the earlier yes.
fn rule_card(before: Option<&str>) -> Value {
    json!({
        "project": "aurora", "folder": "/srv/aurora", "command": "cargo test -p norn",
        "rules": [{"title": "cargo test", "covers": ["Can change: any test."],
            "also_runs": ["cargo test -p core"], "still_asks": ["cargo run"]}], "runs": true,
        "only_this": ["Only these words: cargo test -p norn."], "places": [], "place": 0,
        "sandbox": "The sandbox holds it: no open internet, and your files are read only.",
        "notes": [], "before": before, "seen": "s1",
    })
}

/// The card of [`asks_with_again`] with the keys.
fn at_again<'b>(b: &'b saman::Blocking, before: Option<&str>) -> Bench<'b> {
    let mut t = Bench::start(b, WIDE, &[]);
    t.stub.answer("agents/rules/card", rule_card(before));
    t.becomes(&[asks_with_again("a")]);
    t.says("Claude wants to run a command");
    t.press(1, "agent.next-needs-you");
    t.turn();
    t.asked("agents/rules/card");
    t
}

/// What the panel of window OS says, part by part.
pub(crate) fn words(app: &App, os: u64) -> Vec<String> {
    let words = app.agents_boxes(os).into_iter().map(|x| x.text);
    words.filter(|t| !t.is_empty()).collect()
}

pub(crate) fn says(app: &App, os: u64, want: &str) -> bool {
    words(app, os).iter().any(|t| t == want)
}

/// What the notices of window 1 say.
pub(crate) fn notices(app: &mut App) -> Vec<String> {
    let words = app.notice_boxes(1).into_iter().map(|x| x.text);
    words.filter(|t| !t.is_empty()).collect()
}

/// The middle of what says WORDS in the panel of window OS.
pub(crate) fn place(app: &App, os: u64, words: &str) -> (f32, f32) {
    let boxes = app.agents_boxes(os);
    let it = boxes.iter().find(|x| x.text == words);
    let r = it.unwrap_or_else(|| panic!("nothing says {words}")).rect;
    (r.x.0 + r.w.0 / 2.0, r.y.0 + r.h.0 / 2.0)
}

macro_rules! tests {
    ($($(#[$m:meta])* fn $name:ident($b:ident) $body:block)*) => {
        $(
            $(#[$m])*
            #[test]
            fn $name() {
                saman::entry(|$b: &saman::Blocking| drop($body)).unwrap();
            }
        )*
    };
}

tests! {

// Proves: what the user selected stays selected when another agent moves up, and an act is about that one.
fn a_new_order_keeps_the_selected_agent(b) {
    let a = agent("a", "Claude", &json!({"since": 10.0}));
    let c = agent("c", "Codex", &json!({"since": 20.0}));
    let mut t = Bench::start(b, WIDE, &[a.clone(), c]);
    t.says("2 running");
    t.press(1, "agent.focus");
    t.key(named(Named::Down));
    t.becomes(&[a, asks("c", "Codex", &[1])]);
    t.says("1 running \u{b7} 1 needs you");
    assert!(!says(&t.app, 1, "Codex wants to run a command"));
    t.press(1, "agent.take-over");
    assert_eq!(t.asked("agents/wheel/take")["params"]["id"], "a");
    t
}

// Proves: a question of the selected agent does not take the keys: neither from the list, nor from a field.
fn a_question_never_takes_the_keys_while_you_type(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.says("1 running");
    t.press(1, "agent.focus");
    t.turn();
    assert!(t.app.agents_have_keys(1));
    t.becomes(&[asks("a", "Claude", &[1])]);
    t.says("Claude wants to run a command");
    assert!(t.app.agents_have_keys(1) && !t.app.agents_ask_has_keys(1));
    t.key(allow());
    t.key(named(Named::Escape));
    // the palette's field
    t.key(named(Named::F(1)));
    t.becomes(&[asks("a", "Claude", &[2])]);
    t.says("step 2");
    common::type_keys(&mut t.app, b, 1, "allow");
    let typed = t.app.palette_text(1);
    assert!(typed.contains("allow"), "{typed}");
    t.key(named(Named::Escape));
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: no single key gives a rule of the project: Ctrl Enter on a closed card allows once.
fn ctrl_enter_never_gives_a_project_rule_from_a_closed_card(b) {
    let mut t = at_again(b, None);
    t.says("Allow again\u{2026}");
    t.key(allow());
    assert_eq!(t.asked("agents/permission")["params"]["option"], "yes");
    assert_eq!(t.sent("agents/rules/add"), 0);
    t
}

// Proves: the choice opens, Esc goes back and denies nothing, and the next Esc denies.
fn escape_goes_back_first(b) {
    let mut t = at_again(b, None);
    t.key(allow_again());
    t.says("Do not ask again for this");
    t.says("In this project");
    t.says("Allow in this chat");
    t.key(named(Named::Escape));
    t.says("Allow once");
    assert_eq!(t.sent("agents/permission"), 0);
    t.key(named(Named::Escape));
    assert_eq!(t.asked("agents/permission")["params"]["option"], "no");
    t
}

// Proves: with the choice open, Down chooses the project, and the yes sends the rule that the card showed.
fn the_project_is_chosen_and_then_confirmed(b) {
    let mut t = at_again(b, None);
    t.key(allow_again());
    t.says("All chats and agents of aurora, also new ones.");
    t.key(named(Named::Down));
    t.says("Can change: any test.");
    t.says("Allow in this project");
    t.key(allow());
    assert_eq!(
        t.asked("agents/rules/add")["params"],
        json!({"folder": "/srv/aurora", "command": "cargo test -p norn", "only_this": false,
            "writes": true, "seen": "s1"})
    );
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: a yes of another copy gives nothing by one key: the card says so, and the rule needs the open card.
fn another_copy_needs_the_open_card(b) {
    let mut t = at_again(b, Some("You allow this in aurora. Also in this copy?"));
    t.says("You allow this in aurora. Also in this copy?");
    t.key(allow());
    assert_eq!(t.asked("agents/permission")["params"]["option"], "yes");
    assert_eq!(t.sent("agents/rules/add"), 0);
    t
}

// Proves: a key that comes right after the card appeared gives nothing.
fn a_key_right_after_the_card_appears_gives_nothing(b) {
    let mut t = at_again(b, None);
    // another question of the same agent, so that its card is new on the screen when the keys come
    let ask = json!({"id": 2, "title": "cargo test -p skra", "kind": "execute", "options": [
        {"id": "yes", "name": "Yes", "kind": "allow_once"},
        {"id": "chat", "name": "Allow in this chat", "kind": "allow_always"},
        {"id": "no", "name": "No", "kind": "reject_once"},
    ]});
    t.becomes(&[agent(
        "a",
        "Claude",
        &json!({"needs_you": true, "requests": [ask]}),
    )]);
    t.says("cargo test -p skra");
    t.app.queue_key(1, allow());
    t.app.queue_key(1, allow_again());
    t.turn();
    assert!(!says(&t.app, 1, "Do not ask again for this"));
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: the open card with its longest words stays inside the panel, at its normal and its narrowest width.
fn the_open_card_stays_inside_the_panel(b) {
    for size in [WIDE, NARROW] {
        let long = "a_very_long_name_of_a_folder_".repeat(3);
        let mut card = rule_card(None);
        card["rules"] = json!([{"title": format!("python3 {long}/run.py"), "covers": [
            format!("Where: any folder of /srv/{long} and of its worktrees."),
            "Flags it can have: -p --workspace --lib --bins --tests --test --doc --all-targets."],
            "also_runs": [format!("python3 {long}/run.py --check")], "still_asks": ["git push"]}]);
        let mut t = Bench::start(b, size, &[]);
        t.stub.answer("agents/rules/card", card);
        t.becomes(&[asks_with_again("a")]);
        // the narrow window shows the panel only when the user goes to it
        if size == NARROW {
            t.until("the question", |app| app.window_text(1).contains("1 needs you"));
            t.press(1, "agent.next-needs-you");
        }
        t.says("Claude wants to run a command");
        t.press(1, "agent.next-needs-you");
        t.turn();
        t.asked("agents/rules/card");
        t.key(allow_again());
        t.says("All chats and agents of aurora, also new ones.");
        t.key(named(Named::Down));
        t.says("Allow in this project");
        t.turn();
        let boxes = t.app.agents_boxes(1);
        let widest = boxes.iter().max_by(|a, b| a.rect.w.0.total_cmp(&b.rect.w.0));
        let panel = widest.expect("the panel").rect;
        for it in boxes.iter().filter(|x| !x.text.is_empty()) {
            let (x, w) = (it.rect.x.0, it.rect.w.0);
            assert!(
                x >= panel.x.0 - 0.5 && x + w <= panel.x.0 + panel.w.0 + 0.5,
                "{size:?}: {:?} at {x}+{w} of {panel:?}",
                it.text
            );
        }
    }
    String::from("each width")
}

// Proves: an answer is only for the question that a frame showed before the press.
fn a_key_from_before_the_card_answers_nothing(b) {
    let quiet = agent("a", "Claude", &json!({}));
    let mut t = Bench::start(b, WIDE, &[quiet, asks("c", "Codex", &[1])]);
    t.says("Codex wants to run a command");
    // the list goes to Claude, and the card of Codex is not on the screen
    t.press(1, "agent.focus");
    t.key(named(Named::End));
    t.turn();
    assert!(!says(&t.app, 1, "Codex wants to run a command"));
    // back to it, and the answer comes before a frame shows the card
    t.app.press(1, "agent.next-needs-you", None);
    t.app.press(1, "agent.allow-once", None);
    t.app.queue_key(1, allow());
    t.turn();
    assert_eq!(t.sent("agents/permission"), 0);
    // now it is there
    t.press(1, "agent.next-needs-you");
    t.turn();
    assert!(t.app.agents_ask_has_keys(1));
    t.key(allow());
    let sent = t.asked("agents/permission");
    assert_eq!(sent["params"], json!({"id": "c", "request": 1, "option": "yes"}));
    t
}

// Proves: after an answer the next question gets no key by itself, so a second press is no answer to it.
fn a_second_esc_does_not_deny_the_next_question(b) {
    let mut t = Bench::start(b, WIDE, &[asks("a", "Claude", &[1, 2])]);
    t.says("1 of 2");
    t.press(1, "agent.next-needs-you");
    t.turn();
    t.key(named(Named::Escape));
    t.key(named(Named::Escape));
    let sent = t.asked("agents/permission");
    assert_eq!(sent["params"], json!({"id": "a", "request": 1, "option": "no"}));
    assert!(says(&t.app, 1, "step 2"), "the next one is there");
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: the presses that the desktop makes of a held key answer nothing.
fn a_held_key_answers_once(b) {
    let mut t = Bench::start(b, WIDE, &[asks("a", "Claude", &[1, 2])]);
    t.says("1 of 2");
    t.press(1, "agent.next-needs-you");
    t.turn();
    t.app.queue_key_of(1, named(Named::Escape), true);
    t.app.queue_key_of(1, allow(), true);
    t.turn();
    assert_eq!(t.sent("agents/permission"), 0);
    t.press(1, "agent.next-needs-you");
    t.turn();
    t.key(allow());
    for _ in 0..3 {
        t.app.queue_key_of(1, allow(), true);
    }
    t.turn();
    assert_eq!(t.asked("agents/permission")["params"]["request"], 1);
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: two windows show one state: an answer in one takes the card from the other at once.
fn an_answer_in_one_window_takes_the_card_from_the_other(b) {
    let mut t = Bench::start(b, WIDE, &[asks("a", "Claude", &[1])]);
    t.says("Claude wants to run a command");
    t.second_window();
    assert!(says(&t.app, 2, "Claude wants to run a command"));
    t.stub.hold("agents/permission");
    t.click(1, "Allow once");
    t.turn();
    for os in [1, 2] {
        assert!(!says(&t.app, os, "Claude wants to run a command"));
        assert!(says(&t.app, os, "Allowed once"));
    }
    t.press(2, "agent.allow-once");
    t.asked("agents/permission");
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: when another one answered first, the line says how, and no notice says that something failed.
fn the_line_of_a_question_says_who_answered(b) {
    let mut t = Bench::start(b, WIDE, &[asks("a", "Claude", &[1])]);
    t.says("Claude wants to run a command");
    t.stub.hold("agents/permission");
    t.click(1, "Allow once");
    let sent = t.asked("agents/permission");
    t.stub.push(&json!({"id": sent["id"], "error": {
        "code": "conflict", "message": "answered",
        "data": {"kind": "already-answered", "by": "rules", "what": "denied"}}}));
    t.says("Denied by the rules");
    assert_eq!(notices(&mut t.app), Vec::<String>::new());
    t
}

// Proves: a command that is longer than its card says how many lines follow; the button and the key show them, to the
// last one, and the answers stay where they are.
fn a_long_command_says_that_more_follows(b) {
    let command = "aurora migrate --to 14 --store /srv/aurora/store ".repeat(40);
    let ask = json!({"id": 1, "title": command, "kind": "execute", "options": [
        {"id": "yes", "name": "Yes", "kind": "allow_once"}]});
    let row = agent("a", "Claude", &json!({"needs_you": true, "requests": [ask]}));
    let mut t = Bench::start(b, WIDE, &[row]);
    t.says("Claude wants to run a command");
    t.turn();
    let left = |app: &App| {
        let all = words(app, 1);
        let line = all.iter().find_map(|w| w.strip_suffix(" more lines"));
        line.and_then(|n| n.parse::<usize>().ok())
    };
    let first = left(&t.app).expect("the card says that more follows");
    let answer = place(&t.app, 1, "Allow once");
    t.click(1, "Show more");
    t.turn();
    let then = left(&t.app).expect("more follows still");
    assert!(then < first, "{then} of {first}");
    assert!(t.app.agents_ask_has_keys(1));
    for _ in 0..first {
        t.key(named(Named::PageDown));
        t.turn();
    }
    assert!(says(&t.app, 1, "All lines shown"), "{:?}", left(&t.app));
    assert_eq!(place(&t.app, 1, "Allow once"), answer);
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: a card says how many values of the request it does not show; a click on the line adds them, another one hides
// them, the next question starts with them hidden, and no click answers.
fn a_card_opens_the_values_that_it_does_not_show(b) {
    let ask = |id: u64| {
        json!({"id": id, "title": format!("cargo test -p {id}"), "kind": "execute",
            "unshown": ["description: Run the tests", "timeout: 600000"],
            "outside_sandbox": [r#"permissions: {"network":true}"#],
            "options": [{"id": "yes", "name": "Yes", "kind": "allow_once"}]})
    };
    let row = |id| agent("a", "Claude", &json!({"needs_you": true, "requests": [ask(id)]}));
    let mut t = Bench::start(b, WIDE, &[row(1)]);
    let line = "2 more values";
    t.says(line);
    // what takes a protection away is there at once
    assert!(says(&t.app, 1, "It asks to run outside its sandbox"));
    assert!(says(&t.app, 1, r#"{"network":true}"#));
    assert!(!says(&t.app, 1, "Run the tests"));
    t.click(1, line);
    t.turn();
    assert!(says(&t.app, 1, "Run the tests"));
    assert!(says(&t.app, 1, "600000"));
    assert!(says(&t.app, 1, line));
    t.click(1, line);
    t.turn();
    assert!(!says(&t.app, 1, "Run the tests"));
    t.click(1, line);
    t.turn();
    t.answers(&[row(2)], &[]);
    t.event(&["a"]);
    t.says("cargo test -p 2");
    t.says(line);
    assert!(!says(&t.app, 1, "Run the tests"));
    assert_eq!(t.sent("agents/permission"), 0);
    t
}

// Proves: the agents of another project take one line, and are not in the list; the line says that there are more such
// projects.
fn agents_of_another_project_are_one_line(b) {
    let mut t = Bench::start(b, WIDE, &[]);
    let one = json!({"project": "2", "folder": "/srv/borealis", "needs_you": 1});
    let two = json!({"project": "3", "folder": "/srv/corona", "needs_you": 1});
    let row = agent("a", "Claude", &json!({}));
    t.answers(std::slice::from_ref(&row), std::slice::from_ref(&one));
    t.event(&["a"]);
    t.says("borealis: 1 needs you");
    assert!(says(&t.app, 1, "1 running"));
    assert!(says(&t.app, 1, "Show"));
    t.answers(&[row], &[one, two]);
    t.event(&["a"]);
    t.says("borealis: 1 needs you, and 1 more project");
    t
}

// Proves: two views that follow two stores of the bus over one link both get their events.
fn two_views_with_two_stores_both_get_their_events(b) {
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({}))]);
    t.says("1 running");
    t.until("the first files", |app| app.window_text(1).contains("a.rs"));
    let list = t.asked("explorer/list");
    t.stub.answer("explorer/list", listing(&["a.rs", "b.rs"]));
    t.stub.push(&json!({"event": "bus/change", "data": {
        "store": "explorer", "instance_id": "i1", "version": 1,
        "delta": {"kind": "folders", "dirs": [list["params"]["dir"]]}}}));
    t.becomes(&[asks("a", "Claude", &[1])]);
    t.until("both changes", |app| {
        app.window_text(1).contains("b.rs") && says(app, 1, "Claude wants to run a command")
    });
    t
}

// Proves: the folded dock is a strip with one button and its number, and no words that are cut.
fn a_folded_dock_has_no_cut_text(b) {
    let mut t = Bench::start(b, NARROW, &[asks("a", "Claude", &[1])]);
    let strip = |app: &mut App| -> Vec<String> {
        let boxes = app.window_boxes(1).into_iter();
        boxes
            .filter(|x| x.rect.x.0 >= 640.0 - 50.0 && x.rect.y.0 > 38.0 && x.rect.y.0 < 860.0)
            .map(|x| x.text)
            .filter(|t| !t.is_empty())
            .collect()
    };
    let all = ["Agents, 1 needs you"];
    t.until("the number", |app| strip(app) == all);
    t
}

// Proves: in a narrow window the panel is a drawer that has the keys; Esc closes it and the keys go back, and so does a
// click beside it.
fn esc_closes_the_drawer_and_gives_the_keys_back(b) {
    let mut t = Bench::start(b, NARROW, &[agent("a", "Claude", &json!({}))]);
    t.press(1, "agent.focus");
    t.until("the drawer with the keys", |app| {
        says(app, 1, "1 running") && app.agents_have_keys(1)
    });
    t.key(named(Named::Escape));
    t.turn();
    assert!(!t.app.agents_have_keys(1));
    assert_eq!(words(&t.app, 1), Vec::<String>::new());
    t.press(1, "agent.focus");
    t.turn();
    assert!(says(&t.app, 1, "1 running"));
    common::click(&mut t.app, b, 1, (100.0, 400.0));
    t.turn();
    assert_eq!(words(&t.app, 1), Vec::<String>::new());
    // and the button at its head, which stands beside the other two
    t.press(1, "agent.focus");
    t.turn();
    let (more, close) = (place(&t.app, 1, "What you can do here"), place(&t.app, 1, "Close the agents"));
    assert!(close.0 > more.0 && (close.1 - more.1).abs() < 1.0, "{more:?} {close:?}");
    t.click(1, "Close the agents");
    t.turn();
    assert!(!t.app.agents_have_keys(1));
    assert_eq!(words(&t.app, 1), Vec::<String>::new());
    t
}

// Proves: the sign of an agent has its number, in the list and in its conversation; the first one of a program has none. A
// panel in the dock has no button that closes a drawer.
fn the_sign_of_an_agent_has_its_number(b) {
    let second = agent("c", "Claude 2", &json!({"number": 2}));
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &json!({})), second]);
    t.says("2 running");
    assert!(says(&t.app, 1, "C") && says(&t.app, 1, "C2"), "{:?}", words(&t.app, 1));
    assert!(!says(&t.app, 1, "Close the agents"));
    t.click(1, "Claude 2");
    t.press(1, "agent.open");
    t.until("its conversation", |app| app.agents_reads(1));
    t.turn();
    assert!(says(&t.app, 1, "C2") && !says(&t.app, 1, "C"), "{:?}", words(&t.app, 1));
    t
}

// Proves: in the narrowest dock the head keeps the one count that matters.
fn in_the_narrowest_dock_the_heading_says_who_needs_you(b) {
    let rows = [asks("a", "Claude", &[1]), agent("c", "Codex", &json!({}))];
    let mut t = Bench::start(b, WIDE, &rows);
    t.says("1 running \u{b7} 1 needs you");
    t.app
        .intent(1, |d, w| {
            d.resize(w, smidja::Region::Right, 320, smidja::Origin::User)
        })
        .expect("the dock is as narrow as it can be");
    t.says("1 needs you");
    t
}

// Proves: nothing waits for a minute to end while no row shows its time.
fn an_idle_minute_with_no_visible_row_wakes_nothing(b) {
    let mut t = Bench::start(b, NARROW, &[asks("a", "Claude", &[1])]);
    t.until("the number", |app| {
        let mut boxes = app.window_boxes(1).into_iter();
        boxes.any(|x| x.text == "Agents, 1 needs you")
    });
    assert!(!t.app.agents_wait_for_a_minute());
    t.press(1, "agent.focus");
    t.turn();
    assert!(t.app.agents_wait_for_a_minute());
    t.key(named(Named::Escape));
    t.turn();
    assert!(!t.app.agents_wait_for_a_minute());
    t
}

// Proves: an agent that reads the window gets nothing of the panel.
fn an_agent_cannot_read_the_panel(b) {
    let mut t = Bench::start(b, WIDE, &[asks("a", "Claude", &[1])]);
    t.says("Claude wants to run a command");
    let grants = mynd::Grants::of(&["*"]);
    let (panes, _) = t.app.agent_ui("x", &grants, "ui.panes", json!({})).unwrap();
    let mut all = String::new();
    for pane in panes["panes"].as_array().unwrap() {
        let args = json!({"pane": pane["pane"]});
        let (read, _) = t.app.agent_ui("x", &grants, "ui.read", args).unwrap();
        all.push_str(read["text"].as_str().unwrap());
    }
    assert!(all.contains("Only the user can read this part"), "{all}");
    assert!(!all.contains("step 1") && !all.contains("wants to run"), "{all}");
    t
}

// Proves: the question before a raise is safe by default and says what is so; from two clicks and two windows the limit
// is raised once, as the limit that the user saw; and a raise that the hub refused can be asked again.
fn a_budget_is_raised_once_and_only_after_a_yes(b) {
    let mut t = Bench::start(b, WIDE, &[out_of_budget("a", "Claude")]);
    t.says("Raise the budget\u{2026}");
    t.second_window();
    t.press(1, "agent.raise-budget");
    t.turn();
    assert!(says(&t.app, 1, "Raise the budget?"));
    assert!(says(&t.app, 1, "The limit is 5.00 USD, and 5.02 USD is used."));
    assert!(!says(&t.app, 2, "Raise the budget?"));
    // the safe button has the keys
    t.key(named(Named::Enter));
    t.turn();
    assert!(!says(&t.app, 1, "Raise the budget?"));
    assert_eq!(t.sent("budget/raise"), 0);
    t.stub.hold("budget/raise");
    for os in [1, 2] {
        t.press(os, "agent.raise-budget");
    }
    t.turn();
    let at = place(&t.app, 1, "Raise it to 10.00 USD");
    common::click(&mut t.app, b, 1, at);
    common::click(&mut t.app, b, 1, at);
    t.press(2, "agent.raise-yes");
    let sent = t.asked("budget/raise");
    assert_eq!(
        sent["params"],
        json!({"card": 7, "seen": 5.0, "limit": 10.0, "resume": true})
    );
    assert_eq!(t.sent("budget/raise"), 0);
    assert!(!says(&t.app, 2, "Raise the budget\u{2026}"));
    t.stub.push(&json!({"id": sent["id"], "error": {
        "code": "conflict", "message": "The limit changed."}}));
    t.says("Raise the budget\u{2026}");
    assert!(!notices(&mut t.app).is_empty());
    t
}

// Proves: a chat in which something runs ends only after a yes that names it, and the safe button has the keys; a chat
// in which nothing runs ends at once.
fn the_end_of_a_chat_asks_what_it_stops(b) {
    let idle = json!({"working": false});
    let mut t = Bench::start(b, WIDE, &[agent("a", "Claude", &idle)]);
    t.until("the agent", |app| says(app, 1, "Claude"));
    let runs = json!([{
        "kind": "subagent", "id": "1", "description": "review the retry", "started_ms": 5,
        "status": "running", "can_cancel": true}]);
    let chat = |more: Value| json!({"seq": 1, "session": more});
    let busy = chat(json!({"id": "a", "background": runs}));
    t.stub.answer("agents/get", busy);
    t.press(1, "agent.end");
    t.says("Subagent: review the retry");
    t.turn();
    t.key(named(Named::Enter));
    t.turn();
    assert!(!says(&t.app, 1, "Subagent: review the retry"));
    assert_eq!(t.sent("agents/kill"), 0);
    t.press(1, "agent.end");
    // one thing runs, so the words are about one; the question names the agent, as it can lie over its row
    t.says("Stop it and end");
    assert!(says(&t.app, 1, "End the chat of Claude?"));
    assert!(says(&t.app, 1, "This is still running and will stop when the chat ends:"));
    t.click(1, "Stop it and end");
    assert_eq!(t.asked("agents/kill")["params"], json!({"id": "a"}));
    t.stub.answer("agents/get", chat(json!({"id": "a"})));
    t.press(1, "agent.end");
    // the hub gets the end only after the app took the answer
    let bound = stund::Instant::now() + Duration::from_secs(10);
    while t.stub.waiting("agents/kill") == 0 {
        let left = bound.saturating_duration_since(stund::Instant::now());
        let app = &t.app;
        let woke = t.rt.block_on(async { stund::timeout(left, woken(app)).await });
        assert!(woke.is_ok(), "the chat never ended");
        t.app.poll_hub(b).unwrap();
        t.turn();
        assert!(!says(&t.app, 1, "Stop it and end"));
    }
    t
}

// Proves: the secondary button opens the menu of the agent under it, not of the selected one, and its rows act on that
// agent.
fn the_menu_is_about_the_agent_under_the_pointer(b) {
    let ended = json!({"working": false, "life": {"state": "ended", "reason": {"why": "user-stop"}}});
    let rows = [agent("a", "Claude", &json!({})), agent("c", "Codex", &ended)];
    let mut t = Bench::start(b, WIDE, &rows);
    t.says("You ended it");
    t.secondary("You ended it");
    let rows = t.menu();
    assert!(!rows.iter().any(|r| r == "Take over"), "{rows:?}");
    assert!(rows.iter().any(|r| r == "Read the conversation"), "{rows:?}");
    t.choose("Remove from the list");
    let sent = t.asked("agents/forget");
    assert_eq!(sent["params"], json!({"session": "c"}));
    t
}

// Proves: "End" of the menu ends the agent that was clicked, and not the selected one.
fn end_from_the_menu_ends_the_clicked_agent(b) {
    // nothing runs in it, so there is no question
    let idle = json!({"working": false});
    let rows = [agent("a", "Claude", &idle), agent("c", "Codex", &idle)];
    let mut t = Bench::start(b, WIDE, &rows);
    t.until("the agents", |app| says(app, 1, "Codex"));
    t.stub.answer("agents/get", json!({"seq": 1, "session": {"id": "c"}}));
    t.secondary("Codex");
    t.choose("End\u{2026}");
    assert_eq!(t.asked("agents/get")["params"]["id"], "c");
    let bound = stund::Instant::now() + Duration::from_secs(10);
    while t.stub.waiting("agents/kill") == 0 {
        let left = bound.saturating_duration_since(stund::Instant::now());
        let app = &t.app;
        let woke = t.rt.block_on(async { stund::timeout(left, woken(app)).await });
        assert!(woke.is_ok(), "the chat never ended");
        t.app.poll_hub(b).unwrap();
        t.turn();
    }
    assert_eq!(t.asked("agents/kill")["params"], json!({"id": "c"}));
    t
}

// Proves: a menu over the drawer of a narrow window leaves the drawer open, and Esc ends the menu first.
fn a_menu_over_the_drawer_leaves_it_open(b) {
    let mut t = Bench::start(b, NARROW, &[agent("a", "Claude", &json!({}))]);
    t.press(1, "agent.focus");
    t.says("1 running");
    t.secondary("Claude");
    assert!(t.menu().iter().any(|r| r == "Take over"), "{:?}", t.menu());
    assert!(says(&t.app, 1, "1 running"));
    t.key(named(Named::Escape));
    t.turn();
    assert_eq!(t.menu(), Vec::<String>::new());
    assert!(says(&t.app, 1, "1 running") && t.app.agents_have_keys(1));
    t.key(named(Named::Escape));
    t.turn();
    assert_eq!(words(&t.app, 1), Vec::<String>::new());
    t
}

// Proves: a list that the user scrolled stays where it is when its first row goes: what he looks at does not move.
fn the_list_keeps_its_place_when_its_top_row_goes(b) {
    let rows: Vec<Value> = (0..60)
        .map(|n| {
            let since = f64::from(1_000 - n);
            agent(&format!("a{n}"), &format!("Agent {n}"), &json!({"since": since}))
        })
        .collect();
    let mut t = Bench::start(b, WIDE, &rows);
    let all = json!(100);
    t.app.settings().set_override(b, "agents.panel.group-after", all, None, "test").unwrap();
    t.says("60 running");
    t.says("Agent 3");
    let row = |app: &App, name: &str| {
        let it = app.agents_boxes(1).into_iter().find(|x| x.text == name);
        it.map(|x| x.rect.y.0)
    };
    let (at, stood) = (place(&t.app, 1, "Agent 3"), row(&t.app, "Agent 3"));
    common::wheel(&mut t.app, b, 1, at, 300.0, 0);
    t.turn();
    assert_ne!(row(&t.app, "Agent 3"), stood, "the list went down");
    let mut rows_here = t.app.agents_boxes(1).into_iter();
    let seen = rows_here.find(|x| x.text.starts_with("Agent ") && (200.0..500.0).contains(&x.rect.y.0));
    let seen = seen.expect("rows are there").text;
    let before = place(&t.app, 1, &seen);
    t.goes("a0", &rows[1..]);
    t.says("59 running");
    t.turn();
    assert_eq!(place(&t.app, 1, &seen), before, "{seen}");
    t
}

// Proves: while the hub is away the title row says no number of agents that need the user, and it is back with the hub.
fn with_the_hub_away_the_title_row_says_no_number(b) {
    let mut t = Bench::start(b, WIDE, &[asks("a", "Claude", &[1])]);
    // what the pill of the title row counts
    let number = |app: &mut App| app.intent(1, |d, _| Ok(d.attention().count)).unwrap();
    t.until("the number", |app| number(app) == 1);
    let gone = Wire::start(&t.rt);
    drop(std::mem::replace(&mut t.stub, gone));
    t.until("no number", |app| number(app) == 0);
    t.says("Hub away");
    t
}

// Proves: on another connection of the hub all rows are read again, without an event.
fn a_new_connection_reads_all_rows_again(b) {
    let mut t = Bench::start(b, WIDE, &[asks("a", "Claude", &[1])]);
    t.says("Claude wants to run a command");
    t.answers(&[agent("a", "Claude", &json!({}))], &[]);
    t.stub.drop_connection();
    t.says("1 running");
    assert!(!says(&t.app, 1, "Claude wants to run a command"));
    t
}

}
