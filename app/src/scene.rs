//! `drgnx scene NAME --out DIR [--scale 1|1.25|1.5|1.75|2] [--theme dark|light|hc]`: a named look scene drawn off screen
//! at 1440 by 900 logical px (a `narrow` one at 640 by 900), written as `NAME.png` and `NAME-facts.json` (the geometry that the rows
//! assert).
//!
//! A scene is the live window's picture: the same function draws it ([`App::scene_frame`], the documents' own frame, with
//! the shipped chrome parts) and the same compose puts it in pixels (`glitnir::backing`), so a scene's side-by-side is a
//! statement about the live window. [`SCENES`] names them.

mod agents;
mod agents_new;
mod agents_talk;
mod clipboard;
mod disk;
#[cfg(test)]
mod every_view;
mod extensions;
mod forget;
mod history;
mod kit;
mod made;
mod many;
mod menus;
mod panels;
mod restore;
mod review;
mod settings;
mod tiles;
mod views;

use crate::frame::App;
use glitnir::backing::Backing;
use glitnir::committed::Committed;
use glitnir::frames::gap_px;
use kvardi::{Lp, Scale};
use mot::{Theme, Token};
use serde_json::{Value, json};
use smidja::{FocusTarget, Origin, Region};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};

/// The scenes, each with the theme it shows. A `window` scene is the editor with no project and a hub that is not there; a
/// `palette` scene is the same window with the palette open over it and [`PALETTE_QUERY`] typed; in `palette-selected` the
/// whole field is selected. A `start` scene is the
/// start page of a hub that answers, with recent projects and what indexing runs on. An `explorer` scene is a project
/// with its Explorer (folders, a long name, change marks, an empty folder) and the index in the state of the name. A
/// `file` scene is the project with a source file open in a tab; its text has colours when the grammars are there, and
/// `goto-line` is that window with quick open asking for a line, and `file-dock-focus` has a split centre and the focus in
/// the Explorer's list; `file-held` is an open that waits for a place, with the notice that says so;
/// `file-select` has a selection over several lines, `file-code-select` one over coloured code, and `file-side` a view
/// that is moved to the side for its cursor; `file-unsaved` has files that are not saved, `file-window-closed` and
/// `file-next-start` say that the text of some is kept and that it is back, and `file-composing` has a text that an input
/// method still composes, with four cursors. `file-cursors`, `file-folds` (with cursors in a fold), `file-columns` (a
/// column selection), `file-replaced` (after a typed character), `file-limit` and `file-composed` have several cursors.
/// `file-one`, `file-unkept`, `file-closing`, `file-damaged` and `file-refused` each show a notice of typing and saving,
/// `file-undone` the words after an undo with no step, and `file-pasting` a paste that waits for its text. A file that
/// changed on the disk (`scene/disk.rs`): `file-came` and `file-seen` have the lines that came in, `file-branch`,
/// `file-absent`, `file-names`, `file-changed`, `file-gone`, `file-nottext`, `file-noread`, `file-nosave`, `file-stripkeys`,
/// `file-notsaved` (after a save that wrote nothing), `file-whole` (the two texts cannot be joined; `file-whole-long`: with
/// a long name) and `file-narrow` (that in two panes) a strip, `file-compare` and `file-yours` the compare view, `file-told`
/// and `file-several` the notice of files that do not show, `file-asks` their list, `file-kept` the list of kept texts, and
/// `file-beside` the notice of a text that a save set aside. `file-lose` is a strip that asks once more before a private
/// file's text goes (`file-lose-secret`: a text with a secret inside). `file-unkept-narrow` and `file-notsaved-narrow`
/// are the same states in a narrow window. A `clipboard` scene is the Clipboard beside a file (docs/develop/clipboard.md
/// names its states). A `history` scene is the History of a file, or the page of its project (docs/develop/history.md names
/// its states). A `forget` scene is the page that deletes a text: with its places, with the field, while it looks,
/// with each kind of place, after a delete that failed at one place and after one that did not, and with the question
/// before a whole set of backups goes. An `agents` scene is the Agents panel (docs/develop/agents-panel.md names its
/// states). A `title` scene is a low window for its title row and its status bar: `title-400` to `title-1920` are that
/// wide, `title-long` has a project with a long name, `title-both` has agents that run, `title-two` is one of two windows, `title-none` has no project, and
/// in `title-hover` the pointer is on the project's name. A `projects` scene is the list of projects: `projects-many` has
/// more than fit, `projects-none` only the open one. A `kit` scene is every part of the kit in every state, with its name.
/// `file-markdown` and `file-dockerfile` show a file of a document pack with its colours; a `file-pack` scene shows the
/// question of the strip about a pack that is not installed, while it installs, after it failed, and in a narrow window.
/// A `menu` scene has an open menu, and a `card` scene the card of the search field (docs/develop/ui.md names their
/// states). A `restore` scene is a window where not all is as it was left (docs/develop/restore.md names its states).
/// An `extensions` scene is the Extensions view with a made list, or one of its questions.
/// The `*-readme-*` scenes are the pictures of the repository's README.
pub static SCENES: [(&str, &str); 745] = [
    ("window-dark", "dark"),
    ("window-light", "light"),
    ("window-hc", "high-contrast"),
    ("palette-dark", "dark"),
    ("palette-light", "light"),
    ("palette-hc", "high-contrast"),
    ("palette-selected-dark", "dark"),
    ("palette-selected-light", "light"),
    ("palette-selected-hc", "high-contrast"),
    ("palette-composing-dark", "dark"),
    ("palette-composing-light", "light"),
    ("palette-composing-hc", "high-contrast"),
    ("start-ready", "dark"),
    ("start-light", "light"),
    ("start-hc", "high-contrast"),
    ("start-long", "dark"),
    ("start-opening-dark", "dark"),
    ("start-opening-light", "light"),
    ("start-opening-hc", "high-contrast"),
    ("start-opening-folder-dark", "dark"),
    ("start-opening-folder-light", "light"),
    ("start-opening-folder-hc", "high-contrast"),
    ("start-waiting", "dark"),
    ("start-no-gpu", "dark"),
    ("explorer-ready", "dark"),
    ("explorer-light", "light"),
    ("explorer-hc", "high-contrast"),
    ("explorer-selected", "dark"),
    ("explorer-tab", "dark"),
    ("explorer-empty", "dark"),
    ("explorer-focus", "dark"),
    ("explorer-listing", "dark"),
    ("explorer-filter", "dark"),
    ("explorer-composing-dark", "dark"),
    ("explorer-composing-light", "light"),
    ("explorer-composing-hc", "high-contrast"),
    ("explorer-dialog-dark", "dark"),
    ("explorer-dialog-light", "light"),
    ("explorer-dialog-hc", "high-contrast"),
    ("explorer-away", "dark"),
    ("explorer-away-light", "light"),
    ("explorer-away-hc", "high-contrast"),
    ("explorer-refused", "dark"),
    ("explorer-at-work", "dark"),
    ("explorer-paused", "dark"),
    ("explorer-more", "dark"),
    ("explorer-changed", "dark"),
    ("explorer-long-dark", "dark"),
    ("explorer-away-small-dark", "dark"),
    ("file-dark", "dark"),
    ("file-light", "light"),
    ("file-hc", "high-contrast"),
    ("file-dock-focus-dark", "dark"),
    ("file-dock-focus-light", "light"),
    ("file-dock-focus-hc", "high-contrast"),
    ("file-counts-dark", "dark"),
    ("file-opening-dark", "dark"),
    ("file-opening-light", "light"),
    ("file-opening-hc", "high-contrast"),
    ("file-held-dark", "dark"),
    ("file-held-light", "light"),
    ("file-held-hc", "high-contrast"),
    ("file-closed-dark", "dark"),
    ("file-closed-light", "light"),
    ("file-closed-hc", "high-contrast"),
    ("file-binary-dark", "dark"),
    ("file-binary-light", "light"),
    ("file-binary-hc", "high-contrast"),
    ("file-unreadable-dark", "dark"),
    ("file-unreadable-light", "light"),
    ("file-unreadable-hc", "high-contrast"),
    ("file-deleted-dark", "dark"),
    ("file-deleted-light", "light"),
    ("file-deleted-hc", "high-contrast"),
    ("file-empty-dark", "dark"),
    ("file-empty-light", "light"),
    ("file-empty-hc", "high-contrast"),
    ("file-loading-dark", "dark"),
    ("file-loading-light", "light"),
    ("file-loading-hc", "high-contrast"),
    ("file-select-dark", "dark"),
    ("file-select-light", "light"),
    ("file-select-hc", "high-contrast"),
    ("file-code-select-dark", "dark"),
    ("file-code-select-light", "light"),
    ("file-code-select-hc", "high-contrast"),
    ("file-side-dark", "dark"),
    ("file-side-light", "light"),
    ("file-side-hc", "high-contrast"),
    ("file-unsaved-dark", "dark"),
    ("file-unsaved-light", "light"),
    ("file-unsaved-hc", "high-contrast"),
    ("file-window-closed-dark", "dark"),
    ("file-window-closed-light", "light"),
    ("file-window-closed-hc", "high-contrast"),
    ("file-table-dark", "dark"),
    ("file-table-light", "light"),
    ("file-table-hc", "high-contrast"),
    ("file-next-start-dark", "dark"),
    ("file-next-start-light", "light"),
    ("file-next-start-hc", "high-contrast"),
    ("file-composing-dark", "dark"),
    ("file-composing-light", "light"),
    ("file-composing-hc", "high-contrast"),
    ("file-cursors-dark", "dark"),
    ("file-cursors-light", "light"),
    ("file-cursors-hc", "high-contrast"),
    ("file-folds-dark", "dark"),
    ("file-folds-light", "light"),
    ("file-folds-hc", "high-contrast"),
    ("file-columns-dark", "dark"),
    ("file-columns-light", "light"),
    ("file-columns-hc", "high-contrast"),
    ("file-replaced-dark", "dark"),
    ("file-replaced-light", "light"),
    ("file-replaced-hc", "high-contrast"),
    ("file-limit-dark", "dark"),
    ("file-limit-light", "light"),
    ("file-limit-hc", "high-contrast"),
    ("file-composed-dark", "dark"),
    ("file-composed-light", "light"),
    ("file-composed-hc", "high-contrast"),
    ("file-one-dark", "dark"),
    ("file-one-light", "light"),
    ("file-one-hc", "high-contrast"),
    ("file-unkept-dark", "dark"),
    ("file-unkept-light", "light"),
    ("file-unkept-hc", "high-contrast"),
    ("file-unkept-narrow-dark", "dark"),
    ("file-unkept-narrow-light", "light"),
    ("file-unkept-narrow-hc", "high-contrast"),
    ("file-closing-dark", "dark"),
    ("file-closing-light", "light"),
    ("file-closing-hc", "high-contrast"),
    ("file-damaged-dark", "dark"),
    ("file-damaged-light", "light"),
    ("file-damaged-hc", "high-contrast"),
    ("file-undone-dark", "dark"),
    ("file-undone-light", "light"),
    ("file-undone-hc", "high-contrast"),
    ("file-refused-dark", "dark"),
    ("file-refused-light", "light"),
    ("file-refused-hc", "high-contrast"),
    ("file-pasting-dark", "dark"),
    ("file-pasting-light", "light"),
    ("file-pasting-hc", "high-contrast"),
    ("file-came-dark", "dark"),
    ("file-came-light", "light"),
    ("file-came-hc", "high-contrast"),
    ("file-seen-dark", "dark"),
    ("file-seen-light", "light"),
    ("file-seen-hc", "high-contrast"),
    ("file-branch-dark", "dark"),
    ("file-branch-light", "light"),
    ("file-branch-hc", "high-contrast"),
    ("file-compare-dark", "dark"),
    ("file-compare-light", "light"),
    ("file-compare-hc", "high-contrast"),
    ("file-absent-dark", "dark"),
    ("file-absent-light", "light"),
    ("file-absent-hc", "high-contrast"),
    ("file-names-dark", "dark"),
    ("file-names-light", "light"),
    ("file-names-hc", "high-contrast"),
    ("file-changed-dark", "dark"),
    ("file-changed-light", "light"),
    ("file-changed-hc", "high-contrast"),
    ("file-yours-dark", "dark"),
    ("file-yours-light", "light"),
    ("file-yours-hc", "high-contrast"),
    ("file-gone-dark", "dark"),
    ("file-gone-light", "light"),
    ("file-gone-hc", "high-contrast"),
    ("file-nottext-dark", "dark"),
    ("file-nottext-light", "light"),
    ("file-nottext-hc", "high-contrast"),
    ("file-noread-dark", "dark"),
    ("file-noread-light", "light"),
    ("file-noread-hc", "high-contrast"),
    ("file-nosave-dark", "dark"),
    ("file-nosave-light", "light"),
    ("file-nosave-hc", "high-contrast"),
    ("file-stripkeys-dark", "dark"),
    ("file-stripkeys-light", "light"),
    ("file-stripkeys-hc", "high-contrast"),
    ("file-lose-dark", "dark"),
    ("file-lose-light", "light"),
    ("file-lose-hc", "high-contrast"),
    ("file-lose-secret-dark", "dark"),
    ("file-lose-secret-light", "light"),
    ("file-lose-secret-hc", "high-contrast"),
    ("file-lose-secret-narrow-dark", "dark"),
    ("file-lose-secret-narrow-light", "light"),
    ("file-lose-secret-narrow-hc", "high-contrast"),
    ("file-notsaved-dark", "dark"),
    ("file-notsaved-light", "light"),
    ("file-notsaved-hc", "high-contrast"),
    ("file-notsaved-narrow-dark", "dark"),
    ("file-notsaved-narrow-light", "light"),
    ("file-notsaved-narrow-hc", "high-contrast"),
    ("file-whole-dark", "dark"),
    ("file-whole-light", "light"),
    ("file-whole-hc", "high-contrast"),
    ("file-whole-long-dark", "dark"),
    ("file-whole-long-light", "light"),
    ("file-whole-long-hc", "high-contrast"),
    ("file-narrow-dark", "dark"),
    ("file-narrow-light", "light"),
    ("file-narrow-hc", "high-contrast"),
    ("file-told-dark", "dark"),
    ("file-told-light", "light"),
    ("file-told-hc", "high-contrast"),
    ("file-several-dark", "dark"),
    ("file-several-light", "light"),
    ("file-several-hc", "high-contrast"),
    ("file-asks-dark", "dark"),
    ("file-asks-light", "light"),
    ("file-asks-hc", "high-contrast"),
    ("file-kept-dark", "dark"),
    ("file-kept-light", "light"),
    ("file-kept-hc", "high-contrast"),
    ("file-beside-dark", "dark"),
    ("file-beside-light", "light"),
    ("file-beside-hc", "high-contrast"),
    ("file-markdown-dark", "dark"),
    ("file-markdown-light", "light"),
    ("file-markdown-hc", "high-contrast"),
    ("file-wide-dark", "dark"),
    ("file-wide-light", "light"),
    ("file-wide-hc", "high-contrast"),
    ("file-dockerfile-dark", "dark"),
    ("file-dockerfile-light", "light"),
    ("file-dockerfile-hc", "high-contrast"),
    ("file-pack-asks-dark", "dark"),
    ("file-pack-asks-light", "light"),
    ("file-pack-asks-hc", "high-contrast"),
    ("file-pack-works-dark", "dark"),
    ("file-pack-works-light", "light"),
    ("file-pack-works-hc", "high-contrast"),
    ("file-pack-failed-dark", "dark"),
    ("file-pack-failed-light", "light"),
    ("file-pack-failed-hc", "high-contrast"),
    ("file-pack-narrow-dark", "dark"),
    ("file-pack-narrow-light", "light"),
    ("file-pack-narrow-hc", "high-contrast"),
    ("goto-line-dark", "dark"),
    ("scm-changes-dark", "dark"),
    ("scm-conflict-dark", "dark"),
    ("scm-empty-dark", "dark"),
    ("scm-marks-dark", "dark"),
    ("scm-marks-light", "light"),
    ("scm-marks-all-dark", "dark"),
    ("scm-narrow-marks-dark", "dark"),
    ("scm-refused-dark", "dark"),
    ("scm-narrow-refused-dark", "dark"),
    ("scm-narrow-dark", "dark"),
    ("rundebug-stop-dark", "dark"),
    ("rundebug-stop-light", "light"),
    ("rundebug-exception-dark", "dark"),
    ("rundebug-exception-light", "light"),
    ("rundebug-narrow-dark", "dark"),
    ("rundebug-narrow-light", "light"),
    ("rundebug-edit-dark", "dark"),
    ("rundebug-edit-light", "light"),
    ("rundebug-menu-dark", "dark"),
    ("rundebug-menu-light", "light"),
    ("rundebug-hover-dark", "dark"),
    ("rundebug-hover-light", "light"),
    ("rundebug-idle-dark", "dark"),
    ("rundebug-idle-light", "light"),
    ("rundebug-set-dark", "dark"),
    ("rundebug-set-light", "light"),
    ("rundebug-console-dark", "dark"),
    ("rundebug-console-light", "light"),
    ("rundebug-source-dark", "dark"),
    ("rundebug-source-light", "light"),
    ("rundebug-memory-dark", "dark"),
    ("rundebug-memory-light", "light"),
    ("rundebug-machine-dark", "dark"),
    ("rundebug-machine-light", "light"),
    ("rundebug-objects-dark", "dark"),
    ("rundebug-objects-light", "light"),
    ("rundebug-long-dark", "dark"),
    ("rundebug-long-light", "light"),
    ("rundebug-values-dark", "dark"),
    ("rundebug-values-light", "light"),
    ("rundebug-found-dark", "dark"),
    ("rundebug-found-light", "light"),
    ("terminal-tile-dark", "dark"),
    ("extensions-list-dark", "dark"),
    ("extensions-available-dark", "dark"),
    ("extensions-updates-dark", "dark"),
    ("extensions-page-dark", "dark"),
    ("extensions-more-dark", "dark"),
    ("extensions-others-dark", "dark"),
    ("extensions-others-light", "light"),
    ("extensions-others-narrow", "dark"),
    ("extensions-agent-dark", "dark"),
    ("extensions-agent-light", "light"),
    ("extensions-agenthosts-narrow", "dark"),
    ("extensions-agentargs-narrow", "dark"),
    ("extensions-agentbad-dark", "dark"),
    ("extensions-agentbad-light", "light"),
    ("extensions-agentask-dark", "dark"),
    ("extensions-agentask-light", "light"),
    ("extensions-announced-dark", "dark"),
    ("extensions-announced-light", "light"),
    ("extensions-gone-dark", "dark"),
    ("extensions-gone-light", "light"),
    ("extensions-unchecked-dark", "dark"),
    ("extensions-foreign-dark", "dark"),
    ("extensions-foreign-light", "light"),
    ("extensions-parserbuild-dark", "dark"),
    ("extensions-parserbuild-light", "light"),
    ("extensions-parserlong-dark", "dark"),
    ("extensions-parserfail-dark", "dark"),
    ("extensions-parserfail-light", "light"),
    ("extensions-parseroff-dark", "dark"),
    ("extensions-parseroff-light", "light"),
    ("extensions-parseron-dark", "dark"),
    ("extensions-parseron-light", "light"),
    ("extensions-first-dark", "dark"),
    ("extensions-progress-dark", "dark"),
    ("extensions-offline-dark", "dark"),
    ("extensions-narrow-dark", "dark"),
    ("clipboard-dark", "dark"),
    ("clipboard-light", "light"),
    ("clipboard-hc", "high-contrast"),
    ("clipboard-narrow-dark", "dark"),
    ("clipboard-narrow-light", "light"),
    ("clipboard-narrow-hc", "high-contrast"),
    ("clipboard-empty-dark", "dark"),
    ("clipboard-empty-light", "light"),
    ("clipboard-empty-hc", "high-contrast"),
    ("clipboard-deleted-dark", "dark"),
    ("clipboard-deleted-light", "light"),
    ("clipboard-deleted-hc", "high-contrast"),
    ("clipboard-search-light", "light"),
    ("clipboard-text-dark", "dark"),
    ("clipboard-nohit-dark", "dark"),
    ("clipboard-secret-dark", "dark"),
    ("clipboard-large-dark", "dark"),
    ("clipboard-asked-dark", "dark"),
    ("clipboard-failed-dark", "dark"),
    ("clipboard-asks-dark", "dark"),
    ("clipboard-full-dark", "dark"),
    ("clipboard-other-dark", "dark"),
    ("clipboard-alone-dark", "dark"),
    ("clipboard-many-dark", "dark"),
    ("clipboard-on-dark", "dark"),
    ("clipboard-nodeleted-dark", "dark"),
    ("clipboard-newer-dark", "dark"),
    ("clipboard-ignored-dark", "dark"),
    ("clipboard-open-dark", "dark"),
    ("clipboard-medium-dark", "dark"),
    ("clipboard-bottom-dark", "dark"),
    ("clipboard-low-dark", "dark"),
    ("clipboard-deletednohit-dark", "dark"),
    ("clipboard-nocopied-dark", "dark"),
    ("clipboard-nooutside-dark", "dark"),
    ("clipboard-nohere-dark", "dark"),
    ("clipboard-heredeleted-dark", "dark"),
    ("clipboard-undo-dark", "dark"),
    ("clipboard-long-dark", "dark"),
    ("clipboard-readonly-dark", "dark"),
    ("clipboard-name-dark", "dark"),
    ("clipboard-rtl-dark", "dark"),
    ("clipboard-here-dark", "dark"),
    ("clipboard-small-dark", "dark"),
    ("clipboard-small-light", "light"),
    ("clipboard-small-hc", "high-contrast"),
    ("clipboard-smalllines-dark", "dark"),
    ("clipboard-smallreplace-dark", "dark"),
    ("clipboard-smallwait-dark", "dark"),
    ("clipboard-smalldeleted-dark", "dark"),
    ("clipboard-smallpinned-dark", "dark"),
    ("clipboard-smallasks-dark", "dark"),
    ("clipboard-smallnohit-dark", "dark"),
    ("clipboard-smallsearch-light", "light"),
    ("clipboard-smallindent-dark", "dark"),
    ("clipboard-smalllow-dark", "dark"),
    ("clipboard-smallfield-dark", "dark"),
    ("clipboard-smallyank-dark", "dark"),
    ("clipboard-marks-light", "light"),
    ("clipboard-marks-dark", "dark"),
    ("clipboard-marks-hc", "high-contrast"),
    ("clipboard-unequal-dark", "dark"),
    ("clipboard-pinned-dark", "dark"),
    ("clipboard-naming-dark", "dark"),
    ("clipboard-edit-dark", "dark"),
    ("clipboard-narrowedit-dark", "dark"),
    ("clipboard-editasks-dark", "dark"),
    ("clipboard-narroweditasks-dark", "dark"),
    ("clipboard-smallmarks-dark", "dark"),
    ("clipboard-smallnaming-dark", "dark"),
    ("forget-light", "light"),
    ("forget-dark", "dark"),
    ("forget-hc", "high-contrast"),
    ("forget-asks-dark", "dark"),
    ("forget-looks-dark", "dark"),
    ("forget-many-dark", "dark"),
    ("forget-failed-dark", "dark"),
    ("forget-done-dark", "dark"),
    ("forget-some-dark", "dark"),
    ("forget-whole-dark", "dark"),
    ("forget-whole-narrow-dark", "dark"),
    ("forget-set-dark", "dark"),
    ("forget-set-narrow-dark", "dark"),
    ("history-back-dark", "dark"),
    ("history-back-light", "light"),
    ("history-back-hc", "high-contrast"),
    ("history-out-dark", "dark"),
    ("history-out-light", "light"),
    ("history-out-hc", "high-contrast"),
    ("history-tile-dark", "dark"),
    ("history-more-dark", "dark"),
    ("history-compare-dark", "dark"),
    ("history-selection-dark", "dark"),
    ("history-gap-dark", "dark"),
    ("history-gone-dark", "dark"),
    ("history-search-dark", "dark"),
    ("history-nohit-dark", "dark"),
    ("history-empty-dark", "dark"),
    ("history-project-dark", "dark"),
    ("history-deleted-dark", "dark"),
    ("history-asks-dark", "dark"),
    ("history-again-dark", "dark"),
    ("history-secret-dark", "dark"),
    ("history-undone-dark", "dark"),
    ("history-menu-dark", "dark"),
    ("agents-need-dark", "dark"),
    ("agents-need-light", "light"),
    ("agents-quiet-dark", "dark"),
    ("agents-states-dark", "dark"),
    ("agents-ask-dark", "dark"),
    ("agents-askkeys-dark", "dark"),
    ("agents-againcard-dark", "dark"),
    ("agents-againcard-light", "light"),
    ("agents-again-dark", "dark"),
    ("agents-again-light", "light"),
    ("agents-again-hc", "high-contrast"),
    ("agents-againp-dark", "dark"),
    ("agents-againp-light", "light"),
    ("agents-againp-hc", "high-contrast"),
    ("agents-againf-dark", "dark"),
    ("agents-againf-light", "light"),
    ("agents-againoff-dark", "dark"),
    ("agents-againcopy-dark", "dark"),
    ("agents-againthin-dark", "dark"),
    ("agents-rules-dark", "dark"),
    ("agents-rules-light", "light"),
    ("agents-rulesopen-dark", "dark"),
    ("agents-rulesopen-light", "light"),
    ("agents-ruleswide-dark", "dark"),
    ("agents-ruleswide-light", "light"),
    ("agents-rulestry-dark", "dark"),
    ("agents-rulespage-narrow-dark", "dark"),
    ("agents-rulespage-narrow-light", "light"),
    ("agents-talkruled-dark", "dark"),
    ("agents-talkruled-light", "light"),
    ("agents-talkruledopen-dark", "dark"),
    ("agents-talkruledopen-light", "light"),
    ("agents-values-dark", "dark"),
    ("agents-values-light", "light"),
    ("agents-valuesopen-dark", "dark"),
    ("agents-valuesopen-light", "light"),
    ("agents-own-dark", "dark"),
    ("agents-gone-dark", "dark"),
    ("agents-budget-dark", "dark"),
    ("agents-raise-dark", "dark"),
    ("agents-took-dark", "dark"),
    ("agents-broken-dark", "dark"),
    ("agents-many-dark", "dark"),
    ("agents-menu-dark", "dark"),
    ("agents-end-dark", "dark"),
    ("agents-away-dark", "dark"),
    ("agents-empty-dark", "dark"),
    ("agents-forty-dark", "dark"),
    ("agents-name-dark", "dark"),
    ("agents-command-dark", "dark"),
    ("agents-thin-dark", "dark"),
    ("agents-commandhint-dark", "dark"),
    ("agents-commandkeys-dark", "dark"),
    ("agents-endone-dark", "dark"),
    ("agents-talk-dark", "dark"),
    ("agents-newer-dark", "dark"),
    ("agents-talkask-dark", "dark"),
    ("agents-talktwo-dark", "dark"),
    ("agents-change-dark", "dark"),
    ("agents-talkchange-dark", "dark"),
    ("agents-talknote-dark", "dark"),
    ("agents-failed-dark", "dark"),
    ("agents-talkaway-dark", "dark"),
    ("agents-past-dark", "dark"),
    ("agents-early-dark", "dark"),
    ("agents-back-dark", "dark"),
    ("agents-inside-dark", "dark"),
    ("agents-unread-dark", "dark"),
    ("agents-talkmenu-dark", "dark"),
    ("agents-talkthin-dark", "dark"),
    ("agents-tab-dark", "dark"),
    ("agents-tabask-dark", "dark"),
    ("agents-tabpast-dark", "dark"),
    ("agents-marked-dark", "dark"),
    ("agents-new-dark", "dark"),
    ("agents-newmissing-dark", "dark"),
    ("agents-newfailed-dark", "dark"),
    ("agents-newpick-dark", "dark"),
    ("agents-newnosign-dark", "dark"),
    ("agents-newnosign-light", "light"),
    ("agents-newnosignthin-dark", "dark"),
    ("agents-newnosignthin-light", "light"),
    ("agents-earlier-dark", "dark"),
    ("agents-earliermenu-dark", "dark"),
    ("agents-earlierone-dark", "dark"),
    ("agents-earlierall-dark", "dark"),
    ("agents-earlierfound-dark", "dark"),
    ("agents-earliernone-dark", "dark"),
    ("agents-earliermany-dark", "dark"),
    ("agents-earlierread-dark", "dark"),
    ("agents-panelmenu-dark", "dark"),
    ("agents-outside-dark", "dark"),
    ("agents-outside-light", "light"),
    ("agents-strip-narrow-dark", "dark"),
    ("agents-drawer-narrow-dark", "dark"),
    ("agents-turns-dark", "dark"),
    ("agents-stepmenu-dark", "dark"),
    ("agents-undomenu-dark", "dark"),
    ("agents-undostates-dark", "dark"),
    ("agents-tell-dark", "dark"),
    ("agents-told-dark", "dark"),
    ("review-all-dark", "dark"),
    ("review-all-light", "light"),
    ("review-more-half-dark", "dark"),
    ("review-cardstays-half-dark", "dark"),
    ("review-special-dark", "dark"),
    ("review-private-dark", "dark"),
    ("review-later-half-dark", "dark"),
    ("review-certain-half-dark", "dark"),
    ("review-works-half-dark", "dark"),
    ("review-undone-half-dark", "dark"),
    ("review-kept-half-dark", "dark"),
    ("review-finished-half-dark", "dark"),
    ("review-changed-half-dark", "dark"),
    ("review-away-half-dark", "dark"),
    ("review-both-half-dark", "dark"),
    ("review-other-half-dark", "dark"),
    ("review-askcertain-half-dark", "dark"),
    ("review-askforgood-half-dark", "dark"),
    ("review-menu-half-dark", "dark"),
    ("review-nothing-half-dark", "dark"),
    ("review-reads-half-dark", "dark"),
    ("review-list-narrow-dark", "dark"),
    ("review-text-narrow-dark", "dark"),
    ("review-card-dark", "dark"),
    ("review-cardmany-dark", "dark"),
    ("review-cardchanged-dark", "dark"),
    ("review-cardopen-dark", "dark"),
    ("review-cardtwo-half-dark", "dark"),
    ("review-cardlater-half-dark", "dark"),
    ("review-cardunsaved-half-dark", "dark"),
    ("review-cardone-half-dark", "dark"),
    ("review-cardforgood-half-dark", "dark"),
    ("review-cardbranch-half-dark", "dark"),
    ("review-cardreasons-half-dark", "dark"),
    ("review-cardnothing-half-dark", "dark"),
    ("review-cardcrash-half-dark", "dark"),
    ("review-notice-half-dark", "dark"),
    ("review-cardruns-half-dark", "dark"),
    ("review-cardstopped-half-dark", "dark"),
    ("review-cardopenone-half-dark", "dark"),
    ("review-carderror-half-dark", "dark"),
    ("review-carddisk-half-dark", "dark"),
    ("review-cardsecret-half-dark", "dark"),
    ("review-cardcommands-half-dark", "dark"),
    ("review-cardback-half-dark", "dark"),
    ("review-card-narrow-dark", "dark"),
    ("review-cardonelong-narrow-dark", "dark"),
    ("review-cardcrash-narrow-dark", "dark"),
    ("review-cardchanged-narrow-dark", "dark"),
    ("review-cardruns-narrow-dark", "dark"),
    ("review-cardtwowhy-narrow-dark", "dark"),
    ("review-carddisk-narrow-dark", "dark"),
    ("review-cardsecret-narrow-dark", "dark"),
    ("review-cardbranch-narrow-dark", "dark"),
    ("review-cardsome-narrow-dark", "dark"),
    ("review-cardsomefile-narrow-dark", "dark"),
    ("review-cardcommands-narrow-dark", "dark"),
    ("title-400-dark", "dark"),
    ("title-480-dark", "dark"),
    ("title-960-dark", "dark"),
    ("title-1920-dark", "dark"),
    ("title-long-400-dark", "dark"),
    ("title-long-480-dark", "dark"),
    ("title-long-960-dark", "dark"),
    ("title-two-dark", "dark"),
    ("tiles-split-dark", "dark"),
    ("tiles-many-dark", "dark"),
    ("tiles-resize-dark", "dark"),
    ("tiles-full-dark", "dark"),
    ("tiles-letters-dark", "dark"),
    ("tiles-drop-dark", "dark"),
    ("tiles-drop-left-dark", "dark"),
    ("tiles-drop-up-dark", "dark"),
    ("tiles-drop-down-dark", "dark"),
    ("tiles-drop-into-dark", "dark"),
    ("tiles-drop-light", "light"),
    ("tiles-hover-dark", "dark"),
    ("tiles-empty-dark", "dark"),
    ("tiles-hidden-dark", "dark"),
    ("tiles-resize-light", "light"),
    ("tiles-full-light", "light"),
    ("tiles-letters-light", "light"),
    ("tiles-resize-hc", "high-contrast"),
    ("tiles-full-hc", "high-contrast"),
    ("tiles-letters-hc", "high-contrast"),
    ("title-both-dark", "dark"),
    ("title-none-dark", "dark"),
    ("title-hover-dark", "dark"),
    ("projects-400-dark", "dark"),
    ("projects-960-dark", "dark"),
    ("projects-many-dark", "dark"),
    ("projects-none-dark", "dark"),
    ("explorer-folder-question-dark", "dark"),
    ("explorer-folder-question-light", "light"),
    ("explorer-folder-question-open-dark", "dark"),
    ("explorer-folder-question-open-light", "light"),
    ("menu-text-dark", "dark"),
    ("menu-off-dark", "dark"),
    ("menu-offkey-dark", "dark"),
    ("menu-file-dark", "dark"),
    ("menu-folder-dark", "dark"),
    ("menu-tab-dark", "dark"),
    ("menu-edge-dark", "dark"),
    ("menu-keyboard-dark", "dark"),
    ("menu-clipboard-dark", "dark"),
    ("menu-agent-dark", "dark"),
    ("menu-lines-dark", "dark"),
    ("menu-path-dark", "dark"),
    ("menu-project-dark", "dark"),
    ("menu-status-dark", "dark"),
    ("menu-notice-dark", "dark"),
    ("menu-field-dark", "dark"),
    ("card-400-dark", "dark"),
    ("card-480-dark", "dark"),
    ("card-960-dark", "dark"),
    ("card-1920-dark", "dark"),
    ("card-file-dark", "dark"),
    ("card-edit-dark", "dark"),
    ("card-selection-dark", "dark"),
    ("card-view-dark", "dark"),
    ("card-go-dark", "dark"),
    ("card-run-dark", "dark"),
    ("card-run-light", "light"),
    ("card-agents-dark", "dark"),
    ("card-window-dark", "dark"),
    ("card-help-dark", "dark"),
    ("card-all-dark", "dark"),
    ("card-typed-dark", "dark"),
    ("card-typedfile-dark", "dark"),
    ("card-tiles-dark", "dark"),
    ("card-low-dark", "dark"),
    ("restore-held-dark", "dark"),
    ("restore-gone-dark", "dark"),
    ("restore-gone-thin-dark", "dark"),
    ("restore-right-dark", "dark"),
    ("restore-damaged-dark", "dark"),
    ("restore-full-dark", "dark"),
    ("restore-forget-dark", "dark"),
    ("restore-folder-dark", "dark"),
    ("restore-first-dark", "dark"),
    ("restore-waiting-dark", "dark"),
    ("restore-held-light", "light"),
    ("restore-gone-light", "light"),
    ("restore-gone-thin-light", "light"),
    ("restore-right-light", "light"),
    ("restore-damaged-light", "light"),
    ("restore-full-light", "light"),
    ("restore-forget-light", "light"),
    ("restore-folder-light", "light"),
    ("restore-first-light", "light"),
    ("restore-waiting-light", "light"),
    ("restore-held-hc", "high-contrast"),
    ("restore-gone-hc", "high-contrast"),
    ("restore-gone-thin-hc", "high-contrast"),
    ("restore-right-hc", "high-contrast"),
    ("restore-damaged-hc", "high-contrast"),
    ("restore-full-hc", "high-contrast"),
    ("restore-forget-hc", "high-contrast"),
    ("restore-folder-hc", "high-contrast"),
    ("restore-first-hc", "high-contrast"),
    ("restore-waiting-hc", "high-contrast"),
    ("kit-dark", "dark"),
    ("kit-light", "light"),
    ("kit-hc", "high-contrast"),
    ("explorer-views-dark", "dark"),
    ("explorer-views-light", "light"),
    ("explorer-views-hc", "high-contrast"),
    ("explorer-closed-dark", "dark"),
    ("explorer-closed-light", "light"),
    ("explorer-closed-hc", "high-contrast"),
    ("explorer-drawer-narrow-dark", "dark"),
    ("explorer-drawer-narrow-light", "light"),
    ("explorer-drawer-narrow-hc", "high-contrast"),
    ("settings-page-dark", "dark"),
    ("settings-page-light", "light"),
    ("settings-page-hc", "high-contrast"),
    ("settings-page-narrow-dark", "dark"),
    ("settings-page-narrow-light", "light"),
    ("settings-modified-dark", "dark"),
    ("settings-modified-light", "light"),
    ("settings-none-dark", "dark"),
    ("settings-nohub-dark", "dark"),
    ("settings-nohub-light", "light"),
    ("settings-ai-offer-dark", "dark"),
    ("settings-ai-offer-light", "light"),
    ("settings-ai-offer-hc", "high-contrast"),
    ("settings-ai-download-dark", "dark"),
    ("settings-ai-download-light", "light"),
    ("settings-ai-download-hc", "high-contrast"),
    ("settings-ai-failed-dark", "dark"),
    ("settings-ai-failed-light", "light"),
    ("settings-ai-failed-hc", "high-contrast"),
    ("work-tree-dark", "dark"),
    ("work-tree-light", "light"),
    ("work-tree-narrow-dark", "dark"),
    ("work-board-dark", "dark"),
    ("work-task-dark", "dark"),
    ("work-task-light", "light"),
    ("work-empty-dark", "dark"),
    ("markdown-side-dark", "dark"),
    ("markdown-side-light", "light"),
    ("markdown-page-dark", "dark"),
    ("markdown-long-dark", "dark"),
    ("markdown-pictures-dark", "dark"),
    ("markdown-pictures-light", "light"),
    ("cards-tab-dark", "dark"),
    ("cards-tab-light", "light"),
    ("cards-none-dark", "dark"),
    ("agents-readme-dark", "dark"),
    ("agents-readme-light", "light"),
    ("rundebug-readme-dark", "dark"),
    ("rundebug-readme-light", "light"),
    ("tiles-readme-dark", "dark"),
    ("tiles-readme-light", "light"),
];

