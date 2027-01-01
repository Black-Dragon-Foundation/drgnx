//! What the `extensions` scenes show: made answers of the hub, read as the program reads them. No hub is asked, so a
//! scene shows what the program shows for these answers.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::frame::App;

use super::ExtMsg;
use super::live::shelf_of;
use super::rows::Tab;

/// The project of the made questions.
const PROJECT: &str = "/made/relay";

/// Where drgnx's languages come from: each has a repository of its own.
const HOME: &str = "github.com/black-dragon-foundation/drgnx-ext-";

/// A row of `extensions/shelf` for one of drgnx's languages, with what STATE and MORE say of it.
fn row(id: &str, name: &str, size: u64, state: &str, more: Value) -> Value {
    let mut row = json!({
        "id": id, "name": name, "ours": true, "state": state, "size": size, "needs_compiler": false,
    });
    // what each gives, as the list says it; one says nothing
    let kinds: &[&str] = match id {
        "python" => &[],
        "kotlin" | "zig" => &["colours"],
        _ => &["colours", "definitions"],
    };
    row["kinds"] = json!(kinds);
    if let (Some(row), Value::Object(more)) = (row.as_object_mut(), more) {
        row.extend(more);
    }
    row
}

fn here() -> Value {
    json!({ "version": "1.2" })
}

fn zig() -> Value {
    row(
        "zig",
        "Zig",
        300_000,
        "installed",
        json!({ "version": "1.2", "ours": false, "address": "example.org/someone/zig-colours" }),
    )
}

/// The rows of the list's scenes, in the order of the hub: by id.
fn listed() -> Vec<Value> {
    let absent = |id, name, size| row(id, name, size, "absent", Value::Null);
    let newer = json!({ "version": "1.2", "update": "1.3" });
    let more = json!({ "version": "1.2", "update": "1.3", "asks_more": true });
    vec![
        absent("c", "C", 600_000),
        absent("go", "Go", 200_000),
        absent("kotlin", "Kotlin", 700_000),
        row("python", "Python", 500_000, "installed", newer),
        row("rust", "Rust", 1_100_000, "installed", here()),
        row("typescript", "TypeScript", 2_900_000, "installed", more),
        zig(),
    ]
}

/// What a list announces of other people, as `extensions/shelf` says it.
fn announced() -> Value {
    let other = |id: &str, name: &str, summary: &str, address: &str, kinds: &[&str]| json!({ "id": id, "name": name, "summary": summary, "address": address, "kinds": kinds });
    json!([
        other(
            "gleam",
            "Gleam",
            "Colours and definitions for Gleam files.",
            "https://example.org/someone/drgnx-gleam",
            &["colours", "definitions"],
        ),
        other(
            "ledger",
            "Ledger",
            "Colours for the files of plain text accounting, with the dates and the sums in columns.",
            "https://example.org/another-person/extensions-of-the-ledger-format",
            &["colours"],
        ),
    ])
}

/// The languages that the made project lacks, as `extensions/missing` says them.
fn lacking(of: &[(&str, &str, u32, u64)]) -> Value {
    let languages: Vec<Value> = of
        .iter()
        .map(|(id, name, files, size)| {
            json!({ "id": id, "name": name, "files": files, "size": size, "needs_compiler": false })
        })
        .collect();
    json!({ "languages": languages })
}

/// What the row of an added language says of its parser in the scene STATE; none for another scene.
fn added_parser(state: &str) -> Option<Value> {
    Some(match state {
        "foreign" => json!({ "state": "unbuilt", "reason": "Its parser is not built yet." }),
        "parserbuild" => json!({ "state": "working", "step": "build" }),
        // a long name beside a chip: the chip gives way first
        "parserlong" => json!({
            "state": "working", "step": "build", "name": "Zig with colours for every dialect and build file"
        }),
        "parserfail" => json!({ "state": "failed", "reason": "Its parser did not compile." }),
        "parseroff" => json!({ "note": "Needs a C compiler on this computer." }),
        "parseron" => json!({ "note": "Colours and definitions come from a closed process." }),
        _ => return None,
    })
}

