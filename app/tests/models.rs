//! The UI's models (`drgnx::models`): the workbench as `tafl` models with one writer, the hub cell, and the notices'
//! window. test-pattern: a real engine on the sandbox's virtual clock; no hub, no window.

use std::sync::Arc;

use drgnx::models::notices::{Rows, TOASTS};
use drgnx::models::workbench::Models;
use smidja::read::{changes, transact};
use smidja::sim::{self, Rng};
use smidja::{Decl, Draft, How, OpenOpts, Origin, Ref, WorkbenchRead, rules};
use tafl::Engine;
use tidindi::{DedupTag, Level, Notice, Notices};

fn engine() -> (raun::Sandbox, Engine) {
    let sb = raun::Sandbox::new();
    let e = engine_in(&sb);
    (sb, e)
}

/// An engine of its own on SB's clock (a second sandbox in one process would wait for the first to end).
fn engine_in(sb: &raun::Sandbox) -> Engine {
    let pool = Arc::new(saman::Executor::new(1).expect("the work pool"));
    Engine::new(pool, Arc::new(sb.clock().clone()))
}

/// Layout A's places and kinds, as the editor declares them (the app gives them to `smidja` as data).
fn decls() -> Vec<Decl> {
    let s = |x: &str| x.to_string();
    let mut v = Vec::new();
    for (place, home, foot) in [
        ("work", Some("graph"), false),
        ("files", None, false),
        ("search", None, false),
        ("changes", None, false),
        ("run", None, false),
        ("settings", Some("settings"), true),
    ] {
        v.push(Decl::Place {
            place: s(place),
            icon: s(place),
            title: place,
            command: "test.place",
            view: None,
            sections: Vec::new(),
            home: home.map(s),
            foot,
            keeps: smidja::Keeps::Nothing("a test"),
        });
    }
    for (kind, title, place) in [
        ("graph", "Graph", Some("work")),
        ("settings", "Settings", Some("settings")),
        ("review", "Review", Some("changes")),
        ("diff", "Diff", None),
        ("start", "Start", None),
        ("notices", "Notices", None),
    ] {
        v.push(Decl::PageKind {
            kind: s(kind),
            keyed: false,
            title: s(title),
            icon: s(kind),
            place: place.map(s),
            selects: None,
            view: None,
            keeps: smidja::Keeps::Nothing("a test"),
        });
    }
    for k in ["file", "task"] {
        v.push(Decl::SelectionKind {
            kind: s(k),
            detail: None,
        });
    }
    for k in ["problems", "output", "terminal", "results"] {
        v.push(Decl::BottomKind { kind: s(k) });
    }
    v.push(Decl::TabKind {
        kind: s("terminal"),
    });
    for (name, inspector, urgent) in [
        ("inspect", true, false),
        ("feed", false, true),
        ("queue", false, true),
    ] {
        v.push(Decl::Panel(smidja::PanelDecl {
            name: s(name),
            icon: s(name),
            inspector,
            urgent,
            keeps: smidja::Keeps::Nothing("a test"),
        }));
    }
    v
}

/// The models holding WB (the one write that seeds them).
fn seeded(e: &mut Engine, wb: &Draft) -> Models {
    let m = Models::new(e);
    let snap = m.snapshot(e);
    let ch = changes(snap.parts(), &wb.clone().into_parts());
    m.write(e, &snap, &ch);
    m
}

fn file(p: &str) -> Ref {
    Ref::File {
        path: format!("/p/{p}"),
        at: None,
    }
}

#[test]
fn a_workbench_written_to_the_models_reads_back_equal() {
    let (_sb, mut e) = engine();
    let mut wb = sim::start(&decls());
    let w = wb.windows()[0];
    wb.open(w, file("a"), How::Pin, OpenOpts::default(), Origin::User)
        .expect("open a");
    wb.open(w, file("b"), How::Pin, OpenOpts::default(), Origin::User)
        .expect("open b");
    let m = seeded(&mut e, &wb);
    assert_eq!(m.snapshot(&mut e).read(), wb);
}

#[test]
fn a_refused_intent_writes_nothing_to_the_models() {
    let (_sb, mut e) = engine();
    let wb = sim::start(&decls());
    let m = seeded(&mut e, &wb);
    let snap = m.snapshot(&mut e);
    let w = wb.windows()[0];
    let refused = transact(&snap, |d| {
        d.open(w, file("a"), How::Pin, OpenOpts::default(), Origin::User)?;
        d.close_group(smidja::GroupId(9999), Origin::User)
            .map(|_| ())
    });
    assert!(refused.is_err());
    assert_eq!(m.snapshot(&mut e).read(), wb);
}

