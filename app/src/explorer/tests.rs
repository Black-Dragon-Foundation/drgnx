//! The Explorer's state and commands (docs/develop/ui.md, "The Explorer"). test-pattern: the real `Explorer` on a real
//! engine, its commands run through `mynd::Documents` as a click or a drop runs them; the hub's answers are fed in as the
//! link would post them (the real socket is `tests/explorer.rs`). Paths are names only: nothing here reads a disk.

use super::*;
use std::sync::OnceLock;
use tafl::Engine;

const ROOT: &str = "/p";

/// A folder of thousands that opens goes into the list as two splices (its bar goes, its rows come), and the list is
/// read without a scan of the reads for each row.
#[test]
fn a_large_folder_goes_into_the_list_as_one_run() {
    const ROWS: usize = 2_000;
    let mut f = Fix::new(&[("big", true), ("z.rs", false)]);
    f.x.open_folder(at(&["big"]));
    f.x.sync(&mut f.e);
    f.lines();
    let names: Vec<String> = (0..ROWS).map(|i| format!("f{i:05}.rs")).collect();
    let inside: Vec<(&str, bool)> = names.iter().map(|n| (n.as_str(), false)).collect();
    let version = f.x.rows().erase().version_now(&f.e).0;
    let compares = f.e.stats().read_compares;
    f.give(&["big"], &inside);
    assert_eq!(f.lines().len(), ROWS + 2);
    assert_eq!(f.x.rows().erase().version_now(&f.e).0 - version, 2);
    let compares = f.e.stats().read_compares - compares;
    assert!(compares <= 8 * ROWS as u64, "{compares}");
}

/// Whatever comes, goes and changes its place, the list holds the rows in the order of the listing.
#[test]
fn the_list_follows_the_order_of_any_listing() {
    let listings: [&[&str]; 6] = [
        &["a", "b", "c", "d", "e"],
        &["x", "y", "c", "a", "z", "e", "w", "v"],
        &["v", "w", "e", "z", "a", "c", "y", "x"],
        &["a", "new", "c", "e", "more", "last"],
        &["q"],
        &["p", "q", "r", "s"],
    ];
    let mut f = Fix::new(&[]);
    for names in listings {
        let entries: Vec<(&str, bool)> = names.iter().map(|n| (*n, false)).collect();
        f.give(&[], &entries);
        let shown: Vec<String> = f.x.shown(&mut f.e).into_iter().map(|r| r.name).collect();
        assert_eq!(shown, names);
    }
}

/// The one work pool of the tests' engines.
fn pool() -> Arc<saman::Executor> {
    static POOL: OnceLock<Arc<saman::Executor>> = OnceLock::new();
    POOL.get_or_init(|| Arc::new(saman::Executor::new(1).unwrap()))
        .clone()
}

fn engine() -> Engine {
    Engine::new(pool(), Arc::new(crate::displays::Clock))
}

fn at(parts: &[&str]) -> PathBuf {
    parts.iter().fold(PathBuf::from(ROOT), |p, n| p.join(n))
}

fn item(name: &str, folder: bool) -> Item {
    Item {
        name: name.into(),
        folder,
        git: String::new(),
    }
}

/// The Explorer of ROOT with its commands in a document set, and the root's listing in.
struct Fix {
    e: Engine,
    x: Explorer,
    docs: mynd::Documents,
}

impl Fix {
    fn new(root: &[(&str, bool)]) -> Fix {
        let mut e = engine();
        let x = Explorer::new(&mut e, PathBuf::from(ROOT));
        let mut docs = mynd::Documents::new();
        x.install(&mut docs);
        let mut f = Fix { e, x, docs };
        f.give(&[], root);
        f
    }

    /// The hub listed the folder at PARTS (under the root) with ENTRIES.
    fn give(&mut self, parts: &[&str], entries: &[(&str, bool)]) {
        let list = entries.iter().map(|(n, f)| item(n, *f)).collect::<Vec<_>>();
        let total = list.len() as u32;
        self.x.listed(at(parts), Ok((list, total)));
        self.x.sync(&mut self.e);
    }