/// What a `palette` scene has typed in the palette's field.
pub const PALETTE_QUERY: &str = "open";

/// What the field of a `*-composing-*` scene holds, and what the input method composes after it.
fn composing(name: &str) -> Option<(&'static str, &'static str)> {
    if name.starts_with("palette-composing") {
        Some(("\u{8a2d}\u{5b9a}", "\u{306b}\u{307b}\u{3093}\u{3054}"))
    } else if name.starts_with("explorer-composing") {
        Some((
            "\u{928}\u{94b}\u{91f} ",
            "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}",
        ))
    } else if name.starts_with("file-composing") {
        Some(("", "\u{306b}\u{307b}\u{3093}\u{3054}"))
    } else {
        None
    }
}

/// A scene's size in logical px.
pub const SIZE: (i32, i32) = (1440, 900);

/// The size of the scene NAME: a `narrow` one is a window with no room for the docks and the whole status bar, the page
/// that deletes a text is drawn in a small window, and a `title` or a `projects` one is low, and as wide as its name says.
fn size_of(name: &str) -> (i32, i32) {
    if let Some(size) = menus::size(name) {
        return size;
    }
    if name.starts_with("restore-folder") {
        return restore::WIDE;
    }
    if name.starts_with("restore") {
        return restore::SIZE;
    }
    if name.starts_with("review") {
        return review::size_of(name);
    }
    let low = match name.split('-').next() {
        Some("title") => Some(480),
        Some("projects") => Some(640),
        _ => None,
    };
    if let Some(high) = low {
        let wide = name.split('-').find_map(|part| part.parse().ok());
        return (wide.unwrap_or(960), high);
    }
    let narrow = name.split('-').nth(2) == Some("narrow") || name.starts_with("extensions-narrow");
    match name.starts_with("forget") {
        true if narrow => (420, 700),
        true => (900, 700),
        false if narrow => (640, SIZE.1),
        false => SIZE,
    }
}

