//! The settings standard's conformance test: one schema, the eleven levels, TOML files with provenance down to the
//! line, one consistent snapshot for a command, atomic writes that keep the user's comments, restrictions on the
//! levels a repository carries (docs/develop/standards/settings.md).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use serde_json::{Value, json};
use skipan::{
    Kind, Level, Merge, Narrow, OnError, Options, Provenance, Rule, Scope, Settings, Source,
};

fn settings() -> Settings {
    let s = Settings::new();
    s.define("editor.tab-width", Kind::Int, json!(8))
        .expect("defines");
    s.define("editor.theme", Kind::Str, json!("light"))
        .expect("defines");
    s.define("editor.wrap", Kind::Bool, json!(false))
        .expect("defines");
    s.define("editor.ruler", Kind::Float, json!(1.5))
        .expect("defines");
    s.define("editor.fonts", Kind::List, json!(["mono"]))
        .expect("defines");
    s
}

fn put(b: &saman::Blocking, path: &std::path::Path, text: &str) {
    eitri::replace_file(b, path, text.as_bytes()).expect("the file is written");
}

fn text(b: &saman::Blocking, path: &std::path::Path) -> String {
    eitri::read_string(b, path, 1 << 20).expect("the file is read")
}

fn user_file(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("user.toml")
}

#[test]
fn a_set_through_a_link_keeps_the_link_and_changes_the_target() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let kept = sb.home().join("dotfiles");
        eitri::fs::create_dir(b, &kept).unwrap();
        put(b, &kept.join("settings.toml"), "editor.wrap = true\n");
        let path = user_file(&sb);
        eitri::fs::symlink(b, kept.join("settings.toml"), &path).unwrap();
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.read_files_with(Level::User, std::sync::Arc::new(skipan::read_own));
        s.reload(b).expect("reloads");
        assert!(s.get::<bool>("editor.wrap").expect("get"));
        s.set(b, "editor.tab-width", json!(2), Level::User, None)
            .expect("set");
        let link = eitri::fs::symlink_metadata(b, &path).unwrap();
        assert!(link.file_type().is_symlink());
        assert!(text(b, &kept.join("settings.toml")).contains("tab-width = 2"));
    })
    .unwrap();
}

#[test]
fn a_set_through_a_linked_folder_writes_in_the_target_folder() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let kept = sb.home().join("dotfiles");
        eitri::fs::create_dir(b, &kept).unwrap();
        eitri::fs::symlink(b, &kept, sb.home().join("config")).unwrap();
        let path = sb.home().join("config").join("settings.toml");
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.read_files_with(Level::User, std::sync::Arc::new(skipan::read_own));
        s.set(b, "editor.tab-width", json!(2), Level::User, None)
            .expect("set");
        assert!(text(b, &kept.join("settings.toml")).contains("tab-width = 2"));
    })
    .unwrap();
}

#[test]
fn a_set_through_a_link_to_no_file_changes_nothing() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        eitri::fs::symlink(b, sb.home().join("gone.toml"), &path).unwrap();
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        let refused = s.set(b, "editor.tab-width", json!(2), Level::User, None);
        assert!(refused.is_err());
        let link = eitri::fs::symlink_metadata(b, &path).unwrap();
        assert!(link.file_type().is_symlink());
    })
    .unwrap();
}

#[test]
fn unset_removes_one_entry_and_keeps_the_comments_and_the_other_keys() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        let before = "# root = \"/x\"\n\n[editor]\n# how wide a tab is\ntab-width = 4 # four\nwrap = true\ntheme = \"dark\"\n";
        put(b, &path, before);
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.reload(b).expect("reloads");
        assert!(s.unset(b, "editor.tab-width", Level::User).expect("unset"));
        assert_eq!(text(b, &path), before.replace("tab-width = 4 # four\n", ""));
        assert_eq!(s.get::<i64>("editor.tab-width").expect("get"), 8);
        assert!(s.get::<bool>("editor.wrap").expect("get"));
    })
    .unwrap();
}

#[test]
fn unset_of_a_key_that_is_not_there_writes_nothing() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        let before = "[editor]\nwrap = true\n";
        put(b, &path, before);
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.reload(b).expect("reloads");
        let stamp = eitri::fs::metadata(b, &path).expect("stat").modified().ok();
        assert!(!s.unset(b, "editor.tab-width", Level::User).expect("unset"));
        assert_eq!(text(b, &path), before);
        let after = eitri::fs::metadata(b, &path).expect("stat").modified().ok();
        assert_eq!(after, stamp);
    })
    .unwrap();
}

fn project(id: &str) -> Scope {
    Scope {
        project: Some(id.into()),
        ..Scope::default()
    }
}

#[test]
fn provenance_names_file_and_line() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let path = user_file(&sb);
    put(b,
        &path,
        "# the user's settings\neditor.tab-width = 4\neditor.theme = \"dark\"\neditor.wrap = true\neditor.fonts = [\"a\", \"b\"]\n",
    );
    let s = settings();
    s.attach(Level::User, &path).expect("attaches");
    assert_eq!(s.reload(b).expect("reloads"), Vec::<String>::new());

    assert_eq!(s.get::<i64>("editor.tab-width").expect("get"), 4);
    assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");
    assert!(s.get::<bool>("editor.wrap").expect("get"));
    assert_eq!(
        s.get::<Vec<String>>("editor.fonts").expect("get"),
        ["a", "b"]
    );
    let p = s.provenance("editor.tab-width").expect("provenance");
    assert_eq!(p.level, Level::User);
    assert_eq!(
        p.source,
        Source::File {
            path: path.clone(),
            line: 2
        }
    );
    let theme = s.provenance("editor.theme").expect("provenance");
    assert_eq!(
        theme.source,
        Source::File {
            path: path.clone(),
            line: 3
        }
    );
    assert!(theme.to_string().contains("user.toml:3"), "{theme}");
    // an unset key answers with the default, and says so
    let d = s.provenance("editor.ruler").expect("provenance");
    assert_eq!((d.level, d.source), (Level::BuiltIn, Source::Default));
    assert!((s.get::<f64>("editor.ruler").expect("get") - 1.5).abs() < f64::EPSILON);
    assert_eq!(
        s.get::<i64>("nope").expect_err("unknown").kind(),
        villa::Kind::NotFound
    );
}).unwrap();
}

#[test]
fn the_levels_are_named_and_ordered() {
    saman::entry(|b| {
        let names: Vec<&str> = Level::ALL.iter().map(|l| l.name()).collect();
        assert_eq!(
            names,
            [
                "built-in",
                "setup",
                "user",
                "machine",
                "project",
                "project-local",
                "override",
                "stream",
                "language",
                "document",
                "pane"
            ]
        );
        assert!(Level::ALL.windows(2).all(|w| w[0] < w[1]), "ALL is sorted");
        for l in Level::ALL {
            assert_eq!(Level::from_name(l.name()), Some(l));
        }
        let files: Vec<Level> = Level::ALL.into_iter().filter(|l| l.is_file()).collect();
        assert_eq!(
            files,
            [
                Level::User,
                Level::Machine,
                Level::Project,
                Level::ProjectLocal
            ]
        );
        assert!(Level::Project < Level::ProjectLocal && Level::ProjectLocal < Level::Override);

        // the setup level stays empty and takes no file; a project level takes one file per project
        let s = settings();
        assert_eq!(
            s.attach(Level::Setup, "x.toml").expect_err("empty").kind(),
            villa::Kind::Refused
        );
        assert_eq!(
            s.attach(Level::Project, "x.toml")
                .expect_err("per project")
                .kind(),
            villa::Kind::Invalid
        );
        assert_eq!(
            s.set(b, "editor.theme", json!("x"), Level::Setup)
                .expect_err("setups write it")
                .kind(),
            villa::Kind::Refused
        );
    })
    .unwrap();
}

