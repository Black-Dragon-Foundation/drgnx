//! The chrome's overrides (`drgnx::chrome`): the user's `<config>/chrome/<part>.luau` replaces the shipped part of the
//! same name; a broken file changes nothing but says why once; `chrome.reset` puts a file aside, never deletes it;
//! `--default-chrome` reads no file.
//! test-pattern: a real engine and real files in the sandbox's HOME; the watch is the real one, and a test waits for its
//! fd (no sleep, no wall-clock bound); the part under test is `notices`, whose document reads no model.

use std::os::fd::BorrowedFd;
use std::path::PathBuf;
use std::sync::Arc;

use drgnx::chrome::{ChromeDocs, Mode};
use drgnx::models::notices::Rows;
use kvardi::Lp;
use mynd::{Args, BlockId, Documents, LpRect, Placement, Role};
use tafl::Engine;
use tidindi::Notices;

struct Env {
    _sb: raun::Sandbox,
    e: Engine,
    rows: Rows,
    dir: PathBuf,
}

fn env() -> Env {
    let sb = raun::Sandbox::new();
    let pool = Arc::new(saman::Executor::new(1).expect("the work pool"));
    let mut e = Engine::new(pool, Arc::new(sb.clock().clone()));
    let rows = Rows::new(&mut e);
    let dir = sb.home().join("config").join("chrome");
    Env {
        _sb: sb,
        e,
        rows,
        dir,
    }
}

/// The part's override: a `notices` document that shows WORD.
fn part(word: &str) -> String {
    format!(
        "local ui = require \"drgnx.ui\"\nui.doc(\"notices\", function(ui, toasts) ui.label(\"{word}\") end)\n"
    )
}

/// A part that does not load.
const BROKEN: &str =
    "local ui = require \"drgnx.ui\"\nui.doc(\"notices\", function(ui, toasts) ui.label(\n";

fn write(b: &saman::Blocking, env: &Env, name: &str, text: &str) {
    eitri::fs::create_dir_all(b, &env.dir).unwrap();
    eitri::replace_file(b, &env.dir.join(name), text.as_bytes()).expect("the override's file");
}

/// What a new window's `notices` document shows now.
fn shown(env: &mut Env, docs: &mut ChromeDocs) -> String {
    let at = Placement {
        window: 1,
        rect: LpRect::new(Lp(0.0), Lp(0.0), Lp(400.0), Lp(300.0)),
    };
    let args = Args::new().with_list(env.rows.toasts);
    let d = docs.documents();
    let i = d
        .open(&mut env.e, "notices", args, at)
        .expect("open the notices");
    let root = d.root(i).expect("the root");
    let text = d.text(&mut env.e, root);
    d.close(&mut env.e, i);
    text
}

/// The blocks under B that have a role, with their names.
fn roles(d: &Documents, e: &mut Engine, b: BlockId, out: &mut Vec<(Role, String)>) {
    if let Some(r) = d.role_and_name(e, b) {
        out.push(r);
    }
    for k in d.children(b) {
        roles(d, e, k, out);
    }
}

/// The notices document is a polite live region: a status block named `Notices` holds the toasts, so a screen reader says
/// a new one without taking the focus (an alert would interrupt).
#[test]
fn notices_are_a_polite_live_region() {
    saman::entry(|b| {
        let mut env = env();
        let mut docs =
            ChromeDocs::new(b, &mut env.e, Mode::Shipped, Arc::new(Notices::new())).unwrap();
        let at = Placement {
            window: 1,
            rect: LpRect::new(Lp(0.0), Lp(0.0), Lp(400.0), Lp(300.0)),
        };
        let args = Args::new().with_list(env.rows.toasts);
        let d = docs.documents();
        let i = d
            .open(&mut env.e, "notices", args, at)
            .expect("open the notices");
        let root = d.root(i).expect("the root");
        let mut found = Vec::new();
        roles(d, &mut env.e, root, &mut found);
        assert!(
            found.contains(&(Role::Status, "Notices".to_string())),
            "no polite live region named Notices: {found:?}"
        );
        assert!(
            !found.iter().any(|(r, _)| *r == Role::Alert),
            "a toast interrupts: {found:?}"
        );
    })
    .unwrap();
}

