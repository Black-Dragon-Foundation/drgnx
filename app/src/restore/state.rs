//! What a start and a change of the project make of the remembered places. Nothing here reads a file or draws.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use skra::places::{Away, Change, Closed, Frame, Inside, Tab, Whole, Window, WindowNo};

use super::layout::each_tab;

/// So many closed tabs of a window are kept.
#[cfg(test)]
const KEEP: usize = 20;
/// After so many starts in a row that did not prove to be good, no file is read before the user opens it.
const TRIES_MOST: u8 = 2;

/// Why a start has nothing to bring back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fresh {
    /// No drgnx ran here before.
    Never,
    /// What was remembered cannot be read. The start page says so.
    Damaged,
    /// The folder of the places cannot be used: this run remembers nothing.
    NoFolder,
}

/// How far the start is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Start {
    /// The places are not read yet.
    #[default]
    Reading,
    Fresh(Fresh),
    /// The window that they say is made.
    Making,
    /// The files of the tabs that show are read and drawn. When that ends the process, the next start knows it.
    Filling,
    /// Two starts did not come through that: each file waits for the user.
    Held,
    /// What was brought back did no harm.
    Good,
}

/// What the start hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// The places were read, or there is nothing to bring back.
    Read(Option<Fresh>),
    /// The window is there. READS: files are read for it. HELD: its files wait for the user.
    Made { reads: bool, held: bool },
    /// Each file that the start read was parsed and drawn, or the user opened each one that waited.
    Proved,
    /// The user wants all files now.
    Released,
}

impl Start {
    /// The state after HEARD. What does not belong to a state changes nothing.
    pub(crate) fn next(self, heard: Heard) -> Start {
        match (self, heard) {
            (Start::Reading, Heard::Read(None)) => Start::Making,
            (Start::Reading, Heard::Read(Some(why))) => Start::Fresh(why),
            (Start::Making, Heard::Made { held: true, .. }) => Start::Held,
            (Start::Making, Heard::Made { reads: true, .. }) => Start::Filling,
            (Start::Making, Heard::Made { .. }) => Start::Good,
            (Start::Filling | Start::Held, Heard::Proved) => Start::Good,
            (Start::Held, Heard::Released) => Start::Filling,
            (state, _) => state,
        }
    }
}

/// What the user asked the start to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum How {
    /// The window of the last time.
    AsLeft,
    /// The setting `start.show` says the start page.
    StartPage,
    /// `drgnx FOLDER`: this project, as it was.
    Folder(PathBuf),
    /// `drgnx FILE`, with the project of the file: the window of the last time, and with none that project as it was.
    File(PathBuf),
}

/// The window that a start opens, and the changes that make the places so.
#[derive(Clone, Debug)]
pub(crate) struct Begin {
    pub window: Window,
    /// The other windows of the same project, which the start makes after the first one.
    pub more: Vec<Window>,
    pub changes: Vec<Change>,
    /// No file is read before the user opens it.
    pub held: bool,
}

/// The entry of the project ROOT with WINDOWS put to what is away for it already. Windows that go together, at the one time
/// NOW_MS, have one act.
fn away_with(whole: &Whole, root: &Path, windows: Vec<Window>, now_ms: u64) -> Change {
    let was = whole.away_of(root);
    let mut out: Vec<Closed> = was.map(|a| a.windows.clone()).unwrap_or_default();
    let last = out.iter().map(|c| c.act).max().unwrap_or(0);
    let together = was.is_some_and(|a| a.last_ms == now_ms);
    let act = if together { last } else { last + 1 };
    out.extend(windows.into_iter().map(|window| Closed { window, act }));
    Change::Away(Away {
        root: root.to_path_buf(),
        windows: out,
        last_ms: now_ms,
    })
}

/// The change that puts WINDOW, which closes while others stay, away with its project; none for one with no project.
pub(crate) fn closed_alone(whole: &Whole, window: Window, now_ms: u64) -> Option<Change> {
    let root = window.inside.root.clone()?;
    Some(away_with(whole, &root, vec![window], now_ms))
}

/// The last KEEP (`recent.closed-tabs`) of TABS.
fn newest(mut tabs: Vec<Tab>, keep: usize) -> Vec<Tab> {
    let more = tabs.len().saturating_sub(keep);
    tabs.drain(..more);
    tabs
}

/// The tabs of INSIDE as closed ones, behind those that were closed.
fn as_closed(inside: &Inside, keep: usize) -> Vec<Tab> {
    let open = inside.tabs().count() - inside.closed.len();
    let tabs = inside.closed.iter().chain(inside.tabs().take(open));
    let mut tabs: Vec<Tab> = tabs.cloned().collect();
    tabs.iter_mut().for_each(|t| t.preview = false);
    newest(tabs, keep)
}