#[test]
fn every_provenance_form_displays() {
    let show = |level, source| Provenance { level, source }.to_string();
    assert_eq!(show(Level::BuiltIn, Source::Default), "built-in default");
    assert_eq!(
        show(
            Level::ProjectLocal,
            Source::File {
                path: "/c/projects/ab12/settings.toml".into(),
                line: 4
            }
        ),
        "project-local /c/projects/ab12/settings.toml:4"
    );
    assert_eq!(
        show(
            Level::Setup,
            Source::Setup {
                name: "rustacean".into(),
                commit: "9f3c2a1".into(),
                path: "settings.toml".into(),
                line: 7
            }
        ),
        "setup rustacean@9f3c2a1 settings.toml:7"
    );
    assert_eq!(
        show(
            Level::Override,
            Source::Override {
                source: "user".into()
            }
        ),
        "override (editor: user)"
    );
    assert_eq!(
        show(Level::Language, Source::Extension("vim-keys".into())),
        "language by extension vim-keys"
    );
    assert_eq!(
        show(Level::Pane, Source::Runtime),
        "pane (set in this session)"
    );
}

#[test]
fn clear_scoped_removes_what_set_scoped_put_and_tells_the_watchers() {
    saman::entry(|b| {
        let s = settings();
        let key = "editor.tab-width";
        let rx = s.watch();
        let stream = |id: &str| Scope {
            stream: Some(id.into()),
            ..Scope::default()
        };
        let read = |id: &str| s.snapshot().get_in::<i64>(key, &stream(id)).expect("get");
        s.set_scoped(b, key, json!(4), Level::Stream, "task-7")
            .expect("stream");
        s.set_scoped(b, key, json!(5), Level::Stream, "task-8")
            .expect("stream");
        s.set_by_extension(b, "ext", key, json!(6), Level::Stream, "task-9")
            .expect("extension");
        assert_eq!((read("task-7"), read("task-8"), read("task-9")), (4, 5, 6));
        while rx.try_recv().is_ok() {}

        s.clear_scoped(key, Level::Stream, "task-7").expect("clear");
        assert_eq!(read("task-7"), 8, "the value falls back to the default");
        assert_eq!(
            s.snapshot()
                .provenance_in(key, &stream("task-7"))
                .expect("provenance")
                .level,
            Level::BuiltIn
        );
        assert_eq!(read("task-8"), 5, "another scope's value stays");
        assert_eq!(rx.try_recv().expect("the watcher hears of it").key, key);

        // nothing to clear, or not the caller's to clear: no change and no announcement
        s.clear_scoped(key, Level::Stream, "task-7").expect("again");
        s.clear_scoped(key, Level::Stream, "task-9")
            .expect("an extension's value");
        assert_eq!(read("task-9"), 6, "an extension's value stays");
        assert!(rx.try_recv().is_err(), "no announcement for no change");

        // a level that is not scoped is refused
        for level in [Level::User, Level::Project, Level::Override, Level::BuiltIn] {
            assert_eq!(
                s.clear_scoped(key, level, "x").expect_err("refused").kind(),
                villa::Kind::Invalid,
                "{level}"
            );
        }
    })
    .unwrap();
}

#[test]
fn scoped_keys_lists_what_set_scoped_put_for_one_scope() {
    saman::entry(|b| {
        let s = settings();
        s.set_scoped(b, "editor.theme", json!("dark"), Level::Stream, "task-7")
            .expect("stream");
        s.set_scoped(b, "editor.tab-width", json!(4), Level::Stream, "task-7")
            .expect("stream");
        s.set_scoped(b, "editor.wrap", json!(true), Level::Stream, "task-8")
            .expect("another stream");
        s.set_scoped(b, "editor.wrap", json!(true), Level::Language, "task-7")
            .expect("another level, the same id");
        s.set_by_extension(
            b,
            "ext",
            "editor.ruler",
            json!(2.5),
            Level::Stream,
            "task-7",
        )
        .expect("extension");
        assert_eq!(
            s.scoped_keys(Level::Stream, "task-7").expect("keys"),
            vec!["editor.tab-width".to_string(), "editor.theme".to_string()],
            "sorted, with no other scope's key and no extension's key"
        );
        s.clear_scoped("editor.theme", Level::Stream, "task-7")
            .expect("clear");
        assert_eq!(
            s.scoped_keys(Level::Stream, "task-7").expect("keys"),
            vec!["editor.tab-width".to_string()]
        );
        assert_eq!(
            s.scoped_keys(Level::Stream, "nobody").expect("keys"),
            Vec::<String>::new()
        );
        for level in [Level::User, Level::Project, Level::Override] {
            assert_eq!(
                s.scoped_keys(level, "x").expect_err("refused").kind(),
                villa::Kind::Invalid,
                "{level}"
            );
        }
    })
    .unwrap();
}

