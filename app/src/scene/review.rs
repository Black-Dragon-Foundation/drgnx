//! The `review` scenes: the review of what an agent changed and the card of an undo, each alone in its window, in a wide, a
//! half and a narrow pane. The hub's answers are made by hand; what is selected and asked comes from the views' own state.

use std::path::PathBuf;

use mot::Theme;
use runstav::methods::agent_rows::Rows;
use runstav::methods::review::{NoUndo, UndoAnswer};
use serde_json::{Value, json};
use smidja::{Region, Vis};

use super::WINDOW;
use super::agents::{NOW, agent, show};
use super::made::{MAIN, ROOT, open, ready};
use crate::frame::App;
use crate::project::Project;
use crate::review::{Choice, Want};

/// The agent whose work it is; its session has the same name.
const WHO: &str = "Claude";

const LONG: &str = "src/companion-window-header-and-footer-layout.rs";
const BRANCH: &str = "feature/companion-window-header-and-footer-layout";

/// The turn of the pictures: 14:32 of the day before, where the clock is the one of Greenwich.
pub(super) const TURN: f64 = NOW - 62_880.0;

/// The size of the window of the scene NAME.
pub(super) fn size_of(name: &str) -> (i32, i32) {
    match name.split('-').nth(2) {
        Some("narrow") => (420, 560),
        Some("half") => (620, 540),
        _ => (1_000, 740),
    }
}

/// A changed place of a file: the lines FROM (0 is the first one) say NOW and were OLD, between BEFORE and BEHIND.
fn part(from: usize, now: &[&str], old: &[&str], around: (&[&str], &[&str]), more: Value) -> Value {
    let breaks = |l: &[&str]| l.iter().map(|l| format!("{l}\n")).collect::<Vec<_>>();
    let mut all = json!({
        "now": { "start": from, "end": from + now.len() },
        "text": breaks(now), "old": breaks(old),
        "before": breaks(around.0), "behind": breaks(around.1),
        "writers": [{ "who": "agent", "session": WHO, "name": WHO }],
        "proof": "recorded", "state": { "state": "open" }, "mixed": false,
    });
    with(&mut all, more);
    all
}

/// The fields of MORE come into ALL.
fn with(all: &mut Value, more: Value) {
    if let (Some(all), Value::Object(more)) = (all.as_object_mut(), more) {
        all.extend(more);
    }
}

fn marks(which: &str) -> Value {
    json!({
        "not_certain": which == "unsure", "mixed": which == "mixed",
        "no_old_text": which == "no-old",
    })
}

fn push_part(more: Value) -> Value {
    part(
        5,
        &[
            "        if self.retry.is_over() { return; }",
            "        self.pending.push_back(reply);",
        ],
        &["        self.pending.push_back(reply);"],
        (
            &["    pub fn push(&mut self, reply: Reply) {"],
            &["    }", ""],
        ),
        more,
    )
}

fn next_part() -> Value {
    part(
        21,
        &["        self.retry.reset();"],
        &[],
        (
            &["    pub fn next(&mut self) -> Option<Reply> {"],
            &["        self.pending.pop_front()", "    }"],
        ),
        json!({}),
    )
}

fn lock_part() -> Value {
    part(
        88,
        &["version = \"2.1.0\""],
        &["version = \"1.4.2\""],
        (&["name = \"retry\""], &[""]),
        json!({
            "proof": "during", "mixed": true, "also": [31],
            "others": [{ "who": "agent", "session": "Codex", "name": "Codex" }],
        }),
    )
}

/// The same line was changed again BY somebody.
fn lease_part(by: Value) -> Value {
    part(
        7,
        &["    until: Option<Deadline>,"],
        &["    until: Instant,"],
        (&["    owner: u64,"], &["}"]),
        json!({
            "after": ["    until: Option<Instant>,\n"], "mixed": true, "also": [32],
            "writers": [{ "who": "agent", "session": WHO, "name": WHO }, by],
        }),
    )
}

