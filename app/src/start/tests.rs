//! The start page (docs/develop/ui.md, "The start page"). test-pattern: the real `Welcome` and the real `welcome` document of
//! the shipped chrome parts, opened on its own (no host embeds it yet). Paths are names only: nothing here reads a disk.

use super::*;
use crate::chrome::{ChromeDocs, Mode};
use mynd::Args;
use std::sync::Arc;
use tidindi::Notices;

fn engine() -> Engine {
    static POOL: std::sync::OnceLock<Arc<saman::Executor>> = std::sync::OnceLock::new();
    let pool = POOL
        .get_or_init(|| Arc::new(saman::Executor::new(1).unwrap()))
        .clone();
    Engine::new(pool, Arc::new(crate::displays::Clock))
}

fn roots(names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .map(|n| PathBuf::from("/work").join(n))
        .collect()
}

/// The page over a Welcome that lists NAMES, with the page's inputs; the text of its document, and the rows' blocks'
/// default commands.
struct Page {
    e: Engine,
    w: Welcome,
    docs: ChromeDocs,
    at: mynd::InstanceId,
}

fn page(b: &saman::Blocking, names: &[&str]) -> Page {
    let mut e = engine();
    let mut w = Welcome::new(&mut e);
    w.set_recent(roots(names));
    let mut docs = ChromeDocs::new(b, &mut e, Mode::Shipped, Arc::new(Notices::new())).unwrap();
    w.install(docs.documents());
    let at = docs
        .open_part(
            &mut e,
            "welcome",
            Args::new().with_obj(w.start()),
            (600.0, 400.0),
        )
        .expect("the welcome document opens");
    Page { e, w, docs, at }
}

impl Page {
    fn text(&mut self) -> String {
        self.docs.documents().sync(&mut self.e);
        let root = self.docs.documents().root(self.at).unwrap();
        self.docs.documents().text(&mut self.e, root)
    }
}

#[test]
fn the_newest_root_is_first_once_and_the_list_has_a_most() {
    let list = roots(&["a", "b", "c"]);
    assert_eq!(
        after(&list, &PathBuf::from("/work/b"), 10),
        roots(&["b", "a", "c"])
    );
    assert_eq!(
        after(&list, &PathBuf::from("/work/d"), 10),
        roots(&["d", "a", "b", "c"])
    );
    assert_eq!(
        after(&list, &PathBuf::from("/work/d"), 3),
        roots(&["d", "a", "b"])
    );
    assert_eq!(after(&[], &PathBuf::from("/work/a"), 3), roots(&["a"]));
}

#[test]
fn not_over_a_file() {
    saman::entry(|b| {
        let mut p = page(b, &["a"]);
        // no file is open and it was not dismissed: the page shows, with its welcome and its rows
        assert!(p.w.sync(&mut p.e, false, false));
        let t = p.text();
        assert!(t.contains("Welcome to drgnx"), "{t}");
        assert!(t.contains("Recent projects"), "{t}");
        // a file opens: the page has nothing to say over it
        assert!(p.w.sync(&mut p.e, false, true));
        let s = p.w.state(&mut p.e);
        assert!(!s.shown && s.over_file, "{s:?}");
        let t = p.text();
        assert!(!t.contains("Welcome to drgnx"), "{t}");
        // the file closes: it is back
        assert!(p.w.sync(&mut p.e, false, false));
        assert!(p.text().contains("Welcome to drgnx"));
        // the same inputs change nothing
        assert!(!p.w.sync(&mut p.e, false, false));
    })
    .unwrap();
}

#[test]
fn a_dismissed_page_does_not_show() {
    saman::entry(|b| {
        let mut p = page(b, &["a"]);
        p.w.sync(&mut p.e, true, false);
        let s = p.w.state(&mut p.e);
        assert!(s.dismissed && !s.shown, "{s:?}");
        assert!(!p.text().contains("Welcome to drgnx"));
    })
    .unwrap();
}

#[test]
fn recent_projects_are_presentations() {
    saman::entry(|b| {
        let mut p = page(b, &["alpha", "beta"]);
        p.w.sync(&mut p.e, false, false);
        let rows: Vec<Recent> = p.w.rows(&mut p.e).into_iter().map(|(_, r)| r).collect();
        assert_eq!(
            rows.iter()
                .map(|r| (r.index, r.name.as_str(), r.dir.as_str()))
                .collect::<Vec<_>>(),
            [(0, "alpha", "/work"), (1, "beta", "/work")]
        );
        let t = p.text();
        assert!(t.contains("alpha") && t.contains("beta"), "{t}");
        // each row is a presentation of a `Recent`: a click runs its default command on it
        let docs = p.docs.documents();
        let root = docs.root(p.at).unwrap();
        let items = docs.find(root, "item");
        assert_eq!(items.len(), 2, "one item for each row");
        for item in items {
            let shown = docs.object(item).expect("the item shows a row");
            assert_eq!(
                docs.default_command(item).map(|c| c.0),
                Some("welcome.open-recent".to_owned())
            );
            // and the command says which row it was asked on
            docs.run(
                &mut p.e,
                &bod::CommandId::from("welcome.open-recent"),
                &[shown],
                Origin::User,
            )
            .unwrap();
        }
        assert_eq!(p.w.take_opens(&mut p.e), [0, 1]);
        assert!(p.w.take_opens(&mut p.e).is_empty(), "taken once");
    })
    .unwrap();
}
