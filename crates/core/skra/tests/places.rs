//! The log of the remembered places: what a crash, a damage, a full disk and another version leave, and what a delete
//! leaves in the bytes.
//!
//! test-pattern: real files in the sandbox's temp HOME; a crash is a file that is cut, a full disk is a write that is
//! refused (`refuse_writes_under`). Nothing waits.

use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use skra::places::{
    Agent, Agents, Away, Basis, BottomSide, Change, Clipboard, Closed, Ended, Explorer, FORMAT,
    Found, Frame, History, Id, Inside, Kept, Layout, LeftSide, Node, PROJECTS_AWAY, PROJECTS_MOST,
    Panel, Path as At, Piece, Place, PlacesLog, Review, RightSide, Shape, Shows, Side, Size, Spot,
    Step, Tab, TabNo, Value, WINDOWS_AWAY, What, Whole, Window, WindowNo, WorkView,
};
use skra::{DocId, EventId, WriterId, pieces::PieceId, refuse_writes_under};

fn folder(sb: &raun::Sandbox) -> PathBuf {
    sb.home().join("state/windows")
}

fn event(seq: u64) -> EventId {
    EventId {
        writer: WriterId([7; 16]),
        seq,
    }
}

fn place(line: u32) -> Kept {
    let spot = |line, col| Spot {
        line,
        col,
        byte: u64::from(line) * 40,
    };
    Kept::Text(Place {
        basis: Basis::File {
            size: 1 << 40,
            mtime_ns: u64::MAX,
        },
        top: spot(line, 0),
        left: 3,
        selections: vec![(spot(line, 1), spot(line + 2, 9)), (spot(9, 9), spot(9, 9))],
        folds: vec![(1, 4), (20, 90)],
        wrap: Some(true),
        zoom: Some(1.25),
    })
}

fn tab(no: u64, shows: Shows, view: Kept) -> Tab {
    Tab {
        no: TabNo(no),
        kind: "text".into(),
        shows,
        preview: no.is_multiple_of(2),
        title: Some(format!("tab {no}")),
        held: no.is_multiple_of(3),
        view,
    }
}

fn file(no: u64, path: &str) -> Tab {
    tab(no, Shows::File(At::In(path.into())), place(no as u32))
}