/// The scene's one window.
const WINDOW: u64 = 1;

/// The scales that a scene is drawn at: the ones that a desktop offers.
pub const SCALES: [&str; 5] = ["1", "1.25", "1.5", "1.75", "2"];

/// What `drgnx scene` was asked for.
#[derive(Debug, PartialEq, Eq)]
pub struct SceneArgs {
    pub name: String,
    pub out: PathBuf,
    /// One of [`SCALES`].
    pub scale: &'static str,
    /// `dark`, `light` or `hc`: instead of the scene's own.
    pub theme: Option<String>,
}

impl SceneArgs {
    /// The arguments after `scene`.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<SceneArgs> {
        let (mut name, mut out, mut scale, mut theme) = (None, None, SCALES[0], None);
        let mut it = args.into_iter();
        let value = |it: &mut dyn Iterator<Item = OsString>, opt: &str| {
            it.next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| villa::Error::invalid(format!("{opt} needs a value.")))
        };
        while let Some(a) = it.next() {
            match a.to_str() {
                Some("--out") => out = Some(PathBuf::from(value(&mut it, "--out")?)),
                Some("--scale") => {
                    let asked = value(&mut it, "--scale")?;
                    let known = SCALES.into_iter().find(|s| *s == asked);
                    scale = known.ok_or_else(|| {
                        villa::Error::invalid(format!(
                            "--scale is one of {}, not {asked}.",
                            SCALES.join(", ")
                        ))
                    })?;
                }
                Some("--theme") => theme = Some(value(&mut it, "--theme")?),
                Some(s) if s.starts_with("--") => {
                    return Err(villa::Error::invalid(format!(
                        "{s} is not an option of drgnx scene."
                    )));
                }
                _ => {
                    if name.replace(a.to_string_lossy().into_owned()).is_some() {
                        return Err(villa::Error::invalid("drgnx scene draws one scene."));
                    }
                }
            }
        }
        Ok(SceneArgs {
            name: name.ok_or_else(|| villa::Error::invalid("drgnx scene needs a scene's name."))?,
            out: out.ok_or_else(|| villa::Error::invalid("drgnx scene needs --out DIR."))?,
            scale,
            theme,
        })
    }
}

