//! The entries of the user in the other checkouts of a repository, which is laid out by hand as git does it.

use super::*;

/// A repository: the main checkout MAIN below the HOME.
fn repository(b: &saman::Blocking, h: &Home, main: &str) {
    h.dir(b, &format!("{main}/.git/worktrees"));
}

/// The linked worktree at AT of the repository with the common dir COMMON, both below the HOME.
fn worktree(b: &saman::Blocking, h: &Home, common: &str, at: &str) {
    let id = at.replace(['/', '.'], "-");
    let entry = h.path(&format!("$HOME/{common}/worktrees/{id}"));
    eitri::fs::create_dir_all(b, &entry).unwrap();
    h.dir(b, at);
    let dotgit = h.path(&format!("$HOME/{at}/.git"));
    let points = format!("gitdir: {}\n", entry.display());
    eitri::replace_file(b, &dotgit, points.as_bytes()).unwrap();
    let back = format!("{}\n", dotgit.display());
    eitri::replace_file(b, &entry.join("gitdir"), back.as_bytes()).unwrap();
    eitri::replace_file(b, &entry.join("commondir"), b"../..\n").unwrap();
}

/// Each kind of entry holds in every checkout of its repository, one that is made after the entry too, and through a
/// link. A clone and another file are not covered.
#[test]
fn an_entry_covers_its_path_in_every_worktree() {
    saman::entry(|b| {
        let h = Home::new(b);
        repository(b, &h, "p");
        worktree(b, &h, "p/.git", "p/.claude/worktrees/below");
        worktree(b, &h, "p/.git", "out/elsewhere");
        repository(b, &h, "clone");
        h.deny(
            b,
            json!([
                {"kind": "file", "path": "~/p/secret.txt"},
                {"kind": "folder", "path": "~/p/den"},
                {"kind": "glob", "path": "~/p/conf/*.ini"},
            ]),
        );
        let list = h.load(b);
        worktree(b, &h, "p/.git", "late/new");
        h.link(b, "way/in", "$HOME/out/elsewhere/secret.txt");
        for top in [
            "p",
            "p/.claude/worktrees/below",
            "out/elsewhere",
            "late/new",
        ] {
            for rel in ["secret.txt", "den/x", "conf/a.ini"] {
                let at = h.path(&format!("$HOME/{top}/{rel}"));
                assert!(list.refusal(b, &at).is_some(), "{top}/{rel} is open");
            }
            let open = h.path(&format!("$HOME/{top}/conf/a.txt"));
            assert_eq!(list.check(b, &open), Verdict::Allowed, "{top}");
        }
        assert!(list.refusal(b, &h.path("$HOME/way/in")).is_some());
        assert!(list.reaches(b, &h.path("$HOME/out/elsewhere")));
        let cloned = h.path("$HOME/clone/secret.txt");
        assert_eq!(list.check(b, &cloned), Verdict::Allowed);
        h.file(b, "out/elsewhere/secret.txt");
        match list.check_root(b, &h.path("$HOME/out")) {
            RootVerdict::Contains { denied } => {
                assert!(denied.contains(&h.path("$HOME/out/elsewhere/secret.txt")));
            }
            other => panic!("{other:?}"),
        }
    })
    .unwrap();
}

