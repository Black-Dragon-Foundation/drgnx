//! Starting and steering a session past the plain buttons (docs/guide/debugging.md, "Start a session" and "In a stop"):
//! run without debugging, launch.json, the choice among several sessions, an attached program, hot reload.

use std::path::Path;

use serde_json::{Value, json};

use super::rows::DebugRow;
use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// What a new launch.json holds.
const LAUNCH_JSON: &str = "{\n  \"version\": \"0.2.0\",\n  \"configurations\": []\n}\n";

impl App {
    /// The command ID of this part; none: it is another's.
    pub(super) fn control_command(
        &mut self,
        os: u64,
        root: &Path,
        id: &str,
    ) -> Option<villa::Result<()>> {
        match id {
            "debug.run-without-debugging" => {
                if let Some(d) = self.debugger.get_mut(root) {
                    d.quiet = true;
                }
                Some(self.debug_start(os, None))
            }
            "debug.disconnect" => Some(self.debug_control(os, "debug.disconnect", "disconnect")),
            "debug.stop-and-kill" => {
                Some(self.debug_control(os, "debug.stop-and-kill", "stop-and-kill"))
            }
            "debug.hot-reload" => Some(self.hot_reload(os, root)),
            "debug.open-launch-json" => {
                self.open_launch_json(os, root);
                Some(Ok(()))
            }
            _ => None,
        }
    }

    /// Whether a debugged program of window OS's project is stopped.
    pub(crate) fn debug_paused(&self, os: u64) -> bool {
        let d = self.root_at(os).and_then(|r| self.debugger.get(r));
        let stop = d.and_then(|d| d.data.session());
        stop.is_some_and(|s| s.state == "stopped")
    }

    /// What the status bar says of the debug session of window OS's project; empty: none runs.
    pub(crate) fn debug_words(&self, os: u64) -> String {
        let d = self.root_at(os).and_then(|r| self.debugger.get(r));
        let Some(s) = d.and_then(|d| d.data.session()) else {
            return String::new();
        };
        let state = match &s.stop {
            Some(stop) => format!("paused on {}", stop.reason),
            None => s.state.clone(),
        };
        format!("{} \u{b7} {state}", s.name)
    }

    /// The file of the caret's changed functions go into the stopped program.
    fn hot_reload(&mut self, os: u64, root: &Path) -> villa::Result<()> {
        let session = self.debug_session(os)?;
        let (path, _) = self.debug_caret(os)?;
        let params = json!({ "session": session, "path": path });
        ask!(
            self,
            root.to_path_buf(),
            Value,
            "debug/hot-reload",
            params,
            DEADLINE,
            DebugMsg::Reloaded
        );
        Ok(())
    }

    /// ROOT's `.vscode/launch.json` opens in window OS; one with no configuration is made when there is none.
    fn open_launch_json(&mut self, os: u64, root: &Path) {
        let file = root.join(".vscode").join("launch.json");
        let post = self.post.clone();
        self.io.run("app:launch-json", move |b| {
            if !eitri::fs::is_file(b, &file) {
                if let Some(dir) = file.parent() {
                    eitri::fs::create_dir_all(b, dir)?;
                }
                eitri::fs::write(b, &file, LAUNCH_JSON)?;
            }
            post.send(Msg::Created {
                window: os,
                path: file,
            });
            Ok(())
        });
        // the list is read again at its next look
        if let Some(d) = self.debugger.get_mut(root) {
            d.configs = super::Configs::Unread;
        }
    }

    /// The session of ROW is the one that the view shows and the buttons act on.
    pub(super) fn debug_pick_session(&mut self, os: u64, row: DebugRow) -> villa::Result<Changed> {
        let Some(root) = self.debug_root(os) else {
            return Ok(Changed::Nothing);
        };
        if let Some(d) = self.debugger.get_mut(&root) {
            d.data.picked = row.path;
            d.at = None;
        }
        self.debug_state(&root);
        self.sync_debugger(&root);
        Ok(self.all_dirty())
    }
}

/// What a hot reload took and left, for the console.
pub(super) fn reloaded(answer: &Value) -> Vec<String> {
    let names = answer["patched"].as_array().map_or(0, Vec::len);
    let mut said = vec![format!("Hot reload: {names} functions took the new code.")];
    for skip in answer["skipped"].as_array().into_iter().flatten() {
        said.push(format!(
            "Not taken: {}: {}",
            skip["name"].as_str().unwrap_or_default(),
            skip["why"].as_str().unwrap_or_default()
        ));
    }
    said
}