/// W1–W10 after every step of random intents that run through the models, and the models hold what a plain run of the
/// same steps holds (the state rule: restarts are the reseed at the end).
#[test]
fn the_rules_hold_over_random_intents_on_the_tafl_models() {
    saman::entry(|b2| {
        use std::sync::{Condvar, Mutex};
        use std::time::Duration;

        /// How long the whole walk may take: a walk that hangs fails the test in seconds, and names where it stopped.
        const BOUND: Duration = Duration::from_secs(30);
        /// Lets the test thread know the walk's thread ended, whether it returned or panicked.
        struct Done(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for Done {
            fn drop(&mut self) {
                *saman::lock(&self.0.0) = true;
                self.0.1.notify_all();
            }
        }
        let progress = Arc::new(Mutex::new(String::from("not started")));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let (walk_progress, walk_done) = (progress.clone(), done.clone());
        let walk = saman::spawn_thread("test:walk", move |_b| {
            let _done = Done(walk_done);
            walk(&walk_progress);
        })
        .expect("the walk's thread");
        // the guard ends with this block: the join below holds no lock
        let r = {
            let g = saman::lock(&done.0);
            let (_g, r) = done
                .1
                .wait_timeout_while(g, BOUND, |ended| !*ended)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            r
        };
        assert!(!r.timed_out(), "the walk hung: {}", saman::lock(&progress));
        saman::join(b2, walk).unwrap_or_else(|e| std::panic::resume_unwind(e));
    })
    .unwrap();
}

/// Which part of the data of two workbench states differs (a state's whole `Debug` is far too long to print).
fn first_difference(models: &Draft, plain: &Draft) -> String {
    let (m, p) = (models.clone().into_parts(), plain.clone().into_parts());
    if m.rest != p.rest {
        return format!(
            "the shared parts: window order {:?} against {:?}, monitors {:?} against {:?}",
            m.rest.window_order, p.rest.window_order, m.rest.monitors, p.rest.monitors
        );
    }
    if m.tabs != p.tabs {
        return "the tabs".into();
    }
    if m.groups != p.groups {
        return "the groups".into();
    }
    for (a, b) in m.windows.iter().zip(&p.windows) {
        if a != b {
            return format!(
                "window {} against {}: monitor {:?} against {:?}, parked {:?} against {:?}, size {:?} against {:?}",
                a.id.0, b.id.0, a.monitor, b.monitor, a.parked, b.parked, a.size, b.size
            );
        }
    }
    format!(
        "the window counts: {} against {}",
        m.windows.len(),
        p.windows.len()
    )
}

/// The random walk of [`the_rules_hold_over_random_intents_on_the_tafl_models`]; PROGRESS says where it is (a hang
/// names the seed, the step and the intents before it).
fn walk(progress: &std::sync::Mutex<String>) {
    for seed in 1..=6u64 {
        let (sb, mut e) = engine();
        let mut plain = sim::start(&decls());
        let m = seeded(&mut e, &plain);
        let (mut rng_plain, mut rng_models) = (Rng::new(seed), Rng::new(seed));
        let mut intents: Vec<sim::Kind> = Vec::new();
        for i in 0..60 {
            let before = plain.clone();
            *saman::lock(progress) = format!("seed {seed} step {i}, plain run, after {intents:?}");
            let step = sim::step(&mut plain, &mut rng_plain);
            intents.push(step.kind);
            *saman::lock(progress) = format!(
                "seed {seed} step {i} ({:?}), on the models, after {intents:?}",
                step.kind
            );
            let snap = m.snapshot(&mut e);
            let (step2, ch) = transact(&snap, |d| Ok(sim::step(d, &mut rng_models)))
                .expect("a step never refuses");
            *saman::lock(progress) = format!(
                "seed {seed} step {i} ({:?}), writing the models, after {intents:?}",
                step2.kind
            );
            m.write(&mut e, &snap, &ch);
            *saman::lock(progress) = format!(
                "seed {seed} step {i} ({:?}), reading the models back, after {intents:?}",
                step2.kind
            );
            let now = m.snapshot(&mut e).read();
            *saman::lock(progress) = format!(
                "seed {seed} step {i} ({:?}), checking the rules, after {intents:?}",
                step2.kind
            );
            if now != plain {
                panic!(
                    "seed {seed} step {i} ({:?}): the models differ from a plain run: {}",
                    step2.kind,
                    first_difference(&now, &plain)
                );
            }
            assert_eq!(step.ok, step2.ok);
            rules::check_step(&before, &now, &step2)
                .unwrap_or_else(|b| panic!("seed {seed} step {i}: {b:?}"));
        }
        // a restart: models made again from what the old ones hold read back the same
        *saman::lock(progress) = format!("seed {seed}, the restart");
        let held = m.snapshot(&mut e).read();
        let mut e2 = engine_in(&sb);
        let again = seeded(&mut e2, &held);
        let back = again.snapshot(&mut e2).read();
        if back != held {
            panic!(
                "seed {seed}: a restart reads other data: {}",
                first_difference(&back, &held)
            );
        }
    }
}

fn note(source: &str, text: &str, key: Option<&str>) -> Notice {
    Notice {
        source: source.into(),
        level: Level::Info,
        text: text.into(),
        key: key.map(|k| DedupTag(k.into())),
        ..Notice::default()
    }
}

#[test]
fn a_repeat_notice_only_counts() {
    let (_sb, mut e) = engine();
    let rows = Rows::new(&mut e);
    let n = Notices::new();
    n.post(note("hub", "restart", Some("k")));
    n.post(note("hub", "restart", Some("k")));
    assert!(rows.sync(&mut e, &n));
    let list = rows.rows(&mut e);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].count, 2);
}