/// The sieve of a question clears only paths that the check allows, and it clears the ordinary ones: in checkouts and
/// worktrees, through links of a file and of a folder, for names that entries know, in either case, with a deleted `.git`.
#[test]
fn the_sieve_clears_only_what_the_check_allows() {
    saman::entry(|b| {
        let h = Home::new(b);
        repository(b, &h, "p");
        worktree(b, &h, "p/.git", "p/.claude/worktrees/below");
        worktree(b, &h, "p/.git", "out/elsewhere");
        worktree(b, &h, "p/.git", "out/gone");
        worktree(b, &h, "p/.git", "out/broken");
        worktree(b, &h, "p/.git", "out/filed");
        h.dir(b, "plain");
        // a worktree that the repository still names, with a plain file in its place
        eitri::fs::remove_dir_all(b, h.path("$HOME/out/filed")).unwrap();
        h.file(b, "out/filed");
        let tops = [
            "p",
            "p/.claude/worktrees/below",
            "out/elsewhere",
            "out/gone",
            "out/broken",
            "plain",
        ];
        let rels = [
            "secret.txt",
            "SECRET.TXT",
            "den/x",
            "sub/den/x",
            "conf/a.ini",
            "conf/a.txt",
            "src/open.rs",
            "src/secret.txt",
            ".open.rs.mirror-swap",
        ];
        for top in tops {
            for rel in rels {
                h.file(b, &format!("{top}/{rel}"));
            }
        }
        h.link(b, "p/src/way.rs", "$HOME/p/secret.txt");
        h.link(b, "p/way", "$HOME/p/den");
        eitri::fs::remove_file(b, h.path("$HOME/out/gone/.git")).unwrap();
        eitri::replace_file(b, &h.path("$HOME/out/broken/.git"), b"gitdir: /nowhere\n").unwrap();
        let more = ["src/way.rs", "way/x", "src/not-there.rs", "src"];
        let asked: Vec<_> = tops
            .iter()
            .flat_map(|top| {
                rels.iter()
                    .chain(&more)
                    .map(move |rel| format!("$HOME/{top}/{rel}"))
            })
            .chain(["$HOME/out/filed".to_owned()])
            .collect();
        // one sieve over every list: a list that changes counts at once
        let sieve = Sieve::default();
        for entries in [
            json!([
                {"kind": "file", "path": "~/p/secret.txt"},
                {"kind": "folder", "path": "~/p/den"},
                {"kind": "glob", "path": "~/p/conf/*.ini"},
            ]),
            json!([{"kind": "folder", "path": "~/p"}]),
            json!([{"kind": "glob", "path": "~/p/d*"}]),
        ] {
            h.deny(b, entries.clone());
            let list = std::sync::Arc::new(h.load(b));
            for at in &asked {
                let at = h.path(at);
                if sieve.clears(b, &list, &at) {
                    assert_eq!(list.check(b, &at), Verdict::Allowed, "{entries}: {at:?}");
                }
            }
            let open = sieve.clears(b, &list, &h.path("$HOME/plain/src/open.rs"));
            assert!(open, "{entries}: an ordinary file is asked of the check");
        }
    })
    .unwrap();
}

/// A sieve reads a folder once, so a file that becomes a link after it is still cleared by its name. No text goes out
/// that way: the read of a file follows no link, in its last part and in a folder of its path.
#[test]
fn a_file_swapped_for_a_link_after_the_look_is_not_read() {
    saman::entry(|b| {
        let h = Home::new(b);
        repository(b, &h, "p");
        h.file(b, "p/den/open.rs");
        h.file(b, "p/src/open.rs");
        h.file(b, "p/lib/open.rs");
        h.deny(b, json!([{"kind": "folder", "path": "~/p/den"}]));
        let list = std::sync::Arc::new(h.load(b));
        let sieve = Sieve::default();
        let (file, below) = (h.path("$HOME/p/src/open.rs"), h.path("$HOME/p/lib/open.rs"));
        assert!(sieve.clears(b, &list, &file));
        assert!(sieve.clears(b, &list, &below));

        eitri::fs::remove_file(b, &file).unwrap();
        h.link(b, "p/src/open.rs", "$HOME/p/den/open.rs");
        eitri::fs::remove_dir_all(b, h.path("$HOME/p/lib")).unwrap();
        h.link(b, "p/lib", "$HOME/p/den");
        let root = eitri::open_path(b, &h.path("$HOME/p"), eitri::Kind::Dir).unwrap();
        for rel in ["src/open.rs", "lib/open.rs"] {
            let at = h.path("$HOME/p").join(rel);
            assert!(sieve.clears(b, &list, &at), "{rel}: the look was before");
            let fd = std::os::fd::AsFd::as_fd(&root.fd);
            let read = eitri::read_regular(b, fd, Path::new(rel), 1 << 20);
            assert!(read.is_err(), "{rel}: a link was followed");
            assert!(!Sieve::default().clears(b, &list, &at), "{rel}");
        }
    })
    .unwrap();
}

