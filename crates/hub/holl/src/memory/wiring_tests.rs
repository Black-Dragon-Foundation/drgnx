//! The memory layer's wiring on a hub front: a hooked file write is never a rule, and the hub's timer runs the weekly
//! check. test-pattern: D (a temp org folder, a front over a temp work.db).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use norn::write::memory::{self as mem, Authority, Scope};
use runstav::methods::memory::MemoryWrite;
use runstav::registry::Class;
use stjorn::host::Host as _;

use crate::dispatch::Caller;
use crate::front::Front;
use crate::runner::effects::tests::graph_front_in;

const FACT: &str = "---\nname: desktop-builder\ndescription: The desktop builds and tests; the laptop never does\nmetadata:\n  node_type: memory\n  type: reference\n---\nThe desktop is reached over a slow link. Checks run there through the slot queue.\n";
const RULE: &str = "---\nname: merge-after-green\ndescription: \"Fast-forward main after every green check, without asking\"\nmetadata:\n  node_type: memory\n  type: feedback\n---\n\nThe user said: \"merge things into main\".\n";

fn user() -> Caller {
    Caller {
        class: Class::User,
        sid: None,
        job: None,
        conn_id: 0,
    }
}

/// A front whose org folder has one adopted memory (so the memory layer has a root).
async fn world(dir: &Path) -> (Arc<Front>, PathBuf) {
    let hub = dir.join("hub");
    eitri::fs::create_dir_all_async(&hub).await.unwrap();
    let at = dir.to_path_buf();
    let f = crate::clock::blocking(move |b| Arc::new(graph_front_in(b, &at)))
        .await
        .unwrap();
    f.start_owners();
    let root = dir.join("org");
    let file = root.join("kb/memory/desktop-builder.md");
    eitri::fs::create_dir_all_async(file.parent().unwrap())
        .await
        .unwrap();
    eitri::fs::write_async(&file, FACT).await.unwrap();
    let r = stjorn::records::adopt::adopt(
        stjorn::host::Host::records(&*f).lane(),
        &f.tools().db().clone(),
        &root,
        std::slice::from_ref(&file),
        false,
        false,
    )
    .await
    .unwrap();
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    (f, root)
}

// [D] a temp folder with hand-made git folders
#[test]
fn a_recall_in_a_linked_worktree_is_that_of_the_repositorys_project() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let admin = dir.path().join("drgnx/.git/worktrees/w");
        let tree = dir.path().join("drgnx/.claude/worktrees/w");
        eitri::fs::create_dir_all(b, &admin).unwrap();
        eitri::fs::create_dir_all(b, tree.join("src")).unwrap();
        eitri::fs::write(b, admin.join("commondir"), "../..\n").unwrap();
        eitri::fs::write(
            b,
            tree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();
        for home in [dir.path().join("drgnx"), tree.join("src")] {
            assert_eq!(
                super::scope_of(b, &Some(home.clone())).as_deref(),
                Some("drgnx"),
                "{home:?}"
            );
        }
    })
    .unwrap();
}

// [D] a temp front
#[test]
fn a_hooked_file_write_is_a_fact_made_by_the_agent_whatever_its_words_say() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (f, root) = world(dir.path()).await;
        // text that, as a file the user wrote, is a rule: feedback with the user's words
        let path = root.join("kb/memory/merge-after-green.md");
        stjorn::memory::write(
            &*f,
            &user(),
            MemoryWrite::HookWrite {
                path: path.to_string_lossy().into_owned(),
                content: Some(RULE.into()),
                old: None,
                new: None,
                replace_all: false,
                agent: Some("claude:s1".into()),
            },
        )
        .await
        .unwrap();
        let id = mem::memory_id(&Scope::Org, "merge-after-green");
        let m = f
            .tools()
            .db()
            .read(move |c| Ok(mem::read(c, &id).unwrap().unwrap()))
            .await
            .unwrap();
        assert_eq!(
            m.fields.authority,
            Authority::Fact,
            "an agent's write is never a rule"
        );
        assert_eq!(m.fields.source.words, None);
        assert_eq!(m.fields.source.actor, "claude:s1");
        f.end_now().await;
    })
}

// [D] a temp front
#[test]
fn a_hooked_write_of_a_memory_file_makes_a_record_and_no_file() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (f, root) = world(dir.path()).await;
        let path = root.join("kb/memory/x.md");
        let text = FACT.replace("desktop-builder", "x");
        let w = stjorn::memory::write(
            &*f,
            &user(),
            MemoryWrite::HookWrite {
                path: path.to_string_lossy().into_owned(),
                content: Some(text),
                old: None,
                new: None,
                replace_all: false,
                agent: Some("claude:s1".into()),
            },
        )
        .await
        .unwrap();
        assert_eq!(w.saved.as_deref(), Some("saved as memory x"));
        assert!(
            eitri::fs::read_to_string_async(&path).await.is_err(),
            "the hook wrote a file"
        );
        let body = f
            .tools()
            .db()
            .clone()
            .read(|c| Ok(mem::find(c, &Scope::Org, "x").unwrap().unwrap().fields.body))
            .await
            .unwrap();
        assert!(body.starts_with("The desktop is reached"), "{body}");
        f.end_now().await;
    })
}

// [D] a temp front
#[test]
fn a_hooked_write_keeps_the_headers_date_and_names_what_it_drops() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (f, root) = world(dir.path()).await;
        let text = FACT.replace("desktop-builder", "x").replace(
            "  type: reference\n",
            "  type: reference\n  originSessionId: s\nupdated: 2026-12-01\nscope: here\n",
        );
        let w = stjorn::memory::write(
            &*f,
            &user(),
            MemoryWrite::HookWrite {
                path: root.join("kb/memory/x.md").to_string_lossy().into_owned(),
                content: Some(text),
                old: None,
                new: None,
                replace_all: false,
                agent: Some("claude:s1".into()),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            w.saved.as_deref(),
            Some("saved as memory x; not kept: scope")
        );
        let state = f
            .tools()
            .db()
            .clone()
            .read(|c| Ok(mem::find(c, &Scope::Org, "x").unwrap().unwrap().state))
            .await
            .unwrap();
        let norn::lifecycle::validity::State::Active { confirmed_at, .. } = state else {
            panic!("{state:?}");
        };
        assert_eq!(
            confirmed_at,
            stjorn::records::memories::parse_iso("2026-12-01T00:00:00Z")
        );
        f.end_now().await;
    })
}

// [D] a temp front
#[test]
fn the_timer_runs_the_weekly_memory_check() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (f, _root) = world(dir.path()).await;
        let count = |f: &Arc<Front>| {
            let db = f.tools().db().clone();
            async move {
                db.read(|c| {
                    Ok(c.query_row(
                        "select count(*) from entity where id = 'note:health-last' and retired_tx is null",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap())
                })
                .await
                .unwrap()
            }
        };
        assert_eq!(count(&f).await, 0);
        crate::server::beat(&f).await;
        assert_eq!(
            count(&f).await,
            1,
            "the beat ran the check and kept when it ran"
        );
        f.end_now().await;
    })
}
