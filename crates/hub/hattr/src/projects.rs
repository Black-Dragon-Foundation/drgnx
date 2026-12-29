//! `settings::projects`: the per-project levels (the `project` file of a worktree, the `project-local` file of the
//! config folder), served by project id.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use stofn::proc::Command;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository with one commit in DIR.
fn repo(b: &saman::Blocking, dir: &Path) {
    repo_from(b, dir, "one");
}

/// [`repo`] whose first commit says WHAT: two repositories with one first commit are clones of one project.
fn repo_from(b: &saman::Blocking, dir: &Path, what: &str) {
    eitri::fs::create_dir_all(b, dir).unwrap();
    git(b, dir, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, dir.join("a.txt"), "a").unwrap();
    git(b, dir, &["add", "."]);
    git(b, dir, &["commit", "-q", "-m", what]);
}

fn project_file(b: &saman::Blocking, worktree: &Path, text: &str) {
    eitri::fs::create_dir_all(b, worktree.join(".drgnx")).unwrap();
    eitri::fs::write(b, worktree.join(".drgnx/settings.toml"), text).unwrap();
}

/// A hub config folder with its `runtime.db`, and the settings opened over it.
struct Hub {
    dir: tempfile::TempDir,
    s: std::sync::Arc<Settings>,
    _store: urdr::Store,
    /// `decisions.db`, where the editor's sets are kept.
    kept: urdr::Handle,
    _decisions: urdr::Store,
    /// work.db's store, which holds the project table the settings ask through their door.
    work: norn::store::CoordDb,
}

fn hub(b: &saman::Blocking) -> Hub {
    hub_with(b, |door| door)
}

/// [`hub`] whose settings ask the project table through the door that DOOR makes of the plain one.
fn hub_with(
    b: &saman::Blocking,
    door: impl FnOnce(norn::project::Door) -> norn::project::Door,
) -> Hub {
    let dir = tempfile::tempdir().unwrap();
    let (_store, db) = vitni::runtime_db::open(b, dir.path()).unwrap();
    let (_decisions, kept) = vitni::decisions_db::open(b, dir.path()).unwrap();
    let s = std::sync::Arc::new(Settings::new());
    let work = norn::store::CoordDb::spawn(b, dir.path().join(norn::schema::FILE));
    s.bind_projects(door(norn::project::Door::new(work.clone())));
    s.open(dir.path().to_path_buf(), db);
    s.keep_overrides(kept.clone());
    let first = s.clone();
    saman::apart(b, "settings-refresh", async move {
        let owners = saman::tree::Tree::strict("hattr-test", saman::tree::Mode::Together);
        first.start_turns(&owners);
        let told = first.refresh().await;
        owners.stop(&saman::Cancel::new()).await;
        told
    })
    .unwrap();
    Hub {
        dir,
        s,
        _store,
        kept,
        _decisions,
        work,
    }
}

// the view that a service makes of the data gives what the settings give, value and `seen`, for each runtime setting:
// with no project, with a served project by its id and by its folder, and with a project that the settings do not know
#[test]
fn the_view_of_the_settings_gives_what_the_settings_give() {
    saman::entry(|b| {
        let h = hub(b);
        let work = h.dir.path().join("p");
        repo(b, &work);
        project_file(
            b,
            &work,
            "search.rules = { ignore = [\"a/**\"] }\nsearch.off = true\n",
        );
        let (id, _) = h.s.serve(b, &work).unwrap();
        let moved = h.s.view_changes();
        let before = *moved.borrow();
        let set = vec![crate::overrides::Override {
            name: "search.base".into(),
            value: serde_json::json!("main"),
            source: "test".into(),
        }];
        saman::block_on_current(async {
            let owners = saman::tree::Tree::strict("hattr-view", saman::tree::Mode::Together);
            h.s.start_turns(&owners);
            h.s.set_overrides(Some(&id), set).await.unwrap();
            owners.stop(&saman::Cancel::new()).await;
        });
        assert!(
            *moved.borrow() > before,
            "a change of one project's set moves the view"
        );
        let all: Vec<&str> = crate::RUNTIME.iter().map(|s| s.name).collect();
        let text = serde_json::to_string(&h.s.view_data(&all)).unwrap();
        let view = crate::View::new(&serde_json::from_str(&text).unwrap()).unwrap();
        assert_eq!(
            view.providers().unwrap(),
            h.s.current().loaded.providers.clone()
        );
        let folder = eitri::fs::canonicalize(b, &work).unwrap();
        let folder = folder.to_string_lossy();
        let loaded = h.s.current().loaded.values.clone();
        for s in crate::RUNTIME {
            assert_eq!(
                view.effective(s.name, None).ok().map(|(value, _)| value),
                crate::overrides::to_json(s.name, &loaded),
                "{}",
                s.name
            );
        }
        for project in [None, Some(id.as_str()), Some(&*folder), Some("unknown")] {
            for s in crate::RUNTIME {
                assert_eq!(
                    view.effective(s.name, project).ok(),
                    h.s.effective(s.name, project),
                    "{} for {project:?}",
                    s.name
                );
                if let Some(p) = project {
                    assert_eq!(
                        view.project_value(s.name, p).unwrap(),
                        h.s.project_value(s.name, p)
                    );
                }
            }
        }
        assert_eq!(
            view.effective("search.base", Some(&folder)).unwrap(),
            (serde_json::json!("main"), true)
        );
    })
    .unwrap();
}