/// One drawn scene.
pub struct Rendered {
    pub size: (i32, i32),
    /// Premultiplied ARGB, opaque.
    pub px: Vec<u32>,
    pub facts: Value,
}

fn theme_named(name: &str) -> villa::Result<Theme> {
    let full = match name {
        "hc" => "high-contrast",
        other => other,
    };
    Theme::builtin()
        .into_iter()
        .find(|t| t.name() == full)
        .ok_or_else(|| villa::Error::invalid(format!("There is no theme {name}.")))
}

/// The placed BOXES of a document: a block's number is its place in the list, its parent is a number too.
fn boxes(boxes: &[mynd::BoxFact]) -> Vec<Value> {
    let number: std::collections::HashMap<mynd::BlockId, usize> =
        boxes.iter().enumerate().map(|(i, x)| (x.id, i)).collect();
    boxes
        .iter()
        .map(|x| {
            let r = x.rect;
            json!({
                "parent": x.parent.and_then(|p| number.get(&p)),
                "kind": x.kind,
                "text": x.text,
                "x": r.x.0, "y": r.y.0, "w": r.w.0, "h": r.h.0,
            })
        })
        .collect()
}

/// The scene of NAME and the theme, when it ends with one.
fn state_and_theme(name: &str) -> Option<(&str, &str)> {
    let (state, theme) = name.rsplit_once('-')?;
    matches!(theme, "dark" | "light" | "hc").then_some((state, theme))
}

