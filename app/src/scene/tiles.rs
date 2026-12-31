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
        // a tab is held over the first tile, at its right side
        "drop" => {
            let first = app.group_ids(WINDOW).first().copied();
            app.set_drop_mark(first.map(|g| (g, "Drop: a new tile at the right")));
        }
        _ => {
            return Err(villa::Error::invalid(
                "There is no such scene of the tiles.",
            ));
        }
    }
    Ok(())
}