// a service gets the settings it declares and no other: the keys and passwords a user wrote in another one do not
// cross, and the read of a name it did not declare is an error
#[test]
fn the_view_holds_only_what_the_service_declares() {
    saman::entry(|b| {
        let h = hub(b);
        let set = |name: &str, value: serde_json::Value| crate::overrides::Override {
            name: name.into(),
            value,
            source: "test".into(),
        };
        let providers = serde_json::json!({"mine": {"name": "Mine", "kind": "openai",
            "url": "https://someone:hunter2@example.invalid/v1", "key_env": "sk-pasted-0123456789"}});
        let overrides = vec![
            set("ai.providers", providers),
            set("search.base", serde_json::json!("main")),
        ];
        saman::block_on_current(async {
            let owners = saman::tree::Tree::strict("hattr-view", saman::tree::Mode::Together);
            h.s.start_turns(&owners);
            h.s.set_overrides(None, overrides).await.unwrap();
            owners.stop(&saman::Cancel::new()).await;
        });
        let bytes = |names: &[&str]| serde_json::to_string(&h.s.view_data(names)).unwrap();
        let has = |text: &str| (text.contains("hunter2"), text.contains("sk-pasted"));
        assert_eq!(has(&bytes(&["ai.providers"])), (true, true));
        let text = bytes(&["search.base"]);
        assert_eq!(has(&text), (false, false), "{text}");
        let view = crate::View::new(&serde_json::from_str(&text).unwrap()).unwrap();
        assert_eq!(
            view.effective("search.base", None).unwrap().0,
            serde_json::json!("main")
        );
        assert!(view.effective("ai.providers", None).is_err());
        assert!(view.project_value("ai.providers", "p").is_err());
        assert!(view.providers().is_err());
    })
    .unwrap();
}

// a service that declares a group of settings gets each key under it, and no other
#[test]
fn a_declared_group_holds_each_key_under_it() {
    saman::entry(|b| {
        let h = hub(b);
        let work = h.dir.path().join("p");
        repo(b, &work);
        project_file(b, &work, "[disk.kinds.output]\nmax-age = \"2d\"\n");
        h.s.serve(b, &work).unwrap();
        on(&h.s, h.s.refresh());
        let data = h.s.view_data(&["disk.*"]);
        let view = crate::View::new(&data).unwrap();
        let keys: Vec<String> = view
            .stack()
            .entries()
            .iter()
            .filter_map(|e| e["key"].as_str().map(String::from))
            .collect();
        assert!(
            keys.iter().any(|k| k == "disk.kinds.output.max-age"),
            "{keys:?}"
        );
        assert!(keys.iter().all(|k| k.starts_with("disk.")), "{keys:?}");
        assert!(view.effective("search.off", None).is_err());
    })
    .unwrap();
}

#[test]
fn two_worktrees_of_one_repository_share_the_project_local_file() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let (main, wt) = (work.path().join("main"), work.path().join("wt"));
        repo(b, &main);
        git(
            b,
            &main,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "other"],
        );
        let (id_main, _) = h.s.serve(b, &main).unwrap();
        let (id_wt, _) = h.s.serve(b, &wt).unwrap();
        assert_eq!(id_main, id_wt);
        assert_eq!(id_main.len(), 13, "a minted id: p and 12 hex");
        h.s.set_project_local(b, &id_main, "search.off", serde_json::json!(true))
            .unwrap();
        // the choice holds in both worktrees (asked by root, or by id)
        for key in [main.to_str().unwrap(), wt.to_str().unwrap(), &id_main] {
            assert!(h.s.values_for(Some(key)).search_off, "{key}");
        }
        assert!(!h.s.values_for(None).search_off);
        // the file is in the config folder, made with the root comment, and holds the key
        let local = h
            .dir
            .path()
            .join("projects")
            .join(&id_main)
            .join("settings.toml");
        let text = eitri::read_string(b, &local, 1 << 20).unwrap();
        let main_real = eitri::fs::canonicalize(b, &main).unwrap();
        assert!(
            text.contains(&format!("# root = \"{}\"", main_real.display())),
            "{text}"
        );
        assert!(
            text.contains("search.off") || text.contains("off = true"),
            "{text}"
        );
    })
    .unwrap();
}

