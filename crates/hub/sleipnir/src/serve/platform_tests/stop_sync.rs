//! The orderly stop and what no sync covered (docs/develop/sleipnir.md, "Known durable").
//!
//! test-pattern: [D] `serve` driven by hand on the fake platform.

use super::*;

/// [D] (desktop, 2026-12-22: "the stop's sync made 5 folder record(s) known durable in 382.211 s", while the next `serve`
/// said "another serve of hub hub holds the runner folder") The orderly stop runs no sync: a folder whose closed layer no
/// sync covered is still not known durable after the stop, and a restart in the same boot keeps the folder and its layer
/// as they were (a restart of the runner alone loses no page of the cache; the reboot rule is for a reboot).
#[test]
fn a_stop_runs_no_sync_and_a_restart_in_the_same_boot_keeps_what_no_sync_covered() {
    saman::entry(|b| {
        use crate::sync::outputs::{Pool, key_of};
        use forseti::disk::folder::{Content, Event as Ev, Owner, Why};
        let d = tempfile::tempdir().unwrap();
        let (s, _out, _, _) = serve(b, d.path());
        let root = d.path().join("root");
        let decl = forseti::OutputDecl {
            name: "target".into(),
            path: "target".into(),
            point: forseti::Point::Env("OUT_DIR".into()),
            mtime: true,
            reuse: forseti::Reuse::Always,
            trim: forseti::TrimDecl::default(),
        };
        let mut build = super::super::tests_spec();
        build.derived.outputs = vec![decl.clone()];
        build.derived.outputs_share = "compiled".into();
        // a built folder with a layer of a build that closed well: nothing of it was synced
        let mut pool = Pool::open(b, &root, 6).unwrap();
        let l = pool
            .borrow_all(
                b,
                &[(key_of(&build, &decl, &[]), decl.clone())],
                d.path(),
                ("w", &build.name, "compiled"),
                &[],
            )
            .unwrap()
            .remove(0);
        let id = l.id.clone();
        pool.release_with(b, l, "w", &[], None).unwrap();
        pool.settle_writable(b);
        let mut reg = crate::sync::register::Register::open(b, &root).unwrap();
        let owner = Owner {
            stage: build.name.clone(),
            share: "compiled".into(),
            worktree: "w".into(),
        };
        reg.folder_event(b, &id, None, |_| Ev::LayerOpen {
            id: "l1".into(),
            owner,
            over: None,
        })
        .unwrap();
        reg.folder_event(b, &id, None, |_| Ev::LayerClose {
            id: "l1".into(),
            source: None,
            good: true,
            entries: 0,
        })
        .unwrap();
        drop(reg);
        s.end(b);
        let mut reg = crate::sync::register::Register::open(b, &root).unwrap();
        let f = reg.folder(&id).unwrap();
        assert!(
            f.durable.layers.is_empty() && !f.known_durable(),
            "the stop syncs nothing: {f:?}"
        );
        // a restart in the same boot: the folder and its layer stay, pending a sync, never lost
        let boot = reg.boot().to_string();
        crate::sync::guard::restart_on_boot(b, &mut reg, &boot);
        let f = reg.folder(&id).unwrap();
        let layers: Vec<&str> = f.layers.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(layers, ["l1"], "{f:?}");
        assert!(
            !matches!(f.content, Content::Unknown { why: Why::Reboot }),
            "{f:?}"
        );
    })
    .unwrap();
}
