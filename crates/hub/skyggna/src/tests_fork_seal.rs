//! A fork's tree and sandbox, without a sandbox: the tree's manifest and what an edit changed, the `.env` files bound
//! (never copied), and that the spec validates for the full tier with no way out.
use super::fork_seal::{Shape, differ, env_files, link_env_files, mac_spec, manifest, spec};
use gleipnir::{Mode, Net, Target};
use serde_json::json;
use std::path::PathBuf;

#[test]
fn an_edit_is_measured_from_the_manifest_and_env_files_are_not() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let t = d.path();
        eitri::fs::create_dir_all(b, t.join("pkg")).unwrap();
        eitri::fs::write(b, t.join("stock.py"), "a = 1\n").unwrap();
        eitri::fs::write(b, t.join("pkg/m.py"), "b = 2\n").unwrap();
        eitri::fs::write(b, t.join(".env"), "").unwrap();
        let before = manifest(b, t);
        assert_eq!(
            before.keys().cloned().collect::<Vec<_>>(),
            ["pkg/m.py", "stock.py"]
        );
        eitri::fs::write(b, t.join("stock.py"), "a = 2\n").unwrap();
        eitri::fs::write(b, t.join("new.py"), "c = 3\n").unwrap();
        eitri::fs::remove_file(b, t.join("pkg/m.py")).unwrap();
        eitri::fs::write(b, t.join(".env.local"), "X=1").unwrap();
        assert_eq!(
            differ(&before, &manifest(b, t)),
            ["new.py", "pkg/m.py", "stock.py"]
        );
    })
    .unwrap();
}

#[test]
fn env_files_are_bound_at_their_places_in_the_tree() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("p");
        let tree = d.path().join("forks/f1/w");
        eitri::fs::create_dir_all(b, root.join("app")).unwrap();
        eitri::fs::create_dir_all(b, &tree).unwrap();
        for f in [".env", ".env.test", "app/.env", "app/settings.env", "envrc"] {
            eitri::fs::write(b, root.join(f), "").unwrap();
        }
        let config = json!({
            "cwd": tree.join("app").to_string_lossy(),
            "envFile": tree.join("app/settings.env").to_string_lossy(),
        });
        let got = env_files(b, &root, &tree, &config);
        let names: Vec<(PathBuf, PathBuf)> =
            ["/.env", "/.env.test", "/app/.env", "/app/settings.env"]
                .iter()
                .map(|n| {
                    (
                        PathBuf::from(format!("{}{n}", root.display())),
                        PathBuf::from(format!("{}{n}", tree.display())),
                    )
                })
                .collect();
        assert_eq!(got, names);
        // an envFile outside the project is not bound
        let out = json!({"envFile": "/etc/passwd"});
        assert_eq!(env_files(b, &root, &tree, &out).len(), 2);
    })
    .unwrap();
}

#[test]
fn the_spec_is_sealed_and_validates() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        // the hub's folders are named by their true names; a temporary folder may sit under a link (macOS's /var)
        let base = eitri::fs::canonicalize(b, d.path()).unwrap();
        let tree = base.join("f1/w");
        let tmp = base.join("f1/tmp");
        let root = base.join("p");
        for p in [&tree, &tmp, &root] {
            eitri::fs::create_dir_all(b, p).unwrap();
        }
        eitri::fs::write(b, root.join(".env"), "").unwrap();
        eitri::fs::write(b, tree.join(".env"), "").unwrap();
        let shape = Shape {
            tree: &tree,
            tmp: &tmp,
            read: vec![],
            env_files: vec![(root.join(".env"), tree.join(".env"))],
            path: "/usr/bin:/bin".into(),
            cwd: tree.clone(),
        };
        let s = spec(b, &shape, Target::LinuxBwrap);
        assert_eq!(s.write, [tree.clone(), tmp.clone()]);
        assert!(matches!(
            &s.net,
            Net::Isolated { relay, loopback: true, .. } if relay.is_empty()
        ));
        assert_eq!(s.binds.len(), 1);
        assert_eq!(s.binds[0].mode, Mode::Ro);
        assert_eq!(s.binds[0].dest, tree.join(".env"));
        let ctx = gleipnir::Context {
            home: PathBuf::from("/nonexistent-home"),
            closed: vec![],
            open_inside_closed: vec![],
            user_sockets: vec![],
            run_parents: vec![],
            program_dirs: vec![],
            env_deny: vec![],
        };
        gleipnir::validate(b, s, &ctx, Target::LinuxBwrap).expect("a fork's spec validates");
    })
    .unwrap();
}

/// macOS (spec §21): no mount namespace and no network namespace. The block's ports are the only loopback ports, each
/// `.env` is read where it is (a link in the tree to it, pinned read-only at its source: never copied), and the spec
/// validates for Seatbelt.
#[test]
fn the_mac_spec_keeps_to_its_block_and_reads_env_files_in_place() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let base = eitri::fs::canonicalize(b, d.path()).unwrap();
        let tree = base.join("f1/w");
        let tmp = base.join("f1/tmp");
        let root = base.join("p");
        for p in [&tree, &tmp, &root] {
            eitri::fs::create_dir_all(b, p).unwrap();
        }
        eitri::fs::write(b, root.join(".env"), "API_TOKEN=x\n").unwrap();
        let env_files = vec![(root.join(".env"), tree.join(".env"))];
        link_env_files(b, &env_files).unwrap();
        assert_eq!(
            eitri::fs::read_link(b, tree.join(".env")).unwrap(),
            root.join(".env")
        );
        assert_eq!(
            eitri::fs::read_to_string(b, root.join(".env")).unwrap(),
            "API_TOKEN=x\n"
        );
        // a second fork of the same tree finds the link there
        link_env_files(b, &env_files).unwrap();
        let shape = Shape {
            tree: &tree,
            tmp: &tmp,
            read: vec![],
            env_files,
            path: "/usr/bin:/bin".into(),
            cwd: tree.clone(),
        };
        let block = [47008, 47009, 47010, 47011, 47012, 47013, 47014, 47015];
        let s = mac_spec(b, &shape, &block);
        assert_eq!(s.write, [tree.clone(), tmp.clone()]);
        assert!(matches!(
            &s.net,
            Net::Isolated { relay, mac_tcp_ports, loopback: true, mac_loopback_ports }
                if relay.is_empty() && mac_tcp_ports.is_empty() && mac_loopback_ports == &block
        ));
        assert_eq!(s.binds.len(), 1);
        assert_eq!(s.binds[0].mode, Mode::Ro);
        assert_eq!(s.binds[0].source, root.join(".env"));
        assert_eq!(s.binds[0].dest, root.join(".env"));
        let ctx = gleipnir::Context {
            home: PathBuf::from("/nonexistent-home"),
            closed: vec![],
            open_inside_closed: vec![],
            user_sockets: vec![],
            run_parents: vec![],
            program_dirs: vec![],
            env_deny: vec![],
        };
        gleipnir::validate(b, s, &ctx, Target::Macos).expect("a fork's macOS spec validates");
    })
    .unwrap();
}