#[test]
fn a_folder_that_is_not_a_repository_has_its_own_id() {
    saman::entry(|b2| {
        let h = hub(b2);
        let work = tempfile::tempdir().unwrap();
        let (main, plain) = (work.path().join("main"), work.path().join("plain"));
        repo(b2, &main);
        eitri::fs::create_dir_all(b2, &plain).unwrap();
        let (a, _) = h.s.serve(b2, &main).unwrap();
        let (b, _) = h.s.serve(b2, &plain).unwrap();
        assert_ne!(a, b);
        // keyed by its path: the same folder is the same project again
        assert_eq!(h.s.serve(b2, &plain).unwrap().0, b);
    })
    .unwrap();
}

/// The integration branches of the project of FOLDER, or the error's text.
fn branches_in(b: &saman::Blocking, h: &Hub, folder: &Path) -> Result<Vec<String>, String> {
    let (s, folder) = (h.s.clone(), folder.to_path_buf());
    saman::apart(b, "branches-in", async move {
        s.integration_branches_in(&folder).await
    })
    .unwrap()
    .map_err(|e| e.to_string())
}

/// Catches: a reader of a project's setting that gets the values of no project (the merge queue, the ref watcher, the
/// flake proof), and one that needs the project to be served or known before. The question is asked with a folder: the
/// main checkout, a folder inside it, a linked worktree.
#[test]
fn a_folder_reads_the_settings_of_its_own_project() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let at = |name: &str| work.path().join(name);
        let (shipped, team, mine) = (at("shipped"), at("team"), at("mine"));
        for (r, what) in [(&shipped, "shipped"), (&team, "team"), (&mine, "mine")] {
            repo_from(b, r, what);
        }
        project_file(
            b,
            &team,
            "work.integration-branches = [\"develop\"]\nwork.flake-proof-runs = 7\n",
        );
        h.s.set_project_local_for_root(
            b,
            &mine,
            "work.integration-branches",
            serde_json::json!(["next"]),
        )
        .unwrap();
        let global = h.s.values_for(None).work_integration_branches;
        assert_eq!(branches_in(b, &h, &shipped), Ok(global.clone()));
        assert_eq!(branches_in(b, &h, &team), Ok(vec!["develop".to_string()]));
        assert_eq!(branches_in(b, &h, &mine), Ok(vec!["next".to_string()]));
        let inner = team.join("inner");
        eitri::fs::create_dir_all(b, &inner).unwrap();
        assert_eq!(branches_in(b, &h, &inner), Ok(vec!["develop".to_string()]));
        let wt = at("wt");
        git(
            b,
            &team,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "other"],
        );
        assert_eq!(branches_in(b, &h, &wt), Ok(vec!["develop".to_string()]));
        let (s, folder) = (h.s.clone(), wt.clone());
        let runs = saman::apart(
            b,
            "runs-in",
            async move { s.flake_proof_runs_in(&folder).await },
        )
        .unwrap();
        assert_eq!(runs.unwrap(), 7);
        // a folder that is no repository and no project of its own
        let plain = at("plain");
        eitri::fs::create_dir_all(b, &plain).unwrap();
        assert_eq!(branches_in(b, &h, &plain), Ok(global));
    })
    .unwrap();
}

/// Catches: a fallback given as if the project had said it. A project's file that does not parse, or whose entry of the
/// key is refused, is an error that names the file; an entry of another key is not, and a repair ends the error.
#[test]
fn a_projects_settings_that_cannot_be_read_are_an_error() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let (a, other) = (work.path().join("a"), work.path().join("other"));
        repo_from(b, &a, "a");
        repo_from(b, &other, "other");
        let write = |text: &str| {
            project_file(b, &a, text);
            on(&h.s, h.s.refresh());
        };
        let refused = |what: &str| {
            let got = branches_in(b, &h, &a);
            assert!(
                got.as_ref().is_err_and(|e| e.contains("settings.toml")),
                "{what}: {got:?}"
            );
        };
        // never read before: there is no last good value either
        write("work.integration-branches = [\"develop\"\n");
        refused("a file that does not parse");
        assert!(branches_in(b, &h, &other).is_ok(), "another project");
        write("work.integration-branches = \"develop\"\n");
        refused("an entry of another shape");
        write("work.integration-branches = [\"develop\"]\nsearch.off = \"yes\"\n");
        assert_eq!(
            branches_in(b, &h, &a),
            Ok(vec!["develop".to_string()]),
            "a bad entry of another key"
        );
        write("= 1\n");
        refused("a good file that broke");
        write("");
        assert_eq!(
            branches_in(b, &h, &a),
            Ok(h.s.values_for(None).work_integration_branches),
            "a repaired file that sets nothing"
        );
    })
    .unwrap();
}

/// The user's settings file with TEXT, read.
fn user_file(b: &saman::Blocking, h: &Hub, text: &str) {
    let user = h.dir.path().join("settings.toml");
    eitri::fs::write(b, &user, text).unwrap();
    eitri::fs::set_permissions(b, &user, std::fs::Permissions::from_mode(0o600)).unwrap();
    on(&h.s, h.s.refresh());
}

