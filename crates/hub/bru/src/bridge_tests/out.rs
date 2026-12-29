//! Task 11: a stream out as a git commit and the `stream/<task>` mirror.

use std::path::Path;

use super::common::{files, on, person, put, repo, store, text, tree_files};

/// A bare repository at `bare`, and the repository `r` opened again with a remote `name` that points at it.
fn add_remote(
    b: &saman::Blocking,
    r: &gix::Repository,
    name: &str,
    bare: &Path,
) -> gix::Repository {
    gix::init_bare(bare).expect("a bare repository");
    let config = r.git_dir().join("config");
    let mut text = eitri::fs::read_to_string(b, &config).expect("a config");
    text.push_str(&format!(
        "[remote \"{name}\"]\n\turl = {}\n\tfetch = +refs/heads/*:refs/remotes/{name}/*\n",
        bare.display()
    ));
    eitri::fs::write(b, &config, text).expect("a config written");
    gix::open(r.workdir().expect("a work tree")).expect("the repository opens again")
}

fn has_ref(r: &gix::Repository, name: &str) -> bool {
    r.try_find_reference(name).expect("a ref lookup").is_some()
}

fn ref_names(r: &gix::Repository) -> Vec<String> {
    r.references()
        .expect("refs")
        .all()
        .expect("all refs")
        .map(|x| x.expect("a ref").name().as_bstr().to_string())
        .collect()
}

#[test]
fn snapshot_tree_equals_stream() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let w = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        for i in 0..200 {
            let path = format!("d{}/e{}/f{i}.txt", i % 7, i % 3);
            let content = format!("file {i}\nline two of {i}\n{}", "x".repeat(i));
            put(b, &mut st, s, w, &path, content.as_bytes(), false);
        }
        let r = repo(&dir.path().join("repo"));
        let c = bru::snapshot(b, &r, &mut st, s, None, "snapshot").expect("a snapshot");
        let want = files(b, &mut st, s);
        assert_eq!(want.len(), 200);
        assert_eq!(tree_files(&r, c), want);
        assert!(
            ref_names(&r).iter().all(|n| !n.starts_with("refs/heads/")),
            "a snapshot touches no ref"
        );
    })
    .unwrap();
}

#[test]
fn roundtrip_keeps_crlf_and_latin1() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let w = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        let latin1: &[u8] = b"caf\xe9 \x00\xff end";
        put(
            b,
            &mut st,
            s,
            w,
            "dos.txt",
            b"one\r\ntwo\r\n\r\nthree",
            false,
        );
        put(b, &mut st, s, w, "latin1.bin", latin1, true);
        put(b, &mut st, s, w, "empty.txt", b"", false);
        let r = repo(&dir.path().join("repo"));
        let c = bru::snapshot(b, &r, &mut st, s, None, "out").unwrap();
        let out = tree_files(&r, c);
        assert_eq!(out["dos.txt"], b"one\r\ntwo\r\n\r\nthree");
        assert_eq!(out["latin1.bin"], latin1);
        assert_eq!(out["empty.txt"], b"");
        // and back in, into a stream of its own
        let mut st2 = store(b, &dir.path().join("store2"));
        let s2 = st2.trunk(&on("main")).unwrap();
        bru::ingest_commit(b, &mut st2, s2, &r, c).expect("an ingest");
        assert_eq!(text(b, &mut st2, s2, "dos.txt"), b"one\r\ntwo\r\n\r\nthree");
        assert_eq!(text(b, &mut st2, s2, "latin1.bin"), latin1);
        assert_eq!(text(b, &mut st2, s2, "empty.txt"), b"");
    })
    .unwrap();
}

#[test]
fn mirror_writes_only_stream_refs() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let w = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        put(b, &mut st, s, w, "a.txt", b"a", false);
        let r = repo(&dir.path().join("repo"));
        let c = bru::mirror(b, &r, &mut st, s, "task-1").expect("a mirror");
        let r1 = r.find_reference("refs/heads/stream/task-1").unwrap();
        assert_eq!(r1.id().detach(), c);
        assert_eq!(tree_files(&r, c)["a.txt"], b"a");
        // a second mirror after an edit chains onto the first
        put(b, &mut st, s, w, "b.txt", b"b", false);
        let c2 = bru::mirror(b, &r, &mut st, s, "task-1").unwrap();
        assert_ne!(c, c2);
        let parents: Vec<_> = r
            .find_commit(c2)
            .unwrap()
            .parent_ids()
            .map(|p| p.detach())
            .collect();
        assert_eq!(parents, vec![c]);
        for bad in [
            "..", "../x", "a/b", "/abs", "", "-x", "a..b", ".hidden", "x.lock", "a b", "a\0b",
            "a~1",
        ] {
            assert!(
                bru::mirror(b, &r, &mut st, s, bad).is_err(),
                "the slug {bad:?} is refused"
            );
        }
        assert_eq!(
            ref_names(&r),
            vec!["refs/heads/stream/task-1".to_string()],
            "only the mirror ref exists"
        );
    })
    .unwrap();
}

