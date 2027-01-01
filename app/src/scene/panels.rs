//! The scenes of Source Control (`scm-*`), Run and Debug at a stop (`rundebug-stop`, `rundebug-exception`) and a
//! terminal in a tile
//! (`terminal-tile`): the hub's answers are made here and told to the views as the link would tell them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kvardi::Lp;
use mot::Theme;
use serde_json::json;
use smidja::{Region, Vis};

use super::WINDOW;
use super::made::{ROOT, ready};
use crate::debug::DebugMsg;
use crate::frame::App;
use crate::menus::Ask;
use crate::scm::ScmMsg;
use crate::terminal::TermMsg;

fn bad(e: serde_json::Error) -> villa::Error {
    villa::Error::internal("The scene's answer is not one.").with_source(e)
}

/// The state of the scene NAME, up to the frame before the last one.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let hub = ready()?;
    app.hub_state.set(&mut app.engine, hub);
    if name.starts_with("scm") {
        source_control(app, name)?;
    } else if name.starts_with("rundebug") {
        run_and_debug(b, app, theme, name)?;
    } else {
        terminal(b, app, theme)?;
    }
    for _ in 0..2 {
        app.sync_chrome();
        app.scene_frame(b, WINDOW, theme)?;
    }
    Ok(())
}

/// The right dock is out of the way, so that the picture is of the left one.
fn left_only(app: &mut App) -> villa::Result<()> {
    app.intent(WINDOW, |d, w| {
        d.side(w, Region::Right, Vis::Hide, smidja::Origin::User)
    })
    .map_err(|why| villa::Error::refused(why.to_string()))?;
    Ok(())
}

fn source_control(app: &mut App, name: &str) -> villa::Result<()> {
    left_only(app)?;
    app.open_scm(Some(PathBuf::from(ROOT)));
    app.go_to_view(WINDOW, crate::scm::DOC, false)?;
    let empty = name.starts_with("scm-empty");
    let mut changes = vec![
        json!({"path": "src/main.rs", "staged": "M"}),
        json!({"path": "src/orbit/solver.rs", "unstaged": "M"}),
        json!({"path": "src/orbit/tables.rs", "staged": "A"}),
        json!({"path": "notes/next.md", "unstaged": "?"}),
    ];
    // a file in conflict: `*marks*` also asks about the marks that are left in it, and `*refused*` shows the hub's
    // refusal of a commit of everything
    let marks = name.contains("marks");
    let refused = name.contains("refused");
    if name.contains("conflict") || marks || refused {
        changes.insert(
            0,
            json!({"path": "Cargo.toml", "unstaged": "M", "conflict": true}),
        );
    }
    if empty {
        changes.clear();
    }
    let total = changes.len();
    let got = serde_json::from_value(json!({
        "branch": "feature/windows", "ahead": 2, "behind": 1, "upstream": true,
        "changes": changes, "total": total,
    }))
    .map_err(bad)?;
    app.scm_told(
        Path::new(ROOT),
        &ScmMsg::Changes {
            asked: 0,
            more: false,
            got: Box::new(Ok(got)),
        },
    );
    if marks {
        // `*marks-all*`: the question of the stage of every file
        let (path, marked): (&str, &[&str]) = if name.contains("marks-all") {
            ("", &["Cargo.toml", "src/orbit/solver.rs"])
        } else {
            ("Cargo.toml", &["Cargo.toml"])
        };
        app.scm_told(
            Path::new(ROOT),
            &ScmMsg::Marks {
                os: WINDOW,
                ask: ("merge".to_owned(), path.to_owned()),
                marked: marked.iter().map(|m| (*m).to_owned()).collect(),
            },
        );
    }
    if refused {
        let why = "nothing is committed: these files have a conflict: Cargo.toml, src/orbit/solver.rs. Repair each \
                   one, mark it as resolved, then commit";
        app.scm_told(
            Path::new(ROOT),
            &ScmMsg::Done {
                id: "scm.commit",
                os: WINDOW,
                got: Box::new(Err((villa::Kind::Internal, why.to_owned()))),
                message: None,
            },
        );
    }
    let commit = |sha: &str, subject: &str, time: i64, refs: &str| json!({"sha": sha, "parents": [], "author": "Ada", "time": time, "subject": subject, "refs": refs});
    let got = serde_json::from_value(json!({"commits": [
        commit("4f2a91c", "Keep a tab's place when it moves", 1_760_000_000, "HEAD -> feature/windows"),
        commit("9b07de4", "Draw the orbit in one pass", 1_759_900_000, ""),
        commit("1c3e5aa", "Start the project", 1_759_000_000, "main"),
    ]}))
    .map_err(bad)?;
    app.scm_told(
        Path::new(ROOT),
        &ScmMsg::Log {
            asked: 0,
            more: false,
            got: Box::new(Ok(got)),
        },
    );
    if name.starts_with("scm-narrow") {
        app.intent(WINDOW, |d, w| {
            // the workbench makes it the smallest width that a dock has
            d.resize(w, Region::Left, 0, smidja::Origin::User)
        })
        .map_err(|why| villa::Error::refused(why.to_string()))?;
    }
    Ok(())
}

