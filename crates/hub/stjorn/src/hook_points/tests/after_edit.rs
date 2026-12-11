//! The after-edit point over real fixture plugins (WASM components built at test time) on the real clock. Each test is
//! pattern C (handshake): the point's own outcome is the only wait.

use std::sync::Arc;

use brokkr::test_support::fixture;
use brokkr::{BoxFuture, HostIo, HttpReq, HttpResp, Kv, Level};
use serde_json::json;

use crate::hook_points::*;
use crate::settings::Settings;
use crate::settings::overrides::Override;

struct NoKv;

impl Kv for NoKv {
    fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Option<Vec<u8>>> {
        Box::pin(async { None })
    }
    fn put<'a>(&'a self, _: &'a str, _: &'a [u8]) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no store".into()) })
    }
    fn delete<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("no store".into()) })
    }
}

pub(super) struct NoIo;

impl HostIo for NoIo {
    fn http(&self, _: &str, _: HttpReq) -> BoxFuture<'_, Result<HttpResp, String>> {
        Box::pin(async { Err("no network here".to_string()) })
    }
    fn denied(&self, _: &str, _: &str, _: &str) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    fn kv(&self, _: &str) -> &dyn Kv {
        &NoKv
    }
    fn log(&self, _: &str, _: Level, _: &str) {}
}

pub(super) struct Rig {
    pub(super) dir: tempfile::TempDir,
    pub(super) plugins: Plugins,
    _store: urdr::Store,
    _decisions: urdr::Store,
    /// The tree of the settings' owner of turns, which runs on the test's runtime.
    _owners: saman::tree::Tree,
}

pub(super) async fn rig(approved: &[&str]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let (store, db, decisions, kept) = super::open_dbs(dir.path()).await;
    let settings = Arc::new(Settings::new());
    settings.open(dir.path().to_path_buf(), db.clone());
    settings.keep_overrides(kept.clone());
    let owners = saman::tree::Tree::strict("hooks-test", saman::tree::Mode::Together);
    settings.start_turns(&owners);
    settings.refresh().await;
    let plugins = Plugins::default();
    let root = dir.path().join("data").join("plugins");
    plugins.open(root.clone(), db, kept, settings.clone());
    for name in approved {
        let named = name.to_string();
        let from = crate::clock::blocking(move |b| fixture(b, &named))
            .await
            .unwrap();
        let to = root.join(name);
        eitri::fs::create_dir_all_async(&to).await.unwrap();
        for f in ["plugin.json", "plugin.wasm"] {
            eitri::fs::copy_async(from.join(f), to.join(f))
                .await
                .unwrap();
        }
    }
    settings
        .set_overrides(
            None,
            vec![Override {
                name: "agents.plugins".into(),
                value: json!(approved),
                source: "test".into(),
            }],
        )
        .await
        .unwrap();
    let rows = plugins.sync().await.unwrap().rows;
    for name in approved {
        let hash = rows.iter().find(|r| r.name == *name).unwrap().hash.clone();
        plugins.approve(name, hash.unwrap().as_str()).await.unwrap();
    }
    Rig {
        dir,
        plugins,
        _store: store,
        _decisions: decisions,
        _owners: owners,
    }
}

impl Rig {
    async fn ask(&self, path: &str, content: Option<&str>) -> Outcome {
        let root = self.dir.path().join("work");
        let edit = EditInfo {
            path: root.join(path),
            diff: Some("@@ -1 +1 @@\n-a\n+b\n".into()),
            content: content.map(str::to_owned),
            step: Some(4),
        };
        run_after_edit(&self.plugins, None, &root, Arc::new(NoIo), "s-1", &edit).await
    }
}

// [C] handshake: hooks/after-edit-annotates-the-step
#[test]
fn an_annotation_reaches_the_outcome_with_its_path() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let r = rig(&["annotate-edit"]).await;
        let out = r.ask("src/a.rs", None).await;
        assert_eq!(out.annotations, ["edited src/a.rs"]);
        assert_eq!(out.decision, Decision::Proceed { changed: None });
    })
}

// [C] handshake: hooks/after-edit-change-rewrites-an-fs-write
#[test]
fn a_change_rewrites_an_fs_write() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let r = rig(&["change-edit"]).await;
        let out = r.ask("a.txt", Some("one\n")).await;
        assert_eq!(
            changed_content(&out),
            Some(("one\n// checked\n".to_owned(), "change-edit".to_owned()))
        );
    })
}

// [C] handshake: hooks/after-edit-deny-refuses-an-fs-write
#[test]
fn a_deny_refuses_an_fs_write_with_its_reason() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let r = rig(&["deny-edit"]).await;
        let out = r.ask("Cargo.lock", Some("x")).await;
        let (name, reason) = refusal_of(&out).expect("denied");
        assert!(name.contains("deny-edit"), "{name}");
        assert_eq!(reason, "lock files are generated");
        assert_eq!(
            refusal_message(&reason),
            "drgnx refused the write: lock files are generated"
        );
        // another file is not refused
        assert_eq!(refusal_of(&r.ask("a.txt", Some("x")).await), None);
    })
}

// [C] handshake: hooks/after-edit-deny-on-an-agent-edit-is-recorded
#[test]
fn a_deny_on_an_agents_own_edit_is_a_refusal_to_mark() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let r = rig(&["deny-edit"]).await;
        let out = r.ask("Cargo.lock", None).await;
        assert!(refusal_of(&out).is_some(), "{out:?}");
    })
}

// [C] handshake: an edit the agent made itself cannot be changed
#[test]
fn a_change_on_an_agents_own_edit_changes_nothing() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let r = rig(&["change-edit"]).await;
        let out = r.ask("a.txt", None).await;
        assert_eq!(changed_content(&out), None);
        let (_, reason) = refusal_of(&out).expect("a change here is a failure");
        assert!(reason.contains("not accepted"), "{reason}");
    })
}

// [D] pure: hooks/a-changed-write-tells-the-agent
#[test]
fn a_changed_write_tells_the_agent() {
    assert_eq!(
        change_notice("fmt", "src/a.rs"),
        "drgnx's hook fmt changed your write to src/a.rs; read the file before editing it again"
    );
}

// [D] pure: no hook is asked when none is listed
#[test]
fn no_hooks_is_no_outcome() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let r = rig(&[]).await;
        let out = r.ask("a.txt", Some("x")).await;
        assert_eq!(out.decision, Decision::Proceed { changed: None });
        assert!(out.annotations.is_empty() && out.provenance.is_empty());
    })
}