/// What is in a window with the project ROOT: each kind of a tab, of a view and of a value is there.
fn inside(root: &str, first: u64) -> Inside {
    let step = |what| Step {
        file: At::In("src/a.rs".into()),
        what,
    };
    let history = History {
        file: Some(At::At("/etc/hosts".into())),
        chosen: Some(step(What::Run(event(1)))),
        mode: 2,
        open: vec![
            step(What::Step(event(2))),
            step(What::Saved(3)),
            step(What::Branch(4)),
            step(What::Gap(5)),
            step(What::Tests(6)),
            step(What::Commit("abc123".into())),
            step(What::Deleted),
        ],
        under: match place(7) {
            Kept::Text(place) => Some(place),
            _ => None,
        },
    };
    let extension = Kept::Extension {
        id: "org.example.tree".into(),
        version: 3,
        values: vec![
            ("depth".into(), Value::Number(-4)),
            ("flat".into(), Value::Is(true)),
            ("node".into(), Value::Id(Id::new("n-1_a.b").unwrap())),
            ("at".into(), Value::File(At::In("x/y".into()))),
        ],
    };
    let page = |kind: &str, key: Option<&str>| Shows::Page {
        kind: kind.into(),
        key: key.map(str::to_owned),
    };
    let tile = |tabs: Vec<Tab>| Node::Tile {
        active: Some(tabs.len() as u32 - 1),
        tabs,
    };
    let clip = |chosen| {
        Kept::Clipboard(Clipboard {
            chosen: Some(chosen),
            filter: 3,
            here: true,
        })
    };
    Inside {
        root: Some(root.into()),
        layout: Layout {
            tree: Node::Split {
                row: true,
                parts: vec![
                    tile(vec![
                        file(first, "src/a.rs"),
                        tab(
                            first + 1,
                            Shows::Text(DocId(9)),
                            Kept::Text(Place {
                                basis: Basis::Journal { event: event(5) },
                                top: Spot::default(),
                                left: 0,
                                selections: Vec::new(),
                                folds: Vec::new(),
                                wrap: None,
                                zoom: None,
                            }),
                        ),
                    ]),
                    Node::Split {
                        row: false,
                        parts: vec![
                            tile(vec![
                                tab(
                                    first + 2,
                                    page("clipboard", None),
                                    clip(Piece::Kept(PieceId([3; 16]))),
                                ),
                                tab(
                                    first + 9,
                                    page("review", Some("s-1")),
                                    Kept::Review(Review {
                                        chosen: Some("src/a.rs".into()),
                                        groups: vec![(2, true), (4, false)],
                                        all: true,
                                        text: true,
                                        top: 12,
                                    }),
                                ),
                                tab(
                                    first + 3,
                                    page("history", Some("k")),
                                    Kept::History(history),
                                ),
                            ]),
                            Node::Tile {
                                tabs: Vec::new(),
                                active: None,
                            },
                        ],
                        weights: vec![0.25, 0.75],
                    },
                ],
                weights: vec![0.5, 0.5],
            },
            active: 1,
            full: Some(1),
            focus: Side::Right,
            left: LeftSide {
                place: Some("files".into()),
                shown: true,
                width: 248,
            },
            right: RightSide {
                panel: "agent".into(),
                shown: false,
                width: 392,
                keys: vec![("agent".into(), "s-1".into())],
            },
            bottom: BottomSide {
                tabs: vec![tab(
                    first + 4,
                    Shows::Output {
                        channel: "build".into(),
                    },
                    extension,
                )],
                active: Some(0),
                shown: true,
                height: 240,
            },
            bars_hidden: true,
            name: Some("review".into()),
        },
        closed: vec![tab(
            first + 5,
            Shows::Conversation("s-9".into()),
            clip(Piece::Deleted(DocId(1), event(8))),
        )],
        explorer: Kept::Explorer(Explorer {
            open: vec![At::In("src".into()), At::In("".into())],
            chosen: Some(At::In("src/a.rs".into())),
            scroll: 130.5,
            changed_only: true,
        }),
        agents: Kept::Agents(Agents {
            chosen: Some(Agent::Session("s-1".into())),
            open: vec![1, 3],
            drawer: true,
            tops: vec![("s-1".into(), "e-7".into())],
            drafts: vec![("s-1".into(), DocId(77))],
        }),
        work: Kept::Work(WorkView {
            board: true,
            detail: true,
            chosen: Some("task:bl-a".into()),
            root: Some("task:bl-r".into()),
            open: vec!["task:bl-r".into(), "task:bl-a".into()],
        }),
    }
}

fn window(no: u64, root: &str) -> Window {
    Window {
        no: WindowNo(no),
        frame: Frame {
            size: Size { w: 1200, h: 800 },
            shape: Shape::Maximised,
            display: Some("DP-1".into()),
            zoom: Some(0.5),
        },
        inside: inside(root, no * 100),
    }
}

fn away(root: &str, windows: &[u64]) -> Away {
    Away {
        root: root.into(),
        windows: windows
            .iter()
            .map(|no| Closed {
                window: window(*no, root),
                act: 4,
            })
            .collect(),
        last_ms: 1_000,
    }
}

fn all() -> Whole {
    Whole {
        windows: vec![window(1, "/work/aurora")],
        away: vec![away("/work/demo", &[2, 3])],
        front: Some(WindowNo(1)),
        ran: vec!["file.save".into(), "tab.close".into()],
        session: Some("d-1".into()),
        tries: 1,
        ended: Some(Ended::Desktop),
        next: 400,
    }
}