#[test]
fn the_levels_stack_most_specific_last() {
    saman::entry(|b| {
        let s = settings();
        let key = "editor.tab-width";
        let get = |scope: &Scope| s.snapshot().get_in::<i64>(key, scope).expect("get");
        let level = |scope: &Scope| {
            s.snapshot()
                .provenance_in(key, scope)
                .expect("provenance")
                .level
        };
        let none = Scope::default();
        assert_eq!((get(&none), level(&none)), (8, Level::BuiltIn));

        // the order is user < machine < project < project-local < override < stream < language < document < pane
        s.set(b, key, json!(1), Level::User).expect("user");
        s.set(b, key, json!(2), Level::Machine).expect("machine");
        assert_eq!((get(&none), level(&none)), (2, Level::Machine));
        s.set_scoped(b, key, json!(3), Level::Project, "p1")
            .expect("project");
        assert_eq!(
            (get(&none), level(&none)),
            (2, Level::Machine),
            "a project level is read only for its project"
        );
        let p1 = project("p1");
        assert_eq!((get(&p1), level(&p1)), (3, Level::Project));
        s.set_scoped(b, key, json!(33), Level::ProjectLocal, "p1")
            .expect("project-local");
        assert_eq!(
            (get(&p1), level(&p1)),
            (33, Level::ProjectLocal),
            "project-local beats project"
        );
        s.set_override(b, key, json!(34), Some("p1"), "user")
            .expect("override");
        assert_eq!((get(&p1), level(&p1)), (34, Level::Override));
        s.set_scoped(b, key, json!(4), Level::Stream, "task-7")
            .expect("stream");
        s.set_scoped(b, key, json!(5), Level::Language, "rust")
            .expect("language");
        s.set_scoped(b, key, json!(6), Level::Document, "a.rs")
            .expect("document");
        s.set_scoped(b, key, json!(7), Level::Pane, "pane-1")
            .expect("pane");

        let mut scope = Scope {
            project: Some("p1".into()),
            stream: Some("task-7".into()),
            ..Scope::default()
        };
        assert_eq!((get(&scope), level(&scope)), (4, Level::Stream));
        scope.language = Some("rust".into());
        assert_eq!((get(&scope), level(&scope)), (5, Level::Language));
        scope.document = Some("a.rs".into());
        assert_eq!((get(&scope), level(&scope)), (6, Level::Document));
        scope.pane = Some("pane-1".into());
        assert_eq!((get(&scope), level(&scope)), (7, Level::Pane));
        // another language, another stream: the scoped values do not apply
        let other = Scope {
            project: Some("p1".into()),
            stream: Some("task-8".into()),
            language: Some("python".into()),
            ..Scope::default()
        };
        assert_eq!((get(&other), level(&other)), (34, Level::Override));

        // refused: the built-in level, a scoped level without an id, a wrong type, an undefined key
        assert_eq!(
            s.set(b, key, json!(1), Level::BuiltIn)
                .expect_err("fixed")
                .kind(),
            villa::Kind::Refused
        );
        for level in [
            Level::Pane,
            Level::Project,
            Level::ProjectLocal,
            Level::Override,
        ] {
            assert_eq!(
                s.set(b, key, json!(1), level)
                    .expect_err("needs an id")
                    .kind(),
                villa::Kind::Invalid,
                "{level}"
            );
        }
        assert_eq!(
            s.set_scoped(b, key, json!(1), Level::User, "x")
                .expect_err("no id")
                .kind(),
            villa::Kind::Invalid
        );
        assert_eq!(
            s.set(b, key, json!("x"), Level::User)
                .expect_err("a string")
                .kind(),
            villa::Kind::Invalid
        );
        assert_eq!(
            s.set(b, "nope", json!(1), Level::User)
                .expect_err("undefined")
                .kind(),
            villa::Kind::NotFound
        );
        // an extension's override, for a language, says whose it is
        s.set_by_extension(
            b,
            "vim-keys",
            "editor.theme",
            json!("night"),
            Level::Language,
            "rust",
        )
        .expect("extension");
        let rust = Scope {
            language: Some("rust".into()),
            ..Scope::default()
        };
        assert_eq!(
            s.snapshot()
                .provenance_in("editor.theme", &rust)
                .expect("provenance")
                .source,
            Source::Extension("vim-keys".into())
        );
        assert_eq!(
            s.get::<String>("editor.theme").expect("get"),
            "light",
            "other languages do not see it"
        );
    })
    .unwrap();
}

#[test]
fn two_projects_have_separate_stacks_and_a_project_override_beats_the_global_one() {
    saman::entry(|b| {
        let s = settings();
        let key = "editor.theme";
        let theme = |scope: &Scope| s.snapshot().get_in::<String>(key, scope).expect("get");
        let source = |scope: &Scope| {
            s.snapshot()
                .provenance_in(key, scope)
                .expect("provenance")
                .source
        };
        s.set_scoped(b, key, json!("a-project"), Level::Project, "a")
            .expect("a");
        s.set_scoped(b, key, json!("b-local"), Level::ProjectLocal, "b")
            .expect("b");
        assert_eq!(theme(&project("a")), "a-project");
        assert_eq!(theme(&project("b")), "b-local");
        assert_eq!(
            theme(&project("c")),
            "light",
            "a third project sees neither"
        );
        assert_eq!(theme(&Scope::default()), "light", "no project sees neither");

        // a global override reaches every project, and the project's own override beats it
        s.set_override(b, key, json!("global"), None, "user")
            .expect("global");
        assert_eq!(theme(&project("a")), "global");
        assert_eq!(theme(&project("b")), "global");
        assert_eq!(theme(&Scope::default()), "global");
        s.set_override(b, key, json!("only-a"), Some("a"), "extension vim")
            .expect("a's");
        assert_eq!(theme(&project("a")), "only-a");
        assert_eq!(theme(&project("b")), "global");
        assert_eq!(
            source(&project("a")),
            Source::Override {
                source: "extension vim".into()
            }
        );
        assert_eq!(
            s.snapshot()
                .provenance_in(key, &project("a"))
                .expect("provenance")
                .to_string(),
            "override (editor: extension vim)"
        );
        // the ids are real ids
        for bad in ["", "*"] {
            assert_eq!(
                s.set_scoped(b, key, json!("x"), Level::Project, bad)
                    .expect_err("reserved")
                    .kind(),
                villa::Kind::Invalid
            );
        }
    })
    .unwrap();
}

#[test]
fn project_files_are_read_per_project_and_project_local_wins() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("repo");
        eitri::fs::create_dir_all(b, root.join(".drgnx")).expect("a dir");
        let shared = root.join(".drgnx/settings.toml");
        let private = sb.home().join("config/projects/ab12/settings.toml");
        eitri::fs::create_dir_all(b, private.parent().expect("a parent")).expect("a dir");
        put(
            b,
            &shared,
            "editor.theme = \"repo\"\neditor.tab-width = 2\n",
        );
        put(b, &private, "editor.theme = \"mine\"\n");
        let s = settings();
        s.attach_project(Level::Project, "ab12", &root, &shared)
            .expect("attaches");
        s.attach_project(Level::ProjectLocal, "ab12", &root, &private)
            .expect("attaches");
        assert_eq!(s.reload(b).expect("reloads"), Vec::<String>::new());
        let snap = s.snapshot();
        let p = project("ab12");
        assert_eq!(
            snap.get_in::<String>("editor.theme", &p).expect("get"),
            "mine"
        );
        assert_eq!(
            snap.provenance_in("editor.theme", &p)
                .expect("provenance")
                .source,
            Source::File {
                path: private.clone(),
                line: 1
            }
        );
        assert_eq!(snap.get_in::<i64>("editor.tab-width", &p).expect("get"), 2);
        assert_eq!(
            snap.provenance_in("editor.tab-width", &p)
                .expect("provenance")
                .level,
            Level::Project
        );
        // another project, and no project, see neither file
        assert_eq!(
            snap.get_in::<String>("editor.theme", &project("zz"))
                .expect("get"),
            "light"
        );
        assert_eq!(snap.get::<i64>("editor.tab-width").expect("get"), 8);

        // a set at a project level lands in that project's file, and a reload hears of the change
        let changes = s.watch();
        s.set_scoped(b, "editor.wrap", json!(true), Level::ProjectLocal, "ab12")
            .expect("set");
        assert_eq!(
            text(b, &private),
            "editor.theme = \"mine\"\neditor.wrap = true\n"
        );
        assert!(s.snapshot().get_in::<bool>("editor.wrap", &p).expect("get"));
        put(b, &private, "editor.theme = \"changed\"\n");
        s.reload(b).expect("reloads");
        let keys: Vec<String> = changes.try_iter().map(|c| c.key).collect();
        assert!(keys.contains(&"editor.theme".to_string()), "{keys:?}");
        assert!(keys.contains(&"editor.wrap".to_string()), "{keys:?}");
        assert_eq!(
            s.snapshot()
                .get_in::<String>("editor.theme", &p)
                .expect("get"),
            "changed"
        );
    })
    .unwrap();
}

