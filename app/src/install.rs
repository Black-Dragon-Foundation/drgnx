//! What the editor says about its own install (`ratatoskr update`, `docs/guide/update.md`, "The editor"). Two notices, and
//! no timer for either:
//!
//! - at the start, one for an update that was rolled back, read from `<data>/last-update.toml` (`update` is the file's
//!   one writer; the editor only reads it);
//! - when the hub's `hello` names another version than the editor's own, one that says to restart the editor. The editor never
//!   restarts by itself. The link's state is the trigger, so a hub that came back with a new version is seen at once.

use crate::link::Link;
use std::path::Path;
use std::sync::Arc;
use tidindi::{DedupTag, Level, Life, Notice, Notices};

/// The commit of the build that EXE, this editor's program, is a part of: the one in `manifest.json` of its version folder
/// (EXE is `versions/ID/bin/drgnx-editor` there; the hub's own program writes the file). None for an editor that is in no
/// install. It is not compiled in, so a new commit compiles nothing again.
pub fn own_commit(b: &saman::Blocking, exe: &Path) -> Option<String> {
    let manifest = exe.parent()?.parent()?.join("manifest.json");
    let doc: serde_json::Value =
        serde_json::from_slice(&eitri::fs::read(b, manifest).ok()?).ok()?;
    doc["commit"].as_str().map(str::to_owned)
}

/// The notice for the last update of the install under DATA, when that update was rolled back.
pub fn rolled_back(b: &saman::Blocking, data: &Path) -> Option<Notice> {
    let text = eitri::fs::read_to_string(b, data.join("last-update.toml")).ok()?;
    let doc: toml_edit::DocumentMut = text.parse().ok()?;
    let get = |k: &str| doc.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    if get("result")? != "rolled-back" {
        return None;
    }
    let version = get("version").unwrap_or_else(|| "the new version".into());
    let step = get("step").unwrap_or_else(|| "an unknown step".into());
    let why = get("why").unwrap_or_default();
    Some(Notice {
        source: "editor".into(),
        level: Level::Warning,
        life: Life::Session,
        title: "The last update was rolled back".into(),
        text: format!("The update to {version} was rolled back at the step {step}. {why}")
            .trim()
            .to_owned(),
        key: Some(DedupTag("update-rolled-back".into())),
        ..Notice::default()
    })
}

/// The notice for a hub of version HUB when the editor is OWN: none when they agree or when either is not known.
pub fn restart_notice(own: Option<&str>, hub: Option<&str>) -> Option<Notice> {
    let (own, hub) = (own?, hub?);
    if own == hub || own == "unknown" || hub == "unknown" {
        return None;
    }
    Some(Notice {
        source: "editor".into(),
        level: Level::Info,
        life: Life::Condition,
        title: "A new version is installed".into(),
        text:
            "The hub runs another version than this editor. Restart the editor to use the new one."
                .into(),
        key: Some(DedupTag("hub-version".into())),
        ..Notice::default()
    })
}

/// Say the rolled-back update of the install under DATA, when there is one.
pub fn say_last_update(b: &saman::Blocking, data: &Path, notices: &Notices) {
    if let Some(n) = rolled_back(b, data) {
        notices.post(n);
    }
}

/// Watch the link: at each state change that is Ready, post [`restart_notice`] for the hub's version. One task of the
/// pool; it ends with the link.
pub fn watch_version(link: &Link, notices: Arc<Notices>, own: Option<String>) {
    let mut states = link.hub().watch_state();
    link.pool()
        .spawn("app:hub-version", async move {
            loop {
                let hub = match &*states.borrow_and_update() {
                    erindi::State::Ready { hello } => hello.drgnx_version.clone(),
                    _ => None,
                };
                if let Some(n) = restart_notice(own.as_deref(), hub.as_deref()) {
                    notices.post(n);
                }
                if states.changed().await.is_err() {
                    return;
                }
            }
        })
        .detach("the task ends with the hub link");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_hub_version_offers_one_restart_notice() {
        let notices = Notices::new();
        for _ in 0..3 {
            notices.post(restart_notice(Some("aaa"), Some("bbb")).unwrap());
        }
        // the same key: one notice, posted three times
        assert_eq!(notices.len(), 1);
        let n = restart_notice(Some("aaa"), Some("bbb")).unwrap();
        // no button: nothing serves a restart yet, and a button that does nothing is worse than the text
        assert!(n.actions.is_empty());
        assert!(restart_notice(Some("aaa"), Some("aaa")).is_none());
        assert!(restart_notice(None, Some("bbb")).is_none());
        assert!(restart_notice(Some("aaa"), Some("unknown")).is_none());
    }

    #[test]
    fn the_editors_commit_is_its_version_folders() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let exe = d.path().join("bin/drgnx-editor");
            assert_eq!(own_commit(b, &exe), None, "an editor in no install");
            eitri::fs::write(
                b,
                d.path().join("manifest.json"),
                r#"{"commit": "aaa", "build_id": "1"}"#,
            )
            .unwrap();
            assert_eq!(own_commit(b, &exe).as_deref(), Some("aaa"));
        })
        .unwrap();
    }

    #[test]
    fn a_rolled_back_update_is_said_and_a_good_one_is_not() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        assert!(rolled_back(b, d.path()).is_none());
        eitri::fs::write(b,
            d.path().join("last-update.toml"),
            "schema = 1\nversion = \"abc\"\nresult = \"rolled-back\"\nstep = \"rollback\"\nwhy = \"it failed\"\n",
        )
        .unwrap();
        let n = rolled_back(b, d.path()).unwrap();
        assert!(
            n.text.contains("abc") && n.text.contains("rollback"),
            "{}",
            n.text
        );
        eitri::fs::write(b,
            d.path().join("last-update.toml"),
            "schema = 1\nresult = \"done\"\nwarnings = 0\n",
        )
        .unwrap();
        assert!(rolled_back(b, d.path()).is_none());
    }).unwrap();
    }
}