/// Wait until FD (the watch's wake socket, non-blocking) is readable: a blocking read of one byte on a clone, the socket
/// put back to non-blocking after.
fn wait_readable(fd: BorrowedFd<'_>) {
    use std::io::Read;
    let mut s = std::os::unix::net::UnixStream::from(fd.try_clone_to_owned().expect("the fd"));
    s.set_nonblocking(false).expect("blocking");
    // a watch that never says fails the test in seconds
    s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .expect("the bound");
    let mut one = [0u8; 1];
    s.read_exact(&mut one)
        .expect("the watch said nothing in 10 s");
    s.set_nonblocking(true).expect("non-blocking again");
}

/// Read the watch and reload each time it says something, until DONE holds (one wait is bound to 10 s, and a watch that
/// never shows the edit fails the test). True when a part loaded on the way.
fn reload_until(
    b: &saman::Blocking,
    env: &mut Env,
    docs: &mut ChromeDocs,
    done: impl Fn(&ChromeDocs) -> bool,
) -> bool {
    let mut loaded = false;
    for _ in 0..8 {
        wait_readable(docs.watch_fd().expect("the watch"));
        loaded |= docs.reload(b, &mut env.e);
        if done(docs) {
            return loaded;
        }
    }
    panic!("the watch never showed the edit");
}

/// The text of the shipped `notices` document with no toast.
fn shipped(b: &saman::Blocking, env: &mut Env) -> String {
    let mut docs = ChromeDocs::new(b, &mut env.e, Mode::Shipped, Arc::new(Notices::new())).unwrap();
    shown(env, &mut docs)
}

/// The notices the chrome said about parts that did not load.
fn load_notices(n: &Notices) -> Vec<(String, u32, bool)> {
    n.window(0, 50)
        .entries
        .into_iter()
        .filter(|e| e.notice.source == "chrome")
        .map(|e| (e.notice.text, e.count, e.notice.clear))
        .collect()
}

#[test]
fn a_broken_override_keeps_the_last_good_chrome() {
    saman::entry(|b| {
        let mut env = env();
        let base = shipped(b, &mut env);
        write(b, &env, "notices.luau", &part("mine-1"));
        let notices = Arc::new(Notices::new());
        let mut docs = ChromeDocs::new(
            b,
            &mut env.e,
            Mode::Overrides(env.dir.clone()),
            notices.clone(),
        )
        .unwrap();
        assert_eq!(shown(&mut env, &mut docs), "mine-1");
        assert_eq!(docs.overridden(), vec!["notices".to_string()]);
        // a broken edit: the good part stays, and one notice says why, with the Luau error
        write(b, &env, "notices.luau", BROKEN);
        // a file replaced by a rename says more than once: the watch is read until the broken file's load shows
        let loaded = reload_until(b, &mut env, &mut docs, |d| !d.errors().is_empty());
        assert!(!loaded, "a broken part counted as loaded");
        assert_eq!(shown(&mut env, &mut docs), "mine-1");
        assert!(
            docs.errors()
                .iter()
                .any(|(p, _)| p.ends_with("notices.luau")),
            "no error beside its part: {:?}",
            docs.errors()
        );
        let said = load_notices(&notices);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].0.contains("last good"), "{said:?}");
        assert!(!said[0].2);
        // a good edit applies at once and takes the notice away
        write(b, &env, "notices.luau", &part("mine-2"));
        // a file replaced by a rename says more than once: the first reading may hold only the temporary name
        assert!(reload_until(b, &mut env, &mut docs, |d| d
            .errors()
            .is_empty()));
        assert_eq!(shown(&mut env, &mut docs), "mine-2");
        let said = load_notices(&notices);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].2, "the notice was not taken away: {said:?}");
        assert_ne!(base, "mine-2");
    })
    .unwrap();
}