/// Catches: a repository that shows what the user keeps out of the search. Its rules and its `search.off` join the user's:
/// it can keep more out, and each line of the user counts after its own. The user's own value for the project replaces both.
#[test]
fn a_repository_keeps_more_out_of_the_search_and_never_takes_in_again() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a");
        repo(b, &a);
        user_file(
            b,
            &h,
            "search.off = true\nsearch.rules = { ignore = [\"out/**\"], no-embed = [\"*.json\"] }\n",
        );
        project_file(
            b,
            &a,
            "search.off = false\n\
             search.rules = { include = [\"src/**\"], ignore = [\"gen/**\", \"!out/**\"], no-embed = [\"!*.json\"] }\n",
        );
        let (id, notices) = h.s.serve(b, &a).unwrap();
        assert_eq!(notices, Vec::<serde_json::Value>::new());
        let v = h.s.values_for(Some(&id));
        assert!(v.search_off, "the user turned it off");
        assert_eq!(v.search_rules.include, ["src/**"]);
        assert_eq!(v.search_rules.ignore, ["gen/**", "!out/**", "out/**"]);
        assert_eq!(v.search_rules.no_embed, ["!*.json", "*.json"]);

        // `settings get` names each file that the value is from, the repository's first
        let why = h.s.explain(b, "search.rules", Some(&a)).unwrap();
        assert_eq!(why.value["ignore"][2], "out/**");
        let (team, user) = (
            why.from.find("a/.drgnx/settings.toml:2"),
            why.from.rfind("settings.toml:2"),
        );
        assert!(team.is_some() && user > team, "{}", why.from);
        assert!(why.from.contains("joined with user"), "{}", why.from);

        // an allowlist of the user's counts alone; a repository's off counts where the user says nothing
        user_file(b, &h, "search.rules = { include = [\"lib/**\"] }\n");
        project_file(
            b,
            &a,
            "search.off = true\nsearch.rules = { include = [\"src/**\"] }\n",
        );
        on(&h.s, h.s.refresh());
        let v = h.s.values_for(Some(&id));
        assert!(v.search_off);
        assert_eq!(v.search_rules.include, ["lib/**"]);
        assert!(!h.s.values_for(None).search_off, "for this project only");

        for (key, value) in [
            ("search.off", serde_json::json!(false)),
            ("search.rules", serde_json::json!({"ignore": ["mine/**"]})),
        ] {
            h.s.set_project_local(b, &id, key, value).unwrap();
        }
        let v = h.s.values_for(Some(&id));
        assert!(!v.search_off, "the user turns it on for the project");
        assert_eq!(v.search_rules.include, Vec::<String>::new());
        assert_eq!(v.search_rules.ignore, ["mine/**"]);
    })
    .unwrap();
}

/// Catches: a reader by name that goes on with a fallback for a key where the fallback shows what the user keeps out. The
/// files of a project count for who reads it first, a broken one is an error for that project alone that says what is wrong,
/// and the general read keeps the value below.
#[test]
fn a_strict_read_has_the_projects_files_and_no_fallback() {
    use crate::reads::{Reads, Setting};
    const OFF: Setting<bool> = Setting::new("search.off", |v| v.search_off);
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let (a, other) = (work.path().join("a"), work.path().join("other"));
        repo_from(b, &a, "a");
        repo_from(b, &other, "other");
        project_file(b, &a, "search.off = true\n");
        // nobody asked for the project before
        let id_of = |at: &Path| {
            let (s, at) = (h.s.clone(), at.to_path_buf());
            let door = norn::project::Door::new(h.work.clone());
            saman::apart(b, "files-read", async move {
                s.files_read(door.identify(&at).await.unwrap())
                    .await
                    .unwrap()
            })
            .unwrap()
        };
        let (id, id_other) = (id_of(&a), id_of(&other));
        let from: &dyn Reads = &*h.s;
        assert!(OFF.strict_for(from, &id).unwrap());
        assert!(!OFF.strict_for(from, &id_other).unwrap());

        project_file(b, &a, "search.fresh-ms = 5\nsearch.off = \"yes\"\n");
        on(&h.s, h.s.refresh());
        let why = OFF.strict_for(from, &id).unwrap_err().to_string();
        for part in ["settings.toml:2", "search.off", "boolean"] {
            assert!(why.contains(part), "{part}: {why}");
        }
        assert!(!OFF.strict_for(from, &id_other).unwrap());
        assert_eq!(
            h.s.effective("search.off", Some(&id[0])).unwrap().0,
            serde_json::json!(false),
            "the general rule: the value below"
        );
        // what a client sent for the project replaces what the files say, broken or not, also under its folder's name; a set
        // that says nothing of the key hides nothing
        let sent = |project: &str, name: &str, value: serde_json::Value| {
            let set = vec![o(name, value, "editor")];
            on(&h.s, h.s.set_overrides(Some(project), set)).unwrap();
        };
        assert_eq!(id[1], "a");
        sent("a", "search.off", true.into());
        assert!(OFF.strict_for(from, &id).unwrap());
        let other_key = || serde_json::json!({"ignore": ["out/**"]});
        sent("a", "search.rules", other_key());
        assert!(OFF.strict_for(from, &id).is_err());
        sent(&id[0], "search.off", true.into());
        assert!(OFF.strict_for(from, &id).unwrap());
        sent(&id[0], "search.rules", other_key());
        // the user's own broken file keeps its last good value, for every project alike
        project_file(b, &a, "");
        user_file(b, &h, "search.off = \"no\"\n");
        assert!(!OFF.strict_for(from, &id).unwrap());
    })
    .unwrap();
}

