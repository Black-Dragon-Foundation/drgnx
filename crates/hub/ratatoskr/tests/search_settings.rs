//! The settings of one project that say what the search has of it (`search.rules`, `search.off`), from the files that the
//! user and the repository write: they hold for the first answer, and for the next one after a change.
//!
//! test-pattern: handshake (C): `settings/get` says when a new file is in force, and each question answers from the index
//! (`skuld::wait_until`, whose deadline only bounds a failure).

use crate::search_deny::{Asks, head, project, ready};
use crate::support::{FAILED_AFTER, Root};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The questions of [`Asks::shown_by`] that answer from the index and its lists. The others read a file that the question
/// names, or the files that git ignores: a rule about the index says nothing of them.
const OF_THE_INDEX: [&str; 6] = ["query", "exact", "symbols", "map", "usages", "files"];

const NONE: [&str; 0] = [];

/// The questions about the index of ROOT whose answer shows FILE, which defines NAME.
fn shown(asks: &mut Asks, root: &Path, file: &str, name: &str) -> Vec<String> {
    let mut by = asks.shown_by(root, file, name);
    by.retain(|q| OF_THE_INDEX.contains(&q.as_str()));
    by
}

/// The settings file of the repository at PROJ.
fn of_the_repository(proj: &Path) -> PathBuf {
    proj.join(".drgnx/settings.toml")
}

/// The user's settings file.
fn of_the_user(root: &Root) -> PathBuf {
    root.dir.path().join("h/c/settings.toml")
}

fn write(b: &saman::Blocking, file: &Path, text: &str) {
    eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
    eitri::replace_file(b, file, text.as_bytes()).unwrap();
}

/// Until the value of KEY for the project at PROJ is one that IS says. No question of the search is asked.
fn until_set(asks: &mut Asks, proj: &Path, key: &str, is: impl Fn(&Value) -> bool) {
    let what = format!("the new {key} is in force");
    skuld::wait_until(&what, FAILED_AFTER.as_secs(), || {
        let got = asks.call("settings/get", json!({"key": key, "project": proj}));
        is(&got["result"]["value"]).then_some(())
    });
}

fn in_force(asks: &mut Asks, proj: &Path, key: &str, value: &Value) {
    until_set(asks, proj, key, |is| is == value);
}

/// Until the lines of what is ignored in PROJ are LINES. A value of one file is as the file has it, so the other lists can be
/// missing.
fn ignored(asks: &mut Asks, proj: &Path, lines: &[&str]) {
    until_set(asks, proj, "search.rules", |is| {
        is["ignore"] == json!(lines)
    });
}