/// The text that is there now looks like a password or key: nobody can take back an undo of it.
fn token_part() -> Value {
    part(
        11,
        &["    let token = given.token;"],
        &["    let token = read_token(path)?;"],
        (&["fn sign_in(given: &Given) -> Result<Link> {"], &["}"]),
        json!({ "no_take_back": true }),
    )
}

/// The text of the file PATH in the review.
fn text(path: &str, kind: &str, parts: Vec<Value>, more: Value) -> (Want, Value) {
    let mut all = json!({
        "path": path, "kind": kind, "hash": "1", "version": 1, "parts": parts,
    });
    with(&mut all, more);
    (Want::Text(WHO.to_owned(), path.to_owned()), all)
}

fn row(path: &str, kind: &str, which: &str, (plus, minus): (u32, u32), more: Value) -> Value {
    let mut all = json!({
        "path": path, "kind": kind, "marks": marks(which), "plus": plus, "minus": minus,
        "open": 1, "kept": 0, "undone": 0,
        "writers": [{ "who": "agent", "session": WHO, "name": WHO }], "hash": "1",
    });
    with(&mut all, more);
    all
}

fn reviewed(path: &str, kept: u32) -> Value {
    let undone = 1 - kept;
    row(
        path,
        "edited",
        "",
        (1, 1),
        json!({ "open": 0, "kept": kept, "undone": undone }),
    )
}

/// The review of FILES.
fn files(files: Vec<Value>) -> (Want, Value) {
    let open = files.iter().filter(|f| f["open"] != 0).count();
    let all = json!({ "version": 1, "files": files, "unreviewed": open, "keepable": open });
    (Want::Files(WHO.to_owned()), all)
}

fn six() -> Vec<Value> {
    vec![
        row("Cargo.lock", "edited", "unsure", (1, 1), json!({})),
        row("src/lease.rs", "edited", "mixed", (1, 1), json!({})),
        row(
            "src/gateway.rs",
            "edited",
            "",
            (28, 11),
            json!({ "open": 2 }),
        ),
        row("src/retry.rs", "edited", "", (14, 6), json!({})),
        row("tests/retry_test.rs", "new", "", (40, 0), json!({})),
        row("docs/old-notes.md", "deleted", "", (0, 31), json!({})),
        reviewed("README.md", 1),
        reviewed("src/main.rs", 1),
        reviewed("src/names.rs", 0),
    ]
}

/// The changes of `src/gateway.rs`.
fn gateway(parts: Vec<Value>) -> (Want, Value) {
    text("src/gateway.rs", "edited", parts, json!({}))
}