/// Read the folder: what is remembered.
fn places(b: &saman::Blocking, dir: &Path) -> Found {
    PlacesLog::open(b, dir).expect("the folder reads").found
}

fn found(w: &Whole) -> Found {
    Found::Places(Box::new(w.clone()))
}

fn files(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = eitri::fs::read_dir(b, dir)
        .expect("the folder")
        .map(|e| e.expect("an entry").path())
        .collect();
    out.sort();
    out
}

fn bytes_have(b: &saman::Blocking, dir: &Path, text: &str) -> bool {
    files(b, dir).iter().any(|p| {
        eitri::fs::read(b, p)
            .expect("a file reads")
            .windows(text.len())
            .any(|w| w == text.as_bytes())
    })
}

/// A log with NOW, and each of CHANGES as a group of its own: what is known after each one, the first is NOW.
fn written(b: &saman::Blocking, dir: &Path, now: Whole, changes: &[Change]) -> Vec<Whole> {
    let mut log = PlacesLog::open(b, dir).expect("the folder").log;
    log.anew(b, &now).expect("a new file");
    let mut out = vec![now];
    for c in changes {
        let mut next = out[out.len() - 1].clone();
        next.apply(c);
        log.write(b, std::slice::from_ref(c), &next, false)
            .expect("a group");
        out.push(next);
    }
    out
}

fn some_changes() -> Vec<Change> {
    vec![
        Change::View {
            tab: TabNo(100),
            view: place(5_000),
        },
        Change::Inside {
            window: WindowNo(1),
            inside: Box::new(inside("/work/other", 500)),
        },
        Change::Panel {
            window: WindowNo(1),
            panel: Panel::Explorer,
            view: Kept::Nothing,
        },
        Change::Good,
    ]
}

#[test]
fn all_comes_back_after_a_start_and_only_the_user_can_read_it() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        assert_eq!(places(b, &dir), Found::Never);
        written(b, &dir, all(), &[]);
        assert_eq!(places(b, &dir), found(&all()));
        let mode = |p: &Path| eitri::fs::metadata(b, p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&files(b, &dir)[0]), 0o600);
    })
    .unwrap();
}

#[test]
fn each_change_comes_back() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut changes = some_changes();
        changes.extend([
            Change::Frame {
                window: WindowNo(1),
                frame: Frame {
                    shape: Shape::FullScreen,
                    ..Frame::default()
                },
            },
            Change::Panel {
                window: WindowNo(1),
                panel: Panel::Agents,
                view: Kept::Agents(Agents {
                    chosen: Some(Agent::Group(2)),
                    ..Agents::default()
                }),
            },
            Change::Away(away("/work/third", &[7])),
            Change::Back {
                root: "/work/demo".into(),
            },
            Change::Ran(vec!["tab.open-closed".into()]),
            Change::Trying(2),
            Change::Next(900),
            Change::Session(None),
            Change::Ended(Ended::Quit),
            Change::Front(None),
            Change::Gone(WindowNo(1)),
        ]);
        let states = written(b, &dir, all(), &changes);
        for (i, pair) in states.windows(2).enumerate() {
            assert_ne!(pair[0], pair[1], "{:?} changes nothing", changes[i]);
        }
        assert_eq!(places(b, &dir), found(&states[states.len() - 1]));
    })
    .unwrap();
}

// Proves: whatever byte a crash ends the file at, the state is the one after the last whole group, and never a mix.
#[test]
fn a_cut_at_each_byte_leaves_the_last_whole_group() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let states = written(b, &dir, all(), &some_changes());
        let name = files(b, &dir).remove(0);
        let bytes = eitri::fs::read(b, &name).unwrap();
        let mut at = 0;
        let mut ends = Vec::new();
        while let Some((_, n)) = skra::unframe(&bytes[at..]) {
            at += n;
            ends.push(at);
        }
        // the head, the whole, and a frame for each change
        assert_eq!(ends.len(), 1 + states.len());
        let other = sb.home().join("cut");
        for len in 0..=bytes.len() {
            eitri::fs::create_dir_all(b, &other).unwrap();
            eitri::fs::write(b, other.join("00000001.places"), &bytes[..len]).unwrap();
            let whole = ends.iter().filter(|e| **e <= len).count();
            let want = match whole.checked_sub(2) {
                Some(n) => found(&states[n]),
                None => Found::Damaged,
            };
            assert_eq!(places(b, &other), want, "cut at {len}");
            eitri::fs::remove_dir_all(b, &other).unwrap();
        }
    })
    .unwrap();
}

