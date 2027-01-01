//! Show markup and the why-audit as commands (spec 9.9, docs/guide/customising.md "Show markup").
//!
//! - `ui.show-markup DOCUMENT` opens the Luau file that defines the document in a tab beside the focused group: the
//!   user's override when there is one, else a reference copy of the part the editor ships. A document written in Rust
//!   has no file: one notice says that its look changes with a rebuild.
//! - `ui.why X Y` says the chain of cells from what the window draws at the point to the model fields it read.
//!
//! A handler of the registry only checks and names the call; [`App::ui_command`] does it, as `chrome.reset` does.

use kvardi::Lp;
use serde_json::{Value, json};
use smidja::{How, MoveTarget, OpenOpts, Origin, Ref, Side};
use tidindi::{DedupTag, Level, Notice};

use crate::chrome::MarkupSource;
use crate::frame::{App, Changed};

bod::command! {
    id: "ui.show-markup",
    title: "Show the markup of a document",
    doc: "Open the Luau source of the document DOCUMENT (a name such as `title_row`, `status_bar` or `notices`) in a tab beside the focused group. The source is your override when you have one, else a copy of the part the editor ships. A document written in Rust has no Luau source: a notice says so.",
    args: bod::ArgSpec::of(&[("document", "The document's name.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| {
        let document = args["document"].as_str().ok_or_else(|| {
            villa::Error::invalid("ui.show-markup needs a `document`, the name of a document.")
        })?;
        Ok(json!({ "ui": "show-markup", "document": document }))
    },
}

bod::command! {
    id: "ui.why",
    title: "Why is this drawn",
    doc: "Say the chain of cells from what the window draws at the point (X, Y), in logical pixels of the window, back to the state and the model fields it read.",
    args: bod::ArgSpec {
        args: vec![
            bod::Arg {
                name: "x".to_string(),
                kind: bod::ArgKind::Number,
                required: true,
                doc: "The point's distance from the window's left edge.".to_string(),
            },
            bod::Arg {
                name: "y".to_string(),
                kind: bod::ArgKind::Number,
                required: true,
                doc: "The point's distance from the window's top edge.".to_string(),
            },
        ],
    },
    exposure: bod::Exposure::KeyOnly,
    group: bod::Group::at(bod::Menu::Help, 1, 1).short("Why does this look so"),
    handler: |_cx, args| {
        match (args["x"].as_f64(), args["y"].as_f64()) {
            (Some(x), Some(y)) => Ok(json!({ "ui": "why", "x": x, "y": y })),
            _ => Err(villa::Error::invalid("ui.why needs numbers `x` and `y`.")),
        }
    },
}

impl App {
    /// Run the UI command ID (`ui.show-markup`, `ui.why`) with ARGS in OS window OS, as the user.
    pub fn ui_command(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        args: Value,
    ) -> villa::Result<Changed> {
        let v = self.registry.run(id, args, &mut bod::Cx::user())?;
        match v["ui"].as_str() {
            Some("show-markup") => {
                let document = v["document"].as_str().unwrap_or_default().to_owned();
                self.show_markup(b, os, &document)
            }
            Some("why") => {
                let at = (
                    Lp(v["x"].as_f64().unwrap_or_default() as f32),
                    Lp(v["y"].as_f64().unwrap_or_default() as f32),
                );
                self.say_why(os, at)
            }
            _ => Err(villa::Error::invalid("A UI action names no kind.")),
        }
    }

    /// The Luau module and line that built the block under the pointer AT in OS window OS: what the hover link tells
    /// the markup tab to highlight. None over a block that Rust code built, or over nothing.
    pub fn hover_site(&self, os: u64, at: kvardi::WindowPos) -> Option<mynd::Site> {
        self.docs.docs().site_at(os, self.lp_at(os, at))
    }

    /// The line the last pointer move found under the pointer (None over a block that Rust code built, or over nothing):
    /// the markup pane of MODULE takes it to decorate its line (`Documents::hover_link`).
    pub fn hover_link(&self) -> Option<&mynd::Site> {
        self.hover.as_ref()
    }

    /// Link the blocks that line LINE of module MODULE built (the markup tab's hover, the reverse of
    /// [`App::hover_site`]): the next frame draws each with a ring. A line that built none ends the link. `Redraw`
    /// when the link changed.
    pub fn link_source_line(&mut self, module: &str, line: u32) -> Changed {
        let docs = self.docs.documents();
        let blocks = docs.blocks_on(module, line);
        if blocks == docs.linked() {
            return Changed::Nothing;
        }
        docs.link(blocks);
        self.all_dirty()
    }

    fn show_markup(&mut self, b: &saman::Blocking, os: u64, name: &str) -> villa::Result<Changed> {
        match self.docs.markup_source(b, name)? {
            MarkupSource::Rust(_) => {
                self.notices.post(Notice {
                    source: "ui".into(),
                    level: Level::Info,
                    title: format!("{name} is written in Rust"),
                    text: format!(
                        "The look of `{name}` is Rust code: a change needs a rebuild. A Luau override of its type changes it at once."
                    ),
                    key: Some(DedupTag(format!("ui:markup:{name}"))),
                    ..Notice::default()
                });
                Ok(self.all_dirty())
            }
            MarkupSource::File(path) => {
                let path = path
                    .to_str()
                    .ok_or_else(|| villa::Error::invalid("The source's path is not text."))?
                    .to_owned();
                self.intent_keeping_text(os, |d, w| {
                    let (_, tab) = d.open(
                        w,
                        Ref::File { path, at: None },
                        How::Pin,
                        OpenOpts::default(),
                        Origin::User,
                    )?;
                    let (Some(t), Some(g)) = (tab, d.active_group(w)) else {
                        return Ok(());
                    };
                    // beside the focused group when the layout has room; else the tab stays in it. The only tab of a tile
                    // stays: a move to its own edge would show the text in two tiles
                    if d.tabs_of(g).len() > 1
                        && let Err(why) =
                            d.move_tab(t, MoveTarget::NewGroup(g, Side::Right), Origin::User)
                    {
                        tracing::debug!("the markup's tab stays in its group: {why}");
                    }
                    Ok(())
                })
                .map_err(|r| villa::Error::refused(r.to_string()))?;
                Ok(self.all_dirty())
            }
        }
    }

    fn say_why(&mut self, os: u64, at: (Lp, Lp)) -> villa::Result<Changed> {
        let why = self
            .docs
            .documents()
            .why_at(&mut self.engine, os, at)
            .ok_or_else(|| villa::Error::not_found("The window draws nothing at that point."))?;
        self.notices.post(Notice {
            source: "ui".into(),
            level: Level::Info,
            title: "Why this is drawn".into(),
            text: why.to_string(),
            key: Some(DedupTag("ui:why".into())),
            ..Notice::default()
        });
        Ok(self.all_dirty())
    }
}