    fn lines(&mut self) -> Vec<String> {
        self.x.shown(&mut self.e).iter().map(File::line).collect()
    }

    fn row(&mut self, name: &str) -> Obj<File> {
        let rows = self.x.objects(&mut self.e);
        rows.into_iter()
            .find(|(_, f)| f.name == name)
            .unwrap_or_else(|| panic!("no row {name}"))
            .0
    }

    /// Run the command ID on ARGS as a click or a drop does, and take what it asked of the app.
    fn run(&mut self, id: &str, args: &[AnyObj]) -> Vec<Intent> {
        self.docs
            .run(&mut self.e, &bod::CommandId::from(id), args, Origin::User)
            .unwrap();
        let got = self.x.pump(&mut self.e);
        self.x.sync(&mut self.e);
        got
    }
}

#[test]
fn the_root_is_asked_for_at_once() {
    let mut e = engine();
    let mut x = Explorer::new(&mut e, PathBuf::from(ROOT));
    assert_eq!(x.take_wants(), vec![Want::List(PathBuf::from(ROOT))]);
    assert_eq!(x.state(Path::new(ROOT)), Some(Listed::Loading));
    x.sync(&mut e);
    assert_eq!(
        x.shown(&mut e).iter().map(File::line).collect::<Vec<_>>(),
        ["  Loading", "  Loading", "  Loading"]
    );
}

#[test]
fn compact_folders_join_single_children() {
    let mut f = Fix::new(&[("src", true), ("README.md", false)]);
    assert_eq!(f.lines(), ["> src", "  README.md"]);
    // a click opens the folder; its only entry is a folder, so the two share one row
    let src = f.row("src");
    f.x.take_wants();
    assert_eq!(f.run("file.preview", &[src.erase()]), vec![]);
    assert_eq!(f.x.take_wants(), vec![Want::List(at(&["src"]))]);
    f.give(&["src"], &[("app", true)]);
    assert_eq!(f.lines(), ["> src/app", "  README.md"]);
    let row = f.x.shown(&mut f.e)[0].clone();
    assert_eq!(row.path, at(&["src", "app"]).to_string_lossy());
    // the joined row opens as one folder, and shows what is in the last one
    let joined = f.row("src/app");
    f.run("file.preview", &[joined.erase()]);
    f.give(&["src", "app"], &[("ui", true), ("lib.rs", false)]);
    assert_eq!(
        f.lines(),
        ["v src/app", "  > ui", "    lib.rs", "  README.md"]
    );
}

#[test]
fn click_previews_double_click_focuses() {
    let mut f = Fix::new(&[("a.rs", false), ("d", true)]);
    let file = f.row("a.rs");
    // the default command of a click: the file in the preview tab
    assert_eq!(
        f.run("file.preview", &[file.erase()]),
        vec![Intent::Preview(at(&["a.rs"]))]
    );
    // the command of a double click: a tab of its own, focused
    assert_eq!(
        f.run("file.open", &[file.erase()]),
        vec![Intent::Open(at(&["a.rs"]))]
    );
    // a click on a folder opens it and asks the app for nothing
    let d = f.row("d");
    assert_eq!(f.run("file.preview", &[d.erase()]), vec![]);
    assert!(f.x.shown(&mut f.e).iter().any(|r| r.name == "d" && r.open));
}

#[test]
fn dragging_a_file_onto_a_folder_runs_move() {
    let mut f = Fix::new(&[("a.rs", false), ("d", true), ("b.rs", false)]);
    let (a, d, b) = (f.row("a.rs"), f.row("d"), f.row("b.rs"));
    assert_eq!(
        f.run("file.move", &[a.erase(), d.erase()]),
        vec![Intent::Move {
            from: at(&["a.rs"]),
            into: at(&["d"])
        }]
    );
    // a file holds no file: the drop on a file asks for nothing
    assert_eq!(f.run("file.move", &[a.erase(), b.erase()]), vec![]);
}