/// A `title_row` override whose button has the name NAME, and (when LATER) a second button that shows only while something
/// needs the user, with the name LATER.
fn title_row(name: &str, later: Option<&str>) -> String {
    let second = later.map_or(String::new(), |l| {
        format!(
            "ui.when(function() return t.needs_you > 0 end, function(ui) ui.icon_button(\"bell\", \"{l}\", \"window.maximise\", t) end)\n"
        )
    });
    format!(
        "local ui = require \"drgnx.ui\"\nui.present(\"TitleRow\", function(ui, t)\n  ui.row({{}}, function(ui)\n    ui.icon_button(\"x\", \"{name}\", \"window.close\", t)\n{second}  end)\nend)\n"
    )
}

/// A document of the test that shows one title row (the part's first presentation, as a window runs it) for a title row
/// that has N things needing the user; its blocks are built, and the controls with no name are counted.
fn show_title_row(env: &mut Env, docs: &mut ChromeDocs, needs_you: u64) -> (usize, String) {
    use drgnx::models::chrome::TitleRow;
    let d = docs.documents();
    d.register("title-probe", |ui, args| {
        ui.show(args.obj::<TitleRow>(0)?);
        Ok(())
    });
    let obj = env.e.write(tafl::Origin::Model, |w| {
        w.insert(TitleRow {
            needs_you,
            ..TitleRow::default()
        })
    });
    let at = Placement {
        window: 1,
        rect: LpRect::new(Lp(0.0), Lp(0.0), Lp(800.0), Lp(38.0)),
    };
    let i = d
        .open(&mut env.e, "title-probe", Args::new().with_obj(obj), at)
        .expect("open the title row");
    d.sync(&mut env.e);
    let unnamed = d.unnamed_controls(&mut env.e, i).len();
    let text = d.root(i).map(|r| d.text(&mut env.e, r)).unwrap_or_default();
    d.close(&mut env.e, i);
    (unnamed, text)
}

#[test]
fn an_unnamed_window_button_is_a_load_error() {
    saman::entry(|b| {
        let mut env = env();
        write(b, &env, "title_row.luau", &title_row("", None));
        let notices = Arc::new(Notices::new());
        let mut docs = ChromeDocs::new(
            b,
            &mut env.e,
            Mode::Overrides(env.dir.clone()),
            notices.clone(),
        )
        .unwrap();
        // the part with a nameless button never runs: the shipped part stays, and one notice names the button
        assert!(docs.overridden().is_empty(), "{:?}", docs.overridden());
        let said = load_notices(&notices);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].0.contains("window.close"), "{said:?}");
        assert!(said[0].0.contains("last good"), "{said:?}");
        assert_eq!(show_title_row(&mut env, &mut docs, 0).0, 0);
        // a named button loads, and takes the notice away
        write(b, &env, "title_row.luau", &title_row("Close", None));
        assert!(reload_until(b, &mut env, &mut docs, |d| !d
            .overridden()
            .is_empty()));
        assert_eq!(docs.overridden(), vec!["title_row".to_string()]);
        assert!(load_notices(&notices)[0].2, "the notice was not taken away");
    })
    .unwrap();
}

/// The check a load runs first has a scratch engine of its own: 100 of them leave the app's engine as it was.
#[test]
fn loading_overrides_leaves_the_apps_engine_as_it_was() {
    saman::entry(|b| {
        let env = env();
        write(b, &env, "title_row.luau", &title_row("Close", None));
        let path = env.dir.join("title_row.luau");
        let before = env.e.stats().cells;
        for _ in 0..100 {
            assert_eq!(ChromeDocs::probe(b, &env.e, "title_row", &path), None);
        }
        assert_eq!(env.e.stats().cells, before, "the check left cells behind");
        // the check says why a part may not run
        write(b, &env, "title_row.luau", &title_row("", None));
        let why = ChromeDocs::probe(b, &env.e, "title_row", &path).expect("a nameless button");
        assert!(why.contains("window.close"), "{why}");
        assert_eq!(
            env.e.stats().cells,
            before,
            "the refusing check left cells behind"
        );
    })
    .unwrap();
}