/// The hub's answers in a scene of the review, and the file that shows.
fn review(scene: &str) -> (Vec<(Want, Value)>, &'static str) {
    let both = || vec![push_part(json!({})), next_part()];
    let six = |t: (Want, Value)| vec![files(six()), t];
    let you = json!({ "who": "you" });
    let codex = json!({ "who": "agent", "session": "Codex", "name": "Codex" });
    match scene {
        "later" | "both" => {
            let part = lease_part(you);
            let t = text("src/lease.rs", "edited", vec![part], json!({}));
            (six(t), "src/lease.rs")
        }
        "other" => {
            let part = lease_part(codex);
            let t = text("src/lease.rs", "edited", vec![part], json!({}));
            (six(t), "src/lease.rs")
        }
        "certain" | "askcertain" => {
            let t = text("Cargo.lock", "edited", vec![lock_part()], json!({}));
            (six(t), "Cargo.lock")
        }
        "askforgood" => {
            let t = text("src/retry.rs", "edited", vec![token_part()], json!({}));
            (six(t), "src/retry.rs")
        }
        "undone" => {
            let undone = json!({ "state": { "state": "undone", "operation": 9 } });
            let parts = vec![push_part(undone), next_part()];
            (six(gateway(parts)), "src/gateway.rs")
        }
        "kept" => {
            let kept = json!({ "state": { "state": "kept", "keep": 8 } });
            let parts = vec![push_part(kept), next_part()];
            (six(gateway(parts)), "src/gateway.rs")
        }
        "finished" => {
            let mut all: Vec<Value> = (0..8)
                .map(|n| reviewed(&format!("src/{n}.rs"), 1))
                .collect();
            all.push(reviewed("src/names.rs", 0));
            (vec![files(all)], "")
        }
        "nothing" => (vec![files(Vec::new())], ""),
        "reads" => (Vec::new(), ""),
        // an undo for good, a file that the user deleted later, and files that changed with no step
        "more" => {
            let gone = json!({
                "open": 0, "no_undo": { "why": "deleted-later", "by": you }, "hash": null,
            });
            let rows = vec![
                row(
                    "src/retry.rs",
                    "edited",
                    "",
                    (14, 6),
                    json!({ "no_take_back": true }),
                ),
                row("src/main.rs", "edited", "", (1, 1), json!({})),
                row("docs/old-notes.md", "deleted", "", (0, 0), gone),
            ];
            let mut all = files(rows);
            all.1["unnamed"] = json!(3);
            let later = json!({ "later": { "line": 40, "by": you } });
            let t = text("src/main.rs", "edited", vec![next_part()], later);
            (vec![all, t], "src/main.rs")
        }
        "special" | "private" => {
            let name = json!({ "from": "src/router.rs", "to": "src/routes.rs" });
            let part = part(
                12,
                &["    find(path).unwrap_or(Route::Home)"],
                &["    find(path).unwrap()"],
                (&["pub fn route(path: &str) -> Route {"], &["}"]),
                json!({}),
            );
            let private = json!({ "hash": null, "no_undo": { "why": "private" }, "open": 0 });
            let rows = vec![
                row(
                    "tests/data/replies.json",
                    "edited",
                    "no-old",
                    (0, 0),
                    json!({}),
                ),
                row(
                    "src/routes.rs",
                    "renamed",
                    "",
                    (3, 1),
                    json!({ "from": "src/router.rs", "open": 2 }),
                ),
                row("web/logo.png", "binary", "", (0, 0), json!({})),
                row(
                    "src/gateway.rs",
                    "edited",
                    "",
                    (28, 11),
                    json!({ "open": 2 }),
                ),
                row("local.env", "private", "", (0, 0), private),
            ];
            let t = text(
                "src/routes.rs",
                "renamed",
                vec![part],
                json!({ "name": name }),
            );
            let shows = if scene == "private" {
                "local.env"
            } else {
                "src/routes.rs"
            };
            (vec![files(rows), t], shows)
        }
        _ => (six(gateway(both())), "src/gateway.rs"),
    }
}

/// The parts of the file PATH in the card.
fn card_parts(path: &str) -> Vec<Value> {
    match path {
        "src/generated/schema.rs" => vec![
            part(
                13,
                &["    pub retries: u32,", "    pub waited: Duration,"],
                &["    pub age: u32,"],
                (&["    pub id: u64,"], &["}"]),
                json!({ "proof": "only-step" }),
            ),
            part(
                40,
                &["    pub const FIELDS: [&str; 3] = [\"id\", \"retries\", \"waited\"];"],
                &["    pub const FIELDS: [&str; 2] = [\"id\", \"age\"];"],
                (&["impl Reply {"], &["}"]),
                json!({ "proof": "only-step" }),
            ),
        ],
        "Cargo.lock" => vec![lock_part()],
        "src/gateway.rs" => vec![part(
            5,
            &["        if self.pending.len() > LIMIT { return; }"],
            &["        log(\"a reply came in\");"],
            (
                &["    pub fn push(&mut self, reply: Reply) {"],
                &["        self.pending.push_back(reply);"],
            ),
            json!({
                "after": ["        if self.pending.len() > 9 { return; }\n"],
                "mixed": true, "also": [33],
                "writers": [
                    { "who": "agent", "session": WHO, "name": WHO }, { "who": "you" },
                ],
            }),
        )],
        LONG => vec![part(
            2,
            &["    (34.0 * scale).ceil()"],
            &["    34.0 * scale"],
            (&["fn header_height(scale: f64) -> f64 {"], &["}"]),
            json!({}),
        )],
        "src/names.rs" => vec![part(
            3,
            &["const SHORT: &str = \"Waiting replies\";"],
            &["const SHORT: &str = \"Rep.\";"],
            (&["const TITLE: &str = \"Replies\";"], &[""]),
            json!({ "proof": "only-step" }),
        )],
        _ => vec![part(
            5,
            &["        self.pop().unwrap_or_default()"],
            &["        self.pop()"],
            (&["    pub fn next(&mut self) -> Reply {"], &["    }"]),
            json!({}),
        )],
    }
}

