//! Every view of the editor in one window, as one run of the editor installs them. Each scene and each test of a
//! view has that view alone, so none of them saw two views that drew each other's rows. test-pattern: table

use smidja::{Origin, Region, Vis};

use super::{WINDOW, agents, extensions, made, panels, views};
use crate::frame::App;

/// A view: the scene that fills it, and a word of one of its rows.
const VIEWS: [(&str, &str); 8] = [
    ("scm-changes-dark", "solver.rs"),
    ("rundebug-stop-dark", "orbit::solve"),
    ("extensions-list-dark", "Rust"),
    ("work-tree", "Keep each request until its reply is sent"),
    ("explorer", "README.md"),
    ("agents-states-dark", "Codex"),
    ("terminal-tile-dark", "running 2 tests"),
    // the first row: the page opens in the terminal's tile, which is half as high, and builds only what it shows
    ("settings-modified-dark", "Largest copy"),
];

/// Every word that the views of APP show, and the rows of its texts.
fn words(app: &mut App) -> String {
    let roots: Vec<_> = {
        let docs = app.docs.documents();
        let ids = docs.instances();
        ids.into_iter().filter_map(|i| docs.root(i)).collect()
    };
    let mut all = app.window_rows(WINDOW).join("\n");
    all.push('\n');
    all.push_str(&app.term_grid_words());
    for root in roots {
        all.push('\n');
        all.push_str(&app.docs.docs().text(&mut app.engine, root));
    }
    all
}

fn frames(b: &saman::Blocking, app: &mut App, theme: &mot::Theme) {
    for _ in 0..2 {
        app.sync_chrome();
        app.scene_frame(b, WINDOW, theme).unwrap();
    }
}

/// Fill the view of SCENE the first time, as its own picture does.
fn fill(b: &saman::Blocking, app: &mut App, theme: &mot::Theme, scene: &str) {
    match scene.split('-').next() {
        Some("scm" | "rundebug" | "terminal") => panels::draw(b, app, theme, scene),
        Some("extensions") => extensions::draw(b, app, theme, scene),
        Some("work") => views::draw(b, app, theme, scene),
        Some("agents") => agents::draw(b, app, theme, scene),
        Some("settings") => super::settings::draw(b, app, theme, scene),
        _ => Ok(()),
    }
    .unwrap();
    frames(b, app, theme);
}

/// Show the view of SCENE again, now that the others are installed too.
fn show_again(b: &saman::Blocking, app: &mut App, theme: &mot::Theme, scene: &str) {
    let side = match scene.split('-').next() {
        Some("agents") => Some(Region::Right),
        Some("scm" | "rundebug" | "explorer") => Some(Region::Left),
        _ => None,
    };
    if let Some(side) = side {
        app.intent(WINDOW, |d, w| d.side(w, side, Vis::Show, Origin::User))
            .unwrap();
    }
    let view = match scene.split('-').next() {
        Some("scm") => Some(crate::scm::DOC),
        Some("rundebug") => Some(crate::debug::DOC),
        Some("explorer") => Some(crate::workbench::FILES),
        _ => None,
    };
    if let Some(view) = view {
        app.go_to_view(WINDOW, view, false).unwrap();
    }
    match scene.split('-').next() {
        Some("work") => {
            app.open_work_tab(WINDOW).unwrap();
        }
        Some("extensions") => {
            app.open_extensions(WINDOW).unwrap();
        }
        Some("settings") => {
            app.open_settings(WINDOW).unwrap();
        }
        _ => {}
    }
    frames(b, app, theme);
}

// Catches: a view that draws the rows of another with its own form, which ends the editor on the first row.
#[test]
fn every_view_shows_its_rows_with_all_the_others_installed() {
    saman::entry(|b| {
        let theme = crate::scene::theme_named("dark").unwrap();
        // the view that installs last is the one that would take the others' rows: both orders
        for backwards in [false, true] {
            let mut views = VIEWS;
            if backwards {
                views.reverse();
            }
            let mut app = App::new(b).unwrap();
            app.add_window(WINDOW, (1440, 900), 120);
            made::state(b, &mut app, "file").unwrap();
            for (scene, row) in views {
                fill(b, &mut app, &theme, scene);
                let drawn = words(&mut app);
                assert!(drawn.contains(row), "{scene}: {drawn}");
            }
            for (scene, row) in views {
                show_again(b, &mut app, &theme, scene);
                let drawn = words(&mut app);
                assert!(drawn.contains(row), "{scene}, again: {drawn}");
            }
        }
    })
    .unwrap();
}