/// An entry in a worktree, an entry on a whole checkout or a folder above, and a bare repository; a checkout whose
/// `.git` file says nothing that its repository knows is denied where a path could be listed.
#[test]
fn an_entry_holds_by_either_side_of_the_link() {
    saman::entry(|b| {
        let h = Home::new(b);
        repository(b, &h, "p");
        worktree(b, &h, "p/.git", "w/one");
        worktree(b, &h, "p/.git", "w/two");
        h.deny(b, json!([{"kind": "file", "path": "~/w/one/secret.txt"}]));
        let list = h.load(b);
        for at in ["$HOME/p/secret.txt", "$HOME/w/two/secret.txt"] {
            assert!(list.refusal(b, &h.path(at)).is_some(), "{at}");
        }

        // a worktree that rewrites its own `.git` file is still listed by the repository
        let dotgit = h.path("$HOME/w/two/.git");
        eitri::replace_file(b, &dotgit, b"gitdir: /nowhere\n").unwrap();
        for entry in [
            json!([{"kind": "file", "path": "~/p/secret.txt"}]),
            json!([{"kind": "folder", "path": "~/p"}]),
        ] {
            h.deny(b, entry.clone());
            let list = h.load(b);
            let at = h.path("$HOME/w/two/secret.txt");
            assert!(list.refusal(b, &at).is_some(), "{entry}");
        }

        // moved by hand: the repository lists the old place, so it cannot be known
        eitri::fs::rename(b, h.path("$HOME/w/one"), h.path("$HOME/w/moved")).unwrap();
        h.deny(b, json!([{"kind": "file", "path": "~/p/secret.txt"}]));
        let list = h.load(b);
        let why = list.refusal(b, &h.path("$HOME/w/moved/secret.txt"));
        assert!(why.is_some_and(|why| why.contains("git worktree repair")));
        let other = h.path("$HOME/w/moved/open.txt");
        assert_eq!(list.check(b, &other), Verdict::Allowed);

        // a folder above repositories
        repository(b, &h, "many/q");
        worktree(b, &h, "many/q/.git", "w/of-q");
        h.deny(b, json!([{"kind": "folder", "path": "~/many"}]));
        let list = h.load(b);
        assert!(list.refusal(b, &h.path("$HOME/w/of-q/a.rs")).is_some());
        assert!(list.refusal(b, &h.path("$HOME/w/moved/a.rs")).is_some());
        assert_eq!(list.check(b, &h.path("$HOME/p/a.rs")), Verdict::Allowed);

        // a bare repository with worktrees alone
        h.dir(b, "bare/worktrees");
        worktree(b, &h, "bare", "b/one");
        worktree(b, &h, "bare", "b/two");
        h.deny(b, json!([{"kind": "file", "path": "~/b/one/secret.txt"}]));
        let list = h.load(b);
        assert!(list.refusal(b, &h.path("$HOME/b/two/secret.txt")).is_some());
    })
    .unwrap();
}

/// A worktree that loses its `.git`, gets a repository of its own in its place, or points its `.git` elsewhere is still
/// named by the repository it was made of.
#[test]
fn an_entry_holds_when_the_git_of_a_worktree_is_gone_or_replaced() {
    saman::entry(|b| {
        for entry in [
            json!([{"kind": "file", "path": "~/p/secret.txt"}]),
            json!([{"kind": "folder", "path": "~/p"}]),
            json!([{"kind": "glob", "path": "~/p/*.txt"}]),
        ] {
            for change in ["deleted", "a repository of its own", "another repository"] {
                let h = Home::new(b);
                repository(b, &h, "p");
                repository(b, &h, "q");
                worktree(b, &h, "p/.git", "w/one");
                h.deny(b, entry.clone());
                let list = h.load(b);
                let dotgit = h.path("$HOME/w/one/.git");
                eitri::fs::remove_file(b, &dotgit).unwrap();
                match change {
                    "a repository of its own" => h.dir(b, "w/one/.git"),
                    "another repository" => {
                        let points = format!("gitdir: {}\n", h.path("$HOME/q/.git").display());
                        eitri::replace_file(b, &dotgit, points.as_bytes()).unwrap();
                    }
                    _ => {}
                }
                let at = h.path("$HOME/w/one/secret.txt");
                assert!(list.refusal(b, &at).is_some(), "{entry}: {change}");
                assert!(list.reaches(b, &h.path("$HOME/w/one")), "{entry}: {change}");
                // a folder above the worktree: its names are asked one by one
                assert!(list.reaches(b, &h.path("$HOME/w")), "{entry}: {change}");
            }
        }
    })
    .unwrap();
}

/// A submodule is its own repository: its `.git` file names a folder whose config names it back.
#[test]
fn a_submodule_is_its_own_repository() {
    saman::entry(|b| {
        let h = Home::new(b);
        repository(b, &h, "super");
        h.dir(b, "super/.git/modules/sub");
        h.dir(b, "super/sub");
        let config = h.path("$HOME/super/.git/modules/sub/config");
        let text = "[core]\n\tworktree = ../../../sub\n";
        eitri::replace_file(b, &config, text.as_bytes()).unwrap();
        let dotgit = h.path("$HOME/super/sub/.git");
        eitri::replace_file(b, &dotgit, b"gitdir: ../.git/modules/sub\n").unwrap();
        h.deny(b, json!([{"kind": "file", "path": "~/super/secret.txt"}]));
        let list = h.load(b);
        let at = h.path("$HOME/super/sub/secret.txt");
        assert_eq!(list.check(b, &at), Verdict::Allowed);
    })
    .unwrap();
}
