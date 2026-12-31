//! The `extensions` scenes: the Extensions view with a made list, and its questions (pictures 1 to 6 and 12 of the
//! design "Languages and agents come from extensions").

use std::path::PathBuf;

use mot::Theme;
use smidja::{Region, Vis};

use super::WINDOW;
use super::made::{ROOT, ready};
use crate::frame::App;
use crate::project::Project;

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
    if state == "available" {
        app.open_projects.show(Project::unread(PathBuf::from(ROOT)));
    }
    app.hold_extensions(WINDOW, state)?;
    // the first frame binds the page to its tab, the next one holds its rows
    for _ in 0..2 {
        app.sync_chrome();
        app.scene_frame(b, WINDOW, theme)?;
    }
    Ok(())
}