#[test]
fn mirror_is_never_pushed_to_a_remote_not_named() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut st = store(b, &dir.path().join("store"));
        let w = person(&mut st, "ada");
        let s = st.trunk(&on("main")).unwrap();
        put(b, &mut st, s, w, "a.txt", b"a", false);
        let r = repo(&dir.path().join("repo"));
        let r = add_remote(b, &r, "a", &dir.path().join("a.git"));
        let r = add_remote(b, &r, "b", &dir.path().join("b.git"));
        bru::mirror(b, &r, &mut st, s, "t1").unwrap();
        let remote_has = |n: &str| {
            let bare = gix::open(dir.path().join(format!("{n}.git"))).unwrap();
            has_ref(&bare, "refs/heads/stream/t1")
        };
        // no remote named: nothing goes anywhere
        assert_eq!(
            bru::push_mirror(b, &r, "t1", None).unwrap(),
            bru::Pushed::LocalOnly
        );
        assert!(!remote_has("a") && !remote_has("b"));
        // a name that is not a remote of the repository, and one that is an option
        assert!(bru::push_mirror(b, &r, "t1", Some("nope")).is_err());
        assert!(bru::push_mirror(b, &r, "t1", Some("--upload-pack=x")).is_err());
        assert!(bru::push_mirror(b, &r, "../x", Some("a")).is_err());
        assert!(!remote_has("a") && !remote_has("b"));
        // the named one gets it, the other does not
        assert_eq!(
            bru::push_mirror(b, &r, "t1", Some("a")).unwrap(),
            bru::Pushed::Pushed { remote: "a".into() }
        );
        assert!(remote_has("a"));
        assert!(!remote_has("b"));
    })
    .unwrap();
}

#[test]
fn a_push_runs_the_repos_leak_check_first() {
    saman::entry(|b| {
    let dir = tempfile::tempdir().unwrap();
    let mut st = store(b, &dir.path().join("store"));
    let w = person(&mut st, "ada");
    let s = st.trunk(&on("main")).unwrap();
    put(b, &mut st, s, w, "a.txt", b"a", false);
    let r = repo(&dir.path().join("repo"));
    let r = add_remote(b, &r, "origin", &dir.path().join("o.git"));
    let c = bru::mirror(b, &r, &mut st, s, "t1").unwrap();
    let marker = dir.path().join("hook-ran");
    let hook = r.git_dir().join("hooks").join("pre-commit");
    eitri::fs::create_dir_all(b, hook.parent().unwrap()).unwrap();
    let script = |code: i32| {
        format!(
            "#!/bin/sh\necho \"$BRU_MIRROR_REF $BRU_MIRROR_COMMIT\" >> '{}'\necho 'leak: a secret' >&2\nexit {code}\n",
            marker.display()
        )
    };
    let install = |code: i32| {
        eitri::fs::write_mode(b, &hook, script(code), 0o755).unwrap();
    };
    let remote_has = || {
        let bare = gix::open(dir.path().join("o.git")).unwrap();
        has_ref(&bare, "refs/heads/stream/t1")
    };
    // the check fails: it ran, nothing was pushed, and the answer says why
    install(1);
    let err = bru::push_mirror(b, &r, "t1", Some("origin")).expect_err("the leak check refuses");
    assert!(err.to_string().contains("leak"), "{err}");
    let ran = eitri::fs::read_to_string(b, &marker).expect("the hook ran");
    assert_eq!(ran.trim(), format!("refs/heads/stream/t1 {c}"));
    assert!(!remote_has(), "nothing was pushed");
    // the check passes: it ran again, and then the push went
    install(0);
    bru::push_mirror(b, &r, "t1", Some("origin")).expect("a push");
    assert_eq!(
        eitri::fs::read_to_string(b, &marker).unwrap().lines().count(),
        2
    );
    assert!(remote_has());
}).unwrap();
}
