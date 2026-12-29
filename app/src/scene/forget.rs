//! The `forget` scenes: the page that deletes a text, alone in its window. The places are made up (`crate::forget`).

use mot::Theme;
use smidja::{Region, Vis};

use super::WINDOW;
use super::made::ready;
use crate::frame::App;

/// The state of the scene NAME, up to the frame before the last one.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let state = name.split('-').nth(1).unwrap_or_default();
    let hub = ready()?;
    app.hub_state.set(&mut app.engine, hub);
    app.intent(WINDOW, |d, w| {
        d.side(w, Region::Left, Vis::Hide, smidja::Origin::User)?;
        d.side(w, Region::Right, Vis::Hide, smidja::Origin::User)
    })
    .map_err(|why| villa::Error::refused(why.to_string()))?;
    app.hold_forget(WINDOW, state)?;
    // the list is there after the first frame, and has the keys
    for _ in 0..2 {
        app.sync_forgets();
        app.sync_chrome();
        app.scene_frame(b, WINDOW, theme)?;
    }
    Ok(())
}
