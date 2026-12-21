//! What the editor's buffer views do when the presence model says a file changed. test-pattern: C (handshake): the
//! git class is held, so the one wait is the lookup's own, seen in the class's count.

use super::*;
use crate::runner::effects::tests::front_in;
use saman::blocking::GIT;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let out = crate::proc::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output(b)
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// The presence model calls `Buffers::changed` from a runtime worker. The keys of the file need its project, which waits
/// for the project table and, for a checkout the table has not seen, for git. With every git thread held, the lookup
/// waits for one as a task of its own: the pool's only worker runs another task meanwhile, and the lookup ends when git
/// is free again.
#[test]
fn buffers_changed_never_joins_a_thread_on_a_worker() {
    saman::entry(|b2| {
        let dir = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        let repo = root.join("repo");
        eitri::fs::create_dir_all(b2, repo.join("src")).unwrap();
        eitri::fs::write(b2, repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(b2, &repo, &["init", "-q", "-b", "main"]);
        git(b2, &repo, &["add", "-A"]);
        git(b2, &repo, &["commit", "-q", "-m", "one"]);
        let file = repo.join("src/a.rs").to_string_lossy().into_owned();

        let rt = saman::Executor::new(1).unwrap();
        let f = Arc::new(rt.block_on(async { front_in(b2, &root) }));
        f.core
            .presence
            .bind_projects(norn::project::Door::new(f.writer.db.clone()));
        let b = f.core.buffers.clone();
        b.bind(&f);
        lock(&b.views).step(ViewEv::Watch {
            conn: 1,
            view: "v".into(),
            file: file.clone(),
            keys: vec![],
            doc_version: None,
        });

        let held = raun::hold(&rt.handle(), &GIT);
        let changed = {
            let (b, files) = (b.clone(), vec![file]);
            rt.spawn("test:changed", async move { b.changed(&files) })
        };
        let waits = raun::wait_for(Duration::from_secs(10), || GIT.now().waiting >= 1).is_ok();
        assert!(waits, "the lookup waits for a git thread: {:?}", GIT.now());
        let probe = rt.spawn("test:probe", async { 1 });
        let free = raun::wait_for(Duration::from_secs(10), || probe.is_finished()).is_ok();
        assert!(free, "another task ran on the pool's only worker");
        assert!(changed.is_finished(), "the call itself never waits for git");
        held.release();
        let ended = raun::wait_for(Duration::from_secs(10), || {
            GIT.now().waiting == 0 && GIT.now().running == 0
        })
        .is_ok();
        assert!(ended, "the lookup ended: {:?}", GIT.now());
        rt.block_on(f.end_now());
    })
    .unwrap();
}