#[test]
fn reload_mid_command_sees_one_snapshot() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(b, &path, "editor.tab-width = 4\n");
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.reload(b).expect("reloads");
        let changes = s.watch();

        // a command starts, and reads its snapshot
        let snap = s.snapshot();
        assert_eq!(snap.get::<i64>("editor.tab-width").expect("get"), 4);

        // the file changes under it, and the settings reload; a `set` lands too
        put(b, &path, "editor.tab-width = 2\neditor.theme = \"dark\"\n");
        s.reload(b).expect("reloads");
        s.set(b, "editor.wrap", json!(true), Level::Machine)
            .expect("set");

        // the command still sees one consistent view: the old one
        assert_eq!(snap.get::<i64>("editor.tab-width").expect("get"), 4);
        assert_eq!(snap.get::<String>("editor.theme").expect("get"), "light");
        assert!(!snap.get::<bool>("editor.wrap").expect("get"));
        // and the next command sees the new
        let now = s.snapshot();
        assert_eq!(now.get::<i64>("editor.tab-width").expect("get"), 2);
        assert_eq!(now.get::<String>("editor.theme").expect("get"), "dark");
        assert!(now.generation() > snap.generation());

        let mut keys: Vec<String> = changes.try_iter().map(|c| c.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys, ["editor.tab-width", "editor.theme", "editor.wrap"]);
    })
    .unwrap();
}

#[test]
fn set_writes_atomically() {
    saman::entry(|b2| {
    let sb = raun::Sandbox::new();
    let dir = sb.home().join("cfg");
    eitri::fs::create_dir_all(b2, &dir).expect("a dir");
    let path = dir.join("user.toml");
    let s = settings();
    s.attach(Level::User, &path).expect("attaches");
    s.set(b2, "editor.tab-width", json!(3), Level::User)
        .expect("set");
    s.set(b2, "editor.theme", json!("dark \"quoted\"\nline"), Level::User)
        .expect("set");
    s.set(b2, "editor.fonts", json!(["a b", "c"]), Level::User)
        .expect("set");
    s.set(b2, "editor.ruler", json!(2), Level::User)
        .expect("an integer fits a float");

    // the file is whole and the folder holds nothing else (no temporary file is left)
    let names: Vec<_> = eitri::fs::read_dir(b2, &dir)
        .expect("lists")
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, ["user.toml"]);
    let line_of_theme = s.provenance("editor.theme").expect("provenance").source;
    assert!(
        matches!(&line_of_theme, Source::File { path: p, line } if *p == path && (1..=4).contains(line)),
        "{line_of_theme:?}"
    );

    // a second settings object reads back what was written, with the same lines
    let again = settings();
    again.attach(Level::User, &path).expect("attaches");
    assert_eq!(again.reload(b2).expect("reloads"), Vec::<String>::new());
    assert_eq!(again.get::<i64>("editor.tab-width").expect("get"), 3);
    assert_eq!(
        again.get::<String>("editor.theme").expect("get"),
        "dark \"quoted\"\nline"
    );
    assert_eq!(
        again.get::<Vec<String>>("editor.fonts").expect("get"),
        ["a b", "c"]
    );
    assert!((again.get::<f64>("editor.ruler").expect("get") - 2.0).abs() < f64::EPSILON);
    for key in [
        "editor.tab-width",
        "editor.theme",
        "editor.fonts",
        "editor.ruler",
    ] {
        assert_eq!(
            again.provenance(key).expect("provenance").source,
            s.provenance(key).expect("provenance").source,
            "{key}"
        );
    }

    // a write that fails changes nothing in memory
    let lost = settings();
    lost.attach(Level::User, sb.home().join("missing-dir/user.toml"))
        .expect("attaches");
    assert!(lost.set(b2, "editor.tab-width", json!(9), Level::User).is_err());
    assert_eq!(lost.get::<i64>("editor.tab-width").expect("get"), 8);

    // a file that does not parse is not overwritten
    let broken = sb.home().join("broken.toml");
    put(b2, &broken, "editor.theme = \"dark\n");
    let b = settings();
    b.attach(Level::User, &broken).expect("attaches");
    assert_eq!(
        b.set(b2, "editor.tab-width", json!(9), Level::User)
            .expect_err("not parsed")
            .kind(),
        villa::Kind::Invalid
    );
    assert_eq!(text(b2, &broken), "editor.theme = \"dark\n");
}).unwrap();
}

#[test]
fn set_keeps_the_users_comments_order_and_other_keys() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let path = user_file(&sb);
    let before = "# my settings, hand written\n\n[editor]\n# how wide a tab is\ntab-width = 4 # four, always\nwrap = true\n\n# the fonts\n[editor.extra]\nnote = \"kept\"\n";
    put(b, &path, before);
    let s = settings();
    s.attach(Level::User, &path).expect("attaches");
    s.define("editor.extra.note", Kind::Str, json!(""))
        .expect("defines");
    s.reload(b).expect("reloads");
    assert_eq!(s.get::<i64>("editor.tab-width").expect("get"), 4);
    assert_eq!(s.get::<String>("editor.extra.note").expect("get"), "kept");

    // a replaced value keeps the comment after it, and nothing else moves
    s.set(b, "editor.tab-width", json!(2), Level::User)
        .expect("set");
    assert_eq!(
        text(b, &path),
        before.replace("tab-width = 4 # four", "tab-width = 2 # four")
    );
    // setting the value it has leaves the file byte for byte as it was
    s.set(b, "editor.extra.note", json!("kept"), Level::User)
        .expect("set");
    assert_eq!(
        text(b, &path),
        before.replace("tab-width = 4 # four", "tab-width = 2 # four")
    );
    // a new key is added, and the lines of the others stay right
    s.set(b, "editor.theme", json!("dark"), Level::User)
        .expect("set");
    let after = text(b, &path);
    assert!(after.starts_with("# my settings, hand written\n\n[editor]\n# how wide a tab is\n"));
    assert!(
        after.contains("# the fonts\n[editor.extra]\nnote = \"kept\"\n"),
        "{after}"
    );
    let again = settings();
    again
        .define("editor.extra.note", Kind::Str, json!(""))
        .expect("defines");
    again.attach(Level::User, &path).expect("attaches");
    assert_eq!(again.reload(b).expect("reloads"), Vec::<String>::new());
    assert_eq!(again.get::<String>("editor.theme").expect("get"), "dark");
    assert_eq!(again.get::<i64>("editor.tab-width").expect("get"), 2);
}).unwrap();
}