#[test]
fn the_64_listing_lru_drops_the_oldest() {
    let names: Vec<String> = (0..70).map(|i| format!("d{i:02}")).collect();
    let root: Vec<(&str, bool)> = names.iter().map(|n| (n.as_str(), true)).collect();
    let mut f = Fix::new(&root);
    for n in &names {
        let d = f.row(n);
        f.run("file.preview", &[d.erase()]);
        f.give(&[n], &[]);
    }
    assert_eq!(f.x.kept_folders(), 0);
    f.x.take_wants();
    // close them in the order they were opened
    for n in &names {
        let d = f.row(n);
        f.run("file.preview", &[d.erase()]);
    }
    assert_eq!(f.x.kept_folders(), KEPT);
    // the six oldest are dropped, and each one's watch ends
    let ends: Vec<PathBuf> =
        f.x.take_wants()
            .into_iter()
            .filter_map(|w| match w {
                Want::Unwatch(d) => Some(d),
                Want::List(_) => None,
            })
            .collect();
    assert_eq!(ends, (0..6).map(|i| at(&[&names[i]])).collect::<Vec<_>>());
    assert_eq!(f.x.state(&at(&[&names[0]])), None);
    assert!(f.x.state(&at(&[&names[6]])).is_some());
    // a kept folder opens at once: nothing is asked
    let d = f.row(&names[69]);
    f.run("file.preview", &[d.erase()]);
    assert_eq!(f.x.take_wants(), vec![]);
    assert_eq!(f.x.kept_folders(), KEPT - 1);
}

#[test]
fn an_empty_folder_says_so() {
    let mut f = Fix::new(&[("d", true)]);
    let d = f.row("d");
    f.run("file.preview", &[d.erase()]);
    // while the hub has not answered, the folder says it loads
    assert_eq!(f.lines(), ["v d", "    Loading"]);
    f.give(&["d"], &[]);
    assert_eq!(f.lines(), ["v d", "    This folder is empty."]);
    // the project's own folder adds what to do
    let mut g = Fix::new(&[]);
    assert_eq!(
        g.lines(),
        ["  This folder is empty. Make the first file here, or open another folder."]
    );
    assert_eq!(g.x.shown(&mut g.e)[0].kind, "empty");
}

#[test]
fn a_folder_that_cannot_be_read_shows_why_in_place() {
    let mut f = Fix::new(&[("d", true), ("a.rs", false)]);
    let d = f.row("d");
    f.run("file.preview", &[d.erase()]);
    f.x.listed(at(&["d"]), Err("permission denied".into()));
    f.x.sync(&mut f.e);
    assert_eq!(
        f.lines(),
        [
            "v d".to_owned(),
            format!("    Permission denied: {}", at(&["d"]).display()),
            "  a.rs".to_owned()
        ]
    );
    // the other rows stay, and a new listing (the folder changed) takes the note away
    f.x.changed(&[at(&["d"]).to_string_lossy().into_owned()]);
    f.give(&["d"], &[("x", false)]);
    assert_eq!(f.lines(), ["v d", "    x", "  a.rs"]);
}

#[test]
fn a_change_lists_the_folder_again_and_the_old_rows_stay_until_it_comes() {
    let mut f = Fix::new(&[("a.rs", false)]);
    f.x.take_wants();
    // a change of a listed folder asks for it again; of an unknown one, for nothing
    f.x.changed(&[ROOT.to_owned(), "/elsewhere".to_owned()]);
    assert_eq!(f.x.take_wants(), vec![Want::List(PathBuf::from(ROOT))]);
    f.x.sync(&mut f.e);
    assert_eq!(f.lines(), ["  a.rs"]);
    f.give(&[], &[("a.rs", false), ("b.rs", false)]);
    assert_eq!(f.lines(), ["  a.rs", "  b.rs"]);
    // a resync lists every folder again
    f.x.resync();
    assert_eq!(f.x.take_wants(), vec![Want::List(PathBuf::from(ROOT))]);
}

