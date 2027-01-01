//! What the editor does after the events of one turn: the keys, what a key or a click asked of the palette and the start
//! page, and what a command asked of the desktop. The run loop ([`crate::run`]) and the tests call this one function, so a
//! test drives the path that the user drives.

use crate::chooser::Request;
use crate::clipboard::owner::Act;
use crate::frame::{App, Changed, WindowAct};
use crate::paste::Pasted;
use crate::project::Wanted;

/// What a turn asks of the desktop: the shell in the editor, a record in a test.
pub trait Desktop {
    /// Do ACT for window WINDOW. After [`WindowAct::Close`] the app forgets the window itself.
    fn act(&mut self, window: u64, act: &WindowAct) -> villa::Result<()>;
    /// The desktop's title of window WINDOW (its window list, its task bar) is TITLE.
    fn set_title(&mut self, window: u64, title: &str) -> villa::Result<()>;
    /// Ask the desktop's file chooser for REQUEST.
    fn choose(&mut self, request: Request);
    /// The text on the clipboard; none when it holds no text. It never waits for another program.
    fn paste(&mut self) -> villa::Result<Option<Pasted>>;
    /// Whether the clipboard has what this editor put there.
    fn owns_clipboard(&mut self) -> bool;
    /// The text that the shell names ID (a preedit or a commit of an input method), taken once; none when it has none.
    fn text(&mut self, id: u32) -> Option<String>;
    /// Let an input method compose in window WINDOW (ON), or not.
    fn text_input(&mut self, window: u64, on: bool) -> u32;
    /// The text of the field that has window WINDOW's text input, and who changed it; the cursor is at its end. It is
    /// never logged.
    fn text_surrounding(&mut self, window: u64, text: &str, cause: skel::ime::Cause);
    /// The field of window WINDOW that takes text next is one of a password, or is not.
    fn text_secret(&mut self, _window: u64, _secret: bool) {}
    /// Where that field's caret is, RECT (x, y, width, height) in the window's surface pixels.
    fn text_cursor(&mut self, window: u64, rect: [i32; 4]);
    /// Make a window SIZE logical px with TITLE: its id and its scale in 120ths.
    fn new_window(&mut self, _size: (i32, i32), _title: &str) -> villa::Result<(u64, u32)> {
        Err(villa::Error::unavailable(
            "This desktop makes no second window.",
        ))
    }
}

impl App {
    /// The turn after the events: [`Changed::Quit`] when the last window closed.
    pub fn turn(&mut self, b: &saman::Blocking, desk: &mut dyn Desktop) -> villa::Result<Changed> {
        self.read_composed(desk);
        self.note_offer(desk);
        self.find_select();
        let mut out = Changed::Nothing;
        loop {
            let mut did = vec![
                self.run_held(b),
                // a click came before the keys of this turn
                self.run_clipboard(b),
                self.run_pasts(b),
                self.run_keys(b)?,
                self.run_palette(b),
                self.run_start()?,
                self.run_calls(b),
            ];
            // a key, a row or a button asked: it is done in this turn, whatever ran the command
            for (window, act) in self.take_shell_acts() {
                if act == WindowAct::Close {
                    self.finish_held(b, desk, window);
                }
                if act == WindowAct::Close && self.stays_open(window) {
                    did.push(self.all_dirty());
                    continue;
                }
                if matches!(act, WindowAct::NewWindow | WindowAct::NewWindowOn(_)) {
                    let size = self.next_window_size().unwrap_or_else(|| {
                        self.window(window)
                            .map_or(crate::run::DEFAULT_SIZE, |w| w.size)
                    });
                    let title = self.title();
                    did.push(match desk.new_window(size, &title) {
                        Ok((id, scale)) => {
                            self.add_window(id, size, scale);
                            self.window_came(window, id);
                            if let WindowAct::NewWindowOn(folder) = &act {
                                self.ask_open(id, "project.open", Wanted::Path(folder.clone()));
                            }
                            self.all_dirty()
                        }
                        Err(e) => self.command_failed("window.new-for-project", &e),
                    });
                    continue;
                }
                let done = desk.act(window, &act);
                if act == WindowAct::Close {
                    did.push(self.window_closed(window));
                }
                match done {
                    Err(e) if matches!(act, WindowAct::Copy(_)) => {
                        self.pieces.take(Act::ClipboardLost);
                        did.push(self.command_failed("file.copy-path", &e));
                    }
                    Err(e) if matches!(act, WindowAct::CopyText { .. }) => {
                        self.pieces.take(Act::ClipboardLost);
                        did.push(self.command_failed("edit.copy", &e));
                    }
                    Err(e) => tracing::warn!("the window {window} could not do {act:?}: {e}"),
                    Ok(()) => {}
                }
            }
            // a paste takes the clipboard after what was copied before it, and its place before the keys after it
            let pasted = self.paste.take();
            if let Some(ask) = pasted {
                did.push(self.paste_newest(b, ask, desk));
            }
            let into = self.field_paste.take();
            if let Some(ask) = into {
                did.push(self.paste_into_field(b, ask, desk));
            }
            if let Some(os) = self.take_term_paste() {
                did.push(self.term_paste(os, desk));
            }
            for more in did {
                if more != Changed::Nothing && out != Changed::Quit {
                    out = more;
                }
            }
            if (pasted.is_none() && into.is_none() && !self.held_can_run()) || out == Changed::Quit
            {
                break;
            }
        }
        while let Some(request) = self.take_chooser() {
            desk.choose(request);
        }
        self.read_offers(desk);
        // the Clipboard and the History show what all of this left, and where a paste goes in
        self.note_targets();
        self.sync_debug_reads();
        // the debugger takes its own choices first: the settings take all that is left in their windows
        let picked = self.take_debug_given();
        let settings = picked
            | self.take_settings(b)
            | self.sync_settings()
            | self.sync_readings()
            | self.sync_work();
        if settings {
            self.closed_colours.recheck();
        }
        if settings
            | self.colours_sync()
            | self.sync_clipboard(b)
            | self.code_sync(b)
            | self.offer_sync()
            | self.sync_forgets()
            | self.sync_rules()
            | self.sync_extensions()
            | self.sync_terms(b)
            | self.keep_scm_messages(b)
            | self.keep_work_fields(b)
            | self.sync_pasts(b)
            | self.sync_reviews()
            | self.sync_cards()
            | self.sync_find()
            | self.sync_marks()
            | self.sync_debug_filter()
            | self.sync_suggestions()
            | self.sync_debug_lit()
            | self.sync_graph()
            | self.sync_inline_values()
            | self.sync_exception_line()
            | self.sync_debug_secret()
        {
            let drawn = self.all_dirty();
            if out == Changed::Nothing {
                out = drawn;
            }
        }
        for drawn in [self.sync_agents(), self.sync_menu(), self.sync_card()] {
            if out == Changed::Nothing {
                out = drawn;
            }
        }
        self.sync_titles(desk);
        // last: the turn may have moved the focus
        self.sync_text_input(desk);
        self.keep_places();
        Ok(out)
    }
}
