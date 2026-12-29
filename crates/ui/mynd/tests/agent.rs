//! The agent API (`Documents::panes`, `read`, `commands_of`, `agent_run`, `subscribe`; spec 11): an agent reads a pane
//! as marks, sees only the commands its grants allow, and follows a pane through summaries, never rows.
//! test-pattern: open a document over a list of files, call the agent API as an agent would, read what it answers.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::{File, engine, files};
use mynd::{Args, Commands, Documents, Event, Grants, Obj, Present, Ui};
use tafl::{Origin, Splice};

use common::at;

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.name(r).to_string());
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open").add("file.rename");
    }
}

/// Documents with a `files` document over its one list argument, and spy commands `file.open` and `file.rename`.
fn docs_with_files() -> (Documents, Rc<RefCell<Vec<String>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let mut docs = Documents::new();
    docs.present::<File>();
    for id in ["file.open", "file.rename"] {
        let c = calls.clone();
        docs.command::<File>(id, move |_, f| {
            c.borrow_mut().push(format!("{id} {:?}", f.key()));
            Ok(())
        });
    }
    docs.register("files", |ui, a| {
        let l = a.list::<File>(0)?;
        ui.column(|ui| {
            ui.each(l, |ui, f| {
                ui.show(f);
            });
        });
        Ok(())
    });
    (docs, calls)
}

#[test]
fn an_agent_reads_the_files_pane_as_file_marks_and_opens_one() {
    let (_sb, mut e) = engine();
    let (list, objs) = files(&mut e, 2);
    let (mut docs, calls) = docs_with_files();
    docs.open(
        &mut e,
        "files",
        Args::new().with_list(list),
        at(400.0, 300.0),
    )
    .expect("open");
    docs.sync(&mut e);
    let panes = docs.panes();
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].document, "files");
    let p = docs.read(&mut e, panes[0].id, None).expect("read");
    assert_eq!(p.lines, vec!["[File file-0.rs]", "[File file-1.rs]"]);
    assert_eq!(p.marks.len(), 2);
    assert_eq!(p.marks[1].label, "File file-1.rs");
    assert_eq!(p.marks[1].address.pane, panes[0].id);
    assert_eq!(p.marks[1].object.id, objs[1].key().0);
    // rows cut the lines, and the marks with them
    let cut = docs.read(&mut e, panes[0].id, Some(1..2)).expect("read");
    assert_eq!(cut.lines, vec!["[File file-1.rs]"]);
    assert_eq!(cut.marks.len(), 1);
    assert_eq!(cut.marks[0].line, 0);
    // the agent opens the second file through its mark
    let grants = Grants::of(&["file.open"]);
    docs.agent_run(
        &mut e,
        7,
        &grants,
        "file.open",
        &[p.marks[1].object.clone()],
    )
    .expect("run");
    assert_eq!(
        *calls.borrow(),
        vec![format!("file.open {:?}", objs[1].key())]
    );
    // a key of an object that is not there names nothing
    let stale = mynd::ObjRef {
        ty: "File".into(),
        id: 0xdead_beef,
    };
    assert!(
        docs.agent_run(&mut e, 7, &grants, "file.open", &[stale])
            .is_err()
    );
}

#[test]
fn commands_are_filtered_by_the_agents_grants() {
    let (_sb, mut e) = engine();
    let (list, _) = files(&mut e, 1);
    let (mut docs, calls) = docs_with_files();
    docs.open(
        &mut e,
        "files",
        Args::new().with_list(list),
        at(400.0, 300.0),
    )
    .expect("open");
    docs.sync(&mut e);
    let pane = docs.panes()[0].id;
    let obj = docs.read(&mut e, pane, None).expect("read").marks[0]
        .object
        .clone();
    let some = docs
        .commands_of(&e, &obj, &Grants::of(&["file.open"]))
        .expect("commands");
    assert_eq!(
        some.iter().map(ToString::to_string).collect::<Vec<_>>(),
        vec!["file.open"]
    );
    let family = docs
        .commands_of(&e, &obj, &Grants::of(&["file.*"]))
        .expect("commands");
    assert_eq!(family.len(), 2);
    assert!(
        docs.commands_of(&e, &obj, &Grants::default())
            .expect("commands")
            .is_empty()
    );
    // a command that is not granted is refused, and nothing ran
    let refused = docs.agent_run(
        &mut e,
        7,
        &Grants::of(&["file.open"]),
        "file.rename",
        &[obj],
    );
    assert!(refused.is_err());
    assert!(calls.borrow().is_empty());
}