#[test]
fn at_most_three_toasts() {
    let (_sb, mut e) = engine();
    let rows = Rows::new(&mut e);
    let n = Notices::new();
    for i in 0..5 {
        n.post(note("hub", &format!("n{i}"), None));
    }
    rows.sync(&mut e, &n);
    let toasts = rows.toast_rows(&mut e);
    assert_eq!(toasts.len(), TOASTS);
    assert_eq!(rows.rows(&mut e).len(), 5);
    assert_eq!(toasts[0].text, "n4", "newest first");
}

#[test]
fn a_notice_posted_from_a_pool_task_shows_at_the_next_frame() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let rows = Rows::new(&mut e);
        let n = Arc::new(Notices::new());
        assert!(
            !rows.sync(&mut e, &n),
            "nothing posted: the lists are of this version"
        );
        let posted = n.clone();
        saman::join(
            b2,
            saman::spawn_thread("test:post", move |_b| {
                posted.post(note("hub", "from the pool", None));
            })
            .expect("a thread"),
        )
        .expect("the thread posted");
        assert!(
            rows.sync(&mut e, &n),
            "the version moved: the next frame rebuilds"
        );
        assert_eq!(rows.rows(&mut e)[0].text, "from the pool");
        assert!(
            !rows.sync(&mut e, &n),
            "the same version: nothing is rebuilt"
        );
    })
    .unwrap();
}

/// The index's read model is a cell of the UI thread: the pool's tasks post their reads, and no lock guards the value.
#[test]
fn an_older_index_read_is_dropped_on_the_ui_thread() {
    saman::entry(|b| {
        let src = eitri::read_string(
            b,
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/index.rs"),
            4 << 20,
        )
        .expect("the index's source");
        for banned in ["Mutex", "RwLock", "saman::lock"] {
            assert!(!src.contains(banned), "app::index holds a lock: {banned}");
        }
        let (_sb, mut e) = engine();
        let held = drgnx::index::Held::new(&mut e);
        let at = |v: u64| straumr::Cursor {
            store: straumr::StoreId::from("hrafn-state/abc"),
            instance_id: "i1".into(),
            version: v,
        };
        let read = |files: u64, v: u64| drgnx::index::View {
            root: "/r".into(),
            state: runstav::methods::search::IndexState::Idle,
            files,
            chunks: 0,
            gaps: String::new(),
            version: Some(at(v)),
        };
        // two reads posted out of order: the newer one stays
        assert!(held.accept(&mut e, read(7, 7)));
        assert!(!held.accept(&mut e, read(3, 3)));
        assert_eq!(held.get(&e).expect("a read").files, 7);
    })
    .unwrap();
}

/// The notices have one store (`tidindi::Notices`): no model of a notice itself exists in the app, only the window's row.
#[test]
fn notices_have_one_store() {
    saman::entry(|b| {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src];
        let mut found = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in eitri::fs::read_dir(b, &dir).expect("a folder") {
                let path = entry.expect("an entry").path();
                if eitri::fs::is_dir(b, &path) {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = eitri::read_string(b, &path, 4 << 20).expect("a source");
                    if text.contains("pub struct Notice {") || text.contains("pub struct Notice{") {
                        found.push(path.display().to_string());
                    }
                }
            }
        }
        assert!(found.is_empty(), "a second store of the notices: {found:?}");
    })
    .unwrap();
}