#[test]
fn a_damaged_group_ends_the_reading_and_the_next_file_is_whole() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let states = written(b, &dir, all(), &some_changes());
        let name = files(b, &dir).remove(0);
        let mut bytes = eitri::fs::read(b, &name).unwrap();
        let mut at = 0;
        for _ in 0..3 {
            at += skra::unframe(&bytes[at..]).unwrap().1;
        }
        // in the second group
        bytes[at + 20] ^= 0xff;
        eitri::fs::write(b, &name, &bytes).unwrap();
        let mut read = PlacesLog::open(b, &dir).unwrap();
        assert_eq!(read.found, found(&states[1]));
        assert!(read.cut > 0, "nothing was cut");
        // what comes after it is not behind the damage
        let mut now = states[1].clone();
        now.apply(&Change::Next(5_000));
        read.log
            .write(b, &[Change::Next(5_000)], &now, true)
            .unwrap();
        assert_eq!(places(b, &dir), found(&now));
        assert_eq!(files(b, &dir).len(), 1);
    })
    .unwrap();
}

// Proves: a crash after the new file has its name, and before the old one goes, leaves the newer state.
#[test]
fn of_two_files_the_higher_whole_one_counts() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        written(b, &dir, all(), &[]);
        let old = files(b, &dir).remove(0);
        let bytes = eitri::fs::read(b, &old).unwrap();
        let mut now = all();
        now.next = 1_234;
        written(b, &dir, now.clone(), &[]);
        let new = files(b, &dir).remove(0);
        assert_ne!(new, old);
        eitri::fs::write(b, &old, &bytes).unwrap();
        assert_eq!(places(b, &dir), found(&now));
        // the new one has no whole state: the old one counts
        let half = eitri::fs::read(b, &new).unwrap();
        eitri::fs::write(b, &new, &half[..half.len() / 2]).unwrap();
        assert_eq!(places(b, &dir), found(&all()));
    })
    .unwrap();
}

#[test]
fn a_full_disk_loses_nothing_once_it_is_free() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let states = written(b, &dir, all(), &some_changes());
        let before = states[states.len() - 1].clone();
        let mut read = PlacesLog::open(b, &dir).unwrap();
        read.log.anew(b, &before).unwrap();
        let (one, two) = (
            Change::Next(7_000),
            Change::View {
                tab: TabNo(500),
                view: place(77),
            },
        );
        let mut now = before.clone();
        now.apply(&one);
        refuse_writes_under(&dir, Some(ErrorKind::StorageFull));
        let said = read.log.write(b, std::slice::from_ref(&one), &now, true);
        assert!(said.is_err(), "the full disk said nothing");
        assert_eq!(places(b, &dir), found(&before));
        refuse_writes_under(&dir, None);
        // the next write has the change that was refused, too
        now.apply(&two);
        read.log
            .write(b, std::slice::from_ref(&two), &now, true)
            .unwrap();
        assert_eq!(places(b, &dir), found(&now));
    })
    .unwrap();
}

#[test]
fn a_file_of_a_newer_format_is_not_touched() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let mut newer = PlacesLog::open_as(b, &dir, FORMAT + 1).unwrap().log;
        newer.anew(b, &all()).unwrap();
        let name = files(b, &dir).remove(0);
        let bytes = eitri::fs::read(b, &name).unwrap();
        let mut read = PlacesLog::open(b, &dir).unwrap();
        assert_eq!(read.found, Found::Never);
        let mut now = all();
        now.next = 9_999;
        read.log.anew(b, &now).unwrap();
        read.log.forget(b, &now).unwrap();
        assert_eq!(eitri::fs::read(b, &name).unwrap(), bytes);
        assert_eq!(places(b, &dir), found(&now), "it reads its own file");
    })
    .unwrap();
}