/// Pattern C. What the files say before the hub starts holds for its first answer, with no editor that sends anything: the
/// repository's file, and the user's for all projects.
#[test]
fn the_rules_of_the_files_hold_for_the_first_answer() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        write(
            b,
            &of_the_repository(&proj),
            "search.rules = { ignore = [\"den/burrow.rs\"] }\n",
        );
        write(
            b,
            &of_the_user(&root),
            "search.rules = { ignore = [\"den/nest.rs\"] }\n",
        );
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "heron_stay");
        for (file, name) in [
            ("den/burrow.rs", "quokka_dig"),
            ("den/nest.rs", "wombat_rest"),
        ] {
            assert_eq!(shown(&mut asks, &proj, file, name), NONE, "{file}");
        }
        assert_eq!(
            shown(&mut asks, &proj, "src/den_open.rs", "heron_stay"),
            OF_THE_INDEX
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A path that becomes ignored while its project is indexed is in no answer of the index after that. The commit
/// history still finds its lines by their words (docs/guide/search.md, "Asking about the history"). A repository's file
/// cannot take in again what the user ignores; the user's own file for the project can. A search that is turned off shows
/// nothing.
#[test]
fn a_change_of_the_rules_holds_for_the_next_answer() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let sha = head(b, &proj);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "quokka_dig");
        let burrow = |asks: &mut Asks| shown(asks, &proj, "den/burrow.rs", "quokka_dig");
        assert_eq!(burrow(&mut asks), OF_THE_INDEX);
        assert!(asks.line_in_history(&proj, &sha, "quokka_twice"));

        write(
            b,
            &of_the_user(&root),
            "search.rules = { ignore = [\"den/burrow.rs\"] }\n",
        );
        ignored(&mut asks, &proj, &["den/burrow.rs"]);
        assert_eq!(burrow(&mut asks), NONE);
        assert!(asks.line_in_history(&proj, &sha, "quokka_twice"));
        assert_eq!(
            shown(&mut asks, &proj, "den/nest.rs", "wombat_rest"),
            OF_THE_INDEX
        );

        write(
            b,
            &of_the_repository(&proj),
            "search.rules = { ignore = [\"!den/burrow.rs\"] }\n",
        );
        ignored(&mut asks, &proj, &["!den/burrow.rs", "den/burrow.rs"]);
        assert_eq!(burrow(&mut asks), NONE);

        // the user's own file for the project replaces both
        let set = |asks: &mut Asks, key: &str, value: Value| {
            let level = "project-local";
            let a = asks.call(
                "settings/set",
                json!({"key": key, "value": value, "level": level, "project": proj}),
            );
            assert!(a.get("error").is_none(), "{a}");
        };
        set(&mut asks, "search.rules", json!({"ignore": []}));
        asks.indexed(&proj, "quokka_dig");
        assert_eq!(burrow(&mut asks), OF_THE_INDEX);

        set(&mut asks, "search.off", json!(true));
        in_force(&mut asks, &proj, "search.off", &json!(true));
        let nest = shown(&mut asks, &proj, "den/nest.rs", "wombat_rest");
        // the names of the files are no part of the index: they come from git
        assert_eq!(nest, ["files"]);
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. A project whose own file says nothing that can be read about what the search may show has an error that names
/// the file, the key and the type. Another project answers, and a repair ends it. A wrong value of a setting that hides
/// nothing stops no search.
#[test]
fn a_wrong_value_stops_the_search_of_its_own_project_only() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let other = root.dir.path().join("h/other");
        eitri::fs::create_dir_all(b, &other).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "other"],
        ] {
            let done = holl::proc::Command::new("git")
                .arg("-C")
                .arg(&other)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(done.success(), "git {args:?}");
        }
        eitri::fs::write(b, other.join("a.rs"), "pub fn marten_climb() {}\n").unwrap();
        let file = of_the_repository(&proj);
        write(b, &file, "\nsearch.off = \"yes\"\n");
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        let symbols = |asks: &mut Asks| {
            let p = json!({"root": proj, "name": "quokka_dig"});
            asks.call("search/symbols", p)
        };
        let a = symbols(&mut asks);
        let said = a["error"]["message"].as_str().unwrap_or_default();
        for part in ["settings.toml:2", "search.off", "boolean"] {
            assert!(said.contains(part), "{part}: {a}");
        }
        asks.indexed(&other, "marten_climb");

        write(b, &file, "work.flake-proof-runs = \"many\"\n");
        asks.indexed(&proj, "quokka_dig");
        assert_eq!(
            shown(&mut asks, &proj, "den/burrow.rs", "quokka_dig"),
            OF_THE_INDEX
        );
        hub.end(b);
    })
    .unwrap();
}

/// Pattern C. The project opens again when its rules move, with no question asked, and only then: another setting ends
/// nothing.
#[cfg(feature = "test-hooks")]
#[test]
fn a_project_opens_again_only_when_its_own_rules_move() {
    saman::entry(|b| {
        let root = Root::new(b);
        let (proj, _wt) = project(b, &root);
        let (hub, c) = ready(b, &root);
        let mut asks = Asks::new(c);
        asks.indexed(&proj, "quokka_dig");
        let ended = |asks: &mut Asks| {
            asks.call("__test_projects_ended", json!({}))["result"]["ended"]
                .as_u64()
                .unwrap()
        };
        let before = ended(&mut asks);

        write(b, &of_the_user(&root), "search.fresh-ms = 77\n");
        in_force(&mut asks, &proj, "search.fresh-ms", &json!(77));
        assert_eq!(
            shown(&mut asks, &proj, "den/burrow.rs", "quokka_dig"),
            OF_THE_INDEX
        );
        assert_eq!(ended(&mut asks), before);

        write(
            b,
            &of_the_repository(&proj),
            "search.rules = { ignore = [\"den/burrow.rs\"] }\n",
        );
        skuld::wait_until("the project opens again", FAILED_AFTER.as_secs(), || {
            (ended(&mut asks) == before + 1).then_some(())
        });
        assert_eq!(shown(&mut asks, &proj, "den/burrow.rs", "quokka_dig"), NONE);
        assert_eq!(ended(&mut asks), before + 1);
        hub.end(b);
    })
    .unwrap();
}