#[test]
fn a_name_that_is_empty_later_is_a_notice_and_never_a_nameless_button() {
    saman::entry(|b| {
        let mut env = env();
        // the second button shows only while something needs the user: the first presentation (no data) is clean
        write(b, &env, "title_row.luau", &title_row("Close", Some("")));
        let notices = Arc::new(Notices::new());
        let mut docs = ChromeDocs::new(
            b,
            &mut env.e,
            Mode::Overrides(env.dir.clone()),
            notices.clone(),
        )
        .unwrap();
        assert_eq!(docs.overridden(), vec!["title_row".to_string()]);
        assert!(load_notices(&notices).is_empty());
        // the empty name shows up at the next build: the control has its command's id for a name, and a notice names it
        let (unnamed, text) = show_title_row(&mut env, &mut docs, 3);
        assert_eq!(unnamed, 0);
        assert!(
            text.contains("Maximise or restore the window"),
            "the button is not named by its command's title: {text:?}"
        );
        docs.report_problems();
        let said = load_notices(&notices);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].0.contains("window.maximise"), "{said:?}");
    })
    .unwrap();
}

#[test]
fn default_chrome_ignores_overrides() {
    saman::entry(|b| {
        let mut env = env();
        let base = shipped(b, &mut env);
        write(b, &env, "notices.luau", &part("mine"));
        let mut docs =
            ChromeDocs::new(b, &mut env.e, Mode::Shipped, Arc::new(Notices::new())).unwrap();
        assert_eq!(shown(&mut env, &mut docs), base);
        assert!(docs.overridden().is_empty());
        assert!(docs.watch_fd().is_none(), "the folder is watched");
        let r = docs.reset(b, &mut env.e, "notices", "1");
        assert!(r.is_err(), "a reset in the default chrome did something");
        assert!(
            eitri::fs::is_file(b, env.dir.join("notices.luau")),
            "the file was touched"
        );
    })
    .unwrap();
}

#[test]
fn chrome_reset_restores_the_shipped_part() {
    saman::entry(|b| {
        let mut env = env();
        let base = shipped(b, &mut env);
        write(b, &env, "notices.luau", &part("mine"));
        let mut docs = ChromeDocs::new(
            b,
            &mut env.e,
            Mode::Overrides(env.dir.clone()),
            Arc::new(Notices::new()),
        )
        .unwrap();
        assert_eq!(shown(&mut env, &mut docs), "mine");
        let aside = docs.reset(b, &mut env.e, "notices", "42").expect("reset");
        assert!(aside.ends_with("notices.luau.bak-42"), "{aside:?}");
        assert_eq!(shown(&mut env, &mut docs), base);
        assert!(docs.overridden().is_empty());
        // the user's file is never deleted: it is the backup
        let kept = eitri::fs::read_to_string(b, &aside).unwrap();
        assert_eq!(kept, part("mine"));
        assert!(!eitri::fs::present(b, env.dir.join("notices.luau")));
        // a part with no override has nothing to reset, and a name that is no part is not found
        assert!(docs.reset(b, &mut env.e, "notices", "43").is_err());
        assert!(docs.reset(b, &mut env.e, "nothing", "44").is_err());
    })
    .unwrap();
}

#[test]
fn an_override_made_after_start_applies_at_once() {
    saman::entry(|b| {
        let mut env = env();
        // the folder is not there at the start
        assert!(!eitri::fs::present(b, &env.dir));
        let mut docs = ChromeDocs::new(
            b,
            &mut env.e,
            Mode::Overrides(env.dir.clone()),
            Arc::new(Notices::new()),
        )
        .unwrap();
        let base = shown(&mut env, &mut docs);
        write(b, &env, "notices.luau", &part("late"));
        // the watch is on the nearest folder that exists: it says when the folder is made, then the file's change
        let mut tries = 0;
        while shown(&mut env, &mut docs) != "late" {
            tries += 1;
            assert!(
                tries < 8,
                "the override never applied (the base was {base:?})"
            );
            wait_readable(docs.watch_fd().expect("a watch above the folder"));
            docs.reload(b, &mut env.e);
        }
        assert_eq!(docs.overridden(), vec!["notices".to_string()]);
    })
    .unwrap();
}