/// The theme that the scene NAME shows; none when there is no such scene. A scene whose name ends with a theme is there in
/// the other themes too: `clipboard-nohit-light` is `clipboard-nohit-dark` in the light theme.
fn theme_of(name: &str) -> Option<&str> {
    if let Some(scene) = SCENES.iter().find(|s| s.0 == name) {
        return Some(scene.1);
    }
    let (state, theme) = state_and_theme(name)?;
    let mut all = SCENES.iter().filter_map(|s| state_and_theme(s.0));
    all.any(|s| s.0 == state).then_some(theme)
}

/// How long the first dial of a scene's link may take. It ends at once by itself: the bound only ends a scene that would hang.
const FIRST_DIAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait until APP's own copy of the link's state says how the first dial ended, so that the frame holds it: the pages draw the
/// copy, not the link. Each change of the link is a message, so the wait is for the next one. A dial that does not end
/// within BOUND is an error, never a scene without the hub's state.
pub(crate) fn first_dial(
    b: &saman::Blocking,
    app: &mut App,
    bound: std::time::Duration,
) -> villa::Result<()> {
    use erindi::State::{Connecting, Handshake};
    let start = stund::Instant::now();
    loop {
        app.poll_hub(b)?;
        let m = app.models();
        let now = m.engine.peek(m.hub.cell());
        if now.failed.is_some() || !matches!(now.state, Connecting { .. } | Handshake { .. }) {
            return Ok(());
        }
        let left = bound.saturating_sub(start.elapsed());
        if left.is_zero() || !app.wait_told(b, left)? {
            return Err(villa::Error::unavailable(format!(
                "The scene is not drawn: the first dial of its hub link did not end in {bound:?}."
            )));
        }
    }
}