fn run_and_debug(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    left_only(app)?;
    app.open_debugger(Some(PathBuf::from(ROOT)));
    app.go_to_view(WINDOW, crate::debug::DOC, false)?;
    // the file that shows, so that the picture has the column of breakpoints and the stopped line
    let file = format!("{ROOT}/src/main.rs");
    let frame = |id: i64, name: &str, line: u32| json!({"id": id, "name": name, "path": file, "line": line, "instruction": "0x55d0"});
    let mut state = json!({
        "sessions": [{
            "id": "s1", "name": "Solve", "state": "stopped", "adapter": "lldb",
            "stop": {
                "epoch": 1, "thread": 1, "reason": "breakpoint", "frame": 1,
                "threads": [{"id": 1, "name": "main"}],
                "frames": [frame(1, "orbit::solve", 17), frame(2, "main", 9)],
                "scopes": [{"name": "Locals", "reference": 100, "expensive": false, "variables": [
                    {"name": "step", "value": "128"},
                    {"name": "body", "value": "Body {..}", "reference": 5, "memory": "0x7ffd10"},
                    {"name": "error", "value": "0.0004"},
                ]}],
            },
        }],
        "watches": ["body.mass"],
        "breakpoints": [{"path": file, "points": breakpoints()}],
        "functions": [{"name": "orbit::reset", "condition": "step > 100"}],
        "filters": [{"adapter": "lldb", "filter": "rust_panic", "label": "Rust: on panic", "on": true,
            "takes_condition": true, "condition": "error > 0.5"}],
    });
    // two sessions with long names, the second one attached to a program
    if name.starts_with("rundebug-narrow") {
        let second = json!({"id": "s2", "name": "Serve the orbit API on the port of the staging machine",
            "state": "running", "adapter": "debugpy", "attach": true});
        let sessions = state["sessions"].as_array_mut();
        sessions
            .into_iter()
            .for_each(|all| all.push(second.clone()));
        state["sessions"][0]["name"] =
            json!("Solve the three body problem with the slow integrator");
    }
    // a raised exception, a second thread, library frames and a stack that goes on
    if name.starts_with("rundebug-exception") {
        let stop = &mut state["sessions"][0]["stop"];
        stop["reason"] = json!("exception");
        stop["exception"] =
            json!({"type": "KeyError", "message": "'nut-m6' is not in the price list"});
        stop["threads"] = json!([{"id": 1, "name": "main"}, {"id": 2, "name": "worker-2"}]);
        let library = |id: i64| json!({"id": id, "name": "std::rt::lang_start", "path": "/rustc/x/rt.rs", "line": 1});
        let frames = [
            frame(1, "orbit::solve", 17),
            frame(2, "main", 9),
            library(3),
            library(4),
        ];
        stop["frames"] = json!(frames);
        stop["total_frames"] = json!(40);
    }
    // no session yet: the configurations, one of which needs its adapter
    if name.starts_with("rundebug-idle") {
        state["sessions"] = json!([]);
        let config = |id: &str, name: &str, ty: &str| {
            json!({"id": id, "name": name, "source": "launch", "type": ty, "request": "launch",
                "needs_trust": false})
        };
        let mut missing = config("launch:2", "Serve the orbit API", "debugpy");
        missing["missing"] = json!({"adapter": "debugpy", "name": "debugpy", "install": "pip"});
        let configs = json!({"configs": [
            config("launch:0", "Solve", "lldb"),
            config("launch:1", "Solve the three body problem with the slow integrator", "lldb"),
            missing,
        ]});
        let got = serde_json::from_value(configs).map_err(bad)?;
        app.debug_told(Path::new(ROOT), &DebugMsg::Configs(Ok(got)));
    }
    // a scope with a full first page: the row that asks for the next one
    if name.starts_with("rundebug-long") {
        let items: Vec<_> = (0..100)
            .map(|i| json!({"name": format!("item_{i}"), "value": format!("{}", i * 7)}))
            .collect();
        state["sessions"][0]["stop"]["scopes"] = json!([
            {"name": "Locals", "reference": 5, "expensive": false, "variables": items},
        ]);
    }
    // variables that the text of the file names, so that their values stand at the ends of its lines
    if name.starts_with("rundebug-values") {
        state["sessions"][0]["stop"]["scopes"] = json!([
            {"name": "Locals", "reference": 5, "expensive": false, "variables": [
                {"name": "id", "value": "2"},
                {"name": "body", "value": "\"ok\\nok\\n\""},
                {"name": "weight", "value": "1.0"},
                {"name": "gateway", "value": "Gateway { pending: VecDeque(size = 2), sent: 0 }"},
            ]},
        ]);
    }
    // the README's picture: names and values that the shown program has at its stopped line
    let readme = name.starts_with("rundebug-readme");
    if readme {
        let session = &mut state["sessions"][0];
        session["name"] = json!("Run the gateway");
        session["stop"]["frames"] = json!([frame(1, "aurora::main", 17)]);
        session["stop"]["scopes"] = json!([
            {"name": "Locals", "reference": 5, "expensive": false, "variables": [
                {"name": "id", "value": "2"},
                {"name": "body", "value": "\"ok\\nok\\n\""},
                {"name": "weight", "value": "1.0"},
                {"name": "gateway", "value": "Gateway { pending: 2, sent: 0 }"},
            ]},
        ]);
        state["watches"] = json!(["body.len()"]);
        state["functions"] = json!([]);
        state["filters"] = json!([]);
        state["breakpoints"] = json!([{"path": file, "points": [
            {"id": 1, "line": 17, "enabled": true, "condition": "id == 2"},
            {"id": 2, "line": 22, "enabled": true, "log": "sent {reply.id}"},
            {"id": 3, "line": 32, "enabled": false},
        ]}]);
    }
    // a frame whose code is no file: the adapter has its text
    if name.starts_with("rundebug-source") {
        state["sessions"][0]["stop"]["frames"] = json!([
            frame(1, "orbit::solve", 17),
            {"id": 2, "name": "<generated by the derive of Body>", "source": 7, "line": 3},
        ]);
    }
    let got = serde_json::from_value(state).map_err(bad)?;
    app.debug_told(Path::new(ROOT), &DebugMsg::State(Ok(got)));
    // the probes of the project, their hits, and what an agent found
    if name.starts_with("rundebug-found") {
        let probe = |id: &str, line: u32, expr: &str| json!({"id": id, "path": file, "line": line, "expr": expr, "enabled": true});
        let probes = [probe("p1", 16, "weight"), probe("p2", 22, "reply.id")];
        app.probe_told("debug-probes", &json!({"root": ROOT, "probes": probes}));
        let hit = |probe: &str, value: &str| json!({"probe": probe, "value": value});
        let hits = [
            hit("p1", "0.0"),
            hit("p1", "0.5"),
            hit("p1", "1.0"),
            hit("p2", "0"),
        ];
        app.probe_told("debug-probe-hits", &json!({"run": "r1", "hits": hits}));
        let says = |id: &str, title: &str, state: &str, evidence: &str| {
            json!({"root": ROOT, "hypothesis": {"id": id, "title": title, "state": state,
                "evidence": [evidence], "agent": "ada"}})
        };
        for told in [
            says(
                "h1",
                "The reply is dropped by its age",
                "rejected",
                "stop 3",
            ),
            says(
                "h2",
                "The limit counts the header twice",
                "confirmed",
                "probe weight",
            ),
            says("h3", "The queue is read out of order", "open", "stop 5"),
        ] {
            app.probe_told("debug-investigation", &told);
        }
        let fix = json!({"root": ROOT, "fix": {"agent": "ada", "files": [{"path": file, "text": "fn main() {}\n"}]}});
        app.probe_told("debug-investigation", &fix);
    }
    let (expr, value) = if readme {
        ("body.len()", "6")
    } else {
        ("body.mass", "5.97e24")
    };
    let got = serde_json::from_value(json!({"result": value})).map_err(bad)?;
    let told = DebugMsg::Evaluated {
        expr: expr.to_owned(),
        watch: true,
        got: Ok(got),
    };
    app.debug_told(Path::new(ROOT), &told);
    if readme {
        // a turn of the run loop does this; a picture has none
        app.sync_marks();
        app.sync_inline_values();
        return Ok(());
    }
    // a breakpoint that the adapter did not take, and one that stops the program when a value changes
    let mut points = breakpoints();
    points[3]["verified"] = json!(false);
    points[3]["message"] = json!("No code on this line");
    let answer = json!({"path": file, "breakpoints": points});
    app.debug_told(Path::new(ROOT), &DebugMsg::Done(Ok(answer)));
    let got = serde_json::from_value(json!({"session": "s1", "breakpoints": [
        {"data_id": "1", "description": "body.mass"},
    ]}))
    .map_err(bad)?;
    app.debug_told(Path::new(ROOT), &DebugMsg::Data(Ok(got)));
    if name.starts_with("rundebug-narrow") {
        let why = "The debug adapter did not answer in 60 seconds.";
        let kind = villa::Error::unavailable(why).kind();
        app.debug_told(
            Path::new(ROOT),
            &DebugMsg::Done(Err((kind, why.to_owned()))),
        );
        app.intent(WINDOW, |d, w| {
            // the workbench makes it the smallest width that a dock has
            d.resize(w, Region::Left, 0, smidja::Origin::User)
        })
        .map_err(|why| villa::Error::refused(why.to_string()))?;
    }
    if name.starts_with("rundebug-edit") {
        app.breakpoint_at(WINDOW, Path::new(&file), 5, "debug.breakpoint-condition")?;
    }
    if name.starts_with("rundebug-console") {
        let face = |from: u32, to: u32, colour: &str| {
            json!([from, to, format!("drgnx-debug-console-{colour}")])
        };
        let at = |t: u64| 1_798_794_000_000_u64 + t;
        let line = |t: u64, text: &str| json!({"text": text, "category": "stdout", "time": at(t)});
        let mut compiled = line(0, "Compiling aurora v0.4.0");
        compiled["runs"] = json!([face(0, 9, "green")]);
        let mut load = line(120, "Load the bodies");
        load["group"] = json!(1);
        let mut read = line(131, "read bodies.json");
        read["depth"] = json!(1);
        read["within"] = json!([1]);
        let mut steps = line(140, "Integrator details");
        steps["group"] = json!(2);
        steps["collapsed"] = json!(true);
        let mut hidden = line(141, "order 4");
        hidden["depth"] = json!(1);
        hidden["within"] = json!([2]);
        let mut step = line(900, "step 128: error 0.0004");
        step["source"] = json!({"path": file, "line": 17});
        let mut repeat = line(905, "waiting for the next step");
        repeat["count"] = json!(3);
        let mut failed = line(
            1300,
            "warning: the orbit of body 3 is not stable, its energy grew by more than the limit of the run",
        );
        failed["category"] = json!("stderr");
        let lines = [compiled, load, read, steps, hidden, step, repeat, failed];
        // the file shows with its stopped line before the console takes its lower half
        app.sync_marks();
        show(b, app, theme)?;
        app.debug_told(
            Path::new(ROOT),
            &DebugMsg::Event {
                event: "debug-output".to_owned(),
                data: json!({ "session": "s1", "lines": lines }),
            },
        );
        app.debug_press(WINDOW, "debug.console-times", None);
    }
    if name.starts_with("rundebug-source") {
        let lines = [
            "impl Default for Body {",
            "    fn default() -> Body {",
            "        Body { mass: 0.0, radius: 0.0 }",
            "    }",
            "}",
        ];
        let lines = lines.map(str::to_owned).to_vec();
        app.debug_source_shown(WINDOW, Path::new(ROOT), 2, lines)?;
    }
    for page in ["memory", "machine", "objects"] {
        if name.starts_with(&format!("rundebug-{page}")) {
            app.debug_page_shown(WINDOW, page)?;
        }
    }
    if name.starts_with("rundebug-set") {
        app.debug_edit_named(WINDOW, "step")?;
    }
    // a turn of the run loop does this; a picture has none
    app.sync_marks();
    app.sync_exception_line();
    app.sync_inline_values();
    if name.starts_with("rundebug-menu") {
        show(b, app, theme)?;
        // the column before the line numbers, at line 7
        app.run_menu(b, WINDOW, Ask::At((Lp(268.0), Lp(238.0))));
    }
    if name.starts_with("rundebug-hover") {
        show(b, app, theme)?;
        let (at, _) = name_in_text(app)?;
        if !app.debug_hover_card(b, WINDOW, at, "Body { mass: 5.97e24, radius: 6371 }") {
            return Err(villa::Error::internal("The scene's name has no card."));
        }
    }
    Ok(())
}