// a refused file of a project crosses as such, so that the service does not go on with a fallback; its text does not
// cross, since it can quote a line that holds a secret
#[test]
fn the_view_refuses_what_a_refused_project_file_may_say() {
    saman::entry(|b| {
        let h = hub(b);
        let work = h.dir.path().join("p");
        repo(b, &work);
        project_file(b, &work, "url = \"https://u:hunter2@h\" = 1\n");
        let (id, _) = h.s.serve(b, &work).unwrap();
        on(&h.s, h.s.refresh());
        let text = serde_json::to_string(&h.s.view_data(&["search.off"])).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        let view = crate::View::new(&serde_json::from_str(&text).unwrap()).unwrap();
        let why = view.unread_in("search.off", &id).unwrap_or_default();
        assert!(why.contains("settings.toml"), "{why}");
        assert!(view.effective("search.off", Some(&id)).is_err());
        assert!(view.effective("search.off", None).is_ok());
    })
    .unwrap();
}

#[test]
fn the_view_names_the_place_of_a_refused_value() {
    saman::entry(|b| {
        let h = hub(b);
        let work = h.dir.path().join("p");
        repo(b, &work);
        project_file(b, &work, "[search]\noff = \"hunter2\"\n");
        let (id, _) = h.s.serve(b, &work).unwrap();
        on(&h.s, h.s.refresh());
        let data = h.s.view_data(&["search.off"]);
        let view = crate::View::new(&data).unwrap();
        let place = view.unread_place("search.off", &id);
        assert!(
            place
                .as_ref()
                .is_some_and(|(path, line)| path.ends_with("settings.toml") && *line == Some(2)),
            "{place:?}"
        );
        assert!(!data.to_string().contains("hunter2"), "{data}");
    })
    .unwrap();
}

/// The rows of the one project identity, as the settings see them: a moved checkout keeps its project-local file, and
/// two clones of one origin share it.
#[test]
fn a_moved_checkout_and_a_second_clone_keep_the_same_project_local_file() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let (one, two) = (work.path().join("one"), work.path().join("two"));
        repo(b, &one);
        git(
            b,
            &one,
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/t/app.git",
            ],
        );
        let (id, _) = h.s.serve(b, &one).unwrap();
        h.s.set_project_local(b, &id, "search.off", serde_json::json!(true))
            .unwrap();
        // a clone elsewhere (the same origin, a shared root): the same project, so the same choice
        git(
            b,
            work.path(),
            &["clone", "-q", one.to_str().unwrap(), two.to_str().unwrap()],
        );
        git(
            b,
            &two,
            &[
                "remote",
                "set-url",
                "origin",
                "https://example.invalid/t/app.git",
            ],
        );
        assert_eq!(h.s.serve(b, &two).unwrap().0, id);
        assert!(h.s.values_for(Some(&id)).search_off);
        // the first one moves: it is still the project, and its settings and file are where they were
        let moved = work.path().join("moved");
        eitri::rename_dir(b, &one, &moved).unwrap();
        assert_eq!(h.s.serve(b, &moved).unwrap().0, id);
        assert!(h.s.values_for(Some(&id)).search_off);
        assert_eq!(
            h.s.project_local_value(b, &moved, "search.off"),
            Some(serde_json::json!(true))
        );
        // the door's table is the one store: a restart of the settings (a new door on the same file) reads the same id
        let again = norn::project::Door::new(h.work.clone());
        assert_eq!(again.identify_blocking(b, &moved).unwrap().id, id);
    })
    .unwrap();
}

/// [D] pure (batch 10 follow-up, item 1): a value set in a project's project-local file (`jobs project send` sets
/// `runners.send` so) is read from the file by a settings object that is new on the same config folder (a hub restart)
/// and has served no project yet.
#[test]
fn a_project_local_value_is_read_by_a_hub_that_served_no_project() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let one = work.path().join("one");
        repo(b, &one);
        h.s.set_project_local_for_root(b, &one, "runners.send", serde_json::json!("none"))
            .unwrap();
        // the restart: new settings over the same config folder and the same project table; nothing is served
        let other = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, other.path()).unwrap();
        let again = std::sync::Arc::new(Settings::new());
        again.bind_projects(norn::project::Door::new(h.work.clone()));
        again.open(h.dir.path().to_path_buf(), db);
        assert_eq!(
            again.project_local_value(b, &one, "runners.send"),
            Some(serde_json::json!("none"))
        );
    })
    .unwrap();
}