/// Draw scene NAME at SCALE (1 to 2) in THEME (the scene's own when none).
pub fn render(
    b: &saman::Blocking,
    name: &str,
    scale: impl Into<f64>,
    theme: Option<&str>,
) -> villa::Result<Rendered> {
    let scale: f64 = scale.into();
    let Some(own) = theme_of(name) else {
        let names: Vec<&str> = SCENES.iter().map(|(n, _)| *n).collect();
        return Err(villa::Error::invalid(format!(
            "There is no scene {name}: the scenes are {}.",
            names.join(", ")
        )));
    };
    let theme = theme_named(theme.unwrap_or(own))?;
    let s = Scale {
        output: scale as f32,
        ..Scale::default()
    };
    let window = size_of(name);
    let size = (
        Lp(window.0 as f32).to_px(&s).0,
        Lp(window.1 as f32).to_px(&s).0,
    );
    // the live window's frame function and compose, with its shipped chrome and the shipped fonts.
    let rt = saman::Executor::new(1)
        .map_err(|e| villa::Error::internal("The scene's pool did not start.").with_source(e))?;
    let made_up = [
        "start",
        "explorer",
        "file",
        "goto-line",
        "clipboard",
        "forget",
        "history",
        "agents",
        "title",
        "projects",
        "menu",
        "card",
        "restore",
        "review",
        "kit",
        "extensions",
        "scm",
        "rundebug",
        "terminal",
        "settings",
        "work",
        "markdown",
        "cards",
    ]
    .iter()
    .any(|p| name.starts_with(p));
    let mut app = if made_up {
        // the state is set by hand: no hub, nothing read from disk
        App::new(b)?
    } else {
        // a hub that is not there (the live editor of the same look dials one that is not there), so that the start
        // page's hub line and the status bar's hub segment say what the live window says
        let pool = rt.handle();
        let hub = erindi::Hub::open_at(
            PathBuf::from("/nonexistent-drgnx-scene/hub.sock"),
            erindi::Opts::default(),
            &pool,
        );
        let mut app = App::with_hub(b, hub, pool)?;
        first_dial(b, &mut app, FIRST_DIAL)?;
        app
    };
    app.add_window(WINDOW, window, kvardi::snap::scale_120ths(scale));
    if [
        "start",
        "explorer",
        "file",
        "goto-line",
        "title",
        "projects",
        "work",
        "markdown",
        "cards",
    ]
    .iter()
    .any(|p| name.starts_with(p))
    {
        made::state(b, &mut app, name)?;
    }
    if ["work", "markdown", "cards"]
        .iter()
        .any(|p| name.starts_with(p))
    {
        views::draw(b, &mut app, &theme, name)?;
    }
    // the states with no text have nothing to colour, and a file whose pack is asked about has no grammar yet
    let no_text = matches!(
        made::file_state(name),
        Some("binary" | "unreadable" | "empty" | "loading")
    ) || name.starts_with("file-pack");
    if name.starts_with("file") && !no_text || name.starts_with("goto-line") {
        colour(b, &mut app, &theme)?;
    }
    if name.starts_with("clipboard") {
        clipboard::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("history") {
        history::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("settings") {
        settings::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("forget") {
        forget::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("extensions") {
        extensions::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("agents-readme") {
        made::readme(b, &mut app)?;
        colour(b, &mut app, &theme)?;
    }
    if name.starts_with("agents") {
        agents::draw(b, &mut app, &theme, name)?;
    }
    if menus::size(name).is_some() {
        menus::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("restore") {
        restore::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("review") {
        review::draw(b, &mut app, &theme, name)?;
    }
    if name.starts_with("tiles") {
        if name.starts_with("tiles-readme") {
            made::readme(b, &mut app)?;
        } else {
            made::state(b, &mut app, "file")?;
        }
        colour(b, &mut app, &theme)?;
        tiles::draw(b, &mut app, &theme, name)?;
    }
    let of_views = ["scm", "rundebug", "terminal"]
        .iter()
        .any(|p| name.starts_with(p));
    if of_views {
        if name.starts_with("rundebug-readme") {
            made::readme(b, &mut app)?;
        } else {
            made::state(b, &mut app, "file")?;
        }
        colour(b, &mut app, &theme)?;
        panels::draw(b, &mut app, &theme, name)?;
    }
    let dock_focus = name.starts_with("file-dock-focus");
    if dock_focus {
        // two groups, the first one worked in last and showing `main.rs`, and then the Explorer's list has the focus
        let at = |file: &str| std::path::Path::new(made::ROOT).join(file);
        app.pin_file_tab(WINDOW, &at("Cargo.toml"))?;
        app.split_file_tab(WINDOW, &at("Cargo.toml"))?;
        app.pin_file_tab(WINDOW, &at("src/main.rs"))?;
        app.intent(WINDOW, |d, w| {
            d.focus(w, FocusTarget::Region(Region::Left), Origin::User)
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        app.scene_frame(b, WINDOW, &theme)?;
        app.docs.documents().focus_list(WINDOW, "explorer");
    }
    // the view of a file has the focus, so that the picture holds its cursor
    if name.starts_with("file") && !dock_focus {
        app.scene_frame(b, WINDOW, &theme)?;
        let view = app
            .window_boxes(WINDOW)
            .into_iter()
            .find(|x| x.kind == "view");
        match view {
            Some(at) => {
                app.docs.documents().set_focus(WINDOW, at.id);
            }
            None if made::file_state(name).is_none() => {
                return Err(villa::Error::internal("The scene has no view to focus."));
            }
            None => {}
        }
    }
    for id in made::moves(name) {
        app.cursor_command(WINDOW, id)?;
    }
    many::done(b, &mut app, name)?;
    if disk::scene(name).is_some() {
        disk::done(b, &mut app, name)?;
    }
    if name.starts_with("goto-line") {
        app.scene_frame(b, WINDOW, &theme)?;
        app.view_command(WINDOW, "view.goto-line", &Value::Null)?;
        app.scene_frame(b, WINDOW, &theme)?;
        for c in "42".chars() {
            app.key(b, WINDOW, lykill::KeyEvent::ch(c));
        }
    }
    if name.starts_with("kit") {
        app.docs.documents().register("kit", |ui, _| {
            kit::page(ui);
            Ok(())
        });
        let size = (SIZE.0 as f32, SIZE.1 as f32);
        app.docs.open_page(&mut app.engine, WINDOW, "kit", size)?;
    }
    if name.starts_with("palette") && !name.starts_with("palette-composing") {
        // the palette opens, its field takes the focus at the first frame, and the query is typed as the keys come
        app.palette_open(WINDOW, crate::palette::Mode::Commands);
        app.scene_frame(b, WINDOW, &theme)?;
        for c in PALETTE_QUERY.chars() {
            app.key(b, WINDOW, lykill::KeyEvent::ch(c));
        }
        if name.starts_with("palette-selected") {
            app.run_id(b, WINDOW, "select.all", Value::Null);
        }
    }
    if name.starts_with("title-hover") {
        app.scene_frame(b, WINDOW, &theme)?;
        let on = app.place_of(WINDOW, "title-name").map(|r| (r.x, r.y));
        app.docs.documents().hover(WINDOW, on);
    }
    if name.starts_with("projects") {
        app.scene_frame(b, WINDOW, &theme)?;
        app.project_list(WINDOW);
    }
    if name.starts_with("explorer-folder-question") {
        app.scene_frame(b, WINDOW, &theme)?;
        let open = name.starts_with("explorer-folder-question-open");
        let folder = std::path::Path::new("/srv/projects/website");
        app.ask_folder(WINDOW, folder, open);
    }
    // text that an input method still composes, after what is typed already (the look's `input-method.html`)
    if let Some((typed, composed)) = composing(name) {
        if name.starts_with("palette") {
            app.palette_open(WINDOW, crate::palette::Mode::Commands);
        }
        app.scene_frame(b, WINDOW, &theme)?;
        for c in typed.chars() {
            app.key(b, WINDOW, lykill::KeyEvent::ch(c));
        }
        app.field_input(
            b,
            WINDOW,
            mynd::TextEv::Preedit {
                text: composed.to_owned(),
                cursor: (
                    i32::try_from(composed.len()).unwrap_or(-1),
                    i32::try_from(composed.len()).unwrap_or(-1),
                ),
            },
        );
    }
    // the left panel: its list of views, the window with no panel, and the drawer of a narrow window
    if name.starts_with("explorer-views") {
        app.scene_frame(b, WINDOW, &theme)?;
        app.run_menu(b, WINDOW, crate::menus::Ask::Views);
    }
    if name.starts_with("explorer-closed") {
        app.scene_frame(b, WINDOW, &theme)?;
        app.run_id(b, WINDOW, "panel.toggle", Value::Null);
    }
    if name.starts_with("explorer-drawer") {
        app.scene_frame(b, WINDOW, &theme)?;
        app.run_id(b, WINDOW, "explorer.focus", Value::Null);
    }
    if name.starts_with("explorer-dialog") {
        // a second "Open folder…" while the first dialog is open
        for _ in 0..2 {
            app.choose(WINDOW, crate::chooser::Purpose::OpenFolder, None);
        }
    }
    if name.starts_with("start-opening-folder") {
        app.scene_frame(b, WINDOW, &theme)?;
        made::press_open_folder(b, &mut app)?;
    }
    if name == "explorer-filter" {
        // the filter's field takes the focus at the first frame, and typing selects the first file that passes
        app.scene_frame(b, WINDOW, &theme)?;
        for c in "rs".chars() {
            app.key(b, WINDOW, lykill::KeyEvent::ch(c));
        }
    }
    // a selected row or a focused button: the first frame places the blocks, then the focus goes where the scene says
    let row = name == "explorer-selected" || name.starts_with("explorer-away-");
    if row || name == "explorer-focus" {
        app.scene_frame(b, WINDOW, &theme)?;
        let kind = if row { "list" } else { "button" };
        let blocks = app.window_boxes(WINDOW);
        let at = blocks
            .iter()
            .find(|x| x.kind == kind && x.rect.y.0 > 38.0 + mynd::kit::size::HEAD)
            .ok_or_else(|| villa::Error::internal("The scene has no block to focus."))?;
        app.docs.documents().set_focus(WINDOW, at.id);
        if kind == "list" {
            for _ in 0..4 {
                let down = lykill::KeyCode::Named(lykill::Named::Down);
                app.key(b, WINDOW, lykill::KeyEvent::plain(down));
            }
        }
    }
    // a layer whose picture did not change commits none: every layer is drawn again, so that the picture holds them all
    app.docs.documents().repaint(WINDOW);
    let commits = app.scene_frame(b, WINDOW, &theme)?;
    // a part of the chrome that failed while it was built has left something out of the picture
    let problems = app.docs.take_problems();
    if !problems.is_empty() {
        return Err(villa::Error::internal(format!(
            "The scene {name} has a part that was not built: {}",
            problems.join("; ")
        )));
    }
    let placed: Vec<Arc<Committed>> = commits
        .iter()
        .filter_map(|c| Some(c.scene.as_ref()?.moved(c.props.pos)))
        .collect();
    let layers: Vec<&Committed> = placed.iter().map(|c| &**c).collect();
    let mut backing = Backing::new(size.0, size.1);
    backing.compose_layers(&layers, theme.colour(Token::Gap).to_argb(), None);
    let px = backing.pixels().to_vec();
    let rects = app.cards(WINDOW);
    let card_name = |i: usize| match (rects.len(), i) {
        (3, 0) => "explorer".to_owned(),
        (3, 1) | (1, 0) => "editor".to_owned(),
        (3, 2) => "agent".to_owned(),
        (_, i) => format!("card-{i}"),
    };
    let facts = json!({
        "scene": name,
        "theme": theme.name(),
        "scale": scale,
        "size": [size.0, size.1],
        "gap": gap_px(&s),
        "radius": theme.metric(Token::RCard).to_px(&s).0,
        "cards": rects.iter().enumerate().map(|(i, r)| {
            let r = r.to_px(&s);
            json!({ "id": i, "name": card_name(i), "x": r.x, "y": r.y, "w": r.w, "h": r.h })
        }).collect::<Vec<_>>(),
        "text": app.window_text(WINDOW),
        // the notices' words: a document of their own, over the window's
        "notices": app.notice_boxes(WINDOW).into_iter().map(|x| x.text).collect::<Vec<_>>(),
        // the palette's words: it is a document of its own, over the window's
        "palette": app.palette_text(WINDOW),
        // the rows of text that the views drew
        "rows": app.window_rows(WINDOW),
        "boxes": boxes(&app.window_boxes(WINDOW)),
        // the small list of the clipboard: a document of its own too
        "small": boxes(&app.small_boxes(WINDOW)),
        // the list of projects: one more
        "projects": boxes(&app.project_boxes(WINDOW)),
        // the open menu, and the card of the search field
        "menu": boxes(&app.menu_boxes(WINDOW)),
        "card": boxes(&app.palette_boxes(WINDOW)),
    });
    Ok(Rendered { size, px, facts })
}

/// The colours of a `file` or `clipboard` scene: the grammars are loaded, and the frames are drawn until the colours of
/// each text are there. The next parses are told there. With no grammars the text stays plain.
fn colour(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
) -> villa::Result<Option<mpsc::Receiver<()>>> {
    let env = stig::Env::process().with_profile(stig::profile());
    let (tx, rx) = mpsc::channel();
    let wake = std::sync::Arc::new(move || {
        saman::delivered(tx.send(()), "the parse of a scene");
    });
    if !app.load_grammars_now(b, &env, wake)? {
        return Ok(None);
    }
    coloured(b, app, theme, &rx)?;
    Ok(Some(rx))
}

/// Draws frames until no text and no preview waits for its colours; PARSES says that one came (5 s at most).
fn coloured(
    b: &saman::Blocking,
    app: &mut App,
    theme: &Theme,
    parses: &mpsc::Receiver<()>,
) -> villa::Result<()> {
    let deadline = stund::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        // a frame takes what came, also when nothing else changed
        app.docs.documents().repaint(WINDOW);
        app.scene_frame(b, WINDOW, theme)?;
        if !app.docs.docs().colours_wait() || stund::Instant::now() >= deadline {
            return Ok(());
        }
        while parses.try_recv().is_err() && stund::Instant::now() < deadline {
            stund::sleep_blocking(std::time::Duration::from_millis(10));
        }
    }
}

/// The scene as a PNG.
pub fn png(r: &Rendered) -> villa::Result<Vec<u8>> {
    let png_error = |e: png::EncodingError| {
        villa::Error::internal("The scene could not be encoded as a PNG.")
            .with_detail(e.to_string())
    };
    let (w, h) = (r.size.0 as u32, r.size.1 as u32);
    let mut rgb = Vec::with_capacity(r.px.len() * 3);
    for p in &r.px {
        rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(png_error)?;
    writer.write_image_data(&rgb).map_err(png_error)?;
    writer.finish().map_err(png_error)?;
    Ok(out)
}

/// Draw the scene A asks for and write its two files.
pub fn run(b: &saman::Blocking, a: &SceneArgs) -> villa::Result<ExitCode> {
    let scale: f64 = a
        .scale
        .parse()
        .map_err(|e| villa::Error::invalid(format!("{} is no scale.", a.scale)).with_source(e))?;
    let r = render(b, &a.name, scale, a.theme.as_deref())?;
    let out = std::path::absolute(&a.out).map_err(|e| {
        villa::Error::invalid(format!("{} is no path.", a.out.display())).with_source(e)
    })?;
    let write = |file: String, bytes: &[u8]| {
        let path = out.join(file);
        eitri::replace_file(b, &path, bytes).map_err(|e| {
            villa::Error::io(format!("{} could not be written.", path.display()))
                .with_detail(e.to_string())
        })
    };
    write(format!("{}.png", a.name), &png(&r)?)?;
    let facts = serde_json::to_vec_pretty(&r.facts)
        .map_err(|e| villa::Error::internal("The facts could not be written.").with_source(e))?;
    write(format!("{}-facts.json", a.name), &facts)?;
    Ok(ExitCode::SUCCESS)
}