// Proves: after an update the places are there, a return to the version before finds them too, and the last work wins.
#[test]
fn an_update_and_the_way_back_keep_the_places() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let old = FORMAT;
        let new = FORMAT + 1;
        let open = |format| PlacesLog::open_as(b, &dir, format).unwrap();
        written(b, &dir, all(), &[]);
        // the update reads them, and works on
        let mut read = open(new);
        assert_eq!(read.found, found(&all()));
        let mut now = all();
        now.next = 2_000;
        read.log.anew(b, &now).unwrap();
        drop(read);
        // it goes back before a normal end: the file of the old version is still there
        let mut read = open(old);
        assert_eq!(read.found, found(&all()));
        let mut back = all();
        back.next = 3_000;
        read.log.anew(b, &back).unwrap();
        drop(read);
        // the update again: the last work wins
        let mut read = open(new);
        assert_eq!(read.found, found(&back));
        read.log.anew(b, &back).unwrap();
        assert_eq!(open(new).found, found(&back));
    })
    .unwrap();
}

// Proves: the file that the version before wrote (c78: the format before) is byte for byte there after many starts of
// this one, so a way back finds its windows and tabs; forward again takes what was done there; and a forget leaves
// nothing for a way back.
#[test]
fn a_way_back_after_many_starts_finds_the_places() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let before = FORMAT - 1;
        let open_before = || PlacesLog::open_as(b, &dir, before).unwrap();
        open_before().log.anew(b, &all()).unwrap();
        let name = files(b, &dir).remove(0);
        let bytes = eitri::fs::read(b, &name).unwrap();
        let mut now = all();
        for next in [2_000, 2_001, 2_002] {
            now.next = next;
            let mut read = PlacesLog::open(b, &dir).unwrap();
            read.log.anew(b, &now).unwrap();
        }
        assert_eq!(eitri::fs::read(b, &name).unwrap(), bytes);
        let mut read = open_before();
        assert_eq!(read.found, found(&all()));
        let mut back = all();
        back.next = 3_000;
        read.log.anew(b, &back).unwrap();
        drop(read);
        // forward again: the newer state, and the next way back finds it too
        let mut read = PlacesLog::open(b, &dir).unwrap();
        assert_eq!(read.found, found(&back));
        read.log.anew(b, &back).unwrap();
        assert_eq!(open_before().found, found(&back));
        assert_eq!(files(b, &dir).len(), 2);
        read.log.forget(b, &now).unwrap();
        assert_eq!(open_before().found, Found::Never);
    })
    .unwrap();
}

#[test]
fn the_windows_of_a_project_that_is_away_come_back_equal() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let gone = away("/work/aurora", &[5, 6]);
        let states = written(b, &dir, Whole::default(), &[Change::Away(gone.clone())]);
        let Found::Places(now) = places(b, &dir) else {
            panic!("nothing came back");
        };
        assert_eq!(*now, states[1]);
        assert_eq!(now.away_of(Path::new("/work/aurora")), Some(&gone));
    })
    .unwrap();
}

#[test]
fn the_oldest_projects_and_windows_go_first() {
    let mut now = Whole::default();
    let many: Vec<u64> = (0..WINDOWS_AWAY as u64 + 2).collect();
    now.apply(&Change::Away(away("/work/0", &many)));
    assert!(now.keep(PROJECTS_AWAY, WINDOWS_AWAY));
    assert_eq!(now.away[0].windows.len(), WINDOWS_AWAY);
    assert_eq!(now.away[0].windows[0].window.no, WindowNo(2));
    for n in 1..=PROJECTS_AWAY {
        now.apply(&Change::Away(away(&format!("/work/{n}"), &[1])));
    }
    assert!(now.keep(PROJECTS_AWAY, WINDOWS_AWAY));
    assert_eq!(now.away.len(), PROJECTS_AWAY);
    assert!(now.away_of(Path::new("/work/0")).is_none());
    assert!(!now.keep(PROJECTS_AWAY, WINDOWS_AWAY));
}

