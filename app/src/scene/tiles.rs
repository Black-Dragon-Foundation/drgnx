//! The `tiles` scenes: the file scene's window with more than one tile, in the states of the tiles (`app/src/tiles.rs`).

use crate::frame::App;
use mot::Theme;
use smidja::{Region, Vis};

use super::WINDOW;

/// Make the state of the scene NAME in APP, which shows the file scene's files.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let state = name.split('-').nth(1).unwrap_or_default();
    // many tiles need the whole width: a tile is at least 320 × 160
    if state == "many" {
        for region in [Region::Left, Region::Right] {
            app.intent(WINDOW, |d, w| {
                d.side(w, region, Vis::Hide, smidja::Origin::User)
            })
            .map_err(|why| villa::Error::refused(why.to_string()))?;
        }
    }
    let commands: &[&str] = match state {
        "many" => &[
            "tile.split-right",
            "tile.split-down",
            "tile.split-right",
            "tile.split-down",
        ],
        _ => &["tile.split-right"],
    };
    for id in commands {
        app.scene_frame(b, WINDOW, theme)?;
        app.tile_command(b, WINDOW, id)?;
    }
    // the letters are placed by what the last frame laid out
    app.scene_frame(b, WINDOW, theme)?;
    match state {
        "split" | "many" => {}
        "resize" => {
            app.tile_command(b, WINDOW, "tile.resize")?;
        }
        "full" => {
            app.tile_command(b, WINDOW, "tile.full-size")?;
        }
        "letters" => {
            app.tile_command(b, WINDOW, "tile.switcher")?;
        }
        // a tab is held over the first tile, at one of its sides
        "drop" | "readme" => {
            let side = match name.split('-').nth(2) {
                Some("into") => None,
                Some("left") => Some(smidja::Side::Left),
                Some("up") => Some(smidja::Side::Up),
                Some("down") => Some(smidja::Side::Down),
                _ => Some(smidja::Side::Right),
            };
            let first = app.group_ids(WINDOW).first().copied();
            app.set_drop_mark(first.map(|g| (g, side)));
        }
        // the agents panel is hidden: the tiles have its width, and the status bar keeps its button
        "hidden" => {
            app.run_id(b, WINDOW, "agent.toggle", serde_json::Value::Null);
        }
        // the pointer is on the tab that does not show: its close button comes
        "hover" => {
            app.run_id(b, WINDOW, "settings.open", serde_json::Value::Null);
            app.scene_frame(b, WINDOW, theme)?;
            // a scene takes no turn, which is what writes the rows of the page
            app.scene_settings(false, &[], "");
            app.scene_frame(b, WINDOW, theme)?;
            let card = app
                .cards(WINDOW)
                .get(2)
                .copied()
                .ok_or_else(|| villa::Error::internal("The scene has no tile."))?;
            let at = kvardi::WindowPos {
                x: f64::from(card.x.0 + 40.0),
                y: f64::from(card.y.0 + 19.0),
            };
            app.pointer_move(WINDOW, at);
        }
        // a split beside a page that is alone in its tile: the new tile is empty and says so
        "empty" => {
            app.run_id(b, WINDOW, "settings.open", serde_json::Value::Null);
            app.scene_frame(b, WINDOW, theme)?;
            app.tile_command(b, WINDOW, "tile.split-down")?;
            app.scene_frame(b, WINDOW, theme)?;
            app.tile_command(b, WINDOW, "tile.split-down")?;
            app.scene_settings(false, &[], "");
        }
        _ => {
            return Err(villa::Error::invalid(
                "There is no such scene of the tiles.",
            ));
        }
    }
    Ok(())
}