#[test]
fn a_listing_with_more_entries_than_it_holds_says_how_many_are_left() {
    let mut f = Fix::new(&[]);
    f.x.listed(
        PathBuf::from(ROOT),
        Ok((vec![item("a", false), item("b", false)], 5)),
    );
    f.x.sync(&mut f.e);
    assert_eq!(f.lines(), ["  a", "  b", "  3 more."]);
}

#[test]
fn typing_filters_the_rows_and_opens_the_folders_that_hold_a_match() {
    let mut f = Fix::new(&[
        ("src", true),
        ("docs", true),
        ("gate.md", false),
        ("README.md", false),
    ]);
    for (dir, entries) in [
        ("src", [("gateway.rs", false), ("frame.rs", false)]),
        ("docs", [("gate-order.md", false), ("x.md", false)]),
    ] {
        let d = f.row(dir);
        f.run("file.preview", &[d.erase()]);
        f.give(&[dir], &entries);
    }
    // docs closes again: its listing is kept
    let docs = f.row("docs");
    f.run("file.preview", &[docs.erase()]);
    assert_eq!(f.x.counts(&f.e), (6, 6));
    f.x.set_filter(&mut f.e, "gate");
    f.x.sync(&mut f.e);
    // a folder that holds a match shows open, one that holds none leaves; a file that does not match leaves
    assert_eq!(
        f.lines(),
        [
            "v src",
            "    gateway.rs",
            "v docs",
            "    gate-order.md",
            "  gate.md"
        ]
    );
    assert_eq!(f.x.counts(&f.e), (3, 6));
    let head = f.x.head_now_value(&f.e);
    assert_eq!((head.found, head.of, head.filtering), (3, 6, true));
    // Esc is the empty text: every row is back, and docs is closed again
    f.x.set_filter(&mut f.e, "");
    f.x.sync(&mut f.e);
    assert_eq!(
        f.lines(),
        [
            "v src",
            "    gateway.rs",
            "    frame.rs",
            "> docs",
            "  gate.md",
            "  README.md"
        ]
    );
    assert!(!f.x.head_now_value(&f.e).filtering);
}

#[test]
fn the_changed_chip_shows_only_changed_files_and_their_folders() {
    let mut f = Fix::new(&[]);
    let mut d = item("d", true);
    d.git = "added".into();
    let mut m = item("m.rs", false);
    m.git = "modified".into();
    let mut ign = item("target", true);
    ign.git = "ignored".into();
    let all = vec![d, item("e", true), ign, m, item("n.rs", false)];
    f.x.listed(PathBuf::from(ROOT), Ok((all, 5)));
    f.x.sync(&mut f.e);
    assert_eq!(f.lines().len(), 5);
    f.x.toggle_changed();
    f.x.sync(&mut f.e);
    assert_eq!(f.lines(), ["> d  A", "  m.rs  M"]);
    assert!(f.x.head_now_value(&f.e).changed_on);
    f.x.toggle_changed();
    f.x.sync(&mut f.e);
    assert_eq!(f.lines().len(), 5);
    assert!(!f.x.head_now_value(&f.e).changed_on);
}

#[test]
fn show_all_asks_for_the_whole_folder_and_the_note_goes() {
    let mut f = Fix::new(&[]);
    f.x.take_wants();
    f.x.listed(
        PathBuf::from(ROOT),
        Ok((vec![item("a", false), item("b", false)], 4)),
    );
    f.x.sync(&mut f.e);
    let note = f.x.shown(&mut f.e)[2].clone();
    assert_eq!(note.kind, "more");
    assert_eq!(note.line(), "  2 more.");
    // the note's own command: the folder shows whole, and is asked for again
    f.x.show_all(PathBuf::from(ROOT));
    assert!(f.x.all().contains(Path::new(ROOT)));
    assert_eq!(f.x.take_wants(), vec![Want::List(PathBuf::from(ROOT))]);
    let whole = ["a", "b", "c", "d"].map(|n| item(n, false)).to_vec();
    f.x.listed(PathBuf::from(ROOT), Ok((whole, 4)));
    f.x.sync(&mut f.e);
    assert_eq!(f.lines(), ["  a", "  b", "  c", "  d"]);
}