/// The file PATH of the card, with the mark WHICH; `kind:` before it says what happened to the file.
fn file(path: &str, which: &str) -> Value {
    let (kind, which) = which.split_once(':').unwrap_or(("edited", which));
    let selected = which.is_empty() || which == "unsure";
    json!({
        "path": path, "kind": kind, "marks": marks(which), "hash": "1",
        "parts": card_parts(path), "selected": selected, "kept": 0, "unsaved": which == "unsaved",
    })
}

/// The file PATH of the card, that cannot be undone because of WHY.
fn not(path: &str, why: Value) -> Value {
    json!({
        "path": path, "kind": "edited", "marks": marks(""), "hash": "1", "parts": [],
        "selected": false, "kept": 0, "unsaved": false, "no_undo": why,
    })
}

fn on(branch: &str) -> Value {
    json!({ "why": "other-branch", "branch": branch })
}

fn no_copy(reason: &str) -> Value {
    json!({ "why": "no-copy", "reason": reason })
}

fn thirteen() -> Vec<Value> {
    vec![
        file("src/gateway.rs", "mixed"),
        file(LONG, "unsaved"),
        file("Cargo.lock", "mixed"),
        file("src/generated/schema.rs", "unsure"),
        file("src/names.rs", "unsure"),
        file("src/retry.rs", ""),
        file("src/main.rs", ""),
        file("tests/retry_test.rs", "new:"),
        file("docs/old-notes.md", "deleted:"),
        file("README.md", ""),
        not("src/router.rs", on("fix/replies")),
        not("tests/data/replies.json", json!({ "why": "no-state" })),
        not(".env", no_copy("secret-file")),
    ]
}

/// The files of the undo that has seven of them.
const SEVEN: [&str; 7] = [
    "src/names.rs",
    "README.md",
    "src/retry.rs",
    "src/main.rs",
    "src/generated/schema.rs",
    "tests/retry_test.rs",
    "docs/old-notes.md",
];

const GENERATED: [&str; 8] = [
    "src/generated/api.rs",
    "src/generated/api_batch.rs",
    "src/generated/api_errors.rs",
    "src/generated/policies/api_retry_policy_with_backoff_and_jitter.rs",
    "src/generated/client.rs",
    "src/generated/events.rs",
    "src/generated/schema.rs",
    "src/generated/types.rs",
];

/// The names of N files.
fn many(n: usize) -> Vec<String> {
    let known = GENERATED.iter().chain(&[LONG]).chain(&SEVEN[..4]);
    let known = known.map(|p| (*p).to_owned());
    let more = (0..).map(|n| format!("src/part_{n:03}.rs"));
    known.chain(more).take(n).collect()
}

fn three_hundred() -> Vec<Value> {
    let mut all = vec![
        file("src/gateway.rs", "mixed"),
        file("src/lease.rs", "mixed"),
        file(LONG, "unsaved"),
        file("Cargo.lock", "mixed"),
        file("web/package-lock.json", "mixed"),
        file("version.txt", "mixed"),
    ];
    all.extend(GENERATED.iter().map(|p| file(p, "unsure")));
    all.extend((0..271).map(|n| file(&format!("src/part_{n:03}.rs"), "")));
    all.extend((0..15).map(|n| not(&format!("src/away_{n:02}.rs"), on("fix/replies"))));
    all
}