#[test]
fn lines_are_right_inside_a_table() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let path = user_file(&sb);
    put(b,
        &path,
        "# a comment\n\n[editor]\ntab-width = 4\n\n# another\ntheme = \"dark\"\n\n[other]\nx = 1\n",
    );
    let s = settings();
    s.define("other.x", Kind::Int, json!(0)).expect("defines");
    s.attach(Level::User, &path).expect("attaches");
    assert_eq!(s.reload(b).expect("reloads"), Vec::<String>::new());
    let line = |key: &str| match s.provenance(key).expect("provenance").source {
        Source::File { line, .. } => line,
        other => panic!("not a file: {other:?}"),
    };
    assert_eq!(line("editor.tab-width"), 4);
    assert_eq!(line("editor.theme"), 7);
    assert_eq!(line("other.x"), 10);
}).unwrap();
}

#[test]
fn a_bad_entry_is_reported_and_the_rest_stands() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(
            b,
            &path,
            "# user\neditor.tab-width = \"wide\"\neditor.unknown = 1\neditor.theme = \"dark\"\n",
        );
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        let problems = s.reload(b).expect("reloads");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems[0].contains("user.toml:2") && problems[0].contains("editor.tab-width"),
            "{problems:?}"
        );
        assert!(
            problems[1].contains("user.toml:3") && problems[1].contains("no setting"),
            "{problems:?}"
        );
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");
        assert_eq!(
            s.get::<i64>("editor.tab-width").expect("get"),
            8,
            "the bad value did not land"
        );

        // a file that does not parse keeps the level as it was
        put(b, &path, "editor.theme = \"light\n");
        let problems = s.reload(b).expect("reloads");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("user.toml:1"), "{problems:?}");
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");

        // a missing file is an empty level
        let missing = settings();
        missing
            .attach(Level::Machine, sb.home().join("none.toml"))
            .expect("attaches");
        assert_eq!(missing.reload(b).expect("reloads"), Vec::<String>::new());
        assert_eq!(missing.get::<i64>("editor.tab-width").expect("get"), 8);
        let v: Value = json!(1);
        assert_eq!(
            missing
                .define("editor.tab-width", Kind::Int, v)
                .expect_err("twice")
                .kind(),
            villa::Kind::Conflict
        );
    })
    .unwrap();
}

#[test]
fn the_size_and_depth_limits_hold() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(b, &path, "editor.theme = \"dark\"\n");
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.reload(b).expect("reloads");

        // over 1 MiB: refused, and the level stays as it was
        let big = format!("editor.theme = \"big\"\n# {}\n", "x".repeat((1 << 20) + 16));
        put(b, &path, &big);
        let problems = s.reload(b).expect("reloads");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");

        // deeper than 32 tables: one problem names it, the rest of the file stands
        let deep: Vec<String> = (0..40).map(|i| format!("k{i}")).collect();
        put(
            b,
            &path,
            &format!("editor.theme = \"deep\"\n\n[{}]\nx = 1\n", deep.join(".")),
        );
        let problems = s.reload(b).expect("reloads");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("deeper than 32"), "{problems:?}");
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "deep");
    })
    .unwrap();
}

fn profile_decoder() -> Options {
    Options {
        decoder: Some(Arc::new(|v: &Value| {
            let ok = v.as_object().is_some_and(|o| {
                o.values()
                    .all(|p| p.get("command").is_some_and(Value::is_string))
            });
            if ok {
                Ok(())
            } else {
                Err(villa::Error::invalid("every profile needs a command"))
            }
        })),
        ..Options::default()
    }
}

#[test]
fn a_value_setting_holds_a_table_checked_by_its_decoder() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let path = user_file(&sb);
    put(b,
        &path,
        "[agents]\nname = \"x\"\nprofiles = { claude = { command = \"claude\", args = [\"-p\"] } }\n",
    );
    let s = Settings::new();
    s.define("agents.name", Kind::Str, json!(""))
        .expect("defines");
    s.define_with("agents.profiles", Kind::Value, json!({}), profile_decoder())
        .expect("defines");
    s.define_with(
        "agents.last-good",
        Kind::Value,
        json!({}),
        Options {
            on_error: OnError::LastGood,
            ..profile_decoder()
        },
    )
    .expect("defines");
    s.attach(Level::User, &path).expect("attaches");
    assert_eq!(s.reload(b).expect("reloads"), Vec::<String>::new());
    let want = json!({"claude": {"command": "claude", "args": ["-p"]}});
    assert_eq!(
        s.snapshot()
            .value_in("agents.profiles", &Scope::default())
            .expect("value"),
        want
    );
    assert_eq!(
        s.snapshot().on_error("agents.profiles").expect("mode"),
        OnError::Strict
    );
    assert_eq!(
        s.provenance("agents.profiles").expect("provenance").source,
        Source::File {
            path: path.clone(),
            line: 3
        }
    );

    // a structured value is set and read back whole
    let two = json!({"a": {"command": "a"}, "b": {"command": "b", "env": {"K": "v"}}});
    s.set(b, "agents.profiles", two.clone(), Level::User)
        .expect("set");
    let again = Settings::new();
    again
        .define("agents.name", Kind::Str, json!(""))
        .expect("defines");
    again
        .define_with("agents.profiles", Kind::Value, json!({}), profile_decoder())
        .expect("defines");
    again.attach(Level::User, &path).expect("attaches");
    assert_eq!(again.reload(b).expect("reloads"), Vec::<String>::new());
    assert_eq!(
        again
            .snapshot()
            .value_in("agents.profiles", &Scope::default())
            .expect("value"),
        two
    );
    assert_eq!(again.get::<String>("agents.name").expect("get"), "x");

    // the decoder refuses a value in `set`, with nothing written
    assert_eq!(
        s.set(b, "agents.profiles", json!({"a": {}}), Level::User)
            .expect_err("no command")
            .kind(),
        villa::Kind::Invalid
    );
    assert_eq!(
        s.snapshot()
            .value_in("agents.profiles", &Scope::default())
            .expect("value"),
        two
    );

    // a file's refused entry is a problem with file:line, and that one entry falls back: the default for a strict
    // setting, the last good value for a last-good one
    put(b,
        &path,
        "[agents]\nname = \"y\"\nlast-good = { a = { command = \"a\" } }\n",
    );
    s.reload(b).expect("reloads");
    let good = json!({"a": {"command": "a"}});
    assert_eq!(
        s.snapshot()
            .value_in("agents.last-good", &Scope::default())
            .expect("value"),
        good
    );
    put(b,
        &path,
        "[agents]\nname = \"z\"\nprofiles = { a = { oops = 1 } }\nlast-good = { a = { oops = 1 } }\n",
    );
    let problems = s.reload(b).expect("reloads");
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems[0].contains("user.toml:3")
            && problems[0].contains("every profile needs a command"),
        "{problems:?}"
    );
    assert_eq!(s.get::<String>("agents.name").expect("get"), "z");
    assert_eq!(
        s.snapshot()
            .value_in("agents.profiles", &Scope::default())
            .expect("value"),
        json!({}),
        "strict: the default"
    );
    assert_eq!(
        s.snapshot()
            .value_in("agents.last-good", &Scope::default())
            .expect("value"),
        good,
        "last good: the value from before"
    );
}).unwrap();
}