// Proves: the names of the projects that a lower count drops are in no file of the folder, and a higher count after a
// new start brings none back.
#[test]
fn a_lower_count_takes_the_names_from_the_disk() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let changes = [
            Change::Away(away("/work/oldgone", &[1])),
            Change::Away(away("/work/kept", &[2])),
        ];
        let mut now = written(b, &dir, Whole::default(), &changes).pop().unwrap();
        let mut log = PlacesLog::open(b, &dir).unwrap().log;
        assert!(now.keep(1, WINDOWS_AWAY));
        log.forget(b, &now).unwrap();
        for entry in eitri::fs::read_dir(b, &dir).unwrap() {
            let path = entry.unwrap().path();
            let bytes = eitri::fs::read(b, &path).unwrap();
            assert!(
                !bytes.windows(7).any(|w| w == b"oldgone"),
                "{}",
                path.display()
            );
        }
        let Found::Places(mut back) = places(b, &dir) else {
            panic!("nothing came back");
        };
        assert!(!back.keep(PROJECTS_MOST, WINDOWS_AWAY));
        assert!(back.away_of(Path::new("/work/oldgone")).is_none());
        assert!(back.away_of(Path::new("/work/kept")).is_some());
    })
    .unwrap();
}

// Proves: a day of places does not make the file grow without an end, and one file is left.
#[test]
fn a_long_file_is_written_again() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        let changes: Vec<Change> = (0..12_000)
            .map(|n| Change::View {
                tab: TabNo(100),
                view: place(n),
            })
            .collect();
        let states = written(b, &dir, all(), &changes);
        let left = files(b, &dir);
        assert_eq!(left.len(), 1);
        let len = eitri::fs::metadata(b, &left[0]).unwrap().len();
        assert!(len < 300 << 10, "{len} bytes");
        assert_eq!(places(b, &dir), found(&states[states.len() - 1]));
    })
    .unwrap();
}

#[test]
fn after_a_forget_no_old_name_is_in_the_bytes() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let dir = folder(&sb);
        written(b, &dir, all(), &[]);
        // a damaged file, and one of the format before
        eitri::fs::write(b, dir.join("00000000.damaged"), "/work/demo/x").unwrap();
        let mut read = PlacesLog::open_as(b, &dir, FORMAT + 1).unwrap();
        let mut now = all();
        now.away.clear();
        now.windows.clear();
        read.log.anew(b, &now).unwrap();
        assert!(bytes_have(b, &dir, "/work/demo"));
        read.log.forget(b, &now).unwrap();
        for name in ["/work/demo", "/work/aurora", "src/a.rs"] {
            assert!(!bytes_have(b, &dir, name), "{name} is left");
        }
    })
    .unwrap();
}

#[test]
fn an_id_has_no_free_text() {
    for text in ["", "two words", "a/b", "\u{e9}", &"x".repeat(65)] {
        assert_eq!(Id::new(text), None, "{text}");
    }
    assert_eq!(Id::new(&"x".repeat(64)).unwrap().as_str().len(), 64);
}

#[test]
fn a_path_in_the_project_moves_with_it() {
    let (old, new) = (Path::new("/work/a"), Path::new("/moved/a"));
    let kept = At::of(Path::new("/work/a/src/x.rs"), Some(old));
    assert_eq!(kept.full(Some(new)), Path::new("/moved/a/src/x.rs"));
    let kept = At::of(Path::new("/etc/hosts"), Some(old));
    assert_eq!(kept.full(Some(new)), Path::new("/etc/hosts"));
}