fn card(choice: Choice, files: Vec<Value>, commands: u32) -> (Want, Value) {
    let all = json!({ "version": 1, "files": files, "commands": commands });
    (Want::Card(WHO.to_owned(), choice), all)
}

/// The undo 9 of CHOICE, that is in STATE, with FILES and those that were REFUSED.
fn undo(choice: Choice, files: &[String], state: Value, refused: Vec<(&str, Value)>) -> Value {
    let kind = match choice {
        Choice::Step(entry) => json!({ "kind": "step", "entry": entry }),
        Choice::Turn(turn) => json!({ "kind": "turn", "turn": turn }),
        Choice::Session => json!({ "kind": "session" }),
    };
    let files = files.iter().map(|p| json!({ "path": p, "private": false }));
    let refused = refused
        .into_iter()
        .map(|(path, why)| json!({ "path": path, "refused": why }));
    json!({
        "operation": 9, "session": WHO, "choice": kind, "files": files.collect::<Vec<_>>(),
        "run": state, "refused": refused.collect::<Vec<_>>(), "seen": false,
    })
}

fn state(state: &str, done: u32, of: u32) -> Value {
    match state {
        "you" | "crash" | "disk" => {
            json!({ "state": "stopped", "done": done, "of": of, "why": state })
        }
        _ => json!({ "state": state, "done": done, "of": of }),
    }
}

/// A scene of the card: the choice, the card, the undo that it shows, and the file that shows.
struct Shows {
    choice: Choice,
    files: Vec<Value>,
    commands: u32,
    run: Option<Value>,
    file: &'static str,
}