/// The breakpoints of the file that shows: with a condition, a message, turned off, and plain.
fn breakpoints() -> serde_json::Value {
    json!([
        {"id": 1, "line": 5, "enabled": true, "condition": "step > 100 && body.mass > 5.0e24 && error < 0.001"},
        {"id": 2, "line": 7, "enabled": true, "log": "error {error}"},
        {"id": 3, "line": 9, "enabled": false},
        {"id": 4, "line": 11, "enabled": true},
    ])
}

fn show(b: &saman::Blocking, app: &mut App, theme: &Theme) -> villa::Result<()> {
    for _ in 0..2 {
        app.sync_chrome();
        app.scene_frame(b, WINDOW, theme)?;
    }
    Ok(())
}

/// A place over a name of the file that shows, and the name.
fn name_in_text(app: &mut App) -> villa::Result<((Lp, Lp), String)> {
    // below the file's head comment
    for y in (360u16..700).step_by(5) {
        for x in (320u16..1100).step_by(6) {
            let at = (Lp(f32::from(x)), Lp(f32::from(y)));
            let under = app.docs.documents().name_under(WINDOW, at);
            if let Some((_, name, _, _)) = under
                && name.len() >= 4
            {
                return Ok((at, name));
            }
        }
    }
    Err(villa::Error::internal(
        "The scene's file has no name to rest on.",
    ))
}