/// The window WINDOW shows the project ROOT now: the changes, and what is in it.
pub(crate) fn change_root(
    whole: &Whole,
    window: &Window,
    root: &Path,
    now_ms: u64,
    keep: usize,
) -> (Vec<Change>, Inside) {
    let mut changes = Vec::new();
    if let Some(old) = &window.inside.root {
        changes.push(away_with(whole, old, vec![window.clone()], now_ms));
    }
    let away = whole.away_of(root);
    // the windows that went together last come back first, in their order
    let last = away.and_then(|a| a.windows.iter().map(|c| c.act).max());
    let mut back = away.into_iter().flat_map(|a| &a.windows);
    let back = back.find(|c| Some(c.act) == last);
    let inside = match (&window.inside.root, back) {
        (Some(_), None) => Inside {
            root: Some(root.to_path_buf()),
            ..Inside::default()
        },
        (Some(_), Some(kept)) => kept.window.inside.clone(),
        // tabs of files that belong to no project: they stay with the first project that the window opens
        (None, None) => Inside {
            root: Some(root.to_path_buf()),
            ..window.inside.clone()
        },
        (None, Some(kept)) => {
            let mut inside = kept.window.inside.clone();
            inside.closed.extend(as_closed(&window.inside, keep));
            inside.closed = newest(inside.closed, keep);
            inside
        }
    };
    if let (Some(away), Some(kept)) = (away, back) {
        let mut left = away.clone();
        left.windows.retain(|c| c.window.no != kept.window.no);
        changes.push(if left.windows.is_empty() {
            Change::Back {
                root: root.to_path_buf(),
            }
        } else {
            Change::Away(left)
        });
    }
    changes.push(Change::Inside {
        window: window.no,
        inside: Box::new(inside.clone()),
    });
    (changes, inside)
}

/// WINDOW shows the start page now: its project is away, and tabs with no project are closed ones.
pub(crate) fn leave(
    whole: &Whole,
    window: &Window,
    now_ms: u64,
    keep: usize,
) -> (Vec<Change>, Inside) {
    let mut changes = Vec::new();
    let inside = match &window.inside.root {
        Some(root) => {
            changes.push(away_with(whole, root, vec![window.clone()], now_ms));
            Inside::default()
        }
        None => Inside {
            closed: as_closed(&window.inside, keep),
            ..Inside::default()
        },
    };
    changes.push(Change::Inside {
        window: window.no,
        inside: Box::new(inside.clone()),
    });
    (changes, inside)
}

/// The window that a start opens after WHOLE, as HOW says.
pub(crate) fn begin(whole: &Whole, how: &How, now_ms: u64, keep: usize) -> Begin {
    let front = whole.front.and_then(|f| whole.window(f));
    let front = front.or(whole.windows.first()).cloned();
    let mut window = front.unwrap_or_else(|| Window {
        no: WindowNo(whole.next.max(1)),
        frame: Frame::default(),
        inside: Inside::default(),
    });
    let mut now = whole.clone();
    let mut changes = Vec::new();
    let mut put = |now: &mut Whole, more: Vec<Change>| {
        more.iter().for_each(|c| now.apply(c));
        changes.extend(more);
    };
    // one project is open at a time: the other windows of the front one's project come back, the rest wait with theirs
    let again = matches!(how, How::AsLeft | How::File(_));
    let mut more: Vec<Window> = Vec::new();
    let mut others: BTreeMap<PathBuf, Vec<Window>> = BTreeMap::new();
    for w in whole.windows.iter().filter(|w| w.no != window.no) {
        if again && w.inside.root.is_some() && w.inside.root == window.inside.root {
            more.push(w.clone());
            continue;
        }
        if let Some(root) = &w.inside.root {
            others.entry(root.clone()).or_default().push(w.clone());
        }
        put(&mut now, vec![Change::Gone(w.no)]);
    }
    for (root, windows) in others {
        let away = away_with(&now, &root, windows, now_ms);
        put(&mut now, vec![away]);
    }
    let root = match how {
        How::Folder(root) => Some(root),
        How::File(root) if window.inside.root.is_none() => Some(root),
        How::File(_) | How::AsLeft | How::StartPage => None,
    };
    if *how == How::StartPage {
        let (more, inside) = leave(&now, &window, now_ms, keep);
        put(&mut now, more);
        window.inside = inside;
    } else if let Some(root) = root.filter(|r| window.inside.root.as_ref() != Some(*r)) {
        let (more, inside) = change_root(&now, &window, root, now_ms, keep);
        put(&mut now, more);
        window.inside = inside;
    }
    let held = whole.tries >= TRIES_MOST;
    if held {
        each_tab(&mut window.inside, |t| t.held = true);
        let inside = Box::new(window.inside.clone());
        let window = window.no;
        put(&mut now, vec![Change::Inside { window, inside }]);
        for other in &mut more {
            each_tab(&mut other.inside, |t| t.held = true);
            let inside = Box::new(other.inside.clone());
            let window = other.no;
            put(&mut now, vec![Change::Inside { window, inside }]);
        }
    }
    Begin {
        window,
        more,
        changes,
        held,
    }
}