#[test]
fn a_union_list_joins_the_levels_and_remove_drops_an_item() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let user = user_file(&sb);
        let machine = sb.home().join("machine.toml");
        put(b, &user, "search.ignore = [\"target\", \"dist\"]\n");
        put(
            b,
            &machine,
            "search.ignore = [\"node_modules\", \"dist\"]\nsearch.ignore-remove = [\"target\"]\n",
        );
        let s = Settings::new();
        s.define_with(
            "search.ignore",
            Kind::List,
            json!([".git"]),
            Options {
                merge: Merge::Union,
                ..Options::default()
            },
        )
        .expect("defines");
        s.define("search.plain", Kind::List, json!(["a"]))
            .expect("defines");
        s.attach(Level::User, &user).expect("attaches");
        s.attach(Level::Machine, &machine).expect("attaches");
        assert_eq!(s.reload(b).expect("reloads"), Vec::<String>::new());
        // the default, then the user's, then the machine's: joined without a repeat, and the machine dropped `target`
        assert_eq!(
            s.get::<Vec<String>>("search.ignore").expect("get"),
            [".git", "dist", "node_modules"]
        );
        let p = s.provenance("search.ignore").expect("provenance");
        assert_eq!(
            p.level,
            Level::Machine,
            "the most specific level that took part"
        );
        // a project adds on top; another project does not see it
        s.set_scoped(
            b,
            "search.ignore",
            json!(["build"]),
            Level::ProjectLocal,
            "p1",
        )
        .expect("set");
        assert_eq!(
            s.snapshot()
                .get_in::<Vec<String>>("search.ignore", &project("p1"))
                .expect("get"),
            [".git", "dist", "node_modules", "build"]
        );
        assert_eq!(
            s.snapshot()
                .get_in::<Vec<String>>("search.ignore", &project("p2"))
                .expect("get"),
            [".git", "dist", "node_modules"]
        );
        // a replace setting is not joined; a union must be a list
        assert_eq!(
            s.define_with(
                "search.n",
                Kind::Int,
                json!(1),
                Options {
                    merge: Merge::Union,
                    ..Options::default()
                }
            )
            .expect_err("not a list")
            .kind(),
            villa::Kind::Invalid
        );
        // `set` keeps the `-remove` key beside it
        s.set(b, "search.ignore", json!(["a", "b"]), Level::Machine)
            .expect("set");
        assert!(text(b, &machine).contains("search.ignore-remove = [\"target\"]"));
    })
    .unwrap();
}

/// Off when one of the two says off.
fn either(repo: &Value, below: &Value) -> Value {
    json!(repo == &json!(true) || below == &json!(true))
}

/// Settings with `search.quiet`, which a repository can only turn on, and the files of the user, of the machine, of the
/// repository of the project `ab12` and of the user for this project.
fn narrowed(b: &saman::Blocking, sb: &raun::Sandbox) -> (Settings, [PathBuf; 4]) {
    let root = sb.home().join("repo");
    let files = [
        user_file(sb),
        sb.home().join("machine.toml"),
        root.join(".drgnx/settings.toml"),
        sb.home().join("config/projects/ab12/settings.toml"),
    ];
    for file in &files {
        eitri::fs::create_dir_all(b, file.parent().expect("a parent")).expect("a dir");
    }
    let s = Settings::new();
    s.define_with(
        "search.quiet",
        Kind::Bool,
        json!(false),
        Options {
            merge: Merge::Narrow(Narrow(either)),
            ..Options::default()
        },
    )
    .expect("defines");
    s.attach(Level::User, &files[0]).expect("attaches");
    s.attach(Level::Machine, &files[1]).expect("attaches");
    s.attach_project(Level::Project, "ab12", &root, &files[2])
        .expect("attaches");
    s.attach_project(Level::ProjectLocal, "ab12", &root, &files[3])
        .expect("attaches");
    (s, files)
}

/// Catches: a repository that takes a wish of the user back. Its value is joined with the user's, for its own project only;
/// each level of the user's own replaces, and the sources name each file that took part.
#[test]
fn a_repository_makes_a_narrowed_value_stricter_and_never_less_strict() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (s, [user, machine, repo, local]) = narrowed(b, &sb);
        let off = "search.quiet = false\n";
        let on = "search.quiet = true\n";
        let at = project("ab12");
        // the user's, the machine's, the repository's, the user's for the project; the value, and the levels it is from
        let rows: [([&str; 4], bool, &[Level]); 7] = [
            (["", "", "", ""], false, &[Level::BuiltIn]),
            (["", "", on, ""], true, &[Level::Project]),
            ([on, "", off, ""], true, &[Level::Project, Level::User]),
            ([off, "", on, ""], true, &[Level::Project, Level::User]),
            // below the repository the most specific level holds, as for each other setting
            ([on, off, off, ""], false, &[Level::Project, Level::Machine]),
            ([on, "", on, off], false, &[Level::ProjectLocal]),
            ([off, "", off, on], true, &[Level::ProjectLocal]),
        ];
        for (texts, value, levels) in rows {
            for (file, text) in [&user, &machine, &repo, &local].into_iter().zip(texts) {
                put(b, file, text);
            }
            assert_eq!(s.reload(b).expect("reloads"), Vec::<String>::new());
            let snap = s.snapshot();
            assert_eq!(
                snap.get_in::<bool>("search.quiet", &at).expect("get"),
                value,
                "{texts:?}"
            );
            let from: Vec<Level> = snap
                .sources_in("search.quiet", &at)
                .expect("sources")
                .iter()
                .map(|p| p.level)
                .collect();
            assert_eq!(from, levels, "{texts:?}");
        }
        // the repository's value is nothing for another project, and nothing for no project
        put(b, &repo, on);
        put(b, &user, "");
        s.reload(b).expect("reloads");
        let snap = s.snapshot();
        assert!(
            !snap
                .get_in::<bool>("search.quiet", &project("zz"))
                .expect("get")
        );
        assert!(!snap.get::<bool>("search.quiet").expect("get"));
        // what this session holds replaces both
        put(b, &user, on);
        put(b, &local, "");
        s.reload(b).expect("reloads");
        s.set_override(b, "search.quiet", json!(false), Some("ab12"), "test")
            .expect("an override");
        assert!(
            !s.snapshot()
                .get_in::<bool>("search.quiet", &at)
                .expect("get")
        );
    })
    .unwrap();
}

/// Catches: a broken file of the user that nobody hears of, because the repository's file has a value too. The value below
/// the repository's takes part, so a file there can say another one.
#[test]
fn a_file_below_the_repositorys_can_contradict_a_narrowed_value() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let (s, [user, _, repo, local]) = narrowed(b, &sb);
        let level = || {
            s.snapshot()
                .unread_in("search.quiet", &project("ab12"))
                .map(|(level, _)| level)
        };
        put(b, &repo, "search.quiet = false\n");
        put(b, &user, "search.quiet = \"loud\"\n");
        s.reload(b).expect("reloads");
        assert_eq!(level(), Some(Level::User));
        // the user's own value for the project holds, whatever a file below says
        put(b, &local, "search.quiet = true\n");
        s.reload(b).expect("reloads");
        assert_eq!(level(), None);
    })
    .unwrap();
}