/// `extensions/page` of ID, with what it has and reaches.
fn page(id: &str, name: &str, ours: bool, summary: &str) -> Value {
    let address = if ours {
        format!("{HOME}{id}")
    } else {
        "example.org/someone/zig-colours".to_owned()
    };
    json!({
        "card": {
            "id": id, "name": name, "summary": summary, "version": "1.2", "license": "MIT",
            "address": address, "commit": "4f1c2ab", "hash": "made", "size": 1_100_000, "ours": ours,
            "parts": [
                { "kind": "colours", "name": "colours and folding" },
                { "kind": "definitions", "name": "definitions" },
            ],
            "reach": [{ "kind": "parser", "name": name, "value": "reads the files of this project" }],
        },
        "versions": [
            { "version": "1.2", "commit": "4f1c2ab", "in_use": true, "kept": true },
            { "version": "1.1", "commit": "9d0e3f1", "in_use": false, "kept": true },
        ],
    })
}

/// `extensions/inspect` of a newer version that asks for more.
fn asks_more() -> Value {
    let server = json!({ "kind": "program", "name": "vtsls", "value": "vtsls --stdio" });
    let download = json!({ "kind": "download", "name": "vtsls", "value": "registry.example.org" });
    json!({
        "id": "typescript", "name": "TypeScript", "summary": "Colours, folding, definitions and vtsls.",
        "version": "1.3", "license": "MIT", "address": format!("{HOME}typescript"), "commit": "4f1c2ab",
        "hash": "made", "size": 2_900_000, "ours": true, "installed": "1.2",
        "reach": [server, download.clone()], "added": [download],
    })
}

/// The card of a made extension that brings an agent program, with ARGS and, when REFUSED, the bad key's reason
/// in place of the program.
fn agent_card(args: &str, refused: bool) -> Value {
    let line = |kind: &str, value: String| json!({ "kind": kind, "name": "echo", "value": value });
    let reach = if refused {
        vec![line(
            "agent-refused",
            "its agent file has a setting that drgnx does not know: unlock".to_owned(),
        )]
    } else {
        vec![
            line("agent", format!("echo-agent {args}")),
            line("environment", "ECHO_MODE=chat".to_owned()),
            line("host", "api.example.org:443".to_owned()),
            line("host", "login.example.org:443".to_owned()),
            line(
                "install",
                "Install echo-agent with your package manager, then sign in once.".to_owned(),
            ),
        ]
    };
    let why = refused.then_some(
        "This extension cannot be added: its agent file has a setting that drgnx does not know: unlock",
    );
    json!({
        "id": "echo", "name": "Echo Agent", "summary": "A made agent program that you can chat with.",
        "version": "1.0", "license": "MIT", "address": "example.org/someone/echo-agent", "commit": "4f1c2ab",
        "hash": "made", "size": 20_000, "ours": false, "reach": reach, "refused": why,
    })
}

/// The arguments of the made agent program that do not fit one line.
const LONG_ARGS: &str = "--protocol stdio --workspace . --no-telemetry --model example-large-2026 \
    --instructions-file instructions/for-chat-only.md --log-level warn --theme-follows-the-editor";