fn card_scene(scene: &str) -> Shows {
    let turn = Choice::Turn(4);
    let seven: Vec<String> = SEVEN.iter().map(|p| (*p).to_owned()).collect();
    let of = |choice, files, run, file| Shows {
        choice,
        files,
        commands: 0,
        run,
        file,
    };
    let changed = || json!({ "why": "changed" });
    let open = || json!({ "why": "open-for-writing" });
    let ended = |refused| Some(undo(turn, &seven, state("done", 7, 7), refused));
    let some = |last: Vec<Value>| {
        let good = ["src/retry.rs", "src/main.rs", "tests/retry_test.rs"];
        let mut all: Vec<Value> = good.iter().map(|p| file(p, "")).collect();
        all.push(file("README.md", ""));
        all.push(file("src/generated/schema.rs", ""));
        all.extend(last);
        all
    };
    match scene {
        "cardtwo" => of(turn, thirteen(), None, "Cargo.lock"),
        "cardstays" => {
            let mut stays = file("src/main.rs", "");
            stays["later"] = json!({ "line": 9, "by": { "who": "outside" } });
            let all = vec![file("src/retry.rs", ""), stays];
            of(turn, all, None, "src/main.rs")
        }
        "cardlater" => of(turn, thirteen(), None, "src/gateway.rs"),
        "cardunsaved" => of(turn, thirteen(), None, LONG),
        "cardone" => {
            let one = vec![file("src/retry.rs", "")];
            of(Choice::Step(12), one, None, "")
        }
        "cardforgood" => {
            let mut last = file("src/link.rs", "");
            last["parts"] = json!([token_part()]);
            last["selected"] = json!(false);
            let all = vec![file("src/retry.rs", ""), file("src/main.rs", ""), last];
            of(turn, all, None, "src/link.rs")
        }
        "cardonelong" => {
            let one = vec![file(LONG, "unsure")];
            of(Choice::Step(12), one, None, "")
        }
        "cardmany" => of(
            Choice::Session,
            three_hundred(),
            None,
            "src/generated/api_batch.rs",
        ),
        "cardbranch" => {
            let paths = [
                "src/gateway.rs",
                LONG,
                "src/retry.rs",
                "tests/retry_test.rs",
                "README.md",
            ];
            let all = paths.iter().map(|p| not(p, on(BRANCH))).collect();
            of(turn, all, None, "")
        }
        "cardreasons" => {
            let all = vec![
                not("tests/data/replies.json", json!({ "why": "no-state" })),
                not("web/dist/main.js.map", no_copy("ignore-rule")),
                not("../notes/list.md", no_copy("outside-folder")),
                not(".env", no_copy("secret-file")),
                not("src/router.rs", on("fix/replies")),
                not(LONG, on("fix/replies")),
            ];
            of(turn, all, None, "")
        }
        "cardnothing" => of(turn, Vec::new(), None, ""),
        "cardsecret" => {
            let all = some(vec![
                not(LONG, json!({ "why": "secret-text" })),
                not("src/names.rs", json!({ "why": "place-taken" })),
                not("src/router.rs", on("fix/replies")),
            ]);
            of(turn, all, None, LONG)
        }
        "cardsome" | "cardsomefile" => {
            let all = some(vec![
                not("src/router.rs", on(BRANCH)),
                not(LONG, on(BRANCH)),
                not(".env", no_copy("secret-file")),
            ]);
            of(turn, all, None, "src/router.rs")
        }
        "cardcommands" => {
            let all = vec![
                file("src/retry.rs", ""),
                file("src/main.rs", ""),
                file("README.md", ""),
                not(
                    "web/dist/companion-window-header-and-footer-layout.js.map",
                    no_copy("ignore-rule"),
                ),
                not("settings.local.toml", no_copy("ignore-rule")),
                not(".env", no_copy("secret-file")),
            ];
            Shows {
                commands: 4,
                ..of(turn, all, None, "")
            }
        }
        "cardchanged" => {
            let refused = vec![("src/names.rs", changed()), ("README.md", changed())];
            of(turn, thirteen(), ended(refused), "src/names.rs")
        }
        "cardopen" => {
            let refused = vec![("src/names.rs", open()), ("README.md", open())];
            of(turn, thirteen(), ended(refused), "src/names.rs")
        }
        "cardtwowhy" => {
            let refused = vec![
                ("src/names.rs", changed()),
                ("README.md", open()),
                ("src/retry.rs", open()),
            ];
            of(turn, thirteen(), ended(refused), "")
        }
        "cardopenone" => {
            let choice = Choice::Step(12);
            let one = ["src/retry.rs".to_owned()];
            let run = undo(
                choice,
                &one,
                state("done", 1, 1),
                vec![("src/retry.rs", open())],
            );
            of(choice, vec![file("src/retry.rs", "")], Some(run), "")
        }
        "carderror" => {
            let io = json!({ "why": "io", "text": "Input/output error (5)" });
            let refused = vec![
                ("src/names.rs", io),
                ("README.md", json!({ "why": "no-permission" })),
            ];
            of(turn, thirteen(), ended(refused), "src/names.rs")
        }
        "cardback" => of(turn, thirteen(), ended(Vec::new()), ""),
        "cardruns" | "cardstopped" => {
            let how = if scene == "cardruns" {
                "running"
            } else {
                "you"
            };
            let run = undo(Choice::Session, &many(279), state(how, 112, 279), vec![]);
            of(Choice::Session, three_hundred(), Some(run), "")
        }
        "cardcrash" | "carddisk" | "notice" => {
            let how = if scene == "carddisk" { "disk" } else { "crash" };
            let run = undo(turn, &many(30), state(how, 18, 30), vec![]);
            let all = many(30).iter().map(|p| file(p, "")).collect();
            of(turn, all, Some(run), "")
        }
        _ => of(turn, thirteen(), None, "src/generated/schema.rs"),
    }
}