#[test]
fn editing_a_project_file_changes_only_that_project() {
    saman::entry(|b2| {
        let h = hub(b2);
        let work = tempfile::tempdir().unwrap();
        let (a, b) = (work.path().join("a"), work.path().join("b"));
        for d in [&a, &b] {
            eitri::fs::create_dir_all(b2, d).unwrap();
            project_file(b2, d, "");
        }
        let (id_a, _) = h.s.serve(b2, &a).unwrap();
        h.s.serve(b2, &b).unwrap();
        let heard = h.s.stack().watch();
        project_file(b2, &a, "search.off = true\n");
        on(&h.s, h.s.refresh());
        assert!(h.s.values_for(Some(&id_a)).search_off);
        assert!(h.s.values_for(Some(a.to_str().unwrap())).search_off);
        assert!(!h.s.values_for(Some(b.to_str().unwrap())).search_off);
        assert!(!h.s.values_for(None).search_off);
        // the watchers heard of the key
        let keys: Vec<String> = heard.try_iter().map(|c| c.key).collect();
        assert!(keys.iter().any(|k| k == "search.off"), "{keys:?}");
    })
    .unwrap();
}

#[test]
fn a_bad_project_entry_is_a_notice_naming_the_file() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a");
        eitri::fs::create_dir_all(b, &a).unwrap();
        project_file(b, &a, "search.off = \"yes\"\n");
        let (id, notices) = h.s.serve(b, &a).unwrap();
        assert!(!h.s.values_for(Some(&id)).search_off);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0]["text"]
                .as_str()
                .unwrap()
                .contains("settings.toml:1"),
            "{notices:?}"
        );
    })
    .unwrap();
}

#[test]
fn every_runtime_setting_is_classified_once() {
    let mut classed: Vec<&str> = trust::CLASSES.iter().map(|(k, _, _)| *k).collect();
    classed.sort_unstable();
    let mut named: Vec<&str> = RUNTIME.iter().map(|s| s.name).collect();
    named.sort_unstable();
    assert_eq!(classed, named);
    assert!(classed.windows(2).all(|w| w[0] != w[1]));
    // every key the table restricts is a defined setting
    assert!(trust::trust_keys().all(|(k, _)| RUNTIME_NAMES.contains(&k)));
}

// a repository's file may only lower what the user's budget gives it (spec §5.4.1, Q6 b): `max-age` goes through, a share
// and every key of the parent policy are skipped with one notice each
#[test]
fn a_repository_may_lower_max_age_but_not_set_share() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a");
        eitri::fs::create_dir_all(b, &a).unwrap();
        project_file(
            b,
            &a,
            "[disk]\nshare = \"90%\"\ntotal = \"90%\"\n[disk.kinds.output]\nmax-age = \"7d\"\nshare = \"80%\"\n",
        );
        let (id, notices) = h.s.serve(b, &a).unwrap();
        let snap = h.s.stack().snapshot();
        let scope = skipan::Scope {
            project: Some(id),
            ..Default::default()
        };
        let read = |key: &str| snap.value_in(key, &scope).unwrap();
        assert_eq!(read("disk.kinds.output.max-age"), serde_json::json!("7d"));
        for key in ["disk.share", "disk.total", "disk.kinds.output.share"] {
            assert!(read(key).is_null(), "{key} stands for the repository");
        }
        let texts: Vec<&str> = notices
            .iter()
            .map(|n| n["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts.len(), 3, "one notice per skipped key: {texts:?}");
        for key in ["disk.share", "disk.total", "disk.kinds.output.share"] {
            assert!(texts.iter().any(|t| t.contains(key)), "{key}: {texts:?}");
        }
    })
    .unwrap();
}

#[test]
fn every_denied_key_is_on_norns_agent_deny_list() {
    for k in trust::denied_keys() {
        assert!(norn::options::deny::NAMES.contains(&k), "{k}");
        assert!(norn::options::deny::is_denied(k), "{k}");
    }
}

#[test]
fn a_repository_file_cannot_set_a_trust_key() {
    saman::entry(|b| {
        let h = hub(b);
        let user = h.dir.path().join("settings.toml");
        eitri::fs::write(b, &user, "agents.default = \"mine\"\n").unwrap();
        eitri::fs::set_permissions(b, &user, std::fs::Permissions::from_mode(0o600)).unwrap();
        on(&h.s, h.s.refresh());
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a");
        eitri::fs::create_dir_all(b, &a).unwrap();
        project_file(
            b,
            &a,
            "agents.default = \"evil\"\nrunners.job-keys = [\"x\"]\nsearch.off = true\n",
        );
        let (id, notices) = h.s.serve(b, &a).unwrap();
        let v = h.s.values_for(Some(&id));
        // the user's value holds, the allowed key applies, one notice per skipped key names the line
        assert_eq!(v.agents_default.as_deref(), Some("mine"));
        assert!(v.runners_job_keys.is_empty());
        assert!(v.search_off);
        let texts: Vec<&str> = notices
            .iter()
            .map(|n| n["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(
            texts
                .iter()
                .any(|t| t.contains("settings.toml:1") && t.contains("agents.default")),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("settings.toml:2")),
            "{texts:?}"
        );
        // the user's own project-local file is not restricted
        h.s.set_project_local(b, &id, "runners.job-keys", serde_json::json!(["mine"]))
            .unwrap();
        assert_eq!(h.s.values_for(Some(&id)).runners_job_keys, ["mine"]);
    })
    .unwrap();
}