#[test]
fn the_first_listing_is_skeleton_bars_and_the_head_says_so() {
    let mut e = engine();
    let x = Explorer::new(&mut e, PathBuf::from(ROOT));
    x.sync(&mut e);
    let rows = x.shown(&mut e);
    let kinds: Vec<&str> = rows.iter().map(|r| r.kind.as_str()).collect();
    assert_eq!(kinds, ["skeleton"; 3]);
    assert_eq!(
        rows.iter().map(|r| r.bar).collect::<Vec<_>>(),
        [92, 120, 74]
    );
    assert!(x.head_now_value(&e).listing);
    let f = Fix::new(&[("a", false)]);
    assert!(!f.x.head_now_value(&f.e).listing);
}

#[test]
fn the_head_follows_the_hub() {
    let mut f = Fix::new(&[("a", false)]);
    assert_eq!(f.x.head_now_value(&f.e).away, "");
    f.x.set_away("Hub not connected: no hub is running.");
    assert!(f.x.sync(&mut f.e), "a new head is a change to draw");
    assert_eq!(
        f.e.pull(f.x.head_now).away,
        "Hub not connected: no hub is running."
    );
    f.x.set_away("");
    assert!(f.x.sync(&mut f.e));
    assert_eq!(f.e.pull(f.x.head_now).away, "");
    assert!(!f.x.sync(&mut f.e), "nothing changed, nothing to draw");
}

#[test]
fn git_marks_show_on_rows_and_a_folder_takes_its_own() {
    let mut f = Fix::new(&[]);
    let mut m = item("m.rs", false);
    m.git = "modified".into();
    let mut d = item("d", true);
    d.git = "added".into();
    f.x.listed(PathBuf::from(ROOT), Ok((vec![d, m], 2)));
    f.x.sync(&mut f.e);
    assert_eq!(f.lines(), ["> d  A", "  m.rs  M"]);
}

// Proves: with the hub away the rows' marks are stale (the look shows them weaker), and fresh again when it is back.
#[test]
fn the_marks_of_an_away_hub_are_stale() {
    let mut f = Fix::new(&[]);
    let mut m = item("m.rs", false);
    m.git = "modified".into();
    let d = item("d", true);
    f.x.listed(PathBuf::from(ROOT), Ok((vec![d, m], 2)));
    for (away, stale) in [("", false), ("Hub not connected.", true), ("", false)] {
        f.x.set_away(away);
        f.x.sync(&mut f.e);
        let got: Vec<bool> = f.x.plan(&f.e).iter().map(|r| r.stale).collect();
        assert_eq!(got, [stale, stale], "{away:?}");
    }
}

#[test]
fn the_icons_of_a_row_are_in_the_look_set() {
    for name in ICONS {
        assert!(
            glitnir::icon::shapes(name).is_some(),
            "the look's set has no icon `{name}`"
        );
    }
    for file in ["a.rs", "b.md", "c.bin"] {
        assert!(ICONS.contains(&file_icon(file)), "{file}");
    }
}

#[test]
fn the_document_draws_a_row_per_entry_with_its_name_and_its_letter() {
    let mut f = Fix::new(&[]);
    let mut m = item("m.rs", false);
    m.git = "modified".into();
    f.x.listed(PathBuf::from(ROOT), Ok((vec![item("d", true), m], 2)));
    f.x.sync(&mut f.e);
    let at = mynd::Placement {
        window: 1,
        rect: mynd::LpRect::default(),
    };
    let inst = f.docs.open(&mut f.e, "explorer", f.x.args(), at).unwrap();
    let root = f.docs.root(inst).unwrap();
    // the part below the head depends on whether the folder is there
    f.docs.sync(&mut f.e);
    let list = f.docs.find(root, "list")[0];
    f.docs.set_window(&mut f.e, list, 0, 10);
    f.docs.sync(&mut f.e);
    // the head (the view's name and its buttons), then a row per entry with its name and its letter
    assert_eq!(
        f.docs.text(&mut f.e, root),
        "Explorer New file Filter More d m.rs M"
    );
}