#[test]
fn a_denied_key_is_skipped_in_a_project_file_and_refused_by_set() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = sb.home().join("repo");
        eitri::fs::create_dir_all(b, root.join(".drgnx")).expect("a dir");
        let shared = root.join(".drgnx/settings.toml");
        let private = sb.home().join("config/projects/ab12/settings.toml");
        eitri::fs::create_dir_all(b, private.parent().expect("a parent")).expect("a dir");
        put(
            b,
            &shared,
            "# the repo\neditor.tab-width = 2\neditor.theme = \"repo\"\n",
        );
        let user = user_file(&sb);
        put(b, &user, "editor.theme = \"mine\"\n");
        let s = settings();
        s.attach(Level::User, &user).expect("attaches");
        s.attach_project(Level::Project, "ab12", &root, &shared)
            .expect("attaches");
        s.attach_project(Level::ProjectLocal, "ab12", &root, &private)
            .expect("attaches");
        s.restrict(Level::Project, vec![Rule::Deny("editor.theme".into())])
            .expect("restricts");
        assert_eq!(
            s.restrict(Level::Pane, vec![]).expect_err("memory").kind(),
            villa::Kind::Invalid
        );
        let problems = s.reload(b).expect("reloads");
        assert_eq!(problems.len(), 1, "one notice for the key: {problems:?}");
        assert!(
            problems[0].contains("settings.toml:3") && problems[0].contains("editor.theme"),
            "{problems:?}"
        );
        let p = project("ab12");
        let snap = s.snapshot();
        // the user's value shows, with the user's provenance; the repository's other key is read
        assert_eq!(
            snap.get_in::<String>("editor.theme", &p).expect("get"),
            "mine"
        );
        assert_eq!(
            snap.provenance_in("editor.theme", &p)
                .expect("provenance")
                .level,
            Level::User
        );
        assert_eq!(snap.get_in::<i64>("editor.tab-width", &p).expect("get"), 2);

        // `set` at the repository's level is refused, with nothing written; at project-local it is allowed
        let before = text(b, &shared);
        assert_eq!(
            s.set_scoped(b, "editor.theme", json!("x"), Level::Project, "ab12")
                .expect_err("denied")
                .kind(),
            villa::Kind::Refused
        );
        assert_eq!(text(b, &shared), before);
        s.set_scoped(
            b,
            "editor.theme",
            json!("local"),
            Level::ProjectLocal,
            "ab12",
        )
        .expect("allowed");
        assert_eq!(
            s.snapshot()
                .get_in::<String>("editor.theme", &p)
                .expect("get"),
            "local"
        );
        // an allowed key at the restricted level is written as usual
        s.set_scoped(b, "editor.wrap", json!(true), Level::Project, "ab12")
            .expect("allowed");
        assert!(text(b, &shared).contains("editor.wrap = true"));
    })
    .unwrap();
}

#[test]
fn a_path_that_leaves_the_project_is_skipped() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("repo");
    let outside = sb.home().join("outside");
    eitri::fs::create_dir_all(b, root.join(".drgnx")).expect("a dir");
    eitri::fs::create_dir_all(b, root.join("src")).expect("a dir");
    eitri::fs::create_dir_all(b, &outside).expect("a dir");
    eitri::fs::symlink(b, &outside, root.join("link")).expect("a link");
    let shared = root.join(".drgnx/settings.toml");
    put(b,
        &shared,
        "[paths]\nin = \"src/new/deeper\"\nup = \"../outside\"\nabs = \"/etc\"\nlinked = \"link/x\"\nsneaky = \"src/../../outside\"\nfine = [\"src\", \"./src/a/../b\"]\nmixed = [\"src\", \"../x\"]\n",
    );
    let s = Settings::new();
    for k in ["in", "up", "abs", "linked", "sneaky"] {
        s.define(&format!("paths.{k}"), Kind::Str, json!(""))
            .expect("defines");
    }
    for k in ["fine", "mixed"] {
        s.define(&format!("paths.{k}"), Kind::List, json!([]))
            .expect("defines");
    }
    s.attach_project(Level::Project, "ab12", &root, &shared)
        .expect("attaches");
    let rules: Vec<Rule> = ["in", "up", "abs", "linked", "sneaky", "fine", "mixed"]
        .iter()
        .map(|k| Rule::InsideProject(format!("paths.{k}")))
        .collect();
    s.restrict(Level::Project, rules).expect("restricts");
    let problems = s.reload(b).expect("reloads");
    assert_eq!(problems.len(), 5, "{problems:?}");
    let p = project("ab12");
    let snap = s.snapshot();
    // inside is kept (a folder that does not exist yet is resolved by name)
    assert_eq!(
        snap.get_in::<String>("paths.in", &p).expect("get"),
        "src/new/deeper"
    );
    assert_eq!(
        snap.get_in::<Vec<String>>("paths.fine", &p).expect("get"),
        ["src", "./src/a/../b"]
    );
    // the rest are skipped: `..`, an absolute path, a link out, `..` after a name, one bad item in a list
    for k in ["up", "abs", "linked", "sneaky"] {
        assert_eq!(
            snap.get_in::<String>(&format!("paths.{k}"), &p)
                .expect("get"),
            "",
            "{k}"
        );
    }
    assert!(
        snap.get_in::<Vec<String>>("paths.mixed", &p)
            .expect("get")
            .is_empty()
    );
    // `set` refuses the same, and writes an inside path
    assert_eq!(
        s.set_scoped(b, "paths.up", json!("../outside"), Level::Project, "ab12")
            .expect_err("outside")
            .kind(),
        villa::Kind::Refused
    );
    s.set_scoped(b, "paths.up", json!("src"), Level::Project, "ab12")
        .expect("inside");
    assert_eq!(
        s.snapshot().get_in::<String>("paths.up", &p).expect("get"),
        "src"
    );
}).unwrap();
}

#[test]
fn an_extension_cannot_set_a_file_level() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(b, &path, "editor.theme = \"dark\"\n");
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.reload(b).expect("reloads");
        for level in [
            Level::BuiltIn,
            Level::Setup,
            Level::User,
            Level::Machine,
            Level::Project,
            Level::ProjectLocal,
            Level::Override,
        ] {
            let e = s
                .set_by_extension(b, "vim-keys", "editor.theme", json!("night"), level, "x")
                .expect_err("a level that is not the extension's");
            assert_eq!(e.kind(), villa::Kind::Refused, "{level}");
        }
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");
        assert_eq!(
            s.provenance("editor.theme").expect("provenance").level,
            Level::User
        );
    })
    .unwrap();
}

#[test]
fn a_levels_own_reader_checks_the_file_before_it_is_read_or_edited() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(b, &path, "editor.theme = \"dark\"\n");
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.read_files_with(
            Level::User,
            Arc::new(|_b, p| {
                Err(villa::Error::refused(format!(
                    "{} is not safe",
                    p.display()
                )))
            }),
        );
        let problems = s.reload(b).expect("reloads");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("is not safe"), "{problems:?}");
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "light");
        let e = s
            .set(b, "editor.theme", json!("night"), Level::User)
            .expect_err("a file the reader refuses is not edited");
        assert_eq!(e.kind(), villa::Kind::Refused);
        assert_eq!(text(b, &path), "editor.theme = \"dark\"\n");
    })
    .unwrap();
}