/// A step of the random sequence.
#[derive(Clone, Copy, Debug)]
enum Step {
    Good(u32),
    Broken,
    Delete,
    Reset,
}

/// What a part must be after the steps so far: the latest file text that loads, else the shipped part (a restart has no
/// last good part to keep: it reads the files).
#[derive(Clone, Debug, PartialEq)]
enum Model {
    Shipped,
    Mine(u32),
}

/// A small deterministic generator (the sequences are the same on every run).
struct Rng(u64);

impl Rng {
    fn next(&mut self, n: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(n)) as u32
    }
}

/// Random sequences of {write a good override, write a broken one, delete the file, `chrome.reset`} with a restart (a
/// new `ChromeDocs`) and a `--default-chrome` start after each step: the part is what the model says; a broken file has
/// its error recorded and one notice; `--default-chrome` is always the shipped part; two restarts in a row give the
/// same part; a reset from any state gives the shipped part.
#[test]
fn chrome_overrides_converge_over_random_events() {
    saman::entry(|b| {
        for seed in 0..24u64 {
            let mut env = env();
            let base = shipped(b, &mut env);
            let mut rng = Rng(seed);
            let mut file: Option<Result<u32, ()>> = None;
            for n in 0..14u32 {
                let step = match rng.next(4) {
                    0 => Step::Good(n),
                    1 => Step::Broken,
                    2 => Step::Delete,
                    _ => Step::Reset,
                };
                match step {
                    Step::Good(k) => {
                        write(b, &env, "notices.luau", &part(&format!("mine-{k}")));
                        file = Some(Ok(k));
                    }
                    Step::Broken => {
                        write(b, &env, "notices.luau", BROKEN);
                        file = Some(Err(()));
                    }
                    Step::Delete => {
                        if eitri::fs::present(b, env.dir.join("notices.luau")) {
                            eitri::fs::remove_file(b, env.dir.join("notices.luau")).unwrap();
                        }
                        file = None;
                    }
                    Step::Reset => {
                        let mut docs = ChromeDocs::new(
                            b,
                            &mut env.e,
                            Mode::Overrides(env.dir.clone()),
                            Arc::new(Notices::new()),
                        )
                        .unwrap();
                        let r = docs.reset(b, &mut env.e, "notices", &format!("{seed}-{n}"));
                        assert_eq!(r.is_ok(), file.is_some(), "seed {seed} step {n}: {step:?}");
                        assert_eq!(shown(&mut env, &mut docs), base, "a reset gave {step:?}");
                        file = None;
                    }
                }
                let model = match file {
                    Some(Ok(k)) => Model::Mine(k),
                    _ => Model::Shipped,
                };
                let want = match &model {
                    Model::Shipped => base.clone(),
                    Model::Mine(k) => format!("mine-{k}"),
                };
                // the restart, twice: the same part both times
                for round in 0..2 {
                    let notices = Arc::new(Notices::new());
                    let mut docs = ChromeDocs::new(
                        b,
                        &mut env.e,
                        Mode::Overrides(env.dir.clone()),
                        notices.clone(),
                    )
                    .unwrap();
                    assert_eq!(
                        shown(&mut env, &mut docs),
                        want,
                        "seed {seed} step {n} {step:?} restart {round}"
                    );
                    let said = load_notices(&notices);
                    if file == Some(Err(())) {
                        assert!(
                            docs.errors()
                                .iter()
                                .any(|(p, _)| p.ends_with("notices.luau")),
                            "seed {seed} step {n}: a broken file has no error"
                        );
                        assert_eq!(said.len(), 1, "seed {seed} step {n}: {said:?}");
                    } else {
                        assert!(said.is_empty(), "seed {seed} step {n}: {said:?}");
                    }
                }
                let mut plain =
                    ChromeDocs::new(b, &mut env.e, Mode::Shipped, Arc::new(Notices::new()))
                        .unwrap();
                assert_eq!(
                    shown(&mut env, &mut plain),
                    base,
                    "--default-chrome read a file"
                );
            }
        }
    })
    .unwrap();
}
