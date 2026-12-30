//! The `restore` scenes: what a window says when not all is as it was left (docs/develop/restore.md, "The scenes"). Nothing
//! is read from disk.

use super::WINDOW;
use super::made::{self, ROOT};
use crate::frame::App;
use crate::restore::{acts, writer};
use mot::Theme;
use smidja::{How, TabId};
use std::path::{Path, PathBuf};

/// The size of these scenes, that of the approved pictures.
pub(super) const SIZE: (i32, i32) = (960, 480);

/// The size of the scene of a folder that is gone: the Explorer, which says it, has room.
pub(super) const WIDE: (i32, i32) = (1280, 480);

/// The line that the user was at, from 0.
const LINE: u32 = 213;

/// The part of a file that shows, from line 208.
const GATE: &str = "impl Gateway {
    // Oldest first: a reply never waits behind a newer one.
    pub fn push(&mut self, reply: Reply) {
        self.pending.push_back(reply);
    }

    pub fn run(&mut self, patience: u64) {
        for reply in self.pending.drain(..) {
            self.send(reply, patience);
        }
    }
}

impl Reply {
    pub fn id(&self) -> u64 {
        self.id
    }
}
";

fn at(name: &str) -> PathBuf {
    Path::new(ROOT).join(name)
}

/// The file NAME of the project shows in a tab, which is given back.
fn tab(app: &mut App, name: &str) -> villa::Result<TabId> {
    app.open_tab(WINDOW, &at(name), How::Pin)?;
    app.current_tab(WINDOW)
        .ok_or_else(|| villa::Error::internal("The scene has no tab."))
}

/// The tab of a text of 240 lines, at [`LINE`].
fn text(app: &mut App, name: &str) -> villa::Result<TabId> {
    let before = "// A part of the gateway.\n".repeat(207);
    let after = "// A part of the gateway.\n".repeat(20);
    let path = at(name);
    let doc = skjal::Document::made(&path, &format!("{before}{GATE}{after}"));
    app.hold_made(path, doc);
    tab(app, name)
}

/// The tab of the file NAME, which cannot be read for a reason of KIND. The user was at line LINE of it.
fn unread(app: &mut App, name: &str, kind: villa::Kind, line: u32) -> villa::Result<TabId> {
    let path = at(name);
    app.hold_made_not_read(path.clone(), kind);
    let tab = tab(app, name)?;
    app.restore.hold_made_place(tab.0, path, line);
    app.show_tab(tab.0);
    Ok(tab)
}

/// The state of the scene NAME, in APP; the texts get their colours.
pub(super) fn draw(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    name: &str,
) -> villa::Result<()> {
    let hub = made::ready()?;
    app.hub_state.set(&mut app.engine, hub);
    let mut words = name.split('-').skip(1);
    let state = words.next().unwrap_or_default();
    if state == "damaged" {
        made::start(app, "start-ready");
        app.welcome.say_damaged(&mut app.engine);
        app.sync_chrome();
        return Ok(());
    }
    made::explorer(app, name);
    made::no_agents(app, name, false);
    let main = text(app, "src/main.rs")?;
    let gateway = text(app, "src/gateway.rs")?;
    let mut front = gateway;
    match state {
        "held" => {
            for tab in [main, gateway] {
                app.restore.hold_made_tab(tab.0);
            }
            app.hold_made_loading(at("src/gateway.rs"));
            app.show_tab(gateway.0);
        }
        "gone" if words.next() == Some("thin") => {
            app.hold_made_not_read(at("src/queue.rs"), villa::Kind::NotFound);
            tab(app, "src/queue.rs")?;
            app.split_file_tab(WINDOW, &at("src/queue.rs"))?;
            let queue = app.current_tab(WINDOW).unwrap_or(gateway);
            app.restore
                .hold_made_place(queue.0, at("src/queue.rs"), LINE);
            app.show_tab(queue.0);
        }
        "gone" => front = unread(app, "src/queue.rs", villa::Kind::NotFound, LINE)?,
        "right" => front = unread(app, "keys.toml", villa::Kind::Refused, 39)?,
        "full" => {
            app.notices
                .post(writer::refused(Some(&skra::Trouble::DiskFull)));
        }
        "forget" => {
            app.notices.post(acts::question(12, 20));
        }
        "folder" => {
            app.welcome.set_home(Some(PathBuf::from("/projects")));
            app.hold_made_gone(WINDOW, PathBuf::from(ROOT));
        }
        _ => {}
    }
    app.sync_chrome();
    if !matches!(state, "held" | "right") {
        app.scene_frame(b, WINDOW, theme)?;
        super::colour(b, app, theme)?;
        for tab in [main, gateway] {
            if let Some(view) = app.view_of_tab(tab) {
                let docs = app.docs.documents();
                docs.goto_line(&mut app.engine, view, LINE as usize, 0);
            }
        }
        // the status bar says the line
        app.sync_chrome();
    }
    app.keys_to(WINDOW, Some(front));
    Ok(())
}