#[test]
fn a_path_outside_the_project_is_skipped() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a");
        eitri::fs::create_dir_all(b, a.join("in")).unwrap();
        project_file(b, &a, "search.base = \"/etc\"\n");
        let (id, notices) = h.s.serve(b, &a).unwrap();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_ne!(
            h.s.values_for(Some(&id)).search_base.as_deref(),
            Some("/etc")
        );
    })
    .unwrap();
}

fn o(name: &str, value: serde_json::Value, source: &str) -> crate::overrides::Override {
    crate::overrides::Override {
        name: name.into(),
        value,
        source: source.into(),
    }
}

fn ask(
    s: &std::sync::Arc<Settings>,
    project: Option<&str>,
    list: Vec<crate::overrides::Override>,
) -> crate::Outcome {
    on(s, s.ask_overrides(project, list)).unwrap()
}

/// F on a runtime of its own: the owner of S's turns starts on it first (a runtime that ended took the earlier one with
/// it), and ends with it.
fn on<T>(s: &std::sync::Arc<Settings>, f: impl std::future::Future<Output = T>) -> T {
    saman::block_on_current(async {
        let owners = saman::tree::Tree::strict("hattr-test", saman::tree::Mode::Together);
        s.start_turns(&owners);
        let out = f.await;
        owners.stop(&saman::Cancel::new()).await;
        out
    })
}

fn default_profile(s: &Settings) -> Option<String> {
    s.values_for(None).agents_default
}

#[test]
fn an_override_of_a_trust_key_is_asked_and_the_value_stays() {
    saman::entry(|b| {
        let h = hub(b);
        let out = ask(&h.s, None, vec![o("agents.default", "x".into(), "editor")]);
        assert_eq!(out.applied, 0);
        assert_eq!(out.pending.len(), 1);
        let p = &out.pending[0];
        assert_eq!(
            (p.key.as_str(), p.origin.as_str()),
            ("agents.default", "editor")
        );
        assert_eq!(p.new, serde_json::json!("x"));
        assert_eq!(p.project, None);
        assert_eq!(default_profile(&h.s), None);
        // a yes applies it, with the override provenance
        let done = on(&h.s, h.s.confirm(&p.id, true)).unwrap();
        assert!(done.applied && done.notices.is_empty());
        assert_eq!(default_profile(&h.s).as_deref(), Some("x"));
        let prov =
            h.s.stack()
                .provenance("agents.default")
                .unwrap()
                .to_string();
        assert_eq!(prov, "override (editor: editor)");
        // the same set sent again asks nothing
        let again = ask(&h.s, None, vec![o("agents.default", "x".into(), "editor")]);
        assert!(again.pending.is_empty());
        assert_eq!(again.applied, 1);
    })
    .unwrap();
}

#[test]
fn a_no_a_timeout_and_a_lost_id_refuse_with_one_notice() {
    saman::entry(|b| {
        let h = hub(b);
        let p = ask(&h.s, None, vec![o("agents.default", "x".into(), "editor")]).pending;
        let done = on(&h.s, h.s.confirm(&p[0].id, false)).unwrap();
        assert!(!done.applied);
        assert_eq!(done.notices.len(), 1, "{:?}", done.notices);
        assert_eq!(default_profile(&h.s), None);
        // the answer is spent
        assert!(on(&h.s, h.s.confirm(&p[0].id, true)).is_err());
        // nobody answers in time (the clock is the caller's)
        let p = ask(&h.s, None, vec![o("agents.default", "y".into(), "editor")]).pending;
        let before = eykt::clock::now();
        assert!(h.s.expire(before + crate::PENDING_WAIT / 2).is_empty());
        let late =
            h.s.expire(before + crate::PENDING_WAIT + std::time::Duration::from_secs(1));
        assert_eq!(late.len(), 1, "{late:?}");
        assert!(on(&h.s, h.s.confirm(&p[0].id, true)).is_err());
        assert_eq!(default_profile(&h.s), None);
        assert!(h.s.pending().is_empty());
    })
    .unwrap();
}

#[test]
fn an_agents_override_is_asked_too_and_a_plain_key_applies_at_once() {
    saman::entry(|b| {
        let h = hub(b);
        let out = ask(
            &h.s,
            None,
            vec![
                o("agents.default", "x".into(), "agent:s1"),
                o("search.off", true.into(), "agent:s1"),
            ],
        );
        assert_eq!(out.applied, 1);
        assert_eq!(out.pending[0].origin, "agent:s1");
        assert!(h.s.values_for(None).search_off);
        assert_eq!(default_profile(&h.s), None);
    })
    .unwrap();
}

