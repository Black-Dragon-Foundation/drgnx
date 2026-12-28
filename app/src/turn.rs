//! What the editor does after the events of one turn: the keys, what a key or a click asked of the palette and the start
//! page, and what a command asked of the desktop. The run loop ([`crate::run`]) and the tests call this one function, so a
//! test drives the path that the user drives.

use crate::chooser::Request;
use crate::frame::{App, Changed, WindowAct};

/// What a turn asks of the desktop: the shell in the editor, a record in a test.
pub trait Desktop {
    /// Do ACT for window WINDOW. After [`WindowAct::Close`] the app forgets the window itself.
    fn act(&mut self, window: u64, act: &WindowAct) -> villa::Result<()>;
    /// Ask the desktop's file chooser for REQUEST.
    fn choose(&mut self, request: Request);
    /// The text that the shell names ID (a preedit or a commit of an input method), taken once; none when it has none.
    fn text(&mut self, id: u32) -> Option<String>;
    /// Let an input method compose in window WINDOW (ON), or not.
    fn text_input(&mut self, window: u64, on: bool) -> u32;
    /// The text of the field that has window WINDOW's text input, and who changed it; the cursor is at its end. It is
    /// never logged.
    fn text_surrounding(&mut self, window: u64, text: &str, cause: skel::ime::Cause);
    /// Where that field's caret is, RECT (x, y, width, height) in the window's surface pixels.
    fn text_cursor(&mut self, window: u64, rect: [i32; 4]);
}

impl App {
    /// The turn after the events: [`Changed::Quit`] when the last window closed.
    pub fn turn(&mut self, b: &saman::Blocking, desk: &mut dyn Desktop) -> villa::Result<Changed> {
        self.read_composed(desk);
        let mut out = self.run_keys(b)?;
        for more in [self.run_palette(b), self.run_start()?] {
            if more != Changed::Nothing {
                out = more;
            }
        }
        // a key, a row or a button asked: it is done in this turn, whatever ran the command
        for (window, act) in self.take_shell_acts() {
            let done = desk.act(window, &act);
            if act == WindowAct::Close && self.window_closed(window) == Changed::Quit {
                out = Changed::Quit;
            }
            match done {
                Err(e) if matches!(act, WindowAct::Copy(_)) => {
                    // a copy from a file's view is the text's, else the Explorer's path
                    let id = match self.docs.documents().focused_view(window) {
                        Some(_) => "edit.copy",
                        None => "file.copy-path",
                    };
                    out = self.command_failed(id, &e);
                }
                Err(e) => tracing::warn!("the window {window} could not do {act:?}: {e}"),
                Ok(()) => {}
            }
        }
        while let Some(request) = self.take_chooser() {
            desk.choose(request);
        }
        // last: the turn may have moved the focus
        self.sync_text_input(desk);
        Ok(out)
    }
}