/// A terminal opens below the files, with what a test run printed.
fn terminal(b: &saman::Blocking, app: &mut App, theme: &Theme) -> villa::Result<()> {
    app.term_told(&TermMsg::Opened {
        os: WINDOW,
        got: Arc::new(Ok(json!({ "id": "t1" }))),
    });
    app.sync_chrome();
    app.scene_frame(b, WINDOW, theme)?;
    let lines = [
        "$ cargo test orbit",
        "   Compiling aurora v0.4.0",
        "    Finished test profile in 2.31s",
        "running 2 tests",
        "test orbit::solves_a_circle ... ok",
        "test orbit::keeps_its_energy ... ok",
        "$ ",
    ];
    let rows: Vec<rodd::Row> = lines
        .iter()
        .enumerate()
        .map(|(i, text)| rodd::Row {
            key: format!("{i:04}"),
            text: (*text).to_owned(),
            ..rodd::Row::default()
        })
        .collect();
    let patch = rodd::Patch {
        view: "term:t1".to_owned(),
        class: "editor".to_owned(),
        hub: 1,
        base: 0,
        version: 1,
        env_epoch: 0,
        ops: vec![rodd::Op::Reset(rows)],
        images: Vec::new(),
        styles: Vec::new(),
        term: None,
        model: None,
    };
    let data = serde_json::to_value(patch)
        .map_err(|e| villa::Error::internal("The scene's rows are not rows.").with_source(e))?;
    app.term_told(&TermMsg::Event {
        event: "view-patch".to_owned(),
        data,
    });
    // a turn of the run loop draws the rows into the grid; a picture has none
    app.sync_terms(b);
    Ok(())
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use lykill::KeyEvent;
    use skel::event::{NHSHELL_BUTTON_PRESSED, PointerEv, Record, ScrollEv, ShellEvent};

    use super::*;
    use crate::scene::made;

    // Proves: the card of a value comes only after the pointer rested, a key, a press and a scroll end it, and it does
    // not lie over the name that it is of.
    #[test]
    fn the_card_of_a_resting_pointer_comes_late_ends_at_once_and_leaves_the_name_free() {
        saman::entry(|b| {
            let theme = crate::scene::theme_named("dark").unwrap();
            let mut app = App::new(b).unwrap();
            app.add_window(WINDOW, (1440, 900), 120);
            made::state(b, &mut app, "file").unwrap();
            draw(b, &mut app, &theme, "rundebug-stop-dark").unwrap();
            let (at, name) = name_in_text(&mut app).unwrap();
            let pointer = |state: u32, button: u32| PointerEv {
                x: f64::from(at.0.0),
                y: f64::from(at.1.0),
                button,
                state,
            };
            let step = |app: &mut App, event: ShellEvent| {
                app.step(Record::new(event, WINDOW, 0)).unwrap();
            };
            step(&mut app, ShellEvent::PointerMotion(pointer(0, 0)));
            assert_eq!(app.debug_rests_on(WINDOW), Some(name));
            assert!(!app.resting_card(WINDOW), "the card came before the rest");

            // under the name, where the card stands
            let below = (at.0, Lp(at.1.0 + 30.0));
            let card = |app: &mut App| {
                assert!(app.debug_hover_card(b, WINDOW, at, "128"));
                show(b, app, &theme).unwrap();
                assert!(app.resting_card(WINDOW));
            };
            card(&mut app);
            // while a list is open, a point hits the list or nothing
            assert!(
                app.docs.docs().hit(WINDOW, below).is_some(),
                "the card does not stand under the name"
            );
            assert!(
                app.docs.docs().hit(WINDOW, at).is_none(),
                "the card covers the name"
            );

            app.pick_key(b, WINDOW, KeyEvent::ch('a'));
            assert!(!app.resting_card(WINDOW), "a key left the card");

            card(&mut app);
            step(
                &mut app,
                ShellEvent::Button(pointer(NHSHELL_BUTTON_PRESSED, 0x110)),
            );
            step(&mut app, ShellEvent::Button(pointer(0, 0x110)));
            assert!(!app.resting_card(WINDOW), "a press left the card");

            card(&mut app);
            let scroll = ScrollEv {
                dy: 40.0,
                ..ScrollEv::default()
            };
            step(&mut app, ShellEvent::Scroll(scroll));
            assert!(!app.resting_card(WINDOW), "a scroll left the card");
        })
        .unwrap();
    }
}