/// The turns of the agent, the last of them with UNDO.
fn turns(undo: Value) -> (Want, Value) {
    let turn = |turn: u64, entry: u64, at: f64, undo: Value| json!({ "turn": turn, "entry": entry, "at": at, "works": false, "undo": undo });
    let all = json!({ "turns": [
        turn(3, 1, TURN - 5_220.0, json!({ "line": "can" })),
        turn(4, 10, TURN, undo),
    ] });
    (Want::Turns(WHO.to_owned()), all)
}

/// The state of the scene NAME, up to the frame before the last one.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let scene = name.split('-').nth(1).unwrap_or_default();
    let away = scene == "away";
    let hub = if away {
        erindi::State::GaveUp {
            why: erindi::DialFailure::NoSocket,
        }
    } else {
        ready()?
    };
    app.hub_state.set(&mut app.engine, hub);
    app.open_projects.show(Project::unread(PathBuf::from(ROOT)));
    app.intent(WINDOW, |d, w| {
        d.side(w, Region::Left, Vis::Hide, smidja::Origin::User)?;
        d.side(w, Region::Right, Vis::Hide, smidja::Origin::User)
    })
    .map_err(|why| villa::Error::refused(why.to_string()))?;
    open(app, "src/gateway.rs", MAIN, smidja::How::Pin)?;
    let works = matches!(scene, "works");
    let claude = json!({
        "task": "repair the retry", "since": TURN + 4_080.0, "review": 6, "working": works,
        "doing": if works { "Editing src/gateway.rs" } else { "" },
    });
    let rows = Rows {
        instance: String::new(),
        version: 1,
        project: None,
        rows: vec![agent(WHO, 0, claude)?],
        others: Vec::new(),
        unwatched: false,
    };
    app.hold_made_agents(PathBuf::from(ROOT), rows, NOW, away);
    if scene.starts_with("card") || scene == "notice" {
        let s = card_scene(scene);
        let choice = s.choice;
        let mut all = vec![
            card(choice, s.files, s.commands),
            turns(json!({ "line": "can" })),
        ];
        if let Some(run) = &s.run {
            all.push((Want::Run(9), run.clone()));
            all.push((Want::Runs, json!({ "runs": [run] })));
        }
        app.hold_made_reviews(all, NOW)?;
        if scene == "notice" {
            show(b, app, theme)?;
            return show(b, app, theme);
        }
        app.open_card(WINDOW, WHO, choice, None)?;
        show(b, app, theme)?;
        let text = matches!(
            name.rsplit_once('-').map_or(name, |(scene, _theme)| scene),
            "review-cardtwo-half"
                | "review-cardlater-half"
                | "review-cardunsaved-half"
                | "review-cardsecret-narrow"
                | "review-cardsomefile-narrow"
                | "review-carderror-half"
        );
        app.pick_made_file(WINDOW, s.file, text);
        show(b, app, theme)?;
        if scene == "cardback" {
            // later changes stand on the undo that is taken back
            let answer = UndoAnswer {
                operation: None,
                refused: Vec::new(),
                ask: vec![40],
            };
            if let Some(tab) = app.current_tab(WINDOW) {
                app.undo_taken_back(tab.0, 9, answer);
            }
        }
    } else {
        let (all, shows) = review(scene);
        app.hold_made_reviews(all, NOW - 1_800.0)?;
        app.open_review(WINDOW, WHO)?;
        show(b, app, theme)?;
        let list = name.starts_with("review-list") || scene == "more";
        app.pick_made_file(WINDOW, shows, !list);
        show(b, app, theme)?;
        match scene {
            "both" | "other" | "askcertain" | "askforgood" => {
                app.review_act(WINDOW, "review.undo", None)?;
            }
            "menu" => {
                if let Some(tab) = app.current_tab(WINDOW) {
                    app.keys_to_review(WINDOW, tab.0);
                }
                show(b, app, theme)?;
                app.run_id(b, WINDOW, "menu.open", Value::Null);
            }
            "changed" => app.refuse_made(WINDOW, shows, NoUndo::Changed),
            _ => {}
        }
    }
    show(b, app, theme)?;
    show(b, app, theme)
}