/// The project ROOT is forgotten: what is away for it goes, and so do the closed tabs of the open windows that show it.
pub(crate) fn forget_root(whole: &Whole, root: &Path) -> Vec<Change> {
    let mut out = Vec::new();
    if whole.away_of(root).is_some() {
        out.push(Change::Back {
            root: root.to_path_buf(),
        });
    }
    out.extend(no_closed(whole, |w| w.inside.root.as_deref() == Some(root)));
    out
}

/// All that is not open now is forgotten.
pub(crate) fn forget_all(whole: &Whole) -> Vec<Change> {
    let away = whole.away.iter().map(|a| Change::Back {
        root: a.root.clone(),
    });
    away.chain(no_closed(whole, |_| true))
        .chain([Change::Ran(Vec::new())])
        .collect()
}

/// The windows that WHICH names have no closed tabs any more.
fn no_closed(whole: &Whole, which: impl Fn(&Window) -> bool) -> Vec<Change> {
    let windows = whole.windows.iter();
    windows
        .filter(|w| !w.inside.closed.is_empty() && which(w))
        .map(|w| Change::Inside {
            window: w.no,
            inside: Box::new(Inside {
                closed: Vec::new(),
                ..w.inside.clone()
            }),
        })
        .collect()
}

/// How many closed projects and closed tabs WHOLE has.
pub(crate) fn counts(whole: &Whole) -> (usize, usize) {
    let closed = whole.windows.iter().map(|w| w.inside.closed.len()).sum();
    (whole.away.len(), closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use skra::places::{Ended, Kept, Layout, Node, Path as Place, Shows, TabNo};

    fn tab(no: u64) -> Tab {
        Tab {
            no: TabNo(no),
            kind: "file".to_owned(),
            shows: Shows::File(Place::In(format!("{no}.rs").into())),
            preview: false,
            title: None,
            held: false,
            view: Kept::Nothing,
        }
    }

    fn window(no: u64, root: Option<&str>, tabs: &[u64]) -> Window {
        Window {
            no: WindowNo(no),
            frame: Frame::default(),
            inside: Inside {
                root: root.map(PathBuf::from),
                layout: Layout {
                    tree: Node::Tile {
                        tabs: tabs.iter().map(|n| tab(*n)).collect(),
                        active: Some(0),
                    },
                    ..Layout::default()
                },
                ..Inside::default()
            },
        }
    }

    fn tabs(inside: &Inside) -> Vec<u64> {
        inside.tabs().map(|t| t.no.0).collect()
    }

    fn whole(windows: Vec<Window>) -> Whole {
        Whole {
            windows,
            next: 100,
            ..Whole::default()
        }
    }

    /// What a start after WHOLE opens, and the places after it.
    fn start(whole: &Whole, how: &How) -> (Window, Whole) {
        let begin = begin(whole, how, 1, KEEP);
        let mut now = whole.clone();
        begin.changes.iter().for_each(|c| now.apply(c));
        (begin.window, now)
    }

    #[test]
    fn a_start_opens_the_window_of_the_last_time() {
        let was = whole(vec![window(1, Some("/a"), &[2, 3])]);
        let (w, now) = start(&was, &How::AsLeft);
        assert_eq!(w, was.windows[0]);
        assert_eq!(now, was, "nothing is written for it");
    }

    #[test]
    fn the_other_windows_wait_with_their_projects() {
        let mut was = whole(vec![
            window(1, Some("/a"), &[2]),
            window(3, Some("/b"), &[4]),
            window(5, Some("/b"), &[6]),
        ]);
        was.front = Some(WindowNo(1));
        let (w, now) = start(&was, &How::AsLeft);
        assert_eq!(w.no, WindowNo(1));
        assert_eq!(now.windows.len(), 1);
        let away = now.away_of(Path::new("/b")).expect("it is away");
        assert_eq!(away.windows.len(), 2);
        assert_eq!(away.windows[0].act, away.windows[1].act);
    }

    #[test]
    fn the_other_windows_of_the_project_come_back_with_it() {
        let mut was = whole(vec![
            window(1, Some("/a"), &[2]),
            window(3, Some("/a"), &[4]),
            window(5, Some("/b"), &[6]),
        ]);
        was.front = Some(WindowNo(1));
        let begun = begin(&was, &How::AsLeft, 0, 20);
        assert_eq!(begun.window.no, WindowNo(1));
        assert_eq!(
            begun.more.iter().map(|w| w.no).collect::<Vec<_>>(),
            [WindowNo(3)]
        );
    }

    #[test]
    fn a_folder_of_another_project_comes_back_as_it_was() {
        let was = whole(vec![window(1, Some("/a"), &[2])]);
        let (w, b) = start(&was, &How::Folder("/b".into()));
        assert_eq!(w.inside.root.as_deref(), Some(Path::new("/b")));
        assert!(tabs(&w.inside).is_empty());
        let (w, a) = start(&b, &How::Folder("/a".into()));
        assert_eq!(tabs(&w.inside), [2]);
        assert!(a.away_of(Path::new("/a")).is_none());
        assert!(a.away_of(Path::new("/b")).is_some());
    }

    #[test]
    fn a_file_opens_beside_what_was_there() {
        let was = whole(vec![window(1, Some("/a"), &[2])]);
        let (w, _) = start(&was, &How::File("/b".into()));
        assert_eq!(w.inside.root.as_deref(), Some(Path::new("/a")));
        let (w, _) = start(&Whole::default(), &How::File("/b".into()));
        assert_eq!(w.inside.root.as_deref(), Some(Path::new("/b")));
    }

    #[test]
    fn the_start_page_loses_no_place() {
        let was = whole(vec![window(1, Some("/a"), &[2])]);
        let (w, now) = start(&was, &How::StartPage);
        assert_eq!(w.inside, Inside::default());
        let (w, _) = start(&now, &How::Folder("/a".into()));
        assert_eq!(tabs(&w.inside), [2]);
    }

    #[test]
    fn tabs_with_no_project_go_with_the_first_one() {
        let loose = window(1, None, &[2]);
        let was = whole(vec![loose.clone()]);
        let (_, inside) = change_root(&was, &loose, Path::new("/a"), 1, KEEP);
        assert_eq!(tabs(&inside), [2]);
        // a project that has a place of its own gets them as closed ones
        let mut was = was;
        was.apply(&away_with(
            &was.clone(),
            Path::new("/a"),
            vec![window(7, Some("/a"), &[8])],
            1,
        ));
        let (_, inside) = change_root(&was, &loose, Path::new("/a"), 1, KEEP);
        assert_eq!(tabs(&inside), [8, 2]);
        assert_eq!(inside.closed.len(), 1);
    }

    #[test]
    fn after_two_tries_each_file_waits_for_the_user() {
        let mut was = whole(vec![window(1, Some("/a"), &[2, 3])]);
        was.tries = 1;
        assert!(!begin(&was, &How::AsLeft, 1, KEEP).held);
        was.tries = 2;
        let (w, now) = start(&was, &How::AsLeft);
        assert!(w.inside.tabs().all(|t| t.held));
        assert!(now.windows[0].inside.tabs().all(|t| t.held));
        // a normal end after it: only the marks of the tabs are left
        let mut now = now;
        now.apply(&Change::Ended(Ended::Quit));
        assert!(!begin(&now, &How::AsLeft, 1, KEEP).held);
    }

    #[test]
    fn a_forgotten_project_leaves_nothing() {
        let mut w = window(1, Some("/a"), &[2]);
        w.inside.closed = vec![tab(3)];
        let mut now = whole(vec![w]);
        now.apply(&away_with(
            &now.clone(),
            Path::new("/b"),
            vec![window(7, Some("/b"), &[8])],
            1,
        ));
        now.ran = vec!["edit.copy".to_owned()];
        let mut one = now.clone();
        for c in forget_root(&now, Path::new("/b")) {
            one.apply(&c);
        }
        assert!(one.away.is_empty());
        assert_eq!(tabs(&one.windows[0].inside), [2, 3]);
        for c in forget_all(&now) {
            now.apply(&c);
        }
        assert_eq!(counts(&now), (0, 0));
        assert!(now.ran.is_empty());
        assert_eq!(tabs(&now.windows[0].inside), [2]);
    }

    #[test]
    fn the_start_goes_one_way() {
        let read = Start::Reading.next(Heard::Read(None));
        let made = Heard::Made {
            reads: true,
            held: false,
        };
        assert_eq!(read.next(made), Start::Filling);
        assert_eq!(read.next(made).next(Heard::Proved), Start::Good);
        let held = read.next(Heard::Made {
            reads: false,
            held: true,
        });
        assert_eq!(held, Start::Held);
        assert_eq!(held.next(Heard::Released), Start::Filling);
        assert_eq!(Start::Good.next(Heard::Released), Start::Good);
    }
}