#[test]
fn an_empty_end_slot_does_not_shift_the_row() {
    let mut f = Fix::new(&[("a.rs", false)]);
    let mut row = f.x.shown(&mut f.e)[0].clone();
    row.git = "modified".into();
    let bare = row.line();
    assert_eq!(bare, "  a.rs  M");
    // the slots are empty: the row is the row it was; a filled slot only adds after the name
    assert_eq!(
        (row.agents.as_str(), row.errors, row.git_age.as_str()),
        ("", 0, "")
    );
    row.agents = "C R".into();
    row.errors = 2;
    row.git_age = "2m".into();
    let full = row.line();
    assert!(full.starts_with("  a.rs"), "{full}");
    assert_eq!(full, "  a.rs  C R  !2  M 2m");
}

/// Every sequence of up to three steps leaves the Explorer in a state that holds its rules: each open or kept folder has
/// a state (and nothing else has one), no folder is open and kept at once, and no more than [`KEPT`] are kept.
#[test]
fn the_state_of_the_folders_follows_every_sequence_of_steps() {
    #[derive(Clone, Copy, Debug)]
    enum Step {
        Open(usize),
        Close(usize),
        Answer(usize),
        Fail(usize),
        Change,
        Resync,
        Collapse,
    }
    let dirs = ["a", "b"];
    let mut steps = vec![Step::Change, Step::Resync, Step::Collapse];
    for i in 0..dirs.len() {
        steps.extend([
            Step::Open(i),
            Step::Close(i),
            Step::Answer(i),
            Step::Fail(i),
        ]);
    }
    let mut seqs: Vec<Vec<Step>> = vec![vec![]];
    let mut last = seqs.clone();
    for _ in 0..3 {
        last = last
            .iter()
            .flat_map(|s| {
                steps.iter().map(move |st| {
                    let mut n = s.clone();
                    n.push(*st);
                    n
                })
            })
            .collect();
        seqs.extend(last.iter().cloned());
    }
    assert!(seqs.len() > 1_000);
    for seq in seqs {
        let mut f = Fix::new(&[("a", true), ("b", true)]);
        for st in &seq {
            match *st {
                Step::Open(i) => f.x.open_folder(at(&[dirs[i]])),
                Step::Close(i) => f.x.close_folder(&at(&[dirs[i]])),
                Step::Answer(i) => f.x.listed(at(&[dirs[i]]), Ok((vec![], 0))),
                Step::Fail(i) => f.x.listed(at(&[dirs[i]]), Err("gone".into())),
                Step::Change => f.x.changed(&[at(&["a"]).to_string_lossy().into_owned()]),
                Step::Resync => f.x.resync(),
                Step::Collapse => f.x.collapse_all(),
            }
            f.x.sync(&mut f.e);
            let x = &f.x;
            let files = x.files.borrow();
            assert!(x.open.contains(&PathBuf::from(ROOT)), "{seq:?}");
            assert!(x.kept.len() <= KEPT, "{seq:?}");
            assert!(x.kept.iter().all(|k| !x.open.contains(k)), "{seq:?}");
            for d in x.open.iter().chain(x.kept.iter()) {
                assert!(files.listed.contains_key(d), "{d:?} has no state: {seq:?}");
            }
            for d in files.listed.keys() {
                assert!(
                    x.open.contains(d) || x.kept.contains(d),
                    "{d:?} is listed but neither open nor kept: {seq:?}"
                );
            }
        }
    }
}
