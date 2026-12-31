//! The scenes of Source Control (`scm-*`), Run and Debug at a stop (`rundebug-stop`, `rundebug-exception`) and a
//! terminal in a tile
//! (`terminal-tile`): the hub's answers are made here and told to the views as the link would tell them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mot::Theme;
use serde_json::json;
use smidja::{Region, Vis};

use super::WINDOW;
use super::made::{ROOT, ready};
use crate::debug::DebugMsg;
use crate::frame::App;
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
        run_and_debug(app, name)?;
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

fn run_and_debug(app: &mut App, name: &str) -> villa::Result<()> {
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
                "frames": [frame(1, "orbit::solve", 5), frame(2, "main", 9)],
                "scopes": [{"name": "Locals", "reference": 100, "expensive": false, "variables": [
                    {"name": "step", "value": "128"},
                    {"name": "body", "value": "Body {..}", "reference": 5, "memory": "0x7ffd10"},
                    {"name": "error", "value": "0.0004"},
                ]}],
            },
        }],
        "watches": ["body.mass"],
        "breakpoints": [{"path": file, "points": [
            {"id": 1, "line": 5, "enabled": true, "condition": "step > 100"},
            {"id": 2, "line": 7, "enabled": true, "log": "error {error}"},
        ]}],
        "functions": [{"name": "orbit::reset"}],
        "filters": [{"adapter": "lldb", "filter": "rust_panic", "label": "Rust: on panic", "on": true}],
    });
    // a raised exception, a second thread, library frames and a stack that goes on
    if name.starts_with("rundebug-exception") {
        let stop = &mut state["sessions"][0]["stop"];
        stop["reason"] = json!("exception");
        stop["exception"] =
            json!({"type": "KeyError", "message": "'nut-m6' is not in the price list"});
        stop["threads"] = json!([{"id": 1, "name": "main"}, {"id": 2, "name": "worker-2"}]);
        let library = |id: i64| json!({"id": id, "name": "std::rt::lang_start", "path": "/rustc/x/rt.rs", "line": 1});
        let frames = [
            frame(1, "orbit::solve", 5),
            frame(2, "main", 9),
            library(3),
            library(4),
        ];
        stop["frames"] = json!(frames);
        stop["total_frames"] = json!(40);
    }
    let got = serde_json::from_value(state).map_err(bad)?;
    app.debug_told(Path::new(ROOT), &DebugMsg::State(Ok(got)));
    let got = serde_json::from_value(json!({"result": "5.97e24"})).map_err(bad)?;
    let told = DebugMsg::Evaluated {
        expr: "body.mass".to_owned(),
        watch: true,
        got: Ok(got),
    };
    app.debug_told(Path::new(ROOT), &told);
    // a turn of the run loop does this; a picture has none
    app.sync_marks();
    app.sync_exception_line();
    Ok(())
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