/// A reader that says "not now" (a program is writing the file): the level stays, there is no problem, and a set is refused.
#[test]
fn a_file_that_cannot_be_given_now_leaves_its_level_as_it_was() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(b, &path, "editor.theme = \"dark\"\n");
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        assert_eq!(s.reload_all(b).expect("reloads").waits.len(), 0);
        put(b, &path, "");
        s.read_files_with(
            Level::User,
            Arc::new(|_b, _p| Err(villa::Error::unavailable("it is being written"))),
        );
        let r = s.reload_all(b).expect("reloads");
        assert_eq!(r.waits, vec![path.clone()]);
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");
        let e = s
            .set(b, "editor.theme", json!("night"), Level::User)
            .expect_err("a file that is being written is not edited");
        assert_eq!(e.kind(), villa::Kind::Unavailable);
        assert_eq!(text(b, &path), "");
    })
    .unwrap();
}

#[test]
fn clearing_a_projects_overrides_leaves_the_others() {
    saman::entry(|b| {
        let s = settings();
        s.set_override(b, "editor.theme", json!("p"), Some("p1"), "user")
            .expect("sets");
        s.set_override(b, "editor.theme", json!("g"), None, "user")
            .expect("sets");
        s.clear_overrides(Some("p1"));
        let snap = s.snapshot();
        assert_eq!(
            snap.value_in("editor.theme", &project("p1"))
                .expect("value"),
            json!("g")
        );
        s.clear_overrides(None);
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "light");
    })
    .unwrap();
}

#[test]
fn a_toml_text_is_one_json_object() {
    let got = skipan::parse_toml("a = 1\n[t]\nb = [\"x\"]\n[[l]]\nn = 2.5\n").expect("parses");
    assert_eq!(got, json!({"a": 1, "t": {"b": ["x"]}, "l": [{"n": 2.5}]}));
    assert!(skipan::parse_toml("a = ").is_err());
}

#[test]
fn a_key_no_definition_names_is_a_problem_unless_unknown_keys_are_skipped() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(b, &path, "editor.theme = \"dark\"\nother.thing = 3\n");
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        assert_eq!(s.reload(b).expect("reloads").len(), 1);
        let s = settings();
        s.attach(Level::User, &path).expect("attaches");
        s.skip_unknown_keys();
        assert_eq!(s.reload(b).expect("reloads"), Vec::<String>::new());
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");
    })
    .unwrap();
}

#[test]
fn a_seeded_value_stands_for_a_last_good_key_whose_entry_is_bad() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = user_file(&sb);
        put(b, &path, "editor.pins = \"not a table\"\n");
        let s = Settings::new();
        s.define_with(
            "editor.pins",
            Kind::Value,
            Value::Null,
            Options {
                on_error: OnError::LastGood,
                decoder: Some(Arc::new(|v| {
                    if v.is_object() || v.is_null() {
                        Ok(())
                    } else {
                        Err(villa::Error::invalid("a table"))
                    }
                })),
                ..Options::default()
            },
        )
        .expect("a null default is a setting that holds none");
        s.attach(Level::User, &path).expect("attaches");
        s.seed("editor.pins", json!({"a": 1}), Level::User, "")
            .expect("seeds");
        assert_eq!(s.reload(b).expect("reloads").len(), 1);
        assert_eq!(
            s.snapshot()
                .value_in("editor.pins", &Scope::default())
                .expect("value"),
            json!({"a": 1})
        );
    })
    .unwrap();
}

/// Catches: a fallback that nobody can tell from the value of the file. A file that does not parse, and a refused entry,
/// are named with their level for the keys and the projects that they touch only; a more specific value, a read of the
/// repaired file and a `set` that writes the entry again end it.
#[test]
fn a_value_that_a_file_can_contradict_names_the_file() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let file = sb.home().join("a/.drgnx/settings.toml");
        eitri::fs::create_dir_all(b, file.parent().expect("a folder")).expect("the folder is made");
        put(b, &file, "editor.tab-width = 4\n");
        let s = settings();
        s.attach_project(Level::Project, "pa", sb.home().join("a"), &file)
            .expect("attaches");
        s.reload(b).expect("reloads");
        let level = |key: &str, id: &str| {
            s.snapshot()
                .unread_in(key, &project(id))
                .map(|(l, why)| (l, why.contains("settings.toml")))
        };
        assert_eq!(level("editor.tab-width", "pa"), None);

        // the whole file: each key of this project, though its last value stays; no other project
        put(b, &file, "editor.tab-width = = 4\n");
        s.reload(b).expect("reloads");
        assert_eq!(
            level("editor.tab-width", "pa"),
            Some((Level::Project, true))
        );
        assert_eq!(level("editor.theme", "pa"), Some((Level::Project, true)));
        assert_eq!(level("editor.theme", "pb"), None);
        // a value of a more specific level is what holds, whatever the file says
        s.set_override(b, "editor.theme", json!("dark"), Some("pa"), "test")
            .expect("an override");
        assert_eq!(level("editor.theme", "pa"), None);

        // one entry: only its key
        put(b, &file, "editor.tab-width = \"wide\"\n");
        s.reload(b).expect("reloads");
        assert_eq!(
            level("editor.tab-width", "pa"),
            Some((Level::Project, true))
        );
        assert_eq!(level("editor.wrap", "pa"), None);
        // the entry written again by `set`, and a repair by hand after another break
        s.set_scoped(b, "editor.tab-width", json!(3), Level::Project, "pa")
            .expect("sets");
        assert_eq!(level("editor.tab-width", "pa"), None);
        put(b, &file, "= 1\n");
        s.reload(b).expect("reloads");
        assert_eq!(level("editor.wrap", "pa"), Some((Level::Project, true)));
        put(b, &file, "editor.tab-width = 3\n");
        s.reload(b).expect("reloads");
        assert_eq!(level("editor.wrap", "pa"), None);
    })
    .unwrap();
}

/// Catches: a set that commits to memory or moves the generation before its file write ends (the commit moved above
/// `eitri::replace_file`, or the generation raised on a failed set), or that tells the watchers of a set that failed.
#[test]
fn a_set_whose_write_fails_leaves_memory_and_the_generation_as_they_were() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let s = settings();
        s.attach(Level::User, sb.home().join("missing-dir/user.toml"))
            .expect("attaches");
        // an override in memory first, so that the generation is not the start value
        s.set_override(b, "editor.theme", json!("dark"), None, "test")
            .expect("an override is set in memory");
        let watcher = s.watch();
        let before = s.snapshot();
        assert!(
            s.set(b, "editor.tab-width", json!(9), Level::User).is_err(),
            "the folder of the file is not there"
        );
        let after = s.snapshot();
        assert_eq!(after.generation(), before.generation());
        assert!(Arc::ptr_eq(&before, &after), "memory changed");
        assert_eq!(s.get::<i64>("editor.tab-width").expect("get"), 8);
        assert_eq!(s.get::<String>("editor.theme").expect("get"), "dark");
        assert_eq!(
            saman::recv_timeout(b, &watcher, Duration::ZERO).map(|c| c.key),
            Err(RecvTimeoutError::Timeout)
        );
    })
    .unwrap();
}