impl App {
    /// The scenes of an extension with an agent program: its card, a long card, a refused part, and the question
    /// before its folder goes.
    fn made_agent(&mut self, state: &str) {
        let agent = |state: &str, more: Value| row("echo", "Echo Agent", 20_000, state, more);
        let kinds = json!({ "kinds": ["agent"], "ours": false });
        let installed = state == "agentask";
        let mut more = kinds;
        if installed {
            more["version"] = json!("1.0");
        }
        let stands = if installed { "installed" } else { "absent" };
        self.made_rows(&[agent(stands, more)]);
        self.extensions.tab = if installed {
            Tab::Installed
        } else {
            Tab::Available
        };
        "echo".clone_into(&mut self.extensions.picked);
        if installed {
            let page = json!({
                "card": agent_card("--acp", false),
                "versions": [{ "version": "1.0", "commit": "4f1c2ab", "in_use": true, "kept": true }],
                "keeps": true,
            });
            self.extensions_told(&ExtMsg::Page("echo".to_owned(), Ok(page)));
            self.extensions.ask = Some(("echo".to_owned(), "Echo Agent".to_owned()));
        } else {
            let args = if state == "agentargs" {
                LONG_ARGS
            } else {
                "--acp"
            };
            let card = agent_card(args, state == "agentbad");
            self.extensions_told(&ExtMsg::Card(Ok(card)));
        }
    }

    fn made_rows(&mut self, rows: &[Value]) {
        let list = json!({ "number": 4, "date": "2026-12-28", "from_release": false });
        let told = ExtMsg::Shelf(shelf_of(json!({ "rows": rows, "list": list })));
        self.extensions_told(&told);
    }

    fn made_lacking(&mut self, root: PathBuf, missing: Value) -> villa::Result<()> {
        let missing =
            serde_json::from_value(missing).map_err(|e| villa::Error::internal(e.to_string()))?;
        let number = self.extensions.made_ask(&root);
        let told = ExtMsg::Missing(root, number, Ok(missing));
        self.extensions_told(&told);
        Ok(())
    }

    /// The user's yes to the made question, then the hub's rows.
    fn made_install(&mut self, missing: Value, rows: &[Value]) -> villa::Result<()> {
        self.made_lacking(PathBuf::from(PROJECT), missing)?;
        // the question goes on, and the call to the hub that a scene does not have is refused
        if let Err(why) = self.extensions_go() {
            tracing::debug!("the made question: {why}");
        }
        self.made_rows(rows);
        Ok(())
    }

    /// The state of the scene `extensions-STATE`: the page in window OS, over made answers.
    pub(crate) fn hold_extensions(&mut self, os: u64, state: &str) -> villa::Result<()> {
        self.open_extensions(os)?;
        match state {
            "first" => self.made_first()?,
            "progress" => self.made_progress()?,
            "offline" => self.made_offline()?,
            "agent" | "agenthosts" | "agentargs" | "agentbad" | "agentask" => {
                self.made_agent(state)
            }
            _ => self.made_list(os, state)?,
        }
        // the opening drew the page before there was a list
        self.draw_extensions();
        Ok(())
    }

    fn made_first(&mut self) -> villa::Result<()> {
        let absent = |id, name, size| row(id, name, size, "absent", Value::Null);
        self.made_rows(&[
            absent("java", "Java", 400_000),
            absent("python", "Python", 500_000),
            absent("rust", "Rust", 1_100_000),
            absent("typescript", "TypeScript", 2_900_000),
            zig(),
        ]);
        self.made_lacking(
            PathBuf::from(PROJECT),
            lacking(&[
                ("rust", "Rust", 214, 1_100_000),
                ("typescript", "TypeScript", 96, 2_900_000),
                ("python", "Python", 41, 500_000),
                ("java", "Java", 28, 400_000),
            ]),
        )
    }

    fn made_progress(&mut self) -> villa::Result<()> {
        let fetch = |got: u64| json!({ "step": "fetch", "got": got });
        let wait = json!({ "step": "wait" });
        self.made_install(
            lacking(&[
                ("cpp", "C++", 33, 3_500_000),
                ("java", "Java", 28, 400_000),
                ("python", "Python", 41, 500_000),
                ("rust", "Rust", 214, 1_100_000),
                ("typescript", "TypeScript", 96, 2_900_000),
            ]),
            &[
                row("cpp", "C++", 3_500_000, "working", fetch(700_000)),
                row("java", "Java", 400_000, "working", wait),
                row("python", "Python", 500_000, "installed", here()),
                row("rust", "Rust", 1_100_000, "installed", here()),
                row(
                    "typescript",
                    "TypeScript",
                    2_900_000,
                    "working",
                    fetch(1_800_000),
                ),
                zig(),
            ],
        )
    }