tafl::model! {
    /// An object that only the user may see.
    pub struct Secret {
        pub words: String,
    }
}

impl Present for Secret {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.words(r));
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("secret.open").user_only();
    }
}

#[test]
fn an_agent_cannot_read_follow_or_run_what_only_the_user_may_see() {
    let (_sb, mut e) = engine();
    let mut docs = Documents::new();
    docs.present::<Secret>();
    let ran = Rc::new(RefCell::new(0));
    let count = ran.clone();
    docs.command::<Secret>("secret.open", move |_, _| {
        *count.borrow_mut() += 1;
        Ok(())
    });
    let list = e.list::<Secret>();
    let one = e.write(Origin::Model, |w| {
        let words = "open sesame".to_owned();
        let one = w.insert(Secret { words });
        let items = vec![one.model_ref()];
        list.splice(w, Splice::Insert { after: None, items });
        one
    });
    docs.register("page", |ui, a| {
        let l = a.list::<Secret>(0)?;
        ui.label("A title");
        ui.column(|ui| {
            ui.label("open sesame");
            ui.each(l, |ui, s| {
                ui.show(s);
            });
        })
        .user_only();
        Ok(())
    });
    docs.open(
        &mut e,
        "page",
        Args::new().with_list(list),
        at(400.0, 300.0),
    )
    .expect("open");
    docs.sync(&mut e);
    let pane = docs.panes()[0].id;
    let read = docs.read(&mut e, pane, None).expect("read");
    assert_eq!(
        read.lines,
        ["A title", "[Only the user can read this part.]"]
    );
    assert!(read.marks.is_empty());
    let sub = docs.subscribe(&e, pane).expect("subscribe");
    e.write(Origin::Model, |w| {
        let words = "another".to_owned();
        let items = vec![w.insert(Secret { words }).model_ref()];
        list.splice(w, Splice::Insert { after: None, items });
    });
    docs.sync(&mut e);
    assert!(docs.poll(&e, sub).expect("poll").is_empty());
    let object = mynd::ObjRef {
        ty: "Secret".into(),
        id: one.key().0,
    };
    let all = Grants::of(&["*"]);
    assert!(docs.commands_of(&e, &object, &all).is_err());
    let run = docs.agent_run(&mut e, 7, &all, "secret.open", &[object]);
    assert!(run.is_err());
    assert_eq!(*ran.borrow(), 0);
}

#[test]
fn subscribe_sends_splice_summaries_not_rows() {
    let (_sb, mut e) = engine();
    let (list, objs) = files(&mut e, 2);
    let (mut docs, _) = docs_with_files();
    docs.open(
        &mut e,
        "files",
        Args::new().with_list(list),
        at(400.0, 300.0),
    )
    .expect("open");
    docs.sync(&mut e);
    let pane = docs.panes()[0].id;
    let sub = docs.subscribe(&e, pane).expect("subscribe");
    assert!(
        docs.poll(&e, sub).expect("poll").is_empty(),
        "nothing changed yet"
    );
    e.write(Origin::Model, |w| {
        let new = w.insert(File {
            name: "new.rs".into(),
            dir: "src".into(),
        });
        list.splice(
            w,
            Splice::Insert {
                after: None,
                items: vec![new.model_ref()],
            },
        );
        list.splice(
            w,
            Splice::Remove {
                keys: vec![objs[0].key()],
            },
        );
    });
    docs.sync(&mut e);
    let events = docs.poll(&e, sub).expect("poll");
    let spliced: Vec<_> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::Spliced {
                inserted,
                removed,
                moved,
                reset,
                ..
            } => Some((*inserted, *removed, *moved, *reset)),
            _ => None,
        })
        .collect();
    assert_eq!(spliced, vec![(1, 1, 0, None)], "counts only: {events:?}");
    assert!(
        events.iter().any(|ev| matches!(ev, Event::Presented { added, removed, .. } if added.len() == 1 && removed.len() == 1)),
        "the presentations that came and went: {events:?}"
    );
    assert!(
        docs.poll(&e, sub).expect("poll").is_empty(),
        "a poll takes what it reports"
    );
    assert!(docs.unsubscribe(sub));
    assert!(docs.poll(&e, sub).is_err());
}