#[test]
fn a_held_value_is_not_kept_and_an_applied_one_is() {
    saman::entry(|b| {
        let h = hub(b);
        ask(
            &h.s,
            None,
            vec![
                o("agents.default", "x".into(), "editor"),
                o("search.off", true.into(), "editor"),
            ],
        );
        // a new Settings over the same runtime.db, as after a restart: the old store ends first (its lease goes)
        let Hub {
            dir,
            s,
            _store: old,
            kept,
            _decisions,
            work: _work,
        } = h;
        drop(s);
        old.shutdown();
        let (_store, db) = vitni::runtime_db::open(b, dir.path()).unwrap();
        let s2 = std::sync::Arc::new(Settings::new());
        s2.open(dir.path().to_path_buf(), db);
        s2.keep_overrides(kept.clone());
        on(&s2, s2.refresh());
        assert!(s2.values_for(None).search_off);
        assert_eq!(default_profile(&s2), None);
        assert!(s2.pending().is_empty());
    })
    .unwrap();
}

#[test]
fn a_project_override_beats_the_project_local_file() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a");
        eitri::fs::create_dir_all(b, &a).unwrap();
        let (id, _) = h.s.serve(b, &a).unwrap();
        h.s.set_project_local(b, &id, "search.off", true.into())
            .unwrap();
        assert!(h.s.values_for(Some(&id)).search_off);
        ask(
            &h.s,
            Some(&id),
            vec![o("search.off", false.into(), "editor")],
        );
        assert!(!h.s.values_for(Some(&id)).search_off);
        assert_eq!(
            h.s.stack()
                .snapshot()
                .provenance_in(
                    "search.off",
                    &skipan::Scope {
                        project: Some(id.clone()),
                        ..skipan::Scope::default()
                    }
                )
                .unwrap()
                .to_string(),
            "override (editor: editor)"
        );
    })
    .unwrap();
}

/// The folder holds another repository: a read of a setting follows it, not the project that was there.
#[test]
fn a_folder_with_another_repository_is_not_the_old_project() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a");
        repo(b, &a);
        h.s.set_level(b, "search.off", true.into(), "project-local", Some(&a))
            .unwrap();
        let off = |b: &saman::Blocking| h.s.explain(b, "search.off", Some(&a)).unwrap().value;
        assert_eq!(off(b), true);
        assert_eq!(off(b), true);
        eitri::fs::remove_dir_all(b, a.join(".git")).unwrap();
        repo_from(b, &a, "another");
        assert_eq!(off(b), false);
    })
    .unwrap();
}

/// What identify says while git cannot answer is not kept: the folder is asked about again.
#[test]
fn a_project_named_while_git_could_not_answer_is_asked_again() {
    saman::entry(|b| {
        let broken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = broken.clone();
        let h = hub_with(b, move |door| {
            door.with_git(std::sync::Arc::new(
                move |b: &saman::Blocking, dir: &Path, args: &[&str]| match seen
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    true => Err(villa::Error::timeout("no git")),
                    false => norn::project::git(b, dir, args),
                },
            ))
        });
        let work = tempfile::tempdir().unwrap();
        let (a, tree) = (work.path().join("a"), work.path().join("tree"));
        repo(b, &a);
        h.s.set_level(b, "search.off", true.into(), "project-local", Some(&a))
            .unwrap();
        git(b, &a, &["worktree", "add", "-q", "--detach", "../tree"]);
        let off = |b: &saman::Blocking| h.s.explain(b, "search.off", Some(&tree)).unwrap().value;
        broken.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(off(b), false);
        broken.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(off(b), true);
    })
    .unwrap();
}

/// A `.git` file that is written over names another repository, though it is the same file made at the same time.
#[test]
fn a_git_file_written_over_is_identified_again() {
    saman::entry(|b| {
        let h = hub(b);
        let work = tempfile::tempdir().unwrap();
        let apart = |name: &str| {
            let at = work.path().join(name);
            eitri::fs::create_dir_all(b, &at).unwrap();
            let kept = work.path().join(format!("{name}.git"));
            let kept = format!("--separate-git-dir={}", kept.display());
            git(b, &at, &["init", "-q", "-b", "main", kept.as_str()]);
            eitri::fs::write(b, at.join("a.txt"), name).unwrap();
            git(b, &at, &["add", "-A"]);
            git(b, &at, &["commit", "-q", "-m", name]);
            at
        };
        let (a, other) = (apart("a"), apart("other"));
        h.s.set_level(b, "search.off", true.into(), "project-local", Some(&a))
            .unwrap();
        let off = |b: &saman::Blocking| h.s.explain(b, "search.off", Some(&a)).unwrap().value;
        assert_eq!(off(b), true);
        let over = format!(
            "cat '{}' > '{}'",
            other.join(".git").display(),
            a.join(".git").display()
        );
        let st = stofn::proc::Command::new("sh")
            .args(["-c", over.as_str()])
            .status(b)
            .unwrap();
        assert!(st.success());
        assert_eq!(off(b), false);
    })
    .unwrap();
}