    fn made_offline(&mut self) -> villa::Result<()> {
        let parser = json!({ "reason": "The list has no ready parser for this computer yet." });
        let files = json!({ "reason": "The downloaded files do not match the signed list." });
        self.made_install(
            lacking(&[
                ("cpp", "C++", 33, 3_500_000),
                ("go", "Go", 17, 200_000),
                ("python", "Python", 41, 500_000),
                ("rust", "Rust", 214, 1_100_000),
                ("typescript", "TypeScript", 96, 2_900_000),
            ]),
            &[
                row("cpp", "C++", 3_500_000, "failed", files.clone()),
                row("go", "Go", 200_000, "installed", here()),
                row("python", "Python", 500_000, "installed", here()),
                row("rust", "Rust", 1_100_000, "failed", parser),
                row("typescript", "TypeScript", 2_900_000, "failed", files),
                zig(),
            ],
        )
    }

    /// The scenes of the list, of one page and of the card of a newer version.
    fn made_list(&mut self, os: u64, state: &str) -> villa::Result<()> {
        let mut rows = listed();
        // what the parser of an added language does, as its row says it
        let parser = added_parser(state);
        for row in rows.iter_mut().filter(|r| r["id"] == "zig") {
            if let (Some(row), Some(Value::Object(more))) = (row.as_object_mut(), &parser) {
                row.extend(more.clone());
            }
        }
        self.made_rows(&rows);
        if state == "gone" {
            // the list that Refresh took is not here any more: only what is installed has a row
            let said = json!({ "rows": [row("rust", "Rust", 0, "installed", here()), zig()], "gone": true });
            self.extensions_told(&ExtMsg::Shelf(shelf_of(said)));
        }
        if state == "others" || state == "announced" {
            let list = json!({ "number": 4, "date": "2026-12-28", "from_release": false });
            let said = json!({ "rows": listed(), "list": list, "other": announced() });
            self.extensions_told(&ExtMsg::Shelf(shelf_of(said)));
        }
        // the window of the scene that has a project: the languages of its files stand first
        if let Some(root) = self.root_at(os).map(Path::to_path_buf) {
            self.made_lacking(
                root,
                lacking(&[("c", "C", 6, 600_000), ("go", "Go", 17, 200_000)]),
            )?;
            // the question of them is taken away, as the user's x does
            self.extensions_press(os, "extensions.sheet-hide", None);
        }
        self.extensions.tab = match state {
            "available" | "others" | "announced" | "gone" => Tab::Available,
            "updates" => Tab::Updates,
            _ => Tab::Installed,
        };
        let (picked, answer) = match state {
            "page" | "narrow" => (
                "rust",
                Some(page(
                    "rust",
                    "Rust",
                    true,
                    "Colours, folding and definitions.",
                )),
            ),
            "unchecked" => (
                "zig",
                Some(page("zig", "Zig", false, "Colours and folding.")),
            ),
            _ if parser.is_some() => {
                let mut of = page("zig", "Zig", false, "Colours for Zig files.");
                of["row"] = parser.clone().unwrap_or_default();
                of["row"]["ours"] = json!(false);
                ("zig", Some(of))
            }
            "more" => ("typescript", None),
            "announced" => ("gleam", None),
            _ => ("", None),
        };
        picked.clone_into(&mut self.extensions.picked);
        if let Some(answer) = answer {
            self.extensions_told(&ExtMsg::Page(picked.to_owned(), Ok(answer)));
        }
        if state == "more" {
            self.extensions_told(&ExtMsg::Card(Ok(asks_more())));
        }
        Ok(())
    }
}
